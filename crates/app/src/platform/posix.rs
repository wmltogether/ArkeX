// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::time::{SystemTime, UNIX_EPOCH};

use arke_platform::posix::{LocalTime, local_time};

use crate::shell::{RegionalPart, WallClock, short_time_text};

/// `time` on the local clock; `None` before 1970 or out of the C library's range.
fn local(time: SystemTime) -> Option<(LocalTime, i64)> {
    let secs = i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    let local = local_time(secs)?;
    let wall_secs = secs.checked_add(i64::from(local.utc_offset))?;
    Some((local, wall_secs))
}

const fn wall(t: LocalTime) -> WallClock {
    WallClock {
        year: t.year as i64,
        month: t.month,
        day: t.day,
        hour: t.hour,
        minute: t.minute,
    }
}

fn iso_time(t: LocalTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute
    )
}

#[cfg(not(target_os = "macos"))]
pub(super) fn format_time(time: SystemTime) -> String {
    local(time).map_or_default(|(t, _)| iso_time(t))
}

#[cfg(target_os = "macos")]
pub(super) fn format_time_with(
    time: SystemTime,
    regional: impl FnOnce(i64) -> Option<String>,
) -> String {
    local(time).map_or_default(|(t, wall_secs)| regional(wall_secs).unwrap_or_else(|| iso_time(t)))
}

#[cfg(not(target_os = "macos"))]
pub(super) fn format_time_short(time: SystemTime) -> String {
    format_time_short_with(time, |_, _| None)
}

pub(super) fn format_time_short_with(
    time: SystemTime,
    regional: impl FnOnce(i64, RegionalPart) -> Option<String>,
) -> String {
    let (Some((then, then_wall)), Some((now, _))) = (local(time), local(SystemTime::now())) else {
        return String::new();
    };
    short_time_text(wall(then), wall(now), |part| regional(then_wall, part))
}

pub(super) fn local_parts(time: SystemTime) -> Option<[u16; 6]> {
    let (t, _) = local(time)?;
    Some([
        u16::try_from(t.year).ok()?,
        u16::try_from(t.month).ok()?,
        u16::try_from(t.day).ok()?,
        u16::try_from(t.hour).ok()?,
        u16::try_from(t.minute).ok()?,
        u16::try_from(t.second).ok()?,
    ])
}

/// The current local clock for date filters and log timestamps.
#[cfg(target_os = "macos")]
pub(crate) fn clock() -> arke_core::index_query::Clock {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let utc_offset = local_time(now).map_or(0, |t| t.utc_offset);
    arke_core::index_query::Clock {
        now,
        utc_offset: i64::from(utc_offset),
    }
}
