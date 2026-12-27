//! JSON persistence shared by settings and state: crash-safe writes, null-tolerant fields and
//! the case-insensitive dictionaries the C# app used.

use std::fmt;
use std::fs;
use std::io::Write;
use std::marker::PhantomData;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::errlog;

const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_LOCK_VIOLATION: i32 = 33;

/// Writes `value` as indented JSON to a temporary file, flushes it to disk, then swaps it into place.
pub fn try_write<T: Serialize>(path: &Path, value: &T, context: &str) -> bool {
    let result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
        let temp = path.with_file_name(format!("{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("file")));
        {
            let mut file = fs::File::create(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        fs::rename(&temp, path)
    })();
    match result {
        Ok(()) => true,
        Err(error) => {
            errlog::write(context, &error.to_string());
            false
        }
    }
}

/// Reads and parses a JSON file. `Ok(None)` when it does not exist.
pub fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, String> {
    match read_bytes(path) {
        Ok(bytes) => parse(&bytes).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Copies a file that does not parse to "<name>.bad": the defaults that stand in for it replace it at
/// the next save.
pub fn keep_damaged<T: for<'de> Deserialize<'de>>(path: &Path) {
    let Ok(bytes) = read_bytes(path) else {
        return;
    };
    let Err(error) = parse::<T>(&bytes) else {
        return;
    };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let kept = match fs::write(path.with_file_name(format!("{name}.bad")), &bytes) {
        Ok(()) => format!("kept as {name}.bad"),
        Err(error) => format!("no copy could be kept: {error}"),
    };
    errlog::write("Damaged file", &format!("{name} cannot be read ({error}); {kept}"));
}

fn parse<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, String> {
    // System.Text.Json accepted a UTF-8 byte order mark.
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    serde_json::from_slice(bytes).map_err(|error| error.to_string())
}

/// Reads a file. One that another program holds, such as a backup, gets a second to become free.
fn read_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    let patience = Instant::now() + Duration::from_secs(1);
    loop {
        match fs::read(path) {
            Err(error) if matches!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)) && Instant::now() < patience => {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

/// Field deserializer that reads JSON `null` as the type's default, as C# left a null reference
/// to be repaired after loading.
pub fn null_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(deserializer: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// A string-keyed map with case-insensitive keys (C#'s `StringComparer.OrdinalIgnoreCase`),
/// keeping insertion order and the first spelling of each key. Small: lookups are linear.
#[derive(Clone, PartialEq, Debug)]
pub struct CiMap<V>(Vec<(String, V)>);

impl<V> Default for CiMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> CiMap<V> {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.0.iter().position(|(k, _)| crate::win::eq_ignore_case(k, key))
    }

    pub fn get(&self, key: &str) -> Option<&V> {
        self.position(key).map(|index| &self.0[index].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.position(key).map(|index| &mut self.0[index].1)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.position(key).is_some()
    }

    pub fn insert(&mut self, key: &str, value: V) {
        match self.position(key) {
            Some(index) => self.0[index].1 = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        self.position(key).map(|index| self.0.remove(index).1)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&str, &mut V) -> bool) {
        self.0.retain_mut(|(k, v)| keep(k, v));
    }
}

impl<V: Serialize> Serialize for CiMap<V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for CiMap<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapVisitor<V>(PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for MapVisitor<V> {
            type Value = CiMap<V>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<CiMap<V>, A::Error> {
                let mut map = CiMap::new();
                while let Some((key, value)) = access.next_entry::<String, V>()? {
                    map.insert(&key, value);
                }
                Ok(map)
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<CiMap<V>, E> {
                Ok(CiMap::new())
            }
        }
        deserializer.deserialize_any(MapVisitor(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file with this content in a folder of its own, and the folder.
    fn file(test: &str, content: &[u8]) -> (std::path::PathBuf, std::path::PathBuf) {
        let folder = crate::paths::data_dir().join(test);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("settings.json"), content).unwrap();
        (folder.join("settings.json"), folder)
    }

    #[test]
    fn a_damaged_file_is_kept() {
        let half = br#"{"Theme": "Dark", "HistoryDays": 9"#;
        let (path, folder) = file("damaged", half);
        let bad = folder.join("settings.json.bad");
        assert!(read::<crate::settings::AppSettings>(&path).is_err());
        keep_damaged::<crate::settings::AppSettings>(&path);
        assert_eq!((fs::read(&bad).unwrap().as_slice(), fs::read(&path).unwrap().as_slice()), (&half[..], &half[..]));

        fs::remove_file(&bad).unwrap();
        fs::write(&path, b"\xEF\xBB\xBF{\"Theme\": \"Dark\"}").unwrap();
        keep_damaged::<crate::settings::AppSettings>(&path);
        fs::remove_file(&path).unwrap();
        keep_damaged::<crate::settings::AppSettings>(&path);
        assert!(!bad.exists(), "neither a sound file nor a missing one is damaged");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_file_in_use_is_read_when_it_is_free() {
        use std::os::windows::fs::OpenOptionsExt;
        let (path, folder) = file("in-use", br#"{"C:": 1}"#);
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap_err().raw_os_error(), Some(ERROR_SHARING_VIOLATION));
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(held);
        });
        let map = read::<CiMap<i32>>(&path);
        assert_eq!(map.unwrap().unwrap().get("c:"), Some(&1));
        release.join().unwrap();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn ci_map_ignores_case_and_keeps_order() {
        let mut map: CiMap<i32> = serde_json::from_str(r#"{"C:": 1, "d:": 2}"#).unwrap();
        assert_eq!(map.get("c:"), Some(&1));
        map.insert("D:", 3);
        assert_eq!(map.len(), 2);
        assert_eq!(serde_json::to_string(&map).unwrap(), r#"{"C:":1,"d:":3}"#);
        let empty: CiMap<i32> = serde_json::from_str("null").unwrap();
        assert!(empty.is_empty());
    }
}
