// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! POSIX primitives shared by the native adapters.

pub mod command_line;
pub(crate) mod permissions;

/// A moment as the local wall clock shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    /// The year, in full.
    pub year: i32,
    /// 1 to 12.
    pub month: u32,
    /// 1 to 31.
    pub day: u32,
    /// 0 to 23.
    pub hour: u32,
    /// 0 to 59.
    pub minute: u32,
    /// 0 to 60 (a leap second).
    pub second: u32,
    /// Seconds east of UTC at that moment.
    pub utc_offset: i32,
}

/// `unix_secs` (seconds since 1970 UTC) on the local clock; `None` when the C library can't place
/// it (far outside its range).
pub fn local_time(unix_secs: i64) -> Option<LocalTime> {
    let time = libc::time_t::try_from(unix_secs).ok()?;
    // SAFETY: `tm` is plain data; all zeros is a valid value, overwritten below.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call, and `localtime_r` writes only to `tm`.
    let filled = unsafe { libc::localtime_r(&raw const time, &raw mut tm) };
    if filled.is_null() {
        return None;
    }
    let field = |value: libc::c_int| u32::try_from(value).ok();
    Some(LocalTime {
        year: tm.tm_year.checked_add(1900)?,
        month: field(tm.tm_mon)? + 1,
        day: field(tm.tm_mday)?,
        hour: field(tm.tm_hour)?,
        minute: field(tm.tm_min)?,
        second: field(tm.tm_sec)?,
        utc_offset: i32::try_from(tm.tm_gmtoff).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::local_time;

    /// Whatever the zone, the wall clock is the UTC time moved by the offset.
    #[test]
    fn the_wall_clock_is_utc_plus_the_offset() {
        for secs in [0, 1_700_000_000, 1_719_792_000] {
            let local = local_time(secs).unwrap();
            let shifted = secs + i64::from(local.utc_offset);
            let (y, m, d) = arke_core::time::civil_from_days(shifted.div_euclid(86_400));
            let of_day = shifted.rem_euclid(86_400);
            assert_eq!(
                (
                    i64::from(local.year),
                    i64::from(local.month),
                    i64::from(local.day)
                ),
                (y, m, d),
                "{secs}"
            );
            assert_eq!(
                i64::from(local.hour * 3600 + local.minute * 60 + local.second),
                of_day
            );
        }
    }

    #[test]
    fn local_time_observes_timezone_midnight_and_daylight_saving() {
        if let Ok(zone) = std::env::var("ARKEX_TEST_TIME_ZONE") {
            let cases = match zone.as_str() {
                "UTC" => vec![(0, (1970, 1, 1, 0, 0, 0, 0))],
                "Asia/Tokyo" => vec![(0, (1970, 1, 1, 9, 0, 0, 32_400))],
                "America/New_York" => vec![
                    (0, (1969, 12, 31, 19, 0, 0, -18_000)),
                    (1_710_053_999, (2024, 3, 10, 1, 59, 59, -18_000)),
                    (1_710_054_000, (2024, 3, 10, 3, 0, 0, -14_400)),
                ],
                _ => panic!("unexpected test zone"),
            };
            for (seconds, expected) in cases {
                let local = local_time(seconds).unwrap();
                assert_eq!(
                    (
                        local.year,
                        local.month,
                        local.day,
                        local.hour,
                        local.minute,
                        local.second,
                        local.utc_offset
                    ),
                    expected
                );
            }
            return;
        }
        for zone in ["UTC", "Asia/Tokyo", "America/New_York"] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "posix::tests::local_time_observes_timezone_midnight_and_daylight_saving",
                ])
                .env("TZ", zone)
                .env("ARKEX_TEST_TIME_ZONE", zone)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{zone}: {}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}
