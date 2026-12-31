//! Built-in presets and profiles (all values are our own; no third-party preset content), and
//! preset files: our `.lcpreset` JSON (import + export, groups preserved) and XMP presets
//! (`crs:` fields, read only — see [`crate::crs`]).

use std::path::Path;

use lightcraft_catalog::{Photo, PhotoId};
use lightcraft_develop::presets::PresetFallbacks;
use lightcraft_develop::{DevelopSettings, Preset, Profile};
use lightcraft_pipeline::imported::PhotoCamera;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Session;

/// File extension of LightCraft preset files.
pub const LCPRESET_EXT: &str = "lcpreset";
/// The `format` tag of a `.lcpreset` file.
pub const LCPRESET_FORMAT: &str = "lightcraft.preset";

/// A `.lcpreset` file: one or more presets with their groups.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresetFile {
    pub format: String,
    pub version: u32,
    pub presets: Vec<Preset>,
}

/// The session's presets (built-in, then the user's) with a generation that changes on every
/// mutable access, so saving and the UI's caches skip their O(presets) work while the list is
/// untouched: a Lightroom collection imported whole is 10 000+ presets and ~40 MB of JSON.
///
/// Reads go through `Deref` (`iter`, `len`, `find`…) and keep the generation; `push`, `iter_mut`,
/// `remove`… go through `DerefMut` and bump it, whether or not anything is then changed.
/// Generations are unique across all lists in the process.
#[derive(Clone, Debug)]
pub struct PresetList {
    items: Vec<Preset>,
    /// Groups the user made by name (`preset.createGroup`): every other group exists only through
    /// the presets naming it, so an empty one needs this list to be listed and saved.
    created_groups: std::collections::BTreeSet<String>,
    /// Groups starred by name (`preset.favoriteGroup`), listed before the others.
    favorite_groups: std::collections::BTreeSet<String>,
    generation: u64,
}

/// The longest new group name `preset.createGroup` and `preset.renameGroup` take, and the longest
/// name kept when `presets.json`'s `groups` is read back (characters).
pub const MAX_GROUP_NAME: usize = 100;

static PRESET_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_generation() -> u64 {
    PRESET_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl PresetList {
    pub fn new(items: Vec<Preset>) -> PresetList {
        PresetList { items, created_groups: Default::default(), favorite_groups: Default::default(), generation: next_generation() }
    }

    /// Changes whenever the list may have changed.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The groups the user made by name, which stay listed while they hold no preset.
    pub fn created_groups(&self) -> &std::collections::BTreeSet<String> {
        &self.created_groups
    }

    /// Keep `name` as a group. False when it was one already.
    pub fn add_created_group(&mut self, name: String) -> bool {
        let added = self.created_groups.insert(name);
        if added {
            self.generation = next_generation();
        }
        added
    }

    /// Stop keeping `name` as a group. False when it wasn't one.
    pub fn remove_created_group(&mut self, name: &str) -> bool {
        let removed = self.created_groups.remove(name);
        if removed {
            self.generation = next_generation();
        }
        removed
    }

    /// The groups starred by name, which the panel lists first.
    pub fn favorite_groups(&self) -> &std::collections::BTreeSet<String> {
        &self.favorite_groups
    }

    /// Star group `name`, or take its star away.
    pub fn set_favorite_group(&mut self, name: &str, favorite: bool) {
        let changed = if favorite { self.favorite_groups.insert(name.to_string()) } else { self.favorite_groups.remove(name) };
        if changed {
            self.generation = next_generation();
        }
    }

    /// Take the star from groups that no longer exist: a later group of that name is a new group,
    /// and shouldn't come up starred. A group made by name exists while empty.
    pub fn prune_favorite_groups(&mut self) {
        if self.favorite_groups.is_empty() {
            return;
        }
        let held: std::collections::HashSet<&str> = self.items.iter().map(|p| p.group.as_str()).collect();
        let keep: std::collections::BTreeSet<String> =
            self.favorite_groups.iter().filter(|g| self.created_groups.contains(*g) || held.contains(g.as_str())).cloned().collect();
        if keep.len() != self.favorite_groups.len() {
            self.favorite_groups = keep;
            self.generation = next_generation();
        }
    }

    /// Forget the groups made by name and the stars: they belong to the library being left.
    pub fn clear_group_names(&mut self) {
        if !self.created_groups.is_empty() || !self.favorite_groups.is_empty() {
            self.created_groups.clear();
            self.favorite_groups.clear();
            self.generation = next_generation();
        }
    }
}

impl Default for PresetList {
    fn default() -> PresetList {
        PresetList::new(Vec::new())
    }
}

impl std::ops::Deref for PresetList {
    type Target = Vec<Preset>;
    fn deref(&self) -> &Vec<Preset> {
        &self.items
    }
}

impl std::ops::DerefMut for PresetList {
    fn deref_mut(&mut self) -> &mut Vec<Preset> {
        self.generation = next_generation();
        &mut self.items
    }
}

impl<'a> IntoIterator for &'a PresetList {
    type Item = &'a Preset;
    type IntoIter = std::slice::Iter<'a, Preset>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl<'a> IntoIterator for &'a mut PresetList {
    type Item = &'a mut Preset;
    type IntoIter = std::slice::IterMut<'a, Preset>;
    fn into_iter(self) -> Self::IntoIter {
        self.generation = next_generation();
        self.items.iter_mut()
    }
}

/// Lower-case ASCII slug for ids (`"Warm & Soft"` → `warm-soft`).
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "preset".into() } else { out }
}

/// `base` if `taken` doesn't hold it, else the first free of `base-2`, `base-3`…: a preset id no
/// other preset has (#4903).
pub fn free_id(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2u64..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).unwrap_or_else(|| base.to_string())
}

/// Serialise presets as a `.lcpreset` file (favourite/built-in flags are not exported).
pub fn to_lcpreset(presets: &[Preset]) -> String {
    let presets = presets.iter().map(|p| Preset { favorite: false, builtin: false, ..p.clone() }).collect();
    serde_json::to_string_pretty(&PresetFile { format: LCPRESET_FORMAT.into(), version: 1, presets }).unwrap_or_default()
}

/// Read a preset file by name: `.lcpreset` (a [`PresetFile`], a bare preset object or an array of
/// presets) or `.xmp` (a `crs:` preset).
pub fn parse_preset_file(name: &str, bytes: &[u8]) -> Result<Vec<Preset>, String> {
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Preset".into());
    let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_start_matches('\u{feff}');
    if ext == "xmp" || (ext != LCPRESET_EXT && text.trim_start().starts_with('<')) {
        return crate::crs::preset_from_xmp(text, &stem).map(|p| vec![p]).ok_or_else(|| "no develop settings in this XMP file".into());
    }
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not a preset file: {e}"))?;
    let list = match &v {
        Value::Object(o) if o.contains_key("presets") => {
            let f: PresetFile = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
            if f.format != LCPRESET_FORMAT {
                return Err(format!("unknown preset format `{}`", f.format));
            }
            f.presets
        }
        Value::Array(_) => serde_json::from_value(v).map_err(|e| e.to_string())?,
        _ => vec![serde_json::from_value(v).map_err(|e| e.to_string())?],
    };
    let mut out = Vec::new();
    for mut p in list {
        if !p.settings.is_object() {
            return Err(format!("preset `{}` has no settings object", p.name));
        }
        p.builtin = false;
        p.favorite = false;
        if p.name.trim().is_empty() {
            p.name = stem.clone();
        }
        if p.group.trim().is_empty() {
            p.group = "Imported Presets".into();
        }
        out.push(p);
    }
    Ok(out)
}

/// Expand files/folders (recursively, bounded: see [`crate::walk`]) into preset files
/// (`.lcpreset`, `.xmp`).
pub fn expand_preset_paths(paths: &[String]) -> Vec<String> {
    let preset_file = |p: &Path| {
        let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        ext == LCPRESET_EXT || ["xmp", "lrtemplate", "zip", "lmp", "mplumpack", crate::cmd::mask_effect_files::EFFECT_EXT].contains(&ext.as_str())
    };
    let mut out = Vec::new();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            let w = crate::walk::files_in(path, None, crate::walk::Limits::default(), preset_file);
            out.extend(w.files.into_iter().map(|f| f.to_string_lossy().to_string()));
        } else {
            out.push(p.clone());
        }
    }
    out
}

/// How long a preview whose photo didn't load stands before the photo is read again.
pub(crate) const AUTO_WB_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether the Auto white balance worked out for settings `a` is the one for `b`: the same white balance as asked, the
/// same positive of the scan, and the same camera profile, infrared and hot pixel settings the file is read with. Other settings
/// (a slider, a crop) change no pixel the Auto is measured on.
fn same_auto(a: &DevelopSettings, b: &DevelopSettings) -> bool {
    a.wb == b.wb
        && crate::cmd::converts_alike(a, b)
        && a.profile == b.profile
        && a.infrared == b.infrared
        && a.removes_hot_pixels() == b.removes_hot_pixels()
}

impl Session {
    /// The settings after applying `preset` to photo `id` at `amount`: [`Session::preset_composed`], and
    /// for a photo on Auto that the preset converts differently, the Auto white balance of that positive
    /// (as the commit of an edit works it out: [`Session::refresh_auto_wb`]), also when the preset's Auto comes from
    /// another photo. The UI's hover previews and
    /// thumbnails use this, so hovering shows what a click commits. A preset that converts alike costs
    /// nothing more; the others are worked out once and remembered ([`Session::auto_wb_memo`]).
    pub fn preset_applied(&mut self, id: PhotoId, preset: &Preset, amount: f64) -> Option<DevelopSettings> {
        const MEMO: usize = 64;
        let current = self.develop_of(id)?;
        let mut d = self.preset_composed(id, preset, amount)?;
        // a preset that names only the balance choice measures the scan again, as `preset.apply` does
        let names = preset.settings.get("negative").and_then(serde_json::Value::as_object).is_some_and(|n| n.contains_key("measured"));
        let remeasure = crate::cmd::choice_needs_measuring(&current, &d, names);
        // (a preset that names white balance numbers and no mode, on a photo on Auto, stores them as they are:
        // `preset.apply` keeps them, and so does the preview)
        let keeps_numbers = crate::cmd::preset_keeps_wb_numbers(&preset.settings, &current, &d);
        if !remeasure && (keeps_numbers || !crate::needs_own_auto(&current, &d)) {
            return Some(d);
        }
        let profiles = self.media.camera_profiles_stamp();
        let denoised = self.denoise.generation;
        // (an edit that changes only develop settings, a slider step say, leaves the pixels as they were: the entries
        // that ask for the same Auto stand, see `same_auto`)
        let develop_only = self.auto_wb_memo_at == self.catalog.revision
            || self
                .catalog
                .aspects_since(self.auto_wb_memo_at)
                .is_some_and(|a| a == lightcraft_catalog::Aspects::NONE || a == lightcraft_catalog::Aspects::DEVELOP);
        if !develop_only || self.auto_wb_memo_profiles != profiles || self.auto_wb_memo_denoise != denoised {
            self.auto_wb_memo.clear();
        }
        self.auto_wb_memo_at = self.catalog.revision;
        // (a failed one is dropped once it is old enough, to be tried again)
        self.auto_wb_memo.retain(|(_, _, _, failed, _)| failed.is_none_or(|at| at.elapsed() < AUTO_WB_RETRY));
        // (keyed by whether the scan is measured again too: a preset that names the current measurement composes to
        // the same settings as one that doesn't, and only the second one measures)
        if let Some((_, asked, done, _, _)) = self
            .auto_wb_memo
            .iter()
            .find(|(photo, asked, _, _, again)| *photo == id && *again == remeasure && (*asked == d || (!remeasure && same_auto(asked, &d))))
        {
            if *asked == d {
                return Some(done.clone());
            }
            // (the Auto is the only thing the read changes)
            d.wb = done.wb;
            return Some(d);
        }
        let asked = d.clone();
        // (a photo whose pixels don't load is remembered too, with the white balance it had: it is tried once
        // for a few seconds, not on every frame the panel draws)
        let failed = if let Err(e) = crate::cmd::remeasure_for_choice(self, id, &current, &mut d, names, false, "preset.apply") {
            // nothing to show but the photo's own settings
            log::warn!("Measuring photo {} for a preview: {e}", id.0);
            d = (*current).clone();
            Some(web_time::Instant::now())
        } else if crate::cmd::preset_keeps_wb_numbers(&preset.settings, &current, &d) {
            None
        } else if let Err(e) = self.refresh_auto_wb(id, &current, &mut d) {
            log::warn!("Auto white balance on photo {}: {e}", id.0);
            Some(web_time::Instant::now())
        } else {
            None
        };
        if self.auto_wb_memo.len() >= MEMO {
            self.auto_wb_memo.remove(0);
        }
        // (the decode may have recorded an as-shot white, which is a change: the revision is read after it)
        self.auto_wb_memo_at = self.catalog.revision;
        self.auto_wb_memo_profiles = profiles;
        self.auto_wb_memo_denoise = denoised;
        self.auto_wb_memo.push((id, asked, d.clone(), failed, remeasure));
        Some(d)
    }

    /// The settings after applying `preset` to photo `id` at `amount`, an Auto white balance as the preset carries it.
    /// The numbers of a preset on Auto are those of the photo it was saved from: they are the result's white balance
    /// here, and the callers that store the result work out the photo's own (the commit of `preset.apply` on a photo
    /// in the catalog, and the import commit on its new records, whose pixels it reads first).
    ///
    /// The settings the preset names are computed on the photo's import state ([`lightcraft_catalog::Photo::import_defaults`])
    /// when a default preset recorded one (`import_look`); a photo without one (its settings came
    /// from an XMP sidecar or a catalog import, which record none) composes them on its current
    /// settings instead, since the camera defaults are not its import state. Either way, the
    /// settings the preset does not name keep the photo's values (issue #2159). The `preset.apply`
    /// command, the hover previews and the thumbnails share this, white balance preparation
    /// included ([`apply_preset_to_photo`]).
    ///
    /// Quiet: the panel calls this for every visible row on every frame, so a preset that falls back
    /// is reported by the `preset.apply` command only ([`Session::preset_composed_reporting`]).
    pub fn preset_composed(&self, id: PhotoId, preset: &Preset, amount: f64) -> Option<DevelopSettings> {
        let mut d = self.preset_composed_reporting(id, preset, amount).map(|(d, _, _)| d)?;
        let photo = self.catalog.photo(id)?;
        let current = self.develop_of(id)?;
        if crate::orientation_change(current.orientation, d.orientation).is_some() {
            let import_has_area = || photo.import_look.as_ref().is_some_and(|l| l.lens_blur.area.is_some());
            let supplied = crate::Supplied::of_preset(preset, amount, import_has_area);
            self.turn_kept_geometry(id, photo, Some(&current), supplied, &mut d);
        }
        Some(d)
    }

    /// [`Self::preset_composed`], and whether the photo kept its own profile because the preset's is made for another
    /// camera than the photo's ([`Self::profile_fits_photo`]).
    pub fn preset_composed_kept(&self, id: PhotoId, preset: &Preset, amount: f64) -> Option<(DevelopSettings, bool)> {
        self.preset_composed_reporting(id, preset, amount).map(|(d, kept, _)| (d, kept))
    }

    /// [`Self::preset_composed_kept`], also telling what fell back to the photo's own settings, for the explicit apply
    /// to report once.
    pub fn preset_composed_reporting(&self, id: PhotoId, preset: &Preset, amount: f64) -> Option<(DevelopSettings, bool, PresetFallbacks)> {
        let current = self.develop_of(id)?;
        let photo = self.catalog.photo(id)?;
        // The original is read only below 100 %: the panel asks for every visible row at 100 % on
        // every frame, and then neither the import state nor a copy of the photo's settings is built.
        let original = photo.import_look.as_ref().filter(|_| (amount - 1.0).abs() >= 1e-9).map(|_| photo.import_defaults());
        // the photo's source is read only for a preset that needs it (one white balance number):
        // the panel asks for every visible row on every frame
        let info = if crate::cmd::wb_partial_names_one_field(&preset.settings) { self.source_info(id) } else { Default::default() };
        let fits = |profile: &str| profile_fits(&self.lut_profiles, profile, photo.as_ref());
        Some(apply_preset_to_photo_reporting(preset, &current, original.as_ref(), amount, &info, &fits))
    }

    /// Add imported presets. Identical presets (same name, group and settings) already present are
    /// skipped; id clashes get a fresh id. Returns the ids added.
    pub fn add_presets(&mut self, presets: Vec<Preset>) -> Vec<String> {
        self.add_presets_each(presets).into_iter().flatten().collect()
    }

    /// [`Self::add_presets`] reporting per preset, in order: its id, or `None` when it was skipped
    /// as already present. One call indexes the library once, so an importer adds a whole file's
    /// presets through it rather than one at a time.
    pub fn add_presets_each(&mut self, presets: Vec<Preset>) -> Vec<Option<String>> {
        self.add_presets_from_files(presets.into_iter().map(|p| (crate::profile_refs::kept_files(&p.settings), p)).collect())
    }

    /// [`Self::add_presets_each`] for presets whose profile references were resolved since their files were read, which
    /// may have given them a fingerprint: each with the files its reference kept in the file ([`crate::profile_refs::kept_files`]).
    pub(crate) fn add_presets_from_files(&mut self, presets: Vec<(Option<crate::profile_refs::KeptFiles>, Preset)>) -> Vec<Option<String>> {
        use crate::profile_refs::KeptFiles;
        use std::collections::{HashMap, HashSet};
        // indexed: a collection of 10 000+ presets was quadratic (minutes) to import
        let mut ids: HashSet<String> = self.presets.iter().map(|q| q.id.clone()).collect();
        // (name, group, settings): a preset is looked up rather than compared with every namesake.
        // Every number is keyed as an f64 with -0.0 folded into 0.0: `0` and `0.0` are unequal
        // `Value`s with equal hashes, so a crafted file of them would collide in one bucket.
        // shortcut: integers past 2^53 lose precision in the key, so two such presets are one
        type Key = (String, String, serde_json::Value);
        // For a preset that names a profile (`profile.look`), what its reference resolved to is not in the key, and the
        // files it finds its profile by are beside it. A preset repeats one with its key
        // - if its file had no fingerprint, whatever it resolved to now (its profile may have been renamed since, and the
        //   stored preset still has it)
        // - else if that one keeps the same files, as any other can apply another profile, now or once one is imported.
        //   One that kept only the first of the profiles that filled in there repeats it, too (the others did here since)
        let key_of = |p: &Preset| -> (Key, Option<KeptFiles>) {
            let mut settings = canonical_numbers(&p.settings);
            let files = crate::profile_refs::take_resolved(&mut settings);
            ((p.name.clone(), p.group.clone(), settings), files)
        };
        // the files each key's presets keep (empty: none keeps one), and kept before
        let mut present: HashMap<Key, HashSet<KeptFiles>> = HashMap::new();
        let and_earlier = |files: Option<KeptFiles>| files.into_iter().flat_map(KeptFiles::and_earlier);
        for (key, files) in self.presets.iter().map(key_of) {
            present.entry(key).or_default().extend(and_earlier(files));
        }
        // the next suffix to try per generated id, so a batch of clashes doesn't probe from 2 each time
        let mut next_suffix: HashMap<String, u32> = HashMap::new();
        let mut added = Vec::with_capacity(presets.len());
        for (in_file, mut p) in presets {
            let (key, files) = key_of(&p);
            let repeats = |kept: &HashSet<KeptFiles>| {
                in_file.as_ref().zip(files.as_ref()).is_none_or(|(in_file, now)| kept.contains(in_file) || kept.contains(now))
            };
            if present.get(&key).is_some_and(repeats) {
                added.push(None);
                continue;
            }
            if p.id.trim().is_empty() || p.id.starts_with("lc.") || ids.contains(&p.id) {
                let base = format!("user.{}", slug(&format!("{}-{}", p.group, p.name)));
                let mut id = base.clone();
                let n = next_suffix.entry(base.clone()).or_insert(2);
                while ids.contains(&id) {
                    id = format!("{base}-{n}");
                    *n += 1;
                }
                p.id = id;
            }
            p.builtin = false;
            ids.insert(p.id.clone());
            present.entry(key).or_default().extend(and_earlier(files));
            added.push(Some(p.id.clone()));
            self.presets.push(p);
        }
        added
    }
}

/// `v` with every number replaced by its f64 (`-0.0` as `0.0`), so equal numbers hash and compare alike.
fn canonical_numbers(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Number(n) => n.as_f64().and_then(|f| serde_json::Number::from_f64(f + 0.0)).map_or_else(|| v.clone(), Value::Number),
        Value::Array(a) => Value::Array(a.iter().map(canonical_numbers).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), canonical_numbers(x))).collect()),
        _ => v.clone(),
    }
}

fn p(group: &str, id: &str, name: &str, settings: serde_json::Value) -> Preset {
    Preset { id: format!("lc.{id}"), name: name.into(), group: group.into(), settings, favorite: false, builtin: true }
}

pub fn builtin() -> Vec<Preset> {
    vec![
        p(
            "Color",
            "warm-glow",
            "Warm Glow",
            json!({"treatment": "color", "wb": {"mode": "custom", "temp": 7200.0, "tint": 8.0}, "light": {"contrast": 8.0, "shadows": 12.0}, "color": {"vibrance": 18.0}}),
        ),
        p(
            "Color",
            "cool-morning",
            "Cool Morning",
            json!({"treatment": "color", "wb": {"mode": "custom", "temp": 5600.0, "tint": -4.0}, "light": {"highlights": -20.0}, "color": {"vibrance": 10.0}, "grading": {"shadows": {"hue": 215.0, "sat": 12.0, "lum": 0.0}}}),
        ),
        p(
            "Color",
            "teal-orange",
            "Teal & Orange",
            json!({"treatment": "color", "grading": {"shadows": {"hue": 195.0, "sat": 28.0, "lum": 0.0}, "highlights": {"hue": 35.0, "sat": 22.0, "lum": 0.0}, "balance": 10.0}, "color": {"vibrance": 12.0}, "light": {"contrast": 14.0}}),
        ),
        p(
            "Color",
            "vivid-pop",
            "Vivid Pop",
            json!({"treatment": "color", "color": {"vibrance": 40.0, "saturation": 8.0}, "light": {"contrast": 18.0, "whites": 10.0, "blacks": -10.0}, "effects": {"clarity": 12.0}}),
        ),
        p(
            "Color",
            "soft-pastel",
            "Soft Pastel",
            json!({"treatment": "color", "light": {"contrast": -25.0, "highlights": -30.0, "shadows": 35.0, "blacks": 20.0}, "color": {"saturation": -18.0, "vibrance": 10.0}, "curve": {"shadows": 25.0}}),
        ),
        p(
            "Film",
            "faded-matte",
            "Faded Matte",
            json!({"treatment": "color", "curve": {"shadows": 40.0, "highlights": -15.0}, "light": {"contrast": -10.0}, "color": {"saturation": -12.0}, "grain": {"amount": 18.0, "size": 25.0, "roughness": 50.0}}),
        ),
        p(
            "Film",
            "warm-film",
            "Warm Film",
            json!({"treatment": "color", "wb": {"mode": "custom", "temp": 6900.0, "tint": 5.0}, "curve": {"shadows": 22.0}, "grading": {"highlights": {"hue": 45.0, "sat": 15.0, "lum": 0.0}}, "grain": {"amount": 22.0, "size": 30.0, "roughness": 55.0}, "vignette": {"amount": -12.0}}),
        ),
        p(
            "Film",
            "muted-film",
            "Muted Film",
            json!({"treatment": "color", "color": {"saturation": -25.0, "vibrance": 5.0}, "light": {"contrast": 10.0}, "curve": {"shadows": 18.0}, "grain": {"amount": 15.0}}),
        ),
        p(
            "B&W",
            "bw-high-contrast",
            "High Contrast B&W",
            json!({"treatment": "bw", "light": {"contrast": 45.0, "whites": 20.0, "blacks": -25.0}, "effects": {"clarity": 20.0}, "bw_mix": {"blue": -30.0, "red": 15.0}}),
        ),
        p("B&W", "bw-soft", "Soft B&W", json!({"treatment": "bw", "light": {"contrast": -15.0, "shadows": 25.0}, "curve": {"shadows": 15.0}})),
        p(
            "B&W",
            "bw-selenium",
            "Selenium Tone",
            json!({"treatment": "bw", "light": {"contrast": 20.0}, "grading": {"shadows": {"hue": 285.0, "sat": 18.0, "lum": 0.0}, "highlights": {"hue": 40.0, "sat": 10.0, "lum": 0.0}}}),
        ),
        p(
            "Landscape",
            "crisp-landscape",
            "Crisp Landscape",
            json!({"treatment": "color", "light": {"highlights": -45.0, "shadows": 30.0, "contrast": 12.0}, "effects": {"clarity": 22.0, "dehaze": 12.0, "texture": 15.0}, "color": {"vibrance": 25.0}}),
        ),
        p(
            "Landscape",
            "golden-hour",
            "Golden Hour",
            json!({"treatment": "color", "wb": {"mode": "custom", "temp": 7600.0, "tint": 12.0}, "light": {"highlights": -35.0, "shadows": 20.0}, "grading": {"highlights": {"hue": 38.0, "sat": 25.0, "lum": 5.0}}, "vignette": {"amount": -15.0}}),
        ),
        p(
            "Landscape",
            "blue-hour",
            "Blue Hour Boost",
            json!({"treatment": "color", "wb": {"mode": "custom", "temp": 5200.0, "tint": 6.0}, "light": {"shadows": 25.0, "exposure": 0.2}, "mixer": {"blue": {"hue": 0.0, "sat": 25.0, "lum": 0.0}, "purple": {"hue": 0.0, "sat": 15.0, "lum": 0.0}}}),
        ),
        p(
            "Portrait",
            "soft-skin",
            "Soft Skin",
            json!({"treatment": "color", "effects": {"texture": -25.0, "clarity": -10.0}, "light": {"contrast": -5.0, "shadows": 15.0}, "mixer": {"orange": {"hue": 0.0, "sat": -8.0, "lum": 10.0}}}),
        ),
        p(
            "Portrait",
            "bright-airy",
            "Bright & Airy",
            json!({"treatment": "color", "light": {"exposure": 0.45, "contrast": -15.0, "highlights": -40.0, "shadows": 40.0, "whites": 15.0}, "color": {"vibrance": 8.0, "saturation": -8.0}}),
        ),
        p(
            "Style",
            "moody",
            "Moody",
            json!({"treatment": "color", "light": {"exposure": -0.3, "contrast": 20.0, "highlights": -30.0, "blacks": -15.0}, "color": {"saturation": -20.0}, "grading": {"shadows": {"hue": 200.0, "sat": 15.0, "lum": -5.0}}, "vignette": {"amount": -30.0}}),
        ),
        p(
            "Style",
            "cinematic",
            "Cinematic",
            json!({"treatment": "color", "curve": {"shadows": 20.0, "highlights": -10.0}, "grading": {"shadows": {"hue": 190.0, "sat": 25.0, "lum": 0.0}, "highlights": {"hue": 30.0, "sat": 18.0, "lum": 0.0}}, "light": {"contrast": 15.0}, "vignette": {"amount": -20.0}}),
        ),
        // ---- Portrait
        p(
            "Portrait",
            "moody-portrait",
            "Moody Portrait",
            json!({"treatment": "color", "light": {"exposure": -0.25, "contrast": 20.0, "highlights": -30.0, "blacks": -12.0}, "color": {"saturation": -15.0}, "vignette": {"amount": -25.0, "midpoint": 40.0}, "mixer": {"orange": {"sat": 6.0}}}),
        ),
        p(
            "Portrait",
            "golden-glow",
            "Golden Glow",
            json!({"treatment": "color", "grading": {"highlights": {"hue": 40.0, "sat": 18.0, "lum": 0.0}, "midtones": {"hue": 35.0, "sat": 8.0, "lum": 0.0}}, "light": {"shadows": 15.0}, "effects": {"clarity": -8.0}}),
        ),
        p(
            "Portrait",
            "clean-studio",
            "Clean Studio",
            json!({"treatment": "color", "light": {"contrast": 10.0, "whites": 15.0, "blacks": -8.0}, "effects": {"texture": -10.0}, "color": {"vibrance": 5.0}}),
        ),
        // ---- Landscape
        p(
            "Landscape",
            "crisp-vista",
            "Crisp Vista",
            json!({"treatment": "color", "effects": {"dehaze": 15.0, "clarity": 18.0, "texture": 12.0}, "light": {"contrast": 12.0, "highlights": -25.0, "shadows": 18.0}, "color": {"vibrance": 20.0}}),
        ),
        p(
            "Landscape",
            "deep-sky",
            "Deep Sky",
            json!({"treatment": "color", "mixer": {"blue": {"lum": -25.0, "sat": 15.0}, "aqua": {"lum": -10.0}}, "light": {"highlights": -30.0}, "effects": {"dehaze": 10.0}}),
        ),
        p(
            "Landscape",
            "lush-greens",
            "Lush Greens",
            json!({"treatment": "color", "mixer": {"green": {"hue": 12.0, "sat": 18.0, "lum": 8.0}, "yellow": {"hue": 10.0, "sat": 10.0}}, "color": {"vibrance": 12.0}, "effects": {"clarity": 8.0}}),
        ),
        p(
            "Landscape",
            "desert-warmth",
            "Desert Warmth",
            json!({"treatment": "color", "mixer": {"orange": {"sat": 15.0, "lum": 5.0}, "yellow": {"hue": -8.0, "sat": 10.0}, "blue": {"sat": -10.0}}, "grading": {"highlights": {"hue": 38.0, "sat": 12.0, "lum": 0.0}}, "light": {"contrast": 10.0}}),
        ),
        p(
            "Landscape",
            "misty-morning",
            "Misty Morning",
            json!({"treatment": "color", "effects": {"dehaze": -18.0, "clarity": -12.0}, "light": {"contrast": -18.0, "highlights": -10.0}, "grading": {"shadows": {"hue": 210.0, "sat": 10.0, "lum": 0.0}}, "color": {"saturation": -10.0}}),
        ),
        // ---- Urban
        p(
            "Urban",
            "gritty-street",
            "Gritty Street",
            json!({"treatment": "color", "effects": {"clarity": 35.0, "texture": 20.0}, "light": {"contrast": 25.0, "blacks": -15.0}, "color": {"saturation": -30.0}, "vignette": {"amount": -18.0}}),
        ),
        p(
            "Urban",
            "neon-night",
            "Neon Night",
            json!({"treatment": "color", "mixer": {"magenta": {"sat": 20.0}, "purple": {"sat": 18.0}, "blue": {"sat": 12.0}, "aqua": {"sat": 15.0}}, "light": {"contrast": 18.0, "blacks": -12.0}, "color": {"vibrance": 15.0}, "grading": {"shadows": {"hue": 250.0, "sat": 15.0, "lum": 0.0}}}),
        ),
        p(
            "Urban",
            "concrete-cool",
            "Concrete Cool",
            json!({"treatment": "color", "grading": {"shadows": {"hue": 205.0, "sat": 14.0, "lum": 0.0}, "highlights": {"hue": 200.0, "sat": 6.0, "lum": 0.0}}, "color": {"saturation": -20.0}, "light": {"contrast": 12.0}, "effects": {"clarity": 15.0}}),
        ),
        p(
            "Urban",
            "faded-urban",
            "Faded Urban",
            json!({"treatment": "color", "curve": {"shadows": 30.0}, "color": {"saturation": -22.0}, "light": {"contrast": -8.0}, "grain": {"amount": 12.0, "size": 25.0, "roughness": 45.0}}),
        ),
        // ---- Food
        p(
            "Food",
            "fresh-bright",
            "Fresh & Bright",
            json!({"treatment": "color", "light": {"exposure": 0.25, "shadows": 20.0, "whites": 10.0}, "color": {"vibrance": 22.0}, "effects": {"texture": 15.0}}),
        ),
        p(
            "Food",
            "warm-table",
            "Warm Table",
            json!({"treatment": "color", "grading": {"midtones": {"hue": 32.0, "sat": 10.0, "lum": 0.0}}, "mixer": {"orange": {"sat": 10.0}, "red": {"sat": 8.0}}, "light": {"contrast": 8.0}}),
        ),
        p(
            "Food",
            "dark-moody-food",
            "Dark & Moody",
            json!({"treatment": "color", "light": {"exposure": -0.3, "contrast": 22.0, "highlights": -20.0, "blacks": -15.0}, "effects": {"texture": 18.0}, "vignette": {"amount": -22.0}}),
        ),
        // ---- Seasons
        p(
            "Seasons",
            "autumn-gold",
            "Autumn Gold",
            json!({"treatment": "color", "mixer": {"green": {"hue": -30.0, "sat": -10.0}, "yellow": {"hue": -15.0, "sat": 15.0}, "orange": {"sat": 18.0}}, "grading": {"highlights": {"hue": 40.0, "sat": 10.0, "lum": 0.0}}}),
        ),
        p(
            "Seasons",
            "winter-blue",
            "Winter Blue",
            json!({"treatment": "color", "grading": {"shadows": {"hue": 215.0, "sat": 18.0, "lum": 0.0}, "highlights": {"hue": 205.0, "sat": 8.0, "lum": 0.0}}, "color": {"saturation": -12.0}, "light": {"whites": 12.0}}),
        ),
        p(
            "Seasons",
            "spring-fresh",
            "Spring Fresh",
            json!({"treatment": "color", "mixer": {"green": {"hue": 10.0, "sat": 12.0, "lum": 10.0}, "magenta": {"sat": 10.0}}, "light": {"shadows": 15.0}, "color": {"vibrance": 15.0}}),
        ),
        p(
            "Seasons",
            "summer-haze",
            "Summer Haze",
            json!({"treatment": "color", "effects": {"dehaze": -12.0}, "curve": {"shadows": 18.0}, "grading": {"highlights": {"hue": 45.0, "sat": 14.0, "lum": 0.0}}, "light": {"contrast": -10.0}}),
        ),
        // ---- Vintage
        p(
            "Vintage",
            "instant-70s",
            "Instant ’70s",
            json!({"treatment": "color", "curve": {"shadows": 28.0, "highlights": -18.0}, "grading": {"shadows": {"hue": 170.0, "sat": 14.0, "lum": 0.0}, "highlights": {"hue": 45.0, "sat": 18.0, "lum": 0.0}}, "color": {"saturation": -10.0}, "vignette": {"amount": -15.0}, "grain": {"amount": 20.0, "size": 30.0, "roughness": 55.0}}),
        ),
        p(
            "Vintage",
            "cross-process",
            "Cross Process",
            json!({"treatment": "color", "grading": {"shadows": {"hue": 230.0, "sat": 25.0, "lum": 0.0}, "highlights": {"hue": 60.0, "sat": 25.0, "lum": 0.0}}, "light": {"contrast": 22.0}, "color": {"saturation": 10.0}}),
        ),
        p(
            "Vintage",
            "bleach-bypass",
            "Bleach Bypass",
            json!({"treatment": "color", "color": {"saturation": -40.0}, "light": {"contrast": 35.0, "highlights": -15.0}, "effects": {"clarity": 15.0}}),
        ),
        // ---- B&W toners
        p(
            "B&W",
            "bw-sepia",
            "Sepia Tone",
            json!({"treatment": "bw", "grading": {"shadows": {"hue": 32.0, "sat": 22.0, "lum": 0.0}, "highlights": {"hue": 42.0, "sat": 18.0, "lum": 0.0}}, "curve": {"shadows": 10.0}}),
        ),
    ]
}

#[derive(Clone, Debug, Serialize)]
pub struct ProfileInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub group: &'static str,
}

/// Our base profiles (rendering looks). Implemented in the pipeline.
pub const PROFILES: &[ProfileInfo] = &[
    ProfileInfo { id: "lc.color", name: "Color", group: "Basic" },
    ProfileInfo { id: "lc.neutral", name: "Neutral", group: "Basic" },
    ProfileInfo { id: "lc.vivid", name: "Vivid", group: "Basic" },
    ProfileInfo { id: "lc.landscape", name: "Landscape", group: "Basic" },
    ProfileInfo { id: "lc.portrait", name: "Portrait", group: "Basic" },
    ProfileInfo { id: "lc.mono", name: "Monochrome", group: "Basic" },
    ProfileInfo { id: "lc.film.warm-print", name: "Warm Print", group: "Film" },
    ProfileInfo { id: "lc.film.cool-fade", name: "Cool Fade", group: "Film" },
    ProfileInfo { id: "lc.film.golden-hour", name: "Golden Hour", group: "Film" },
    ProfileInfo { id: "lc.film.faded-slide", name: "Faded Slide", group: "Film" },
    ProfileInfo { id: "lc.cine.teal-amber", name: "Teal & Amber", group: "Cinematic" },
    ProfileInfo { id: "lc.cine.night-blue", name: "Night Blue", group: "Cinematic" },
    ProfileInfo { id: "lc.cine.desert-heat", name: "Desert Heat", group: "Cinematic" },
    ProfileInfo { id: "lc.cine.neon-dusk", name: "Neon Dusk", group: "Cinematic" },
    ProfileInfo { id: "lc.muted.matte-soft", name: "Matte Soft", group: "Muted" },
    ProfileInfo { id: "lc.muted.bleached", name: "Bleached", group: "Muted" },
    ProfileInfo { id: "lc.muted.pastel-haze", name: "Pastel Haze", group: "Muted" },
    ProfileInfo { id: "lc.muted.quiet-green", name: "Quiet Green", group: "Muted" },
    ProfileInfo { id: "lc.bw.mono-rich", name: "Mono Rich", group: "B&W" },
    ProfileInfo { id: "lc.bw.red-filter", name: "Mono Red Filter", group: "B&W" },
    ProfileInfo { id: "lc.bw.soft", name: "Mono Soft", group: "B&W" },
    ProfileInfo { id: "lc.bw.sepia", name: "Sepia Tone", group: "B&W" },
];

/// Profile groups in menu/browser order.
pub fn profile_groups() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for p in PROFILES {
        if !out.contains(&p.group) {
            out.push(p.group);
        }
    }
    out
}

/// A profile by id.
pub fn profile(id: &str) -> Option<&'static ProfileInfo> {
    PROFILES.iter().find(|p| p.id == id)
}

/// How many recently used profiles the profile menu lists.
pub const RECENT_PROFILES: usize = 5;

impl Session {
    /// A profile by id, looking up built-in profiles first, measured camera looks second, then imported LUT and
    /// camera profiles.
    pub fn profile_info(&self, id: &str) -> Option<(&str, &str)> {
        if let Some(p) = profile(id) {
            return Some((p.name, p.group));
        }
        if let Some(l) = crate::camera_looks::find(id) {
            return Some((l.name.as_str(), l.group.as_str()));
        }
        if let Some(p) = self.lut_profiles.iter().find(|p| p.id == id) {
            return Some((p.name.as_str(), p.group.as_str()));
        }
        self.dcp_profiles.iter().find(|p| p.id == id).map(|p| (p.name.as_str(), crate::cmd::dcp_profiles::DCP_GROUP))
    }

    /// Whether a photo's profile setting `id` names a profile this library can't render with: one that was deleted (a
    /// history step or snapshot from before keeps its id), an imported camera profile whose file is missing or damaged,
    /// or an imported LUT that couldn't be loaded. The photo then renders without it; the id stays, so the profile is
    /// used again once it is back. `develop.profile` refuses to choose such a profile.
    pub fn profile_is_missing(&self, id: &str) -> bool {
        // (an empty id renders as Color)
        if id.is_empty() || profile(id).is_some() || crate::camera_looks::find(id).is_some() {
            return false;
        }
        if let Some(p) = self.lut_profiles.iter().find(|p| p.id == id) {
            return !p.usable(&self.media.imported_profiles);
        }
        !(self.dcp_profiles.iter().any(|p| p.id == id) && self.media.camera_profiles.contains_key(id))
    }

    /// The imported profiles as (id, name, group): LUT profiles, then camera profiles (`.dcp`). A camera profile
    /// whose file is missing or damaged (not loaded when the library opened) is left out, so it can't be chosen; its
    /// entry stays and it is offered again once the file is back.
    pub fn imported_profiles(&self) -> Vec<(String, String, String)> {
        let luts = self.lut_profiles.iter().map(|p| (p.id.clone(), p.name.clone(), p.group.clone()));
        let dcps = self
            .dcp_profiles
            .iter()
            .filter(|p| self.media.camera_profiles.contains_key(&p.id))
            .map(|p| (p.id.clone(), p.name.clone(), crate::cmd::dcp_profiles::DCP_GROUP.to_string()));
        luts.chain(dcps).collect()
    }

    /// Remember `id` as the most recently applied profile.
    pub fn note_profile_used(&mut self, id: &str) {
        self.profile_recent.retain(|p| p != id);
        self.profile_recent.insert(0, id.to_string());
        self.profile_recent.truncate(RECENT_PROFILES);
    }

    /// The photo the profile menu is for (the active one): a creative profile made for another camera is left out of
    /// it.
    fn menu_photo(&self) -> Option<lightcraft_catalog::PhotoId> {
        self.selection.active.or_else(|| self.selection.ids.first().copied()).filter(|id| self.catalog.photo(*id).is_some())
    }

    /// Whether photo `photo` can use profile `id`: a measured look needs its camera's raw, and an imported profile
    /// can name a camera restriction. The menu, direct edits and carried settings use the same rule.
    pub fn profile_fits_photo(&self, id: &str, photo: PhotoId) -> bool {
        let target = self.catalog.photo(photo).map_or(ProfileTarget::Camera(PhotoCamera::default()), |p| ProfileTarget::Photo(p));
        profile_fits(&self.lut_profiles, id, target)
    }

    /// `partial` (settings carried from another photo or a preset onto photo `photo`, whose settings are `current`)
    /// applied to `current`, without its profile group when the profile it carries can't go on the photo
    /// ([`Self::profile_fits_photo`]): the photo keeps its own profile and Amount (the whole group) and takes the rest.
    /// The carried profile is the partial's own `profile.id`, else `source` (the profile of the photo the edit comes
    /// from: an Auto Sync delta that changes only the Amount names no id). A photo kept so is counted for the running
    /// command's result (`keptOwnProfile`, [`Session::kept_own_profile`], decided by [`kept_own_profile`]), and this
    /// carry's own answer is returned with the settings: whether it kept the photo's own profile, which
    /// [`Session::develop_op_carried`] decides a no-op by. The one place Sync, Paste, Paste from Previous and Auto Sync
    /// decide this ([`profile_left_out`]).
    pub fn carried_onto(
        &self,
        photo: lightcraft_catalog::PhotoId,
        source: Option<&str>,
        current: &DevelopSettings,
        partial: &Value,
    ) -> (DevelopSettings, bool) {
        let asked = lightcraft_develop::apply_partial(current, partial, 1.0);
        if !profile_left_out(partial, source, &|id| self.profile_fits_photo(id, photo)) {
            return (asked, false);
        }
        let fitted = lightcraft_develop::apply_partial(current, &without_profile(partial), 1.0);
        let kept = kept_own_profile(&current.profile, &asked.profile, &fitted.profile);
        if kept {
            self.note_kept_own_profile(photo);
        }
        (fitted, kept)
    }

    /// Why profile `id` can't go on photo `photo` ([`Self::profile_fits_photo`]), naming the camera it is made for and
    /// the photo's: `None` when it can. A request that names the profile for one photo (`develop.profile`,
    /// `develop.merge`) is refused with this.
    pub fn profile_misfit(&self, id: &str, photo: lightcraft_catalog::PhotoId) -> Option<String> {
        if self.profile_fits_photo(id, photo) {
            return None;
        }
        if let Some(look) = crate::camera_looks::find(id) {
            // (a DNG is developed with its own colour, so say so only for one; a JPEG or another camera's raw isn't a DNG problem)
            let dng = self.catalog.photo(photo).is_some_and(|p| p.format.eq_ignore_ascii_case("DNG"));
            return Some(format!("“{}” renders {} raws only{}", look.name, look.model, if dng { ", not DNG files made from them" } else { "" }));
        }
        let p = self.lut_profiles.iter().find(|x| x.id == id)?;
        let model = p.camera_model().unwrap_or_default();
        let camera = self.catalog.photo(photo).map(|ph| ph.meta.camera.clone()).unwrap_or_default();
        // (a photo whose camera isn't recorded fits every profile: this one's camera is another)
        Some(format!("profile “{}” is made for the {model} only; this photo is from {camera}", p.name))
    }

    /// [`Self::imported_profiles`] as the profile menu and browser offer them for the active photo: without those
    /// made for another camera than its own.
    pub fn offered_profiles(&self) -> Vec<(String, String, String)> {
        let mut imported = self.imported_profiles();
        if let Some(photo) = self.menu_photo() {
            imported.retain(|(id, _, _)| self.profile_fits_photo(id, photo));
        }
        imported
    }

    /// The profiles of `ids` (the favourites or the recent ones) the profile menu and browser offer for the active
    /// photo, as (id, name, group): built-in profiles, compatible measured looks, and [`Self::offered_profiles`].
    /// Profiles hidden for this photo stay in the shortcuts and can reappear on another photo.
    pub fn offered_shortcuts(&self, ids: &[String]) -> Vec<(String, String, String)> {
        let photo = self.menu_photo();
        let imported = self.offered_profiles();
        ids.iter()
            .filter_map(|id| {
                if let Some(p) = profile(id) {
                    return Some((p.id.to_string(), p.name.to_string(), p.group.to_string()));
                }
                if let Some(look) = crate::camera_looks::find(id) {
                    return photo
                        .filter(|&photo| self.profile_fits_photo(id, photo))
                        .map(|_| (look.id.clone(), look.name.clone(), look.group.clone()));
                }
                imported.iter().find(|p| &p.0 == id).cloned()
            })
            .collect()
    }

    /// What is said about imported profile `id` in the profile menu and browser: its colour table's state and why,
    /// the camera it is made for (the fields of [`crate::cmd::lut_profiles::LutProfile::report_fields`]); `None` for
    /// any other profile.
    pub fn imported_profile_report(&self, id: &str) -> Option<Value> {
        let p = self.lut_profiles.iter().find(|p| p.id == id)?;
        let mut v = json!({"id": p.id});
        p.report_fields_in(&mut v, &self.media.imported_profiles);
        Some(v)
    }

    /// The profile menu: favourites, recent, then every group (`profiles.menu`), filtered for the active photo.
    pub fn profile_menu(&self) -> Value {
        let item =
            |p: &ProfileInfo| json!({"id": p.id, "name": p.name, "group": p.group, "favorite": self.profile_favorites.iter().any(|f| f == p.id)});
        let imported = self.offered_profiles();
        let fits = |id: &str| imported.iter().any(|p| p.0 == id) || !self.lut_profiles.iter().any(|p| p.id == id);
        let imported_item = |(id, name, group): &(String, String, String)| {
            let mut v = json!({"id": id, "name": name, "group": group, "favorite": self.profile_favorites.contains(id), "imported": true});
            if let Some(d) = self.dcp_profiles.iter().find(|d| &d.id == id) {
                v["cameraModel"] = json!(d.camera_model);
            }
            // (its colour table's state and why, the camera it is made for, and all of it in words: `note`)
            if let Some(p) = self.lut_profiles.iter().find(|p| &p.id == id) {
                p.report_fields_in(&mut v, &self.media.imported_profiles);
            }
            v
        };
        let lut_item = |id: &str| imported.iter().find(|p| p.0 == id).map(imported_item);
        // the measured camera looks the active photo renders (`camera_looks`); none without one
        let here = self.menu_photo().and_then(|a| self.catalog.photo(a)).map(|p| crate::camera_looks::for_photo(p)).unwrap_or_default();
        let look_item = |id: &str| {
            here.iter().find(|l| l.id == id).map(|l| {
                json!({
                    "id": l.id,
                    "name": l.name,
                    "group": l.group,
                    "description": l.description,
                    "favorite": self.profile_favorites.iter().any(|f| f == id),
                    "camera": l.model,
                })
            })
        };
        // (why the active photo shows its starting look instead of the measured look it has set)
        let notice = self.active().and_then(|a| self.missing_look(a));
        let list =
            |ids: &[String]| ids.iter().filter_map(|id| profile(id).map(item).or_else(|| look_item(id)).or_else(|| lut_item(id))).collect::<Vec<_>>();
        let mut groups: Vec<Value> = profile_groups()
            .into_iter()
            .map(|g| json!({"name": g, "profiles": PROFILES.iter().filter(|p| p.group == g).map(item).collect::<Vec<_>>()}))
            .collect();
        // then the looks, by their groups, before imported profiles as in `profiles.list`
        let mut look_groups: Vec<&str> = here.iter().map(|l| l.group.as_str()).collect();
        look_groups.dedup();
        for g in look_groups {
            let profiles: Vec<Value> = here.iter().filter(|l| l.group == g).filter_map(|l| look_item(&l.id)).collect();
            groups.push(json!({"name": g, "profiles": profiles}));
        }
        // imported LUT profiles by their groups, then camera profiles
        let mut lut_groups: Vec<&str> = self.lut_profiles.iter().filter(|p| fits(&p.id)).map(|p| p.group.as_str()).collect();
        lut_groups.sort_unstable();
        lut_groups.dedup();
        // the camera profiles' group once, last (a LUT group of the same name joins it rather than showing twice)
        lut_groups.retain(|g| *g != crate::cmd::dcp_profiles::DCP_GROUP);
        if imported.iter().any(|p| p.2 == crate::cmd::dcp_profiles::DCP_GROUP) {
            lut_groups.push(crate::cmd::dcp_profiles::DCP_GROUP);
        }
        for g in lut_groups {
            let profiles: Vec<Value> = imported.iter().filter(|p| p.2 == g).map(imported_item).collect();
            groups.push(json!({"name": g, "profiles": profiles, "imported": true}));
        }
        let mut menu = json!({
            "favorites": list(&self.profile_favorites),
            "recent": list(&self.profile_recent),
            "groups": groups,
        });
        if let Some(why) = notice {
            menu["notice"] = json!(why.to_string());
        }
        menu
    }
}

/// Whether `preset` names the Auto white balance mode: what it stores for it are the numbers of the photo it was saved
/// from, so the photo that gets it needs its own ([`Session::preset_applied`], the import commit).
pub(crate) fn preset_brings_auto_wb(preset: &Preset) -> bool {
    preset.settings.get("wb").and_then(|w| w.get("mode")).and_then(Value::as_str) == Some("auto")
}

/// Apply `preset` to a photo's settings `current` at `amount` (1.0 = 100 %), composing on
/// `original` (the photo's import state; `None`: `current` itself, see [`Preset::apply_on`]): the
/// one path every caller that puts a preset on a photo takes (the `preset.apply` command,
/// thumbnails and hover previews through [`Session::preset_applied`], importing with a preset,
/// import defaults), so all of them show and store the same result. A preset on Auto gives the photo
/// the numbers of the photo it was saved from, not this photo's Auto: the callers that store the result
/// work that out on the photo's pixels afterwards (the commit of `preset.apply`, and the import commit
/// for its new records), and [`Session::preset_applied`] does for the previews.
///
/// `info` is the photo's source: a hand-written preset may name one white balance number only, and
/// then it means what a one-field partial means (`prepare_photo_for_wb_partial`, shared with
/// `develop.merge`, issue #2910): the photo (and its original) are brought onto the preset's scale
/// with the photo's own as-shot white first, and the result is put back on the scale the photo is
/// edited on. Without an import state a zero (or negative) `amount` returns `current` exactly as it
/// was, before any preparation, so a preview at nothing never turns As Shot into Custom; with one,
/// 0 % is the import state's value for each setting the preset names ([`Preset::apply_on`]). A NaN
/// `amount` changes nothing.
///
/// `fits` says whether a profile can go on the photo ([`profile_fits`]): a preset whose profile is made for another
/// camera than the photo's leaves the photo its own profile and Amount (it would render as no profile there) and
/// applies the rest; the `bool` returned says so, for the command's report.
pub fn apply_preset_to_photo(
    preset: &Preset,
    current: &DevelopSettings,
    original: Option<&DevelopSettings>,
    amount: f64,
    info: &lightcraft_pipeline::SourceInfo,
    fits: &dyn Fn(&str) -> bool,
) -> (DevelopSettings, bool) {
    let (next, kept, _) = apply_preset_to_photo_reporting(preset, current, original, amount, info, fits);
    (next, kept)
}

/// [`apply_preset_to_photo`], also telling what fell back ([`Preset::apply_on_reporting`]). Logs
/// nothing: the caller that applies on purpose reports it once.
pub fn apply_preset_to_photo_reporting(
    preset: &Preset,
    current: &DevelopSettings,
    original: Option<&DevelopSettings>,
    amount: f64,
    info: &lightcraft_pipeline::SourceInfo,
    fits: &dyn Fn(&str) -> bool,
) -> (DevelopSettings, bool, PresetFallbacks) {
    if amount.is_nan() || (amount <= 0.0 && original.is_none()) {
        return (current.clone(), false, PresetFallbacks::default());
    }
    let prepared = crate::cmd::prepare_photo_for_wb_partial(current, &preset.settings, info);
    let on_kelvin_scale = prepared.is_some() && info.raw && !info.relative_wb;
    let base = prepared.as_ref().unwrap_or(current);
    let prepared_original = original.map(|o| crate::cmd::prepare_photo_for_wb_partial(o, &preset.settings, info).unwrap_or_else(|| o.clone()));
    let apply = |preset: &Preset| {
        let (mut next, fallbacks) = preset.apply_on_reporting(base, prepared_original.as_ref().unwrap_or(base), amount);
        if on_kelvin_scale {
            lightcraft_pipeline::local::normalize_wb(&mut next, info);
        }
        // a preset carries no Upright correction: the photo keeps its own, turned with it, or
        // solves its own for another mode
        crate::upright_transfer::settle_preset(current, &mut next, &preset.settings);
        (next, fallbacks)
    };
    // the profile the preset composes at `amount` decides (below half Amount that is the import state's, not the
    // preset's: [`Preset::apply_on`]): one that can't go on the photo is left out whole (its Amount too), and the photo
    // keeps its own, as the commit does ([`fit_profile`]), so the preview is what is stored. The preset's own profile
    // that can't go on the photo is left out as well whenever the photo's would change, an Amount carried alone on it
    // included. The photo kept its own only when the preset would have changed it ([`kept_own_profile`]: at 0 % it would
    // not)
    let (asked, asked_fallbacks) = apply(preset);
    let choice = |p: &Profile| (p.id.clone(), p.amount);
    let changes = choice(&asked.profile) != choice(&current.profile);
    if fits(&asked.profile.id) || !(changes || profile_left_out(&preset.settings, None, fits)) {
        return (asked, false, asked_fallbacks);
    }
    let (fitted, fallbacks) = apply(&Preset { settings: without_profile(&preset.settings), ..preset.clone() });
    let kept = kept_own_profile(&current.profile, &asked.profile, &fitted.profile);
    (fitted, kept, fallbacks)
}

/// Whether a photo kept its own profile because the one carried to it can't go on it, decided from the settings: `own`
/// is its profile group before the edit, `asked` the group the edit would have given it without the camera rule, and
/// `fitted` the group it has after. Counted only when the edit would have changed the profile and the photo ends with
/// its own. The one rule every `keptOwnProfile` report goes by (commands, sidecar reads, file and catalogue imports).
pub fn kept_own_profile(own: &Profile, asked: &Profile, fitted: &Profile) -> bool {
    // (the profile and its Amount: the raw's own local tone mapping is carried whatever the profile)
    let choice = |p: &Profile| (p.id.clone(), p.amount);
    choice(asked) != choice(own) && choice(fitted) == choice(own)
}

/// The camera rule where settings are written for `target` whose profile group is `own`: `next` keeps
/// `own` when its profile cannot be rendered ([`profile_fits`]) and isn't the photo's
/// own. Returns whether it did ([`kept_own_profile`]). [`crate::sidecar::merge_into`] and [`Session::develop_op`] (the
/// commit of every edit) apply it, so no edit puts a profile on a photo that renders without it (a photo whose own profile
/// stopped fitting, imported again for another camera, keeps it: an edit doesn't take the photo's choice away).
pub fn fit_profile<'a>(
    luts: &[crate::cmd::lut_profiles::LutProfile],
    target: impl Into<ProfileTarget<'a>>,
    own: &Profile,
    next: &mut DevelopSettings,
) -> bool {
    if next.profile.id == own.id || profile_fits(luts, &next.profile.id, target) {
        return false;
    }
    let asked = std::mem::replace(&mut next.profile, own.clone());
    // (the profile and its Amount stay the photo's own; the raw's own local tone mapping is the edit's)
    next.profile.camera_local_tone = asked.camera_local_tone;
    kept_own_profile(own, &asked, &next.profile)
}

/// Whether a photo whose edits come in steps (an import: the default preset, the sidecar, an import preset, the
/// catalogue's settings) still kept its own profile after a step that took its profile group from `before` to
/// `after`, the step itself keeping it (`step_kept`) or not: a later step that changes the profile or its Amount ends
/// it; one that changes only the raw's own local tone mapping doesn't (the choice [`kept_own_profile`] compares).
pub fn still_kept(kept: bool, before: &Profile, after: &Profile, step_kept: bool) -> bool {
    step_kept || (kept && before.id == after.id && before.amount == after.amount)
}

/// Whether the profile group of `partial` (settings carried onto a photo) is left out because the profile it carries
/// can't go on that photo (`fits`, [`profile_fits`]): the carried profile is `partial`'s `profile.id`, else `source`
/// (the profile of the photo the edit comes from). A partial without a profile group carries none. The one rule
/// [`Session::carried_onto`] and [`apply_preset_to_photo`] go by: what decides is the profile carried, not whether
/// the target's own profile id would change, so an Amount carried alone never moves a profile the photo kept.
pub fn profile_left_out(partial: &Value, source: Option<&str>, fits: &dyn Fn(&str) -> bool) -> bool {
    // (a profile group that carries neither the profile nor its Amount, the raw's own local tone mapping alone, carries
    // nothing the camera rule is about)
    let Some(group) = partial.get("profile").filter(|g| PROFILE_CHOICE.iter().any(|k| g.get(k).is_some())) else { return false };
    group.get("id").and_then(Value::as_str).or(source).is_some_and(|id| !fits(id))
}

/// What of a profile group names the profile and its strength: what the camera rule leaves out ([`without_profile`]).
const PROFILE_CHOICE: [&str; 3] = ["id", "amount", "look"];

/// `partial` without the profile it carries: its profile group's choice of profile and Amount ([`PROFILE_CHOICE`]).
/// The rest of the group (the raw's own local tone mapping, `camera_local_tone`) is not the profile's and is carried
/// as it is; a group left with nothing is dropped.
fn without_profile(partial: &Value) -> Value {
    let mut out = partial.clone();
    if let Some(o) = out.as_object_mut() {
        if let Some(g) = o.get_mut("profile").and_then(Value::as_object_mut) {
            for k in PROFILE_CHOICE {
                g.remove(k);
            }
        }
        if o.get("profile").is_some_and(|g| g.as_object().is_none_or(serde_json::Map::is_empty)) {
            o.remove("profile");
        }
    }
    out
}

/// Facts available when checking a profile. Measured looks need a photo's format as well as its camera.
pub enum ProfileTarget<'a> {
    Photo(&'a Photo),
    Camera(PhotoCamera<'a>),
}

impl<'a> From<&'a Photo> for ProfileTarget<'a> {
    fn from(photo: &'a Photo) -> Self {
        Self::Photo(photo)
    }
}

impl<'a> From<PhotoCamera<'a>> for ProfileTarget<'a> {
    fn from(camera: PhotoCamera<'a>) -> Self {
        Self::Camera(camera)
    }
}

/// Whether `id` can render on `target`, accounting for measured camera looks and imported profile restrictions.
pub fn profile_fits<'a>(luts: &[crate::cmd::lut_profiles::LutProfile], id: &str, target: impl Into<ProfileTarget<'a>>) -> bool {
    let target = target.into();
    if lightcraft_pipeline::looks::is_look_profile(id) {
        return matches!(target, ProfileTarget::Photo(photo) if crate::camera_looks::renders(photo, id));
    }
    let camera = match target {
        ProfileTarget::Photo(photo) => photo_camera(&photo.meta),
        ProfileTarget::Camera(camera) => camera,
    };
    luts.iter().find(|p| p.id == id).is_none_or(|p| p.fits_camera(camera))
}

/// The camera of a photo whose metadata is `m`, as the camera rule compares it ([`PhotoCamera`]: its maker and model).
pub fn photo_camera(m: &lightcraft_catalog::Meta) -> PhotoCamera<'_> {
    PhotoCamera::new(&m.make, &m.camera)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_parse_and_apply() {
        let base = lightcraft_develop::DevelopSettings::default();
        let mut ids = std::collections::HashSet::new();
        for pr in builtin() {
            assert!(ids.insert(pr.id.clone()));
            let out = pr.apply(&base, 1.0);
            assert_ne!(out, base, "{} had no effect", pr.id);
        }
    }

    #[test]
    fn every_profile_has_a_look_and_ids_are_unique() {
        let looks = crate::pipeline::profiles::LOOK_IDS;
        let mut ids = std::collections::HashSet::new();
        for p in PROFILES {
            assert!(ids.insert(p.id), "{}", p.id);
            assert!(p.id == "lc.color" || looks.contains(&p.id), "{} has no look", p.id);
        }
        assert!(PROFILES.len() >= 22);
        assert_eq!(profile_groups(), ["Basic", "Film", "Cinematic", "Muted", "B&W"]);
    }

    #[test]
    fn creative_profiles_render_without_moving_the_sliders() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
        let before = s.develop_of(id).unwrap();
        let plain = s.render_now(id, 96, 96).unwrap().image;
        s.execute("develop.profile", &json!({"id": "lc.cine.teal-amber", "amount": 150})).unwrap();
        let after = s.develop_of(id).unwrap();
        assert_eq!((after.profile.id.as_str(), after.profile.amount), ("lc.cine.teal-amber", 150.0));
        let mut same = (*after).clone();
        same.profile = before.profile.clone();
        assert_eq!(same, *before, "only the profile changed");
        let looked = s.render_now(id, 96, 96).unwrap().image;
        assert_ne!(plain.as_bytes(), looked.as_bytes());
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Warm & Soft!"), "warm-soft");
        assert_eq!(slug("  "), "preset");
        assert_eq!(slug("B&W/Film 2"), "b-w-film-2");
    }

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lc-presets-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn lcpreset_export_import_roundtrip_keeps_groups() {
        let d = dir("rt");
        let mut s = Session::with_demo();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.6})).unwrap();
        s.execute("preset.create", &json!({"name": "Bright", "group": "Travel"})).unwrap();
        s.execute("develop.set", &json!({"control": "effects.clarity", "value": 30})).unwrap();
        s.execute("preset.create", &json!({"name": "Crisp", "group": "Street"})).unwrap();
        let mine: Vec<Preset> = s.presets.iter().filter(|p| !p.builtin).cloned().collect();
        assert_eq!(mine.len(), 2);
        let path = d.join("mine");
        let r = s.execute("preset.export", &json!({"path": path.to_string_lossy()})).unwrap();
        assert_eq!(r["count"], 2);
        let file = d.join("mine.lcpreset");
        assert!(file.is_file());
        let one = d.join("travel.lcpreset");
        s.execute("preset.export", &json!({"path": one.to_string_lossy(), "group": "Travel"})).unwrap();
        assert!(s.execute("preset.export", &json!({"path": one.to_string_lossy(), "group": "Nope"})).is_err());

        // a fresh session imports both files from the folder; the duplicate is skipped
        let mut t = Session::new();
        let r = t.execute("preset.import", &json!({"paths": [d.to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"].as_array().unwrap().len(), 2, "{r}");
        assert_eq!(r["skipped"], 1, "{r}");
        for p in &mine {
            let q = t.presets.iter().find(|q| q.name == p.name).unwrap();
            assert_eq!((&q.group, &q.settings, q.builtin), (&p.group, &p.settings, false));
        }
        // importing into the session that has them: everything is skipped, nothing duplicated
        let n = s.presets.len();
        let r = s.execute("preset.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        assert_eq!((r["skipped"].as_u64(), s.presets.len()), (Some(2), n));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn id_clashes_get_fresh_ids_and_bad_files_are_reported() {
        let d = dir("clash");
        let builtin = builtin().remove(0);
        let mut clash = builtin.clone();
        clash.settings = json!({"light": {"exposure": 1.0}});
        std::fs::write(d.join("a.lcpreset"), serde_json::to_string(&clash).unwrap()).unwrap();
        std::fs::write(d.join("b.lcpreset"), "{not json").unwrap();
        std::fs::write(d.join("c.lcpreset"), r#"{"format": "other", "version": 1, "presets": []}"#).unwrap();
        std::fs::write(d.join("notes.txt"), "ignored inside folders").unwrap();
        let mut s = Session::new();
        let r = s.execute("preset.import", &json!({"paths": [d.to_string_lossy()]})).unwrap();
        assert_eq!(r["failed"].as_array().unwrap().len(), 2, "{r}");
        let id = r["imported"][0]["id"].as_str().unwrap();
        assert_ne!(id, builtin.id);
        assert!(id.starts_with("user."));
        assert!(s.presets.iter().find(|p| p.id == builtin.id).unwrap().builtin, "built-in untouched");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn xmp_preset_file_imports_and_applies() {
        let d = dir("xmp");
        // Hand-written for this test (not a third-party preset).
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
            crs:PresetType="Normal" crs:Exposure2012="+0.30" crs:Shadows2012="+20" crs:GrainAmount="12">
            <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">Test Group</rdf:li></rdf:Alt></crs:Group>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        std::fs::write(d.join("Soft Lift.xmp"), x).unwrap();
        let mut s = Session::with_demo();
        let r = s.execute("preset.import", &json!({"paths": [d.join("Soft Lift.xmp").to_string_lossy()]})).unwrap();
        let id = r["imported"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(r["imported"][0]["name"], "Soft Lift", "file name when crs:Name is missing");
        assert_eq!(r["imported"][0]["group"], "Test Group");
        s.execute("preset.apply", &json!({"id": id})).unwrap();
        let dv = s.develop_of(s.active().unwrap()).unwrap();
        assert_eq!((dv.light.exposure, dv.light.shadows, dv.grain.amount), (0.3, 20.0, 12.0));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue #2159: a color preset after a B&W one brings the colors back. The treatment and the
    /// settings the color preset names take its values; a setting it does not name keeps the
    /// value the B&W preset gave it.
    #[test]
    fn a_color_preset_after_a_bw_one_returns_the_colors() {
        let mut s = Session::with_demo();
        s.execute("preset.apply", &json!({"id": "lc.bw-high-contrast"})).unwrap();
        let dv = s.develop_of(s.active().unwrap()).unwrap();
        assert_eq!(dv.treatment, lightcraft_develop::Treatment::Bw);
        s.execute("preset.apply", &json!({"id": "lc.warm-glow"})).unwrap();
        let dv = s.develop_of(s.active().unwrap()).unwrap();
        assert_eq!(dv.treatment, lightcraft_develop::Treatment::Color, "the color preset restores the treatment");
        assert_eq!(dv.light.contrast, 8.0, "the color preset's values, not the B&W preset's");
        assert_eq!(dv.light.whites, 20.0, "a setting the color preset doesn't name keeps the B&W preset's value");
    }

    /// A manual edit to a setting a preset does not name survives it, though the preset styles
    /// the same group (Bright & Airy names exposure, contrast, highlights, shadows and whites).
    /// The records logged on this thread while `f` runs (the engine's tests run on many threads).
    fn logged_during(f: impl FnOnce()) -> Vec<String> {
        use std::cell::RefCell;
        thread_local! { static LINES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) }; }
        struct Capture;
        impl log::Log for Capture {
            fn enabled(&self, _: &log::Metadata) -> bool {
                true
            }
            fn log(&self, r: &log::Record) {
                LINES.with(|l| {
                    if let Some(v) = l.borrow_mut().as_mut() {
                        v.push(r.args().to_string());
                    }
                });
            }
            fn flush(&self) {}
        }
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            log::set_logger(&Capture).expect("no other logger in the engine's tests");
            log::set_max_level(log::LevelFilter::Debug);
        });
        LINES.with(|l| *l.borrow_mut() = Some(Vec::new()));
        f();
        LINES.with(|l| l.borrow_mut().take()).unwrap_or_default()
    }

    /// A preset whose settings do not merge and whose mask does not parse (hand-written for this
    /// test): previewing it on every frame logs nothing, and an explicit apply reports each category
    /// once, without the preset's values or name, and keeps the photo's settings.
    #[test]
    fn a_failing_preset_is_reported_once_by_apply_and_never_by_previews() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let preset = Preset {
            id: "user.fallback".into(),
            name: "Fallback Fixture".into(),
            group: "User Presets".into(),
            settings: json!({"light": {"exposure": "very bright"}, "masks": [{"name": 7}]}),
            favorite: false,
            builtin: false,
        };
        s.presets.push(preset.clone());
        let before = s.develop_of(id).unwrap();
        let previews = logged_during(|| {
            for _frame in 0..5 {
                assert_eq!(s.preset_composed(id, &preset, 1.0).as_ref(), Some(&*before), "the preview falls back to the photo's settings");
            }
        });
        assert!(previews.is_empty(), "previews logged: {previews:?}");
        let applied = logged_during(|| {
            let _ = s.execute("preset.apply", &json!({"id": "user.fallback", "ids": [id.0]}));
        });
        assert_eq!(s.develop_of(id).unwrap(), before, "the apply keeps the photo's settings");
        let reports: Vec<&String> = applied.iter().filter(|l| l.starts_with("preset.apply:")).collect();
        assert_eq!(reports.iter().filter(|l| l.contains("did not merge")).count(), 1, "{applied:?}");
        assert_eq!(reports.iter().filter(|l| l.contains("did not parse")).count(), 1, "{applied:?}");
        for l in reports {
            assert!(!l.contains("very bright") && !l.contains("Fallback Fixture") && !l.contains("user.fallback"), "{l}");
        }
    }

    #[test]
    fn a_preset_keeps_a_setting_it_does_not_name_in_the_group_it_styles() {
        let mut s = Session::with_demo();
        s.execute("develop.set", &json!({"control": "light.blacks", "value": -30.0})).unwrap();
        s.execute("preset.apply", &json!({"id": "lc.bright-airy"})).unwrap();
        let dv = s.develop_of(s.active().unwrap()).unwrap();
        assert_eq!(dv.light.blacks, -30.0, "blacks is not named by the preset");
        assert_eq!(dv.light.exposure, 0.45, "exposure is named by the preset and takes its value");
    }

    /// Colours a partial preset does not name keep the photo's values. Deep Sky names only the
    /// blue and aqua mixer colours, and only their luminance and saturation.
    #[test]
    fn a_preset_keeps_the_mixer_colours_it_does_not_name() {
        let mut s = Session::with_demo();
        s.execute("develop.set", &json!({"control": "mixer.red.sat", "value": 20.0})).unwrap();
        s.execute("develop.set", &json!({"control": "mixer.blue.hue", "value": 15.0})).unwrap();
        s.execute("preset.apply", &json!({"id": "lc.deep-sky"})).unwrap();
        let dv = s.develop_of(s.active().unwrap()).unwrap();
        assert_eq!(dv.mixer.red.sat, 20.0, "a colour the preset doesn't name");
        assert_eq!(dv.mixer.blue.hue, 15.0, "a setting of a named colour that the preset doesn't name");
        assert_eq!(dv.mixer.blue.lum, -25.0, "a setting the preset names takes its value");
    }

    /// Settings that came from an XMP sidecar or a catalog import record no import look, so the
    /// camera defaults are not their original: a preset that names only some of their group keeps
    /// the rest.
    #[test]
    fn xmp_imported_exposure_whites_and_blacks_survive_crisp_landscape() {
        let mut s = Session::with_demo();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
        s.execute("develop.set", &json!({"control": "light.whites", "value": 10.0})).unwrap();
        s.execute("develop.set", &json!({"control": "light.blacks", "value": -20.0})).unwrap();
        let id = s.active().unwrap();
        assert!(s.catalog.photo(id).unwrap().import_look.is_none());
        s.execute("preset.apply", &json!({"id": "lc.crisp-landscape"})).unwrap();
        let dv = s.develop_of(id).unwrap();
        assert_eq!((dv.light.exposure, dv.light.whites, dv.light.blacks), (0.7, 10.0, -20.0));
        assert_eq!(dv.light.contrast, 12.0, "a setting the preset names takes its value");
    }

    /// Amount 0 applies nothing to a photo with no import look: the photo keeps every value, also
    /// the exposure that Bright & Airy names (a camera-default original would reset it to 0).
    #[test]
    fn amount_zero_applies_nothing_to_a_photo_without_an_import_look() {
        let mut s = Session::with_demo();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0})).unwrap();
        let id = s.active().unwrap();
        let before = s.develop_of(id).unwrap();
        s.execute("preset.apply", &json!({"id": "lc.bright-airy", "amount": 0})).unwrap();
        assert_eq!(s.develop_of(id).unwrap(), before);
    }

    /// With no import look, a preset's amount moves the named settings from the photo's current
    /// values: 50 % of Bright & Airy's exposure (0.45) from 2.0 is 1.225.
    #[test]
    fn a_preset_amount_without_an_import_look_is_measured_from_the_current_settings() {
        let mut s = Session::with_demo();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0})).unwrap();
        s.execute("preset.apply", &json!({"id": "lc.bright-airy", "amount": 50})).unwrap();
        let dv = s.develop_of(s.active().unwrap()).unwrap();
        assert!((dv.light.exposure - 1.225).abs() < 1e-9, "{}", dv.light.exposure);
    }

    /// A photo whose default preset recorded an import look measures a preset's amount from that
    /// look: 50 % is halfway from the look to the preset whatever the photo was edited to, and
    /// 0 % gives the look's value for the settings the preset names.
    #[test]
    fn a_preset_amount_is_measured_from_the_import_look_when_there_is_one() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let mut p = (**s.catalog.photo(id).unwrap()).clone();
        let mut look = p.camera_defaults();
        look.light.exposure = 0.5;
        look.light.blacks = -10.0;
        p.import_look = Some(std::sync::Arc::new(look.clone()));
        p.develop = std::sync::Arc::new(look);
        s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: p.id }).unwrap();
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0})).unwrap();
        s.execute("develop.set", &json!({"control": "light.blacks", "value": -30.0})).unwrap();
        s.execute("preset.apply", &json!({"id": "lc.bright-airy", "amount": 50})).unwrap();
        let dv = s.develop_of(id).unwrap();
        assert!((dv.light.exposure - 0.475).abs() < 1e-9, "{}", dv.light.exposure);
        assert_eq!(dv.light.blacks, -30.0, "a setting the preset doesn't name keeps the photo's edit");
        s.execute("preset.apply", &json!({"id": "lc.bright-airy", "amount": 0})).unwrap();
        let dv = s.develop_of(id).unwrap();
        assert_eq!(dv.light.exposure, 0.5, "amount 0 gives the import look's value for a setting the preset names");
    }

    /// A photo whose import look records a free crop aspect (null) but whose edits locked one
    /// gets the import value back at 0 % from a preset that names the aspect: the lock is not
    /// kept (the baseline of the amount contract), the cleared option is restored.
    #[test]
    fn amount_zero_restores_a_null_import_aspect() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let mut p = (**s.catalog.photo(id).unwrap()).clone();
        let look = p.camera_defaults();
        p.import_look = Some(std::sync::Arc::new(look.clone()));
        p.develop = std::sync::Arc::new(look);
        s.catalog.apply(lightcraft_catalog::Op::RemovePhoto { id: p.id }).unwrap();
        s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.execute("crop.aspect", &json!({"aspect": [3, 2]})).unwrap();
        assert!(s.develop_of(id).unwrap().crop.aspect.is_some(), "the aspect is locked for this test");
        let added = s.add_presets(vec![lightcraft_develop::Preset {
            id: "user.free-aspect".into(),
            name: "Free aspect".into(),
            group: "Test".into(),
            settings: json!({"crop": {"aspect": null}}),
            favorite: false,
            builtin: false,
        }]);
        s.execute("preset.apply", &json!({"id": added[0], "amount": 0})).unwrap();
        let dv = s.develop_of(id).unwrap();
        assert_eq!(dv.crop.aspect, None, "amount 0 gives the import look's free aspect back");
    }

    /// Two presets that differ only in the fingerprint their profile reference keeps follow different profile files:
    /// both are imported. The same preset without one (a reimport before its profile is there) is still the one
    /// imported before, as is the same preset with the fingerprint it keeps. Before, the fingerprint was left out of
    /// the comparison, and the second of two presets naming different files was skipped.
    #[test]
    fn presets_that_keep_different_fingerprints_are_both_imported() {
        let mut s = Session::new();
        let preset = |fingerprint: Option<&str>| {
            let mut look = json!({"name": "Portra", "group": "Pack B", "amount": 80.0});
            if let Some(f) = fingerprint {
                look["fingerprint"] = json!(f);
            }
            lightcraft_develop::Preset {
                id: String::new(),
                name: "Portra preset".into(),
                group: "Film".into(),
                settings: json!({"profile": {"look": look}}),
                favorite: false,
                builtin: false,
            }
        };
        let a = Some("0000000000000000000000000000000a");
        let b = Some("0000000000000000000000000000000b");
        let added = s.add_presets_each(vec![preset(a), preset(b), preset(None), preset(a)]);
        let kept: Vec<bool> = added.iter().map(Option::is_some).collect();
        assert_eq!(kept, [true, true, false, false], "{added:?}");
    }

    /// Issue #7489: preset previews (`preset_composed` / `preset_applied`) must turn kept masks
    /// and heal spots with the photo when the preset changes orientation, matching `preset.apply`.
    #[test]
    fn preset_preview_turns_kept_masks_and_spots_with_orientation() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.orientation = lightcraft_geom::Orientation::Normal;
        let spot = lightcraft_develop::Spot {
            points: vec![lightcraft_geom::Point::new(0.2, 0.3)],
            source_offset: Some(lightcraft_geom::Point::new(0.1, 0.0)),
            ..Default::default()
        };
        let mask = lightcraft_develop::Mask {
            id: 1,
            name: "Radial".into(),
            on_photo: true,
            components: vec![lightcraft_develop::MaskComponent {
                name: None,
                op: lightcraft_develop::MaskOp::default(),
                invert: false,
                shape: lightcraft_develop::MaskShape::Radial {
                    center: lightcraft_geom::Point::new(0.2, 0.3),
                    rx: 0.1,
                    ry: 0.1,
                    angle: 0.0,
                    feather: 0.5,
                    invert: false,
                },
            }],
            ..Default::default()
        };
        d.spots = vec![spot];
        d.masks = vec![mask];
        s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "Setup".into(), edited: None }).unwrap();
        let before = s.develop_of(id).unwrap();
        let rotated = serde_json::to_value(lightcraft_geom::Orientation::Normal.rotated(true)).unwrap();
        let preset = lightcraft_develop::Preset {
            id: "user.turn-90".into(),
            name: "Turn 90".into(),
            group: "Test".into(),
            settings: json!({"orientation": rotated}),
            favorite: false,
            builtin: false,
        };
        let preview = s.preset_composed(id, &preset, 1.0).unwrap();
        let preview_applied = s.preset_applied(id, &preset, 1.0).unwrap();
        assert_eq!(preview, preview_applied);
        assert_ne!(preview.orientation, before.orientation);
        assert_ne!(preview.masks, before.masks, "kept mask turns in preview");
        assert_ne!(preview.spots, before.spots, "kept spot turns in preview");

        s.presets.push(preset);
        s.execute("preset.apply", &json!({"id": "user.turn-90", "ids": [id.0]})).unwrap();
        let committed = s.develop_of(id).unwrap();
        assert_eq!(&preview, committed.as_ref(), "preview matches what preset.apply commits");
    }
}
