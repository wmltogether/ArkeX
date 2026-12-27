// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::Ordering::Relaxed;

use crate::types::OpProgress;

pub(super) fn native_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

pub(super) fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    let from = native_path(from)?;
    let to = native_path(to)?;
    // SAFETY: Both paths are live NUL-terminated strings.
    result(unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) })
}

fn result(status: c_int) -> io::Result<()> {
    match status {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

struct CopyState(NonNull<c_void>);

impl Drop for CopyState {
    fn drop(&mut self) {
        // SAFETY: This guard owns a state allocated by copyfile_state_alloc.
        unsafe { libc::copyfile_state_free(self.0.as_ptr()) };
    }
}

struct CopyStatus<'a> {
    progress: &'a OpProgress,
    failure: Cell<Option<c_int>>,
    copied: Cell<u64>,
    clone_children: bool,
}

extern "C" fn status(
    kind: c_int,
    stage: c_int,
    copy_state: libc::copyfile_state_t,
    from: *const c_char,
    to: *const c_char,
    context: *mut c_void,
) -> c_int {
    // SAFETY: copyfile forwards the registered CopyStatus pointer during the synchronous call.
    let context = unsafe { &*context.cast::<CopyStatus<'_>>() };
    if stage == libc::COPYFILE_ERR {
        let errno = io::Error::last_os_error()
            .raw_os_error()
            .filter(|code| *code != 0);
        context.failure.set(Some(errno.unwrap_or(libc::EIO)));
        return libc::COPYFILE_QUIT;
    }
    context.progress.wait_if_paused();
    if context.progress.cancel.load(Relaxed) {
        return libc::COPYFILE_QUIT;
    }
    if kind == libc::COPYFILE_RECURSE_FILE && stage == libc::COPYFILE_START {
        context.copied.set(0);
        if context.clone_children && !from.is_null() && !to.is_null() {
            // SAFETY: Recursive callbacks provide live NUL-terminated source/destination paths.
            let source = unsafe { CStr::from_ptr(from) }.to_bytes();
            // SAFETY: This is the destination path of the same live recursive callback.
            let destination = unsafe { CStr::from_ptr(to) }.to_bytes();
            let source = Path::new(std::ffi::OsStr::from_bytes(source));
            let destination = Path::new(std::ffi::OsStr::from_bytes(destination));
            match clone_child(source, destination, context) {
                Ok(true) => return libc::COPYFILE_SKIP,
                Ok(false) => {}
                Err(error) => {
                    context
                        .failure
                        .set(Some(error.raw_os_error().unwrap_or(libc::EIO)));
                    return libc::COPYFILE_QUIT;
                }
            }
        }
    }
    if kind == libc::COPYFILE_COPY_DATA && stage == libc::COPYFILE_PROGRESS {
        let mut copied: libc::off_t = 0;
        // SAFETY: The callback receives a live copyfile state and COPIED writes one off_t.
        let read = unsafe {
            libc::copyfile_state_get(
                copy_state,
                libc::COPYFILE_STATE_COPIED.cast_unsigned(),
                (&raw mut copied).cast(),
            )
        };
        if read == 0
            && let Ok(copied) = u64::try_from(copied)
        {
            let previous = context.copied.replace(copied);
            context
                .progress
                .bytes
                .fetch_add(copied.saturating_sub(previous), Relaxed);
        }
    }
    if kind == libc::COPYFILE_RECURSE_FILE && stage == libc::COPYFILE_FINISH && !to.is_null() {
        // SAFETY: copyfile provides a live destination C string for the recursive callback.
        let bytes = unsafe { CStr::from_ptr(to) }.to_bytes();
        let path = Path::new(std::ffi::OsStr::from_bytes(bytes));
        if let Err(error) = account_file(path, context) {
            context
                .failure
                .set(Some(error.raw_os_error().unwrap_or(libc::EIO)));
            return libc::COPYFILE_QUIT;
        }
    }
    libc::COPYFILE_CONTINUE
}

fn clone_child(source: &Path, destination: &Path, context: &CopyStatus<'_>) -> io::Result<bool> {
    if !std::fs::symlink_metadata(source)?.is_file() {
        return Ok(false);
    }
    // Recursive COPYFILE_CLONE applies read-only directory modes before their children. Keep
    // copyfile's ordinary directory ordering and clone regular children with a separate state.
    copy_item(source, destination, false, false, context.progress)?;
    context
        .copied
        .set(std::fs::symlink_metadata(destination)?.len());
    Ok(true)
}

fn account_file(path: &Path, context: &CopyStatus<'_>) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_file() {
        // Clones have no data progress callbacks; sparse copies may omit hole bytes too.
        let remaining = metadata.len().saturating_sub(context.copied.get());
        context.progress.bytes.fetch_add(remaining, Relaxed);
    }
    Ok(())
}

pub(super) fn copy_item(
    from: &Path,
    to: &Path,
    directory: bool,
    drop_properties: bool,
    progress: &OpProgress,
) -> io::Result<()> {
    progress.wait_if_paused();
    if progress.cancel.load(Relaxed) {
        return Err(io::Error::from_raw_os_error(libc::ECANCELED));
    }
    let destination = to;
    let from = native_path(from)?;
    let to = native_path(to)?;
    let context = CopyStatus {
        progress,
        failure: Cell::new(None),
        copied: Cell::new(0),
        clone_children: directory && !drop_properties,
    };
    // SAFETY: The allocator has no preconditions and returns an owned state or null.
    let state = CopyState(
        NonNull::new(unsafe { libc::copyfile_state_alloc() })
            .ok_or_else(io::Error::last_os_error)?,
    );
    let raw = state.0.as_ptr();
    // SAFETY: The state is live and status has the copyfile_callback_t ABI.
    result(unsafe {
        libc::copyfile_state_set(
            raw,
            libc::COPYFILE_STATE_STATUS_CB.cast_unsigned(),
            status as *const c_void,
        )
    })?;
    // SAFETY: The context remains alive until after copyfile returns and the state is freed.
    result(unsafe {
        libc::copyfile_state_set(
            raw,
            libc::COPYFILE_STATE_STATUS_CTX.cast_unsigned(),
            (&raw const context).cast(),
        )
    })?;
    let metadata = if drop_properties {
        libc::COPYFILE_STAT
    } else {
        libc::COPYFILE_METADATA
    };
    let mut flags = libc::COPYFILE_DATA | libc::COPYFILE_NOFOLLOW | libc::COPYFILE_EXCL | metadata;
    flags |= libc::COPYFILE_DATA_SPARSE;
    // COPYFILE_CLONE implies XATTR; it would violate the explicit drop-properties contract.
    if !directory && !drop_properties {
        flags |= libc::COPYFILE_CLONE;
    }
    if directory {
        flags |= libc::COPYFILE_RECURSIVE;
    }
    // SAFETY: Both C strings and the state with its callback context live through the call.
    let copied = result(unsafe { libc::copyfile(from.as_ptr(), to.as_ptr(), raw, flags) });
    if let Some(errno) = context.failure.get() {
        log::warn!(
            "macOS copyfile callback failed: errno={errno}, from={}, to={}, directory={directory}, drop_properties={drop_properties}",
            String::from_utf8_lossy(from.as_bytes()),
            String::from_utf8_lossy(to.as_bytes())
        );
        return Err(io::Error::from_raw_os_error(errno));
    }
    if progress.cancel.load(Relaxed) {
        return Err(io::Error::from_raw_os_error(libc::ECANCELED));
    }
    if let Err(error) = copied {
        log::warn!(
            "macOS copyfile failed: {error}, from={}, to={}, directory={directory}, drop_properties={drop_properties}",
            String::from_utf8_lossy(from.as_bytes()),
            String::from_utf8_lossy(to.as_bytes())
        );
        return Err(error);
    }
    if !directory {
        account_file(destination, &context)?;
    }
    Ok(())
}
