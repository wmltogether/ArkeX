use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;
use std::sync::atomic::Ordering;

use flate2::bufread::MultiGzDecoder;

use super::{
    ArchiveError, ArchiveItem, ArchiveListing, CountingReader, ExtractOptions, ExtractProgress,
    ExtractSummary, Places, Written, cancelled, dates, folder_name_for, sanitize_component,
    write_new_file,
};

fn entry_name(path: &Path) -> String {
    let source = path.file_name().unwrap_or_default().to_string_lossy();
    sanitize_component(&folder_name_for(&source))
}

pub(super) fn list(file: File, path: &Path, max: usize) -> Result<ArchiveListing, ArchiveError> {
    let decoder = MultiGzDecoder::new(BufReader::new(file));
    if decoder.header().is_none() {
        return Err(ArchiveError::Read {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidData, "invalid gzip header"),
        });
    }
    let mut listing = ArchiveListing {
        complete: max > 0,
        ..ArchiveListing::default()
    };
    if max > 0 {
        // The last member's trailer only stores its size modulo 2^32.
        listing.push(
            ArchiveItem {
                path: entry_name(path),
                size: 0,
                is_dir: false,
                compressed_size: None,
                modified: None,
                entry_index: None,
            },
            max,
        );
    }
    Ok(listing)
}

pub(super) fn extract(
    file: File,
    path: &Path,
    dest: &Path,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let name = entry_name(path);
    let relative = Path::new(&name);
    let mut summary = ExtractSummary::default();
    if cancelled(opts) {
        summary.cancelled = true;
        return Ok(summary);
    }
    if !Places::new(dest).clear(relative) {
        summary.skipped_unsafe = 1;
        return Ok(summary);
    }

    let total = file.metadata().map_or(0, |metadata| metadata.len());
    let compressed = CountingReader::new(file);
    let read = compressed.read_counter();
    let decoder = MultiGzDecoder::new(BufReader::new(compressed));
    let modified = decoder
        .header()
        .and_then(|header| dates::from_unix(i64::from(header.mtime()), 0));
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    (opts.progress)(progress);
    let result = write_new_file(
        &dest.join(relative),
        decoder,
        None,
        modified,
        &mut |_| {
            progress.done = read.load(Ordering::Relaxed).min(total);
            (opts.progress)(progress);
        },
        opts,
    )?;
    summary.cancelled = matches!(result, Written::Cancelled);
    result.count(&mut summary);
    if !summary.cancelled {
        progress.done = total;
        progress.files = summary.files;
        (opts.progress)(progress);
    }
    Ok(summary)
}
