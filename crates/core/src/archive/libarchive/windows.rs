// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

/// libarchive calls CreateFileW directly and requires verbatim paths for long names.
pub(super) fn filename(path: &Path) -> Option<Vec<u16>> {
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    if raw.contains(&0) {
        return None;
    }
    let long = raw.len() >= 240;
    let mut out: Vec<u16> = if long && path.is_absolute() && !raw.starts_with(&[92, 92]) {
        r"\\?\".encode_utf16().chain(raw).collect()
    } else if long && raw.starts_with(&[92, 92]) && !raw.starts_with(&[92, 92, 63, 92]) {
        r"\\?\UNC"
            .encode_utf16()
            .chain(raw[1..].iter().copied())
            .collect()
    } else {
        raw
    };
    out.push(0);
    Some(out)
}
