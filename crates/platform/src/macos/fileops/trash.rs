use std::ffi::{CStr, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSCocoaErrorDomain, NSError, NSFileManager, NSFileNoSuchFileError as FILE_MISSING,
    NSFileReadNoPermissionError as READ_DENIED, NSFileReadNoSuchFileError as READ_MISSING,
    NSFileWriteNoPermissionError as WRITE_DENIED, NSFileWriteOutOfSpaceError as DISK_FULL,
    NSFileWriteVolumeReadOnlyError as READ_ONLY_VOLUME, NSPOSIXErrorDomain, NSURL,
    NSUnderlyingErrorKey, NSUserCancelledError as USER_CANCELLED,
};

use super::copy::native_path;

fn trash_error(error: &NSError) -> io::Error {
    let domain = error.domain();
    // SAFETY: Foundation exports this immutable, process-lifetime error domain string.
    let posix = unsafe { NSPOSIXErrorDomain };
    // SAFETY: Foundation exports this immutable, process-lifetime error domain string.
    let cocoa = unsafe { NSCocoaErrorDomain };
    if domain.isEqualToString(posix)
        && let Ok(code) = i32::try_from(error.code())
    {
        return io::Error::from_raw_os_error(code);
    }
    if domain.isEqualToString(cocoa) {
        let code = match error.code() {
            USER_CANCELLED => Some(libc::ECANCELED),
            FILE_MISSING | READ_MISSING => Some(libc::ENOENT),
            READ_DENIED | WRITE_DENIED => Some(libc::EACCES),
            DISK_FULL => Some(libc::ENOSPC),
            READ_ONLY_VOLUME => Some(libc::EROFS),
            _ => None,
        };
        if let Some(code) = code {
            return io::Error::from_raw_os_error(code);
        }
        // SAFETY: Foundation exports this immutable, process-lifetime dictionary key.
        let key = unsafe { NSUnderlyingErrorKey };
        if let Some(underlying) = error.userInfo().objectForKey(key)
            && let Ok(underlying) = underlying.downcast::<NSError>()
            && underlying.domain().isEqualToString(posix)
            && let Ok(code) = i32::try_from(underlying.code())
        {
            return io::Error::from_raw_os_error(code);
        }
    }
    io::Error::other(error.localizedDescription().to_string())
}

pub(super) fn trash_item(path: &Path, directory: bool) -> io::Result<Option<PathBuf>> {
    let path = native_path(path)?;
    autoreleasepool(|_| {
        // SAFETY: The C string is live for the URL constructor; the path is absolute.
        let url = unsafe {
            NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
                NonNull::from(path.as_bytes_with_nul()).cast(),
                directory,
                None,
            )
        };
        let mut location = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut location))
            .map_err(|error| trash_error(&error))?;
        Ok(location.filter(|url| url.isFileURL()).map(|url| {
            // SAFETY: The URL owns the NUL-terminated representation until its release.
            let path = unsafe { CStr::from_ptr(url.fileSystemRepresentation().as_ptr()) };
            PathBuf::from(OsStr::from_bytes(path.to_bytes()))
        }))
    })
}
