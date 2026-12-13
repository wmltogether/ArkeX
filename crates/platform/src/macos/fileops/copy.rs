use std::cell::Cell;
use std::ffi::{CString, c_char, c_int, c_void};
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
}

extern "C" fn status(
    kind: c_int,
    stage: c_int,
    copy_state: libc::copyfile_state_t,
    _: *const c_char,
    _: *const c_char,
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
    libc::COPYFILE_CONTINUE
}

pub(super) fn copy_item(
    from: &Path,
    to: &Path,
    directory: bool,
    drop_properties: bool,
    progress: &OpProgress,
) -> io::Result<()> {
    let from = native_path(from)?;
    let to = native_path(to)?;
    let context = CopyStatus {
        progress,
        failure: Cell::new(None),
        copied: Cell::new(0),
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
    if directory {
        flags |= libc::COPYFILE_RECURSIVE;
    }
    // SAFETY: Both C strings and the state with its callback context live through the call.
    let copied = result(unsafe { libc::copyfile(from.as_ptr(), to.as_ptr(), raw, flags) });
    if let Some(errno) = context.failure.get() {
        return Err(io::Error::from_raw_os_error(errno));
    }
    if progress.cancel.load(Relaxed) {
        return Err(io::Error::from_raw_os_error(libc::ECANCELED));
    }
    copied
}
