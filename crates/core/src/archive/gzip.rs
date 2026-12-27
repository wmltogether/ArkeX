// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::sync::atomic::Ordering;

use flate2::bufread::MultiGzDecoder;

use super::{
    ArchiveError, ArchiveItem, ArchiveListing, CountingReader, ExtractOptions, ExtractProgress,
    ExtractSummary, Place, Places, Watch, Written, cancelled, dates, folder_name_for,
    sanitize_component,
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
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let name = entry_name(path);
    let relative = match places.place(0, name.as_bytes(), &|bytes| {
        String::from_utf8_lossy(bytes).into_owned()
    }) {
        Place::At(relative) => relative,
        Place::Skip => return Ok(ExtractSummary::default()),
        Place::Unsafe => {
            return Ok(ExtractSummary {
                skipped_unsafe: 1,
                ..ExtractSummary::default()
            });
        }
    };
    let mut summary = ExtractSummary::default();
    if cancelled(opts) {
        summary.cancelled = true;
        return Ok(summary);
    }
    let total = file.metadata().map_or(0, |metadata| metadata.len());
    let compressed = CountingReader::new(
        file,
        Watch {
            cancel: opts.cancel,
            tick: &|_| {},
        },
    );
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
    let result = places.dest.write(
        &relative,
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

/// A standalone gzip has one item; its size requires reading every member, without keeping content.
pub(super) fn scan(
    file: File,
    path: &Path,
    watch: Watch<'_>,
    each: super::Each<'_>,
) -> Result<(), ArchiveError> {
    let source = CountingReader::new(file, watch);
    let mut decoder = MultiGzDecoder::new(BufReader::new(source));
    if decoder.header().is_none() {
        return Err(ArchiveError::Read {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidData, "invalid gzip header"),
        });
    }
    let modified = decoder
        .header()
        .and_then(|header| dates::from_unix(i64::from(header.mtime()), 0));
    let mut size = 0u64;
    let mut buffer = vec![0; 64 * 1024];
    while !watch.cancel.load(Ordering::Relaxed) {
        let count = decoder
            .read(&mut buffer)
            .map_err(|source| ArchiveError::Read {
                path: path.to_path_buf(),
                source,
            })?;
        if count == 0 {
            break;
        }
        size = size.saturating_add(count as u64);
    }
    let name = entry_name(path);
    let _ = each(super::Found {
        index: 0,
        name: name.as_bytes(),
        kind: super::FoundKind::File,
        size,
        packed: None,
        modified,
        encrypted: false,
        crc32: None,
        method: None,
    });
    Ok(())
}
