// Generated from libarchive 3.8.11 with bindgen 0.72.1.
// The platform types and Windows wide-path declarations follow archive_entry.h and archive.h.
#![expect(non_camel_case_types, reason = "C API type names from bindgen")]

#[cfg(test)]
pub(super) const ARCHIVE_VERSION_NUMBER: i32 = 3008011;
pub(super) const ARCHIVE_EOF: i32 = 1;
pub(super) const ARCHIVE_OK: i32 = 0;
pub(super) const ARCHIVE_WARN: i32 = -20;
pub(super) const ARCHIVE_FATAL: i32 = -30;
#[cfg(windows)]
pub(super) type mode_t = u16;
#[cfg(not(windows))]
pub(super) type mode_t = libc::mode_t;
#[cfg(windows)]
pub(super) type time_t = i64;
#[cfg(not(windows))]
pub(super) type time_t = libc::time_t;
#[cfg(windows)]
pub(super) type wchar_t = u16;
pub(super) type la_int64_t = i64;
pub(super) type la_ssize_t = isize;
#[cfg(test)]
unsafe extern "C" {
    pub(super) fn archive_version_number() -> ::std::os::raw::c_int;
}
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub(super) struct archive {
    _unused: [u8; 0],
}
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub(super) struct archive_entry {
    _unused: [u8; 0],
}
unsafe extern "C" {
    pub(super) fn archive_read_new() -> *mut archive;
}
unsafe extern "C" {
    pub(super) fn archive_read_support_format_rar(arg1: *mut archive) -> ::std::os::raw::c_int;
}
unsafe extern "C" {
    pub(super) fn archive_read_support_format_rar5(arg1: *mut archive) -> ::std::os::raw::c_int;
}
#[cfg(not(windows))]
unsafe extern "C" {
    pub(super) fn archive_read_open_filenames(
        arg1: *mut archive,
        _filenames: *mut *const ::std::os::raw::c_char,
        _block_size: usize,
    ) -> ::std::os::raw::c_int;
}
#[cfg(windows)]
unsafe extern "C" {
    pub(super) fn archive_read_open_filenames_w(
        archive: *mut archive,
        filenames: *mut *const wchar_t,
        block_size: usize,
    ) -> ::std::os::raw::c_int;
}
unsafe extern "C" {
    pub(super) fn archive_read_next_header(
        arg1: *mut archive,
        arg2: *mut *mut archive_entry,
    ) -> ::std::os::raw::c_int;
}
unsafe extern "C" {
    pub(super) fn archive_read_has_encrypted_entries(arg1: *mut archive) -> ::std::os::raw::c_int;
}
unsafe extern "C" {
    pub(super) fn archive_read_data(
        arg1: *mut archive,
        arg2: *mut ::std::os::raw::c_void,
        arg3: usize,
    ) -> la_ssize_t;
}
unsafe extern "C" {
    pub(super) fn archive_read_free(arg1: *mut archive) -> ::std::os::raw::c_int;
}
unsafe extern "C" {
    pub(super) fn archive_filter_bytes(
        arg1: *mut archive,
        arg2: ::std::os::raw::c_int,
    ) -> la_int64_t;
}
unsafe extern "C" {
    pub(super) fn archive_error_string(arg1: *mut archive) -> *const ::std::os::raw::c_char;
}
unsafe extern "C" {
    pub(super) fn archive_entry_filetype(arg1: *mut archive_entry) -> mode_t;
}
unsafe extern "C" {
    pub(super) fn archive_entry_hardlink(arg1: *mut archive_entry)
    -> *const ::std::os::raw::c_char;
}
#[cfg(windows)]
unsafe extern "C" {
    pub(super) fn archive_entry_hardlink_w(arg1: *mut archive_entry) -> *const wchar_t;
}
unsafe extern "C" {
    pub(super) fn archive_entry_pathname(arg1: *mut archive_entry)
    -> *const ::std::os::raw::c_char;
}
#[cfg(not(windows))]
unsafe extern "C" {
    pub(super) fn archive_entry_pathname_utf8(
        arg1: *mut archive_entry,
    ) -> *const ::std::os::raw::c_char;
}
#[cfg(windows)]
unsafe extern "C" {
    pub(super) fn archive_entry_pathname_w(arg1: *mut archive_entry) -> *const wchar_t;
}
unsafe extern "C" {
    pub(super) fn archive_entry_size(arg1: *mut archive_entry) -> la_int64_t;
}
unsafe extern "C" {
    pub(super) fn archive_entry_is_encrypted(arg1: *mut archive_entry) -> ::std::os::raw::c_int;
}

unsafe extern "C" {
    pub(super) fn archive_entry_mtime_is_set(arg1: *mut archive_entry) -> ::std::os::raw::c_int;
}
unsafe extern "C" {
    pub(super) fn archive_entry_mtime(arg1: *mut archive_entry) -> time_t;
}
unsafe extern "C" {
    pub(super) fn archive_entry_mtime_nsec(arg1: *mut archive_entry) -> ::std::os::raw::c_long;
}
