//! Filter presets: the filter bar's settings saved under a name ("Five stars", "Unedited raws")
//! and applied in one step. Saved with the library.

use lightcraft_catalog::Filter;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FilterPreset {
    pub name: String,
    pub filter: Filter,
}

/// A misspelled field must not turn a command into an unrestricted query. Check just
/// the filter object against the field names Serde derives (including optional fields
/// omitted from serialized defaults). Stored presets and albums stay forward compatible.
struct CommandFilter(Value);

impl<'de> serde::Deserializer<'de> for CommandFilter {
    type Error = serde_json::Error;

    fn deserialize_struct<V: serde::de::Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        use serde::de::Error;
        let object = self.0.as_object().ok_or_else(|| Self::Error::custom("filter must be an object"))?;
        if let Some(key) = object.keys().find(|k| !fields.contains(&k.as_str())) {
            return Err(Self::Error::unknown_field(key, fields));
        }
        self.0.deserialize_struct(name, fields, visitor)
    }

    fn deserialize_any<V: serde::de::Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Self::Error> {
        self.0.deserialize_any(visitor)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option
        unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
    }
}

pub(super) fn merged_filter_value(base: &Filter, patch: &Value) -> Value {
    let mut value = serde_json::to_value(base).unwrap_or_default();
    lightcraft_develop::presets::deep_merge(&mut value, patch);
    value
}

/// Check the filter supplied by the caller, optionally overlaying it on stored settings.
pub(super) fn command_filter(command: &str, request: &Value, base: Option<&Filter>) -> Result<Filter> {
    let value = base.map_or_else(|| request.clone(), |base| merged_filter_value(base, request));
    let mut f = Filter::deserialize(CommandFilter(value)).map_err(|e| bad(command, e.to_string()))?;
    // An album or preset may carry a key from a newer version. Only validate and
    // canonicalise the field when the caller sets it.
    if request.get("missing").is_some()
        && let Some(field) = &f.missing
    {
        let key =
            lightcraft_catalog::rules::missing_key(field).ok_or_else(|| bad(command, format!("unknown metadata field for missing: {field:?}")))?;
        f.missing = Some(key.to_owned());
    }
    if let Some(rules) = f.rule_set.as_mut() {
        rules.upgrade();
    }
    // One person alone is kept in `person` ([`Filter::tidy_people`]), so a request that chooses the people anew replaces
    // that one too, unless it sets `person` itself.
    if request.get("people").is_some() && request.get("person").is_none() && base.is_some_and(|base| base.people.is_empty()) {
        f.person = None;
    }
    f.tidy_people();
    Ok(f)
}

fn list(s: &Session) -> Value {
    json!(s.filter_presets)
}

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "filter.savePreset";
    let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(C, "missing `name`"))?.to_string();
    if s.filter == Filter::default() {
        return Err(bad(C, "the filter is empty: set some filters first"));
    }
    let preset = FilterPreset { name: name.clone(), filter: s.filter.clone() };
    s.prepare_filter_save(&preset.filter)?;
    match s.filter_presets.iter_mut().find(|f| f.name.eq_ignore_ascii_case(&name)) {
        Some(f) => *f = preset,
        None => s.filter_presets.push(preset),
    }
    s.save_prefs()?;
    Ok(list(s))
}

fn apply(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "filter.applyPreset";
    let name = str_param(p, "name").ok_or_else(|| bad(C, "missing `name`"))?;
    let f = s.filter_presets.iter().find(|f| f.name.eq_ignore_ascii_case(name)).ok_or_else(|| bad(C, format!("no filter preset `{name}`")))?;
    s.filter = f.filter.clone();
    s.shelved_filter = None;
    Ok(json!({"photos": s.visible().len()}))
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "filter.deletePreset";
    let name = str_param(p, "name").ok_or_else(|| bad(C, "missing `name`"))?;
    let n = s.filter_presets.len();
    s.filter_presets.retain(|f| !f.name.eq_ignore_ascii_case(name));
    if n == s.filter_presets.len() {
        return Err(bad(C, format!("no filter preset `{name}`")));
    }
    s.save_prefs()?;
    Ok(list(s))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(read "filter.presets", "Filter Presets", [], None, "{} → [{name, filter}]", always, |s, _| Ok(list(s))),
        cmd!(
            "filter.savePreset",
            "Save Filter Preset",
            [],
            None,
            "{name} — the current filter (library.filter), saved with the library",
            always,
            save
        ),
        cmd!("filter.applyPreset", "Apply Filter Preset", [], None, "{name} — replaces the current filter → {photos}", always, apply),
        cmd!("filter.deletePreset", "Delete Filter Preset", [], None, "{name}", always, delete),
    ]
}
