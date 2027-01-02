//! Reading an app settings file that a newer version may have saved, without losing what this version can't use.
//!
//! [`KeptSettings::read`] reads a settings type from the parsed file. What the type has no place for is put aside and
//! [`KeptSettings::restore`] writes it back into the next save:
//!
//! - a **key** the type doesn't have goes back where it was; a key the type does have always wins;
//! - a **value** the type can't hold (a choice added later, an entry of a list it leaves out) reads as the usual value,
//!   and goes back only while that setting still has the value it was given then. Once the user changes the setting,
//!   the user's choice is saved.
//!
//! What is put aside is data for the file only: nothing reads it, so it can't change what the app does. A value of the
//! wrong kind (`"filmstrip": "bad"`) is damage, not news, and is an error as it is for a plain read.

use std::collections::HashSet;

use serde::de::value::{Error as ProbeError, MapDeserializer};
use serde::de::{DeserializeOwned, Deserializer, Error as _, IntoDeserializer, Visitor};
use serde::{Serialize, forward_to_deserialize_any};
use serde_json::{Map, Value};

/// Most keys and values put aside from one file. A file with more unknown keys loses the rest when it is saved.
pub const MAX_KEPT: usize = 256;
/// Most bytes, as compact JSON with their places, put aside from one file.
pub const MAX_KEPT_BYTES: usize = 256 * 1024;
/// How deep in the settings a single value is told apart; below it the group counts as one value.
const MAX_DEPTH: usize = 8;

/// What a settings file held that the version reading it can't use. Empty for a file of this version.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeptSettings {
    entries: Vec<Kept>,
    bytes: usize,
    replaced: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Kept {
    path: Vec<String>,
    value: Value,
    why: Why,
}

#[derive(Clone, Debug, PartialEq)]
enum Why {
    UnknownKey,
    /// The setting reads as `as_read` instead (`None`: this version writes nothing there).
    UnknownValue {
        as_read: Option<Value>,
        /// A plain read would have failed on it.
        refused: bool,
    },
}

/// `value` as the settings file would hold it: a number reads back as the file's text says it.
pub fn as_saved<T: Serialize>(value: &T) -> serde_json::Result<Value> {
    serde_json::from_slice(&serde_json::to_vec(value)?)
}

impl KeptSettings {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether a setting is at its default because the file has a value for it that this version refuses.
    pub fn replaced_a_value(&self) -> bool {
        self.replaced
    }

    /// Reads the settings in `file`, and puts aside what `T` has no place for.
    ///
    /// # Errors
    /// Returns the plain read's error when the file is damaged, or when it has a value to put aside and no room is left.
    pub fn read<T>(&mut self, file: &mut Value) -> serde_json::Result<T>
    where
        T: Default + Serialize + DeserializeOwned,
    {
        self.read_at(file, &[])
    }

    /// Reads the group of settings at `path`, and leaves in `file` only what was read of it. For a group whose reader
    /// falls back to its defaults as a whole. A damaged group is left for that reader.
    pub fn read_group<T>(&mut self, file: &mut Value, path: &[&str])
    where
        T: Default + Serialize + DeserializeOwned,
    {
        let path: Vec<String> = path.iter().map(|key| (*key).to_string()).collect();
        let Some(group) = get_mut(file, &path).filter(|group| group.is_object()) else { return };
        let mut trial = self.clone();
        if let Ok(read) = trial.read_at::<T>(&mut group.clone(), &path).and_then(|read| as_saved(&read)) {
            *group = read;
            // (such a group never cost the other settings, and its defaults are not announced)
            *self = Self { replaced: self.replaced, ..trial };
        }
    }

    fn read_at<T>(&mut self, file: &mut Value, at: &[String]) -> serde_json::Result<T>
    where
        T: Default + Serialize + DeserializeOwned,
    {
        let read: T = match serde_json::from_value(file.clone()) {
            Ok(read) => read,
            Err(error) => {
                self.replace_refused::<T>(file, at, error)?;
                serde_json::from_value(file.clone())?
            }
        };
        self.keep_unread::<T>(file, &as_saved(&read)?, at);
        Ok(read)
    }

    /// Puts each value that `T` refuses aside and its default in its place, or returns `error` when one is damage.
    fn replace_refused<T>(&mut self, file: &mut Value, at: &[String], error: serde_json::Error) -> serde_json::Result<()>
    where
        T: Default + Serialize + DeserializeOwned,
    {
        let usual = as_saved(&T::default())?;
        let (Some(fields), Some(known)) = (file.as_object(), usual.as_object()) else { return Err(error) };
        // (also the keys that are read and never written; the ones this version doesn't know refuse nothing)
        let others = fields.keys().filter(|key| !known.contains_key(*key)).take(MAX_KEPT);
        let mut open: Vec<Vec<String>> = known.keys().filter(|key| fields.contains_key(*key)).chain(others).map(|key| vec![key.clone()]).collect();
        // (ends: every path leads to longer ones only, of keys the file has)
        while let Some(path) = open.pop() {
            let Some(value) = get(file, &path) else { continue };
            let Some(refused) = refusal::<T>(&usual, &path, value) else { continue };
            let default = get(&usual, &path);
            if let (Value::Object(fields), Some(Value::Object(known)), true) = (value, default, path.len() < MAX_DEPTH) {
                let inside: Vec<Vec<String>> = fields
                    .iter()
                    .filter(|(key, _)| known.contains_key(*key))
                    .map(|(key, value)| (joined(&path, key), value))
                    .filter(|(path, value)| refusal::<T>(&usual, path, value).is_some())
                    .map(|(path, _)| path)
                    .collect();
                if !inside.is_empty() {
                    open.extend(inside);
                    continue;
                }
            }
            let why = Why::UnknownValue { as_read: default.cloned(), refused: true };
            if !may_be_newer(value, default, &refused) || !self.keep(at, &path, value, why) {
                return Err(error);
            }
            self.replaced = true;
            put(file, &path, default.cloned());
        }
        Ok(())
    }

    /// Puts aside the keys of `file` that `T` ignores and the values of which `read`, the settings as read, has lost
    /// a part.
    fn keep_unread<T: DeserializeOwned>(&mut self, file: &Value, read: &Value, at: &[String]) {
        let mut probes = 0;
        let mut open = vec![(Vec::new(), file, read)];
        while let Some((path, file, read)) = open.pop() {
            let (Value::Object(fields), Value::Object(known)) = (file, read) else {
                if loses_text(file, read) {
                    self.keep(at, &path, file, Why::UnknownValue { as_read: Some(read.clone()), refused: false });
                }
                continue;
            };
            for (key, value) in fields {
                let path = joined(&path, key);
                if let Some(read) = known.get(key) {
                    open.push((path, value, read));
                    continue;
                }
                if probes >= MAX_KEPT {
                    log::warn!("the settings file has more than {MAX_KEPT} keys this version doesn't know; the rest aren't kept");
                    break;
                }
                probes += 1;
                if ignores::<T>(&path) {
                    self.keep(at, &path, value, Why::UnknownKey);
                }
            }
        }
    }

    /// Notes what the settings came to once the app made them consistent: `read` is how they were read and `in_use` what
    /// the app starts with. A list that lost an entry and was then rearranged is left as the app made it.
    pub fn settle(&mut self, read: &Value, in_use: &Value) {
        self.entries.retain_mut(|kept| {
            let Why::UnknownValue { as_read, refused } = &mut kept.why else { return true };
            let now = get(in_use, &kept.path);
            if !*refused && get(read, &kept.path) != now {
                return false;
            }
            *as_read = now.cloned();
            true
        });
    }

    /// Puts aside the value at `path` when the app, which checks it after reading, doesn't offer it: `read` has it and
    /// `in_use` another.
    pub fn keep_unoffered(&mut self, read: &Value, in_use: &Value, path: &[&str]) {
        let path: Vec<String> = path.iter().map(|key| (*key).to_string()).collect();
        let (Some(read), now) = (get(read, &path), get(in_use, &path)) else { return };
        if Some(read) != now && !self.entries.iter().any(|kept| kept.path == path) {
            self.keep(&[], &path, read, Why::UnknownValue { as_read: now.cloned(), refused: false });
        }
    }

    fn keep(&mut self, at: &[String], path: &[String], value: &Value, why: Why) -> bool {
        let path: Vec<String> = at.iter().chain(path).cloned().collect();
        let size = serde_json::to_vec(value).map_or(usize::MAX, |text| text.len()).saturating_add(path.iter().map(String::len).sum());
        let bytes = self.bytes.saturating_add(size);
        if self.entries.len() >= MAX_KEPT || bytes > MAX_KEPT_BYTES {
            log::warn!("the settings file has more that this version doesn't know than it keeps; {size} bytes aren't kept");
            return false;
        }
        self.bytes = bytes;
        self.entries.push(Kept { path, value: value.clone(), why });
        true
    }

    /// Writes what was put aside into `saved`, the settings about to be saved.
    pub fn restore(&self, saved: &mut Value) {
        for Kept { path, value, why } in &self.entries {
            let now = get(saved, path);
            let goes_back = match why {
                Why::UnknownKey => now.is_none(),
                Why::UnknownValue { as_read, .. } => now == as_read.as_ref(),
            };
            if goes_back {
                put(saved, path, Some(value.clone()));
            }
        }
    }
}

fn joined(path: &[String], key: &str) -> Vec<String> {
    path.iter().cloned().chain([key.to_string()]).collect()
}

fn get<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(value, |at, key| at.as_object()?.get(key))
}

fn get_mut<'a>(value: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    path.iter().try_fold(value, |at, key| at.as_object_mut()?.get_mut(key))
}

/// Sets or removes the value at `path`. Nothing happens when what it is in isn't there.
fn put(value: &mut Value, path: &[String], new: Option<Value>) {
    let Some((key, parent)) = path.split_last() else { return };
    let Some(fields) = get_mut(value, parent).and_then(Value::as_object_mut) else { return };
    match new {
        Some(new) => fields.insert(key.clone(), new),
        None => fields.remove(key),
    };
}

/// Why `T` can't be read with `value` at `path` and its defaults elsewhere.
fn refusal<T: DeserializeOwned>(usual: &Value, path: &[String], value: &Value) -> Option<serde_json::Error> {
    let top = path.first()?;
    let mut alone = Value::Object(Map::from_iter([(top.clone(), usual.get(top).cloned().unwrap_or_default())]));
    put(&mut alone, path, Some(value.clone()));
    serde_json::from_value::<T>(alone).err()
}

/// Whether a refused value is one a newer version could have saved: of the kind this version saves there, or a choice
/// it has no name for where it saves another kind (an optional choice, one that can also be on or off).
fn may_be_newer(value: &Value, default: Option<&Value>, error: &serde_json::Error) -> bool {
    if default.is_some_and(|default| std::mem::discriminant(default) == std::mem::discriminant(value)) {
        return true;
    }
    // (serde gives these errors no kind of their own; the texts are its own, not a type's)
    let text = error.to_string();
    text.starts_with("unknown variant") || text.starts_with("data did not match any variant")
}

/// Whether `file` has a text or a key that `read` has nowhere.
fn loses_text(file: &Value, read: &Value) -> bool {
    let known: HashSet<&str> = texts(read).into_iter().collect();
    texts(file).into_iter().any(|text| !known.contains(text))
}

fn texts(value: &Value) -> Vec<&str> {
    let mut found = Vec::new();
    let mut open = vec![value];
    while let Some(value) = open.pop() {
        match value {
            Value::String(text) => found.push(text.as_str()),
            Value::Array(entries) => open.extend(entries),
            Value::Object(fields) => {
                found.extend(fields.keys().map(String::as_str));
                open.extend(fields.values());
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
    found
}

/// Whether `T` has no use for the key at `path`: not as a setting, an alias of one, or an old key it only reads.
fn ignores<T: DeserializeOwned>(path: &[String]) -> bool {
    T::deserialize(Probe { path }).is_ok()
}

/// Settings with one key, at `path`, whose value refuses to be read as anything. Only a type that skips the key reads it.
struct Probe<'a> {
    path: &'a [String],
}

impl<'de> Deserializer<'de> for Probe<'_> {
    type Error = ProbeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ProbeError> {
        let Some((key, path)) = self.path.split_first() else { return Err(ProbeError::custom("the key is read")) };
        visitor.visit_map(MapDeserializer::new(std::iter::once((key.clone(), Probe { path }))))
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ProbeError> {
        visitor.visit_unit()
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, ProbeError> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _: &'static str, visitor: V) -> Result<V::Value, ProbeError> {
        visitor.visit_newtype_struct(self)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit unit_struct seq tuple
        tuple_struct map struct enum identifier
    }
}

impl<'de> IntoDeserializer<'de, ProbeError> for Probe<'_> {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    enum View {
        #[default]
        Grid,
        Detail,
    }

    #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Group {
        on: bool,
        view: View,
    }

    fn known_only<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
        Ok(Vec::<String>::deserialize(d)?.into_iter().filter(|id| id == "a" || id == "b").collect())
    }

    fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Group, D::Error> {
        Ok(serde_json::from_value(Value::deserialize(d)?).unwrap_or_default())
    }

    #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Settings {
        size: u32,
        view: View,
        #[serde(alias = "oldName")]
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        second: Option<View>,
        #[serde(skip_serializing)]
        legacy: Vec<String>,
        #[serde(deserialize_with = "known_only")]
        ids: Vec<String>,
        group: Group,
        #[serde(deserialize_with = "lenient")]
        lenient: Group,
    }

    fn read(mut file: Value) -> serde_json::Result<(Settings, KeptSettings)> {
        let mut kept = KeptSettings::default();
        kept.read_group::<Group>(&mut file, &["lenient"]);
        let settings: Settings = kept.read(&mut file)?;
        let saved = as_saved(&settings)?;
        kept.settle(&saved, &saved);
        Ok((settings, kept))
    }

    fn save(settings: &Settings, kept: &KeptSettings) -> Value {
        let mut saved = as_saved(settings).unwrap();
        kept.restore(&mut saved);
        saved
    }

    #[test]
    fn unknown_keys_go_back_where_they_were_and_known_ones_win() {
        let (mut settings, kept) = read(json!({
            "size": 3, "new": {"deep": [1, null, "x"]}, "nothing": null,
            "group": {"on": true, "new": 1.5}, "lenient": {"on": true, "new": "z"},
        }))
        .unwrap();
        assert!(settings.size == 3 && settings.group.on && settings.lenient.on && !kept.replaced_a_value());
        settings.size = 4;
        let saved = save(&settings, &kept);
        assert_eq!(saved["size"], 4);
        assert_eq!(saved["new"], json!({"deep": [1, null, "x"]}));
        assert!(saved.as_object().unwrap().contains_key("nothing"));
        assert_eq!(saved["group"]["new"], 1.5);
        assert_eq!(saved["lenient"]["new"], "z");
        // a version that has the setting writes its own value
        let mut newer = json!({"new": "its own", "group": {}});
        kept.restore(&mut newer);
        assert_eq!(newer["new"], "its own");
    }

    /// An alias, an old key that is only read, and an optional one: each is this version's to write or drop.
    #[test]
    fn a_key_that_is_read_is_never_carried_along() {
        let (mut settings, kept) = read(json!({"oldName": "n", "legacy": ["x"], "second": "detail"})).unwrap();
        assert_eq!((settings.name.as_str(), settings.second), ("n", Some(View::Detail)));
        assert!(kept.is_empty(), "{kept:?}");
        settings.second = None;
        assert_eq!(save(&settings, &kept), as_saved(&settings).unwrap());
    }

    #[test]
    fn an_unknown_value_reads_as_the_default_and_goes_back_until_the_setting_changes() {
        let file = json!({
            "size": 3, "view": "future", "second": "future", "ids": ["a", "future"],
            "group": {"on": true, "view": "future"}, "lenient": {"on": true, "view": "future"},
        });
        let (mut settings, kept) = read(file.clone()).unwrap();
        let usual = Settings {
            size: 3,
            ids: vec!["a".into()],
            group: Group { on: true, ..Group::default() },
            lenient: Group { on: true, ..Group::default() },
            ..Settings::default()
        };
        assert_eq!(settings, usual, "only the unknown values are at their defaults");
        assert!(kept.replaced_a_value());
        settings.size = 4;
        let saved = save(&settings, &kept);
        for key in ["view", "second", "ids", "group", "lenient"] {
            assert_eq!(saved[key], file[key], "{key}");
        }
        // what was saved reads the same again
        assert_eq!(read(saved).unwrap().0, settings);

        settings.view = View::Detail;
        settings.ids.push("b".into());
        settings.group.view = View::Detail;
        let saved = save(&settings, &kept);
        assert_eq!(saved["view"], "detail");
        assert_eq!(saved["ids"], json!(["a", "b"]));
        assert_eq!(saved["group"]["view"], "detail");
        assert_eq!(saved["lenient"], file["lenient"], "a setting that wasn't changed");
    }

    #[test]
    fn a_value_of_the_wrong_kind_is_damage() {
        for file in [json!("x"), json!({"size": false}), json!({"group": 1}), json!({"view": "future", "group": {"on": "x"}})] {
            assert!(read(file.clone()).is_err(), "{file}");
        }
    }

    #[test]
    fn what_the_app_does_not_offer_goes_back_and_what_it_rearranged_does_not() {
        let (settings, mut kept) = read(json!({"size": 9000, "ids": ["b", "future", "a"]})).unwrap();
        let read = as_saved(&settings).unwrap();
        let mut in_use = read.clone();
        in_use["size"] = json!(100);
        in_use["ids"] = json!(["a", "b"]);
        kept.settle(&read, &in_use);
        kept.keep_unoffered(&read, &in_use, &["size"]);
        let mut saved = in_use.clone();
        kept.restore(&mut saved);
        assert_eq!(saved, json!({"ids": ["a", "b"], "size": 9000, "view": "grid", "name": "", "group": read["group"], "lenient": read["lenient"]}));
        in_use["size"] = json!(50);
        let mut saved = in_use.clone();
        kept.restore(&mut saved);
        assert_eq!(saved, in_use);
    }

    /// Just past each limit, the file still reads and saves; no more than the limit is carried along.
    #[test]
    fn what_is_kept_is_limited_in_number_and_size() {
        let count = |file: Value| {
            let (settings, kept) = read(file).unwrap();
            assert_eq!(settings.size, 3);
            let saved = save(&settings, &kept);
            assert!(serde_json::to_vec(&saved).unwrap().len() < MAX_KEPT_BYTES * 2);
            saved.as_object().unwrap().keys().filter(|key| key.starts_with("new")).count()
        };
        let many = |n: usize| Value::Object((0..n).map(|i| (format!("new{i}"), json!(i))).chain([("size".into(), json!(3))]).collect());
        assert_eq!(count(many(MAX_KEPT)), MAX_KEPT);
        assert_eq!(count(many(MAX_KEPT + 1)), MAX_KEPT);
        // (the quotes and the key count too)
        let long = |n: usize| json!({"size": 3, "new": "x".repeat(n)});
        assert_eq!(count(long(MAX_KEPT_BYTES - 5)), 1);
        assert_eq!(count(long(MAX_KEPT_BYTES - 4)), 0);
        // a value that can't be put aside isn't dropped silently: the host keeps a copy of the file
        assert!(read(json!({"view": "x".repeat(MAX_KEPT_BYTES)})).is_err());
    }
}
