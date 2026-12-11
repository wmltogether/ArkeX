use std::path::Path;

use super::{ArchiveError, ArchiveKind, ArchiveListing, ExtractOptions, ExtractSummary};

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
    _dest: &Path,
    _opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    Err(UNAVAILABLE)
}
