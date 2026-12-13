use std::time::{SystemTime, UNIX_EPOCH};

use arke_platform::posix::{LocalTime, local_time};

use crate::shell::{WallClock, short_time_text};

/// `time` on the local clock; `None` before 1970 or out of the C library's range.
fn local(time: SystemTime) -> Option<LocalTime> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    local_time(i64::try_from(secs).ok()?)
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

pub(super) fn format_time(time: SystemTime) -> String {
    local(time).map_or_default(|t| {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            t.year, t.month, t.day, t.hour, t.minute
        )
    })
}

pub(super) fn format_time_short(time: SystemTime) -> String {
    let (Some(then), Some(now)) = (local(time), local(SystemTime::now())) else {
        return String::new();
    };
    short_time_text(wall(then), wall(now), || (None, None))
}

pub(super) fn local_parts(time: SystemTime) -> Option<[u16; 6]> {
    let t = local(time)?;
    Some([
        u16::try_from(t.year).ok()?,
        u16::try_from(t.month).ok()?,
        u16::try_from(t.day).ok()?,
        u16::try_from(t.hour).ok()?,
        u16::try_from(t.minute).ok()?,
        u16::try_from(t.second).ok()?,
    ])
}
