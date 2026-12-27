// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The user's regional date and time formats and language preferences, read through Foundation.
//!
//! The formats follow System Settings › Language & Region: the date order and separators, the
//! 12 or 24 hour clock and any custom time pattern (with seconds when that pattern has them), as
//! the system's own date formatters apply them. Which language the interface starts in follows
//! the ordered preferred-language list, the way macOS picks a localization for an application.
//! Callers may request the app's active locale; compatible native regional overrides remain,
//! while a different language uses Foundation's formats for that locale.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2_foundation::{
    NSCurrentLocaleDidChangeNotification, NSDate, NSDateFormatter, NSDateFormatterStyle, NSLocale,
    NSNotification, NSNotificationCenter, NSString, NSTimeZone,
};

/// How much of a date is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DateLength {
    /// The numeric date in the user's order (`12/14/2026`, `14.12.2026`).
    Short,
    /// The date with the month spelled out (`December 14, 2026`).
    Long,
}

/// What a cached text is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Layout {
    DateTime(DateLength),
    Date(DateLength),
    MonthDay,
    Time,
}

impl Layout {
    fn styles(self) -> (NSDateFormatterStyle, NSDateFormatterStyle) {
        let date = |length| match length {
            DateLength::Short => NSDateFormatterStyle::ShortStyle,
            DateLength::Long => NSDateFormatterStyle::LongStyle,
        };
        match self {
            Self::DateTime(length) => (date(length), NSDateFormatterStyle::ShortStyle),
            Self::Date(length) => (date(length), NSDateFormatterStyle::NoStyle),
            Self::MonthDay => (
                NSDateFormatterStyle::ShortStyle,
                NSDateFormatterStyle::NoStyle,
            ),
            Self::Time => (
                NSDateFormatterStyle::NoStyle,
                NSDateFormatterStyle::ShortStyle,
            ),
        }
    }
}

/// Bumped when the system tells that the user's locale or time format changed, so every
/// thread's formatters and remembered texts are made again.
static LOCALE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// The most texts one thread remembers; a long list of distinct times past it starts over.
const MEMO_LIMIT: usize = 4096;

#[derive(Default)]
struct Formatters {
    generation: u64,
    locale: Option<String>,
    by_layout: HashMap<Layout, Option<Retained<NSDateFormatter>>>,
    texts: HashMap<(Layout, i64), String>,
}

thread_local! {
    static FORMATTERS: RefCell<Formatters> = RefCell::new(Formatters::default());
}

fn watch_locale_changes() {
    static WATCHING: OnceLock<()> = OnceLock::new();
    WATCHING.get_or_init(|| {
        let bump = RcBlock::new(|_: NonNull<NSNotification>| {
            LOCALE_GENERATION.fetch_add(1, Ordering::Release);
        });
        // SAFETY: Foundation defines this immutable notification name constant.
        let name = unsafe { NSCurrentLocaleDidChangeNotification };
        // SAFETY: `name` is a valid notification constant, no sender or queue filters apply,
        // and the block only touches an atomic. Keeping the opaque observer token alive for the
        // process guarantees the registration stays active.
        let token = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                None,
                &bump,
            )
        };
        std::mem::forget(token);
    });
}

/// `pattern` with a two-digit year (`yy`) widened to the full year, which a file list needs to
/// tell 1999 from 2099. Quoted text and longer year fields stay as the user's pattern has them.
fn widen_short_year(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut widened = String::with_capacity(pattern.len());
    let (mut at, mut quoted) = (0, false);
    while at < chars.len() {
        let c = chars[at];
        if c == '\'' {
            quoted = !quoted;
            widened.push(c);
            at += 1;
            continue;
        }
        if quoted || c != 'y' {
            widened.push(c);
            at += 1;
            continue;
        }
        let run = chars[at..].iter().take_while(|&&next| next == 'y').count();
        let count = if run == 2 { 1 } else { run };
        for _ in 0..count {
            widened.push('y');
        }
        at += run;
    }
    widened
}

/// The month and day of an ICU short date pattern, without its year: `dd.MM.` of `dd.MM.yy`,
/// `MM/dd` of `y/MM/dd`, `M/d` of `M/d/yy`, `M月d日` of `yyyy年M月d日`, `M'月'd'日'` of
/// `yyyy'年'M'月'd'日'`. `None` when the pattern has unclosed quotes, lacks day or month fields, or
/// places the year between them.
fn month_day_pattern(pattern: &str) -> Option<&str> {
    let (mut day, mut month, mut years) = (None, None, Vec::new());
    let mut quoted = false;
    let mut chars = pattern.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if c == '\'' {
            if chars.next_if(|&(_, next)| next == '\'').is_some() {
                continue;
            }
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        let mut end = start + c.len_utf8();
        while let Some((at, next)) = chars.next_if(|&(_, next)| next == c) {
            end = at + next.len_utf8();
        }
        match c {
            // Three or more `d`s are not a day-of-month field.
            'd' if end - start <= 2 => day = Some(start..end),
            'M' | 'L' => month = Some(start..end),
            'y' | 'Y' | 'u' | 'g' | 'G' => years.push(start),
            _ => {}
        }
    }
    if quoted {
        return None;
    }
    let (day, month) = (day?, month?);
    let (start, mut end) = (day.start.min(month.start), day.end.max(month.end));
    if years.iter().any(|year| (start..end).contains(year)) {
        return None;
    }
    end = extend_trailing_unit(pattern, end);
    Some(&pattern[start..end])
}

/// Extends `end` past an immediately attached date-unit suffix (trailing `.`, unquoted non-ASCII
/// unit such as `日`/`일`/`月`, or quoted alphabetic unit literal such as `'日'`/`'月'`), while
/// leaving trailing separators before a following year (`/` or `'/'` or `' de '`) excluded.
fn extend_trailing_unit(pattern: &str, mut end: usize) -> usize {
    let rest = &pattern[end..];
    if rest.starts_with('.') {
        return end + 1;
    }
    if let Some(after_open) = rest.strip_prefix('\'') {
        let mut chars = after_open.char_indices().peekable();
        let mut close_at = None;
        while let Some((idx, c)) = chars.next() {
            if c == '\'' {
                if chars.next_if(|&(_, next)| next == '\'').is_some() {
                    continue;
                }
                close_at = Some(idx);
                break;
            }
        }
        if let Some(close) = close_at {
            let body = &after_open[..close];
            if body.chars().any(char::is_alphabetic) && !body.chars().any(char::is_whitespace) {
                end += 1 + close + 1;
                if pattern[end..].starts_with('.') {
                    end += 1;
                }
            }
        }
        return end;
    }
    let mut unit_len = 0usize;
    for ch in rest.chars() {
        if !ch.is_ascii() && ch.is_alphabetic() {
            unit_len += ch.len_utf8();
        } else {
            break;
        }
    }
    if unit_len > 0 {
        end += unit_len;
        if pattern[end..].starts_with('.') {
            end += 1;
        }
    }
    end
}

fn build_formatter(layout: Layout, locale: &NSLocale) -> Option<Retained<NSDateFormatter>> {
    let formatter = NSDateFormatter::new();
    formatter.setLocale(Some(locale));
    // Times arrive as wall-clock seconds already moved by the local UTC offset, so the
    // formatter reads them in UTC and writes the clock the user sees.
    formatter.setTimeZone(Some(&NSTimeZone::timeZoneForSecondsFromGMT(0)));
    let (date, time) = layout.styles();
    formatter.setDateStyle(date);
    formatter.setTimeStyle(time);
    match layout {
        Layout::DateTime(DateLength::Short) | Layout::Date(DateLength::Short) => {
            let pattern = formatter.dateFormat().to_string();
            let widened = widen_short_year(&pattern);
            if widened != pattern {
                formatter.setDateFormat(Some(&NSString::from_str(&widened)));
            }
        }
        Layout::MonthDay => {
            let pattern = formatter.dateFormat().to_string();
            let md = month_day_pattern(&pattern)?;
            formatter.setDateFormat(Some(&NSString::from_str(md)));
        }
        Layout::DateTime(DateLength::Long) | Layout::Date(DateLength::Long) | Layout::Time => {}
    }
    Some(formatter)
}

/// `wall_secs` (seconds since 1970 on the local wall clock: the Unix time plus the UTC offset
/// then) written as `layout` in the user's regional format.
#[expect(
    deprecated,
    reason = "NSLocale::regionCode requires macOS 14; macOS 13 remains supported"
)]
fn locale_region(locale: &NSLocale) -> Option<Retained<NSString>> {
    locale.countryCode()
}

fn formatter_locale(requested: Option<&str>, current: Retained<NSLocale>) -> Retained<NSLocale> {
    let Some(identifier) = requested else {
        return current;
    };
    let selected = NSLocale::localeWithLocaleIdentifier(&NSString::from_str(identifier));
    let same_region = locale_region(&selected)
        .is_none_or(|country| locale_region(&current).is_some_and(|value| value == country));
    let same_script = selected
        .scriptCode()
        .is_none_or(|script| current.scriptCode().is_some_and(|value| value == script));
    if selected.languageCode() == current.languageCode() && same_region && same_script {
        // Keep native regional overrides when the app requests the same language/variant.
        current
    } else {
        selected
    }
}

fn format(layout: Layout, wall_secs: i64, locale: Option<&str>) -> Option<String> {
    watch_locale_changes();
    let generation = LOCALE_GENERATION.load(Ordering::Acquire);
    FORMATTERS.with_borrow_mut(|cache| {
        if cache.generation != generation || cache.locale.as_deref() != locale {
            *cache = Formatters {
                generation,
                locale: locale.map(str::to_owned),
                ..Formatters::default()
            };
        }
        if let Some(text) = cache.texts.get(&(layout, wall_secs)) {
            return Some(text.clone());
        }
        let text = autoreleasepool(|_| {
            let formatter = cache
                .by_layout
                .entry(layout)
                .or_insert_with(|| {
                    build_formatter(layout, &formatter_locale(locale, NSLocale::currentLocale()))
                })
                .as_ref()?;
            let date = NSDate::dateWithTimeIntervalSince1970(wall_secs as f64);
            Some(formatter.stringFromDate(&date).to_string())
        })?;
        if text.is_empty() {
            return None;
        }
        if cache.texts.len() >= MEMO_LIMIT {
            cache.texts.clear();
        }
        cache.texts.insert((layout, wall_secs), text.clone());
        Some(text)
    })
}

/// The date and time of day at `wall_secs` in the user's regional format, in the order and
/// joined as the system writes them (`12/14/2026, 1:36 AM`, `14.12.2026, 01:36`).
/// `locale` selects an app language; `None` follows the system region.
pub fn date_time(wall_secs: i64, length: DateLength, locale: Option<&str>) -> Option<String> {
    format(Layout::DateTime(length), wall_secs, locale)
}

/// The date at `wall_secs` in the user's regional format.
pub fn date(wall_secs: i64, length: DateLength, locale: Option<&str>) -> Option<String> {
    format(Layout::Date(length), wall_secs, locale)
}

/// The month and day at `wall_secs` in the user's short regional date order, without the year
/// (`04.12.`, `12/4`, `04/12`, `12/04`).
pub fn month_day(wall_secs: i64, locale: Option<&str>) -> Option<String> {
    format(Layout::MonthDay, wall_secs, locale)
}

/// The time of day at `wall_secs` in the user's time pattern: their 12 or 24 hour clock, and
/// the seconds when a custom pattern of theirs shows them.
pub fn time_of_day(wall_secs: i64, locale: Option<&str>) -> Option<String> {
    format(Layout::Time, wall_secs, locale)
}

/// The language identifiers the user ordered in System Settings, most preferred first
/// (`th-TH`, `zh-Hant-TW`, `en-US`).
pub fn preferred_languages() -> Vec<String> {
    autoreleasepool(|_| {
        NSLocale::preferredLanguages()
            .iter()
            .map(|language| language.to_string())
            .collect()
    })
}

/// The language of the interface when the user chose none in the app: the first preferred
/// language ArkeX is translated into, in the order System Settings lists them.
pub fn system_display_locale() -> Option<&'static str> {
    crate::locale::first_display_locale(preferred_languages().iter().map(String::as_str))
}

/// UI language: `ARKE_LANG` wins, otherwise the system's preferred language, or English when
/// ArkeX has no translation for any of them.
pub fn ui_locale() -> String {
    if let Ok(lang) = std::env::var("ARKE_LANG") {
        return lang;
    }
    system_display_locale().unwrap_or("en").to_owned()
}

/// The user's regional format as a locale name (`en-JP`, `th-TH`), which can differ from the
/// interface language; empty when it can't be read.
pub fn user_locale_name() -> String {
    let identifier = autoreleasepool(|_| NSLocale::currentLocale().localeIdentifier().to_string());
    locale_name(&identifier)
}

/// A Foundation locale identifier (`th_TH@calendar=buddhist`) as a locale name (`th-TH`).
fn locale_name(identifier: &str) -> String {
    let base = identifier.split('@').next().unwrap_or_default();
    base.replace('_', "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `wall_secs` for a civil time, so the expectations read as dates.
    fn wall(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
        arke_core::time::days_from_civil(year, month, day) * 86_400
            + hour * 3600
            + minute * 60
            + second
    }

    fn written(identifier: &str, layout: Layout, wall_secs: i64) -> String {
        let locale = NSLocale::localeWithLocaleIdentifier(&NSString::from_str(identifier));
        let formatter = build_formatter(layout, &locale).unwrap();
        formatter
            .stringFromDate(&NSDate::dateWithTimeIntervalSince1970(wall_secs as f64))
            .to_string()
    }

    #[test]
    fn month_day_pattern_strips_year_and_preserves_regional_order() {
        for (pattern, want) in [
            ("dd.MM.yy", Some("dd.MM.")),
            ("d. M. yy", Some("d. M.")),
            ("M/d/yy", Some("M/d")),
            ("dd/MM/y", Some("dd/MM")),
            ("dd'/'MM'/'yyyy", Some("dd'/'MM")),
            ("y/MM/dd", Some("MM/dd")),
            ("yyyy-MM-dd", Some("MM-dd")),
            ("yyyy. MM. dd.", Some("MM. dd.")),
            ("dd.LL.yyyy", Some("dd.LL.")),
            ("yyyy年M月d日", Some("M月d日")),
            ("y年M月d日", Some("M月d日")),
            ("yyyy'年'M'月'd'日'", Some("M'月'd'日'")),
            ("yyyy년 M월 d일", Some("M월 d일")),
            ("dd日MM月yyyy年", Some("dd日MM月")),
            ("dd'日'MM'月'yyyy'年'", Some("dd'日'MM'月'")),
            ("yyyy年M月d日 (E)", Some("M月d日")),
            ("d 'de' MMMM 'de' y", Some("d 'de' MMMM")),
            ("dd/yyyy/MM", None),
            ("yyyy'年'M'月'd'日", None),
            ("MM/yyyy", None),
            ("", None),
        ] {
            assert_eq!(month_day_pattern(pattern), want, "{pattern}");
        }
    }

    #[test]
    fn regional_month_day_follows_locale_order_without_year() {
        let dec_4 = wall(2026, 12, 4, 9, 5, 0);
        assert_eq!(written("en_US", Layout::MonthDay, dec_4), "12/4");
        assert_eq!(written("en_GB", Layout::MonthDay, dec_4), "04/12");
        assert_eq!(written("de_DE", Layout::MonthDay, dec_4), "04.12.");
        assert_eq!(written("ja_JP", Layout::MonthDay, dec_4), "12/04");
        let czech = written("cs_CZ", Layout::MonthDay, dec_4);
        assert!(
            czech == "04. 12." || czech == "4. 12." || czech == "04.12.",
            "unexpected cs_CZ month-day: {czech}"
        );

        // Exercise extracted custom ICU patterns directly through Foundation's NSDateFormatter.
        let render_custom = |locale_id: &str, custom_pattern: &str| -> Option<String> {
            let md = month_day_pattern(custom_pattern)?;
            let locale = NSLocale::localeWithLocaleIdentifier(&NSString::from_str(locale_id));
            let formatter = NSDateFormatter::new();
            formatter.setLocale(Some(&locale));
            formatter.setTimeZone(Some(&NSTimeZone::timeZoneForSecondsFromGMT(0)));
            formatter.setDateFormat(Some(&NSString::from_str(md)));
            Some(
                formatter
                    .stringFromDate(&NSDate::dateWithTimeIntervalSince1970(dec_4 as f64))
                    .to_string(),
            )
        };
        assert_eq!(
            render_custom("ja_JP", "yyyy年M月d日").as_deref(),
            Some("12月4日")
        );
        assert_eq!(
            render_custom("zh_CN", "yyyy'年'M'月'd'日'").as_deref(),
            Some("12月4日")
        );
        assert_eq!(
            render_custom("ko_KR", "yyyy년 M월 d일").as_deref(),
            Some("12월 4일")
        );
        assert_eq!(
            render_custom("zh_TW", "dd'日'MM'月'yyyy'年'").as_deref(),
            Some("04日12月")
        );
        assert_eq!(
            render_custom("de_DE", "dd.MM.yyyy").as_deref(),
            Some("04.12.")
        );
        assert_eq!(render_custom("en_US", "M/d/yyyy").as_deref(), Some("12/4"));
        assert_eq!(render_custom("en_US", "dd/yyyy/MM"), None);
    }

    #[test]
    fn a_short_year_is_widened_and_other_fields_are_kept() {
        assert_eq!(widen_short_year("M/d/yy, h:mm a"), "M/d/y, h:mm a");
        assert_eq!(widen_short_year("dd.MM.yy HH:mm"), "dd.MM.y HH:mm");
        assert_eq!(widen_short_year("y/MM/dd"), "y/MM/dd");
        assert_eq!(widen_short_year("yyyy-MM-dd"), "yyyy-MM-dd");
        assert_eq!(widen_short_year("d MMM yyy"), "d MMM yyy");
        assert_eq!(widen_short_year("d 'yy' yy"), "d 'yy' y");
        assert_eq!(widen_short_year("HH:mm:ss"), "HH:mm:ss");
    }

    #[test]
    fn locale_identifiers_become_locale_names() {
        assert_eq!(locale_name("th_TH@calendar=buddhist;numbers=thai"), "th-TH");
        assert_eq!(locale_name("en_JP"), "en-JP");
        assert_eq!(locale_name("zh-Hant_TW"), "zh-Hant-TW");
        assert_eq!(locale_name(""), "");
    }

    #[test]
    fn regional_dates_follow_the_locale_order_and_the_full_year() {
        let at = wall(2026, 12, 14, 13, 6, 9);
        let short = Layout::Date(DateLength::Short);
        assert_eq!(written("en_US", short, at), "12/14/2026");
        assert_eq!(written("en_GB", short, at), "14/12/2026");
        assert_eq!(written("de_DE", short, at), "14.12.2026");
        assert_eq!(written("ja_JP", short, at), "2026/12/14");
        let long = Layout::Date(DateLength::Long);
        assert_eq!(written("en_US", long, at), "December 14, 2026");
        assert_eq!(written("de_DE", long, at), "14. Dezember 2026");
    }

    #[test]
    fn the_clock_follows_the_locale_hour_cycle() {
        let afternoon = wall(2026, 12, 14, 13, 6, 9);
        let twelve_hour = written("en_US@hours=h12", Layout::Time, afternoon);
        assert!(twelve_hour.starts_with("1:06"), "{twelve_hour}");
        assert!(twelve_hour.contains("PM"), "{twelve_hour}");
        assert_eq!(written("en_US@hours=h23", Layout::Time, afternoon), "13:06");
        let forced_twelve = written("de_DE@hours=h12", Layout::Time, afternoon);
        assert!(forced_twelve.starts_with("1:06"), "{forced_twelve}");
        assert_eq!(written("de_DE", Layout::Time, afternoon), "13:06");
        assert_eq!(written("ja_JP", Layout::Time, afternoon), "13:06");
        // A time pattern the user customised with seconds keeps them: the formatter writes
        // what its pattern says.
        let locale = NSLocale::localeWithLocaleIdentifier(&NSString::from_str("de_DE"));
        let formatter = build_formatter(Layout::Time, &locale).unwrap();
        formatter.setDateFormat(Some(&NSString::from_str("HH:mm:ss")));
        let seconds = formatter
            .stringFromDate(&NSDate::dateWithTimeIntervalSince1970(afternoon as f64))
            .to_string();
        assert_eq!(seconds, "13:06:09");
    }

    #[test]
    fn a_combined_text_has_the_date_and_the_clock() {
        let at = wall(2026, 12, 14, 13, 6, 9);
        let combined = written("de_DE", Layout::DateTime(DateLength::Short), at);
        assert!(combined.starts_with("14.12.2026"), "{combined}");
        assert!(combined.ends_with("13:06"), "{combined}");
        let long = written("en_US", Layout::DateTime(DateLength::Long), at);
        assert!(long.starts_with("December 14, 2026"), "{long}");
        assert!(long.contains("1:06"), "{long}");
    }

    #[test]
    fn the_wall_clock_is_written_as_given_whatever_the_process_zone() {
        // Midnight and a day boundary neither move with the zone nor go through a calendar
        // shift: the offset is applied before the text is made.
        let at = wall(2026, 3, 8, 0, 0, 0);
        let text = written("de_DE", Layout::DateTime(DateLength::Short), at);
        assert!(text.starts_with("08.03.2026"), "{text}");
        assert!(text.ends_with("00:00"), "{text}");
    }

    #[test]
    fn the_current_formats_are_remembered_until_the_locale_changes() {
        let at = wall(2026, 12, 14, 13, 6, 9);
        let first = date_time(at, DateLength::Short, None).expect("the system formats a date");
        assert!(!first.is_empty());
        assert_eq!(
            date_time(at, DateLength::Short, None).as_deref(),
            Some(&*first)
        );
        assert!(FORMATTERS.with_borrow(|cache| {
            cache
                .texts
                .contains_key(&(Layout::DateTime(DateLength::Short), at))
        }));
        let before = LOCALE_GENERATION.load(Ordering::Acquire);
        // SAFETY: Foundation defines this immutable notification name constant.
        let name = unsafe { NSCurrentLocaleDidChangeNotification };
        // SAFETY: Posting a notification with no sender object on the default center is safe.
        unsafe {
            NSNotificationCenter::defaultCenter().postNotificationName_object(name, None);
        }
        assert!(LOCALE_GENERATION.load(Ordering::Acquire) > before);
        assert_eq!(
            date_time(at, DateLength::Short, None).as_deref(),
            Some(&*first)
        );
        assert_eq!(
            FORMATTERS.with_borrow(|cache| cache.generation),
            LOCALE_GENERATION.load(Ordering::Acquire)
        );
    }

    #[test]
    fn changing_the_requested_locale_replaces_cached_date_texts() {
        let at = wall(2026, 12, 14, 13, 6, 9);
        let english = date_time(at, DateLength::Long, Some("en")).unwrap();
        assert!(english.contains("December"), "{english}");
        let chinese = date_time(at, DateLength::Long, Some("zh-CN")).unwrap();
        assert!(
            chinese.contains('年') && chinese.contains('月'),
            "{chinese}"
        );
        let french = date_time(at, DateLength::Long, Some("fr")).unwrap();
        assert!(french.contains("décembre"), "{french}");
        assert_eq!(date_time(at, DateLength::Long, Some("en")), Some(english));
    }

    #[test]
    fn a_compatible_app_language_retains_the_native_regional_locale() {
        let current = NSLocale::localeWithLocaleIdentifier(&NSString::from_str("en_GB"));
        let identifier = current.localeIdentifier();
        assert_eq!(
            formatter_locale(Some("en"), current).localeIdentifier(),
            identifier
        );
        let current = NSLocale::localeWithLocaleIdentifier(&NSString::from_str("pt_PT"));
        let selected = formatter_locale(Some("pt-BR"), current);
        assert_eq!(locale_region(&selected).unwrap().to_string(), "BR");
    }

    #[test]
    fn the_system_reports_a_preferred_language_and_a_regional_locale() {
        assert!(!preferred_languages().is_empty());
        assert!(!user_locale_name().is_empty());
    }

    #[test]
    fn user_defaults_preferences_drive_hour_cycle_seconds_and_thai_language() {
        use objc2::runtime::AnyObject;
        use objc2_foundation::{NSArgumentDomain, NSArray, NSDictionary, NSNumber, NSUserDefaults};

        if let Ok(case) = std::env::var("ARKEX_TEST_MACOS_REGIONAL") {
            let defaults = NSUserDefaults::standardUserDefaults();
            let set_domain = |keys: &[&NSString], vals: &[&AnyObject]| {
                let dict = NSDictionary::<NSString, AnyObject>::from_slices(keys, vals);
                // SAFETY: Foundation defines this immutable defaults domain name.
                let domain = unsafe { NSArgumentDomain };
                // SAFETY: `dict` holds valid Foundation property-list values for `NSArgumentDomain`.
                unsafe { defaults.setVolatileDomain_forName(&dict, domain) };
            };
            let at = wall(2026, 12, 14, 13, 6, 9);
            match case.as_str() {
                "force-24h" => {
                    let k_locale = NSString::from_str("AppleLocale");
                    let k_24 = NSString::from_str("AppleICUForce24HourTime");
                    let v_locale = NSString::from_str("en_US");
                    let v_true = NSNumber::new_bool(true);
                    set_domain(&[&k_locale, &k_24], &[&v_locale, &v_true]);
                    assert_eq!(user_locale_name(), "en-US");
                    assert_eq!(time_of_day(at, None).as_deref(), Some("13:06"));
                    let short = date_time(at, DateLength::Short, None).unwrap();
                    assert!(short.contains("12/14/2026"), "{short}");
                    assert!(short.contains("13:06"), "{short}");
                }
                "force-12h" => {
                    let k_locale = NSString::from_str("AppleLocale");
                    let k_12 = NSString::from_str("AppleICUForce12HourTime");
                    let v_locale = NSString::from_str("de_DE");
                    let v_true = NSNumber::new_bool(true);
                    set_domain(&[&k_locale, &k_12], &[&v_locale, &v_true]);
                    let clock = time_of_day(at, None).unwrap();
                    assert!(clock.starts_with("1:06"), "{clock}");
                    let short = date_time(at, DateLength::Short, None).unwrap();
                    assert!(short.contains("14.12.2026"), "{short}");
                    assert!(short.contains("1:06"), "{short}");
                }
                "custom-seconds" => {
                    let k_locale = NSString::from_str("AppleLocale");
                    let k_time = NSString::from_str("AppleICUTimeFormatStrings");
                    let v_locale = NSString::from_str("en_US");
                    let k_short = NSString::from_str("1");
                    let v_pattern = NSString::from_str("HH:mm:ss");
                    let patterns = NSDictionary::<NSString, NSString>::from_slices(
                        &[&*k_short],
                        &[&*v_pattern],
                    );
                    set_domain(&[&k_locale, &k_time], &[&v_locale, &patterns]);
                    assert_eq!(time_of_day(at, None).as_deref(), Some("13:06:09"));
                    let short = date_time(at, DateLength::Short, None).unwrap();
                    assert!(short.contains("12/14/2026"), "{short}");
                    assert!(short.contains("13:06:09"), "{short}");
                    let long = date_time(at, DateLength::Long, None).unwrap();
                    assert!(long.contains("December 14, 2026"), "{long}");
                    assert!(long.contains("13:06:09"), "{long}");
                }
                "thai-preferred" => {
                    let k_langs = NSString::from_str("AppleLanguages");
                    let k_locale = NSString::from_str("AppleLocale");
                    let langs = NSArray::from_slice(&[
                        &*NSString::from_str("nl-NL"),
                        &*NSString::from_str("th-TH"),
                        &*NSString::from_str("en-US"),
                    ]);
                    let v_locale = NSString::from_str("th_TH");
                    set_domain(&[&k_langs, &k_locale], &[&langs, &v_locale]);
                    assert_eq!(system_display_locale(), Some("th"));
                    assert_eq!(ui_locale(), "th");
                    assert_eq!(user_locale_name(), "th-TH");
                    let short = date(at, DateLength::Short, None).unwrap();
                    assert!(short.contains("2569") || short.contains("2026"), "{short}");
                    let long = date_time(at, DateLength::Long, None).unwrap();
                    assert!(!long.is_empty());
                }
                other => panic!("unexpected regional test case: {other}"),
            }
            return;
        }

        for case in ["force-24h", "force-12h", "custom-seconds", "thai-preferred"] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "macos::regional::tests::user_defaults_preferences_drive_hour_cycle_seconds_and_thai_language",
                ])
                .env_remove("ARKE_LANG")
                .env("ARKEX_TEST_MACOS_REGIONAL", case)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{case}: {}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}
