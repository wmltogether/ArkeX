// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::platform::error::PlatformError;
use crate::platform::types::OpProgress;

pub(crate) struct VirtualDrop(gpui_macos::incoming_files::FilePromises);

pub(crate) struct Extraction {
    pub(crate) top: Vec<PathBuf>,
    pub(crate) cancelled: bool,
    pub(crate) failed: Option<PlatformError>,
}

pub(crate) fn is_virtual_drop(paths: &[PathBuf]) -> bool {
    gpui_macos::incoming_files::is_file_promise_drag(paths)
}

pub(crate) fn take_virtual_drop() -> Option<Result<VirtualDrop, crate::shell::ShellError>> {
    gpui_macos::incoming_files::take_file_promise_drag().map(|input| Ok(VirtualDrop(input)))
}

impl VirtualDrop {
    pub(crate) fn subject(&self) -> Option<(String, usize)> {
        let count = self.0.count();
        (count > 0).then(|| (String::new(), count))
    }

    #[expect(
        clippy::unused_self,
        reason = "matches Windows VirtualDrop::feedback method signature"
    )]
    pub(crate) fn feedback(&mut self) -> Option<crate::platform::unported::Feedback> {
        None
    }

    #[expect(
        clippy::unused_self,
        reason = "matches Windows VirtualDrop::goes_straight_in method signature"
    )]
    pub(crate) fn goes_straight_in(&self, _dest: &Path) -> bool {
        false
    }

    pub(crate) fn extract_into(self, dest: &Path, progress: &OpProgress) -> Extraction {
        self.extract(dest, progress)
    }

    pub(crate) fn extract(self, stage: &Path, progress: &OpProgress) -> Extraction {
        let mut extracted = Extraction {
            top: Vec::new(),
            cancelled: false,
            failed: None,
        };
        let result = (|| {
            let mut received = self.0.receive(|| progress.cancel.load(Ordering::Acquire))?;
            log::debug!(
                "virtual drop receipt: paths={:?}, error={:?}",
                received.paths,
                received.error
            );
            extracted.failed = received.error.take().map(PlatformError::from);
            let paths = &received.paths;
            let mut names = std::collections::HashSet::new();
            for path in paths {
                let name = path.file_name().ok_or(std::io::ErrorKind::InvalidData)?;
                if !names.insert(name.to_owned()) {
                    return Err(std::io::Error::other(
                        "The source returned duplicate promised filenames",
                    ));
                }
            }
            for path in paths {
                if progress.cancel.load(Ordering::Acquire) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                let destination =
                    stage.join(path.file_name().ok_or(std::io::ErrorKind::InvalidData)?);
                log::debug!(
                    "virtual drop staging copy: {} -> {}",
                    path.display(),
                    destination.display()
                );
                arke_platform::macos::fileops::copy_to_staging(path, &destination, progress)?;
                extracted.top.push(destination);
                progress.done.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        })();
        if let Err(error) = result {
            if progress.cancel.load(Ordering::Acquire)
                || error.kind() == std::io::ErrorKind::Interrupted
            {
                extracted.cancelled = true;
            } else {
                extracted.failed = Some(error.into());
            }
        }
        extracted
    }
}
