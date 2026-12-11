//! Experimental macOS directory listing for the index build benchmark.

use std::ffi::CStr;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arke_core::entry::{Entry, EntryKind};
use libc::{
    ATTR_BIT_MAP_COUNT, ATTR_CMN_CRTIME, ATTR_CMN_MODTIME, ATTR_CMN_NAME, ATTR_CMN_OBJTYPE,
    ATTR_CMN_RETURNED_ATTRS, ATTR_FILE_DATALENGTH,
};

// From Darwin's sys/attr.h and sys/vnode.h. libc does not expose these constants.
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const VREG: u32 = 1;
const VDIR: u32 = 2;
const VLNK: u32 = 5;
const REQUIRED: u32 = ATTR_CMN_NAME | ATTR_CMN_OBJTYPE | ATTR_CMN_CRTIME | ATTR_CMN_MODTIME;
const COMMON: u32 = REQUIRED | ATTR_CMN_ERROR | ATTR_CMN_RETURNED_ATTRS;
const BUFFER_SIZE: usize = 64 * 1024;
const BUFFER_ALIGNMENT: usize = 8;

mod tests;

fn read_bulk(path: &Path, cancelled: impl Fn() -> bool) -> io::Result<Vec<Entry>> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)?;
    let mut attrs = libc::attrlist {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: COMMON,
        volattr: 0,
        dirattr: 0,
        fileattr: ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };
    let mut storage = vec![0; BUFFER_SIZE + BUFFER_ALIGNMENT - 1];
    let offset = storage.as_ptr().align_offset(BUFFER_ALIGNMENT);
    let buffer = &mut storage[offset..offset + BUFFER_SIZE];
    let mut entries = Vec::new();
    loop {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // SAFETY: The descriptor is open for reading, attrs has Darwin's attrlist layout,
        // and the aligned writable buffer spans the supplied byte count.
        let count = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                (&raw mut attrs).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                u64::from(libc::FSOPT_NOFOLLOW),
            )
        };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        if count == 0 {
            return Ok(entries);
        }
        let mut batch = &buffer[..];
        for _ in 0..count {
            let mut entry = next_entry(&mut batch)?;
            if entry.is_link() {
                entry.kind = arke_core::fs::posix_link_kind(&path.join(&*entry.name));
            }
            entries.push(entry);
        }
    }
}

fn invalid_record() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid getattrlistbulk record")
}

fn take<const N: usize>(data: &mut &[u8]) -> io::Result<[u8; N]> {
    let (value, rest) = data.split_first_chunk::<N>().ok_or_else(invalid_record)?;
    *data = rest;
    Ok(*value)
}

fn time(data: &mut &[u8]) -> io::Result<SystemTime> {
    let seconds = i64::from_ne_bytes(take(data)?);
    let nanos = u64::try_from(i64::from_ne_bytes(take(data)?))
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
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
        .and_then(|t| t.checked_add(Duration::from_nanos(nanos)))
        .ok_or_else(invalid_record)
}

fn next_entry(batch: &mut &[u8]) -> io::Result<Entry> {
    let length = u32::from_ne_bytes(take(&mut &batch[..])?) as usize;
    if length < size_of::<u32>() || !length.is_multiple_of(4) {
        return Err(invalid_record());
    }
    let (record, rest) = batch.split_at_checked(length).ok_or_else(invalid_record)?;
    let entry = decode_entry(&record[size_of::<u32>()..])?;
    *batch = rest;
    Ok(entry)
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
        || file & !ATTR_FILE_DATALENGTH != 0
        || volume | directory | fork != 0
    {
        return Err(io::ErrorKind::Unsupported.into());
    }

    let name_ref = record.len() - fields.len();
    let name_offset = i32::from_ne_bytes(take(&mut fields)?) as isize;
    let name_len = u32::from_ne_bytes(take(&mut fields)?) as usize;
    let object_type = u32::from_ne_bytes(take(&mut fields)?);
    let created = time(&mut fields)?;
    let modified = time(&mut fields)?;
    let length = if file & ATTR_FILE_DATALENGTH != 0 {
        let value = i64::from_ne_bytes(take(&mut fields)?);
        Some(u64::try_from(value).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?)
    } else {
        None
    };
    let (kind, size) = match object_type {
        VREG => (EntryKind::File, length.ok_or(io::ErrorKind::Unsupported)?),
        VDIR => (EntryKind::Dir, 0),
        VLNK => (EntryKind::Link { is_dir: false }, 0),
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };

    let start = name_ref
        .checked_add_signed(name_offset)
        .ok_or_else(invalid_record)?;
    let end = start.checked_add(name_len).ok_or_else(invalid_record)?;
    if start < record.len() - fields.len() {
        return Err(invalid_record());
    }
    let name = CStr::from_bytes_with_nul(record.get(start..end).ok_or_else(invalid_record)?)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?
        .to_str()
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if name.is_empty() || matches!(name, "." | "..") || name.contains('/') {
        return Err(invalid_record());
    }
    Ok(Entry::new(name, kind, size, Some(modified), 0).with_created(Some(created)))
}
