// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Display modes for the diagnostics report. No window, display names or IDs escape the query.

use objc2_core_graphics::{
    CGDisplayCopyDisplayMode, CGDisplayMode, CGError, CGGetActiveDisplayList, CGMainDisplayID,
};

use crate::types::{DisplayReport, MonitorReport, WindowRef};

/// Read on the report worker using Core Graphics. GPUI already captured the window on the UI thread.
pub fn display(_window: Option<WindowRef>) -> DisplayReport {
    let main = CGMainDisplayID();
    let monitors = active_displays()
        .into_iter()
        .filter_map(|id| {
            let mode = CGDisplayCopyDisplayMode(id)?;
            let mode = Some(&*mode);
            monitor(
                (
                    CGDisplayMode::pixel_width(mode),
                    CGDisplayMode::pixel_height(mode),
                ),
                (CGDisplayMode::width(mode), CGDisplayMode::height(mode)),
                id == main,
            )
        })
        .collect();
    DisplayReport {
        monitors,
        ..Default::default()
    }
}

fn active_displays() -> Vec<u32> {
    for _ in 0..3 {
        let mut count = 0;
        // SAFETY: a null display buffer requests only a count, written to our local.
        let result = unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &raw mut count) };
        if result != CGError::Success || !(1..=256).contains(&count) {
            break;
        }
        // A full buffer can mean the topology changed between calls. Retry with a fresh count.
        let capacity = count + 1;
        let mut ids = vec![0; capacity as usize];
        // SAFETY: ids has room for capacity IDs and count is writable.
        let result = unsafe { CGGetActiveDisplayList(capacity, ids.as_mut_ptr(), &raw mut count) };
        if result == CGError::Success && count < capacity {
            ids.truncate(count as usize);
            return ids;
        }
    }
    Vec::new()
}

fn monitor(
    pixels: (usize, usize),
    logical: (usize, usize),
    primary: bool,
) -> Option<MonitorReport> {
    fn dimensions((width, height): (usize, usize)) -> Option<(u32, u32)> {
        (width != 0 && height != 0).then_some((width.try_into().ok()?, height.try_into().ok()?))
    }

    let size = dimensions(pixels)?;
    let (width, _) = dimensions(logical)?;
    let width = u64::from(width);
    let scale = u32::try_from((u64::from(size.0) * 100 + width / 2) / width).ok()?;
    (scale > 0).then_some(MonitorReport {
        size,
        scale,
        primary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_uses_backing_pixels_and_rounded_logical_scale() {
        for (size, logical, scale, primary) in [
            ((1920, 1080), (1920, 1080), 100, false),
            ((3024, 1964), (1512, 982), 200, true),
            ((2048, 1536), (1200, 900), 171, false),
        ] {
            let report = monitor(size, logical, primary).unwrap();
            assert_eq!((report.scale, report.primary), (scale, primary));
            assert_eq!(report.size, (size.0 as u32, size.1 as u32));
        }
        for invalid in [(0, 1080), (1920, 0), (usize::MAX, 32)] {
            assert!(monitor(invalid, (1920, 1080), false).is_none());
            assert!(monitor((1920, 1080), invalid, false).is_none());
        }
    }
}
