//! Points in time as .NET `DateTime` ticks (100 ns since 0001-01-01), the unit the C# app
//! stored in settings, state and event keys. JSON text matches System.Text.Json's output, so
//! files written by either app read in the other.

use std::fmt;
use std::sync::atomic::{AtomicI64, Ordering};

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::SystemInformation::{GetSystemTimePreciseAsFileTime, GetTickCount64};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime};

pub const TICKS_PER_MS: i64 = 10_000;
pub const TICKS_PER_SECOND: i64 = 10_000_000;
pub const TICKS_PER_MINUTE: i64 = 60 * TICKS_PER_SECOND;
pub const TICKS_PER_HOUR: i64 = 60 * TICKS_PER_MINUTE;
pub const TICKS_PER_DAY: i64 = 24 * TICKS_PER_HOUR;
/// Ticks from 0001-01-01 to 1601-01-01, the FILETIME epoch.
const FILETIME_EPOCH: i64 = 504_911_232_000_000_000;
const MAX_TICKS: i64 = 3_155_378_975_999_999_999;

static PINNED_TICKS: AtomicI64 = AtomicI64::new(0);

/// The app's notion of "now". Demo mode, the screen harness and tests pin it so every render and
/// every formatted date is the same from run to run.
pub fn now() -> UtcTime {
    match PINNED_TICKS.load(Ordering::Relaxed) {
        0 => UtcTime::now(),
        ticks => UtcTime(ticks),
    }
}

pub fn is_pinned() -> bool {
    PINNED_TICKS.load(Ordering::Relaxed) != 0
}

/// When Windows last started. `None` while the clock is pinned: renders must not depend on the PC.
pub fn last_start() -> Option<UtcTime> {
    (!is_pinned()).then(|| UtcTime::now().add_ticks(-(unsafe { GetTickCount64() } as i64) * TICKS_PER_MS))
}

/// Pins "now" to a UTC moment; `None` returns to the real clock.
pub fn pin(utc: Option<UtcTime>) {
    PINNED_TICKS.store(utc.map_or(0, |t| t.0.max(1)), Ordering::Relaxed);
}

/// A UTC moment. `UtcTime::MIN` (0001-01-01) is C#'s `default(DateTime)`, used as "never".
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct UtcTime(pub i64);

/// A wall-clock moment in the local time zone, for display and for "today"/"this hour" logic.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct LocalTime(pub i64);

/// Calendar fields of a tick count.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Parts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Ticks within the second (0..10_000_000).
    pub fraction: u32,
    /// 0 = Sunday, as .NET's DayOfWeek.
    pub weekday: u32,
}

impl UtcTime {
    pub const MIN: UtcTime = UtcTime(0);

    pub fn now() -> Self {
        let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        unsafe { GetSystemTimePreciseAsFileTime(&mut ft) };
        Self::from_filetime(filetime_u64(ft))
    }

    pub fn from_filetime(filetime: u64) -> Self {
        Self((filetime as i64).saturating_add(FILETIME_EPOCH))
    }

    pub fn to_filetime(self) -> u64 {
        (self.0 - FILETIME_EPOCH).max(0) as u64
    }

    pub fn is_min(self) -> bool {
        self.0 == 0
    }

    pub fn ticks(self) -> i64 {
        self.0
    }

    pub fn add_ticks(self, ticks: i64) -> Self {
        Self(self.0.saturating_add(ticks).clamp(0, MAX_TICKS))
    }

    pub fn add_seconds(self, seconds: f64) -> Self {
        self.add_ticks((seconds * TICKS_PER_SECOND as f64) as i64)
    }

    pub fn add_minutes(self, minutes: f64) -> Self {
        self.add_ticks((minutes * TICKS_PER_MINUTE as f64) as i64)
    }

    pub fn add_hours(self, hours: f64) -> Self {
        self.add_ticks((hours * TICKS_PER_HOUR as f64) as i64)
    }

    pub fn add_days(self, days: f64) -> Self {
        self.add_ticks((days * TICKS_PER_DAY as f64) as i64)
    }

    /// Seconds from `earlier` to `self` (negative when `self` is earlier).
    pub fn seconds_since(self, earlier: UtcTime) -> f64 {
        (self.0 - earlier.0) as f64 / TICKS_PER_SECOND as f64
    }

    pub fn parts(self) -> Parts {
        parts_of(self.0)
    }

    pub fn from_parts(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Self {
        Self(ticks_of(year, month, day, hour, minute, second, 0))
    }

    /// The same moment in the local time zone, with the daylight saving rule of that date.
    pub fn to_local(self) -> LocalTime {
        if self.0 < FILETIME_EPOCH {
            return LocalTime(self.0);
        }
        let utc = filetime_to_system(self.to_filetime());
        let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
        if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0 {
            return LocalTime(self.0);
        }
        let fraction = self.0 % TICKS_PER_MS;
        LocalTime(system_to_ticks(&local) + fraction)
    }

    /// System.Text.Json's text: `0001-01-01T00:00:00` for MIN, otherwise UTC with a `Z` and the
    /// fraction of a second without trailing zeros.
    pub fn to_json_text(self) -> String {
        if self.0 == 0 {
            return "0001-01-01T00:00:00".to_string();
        }
        let mut text = iso_text(self.0);
        text.push('Z');
        text
    }

    /// Parses ISO 8601 as System.Text.Json writes it: an optional fraction of up to 7 digits and an
    /// optional `Z` or offset. Text without either counts as UTC, as the C# app compared it.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let bytes = text.as_bytes();
        let num = |range: std::ops::Range<usize>| -> Option<u32> {
            let part = text.get(range)?;
            if part.bytes().all(|b| b.is_ascii_digit()) { part.parse().ok() } else { None }
        };
        if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let (year, month, day) = (num(0..4)? as i32, num(5..7)?, num(8..10)?);
        let (mut hour, mut minute, mut second, mut fraction) = (0, 0, 0, 0u32);
        let mut index = 10;
        if bytes.len() > 10 {
            if bytes[10] != b'T' && bytes[10] != b' ' {
                return None;
            }
            hour = num(11..13)?;
            if bytes.get(13) != Some(&b':') {
                return None;
            }
            minute = num(14..16)?;
            index = 16;
            if bytes.get(16) == Some(&b':') {
                second = num(17..19)?;
                index = 19;
                if bytes.get(19) == Some(&b'.') {
                    let start = 20;
                    let mut end = start;
                    while end < bytes.len() && bytes[end].is_ascii_digit() {
                        end += 1;
                    }
                    if end == start {
                        return None;
                    }
                    let digits = &text[start..end.min(start + 7)];
                    fraction = digits.parse::<u32>().ok()? * 10u32.pow(7 - digits.len() as u32);
                    index = end;
                }
            }
        }
        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let mut ticks = ticks_of(year, month, day, hour, minute, second, fraction);
        let rest = &text[index..];
        match rest.as_bytes().first() {
            None | Some(b'Z') | Some(b'z') if rest.len() <= 1 => {}
            Some(sign @ (b'+' | b'-')) => {
                let offset = rest.get(1..)?;
                let part = |range: std::ops::Range<usize>| offset.get(range)?.parse::<i64>().ok();
                let (oh, om) = match offset.len() {
                    5 if offset.as_bytes()[2] == b':' => (part(0..2)?, part(3..5)?),
                    4 => (part(0..2)?, part(2..4)?),
                    2 => (part(0..2)?, 0),
                    _ => return None,
                };
                let shift = oh * TICKS_PER_HOUR + om * TICKS_PER_MINUTE;
                ticks += if *sign == b'+' { -shift } else { shift };
            }
            _ => return None,
        }
        (0..=MAX_TICKS).contains(&ticks).then_some(UtcTime(ticks))
    }
}

impl LocalTime {
    /// Local "now", following a pinned clock.
    pub fn now() -> Self {
        now().to_local()
    }

    pub fn parts(self) -> Parts {
        parts_of(self.0)
    }

    pub fn from_parts(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Self {
        Self(ticks_of(year, month, day, hour, minute, second, 0))
    }

    /// Midnight at the start of this local day.
    pub fn date(self) -> LocalTime {
        LocalTime(self.0 - self.0.rem_euclid(TICKS_PER_DAY))
    }

    pub fn add_ticks(self, ticks: i64) -> Self {
        Self(self.0.saturating_add(ticks).clamp(0, MAX_TICKS))
    }

    pub fn add_days(self, days: i64) -> Self {
        self.add_ticks(days * TICKS_PER_DAY)
    }

    /// Minutes after local midnight.
    pub fn minute_of_day(self) -> u32 {
        (self.0.rem_euclid(TICKS_PER_DAY) / TICKS_PER_MINUTE) as u32
    }

    /// The UTC moment of this wall-clock time (an ambiguous or skipped hour resolves as Windows does).
    pub fn to_utc(self) -> UtcTime {
        if self.0 < FILETIME_EPOCH + TICKS_PER_DAY {
            return UtcTime(self.0);
        }
        let local = filetime_to_system((self.0 - FILETIME_EPOCH) as u64);
        let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
        if unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) } == 0 {
            return UtcTime(self.0);
        }
        UtcTime(system_to_ticks(&utc) + self.0 % TICKS_PER_MS)
    }
}

/// When each of the `count` local days up to and including `last` began, oldest first, and then when
/// the day after it begins. With these, telling the day of a moment needs no conversion.
pub fn day_starts(last: LocalTime, count: usize) -> Vec<UtcTime> {
    let first = last.date().add_days(1 - count as i64);
    (0..=count as i64).map(|day| start_of_day(first.add_days(day))).collect()
}

/// The first moment of a local day (given by its midnight). In a zone that changes its clocks at
/// midnight there can be a day without one, which begins later.
fn start_of_day(day: LocalTime) -> UtcTime {
    let began = |moment: UtcTime| moment.to_local() >= day;
    let midnight = day.to_utc();
    if began(midnight) && !began(midnight.add_ticks(-1)) {
        return midnight;
    }
    let (mut before, mut after) = (midnight.add_ticks(-TICKS_PER_DAY), midnight.add_ticks(TICKS_PER_DAY));
    while after.0 - before.0 > 1 {
        let middle = UtcTime(before.0 + (after.0 - before.0) / 2);
        if began(middle) { after = middle } else { before = middle }
    }
    after
}

fn filetime_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

fn filetime_to_system(filetime: u64) -> SYSTEMTIME {
    let ft = FILETIME { dwLowDateTime: filetime as u32, dwHighDateTime: (filetime >> 32) as u32 };
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { FileTimeToSystemTime(&ft, &mut st) };
    st
}

fn system_to_ticks(st: &SYSTEMTIME) -> i64 {
    let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    unsafe { SystemTimeToFileTime(st, &mut ft) };
    filetime_u64(ft) as i64 + FILETIME_EPOCH
}

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days from 0001-01-01 to the given date (proleptic Gregorian, as .NET).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = (year - 1) as i64;
    let mut days = y * 365 + y / 4 - y / 100 + y / 400;
    for m in 1..month {
        days += days_in_month(year, m) as i64;
    }
    days + day as i64 - 1
}

fn ticks_of(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32, fraction: u32) -> i64 {
    days_from_civil(year, month, day) * TICKS_PER_DAY
        + hour as i64 * TICKS_PER_HOUR
        + minute as i64 * TICKS_PER_MINUTE
        + second as i64 * TICKS_PER_SECOND
        + fraction as i64
}

fn parts_of(ticks: i64) -> Parts {
    let ticks = ticks.clamp(0, MAX_TICKS);
    let days = ticks / TICKS_PER_DAY;
    let in_day = ticks % TICKS_PER_DAY;
    // 400-, 100-, 4- and 1-year cycles, as .NET's GetDatePart.
    let mut n = days;
    let y400 = n / 146_097;
    n -= y400 * 146_097;
    let mut y100 = n / 36_524;
    if y100 == 4 {
        y100 = 3;
    }
    n -= y100 * 36_524;
    let y4 = n / 1_461;
    n -= y4 * 1_461;
    let mut y1 = n / 365;
    if y1 == 4 {
        y1 = 3;
    }
    n -= y1 * 365;
    let year = (y400 * 400 + y100 * 100 + y4 * 4 + y1 + 1) as i32;
    let mut month = 1;
    let mut day_index = n as u32;
    while day_index >= days_in_month(year, month) {
        day_index -= days_in_month(year, month);
        month += 1;
    }
    Parts {
        year,
        month,
        day: day_index + 1,
        hour: (in_day / TICKS_PER_HOUR) as u32,
        minute: (in_day % TICKS_PER_HOUR / TICKS_PER_MINUTE) as u32,
        second: (in_day % TICKS_PER_MINUTE / TICKS_PER_SECOND) as u32,
        fraction: (in_day % TICKS_PER_SECOND) as u32,
        // 0001-01-01 was a Monday.
        weekday: ((days + 1) % 7) as u32,
    }
}

fn iso_text(ticks: i64) -> String {
    let p = parts_of(ticks);
    let mut text = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", p.year, p.month, p.day, p.hour, p.minute, p.second);
    if p.fraction != 0 {
        let digits = format!("{:07}", p.fraction);
        text.push('.');
        text.push_str(digits.trim_end_matches('0'));
    }
    text
}

impl fmt::Display for UtcTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_json_text())
    }
}

impl Serialize for UtcTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_json_text())
    }
}

impl<'de> Deserialize<'de> for UtcTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TimeVisitor;
        impl Visitor<'_> for TimeVisitor {
            type Value = UtcTime;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an ISO 8601 date and time")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<UtcTime, E> {
                UtcTime::parse(value).ok_or_else(|| E::custom(format!("invalid date and time: {value}")))
            }
            fn visit_unit<E: de::Error>(self) -> Result<UtcTime, E> {
                Ok(UtcTime::MIN)
            }
        }
        deserializer.deserialize_any(TimeVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_starts_agree_with_the_conversion_of_every_moment() {
        // More than a year, so both clock changes are in it wherever there are any.
        let today = UtcTime::from_parts(2026, 12, 26, 20, 15, 0).to_local();
        let starts = day_starts(today, 400);
        assert_eq!(starts.len(), 401);
        assert!(starts.windows(2).all(|pair| pair[0] < pair[1]));
        let check = |moment: UtcTime| {
            let days_ago = (today.date().0 - moment.to_local().date().0) / TICKS_PER_DAY;
            assert_eq!(starts.partition_point(|start| *start <= moment) as i64, (400 - days_ago).clamp(0, 401), "{}", moment.to_json_text());
        };
        for half_hour in 0..402 * 48 {
            check(starts[400].add_minutes(47.0 - 30.0 * half_hour as f64));
        }
        for &start in &starts {
            check(start);
            check(start.add_ticks(-1));
        }
        assert_eq!(day_starts(today, 0), [starts[400]]);
    }

    #[test]
    fn json_text_matches_system_text_json() {
        assert_eq!(UtcTime::MIN.to_json_text(), "0001-01-01T00:00:00");
        let t = UtcTime::parse("2026-11-17T22:38:03.845971Z").unwrap();
        assert_eq!(t.to_json_text(), "2026-11-17T22:38:03.845971Z");
        let whole = UtcTime::parse("2026-11-17T02:45:31Z").unwrap();
        assert_eq!(whole.to_json_text(), "2026-11-17T02:45:31Z");
        assert_eq!(UtcTime::parse("0001-01-01T00:00:00"), Some(UtcTime::MIN));
    }

    #[test]
    fn ticks_match_dotnet() {
        // The C# app wrote this key for an event at 2026-11-17T22:38:03.8459710Z.
        let t = UtcTime::parse("2026-11-17T22:38:03.845971Z").unwrap();
        assert_eq!(t.0, 639_305_518_838_459_710);
        let p = t.parts();
        assert_eq!((p.year, p.month, p.day, p.hour, p.minute, p.second, p.weekday), (2026, 11, 17, 22, 38, 3, 2));
    }

    #[test]
    fn offsets_convert_to_utc() {
        let a = UtcTime::parse("2026-01-02T03:04:05+02:00").unwrap();
        assert_eq!(a, UtcTime::parse("2026-01-02T01:04:05Z").unwrap());
        assert!(UtcTime::parse("2026-13-02T03:04:05Z").is_none());
        assert_eq!(UtcTime::parse("2026-01-02T03:04:05-0130"), UtcTime::parse("2026-01-02T04:34:05Z"));
        assert!(UtcTime::parse("nonsense").is_none());
        // Damaged text: a character where the offset's digits belong, or anywhere else.
        for text in ["2026-01-02T03:04:05+漢1", "2026-01-02T03:04:05+漢字", "2026-01-02T03:04:05.漢", "2026-01-02漢", "漢字漢字漢字", "2026-漢1-02"] {
            assert!(UtcTime::parse(text).is_none(), "{text}");
        }
    }

    #[test]
    fn calendar_round_trips() {
        for &(y, m, d) in &[(1, 1, 1), (1600, 2, 29), (2000, 2, 29), (2024, 12, 31), (9999, 12, 31)] {
            let p = UtcTime::from_parts(y, m, d, 13, 14, 15).parts();
            assert_eq!((p.year, p.month, p.day, p.hour, p.minute, p.second), (y, m, d, 13, 14, 15));
        }
    }

    #[test]
    fn filetime_round_trips() {
        let now = UtcTime::now();
        assert_eq!(UtcTime::from_filetime(now.to_filetime()), now);
        assert!(now.parts().year >= 2026);
    }
}
