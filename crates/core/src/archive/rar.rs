// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::path::Path;

use super::{
    ArchiveError, ArchiveKind, ArchiveListing, Each, ExtractOptions, ExtractSummary, Places, Watch,
};

const UNAVAILABLE: ArchiveError = ArchiveError::SystemReaderMissing {
    format: ArchiveKind::Rar.label(),
};

pub(super) fn list(
    _path: &Path,
    _max: usize,
    _decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    Err(UNAVAILABLE)
}

pub(super) fn extract(
    _archive: &Path,
    _places: &Places<'_>,
    _opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    Err(UNAVAILABLE)
}

// This module is selected only on platforms without the bundled libarchive backend.
pub(super) fn size(_path: &Path) -> Option<u64> {
    None
}

pub(super) fn scan(
    _path: &Path,
    _watch: Watch<'_>,
    _decode_legacy: &dyn Fn(&[u8]) -> String,
    _each: Each<'_>,
) -> Result<(), ArchiveError> {
    Err(UNAVAILABLE)
}
