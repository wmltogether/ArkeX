//! APFS metadata enumeration through Darwin's public, packed attribute protocol.

use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::entry::macos::{SystemPaths, attributes_from_flags};
use crate::{Entry, EntryKind};

use super::super::DirIter;

// ATTR_CMN_ERROR is public in sys/attr.h but not exposed by libc.
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const REQUIRED: u32 = libc::ATTR_CMN_NAME
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_CRTIME
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_FNDRINFO
    | libc::ATTR_CMN_ACCESSMASK
    | libc::ATTR_CMN_FLAGS;
const COMMON: u32 = REQUIRED | ATTR_CMN_ERROR | libc::ATTR_CMN_RETURNED_ATTRS;
const FILE: u32 = libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;
const BUFFER_SIZE: usize = 64 * 1024;

pub(in crate::fs) fn read_dir(path: &Path) -> Option<io::Result<DirIter>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)
    {
        Ok(file) => file,
        Err(error) => return Some(Err(error)),
    };
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: file is open and stats provides writable storage for Darwin fstatfs.
    if unsafe { libc::fstatfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return Some(Err(io::Error::last_os_error()));
    }
    // SAFETY: fstatfs succeeded and initialized stats.
    let stats = unsafe { stats.assume_init() };
    let fs_name = stats.f_fstypename.map(|byte| byte.to_ne_bytes()[0]);
    if CStr::from_bytes_until_nul(&fs_name).map(CStr::to_bytes) != Ok(b"apfs") {
        return None;
    }
    let mut iter = BulkDir {
        file,
        path: path.to_path_buf(),
        storage: vec![0_u64; BUFFER_SIZE / size_of::<u64>()],
        entries: Vec::new().into_iter(),
        paths: SystemPaths::default(),
        done: false,
    };
    match iter.refill() {
        Ok(()) => Some(Ok(Box::new(iter))),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::ENOSYS)) => None,
        Err(error) => Some(Err(error)),
    }
}

struct BulkDir {
    file: File,
    path: PathBuf,
    storage: Vec<u64>,
    entries: std::vec::IntoIter<io::Result<Entry>>,
    paths: SystemPaths,
    done: bool,
}

impl BulkDir {
    fn refill(&mut self) -> io::Result<()> {
        let mut attrs = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: COMMON,
            volattr: 0,
            dirattr: libc::ATTR_DIR_ALLOCSIZE,
            fileattr: FILE,
            forkattr: 0,
        };
        // SAFETY: The descriptor is open; attrs has Darwin's attrlist layout and storage
        // provides an aligned writable buffer of BUFFER_SIZE bytes.
        let count = unsafe {
            libc::getattrlistbulk(
                self.file.as_raw_fd(),
                (&raw mut attrs).cast(),
                self.storage.as_mut_ptr().cast(),
                BUFFER_SIZE,
                u64::from(libc::FSOPT_NOFOLLOW),
            )
        };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        if count == 0 {
            self.done = true;
            self.entries = Vec::new().into_iter();
            return Ok(());
        }
        // SAFETY: All u64 bit patterns are initialized; the slice spans exactly storage.
        let bytes =
            unsafe { std::slice::from_raw_parts(self.storage.as_ptr().cast::<u8>(), BUFFER_SIZE) };
        let mut batch = bytes;
        let mut entries = Vec::new();
        for _ in 0..count {
            let length = u32::from_ne_bytes(take(&mut &batch[..])?) as usize;
            if length < size_of::<u32>() || !length.is_multiple_of(4) {
                return Err(invalid_record());
            }
            let (record, rest) = batch.split_at_checked(length).ok_or_else(invalid_record)?;
            entries.push(decode_entry(&record[size_of::<u32>()..]));
            batch = rest;
        }
        self.entries = entries.into_iter();
        Ok(())
    }
}

impl Iterator for BulkDir {
    type Item = io::Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(entry) = self.entries.next() {
                return Some(entry.map(|mut entry| {
                    let path = self.path.join(&*entry.name);
                    if entry.is_link() {
                        entry.kind = super::super::posix_link_kind(&path);
                    }
                    self.paths.project(entry, &path)
                }));
            }
            if self.done {
                return None;
            }
            if let Err(error) = self.refill() {
                self.done = true;
                return Some(Err(error));
            }
        }
    }
}

fn invalid_record() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid getattrlistbulk record")
}

fn take<const N: usize>(data: &mut &[u8]) -> io::Result<[u8; N]> {
    let (value, rest) = data.split_first_chunk::<N>().ok_or_else(invalid_record)?;
    *data = rest;
    Ok(*value)
}

fn time(data: &mut &[u8]) -> io::Result<SystemTime> {
    let seconds = i64::from_ne_bytes(take(data)?);
    let nanos = i64::from_ne_bytes(take(data)?);
    let nanos =
        u64::try_from(nanos).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if nanos >= 1_000_000_000 {
        return Err(invalid_record());
    }
    let whole = Duration::from_secs(seconds.unsigned_abs());
    let whole = if seconds < 0 {
        UNIX_EPOCH.checked_sub(whole)
    } else {
        UNIX_EPOCH.checked_add(whole)
    };
    whole
        .and_then(|time| time.checked_add(Duration::from_nanos(nanos)))
        .ok_or_else(invalid_record)
}

fn length(fields: &mut &[u8]) -> io::Result<u64> {
    u64::try_from(i64::from_ne_bytes(take(fields)?))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn decode_entry(record: &[u8]) -> io::Result<Entry> {
    let mut fields = record;
    let common = u32::from_ne_bytes(take(&mut fields)?);
    let volume = u32::from_ne_bytes(take(&mut fields)?);
    let directory = u32::from_ne_bytes(take(&mut fields)?);
    let file = u32::from_ne_bytes(take(&mut fields)?);
    let fork = u32::from_ne_bytes(take(&mut fields)?);
    if common & ATTR_CMN_ERROR != 0 {
        let error = i32::from_ne_bytes(take(&mut fields)?);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
    }
    if common & REQUIRED != REQUIRED
        || common & !COMMON != 0
        || volume | fork != 0
        || directory & !libc::ATTR_DIR_ALLOCSIZE != 0
        || file & !FILE != 0
    {
        return Err(invalid_record());
    }
    let name_ref = record.len() - fields.len();
    let offset = i32::from_ne_bytes(take(&mut fields)?) as isize;
    let name_len = u32::from_ne_bytes(take(&mut fields)?) as usize;
    let object_type = u32::from_ne_bytes(take(&mut fields)?);
    let created = time(&mut fields)?;
    let modified = time(&mut fields)?;
    let finder: [u8; 32] = take(&mut fields)?;
    let mode = u32::from_ne_bytes(take(&mut fields)?);
    let flags = u32::from_ne_bytes(take(&mut fields)?);
    let dir_allocated = if directory & libc::ATTR_DIR_ALLOCSIZE != 0 {
        Some(length(&mut fields)?)
    } else {
        None
    };
    let allocated = if file & libc::ATTR_FILE_ALLOCSIZE != 0 {
        Some(length(&mut fields)?)
    } else {
        dir_allocated
    };
    let size = if file & libc::ATTR_FILE_DATALENGTH != 0 {
        Some(length(&mut fields)?)
    } else {
        None
    };
    // Public Darwin vtype values (sys/vnode.h): VREG=1, VDIR=2, VLNK=5.
    let (kind, size) = match object_type {
        1 => (EntryKind::File, size.ok_or_else(invalid_record)?),
        2 => (EntryKind::Dir, 0),
        5 => (EntryKind::Link { is_dir: false }, 0),
        _ => (EntryKind::File, 0),
    };
    let start = name_ref
        .checked_add_signed(offset)
        .ok_or_else(invalid_record)?;
    let end = start.checked_add(name_len).ok_or_else(invalid_record)?;
    if start < record.len() - fields.len() {
        return Err(invalid_record());
    }
    let name = CStr::from_bytes_with_nul(record.get(start..end).ok_or_else(invalid_record)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
        .to_str()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if name.is_empty() || matches!(name, "." | "..") || name.contains('/') {
        return Err(invalid_record());
    }
    let mut attributes = attributes_from_flags(flags);
    if u16::from_be_bytes([finder[8], finder[9]]) & 0x4000 != 0 {
        attributes |= crate::entry::FILE_ATTRIBUTE_HIDDEN;
    }
    let mut entry = Entry::new(name, kind, size, Some(modified), attributes)
        .with_created(Some(created))
        .with_mode(mode);
    entry.allocated_size = Some(allocated.ok_or_else(invalid_record)?);
    entry.finder_visibility_known = true;
    Ok(entry)
}

#[cfg(test)]
mod tests;
