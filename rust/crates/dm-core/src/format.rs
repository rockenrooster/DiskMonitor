//! Human-readable formatting shared by the UI and notifications, with the user's regional
//! settings (number separators, time and date patterns, day and month names) as .NET's
//! CurrentCulture formatted them in the C# app.

use std::sync::OnceLock;

use windows_sys::Win32::Globalization::{
    GetLocaleInfoEx, LOCALE_S1159, LOCALE_S2359, LOCALE_SABBREVDAYNAME1, LOCALE_SABBREVMONTHNAME1, LOCALE_SDAYNAME1, LOCALE_SDECIMAL, LOCALE_SGROUPING,
    LOCALE_SLONGDATE, LOCALE_SMONTHNAME1, LOCALE_SSHORTTIME, LOCALE_STHOUSAND, LOCALE_STIMEFORMAT,
};

use crate::strings;
use crate::time::{self, LocalTime, TICKS_PER_DAY, UtcTime};
use crate::win::from_wide_nul;

/// The user's regional formats.
pub struct Culture {
    pub decimal: String,
    pub group: String,
    /// Group sizes from the right, for example [3] or [3, 2]; the last repeats; 0 ends grouping.
    pub grouping: Vec<u32>,
    pub short_time: String,
    pub long_time: String,
    pub long_date: String,
    pub am: String,
    pub pm: String,
    /// Sunday first, as .NET's DayOfWeek.
    pub day_names: [String; 7],
    pub abbreviated_day_names: [String; 7],
    pub month_names: [String; 12],
    pub abbreviated_month_names: [String; 12],
}

fn locale_text(kind: u32) -> Option<String> {
    let mut buffer = [0u16; 128];
    let length = unsafe { GetLocaleInfoEx(std::ptr::null(), kind, buffer.as_mut_ptr(), buffer.len() as i32) };
    (length > 0).then(|| from_wide_nul(&buffer))
}

impl Culture {
    /// .NET's invariant culture, for tests and as the fallback for unreadable values.
    pub fn invariant() -> Culture {
        let days = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        let months = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        Culture {
            decimal: ".".into(),
            group: ",".into(),
            grouping: vec![3],
            short_time: "HH:mm".into(),
            long_time: "HH:mm:ss".into(),
            long_date: "dddd, dd MMMM yyyy".into(),
            am: "AM".into(),
            pm: "PM".into(),
            day_names: days.map(String::from),
            abbreviated_day_names: days.map(|d| d[..3].to_string()),
            month_names: months.map(String::from),
            abbreviated_month_names: months.map(|m| m[..3].to_string()),
        }
    }

    fn user() -> Culture {
        let base = Culture::invariant();
        let text = |kind: u32, fallback: &str| locale_text(kind).unwrap_or_else(|| fallback.to_string());
        // NLS numbers names from Monday; .NET from Sunday.
        let day = |first: u32, i: usize, fallback: &str| locale_text(first + ((i + 6) % 7) as u32).unwrap_or_else(|| fallback.to_string());
        Culture {
            decimal: text(LOCALE_SDECIMAL, &base.decimal),
            group: text(LOCALE_STHOUSAND, &base.group),
            grouping: locale_text(LOCALE_SGROUPING)
                .map(|g| g.split(';').filter_map(|part| part.trim().parse().ok()).collect::<Vec<u32>>())
                .filter(|g| !g.is_empty())
                .unwrap_or(base.grouping.clone()),
            short_time: text(LOCALE_SSHORTTIME, &base.short_time),
            long_time: text(LOCALE_STIMEFORMAT, &base.long_time),
            long_date: text(LOCALE_SLONGDATE, &base.long_date),
            am: text(LOCALE_S1159, &base.am),
            pm: text(LOCALE_S2359, &base.pm),
            day_names: std::array::from_fn(|i| day(LOCALE_SDAYNAME1, i, &base.day_names[i])),
            abbreviated_day_names: std::array::from_fn(|i| day(LOCALE_SABBREVDAYNAME1, i, &base.abbreviated_day_names[i])),
            month_names: std::array::from_fn(|i| text(LOCALE_SMONTHNAME1 + i as u32, &base.month_names[i])),
            abbreviated_month_names: std::array::from_fn(|i| text(LOCALE_SABBREVMONTHNAME1 + i as u32, &base.abbreviated_month_names[i])),
        }
    }
}

static CULTURE: OnceLock<Culture> = OnceLock::new();

pub fn culture() -> &'static Culture {
    CULTURE.get_or_init(|| if cfg!(test) { Culture::invariant() } else { Culture::user() })
}

/// Uses `culture` instead of the user's (screen renders that must match from PC to PC).
pub fn set_culture(culture: Culture) -> bool {
    CULTURE.set(culture).is_ok()
}

// --- numbers -------------------------------------------------------------------------------------

/// `value.ToString("0.0…")` with `decimals` digits as .NET formats a double: 15 significant
/// digits, then rounded half away from zero.
pub fn fixed(value: f64, decimals: usize) -> String {
    let c = culture();
    let (integer, fraction) = round_digits(value.abs(), decimals);
    let mut text = String::new();
    if value < 0.0 && (integer.bytes().any(|b| b != b'0') || fraction.bytes().any(|b| b != b'0')) {
        text.push('-');
    }
    text.push_str(&integer);
    if decimals > 0 {
        text.push_str(&c.decimal);
        text.push_str(&fraction);
    }
    text
}

fn round_digits(value: f64, decimals: usize) -> (String, String) {
    if !value.is_finite() {
        return ("0".into(), "0".repeat(decimals));
    }
    let scientific = format!("{value:.14e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or(("0", "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let mut digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
    let mut point = exponent + 1; // digits before the decimal point
    let keep = point + decimals as i32;
    if keep < 0 {
        return ("0".into(), "0".repeat(decimals));
    }
    let keep = keep as usize;
    if keep < digits.len() {
        let round_up = digits[keep] >= 5;
        digits.truncate(keep);
        if round_up {
            let mut i = keep;
            loop {
                if i == 0 {
                    digits.insert(0, 1);
                    point += 1;
                    break;
                }
                i -= 1;
                if digits[i] == 9 {
                    digits[i] = 0;
                } else {
                    digits[i] += 1;
                    break;
                }
            }
        }
    }
    let digit = |i: i32| -> char { if i >= 0 && (i as usize) < digits.len() { (b'0' + digits[i as usize]) as char } else { '0' } };
    let integer: String = if point <= 0 { "0".into() } else { (0..point).map(digit).collect() };
    let fraction: String = (point..point + decimals as i32).map(digit).collect();
    (integer, fraction)
}

/// Inserts the culture's group separators into a string of digits.
fn group_digits(digits: &str) -> String {
    let c = culture();
    let bytes: Vec<char> = digits.chars().collect();
    let mut groups: Vec<String> = Vec::new();
    let mut end = bytes.len();
    let mut sizes = c.grouping.iter().copied();
    let mut size = sizes.next().unwrap_or(3);
    while end > 0 {
        if size == 0 {
            groups.push(bytes[..end].iter().collect());
            break;
        }
        let start = end.saturating_sub(size as usize);
        groups.push(bytes[start..end].iter().collect());
        end = start;
        if let Some(next) = sizes.next() {
            size = next;
        }
    }
    groups.reverse();
    groups.join(&c.group)
}

/// Culture grouping: "12,507".
pub fn number(value: i64) -> String {
    let grouped = group_digits(&value.unsigned_abs().to_string());
    if value < 0 { format!("-{grouped}") } else { grouped }
}

/// Binary units, one decimal from MB up, none for bytes and KB: "412 KB", "31.2 MB", "1.8 TB".
pub fn size(bytes: f64) -> String {
    let mut bytes = if bytes.is_nan() || bytes < 0.0 { 0.0 } else { bytes };
    let units = strings::SIZE_UNITS;
    let mut unit = 0;
    while bytes >= 1024.0 && unit < units.len() - 1 {
        bytes /= 1024.0;
        unit += 1;
    }
    // Rounding can carry into the next unit ("1024.0 KB"); move up instead.
    if unit >= 2 && round_away(bytes, 1) >= 1024.0 && unit < units.len() - 1 {
        bytes /= 1024.0;
        unit += 1;
    } else if unit < 2 && bytes.round_ties_even() >= 1024.0 && unit < units.len() - 1 {
        bytes /= 1024.0;
        unit += 1;
    }
    let text = if unit < 2 { fixed(bytes.round_ties_even(), 0) } else { fixed(bytes, 1) };
    format!("{text} {}", units[unit])
}

/// Math.Round(value, digits) (half to even, as .NET's default).
fn round_away(value: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (value * scale).round_ties_even() / scale
}

/// Whole percent: "97%".
pub fn percent(value: f64) -> String {
    format!("{}%", fixed(value.round_ties_even(), 0))
}

/// Whole degrees: "41 °C".
pub fn temperature(celsius: f64) -> String {
    format!("{}{}", fixed(celsius.round_ties_even(), 0), strings::DEGREES_SUFFIX)
}

/// "1 event", "12,507 events".
pub fn count(value: i64, singular: &str, plural: &str) -> String {
    if value == 1 { format!("1 {singular}") } else { format!("{} {plural}", number(value)) }
}

// --- dates and times -----------------------------------------------------------------------------

/// Formats a local time with a .NET custom date and time pattern.
pub fn pattern(local: LocalTime, pattern: &str) -> String {
    let c = culture();
    let p = local.parts();
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let mut run = 1;
        while i + run < chars.len() && chars[i + run] == ch {
            run += 1;
        }
        match ch {
            'd' => match run {
                1 => out.push_str(&p.day.to_string()),
                2 => out.push_str(&format!("{:02}", p.day)),
                3 => out.push_str(&c.abbreviated_day_names[p.weekday as usize]),
                _ => out.push_str(&c.day_names[p.weekday as usize]),
            },
            'M' => match run {
                1 => out.push_str(&p.month.to_string()),
                2 => out.push_str(&format!("{:02}", p.month)),
                3 => out.push_str(&c.abbreviated_month_names[p.month as usize - 1]),
                _ => out.push_str(&c.month_names[p.month as usize - 1]),
            },
            'y' => match run {
                1 => out.push_str(&(p.year % 100).to_string()),
                2 => out.push_str(&format!("{:02}", p.year % 100)),
                n => out.push_str(&format!("{:0width$}", p.year, width = n)),
            },
            'h' => {
                let hour = if p.hour % 12 == 0 { 12 } else { p.hour % 12 };
                out.push_str(&if run == 1 { hour.to_string() } else { format!("{hour:02}") });
            }
            'H' => out.push_str(&if run == 1 { p.hour.to_string() } else { format!("{:02}", p.hour) }),
            'm' => out.push_str(&if run == 1 { p.minute.to_string() } else { format!("{:02}", p.minute) }),
            's' => out.push_str(&if run == 1 { p.second.to_string() } else { format!("{:02}", p.second) }),
            'f' | 'F' => {
                let digits = format!("{:07}", p.fraction);
                let part = &digits[..run.min(7)];
                if ch == 'F' { out.push_str(part.trim_end_matches('0')) } else { out.push_str(part) }
            }
            't' => {
                let designator = if p.hour < 12 { &c.am } else { &c.pm };
                if run == 1 { out.extend(designator.chars().next()) } else { out.push_str(designator) }
            }
            '\'' | '"' => {
                // Quoted literal: everything to the matching quote.
                let mut j = i + 1;
                while j < chars.len() && chars[j] != ch {
                    out.push(chars[j]);
                    j += 1;
                }
                i = j + 1;
                continue;
            }
            '\\' => {
                if let Some(next) = chars.get(i + 1) {
                    out.push(*next);
                }
                i += 2;
                continue;
            }
            _ => {
                for _ in 0..run {
                    out.push(ch);
                }
            }
        }
        i += run;
    }
    out
}

/// The culture's short time ("t"): "14:02" or "2:02 PM".
pub fn short_time(local: LocalTime) -> String {
    pattern(local, &culture().short_time)
}

/// Current culture short time of a UTC moment: "14:02".
pub fn time_of_day(utc: UtcTime) -> String {
    short_time(utc.to_local())
}

/// A time of day given in minutes after midnight, in the culture's short time: "22:00".
pub fn clock_time(minutes: i32) -> String {
    short_time(LocalTime::from_parts(2000, 1, 1, 0, 0, 0).add_ticks(minutes as i64 * time::TICKS_PER_MINUTE))
}

/// "Today 03:12", "Yesterday 03:00", the weekday for the last six days ("Mon 21:40"), then
/// "8 Nov 03:00", with the year instead of the time when not the current year ("14 Mar 2026").
/// In a sentence "Today" and "Yesterday" are written in lower case.
pub fn recent_date(utc: UtcTime, in_sentence: bool, now_utc: Option<UtcTime>) -> String {
    let local = utc.to_local();
    let now = now_utc.unwrap_or_else(time::now).to_local();
    let days_ago = (now.date().0 - local.date().0) / TICKS_PER_DAY;
    let time = short_time(local);
    match days_ago {
        0 => format!("{} {time}", if in_sentence { strings::TODAY_LOWER } else { strings::TODAY }),
        1 => format!("{} {time}", if in_sentence { strings::YESTERDAY_LOWER } else { strings::YESTERDAY }),
        // The weekday names the last six days, and the next six for scheduled moments.
        2..=6 | -6..=-1 => format!("{} {time}", pattern(local, "ddd")),
        _ if local.parts().year == now.parts().year => format!("{} {time}", pattern(local, strings::DAY_MONTH_PATTERN)),
        _ => pattern(local, strings::DAY_MONTH_YEAR_PATTERN),
    }
}

/// Culture long date, a middle dot, then the time with seconds: "Monday, 16 November 2026 · 14:02:37".
pub fn exact_time(utc: UtcTime) -> String {
    let local = utc.to_local();
    let c = culture();
    format!("{}{}{}", pattern(local, &c.long_date), strings::SEPARATOR, pattern(local, &c.long_time))
}

/// "45 s", "37 min", "1 h 48 min"; an estimate reads "About 3 min".
pub fn duration(seconds: f64, estimate: bool) -> String {
    let seconds = seconds.max(0.0);
    let text = if seconds < 60.0 {
        strings::duration_seconds(seconds.round_ties_even() as i64)
    } else if seconds / 60.0 < 60.0 {
        strings::duration_minutes((seconds / 60.0).round_ties_even() as i64)
    } else {
        let total_minutes = seconds / 60.0;
        let mut hours = (seconds / 3600.0) as i64;
        let mut minutes = (total_minutes - hours as f64 * 60.0).round_ties_even() as i64;
        if minutes == 60 {
            hours += 1;
            minutes = 0;
        }
        strings::duration_hours(hours, minutes)
    };
    if estimate { strings::about(&text) } else { text }
}

/// Under 48 h "36 h"; under two years "142 days"; otherwise "3.0 years".
pub fn drive_age(hours: i64) -> String {
    if hours < 48 {
        return strings::age_hours(hours.max(0));
    }
    let days = hours as f64 / 24.0;
    if days < 730.0 { strings::age_days(days.floor() as i64) } else { strings::age_years(days / 365.25) }
}

/// Collapses whitespace and trims to a single line of at most `max` characters.
pub fn single_line(text: &str, max: usize) -> String {
    let mut result = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() {
            pending_space = !result.is_empty();
            continue;
        }
        if pending_space {
            result.push(' ');
            pending_space = false;
        }
        result.push(c);
    }
    let length = result.encode_utf16().count();
    if length <= max {
        return result;
    }
    // C# counts UTF-16 units; cut at a character boundary within max - 1 units.
    let mut units = 0;
    let mut cut = 0;
    for (index, c) in result.char_indices() {
        units += c.len_utf16();
        if units > max.saturating_sub(1) {
            break;
        }
        cut = index + c.len_utf8();
    }
    format!("{}{}", result[..cut].trim_end(), strings::ELLIPSIS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_sizes() {
        assert_eq!(number(12507), "12,507");
        assert_eq!(number(-1234567), "-1,234,567");
        assert_eq!(number(0), "0");
        assert_eq!(size(412.0 * 1024.0), "412 KB");
        assert_eq!(size(31.2 * 1024.0 * 1024.0), "31.2 MB");
        assert_eq!(size(1.8 * 1024f64.powi(4)), "1.8 TB");
        assert_eq!(size(1023.6 * 1024.0), "1.0 MB");
        assert_eq!(size(0.0), "0 B");
        assert_eq!(percent(96.5), "96%");
        assert_eq!(temperature(40.6), "41 °C");
        assert_eq!(fixed(0.15, 1), "0.2");
        assert_eq!(fixed(2.25, 1), "2.3");
        assert_eq!(fixed(9.96, 1), "10.0");
        assert_eq!(count(1, "event", "events"), "1 event");
        assert_eq!(count(2, "event", "events"), "2 events");
    }

    #[test]
    fn durations_and_ages() {
        assert_eq!(duration(45.0, false), "45 s");
        assert_eq!(duration(37.0 * 60.0, false), "37 min");
        assert_eq!(duration(108.0 * 60.0, false), "1 h 48 min");
        assert_eq!(duration(119.8 * 60.0, false), "2 h");
        assert_eq!(duration(180.0, true), "About 3 min");
        assert_eq!(drive_age(36), "36 h");
        assert_eq!(drive_age(142 * 24 + 5), "142 days");
        assert_eq!(drive_age(3 * 8766), "3.0 years");
    }

    #[test]
    fn patterns() {
        let t = LocalTime::from_parts(2026, 11, 16, 14, 2, 37);
        assert_eq!(pattern(t, "d MMM yyyy"), "16 Nov 2026");
        assert_eq!(pattern(t, "dddd, dd MMMM yyyy"), "Monday, 16 November 2026");
        assert_eq!(pattern(t, "h:mm tt"), "2:02 PM");
        assert_eq!(pattern(t, "HH:mm:ss"), "14:02:37");
        assert_eq!(pattern(t, "yyyyMMdd-HHmm"), "20261116-1402");
        assert_eq!(clock_time(22 * 60), "22:00");
    }

    #[test]
    fn single_lines() {
        assert_eq!(single_line("  a\r\n  b\tc ", 20), "a b c");
        assert_eq!(single_line("abcdef", 4), "abc…");
        assert_eq!(single_line("", 4), "");
    }
}
