//! User settings, stored as `settings.json` in the C# app's format (PascalCase names).

use std::sync::{Arc, RwLock};

use serde::{Deserialize, Deserializer, Serialize};

use crate::events::Tier;
use crate::json::{self, CiMap, null_default};
use crate::{errlog, paths};

/// Settings shared between threads: the UI changes them, the monitors read them.
pub type SharedSettings = Arc<RwLock<AppSettings>>;

/// How one severity tier notifies.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TierOptions {
    /// Show a Windows toast notification.
    pub toast: bool,
    /// Play the notification sound with the toast.
    pub sound: bool,
    /// Keep the toast on screen until it is dismissed.
    pub sticky: bool,
}

impl Default for TierOptions {
    fn default() -> Self {
        Self { toast: true, sound: true, sticky: false }
    }
}

pub const UNSET_POSITION: i32 = i32::MIN;
pub const HISTORY_DAY_CHOICES: [i32; 4] = [7, 30, 90, 365];
pub const COALESCE_MINUTE_CHOICES: [i32; 4] = [0, 5, 15, 60];
pub const HEALTH_INTERVAL_CHOICES: [i32; 4] = [5, 15, 30, 60];
pub const TEMPERATURE_CHOICES: [i32; 7] = [45, 50, 55, 60, 65, 70, 75];
pub const LOW_SPACE_CHOICES: [i32; 5] = [0, 5, 10, 15, 20];
pub const ROUTINE_SCAN_CHOICES: [&str; 3] = ["Off", "Weekly", "Monthly"];
pub const THEME_CHOICES: [&str; 3] = ["System", "Light", "Dark"];
pub const EVENTS_GROUP_BY_CHOICES: [&str; 3] = ["Tier", "Drive", "None"];
pub const DEFAULT_DRAWER_WIDTH: i32 = 440;
pub const MIN_DRAWER_WIDTH: i32 = 360;
pub const MAX_DRAWER_WIDTH: i32 = 640;

fn critical_default() -> TierOptions {
    TierOptions { toast: true, sound: true, sticky: true }
}
fn high_default() -> TierOptions {
    TierOptions { toast: true, sound: true, sticky: false }
}
fn medium_default() -> TierOptions {
    TierOptions { toast: true, sound: false, sticky: false }
}
fn low_default() -> TierOptions {
    TierOptions { toast: false, sound: false, sticky: false }
}

// A null tier in a hand-edited file gets the repair C#'s Sanitize applied (which differs from the
// property's initial value for Medium and Low).
fn critical_or_null<'de, D: Deserializer<'de>>(d: D) -> Result<TierOptions, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or(TierOptions { sticky: true, ..TierOptions::default() }))
}
fn high_or_null<'de, D: Deserializer<'de>>(d: D) -> Result<TierOptions, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}
fn medium_or_null<'de, D: Deserializer<'de>>(d: D) -> Result<TierOptions, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or(TierOptions { sound: false, ..TierOptions::default() }))
}
fn low_or_null<'de, D: Deserializer<'de>>(d: D) -> Result<TierOptions, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or(low_default()))
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppSettings {
    // General
    #[serde(deserialize_with = "null_default")]
    pub theme: String,
    pub start_minimized: bool,
    pub close_to_tray: bool,
    pub auto_check_updates: bool,

    // Alert tiers
    #[serde(deserialize_with = "critical_or_null")]
    pub critical: TierOptions,
    #[serde(deserialize_with = "high_or_null")]
    pub high: TierOptions,
    #[serde(deserialize_with = "medium_or_null")]
    pub medium: TierOptions,
    #[serde(deserialize_with = "low_or_null")]
    pub low: TierOptions,

    /// Minutes during which repeats of the same problem on the same device share one toast. 0 disables.
    pub coalesce_minutes: i32,

    // Quiet hours: toasts go silently to the notification centre. Times are minutes after midnight.
    pub quiet_hours_enabled: bool,
    pub quiet_hours_start: i32,
    pub quiet_hours_end: i32,
    pub quiet_hours_allow_critical: bool,

    // Monitoring
    pub history_days: i32,
    pub include_chkdsk_events: bool,
    pub reduce_removable_severity: bool,
    pub health_interval_minutes: i32,
    #[serde(rename = "TemperatureWarningC")]
    pub temperature_warning_c: i32,
    /// Free-space percentage below which a volume raises a Low alert. 0 disables.
    pub low_space_percent: i32,
    /// Rule id to "Critical", "High", "Medium", "Low", or "Ignore".
    pub rule_overrides: CiMap<String>,

    // Proactive CHKDSK
    pub auto_scan_on_error: bool,
    #[serde(deserialize_with = "null_default")]
    pub routine_scan: String,
    pub notify_clean_scan: bool,
    pub scan_with_more_resources: bool,

    // Window and view state
    /// Backs the Events page's Repeats drop-down: true is "Combine repeats".
    pub group_similar: bool,
    #[serde(deserialize_with = "null_default")]
    pub events_group_by: String,
    pub drawer_width: i32,
    #[serde(deserialize_with = "null_default")]
    pub last_page: String,
    pub window_width: i32,
    pub window_height: i32,
    pub window_left: i32,
    pub window_top: i32,
    pub window_maximized: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "System".into(),
            start_minimized: true,
            close_to_tray: true,
            auto_check_updates: true,
            critical: critical_default(),
            high: high_default(),
            medium: medium_default(),
            low: low_default(),
            coalesce_minutes: 15,
            quiet_hours_enabled: false,
            quiet_hours_start: 22 * 60,
            quiet_hours_end: 7 * 60,
            quiet_hours_allow_critical: true,
            history_days: 30,
            include_chkdsk_events: true,
            reduce_removable_severity: true,
            health_interval_minutes: 15,
            temperature_warning_c: 60,
            low_space_percent: 5,
            rule_overrides: CiMap::new(),
            auto_scan_on_error: false,
            routine_scan: "Off".into(),
            notify_clean_scan: false,
            scan_with_more_resources: false,
            group_similar: true,
            events_group_by: "Tier".into(),
            drawer_width: DEFAULT_DRAWER_WIDTH,
            last_page: "Overview".into(),
            window_width: 1280,
            window_height: 800,
            window_left: UNSET_POSITION,
            window_top: UNSET_POSITION,
            window_maximized: false,
        }
    }
}

impl AppSettings {
    pub fn options_for(&self, tier: Tier) -> &TierOptions {
        match tier {
            Tier::Critical => &self.critical,
            Tier::High => &self.high,
            Tier::Medium => &self.medium,
            Tier::Low => &self.low,
        }
    }

    pub fn options_for_mut(&mut self, tier: Tier) -> &mut TierOptions {
        match tier {
            Tier::Critical => &mut self.critical,
            Tier::High => &mut self.high,
            Tier::Medium => &mut self.medium,
            Tier::Low => &mut self.low,
        }
    }

    pub fn load() -> AppSettings {
        match json::read::<AppSettings>(&paths::settings_file()) {
            Ok(Some(settings)) => settings.sanitize(),
            Ok(None) => AppSettings::default(),
            Err(error) => {
                errlog::write("Settings load", &error);
                AppSettings::default()
            }
        }
    }

    pub fn try_save(&self) -> bool {
        json::try_write(&paths::settings_file(), self, "Settings save")
    }

    /// Hand-edited or older files can carry values the UI cannot represent.
    pub fn sanitize(mut self) -> AppSettings {
        if !THEME_CHOICES.contains(&self.theme.as_str()) {
            self.theme = THEME_CHOICES[0].into();
        }
        self.history_days = nearest(&HISTORY_DAY_CHOICES, self.history_days);
        self.coalesce_minutes = nearest(&COALESCE_MINUTE_CHOICES, self.coalesce_minutes);
        self.health_interval_minutes = nearest(&HEALTH_INTERVAL_CHOICES, self.health_interval_minutes);
        self.temperature_warning_c = nearest(&TEMPERATURE_CHOICES, self.temperature_warning_c);
        self.low_space_percent = nearest(&LOW_SPACE_CHOICES, self.low_space_percent);
        if !ROUTINE_SCAN_CHOICES.contains(&self.routine_scan.as_str()) {
            self.routine_scan = "Off".into();
        }
        self.quiet_hours_start = snap_to_half_hour(self.quiet_hours_start);
        self.quiet_hours_end = snap_to_half_hour(self.quiet_hours_end);
        self.events_group_by = EVENTS_GROUP_BY_CHOICES
            .iter()
            .find(|choice| choice.eq_ignore_ascii_case(&self.events_group_by))
            .unwrap_or(&"Tier")
            .to_string();
        self.drawer_width = self.drawer_width.clamp(MIN_DRAWER_WIDTH, MAX_DRAWER_WIDTH);
        self.window_width = self.window_width.clamp(400, 16384);
        self.window_height = self.window_height.clamp(300, 16384);
        self
    }
}

/// Quiet hours are chosen in 30-minute steps; anything else is snapped into the day and onto a
/// step, rounding half to even as .NET's Math.Round.
fn snap_to_half_hour(minutes: i32) -> i32 {
    let day = 24 * 60;
    let wrapped = ((minutes % day) + day) % day;
    ((wrapped as f64 / 30.0).round_ties_even() as i32 * 30) % day
}

/// The first choice closest to `value` (C#'s MinBy keeps the first of equals).
fn nearest(choices: &[i32], value: i32) -> i32 {
    let mut best = choices[0];
    for &choice in choices {
        if (choice as i64 - value as i64).abs() < (best as i64 - value as i64).abs() {
            best = choice;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSHARP_FILE: &str = include_str!("../tests/fixtures/settings.json");

    #[test]
    fn round_trips_the_csharp_file() {
        let settings: AppSettings = serde_json::from_str(CSHARP_FILE).unwrap();
        assert_eq!(settings.temperature_warning_c, 65);
        assert_eq!(settings.last_page, "Events");
        assert!(settings.critical.sticky && !settings.high.sticky);
        let written = serde_json::to_string_pretty(&settings).unwrap();
        let original: serde_json::Value = serde_json::from_str(CSHARP_FILE).unwrap();
        let again: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert_eq!(original, again, "every field keeps its C# name and value");
    }

    #[test]
    fn sanitize_repairs_like_csharp() {
        let settings: AppSettings = serde_json::from_str(
            r#"{"Theme":"Purple","HistoryDays":40,"CoalesceMinutes":-3,"QuietHoursStart":1455,"QuietHoursEnd":-75,
                "EventsGroupBy":"drive","DrawerWidth":9000,"WindowWidth":10,"RoutineScan":"Daily","Critical":null,"Low":null}"#,
        )
        .unwrap();
        let s = settings.sanitize();
        assert_eq!(s.theme, "System");
        assert_eq!(s.history_days, 30);
        assert_eq!(s.coalesce_minutes, 0);
        assert_eq!(s.quiet_hours_start, 0); // 1455 -> 15 min -> ties to even -> 0
        assert_eq!(s.quiet_hours_end, 1380); // -75 -> 1365 -> 45.5 -> 46 -> 1380
        assert_eq!(s.events_group_by, "Drive");
        assert_eq!(s.drawer_width, MAX_DRAWER_WIDTH);
        assert_eq!(s.window_width, 400);
        assert_eq!(s.routine_scan, "Off");
        assert!(s.critical.sticky && s.critical.toast);
        assert!(!s.low.toast);
        assert_eq!(nearest(&[0, 5, 10], 7), 5);
        assert_eq!(nearest(&[0, 10], 5), 0);
    }
}
