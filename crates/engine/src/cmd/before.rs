//! Before / After: what the "before" side shows. By default a photo's import state (camera
//! defaults plus the import preset, see [`Photo::import_defaults`]); it can be set from the
//! current settings, a history step or a version, and copied or swapped with the current
//! settings. The before side always uses the current crop and orientation so the two line up.

use std::sync::Arc;

use lightcraft_catalog::Photo;
use lightcraft_develop::DevelopSettings;
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, has_active, index_req};
use crate::{Result, Session};

impl Session {
    /// The settings the "before" side of photo `p` renders with.
    pub fn before_settings(&self, p: &Photo) -> DevelopSettings {
        let base = self.before.get(&p.id).map(|b| (**b).clone()).unwrap_or_else(|| default_before(p));
        DevelopSettings { crop: p.develop.crop, orientation: p.develop.orientation, ..base }
    }
}

/// Whether import gave the photo Remove Hot Pixels on: as recorded, else what History shows.
pub(crate) fn imported_hot_pixels(p: &Photo) -> bool {
    // the Import step holds the settings from before the first edit; an older history without one starts after an
    // edit, which left the box as it was unless that edit is the box's own
    p.imported_hot_pixels_on.unwrap_or_else(|| match p.history.first() {
        Some(h) => h.settings.detail.nr_outliers != (!h.start && h.label == "Remove Hot Pixels"),
        None => p.develop.detail.nr_outliers,
    })
}

/// The before side nobody has set: the photo as imported. A raw imported before Remove Hot Pixels existed has the box
/// off, so a camera default must not switch it on (#4256). Import records the box ([`Photo::imported_hot_pixels_on`]);
/// a photo imported before that was recorded reads it from its oldest History step, else from its settings now.
fn default_before(p: &Photo) -> DevelopSettings {
    let mut d = p.import_defaults();
    if p.import_look.is_none() {
        d.detail.nr_outliers &= imported_hot_pixels(p);
    }
    d
}

fn active(s: &Session, c: &str) -> Result<lightcraft_catalog::PhotoId> {
    s.active().ok_or_else(|| bad(c, "no active photo"))
}

fn state(s: &Session) -> Result<Value> {
    let custom = s.active().is_some_and(|id| s.before.contains_key(&id));
    Ok(json!({"before": if custom { "custom" } else { "import" }}))
}

/// `{source: import | current | history | version, index?, name?}`
fn set_before(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "beforeAfter.setBefore";
    let id = active(s, C)?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(C, "no photo"))?;
    let settings: Option<Arc<DevelopSettings>> = match p.get("source").and_then(Value::as_str).unwrap_or("current") {
        "import" | "original" => None,
        "current" => Some(photo.develop.clone()),
        "history" => {
            let i = p.get("index").and_then(Value::as_u64).ok_or_else(|| bad(C, "history needs `index`"))? as usize;
            Some(photo.history.get(i).ok_or_else(|| bad(C, format!("no history step {i}")))?.settings.clone())
        }
        "version" => {
            // (several versions can have one name: `index`, as the other version commands take it, says which)
            let version = match p.get("index").filter(|i| !i.is_null()) {
                Some(_) => {
                    let i = index_req(p, "index", C)?;
                    photo.versions.get(i).ok_or_else(|| bad(C, format!("no version {i}")))?
                }
                None => {
                    let name = p.get("name").and_then(Value::as_str).ok_or_else(|| bad(C, "version needs `index` or `name`"))?;
                    photo.versions.iter().find(|v| v.name == name).ok_or_else(|| bad(C, format!("no version `{name}`")))?
                }
            };
            Some(version.settings.clone())
        }
        other => return Err(bad(C, format!("unknown source `{other}` (import, current, history, version)"))),
    };
    match settings {
        Some(b) => s.before.insert(id, b),
        None => s.before.remove(&id),
    };
    state(s)
}

/// Copy the before settings to the photo (an edit, undoable); `swap` also makes the old
/// current settings the new before. The photo gets what the before side shows, so it keeps
/// its current crop and orientation.
fn before_to_after(s: &mut Session, swap: bool) -> Result<Value> {
    let c = if swap { "beforeAfter.swap" } else { "beforeAfter.copyBeforeToAfter" };
    let id = active(s, c)?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(c, "no photo"))?;
    let after = photo.develop.clone();
    let before = s.before_settings(photo);
    // (the before side shows its own white balance, Auto numbers included: they are restored as they are)
    s.set_develop_keeping_wb(id, before, if swap { "Swap Before and After" } else { "Copy Before to After" })?;
    if swap {
        s.before.insert(id, after);
    }
    state(s)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "beforeAfter.setBefore",
            "Set Before",
            [],
            None,
            "{source: import|current|history|version, index? (history step, or version), name? (version: the first one called so)} — what the before side shows (this session)",
            has_active,
            set_before
        ),
        cmd!("beforeAfter.copyAfterToBefore", "Copy After's Settings to Before", ["View", "Before/After"], None, "{}", has_active, |s, _| {
            set_before(s, &json!({"source": "current"}))
        }),
        cmd!("beforeAfter.copyBeforeToAfter", "Copy Before's Settings to After", ["View", "Before/After"], None, "{}", has_active, |s, _| {
            before_to_after(s, false)
        }),
        cmd!("beforeAfter.swap", "Swap Before and After Settings", ["View", "Before/After"], None, "{}", has_active, |s, _| {
            before_to_after(s, true)
        }),
        cmd!("beforeAfter.resetBefore", "Reset Before to Import State", ["View", "Before/After"], None, "{}", has_active, |s, _| {
            set_before(s, &json!({"source": "import"}))
        }),
    ]
}
