//! Disk events: problems read from the Windows event logs or raised by Disk Monitor's own checks.

pub mod monitor;
pub mod resolver;
pub mod rules;
pub mod store;

use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::json::null_default;
use crate::time::{LocalTime, UtcTime};

/// Severity tier of a disk event. Ordered so a higher value is more urgent.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub enum Tier {
    #[default]
    Low = 0,
    Medium = 1,
    High = 2,
    Critical = 3,
}

impl Tier {
    pub const DESCENDING: [Tier; 4] = [Tier::Critical, Tier::High, Tier::Medium, Tier::Low];

    pub fn name(self) -> &'static str {
        match self {
            Tier::Low => "Low",
            Tier::Medium => "Medium",
            Tier::High => "High",
            Tier::Critical => "Critical",
        }
    }

    pub fn from_name(text: &str) -> Option<Tier> {
        [Tier::Low, Tier::Medium, Tier::High, Tier::Critical].into_iter().find(|tier| tier.name().eq_ignore_ascii_case(text.trim()))
    }

    pub fn from_index(value: i64) -> Option<Tier> {
        [Tier::Low, Tier::Medium, Tier::High, Tier::Critical].get(usize::try_from(value).ok()?).copied()
    }

    /// One tier less urgent (Low stays Low).
    pub fn lower(self) -> Tier {
        match self {
            Tier::Critical => Tier::High,
            Tier::High => Tier::Medium,
            _ => Tier::Low,
        }
    }
}

/// What kind of problem an event describes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub enum ErrorKind {
    /// Hardware, media, cabling, or transport.
    Physical,
    /// File system structure.
    Logical,
    /// Drive self-reported health (S.M.A.R.T. / NVMe).
    Health,
    /// Free space.
    Capacity,
    #[default]
    Other,
}

impl ErrorKind {
    pub const ALL: [ErrorKind; 5] = [ErrorKind::Physical, ErrorKind::Logical, ErrorKind::Health, ErrorKind::Capacity, ErrorKind::Other];

    pub fn name(self) -> &'static str {
        match self {
            ErrorKind::Physical => "Physical",
            ErrorKind::Logical => "Logical",
            ErrorKind::Health => "Health",
            ErrorKind::Capacity => "Capacity",
            ErrorKind::Other => "Other",
        }
    }

    pub fn from_name(text: &str) -> Option<ErrorKind> {
        Self::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(text.trim()))
    }
}

/// System.Text.Json's string enum converter: names on write; names (any case) or numbers on read.
macro_rules! string_enum_serde {
    ($ty:ty, $from_name:expr, $from_index:expr) => {
        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.name())
            }
        }

        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct EnumVisitor;
                impl Visitor<'_> for EnumVisitor {
                    type Value = $ty;
                    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                        f.write_str(concat!("a ", stringify!($ty), " name or number"))
                    }
                    fn visit_str<E: de::Error>(self, value: &str) -> Result<$ty, E> {
                        $from_name(value).ok_or_else(|| E::custom(format!("unknown value {value}")))
                    }
                    fn visit_i64<E: de::Error>(self, value: i64) -> Result<$ty, E> {
                        $from_index(value).ok_or_else(|| E::custom(format!("unknown value {value}")))
                    }
                    fn visit_u64<E: de::Error>(self, value: u64) -> Result<$ty, E> {
                        self.visit_i64(value as i64)
                    }
                }
                deserializer.deserialize_any(EnumVisitor)
            }
        }
    };
}

string_enum_serde!(Tier, Tier::from_name, Tier::from_index);
string_enum_serde!(ErrorKind, ErrorKind::from_name, |value: i64| ErrorKind::ALL.get(usize::try_from(value).ok()?).copied());

/// One disk problem, either read from a Windows event log or raised by a health check.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct DiskEvent {
    /// Stable identity, unique across logs and runs.
    #[serde(deserialize_with = "null_default")]
    pub key: String,
    pub time_utc: UtcTime,
    pub tier: Tier,
    pub kind: ErrorKind,
    /// The rule that classified this event; the unit users re-tier or mute.
    #[serde(deserialize_with = "null_default")]
    pub rule_id: String,
    #[serde(deserialize_with = "null_default")]
    pub title: String,
    #[serde(deserialize_with = "null_default")]
    pub message: String,
    #[serde(deserialize_with = "null_default")]
    pub explanation: String,
    /// Why the problem matters: from the rule, or the default for its kind.
    #[serde(deserialize_with = "null_default")]
    pub why_it_matters: String,
    #[serde(deserialize_with = "null_default")]
    pub advice: String,
    #[serde(deserialize_with = "null_default")]
    pub log: String,
    #[serde(deserialize_with = "null_default")]
    pub provider: String,
    pub event_id: i32,
    pub record_id: i64,
    pub level: i32,
    pub disk_number: Option<i32>,
    /// Drive letter with colon, for example "C:".
    pub volume: Option<String>,
    /// Human-readable device, for example "Disk 2 · Samsung SSD 870 (D:)".
    #[serde(deserialize_with = "null_default")]
    pub device_text: String,
    /// True when a file system scan of `volume` is the sensible next step.
    pub suggest_scan: bool,
    /// True for events Disk Monitor raised itself; these exist in no Windows log.
    pub synthetic: bool,
}

impl DiskEvent {
    /// Events with the same group key are one recurring problem on one device.
    pub fn group_key(&self) -> String {
        let disk = match self.disk_number {
            Some(number) => number.to_string(),
            // Perhaps only the controller is known: then the text names the disks on it.
            None if self.volume.is_none() => self.device_text.clone(),
            None => String::new(),
        };
        format!("{}|{disk}|{}", self.rule_id, self.volume.as_deref().unwrap_or(""))
    }

    pub fn time_local(&self) -> LocalTime {
        self.time_utc.to_local()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_is_one_problem_on_one_device() {
        let event = |disk_number: Option<i32>, volume: Option<&str>, device_text: &str| {
            DiskEvent { rule_id: "storahci:129".into(), disk_number, volume: volume.map(String::from), device_text: device_text.into(), ..Default::default() }.group_key()
        };
        assert_eq!(event(Some(1), Some("C:"), "C: · Old name (Disk 1)"), event(Some(1), Some("C:"), "C: · New name (Disk 1)"));
        assert_eq!(event(None, Some("E:"), "Volume E:"), "storahci:129||E:");
        assert_eq!(event(None, None, ""), "storahci:129||");
        assert_ne!(event(None, None, "Disk 0 or 1 (same controller)"), event(None, None, "Disk 4 or 5 (same controller)"));
    }

    #[test]
    fn reads_the_csharp_format() {
        let json = r#"{"Key":"health|x|1","TimeUtc":"2026-11-17T22:38:03.845971Z","Tier":"Medium","Kind":"Health",
            "RuleId":"health:temperature","Title":"T","Message":"M","Explanation":"E","WhyItMatters":"W","Advice":"A",
            "Log":"Disk Monitor","Provider":"Health check","EventId":0,"RecordId":0,"Level":0,"DiskNumber":2,
            "Volume":null,"DeviceText":"Disk 2","SuggestScan":false,"Synthetic":true}"#;
        let event: DiskEvent = serde_json::from_str(json).unwrap();
        assert_eq!(event.tier, Tier::Medium);
        assert_eq!(event.kind, ErrorKind::Health);
        assert_eq!(event.disk_number, Some(2));
        assert_eq!(event.group_key(), "health:temperature|2|");
        let back = serde_json::to_string(&event).unwrap();
        assert!(back.contains(r#""Tier":"Medium""#) && back.contains(r#""Volume":null"#));
        let numeric: DiskEvent = serde_json::from_str(r#"{"Tier":3,"Kind":"logical"}"#).unwrap();
        assert_eq!((numeric.tier, numeric.kind), (Tier::Critical, ErrorKind::Logical));
    }
}
