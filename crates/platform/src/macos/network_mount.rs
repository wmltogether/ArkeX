// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! User-requested system SMB mounts through NetFS. Background callers only.

use std::ffi::{CString, c_int, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_core::remote::{RemoteUrl, Scheme};
use block2::{DynBlock, RcBlock};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSMutableDictionary, NSString, NSURL};

#[link(name = "NetFS", kind = "framework")]
unsafe extern "C" {
    fn NetFSMountURLAsync(
        url: *const c_void,
        mountpath: *const c_void,
        user: *const c_void,
        password: *const c_void,
        open_options: *mut c_void,
        mount_options: *mut c_void,
        request_id: *mut *mut c_void,
        queue: *const c_void,
        completed: &DynBlock<dyn Fn(c_int, *mut c_void, *const NSArray<NSString>)>,
    ) -> c_int;
    fn NetFSMountURLCancel(request_id: *mut c_void) -> c_int;
}

unsafe extern "C" {
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *const c_void;
}

/// Mounts the share with system authentication as needed and resolves the requested subfolder.
/// Passwords are passed separately, never placed in URLs or command arguments.
pub fn mount_smb(
    target: &RemoteUrl,
    password: &str,
    cancelled: &AtomicBool,
) -> io::Result<PathBuf> {
    let (mut share, below) = share_target(target)?;
    let user = share.user.take();
    if cancelled.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str(&share.to_string()))
            .ok_or(io::ErrorKind::InvalidInput)?;
        let user = user.as_deref().map(NSString::from_str);
        let password = (!password.is_empty()).then(|| NSString::from_str(password));
        let options = NSMutableDictionary::<NSString, AnyObject>::new();
        let ui = NSString::from_str(if password.is_some() {
            "NoUI"
        } else {
            "AllowUI"
        });
        options.insert(&*NSString::from_str("UIOption"), ui.as_ref());
        if target.host == "localhost"
            || target
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        {
            let yes = objc2_foundation::NSNumber::numberWithBool(true);
            options.insert(&*NSString::from_str("AllowLoopback"), yes.as_ref());
        }
        let (send, receive) = flume::bounded(1);
        let completion = RcBlock::new(move |status, _, points: *const NSArray<NSString>| {
            let result = if status == 0 || status == libc::EEXIST {
                // SAFETY: NetFS supplies this array for the completion block's duration.
                unsafe { points.as_ref() }
                    .map(|points| {
                        points
                            .iter()
                            .map(|point| PathBuf::from(point.to_string()))
                            .collect()
                    })
                    .ok_or_else(|| io::Error::other("NetFS returned no mounted roots"))
            } else {
                Err(mount_error(status))
            };
            let _ = send.send(result);
        });
        let mut request = ptr::null_mut();
        // SAFETY: the process-global concurrent dispatch queue has process lifetime.
        let queue = unsafe { dispatch_get_global_queue(0, 0) };
        // SAFETY: all toll-free bridged objects and the block stay alive through completion or
        // cancellation. NetFS owns the request; no caller-selected mount directory is supplied.
        let status = unsafe {
            NetFSMountURLAsync(
                Retained::as_ptr(&url).cast(),
                ptr::null(),
                user.as_ref()
                    .map_or(ptr::null(), |s| Retained::as_ptr(s).cast()),
                password
                    .as_ref()
                    .map_or(ptr::null(), |s| Retained::as_ptr(s).cast()),
                Retained::as_ptr(&options).cast_mut().cast(),
                ptr::null_mut(),
                &raw mut request,
                queue,
                &completion,
            )
        };
        if status != 0 {
            return Err(mount_error(status));
        }
        loop {
            match receive.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => {
                    let roots: Vec<PathBuf> = result?;
                    let root = roots.into_iter().next().ok_or(io::ErrorKind::NotFound)?;
                    verify_smb_root(&root)?;
                    let requested = below.iter().fold(root, |p, name| p.join(name));
                    if !requested.is_dir() {
                        return Err(io::ErrorKind::NotFound.into());
                    }
                    return Ok(requested);
                }
                Err(flume::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("NetFS mount completion was lost"));
                }
                Err(flume::RecvTimeoutError::Timeout) => {}
            }
            if cancelled.load(Ordering::Acquire) {
                // SAFETY: this is the pending request returned by NetFS; cancellation suppresses
                // its completion callback and does not unmount an already existing volume.
                if !request.is_null() {
                    // SAFETY: this is the pending request returned by NetFS.
                    unsafe { NetFSMountURLCancel(request) };
                }
                return Err(io::ErrorKind::Interrupted.into());
            }
        }
    })
}

fn share_target(target: &RemoteUrl) -> io::Result<(RemoteUrl, Vec<String>)> {
    if target.scheme != Scheme::Smb {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut parts = target.path.split('/').filter(|part| !part.is_empty());
    let share = parts.next().ok_or(io::ErrorKind::InvalidInput)?;
    if parts
        .clone()
        .chain([share])
        .any(|part| part == "." || part == ".." || part.contains('\0'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok((
        target.with_path(&format!("/{share}")),
        parts.map(str::to_owned).collect(),
    ))
}

fn verify_smb_root(root: &Path) -> io::Result<()> {
    if !root.is_absolute() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let info = super::volumes::volume_info(root)?;
    if info.mount_point != root || info.local {
        return Err(io::Error::other(
            "NetFS did not return a network mount root",
        ));
    }
    let name = CString::new(root.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the path is NUL-terminated and stat points to a complete writable statfs.
    if unsafe { libc::statfs(name.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful statfs initialized every field.
    let stat = unsafe { stat.assume_init() };
    let filesystem = stat.f_fstypename.map(i8::cast_unsigned);
    if filesystem.split(|b| *b == 0).next() != Some(b"smbfs") {
        return Err(io::Error::other(
            "NetFS returned a different filesystem type",
        ));
    }
    Ok(())
}

fn mount_error(status: c_int) -> io::Error {
    match status {
        -128 => io::ErrorKind::Interrupted.into(),
        -5999 | -6000 | -6003 | -6004 => io::ErrorKind::PermissionDenied.into(),
        positive if positive > 0 => io::Error::from_raw_os_error(positive),
        _ => io::Error::other(format!("System network mount failed ({status})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounting_uses_a_share_root_and_preserves_literal_child_names() {
        let target =
            RemoteUrl::parse_input("smb://user@[::1]:1445/Share%20A/100%25/%E8%B3%87%E6%96%99")
                .unwrap();
        let (share, below) = share_target(&target).unwrap();
        assert_eq!(share.to_string(), "smb://user@[::1]:1445/Share%20A");
        assert_eq!(below, ["100%", "資料"]);
        assert!(share_target(&RemoteUrl::parse_input("smb://nas/").unwrap()).is_err());
        assert!(share_target(&RemoteUrl::parse_input("sftp://u@nas/share").unwrap()).is_err());
    }

    #[test]
    fn ordinary_directories_are_never_accepted_as_mounted_shares() {
        let directory = tempfile::tempdir().unwrap();
        assert!(verify_smb_root(directory.path()).is_err());
        let cancelled = AtomicBool::new(true);
        let target = RemoteUrl::parse_input("smb://nas/Share").unwrap();
        assert_eq!(
            mount_smb(&target, "", &cancelled).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }
}
