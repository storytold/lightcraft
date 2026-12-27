//! Profiles written as XMP files (issue #1001).
//!
//! A third-party creative profile is an XMP file whose `crs:PresetType` is `Look`: a name, a group
//! (`crs:Group`, else `crs:Cluster`), a UUID, whether it supports an Amount, develop settings of
//! its own, and usually a colour table (`crs:RGBTable` naming a `crs:Table_<id>` field). It is a
//! profile, not a preset: both `profile.import` and `preset.import` (files, folders and zips, since
//! packs mix the two) put it in the imported profiles ([`crate::cmd::lut_profiles`]), where presets
//! that name it find it ([`crate::profile_refs`]).
//!
//! Its settings apply at the profile's Amount like the built-in profiles' looks
//! ([`lightcraft_pipeline::profiles::Look`]), and its colour table is decoded
//! ([`lightcraft_pipeline::color_table::decode`]) and applied where a `.cube` LUT profile's table
//! is. A table that can't be used (damaged, or of a kind not known) leaves the profile with its
//! settings, marked with the reason, and the import says so. The library keeps a copy of the file
//! and reads the table from it again when it opens.
//!
//! Written from the files' observable structure (ISO 16684-1 XMP); no third-party code was used.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;
use crate::cmd::lut_profiles::{ColorTable, LookInfo, LutProfile};
use crate::crs::Props;

/// Most bytes of one profile XMP file (their colour tables make them a few hundred KB).
pub(crate) const MAX_XMP_BYTES: u64 = 64 << 20;

/// A profile read from an XMP file, not yet added.
#[derive(Clone, Debug)]
pub struct LookFile {
    /// The file it was read from (its stem), as the import's `failed` and `skipped` rows name it.
    pub file: String,
    pub name: String,
    pub group: String,
    pub info: LookInfo,
    /// The file's text: the library's copy.
    pub text: String,
    /// Its colour table, decoded (`None`: it has none, or none that can be used: see `info`).
    pub table: Option<lightcraft_pipeline::color_table::ColorTable>,
    /// What of the file's settings the profile can't apply (names for the import's report).
    pub unmapped: Vec<String>,
}

fn first<'a>(props: &'a Props, key: &str) -> Option<&'a str> {
    props.get(key).and_then(|v| v.first()).map(|s| s.trim()).filter(|s| !s.is_empty())
}

/// Whether the XMP properties `props` are a profile (`crs:PresetType="Look"`) rather than a preset.
pub fn is_look(props: &Props) -> bool {
    first(props, "crs:PresetType").is_some_and(|t| t.eq_ignore_ascii_case("look"))
}

/// The profile in `props` (a Look XMP's properties): `stem` names it when the file doesn't, `group`
/// (its folder) groups it when the file names no group or cluster. `text` (the file's text) is the library's copy:
/// one longer than the library reads back is refused here ([`check_size`]), so no import keeps a copy it would lose.
pub fn from_props(props: &Props, values: &crate::crs_masks::Values, stem: &str, group: Option<String>, text: &str) -> Result<LookFile, String> {
    // (the text measured is the one written, and read back within the limit when the library opens: a file with
    // invalid UTF-8 grows when each bad byte becomes U+FFFD, so the file's own length isn't what is kept)
    check_size(text.len())?;
    // (the name, group and UUID are written into the photos' sidecars as XML: characters XML can't hold, which a file
    // name may have, are dropped here, so no sidecar of a photo using the profile is unreadable)
    let name = xml_text(first(props, "crs:Name").unwrap_or(stem)).filter(|n| !n.is_empty()).unwrap_or_else(|| "Profile".into());
    let group = first(props, "crs:Group")
        .or_else(|| first(props, "crs:Cluster"))
        .map(str::to_string)
        .or(group)
        .and_then(|g| xml_text(&g))
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| "Imported".into());
    let (mut settings, mut unmapped) = crate::crs::to_partial_report(props, Some(values), crate::crs::Target::Any, crate::crs_masks::DEFAULT_ASPECT);
    if let Some(o) = settings.as_object_mut() {
        // a profile's look is tone and colour: not a profile of its own, framing or white balance (nor a process
        // version: the photo's own process renders it). What the file sets of them is left out, and said, as any
        // other setting the look doesn't carry is; a section that changes nothing ("As Shot") is nothing to say
        for (k, name) in [("profile", "Profile"), ("crop", "Crop"), ("geometry", "Geometry"), ("wb", "White balance"), ("process", "")] {
            let Some(v) = o.remove(k) else { continue };
            let base = lightcraft_develop::DevelopSettings::default();
            if !name.is_empty() && base.merged(&json!({ k: v })).is_ok_and(|d| d != base) {
                unmapped.push(name.into());
            }
        }
    }
    // settings that don't make develop settings are dropped rather than kept to fail later
    match lightcraft_develop::DevelopSettings::default().merged(&settings) {
        Ok(d) => unmapped.extend(left_out(&d)),
        Err(_) => {
            settings = json!({});
            unmapped.push("Settings".into());
        }
    }
    unmapped.retain(|u| !LOOK_FIELDS.contains(&u.as_str()) && !u.starts_with("Table_"));
    unmapped.sort();
    unmapped.dedup();
    let (color_table, table_error, table) = match first(props, "crs:RGBTable") {
        None => (ColorTable::None, String::new(), None),
        Some(id) => match first(props, &format!("crs:Table_{id}")).map(lightcraft_pipeline::color_table::decode) {
            Some(Ok(t)) => (ColorTable::Supported, String::new(), Some(t)),
            Some(Err(e)) => (ColorTable::NotSupported, e, None),
            None => (ColorTable::Missing, String::new(), None),
        },
    };
    let supports_amount = first(props, "crs:SupportsAmount").is_none_or(|v| !v.eq_ignore_ascii_case("false"));
    let uuid = first(props, "crs:UUID").and_then(xml_text).map(|u| u.to_ascii_lowercase()).unwrap_or_default();
    // the profile's own flags: the camera it is made for, and whether it is made for SDR only
    let camera_model = first(props, "crs:CameraModelRestriction").unwrap_or_default().to_string();
    let sdr_only = first(props, "crs:SupportsHighDynamicRange").is_some_and(|v| v.eq_ignore_ascii_case("false"));
    let curve_assumed = table.as_ref().is_some_and(lightcraft_pipeline::color_table::ColorTable::curve_assumed);
    let info = LookInfo { uuid, supports_amount, settings, color_table, table_error, curve_assumed, camera_model, sdr_only };
    Ok(LookFile { file: stem.to_string(), name, group, info, text: text.to_string(), table, unmapped })
}

/// `s` without the characters XML 1.0 can't hold (control characters other than tab, line feed and carriage return;
/// U+FFFE and U+FFFF), trimmed: `None` is never returned for text, the `Option` lets it chain.
fn xml_text(s: &str) -> Option<String> {
    let ok = |c: &char| matches!(*c, '\t' | '\n' | '\r') || (*c >= ' ' && *c != '\u{fffe}' && *c != '\u{ffff}');
    Some(s.chars().filter(ok).collect::<String>().trim().to_string())
}

/// The fields of a profile file that describe the profile rather than its look (never reported as
/// not carried over). `CameraModelRestriction` and `SupportsHighDynamicRange` are read into the
/// profile ([`LookInfo::camera_model`], [`LookInfo::sdr_only`]); the other `Supports…` flags are
/// informational (see [`LookInfo::sdr_only`]).
const LOOK_FIELDS: &[&str] = &[
    "PresetType",
    "Cluster",
    "Group",
    "UUID",
    "SupportsAmount",
    "SupportsColor",
    "SupportsMonochrome",
    "SupportsHighDynamicRange",
    "SupportsNormalDynamicRange",
    "SupportsSceneReferred",
    "SupportsOutputReferred",
    "CameraModelRestriction",
    "Copyright",
    "ContactInfo",
    "Version",
    "ProcessVersion",
    "RGBTable",
    "HasSettings",
    "Name",
    "ShortName",
    "SortName",
    "Description",
    "Amount",
];

/// What of `d` (a profile's settings over the defaults) its look leaves out: the settings sections
/// that differ once the look is applied to the defaults (Point Color, masks, lens corrections…),
/// named for the import's report.
fn left_out(d: &lightcraft_develop::DevelopSettings) -> Vec<String> {
    let look = lightcraft_pipeline::profiles::Look::new(d, true);
    let (Ok(Value::Object(want)), Ok(Value::Object(got))) = (serde_json::to_value(d), serde_json::to_value(look.at_full())) else {
        return Vec::new();
    };
    want.iter().filter(|(k, v)| got.get(k.as_str()) != Some(v)).map(|(k, _)| label(k)).collect()
}

/// A settings key (`pointColors`) as words (`Point colors`).
fn label(key: &str) -> String {
    let mut out = String::new();
    for (i, c) in key.chars().enumerate() {
        if i == 0 {
            out.extend(c.to_uppercase());
        } else if c.is_uppercase() {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether a profile whose copy (its text, as written) is `len` bytes is one the library can keep: the copy is read
/// back, when the library opens, within [`MAX_XMP_BYTES`], so a larger one (a zip's entry is unpacked within a larger
/// limit; invalid UTF-8 grows when replaced) is refused as its file's failure rather than imported and then lost.
pub(crate) fn check_size(len: usize) -> Result<(), String> {
    if len as u64 > MAX_XMP_BYTES {
        return Err(format!("too large for a profile file (more than {} MB)", MAX_XMP_BYTES >> 20));
    }
    Ok(())
}

/// The profile in XMP file `name` (`bytes`); `Ok(None)` when it is an XMP file of another kind (a
/// preset). A profile whose copy is larger than the library can read back is an error ([`check_size`]).
pub fn read_xmp(name: &str, bytes: &[u8], group: Option<String>) -> Result<Option<LookFile>, String> {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_start_matches('\u{feff}');
    let d = lightcraft_meta::parse_xmp(text).map_err(|e| e.to_string())?;
    if !is_look(&d.properties) {
        return Ok(None);
    }
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Profile".into());
    from_props(&d.properties, &d.values, &stem, group, text).map(Some)
}

fn is_xmp(p: &Path) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case("xmp"))
}

/// The profile XMP files in `paths` (single files, folders searched, zips opened), and the files
/// that couldn't be read (`[name, reason]`). In folders and zips, XMP files that aren't profiles
/// (presets) are passed over; a single one is reported.
pub fn files(paths: &[String]) -> (Vec<LookFile>, Vec<Value>) {
    let mut out = Vec::new();
    let mut failed = Vec::new();
    let stem = |f: &Path| f.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    // (a folder's file without a group of its own goes to the group `preset.import` gives it: the app's Import Presets
    // hands a folder to both commands, which then make one profile of it)
    let dir_group = |top: &Path, f: &Path| crate::preset_import::folder_group(top, f);
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            for f in crate::walk::files_in(path, None, crate::walk::Limits::default(), is_xmp).files {
                // an XMP file in a folder may be a preset, or a sidecar (passed over); one that
                // can't be read or isn't XMP is reported
                let read = lightcraft_catalog::safe_file::read_regular(&f, MAX_XMP_BYTES).map_err(|e| e.to_string());
                match read.and_then(|b| read_xmp(&f.to_string_lossy(), &b, dir_group(path, &f))) {
                    Ok(Some(l)) => out.push(l),
                    Ok(None) => {}
                    Err(e) => failed.push(json!([stem(&f), e])),
                }
            }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            // a zip that can't be read, or holds an entry that can't be unpacked, is reported (`profile.import`
            // reads it for its `.cube` files too, and reports the same failure once)
            let entries = lightcraft_catalog::safe_file::read_regular(path, crate::preset_import::MAX_ZIP_TOTAL as u64)
                .map_err(|e| e.to_string())
                .and_then(|b| crate::preset_import::read_zip(&b));
            let entries = match entries {
                Ok(e) => e,
                Err(e) => {
                    failed.push(json!([stem(path), e]));
                    continue;
                }
            };
            for (inner, data) in entries {
                let ip = Path::new(&inner);
                if !is_xmp(ip) {
                    continue;
                }
                // (the rule `preset.import` reads a zip's profiles by, however it finds the zip)
                match read_xmp(&inner, &data, crate::preset_import::zip_look_group(&inner, &stem(path))) {
                    Ok(Some(l)) => out.push(l),
                    Ok(None) => {}
                    Err(e) => failed.push(json!([stem(ip), e])),
                }
            }
        } else if is_xmp(path) {
            let read = lightcraft_catalog::safe_file::read_regular(path, MAX_XMP_BYTES).map_err(|e| e.to_string());
            match read.and_then(|b| read_xmp(p, &b, None)) {
                Ok(Some(l)) => out.push(l),
                Ok(None) => failed.push(json!([stem(path), "not a profile (an XMP preset: import it with Import Presets)"])),
                Err(e) => failed.push(json!([stem(path), e])),
            }
        }
    }
    (out, failed)
}

/// What [`add`] did.
pub struct Added {
    /// One row per profile: `{id, name, group, existing?, colorTable?, note?, unmapped?}`.
    pub rows: Vec<Value>,
    /// The profiles a dry run would add or update (nothing is kept): what its presets resolve
    /// against, in place of the session's profiles with the same id.
    pub provisional: Vec<LutProfile>,
    /// The files that couldn't be added (`[file, reason]`: their copy couldn't be written).
    pub failed: Vec<Value>,
    /// The files a later file of the batch stands in for (`[file, "replaced by <file>"]`): the same profile, or the
    /// same profile of the library, which the last file read replaces; and the files without a UUID that two profiles
    /// with different UUIDs share a name and group with, or whose profile's versions replace different profiles of the
    /// library and none has its UUID, or whose replacing file then couldn't be added (`[file, "not imported: …"]`). With
    /// [`Self::rows`] and
    /// [`Self::failed`], every file read has one row.
    pub skipped: Vec<Value>,
    /// Whether the session's profiles changed: the caller saves the prefs once, after its whole batch.
    pub changed: bool,
    /// The library's copies the new ones replace: kept until the prefs naming the new copies are saved, then
    /// removed ([`Session::remove_copies_after_prefs_save`]).
    pub replaced: Vec<PathBuf>,
    /// The library copies this batch put in the folder, under a name their profile didn't have
    /// ([`Session::remove_copies_after_prefs_save`]).
    pub written: Vec<PathBuf>,
}

impl Added {
    /// `luts` (the session's imported profiles) as they would be after a dry run.
    pub fn over(&self, luts: &[LutProfile]) -> Vec<LutProfile> {
        // (by id, so a large batch over a large library stays linear)
        let provisional: std::collections::HashMap<&str, &LutProfile> = self.provisional.iter().map(|q| (q.id.as_str(), q)).collect();
        let had: std::collections::HashSet<&str> = luts.iter().map(|p| p.id.as_str()).collect();
        let mut out: Vec<LutProfile> = luts.iter().map(|p| (*provisional.get(p.id.as_str()).unwrap_or(&p)).clone()).collect();
        out.extend(self.provisional.iter().filter(|q| !had.contains(q.id.as_str())).cloned());
        out
    }
}

/// The row an import reports for `p` (`unmapped`: what of its file's settings it leaves out). `existing`: it was
/// imported before; `updated`: and the file changed it (its name, group, settings, flags or what it renders with),
/// so it is not merely "already imported".
fn row(p: &LutProfile, existing: bool, updated: bool, unmapped: &[String]) -> Value {
    let mut r = json!({"id": p.id, "name": p.name, "group": p.group});
    if existing {
        r["existing"] = json!(true);
    }
    if existing && updated {
        r["updated"] = json!(true);
    }
    p.report_fields(&mut r);
    if !unmapped.is_empty() {
        r["unmapped"] = json!(unmapped);
    }
    r
}

/// Write `text` as the library's copy of profile `id` in `dir`: the copy, and the copy it replaces (`old`, the file it
/// had there, when the new text differs from it), or why it couldn't be written (the file's `failed` row). A changed
/// copy goes to a file of its own, named after its content ([`crate::cmd::lut_profiles::copy_name`]), and `old` is left
/// as it is: the saved prefs still name `old` with the profile's old settings, and until a save names the new file the
/// two must stay together. `old` goes once the prefs are saved ([`Session::remove_copies_after_prefs_save`]).
fn write_copy(
    dir: &Path,
    id: &str,
    old: &str,
    text: &str,
    dir_error: Option<&str>,
) -> Result<(crate::cmd::lut_profiles::ProfileCopy, Option<PathBuf>), String> {
    // (the saved path comes from the library's prefs: only a file directly in `dir` is the library's copy, never a
    // path that merely starts with it, `Profiles/../elsewhere`, issue #2565)
    let own = Path::new(old).file_name().map(|n| dir.join(n)).filter(|here| !old.is_empty() && here.as_path() == Path::new(old));
    // the same text again: the copy there is already the new one (also one an earlier version named)
    if let Some(here) = own
        .as_ref()
        .filter(|here| dir_error.is_none() && lightcraft_catalog::safe_file::read_regular(here, MAX_XMP_BYTES).is_ok_and(|b| b == text.as_bytes()))
    {
        return Ok((crate::cmd::lut_profiles::ProfileCopy { path: here.clone(), created: false }, None));
    }
    // (the id names the copy only when it is one file name, whatever the prefs it came from say)
    let stem = crate::cmd::lut_profiles::copy_stem(id, crate::cmd::lut_profiles::LUT_PREFIX)
        .ok_or_else(|| format!("profile id `{}` can't name a file", id.escape_debug()))?;
    let f = crate::cmd::lut_profiles::write_profile_copy(dir, &stem, "xmp", text.as_bytes(), dir_error)?;
    let old = own.filter(|o| *o != f.path);
    Ok((f, old))
}

/// The UUIDs of a group of files ([`last_of_each`]): none, one, or more than one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Uuids<'a> {
    None,
    One(&'a str),
    Several,
}

impl<'a> Uuids<'a> {
    fn of(uuid: &'a str) -> Self {
        if uuid.is_empty() { Uuids::None } else { Uuids::One(uuid) }
    }

    /// Those of two groups joined.
    fn with(self, other: Self) -> Self {
        match (self, other) {
            (Uuids::None, x) | (x, Uuids::None) => x,
            (Uuids::One(a), Uuids::One(b)) if a == b => Uuids::One(a),
            _ => Uuids::Several,
        }
    }
}

/// How many names a reason lists at most ([`sample`]).
const SAMPLE: usize = 5;

/// The first [`SAMPLE`] of `items` (`count` in all), and how many more there are: what a reason names stays short however
/// many there are.
fn sample(count: usize, items: impl Iterator<Item = String>) -> String {
    let shown: Vec<String> = items.take(SAMPLE).collect();
    match count.saturating_sub(shown.len()) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// A file of the batch with the profile of the library it replaces (its index), if any.
type TargetedLook = (LookFile, Option<usize>);

/// A row of the report's `skipped` with the place, in the list of kept files, of the file that replaces it (`None` for
/// one that nothing replaces).
type SkippedRow = (Value, Option<usize>);

/// `looks` (each file with the profile of the library it replaces, `lib`'s index) with one file for each profile:
/// the last one read, where the last one would stand after the import anyway. Files stand for one profile when they
/// share a UUID (a folder and its zip, two versions in a pack), when they replace the same profile of the library, or
/// when one without a UUID has the other's name and group (two profiles are the same by their UUIDs when both have
/// one, else by name and group), as long as that doesn't
/// make one profile of two that have different UUIDs. That is an equivalence (the groups are joined, never chained pairwise): no
/// profile is left out for a namesake's, and each file left out is a `skipped` row naming the file its group keeps.
///
/// A group is one profile, so what it is is decided for the group as a whole, never taken from the file that happens
/// to be kept: a kept file without a UUID takes its group's (the version of a profile without one is still that
/// profile, as when it is imported after it), and the kept file replaces the profile of the library its group
/// resolves to, the one its files replace. Files of a group that replace different profiles of the library (one by
/// its UUID, another by its name) resolve to the one with the group's UUID; when none has it, the group could be
/// either, and none of its files is imported (each has a `not imported` row). A batch then adds, reports and resolves
/// the same version in a dry run as in the import itself, the library it leaves is the same in any order of its files
/// (only which version is kept follows the order), and no two profiles share a UUID. ([`add`] leaves out a file
/// without a UUID that is the namesake of two, so which groups form never depends on the order the files are read
/// in.)
///
/// Each `skipped` row comes with the place in the kept list of the file that replaces it (`None` for a `not imported`
/// row), so [`add`] can say so when that file then fails.
fn last_of_each(looks: Vec<TargetedLook>, lib: &[LutProfile]) -> (Vec<TargetedLook>, Vec<SkippedRow>) {
    let n = looks.len();
    // union-find over the files; each group's UUIDs (more than one only through a library profile they all replace):
    // all that is asked of them is whether there is none, one (which) or more, so joining two groups is one step
    // however many files they hold
    let mut parent: Vec<usize> = (0..n).collect();
    let mut uuids: Vec<Uuids> = looks.iter().map(|l| Uuids::of(&l.0.info.uuid)).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while let Some(&up) = parent.get(i).filter(|&&up| up != i) {
            let grand = parent.get(up).copied().unwrap_or(up);
            if let Some(slot) = parent.get_mut(i) {
                *slot = grand;
            }
            i = up;
        }
        i
    }
    let join = |parent: &mut Vec<usize>, uuids: &mut Vec<Uuids>, a: usize, b: usize, firm: bool| {
        let (ra, rb) = (root(parent, a), root(parent, b));
        if ra == rb {
            return;
        }
        let both = uuids.get(ra).copied().unwrap_or(Uuids::None).with(uuids.get(rb).copied().unwrap_or(Uuids::None));
        if !firm && both == Uuids::Several {
            return;
        }
        if let Some(slot) = parent.get_mut(ra) {
            *slot = rb;
        }
        if let Some(slot) = uuids.get_mut(rb) {
            *slot = both;
        }
    };
    // The ties are found by indexing the files (by UUID, by the profile of the library they replace, by name and
    // group), never by comparing every pair: a batch of thousands of profiles (a zip holds up to its entry limit) is
    // grouped in time linear in its size, whether its files are all different or all namesakes.
    let mut by_uuid: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut by_target: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut by_name: std::collections::HashMap<(&str, &str), Vec<usize>> = std::collections::HashMap::new();
    for (i, l) in looks.iter().enumerate() {
        by_name.entry((l.0.name.as_str(), l.0.group.as_str())).or_default().push(i);
    }
    // first the firm ties: one UUID, one profile of the library replaced (joined to the first file of each: the
    // groups are the same as joining every pair)
    for (i, l) in looks.iter().enumerate() {
        if !l.0.info.uuid.is_empty() {
            let first = *by_uuid.entry(l.0.info.uuid.as_str()).or_insert(i);
            join(&mut parent, &mut uuids, first, i, true);
        }
        if let Some(t) = l.1 {
            let first = *by_target.entry(t).or_insert(i);
            join(&mut parent, &mut uuids, first, i, true);
        }
    }
    // then a file without a UUID joins its namesakes (two files with UUIDs are the same profile only by them, joined
    // above), never two UUIDs into one. A file without a UUID is a tie to every namesake, so the
    // namesakes of one join through the first of them without a UUID.
    let mut names: Vec<&Vec<usize>> = by_name.values().collect();
    // (in the order of the files, so what joins first is what came first)
    names.sort_unstable_by_key(|v| v.first().copied().unwrap_or(usize::MAX));
    for members in names {
        let Some(&plain) = members.iter().find(|&&i| looks.get(i).is_some_and(|l| l.0.info.uuid.is_empty())) else { continue };
        for &i in members {
            join(&mut parent, &mut uuids, plain, i, false);
        }
    }
    // each file's keeper: its group's last file
    let roots: Vec<usize> = (0..n).map(|i| root(&mut parent, i)).collect();
    let mut last: Vec<usize> = (0..n).collect();
    for (i, r) in roots.iter().enumerate() {
        if let Some(slot) = last.get_mut(*r) {
            *slot = i;
        }
    }
    let keeper: Vec<usize> = roots.iter().enumerate().map(|(i, r)| last.get(*r).copied().unwrap_or(i)).collect();
    let names: Vec<String> = keeper.iter().map(|k| looks.get(*k).map(|l| l.0.file.clone()).unwrap_or_default()).collect();
    let (mut kept, mut skipped) = (Vec::new(), Vec::new());
    let group_uuid: Vec<Option<String>> = roots
        .iter()
        .map(|r| match uuids.get(*r) {
            Some(Uuids::One(u)) => Some((*u).to_string()),
            _ => None,
        })
        .collect();
    // each group's target: the one profile of the library its files replace, else the one of them with its UUID.
    // Collected and resolved once per group (and a group that can't be imported says why once, its rows share it):
    // a group of thousands of versions, each replacing a different profile of the library, takes time and memory
    // linear in its size.
    let mut targets: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for (l, r) in looks.iter().zip(&roots) {
        targets.entry(*r).or_default().extend(l.1);
    }
    let resolved: std::collections::HashMap<usize, Result<Option<usize>, String>> = targets
        .into_iter()
        .map(|(r, mut t)| {
            t.sort_unstable();
            t.dedup();
            if t.len() <= 1 {
                return (r, Ok(t.first().copied()));
            }
            let uuid = match uuids.get(r) {
                Some(Uuids::One(u)) => Some(*u),
                _ => None,
            };
            let has_uuid = |&&k: &&usize| {
                let lib_uuid = lib.get(k).and_then(|p| p.look.as_ref()).map(|i| i.uuid.as_str()).unwrap_or_default();
                uuid.is_some_and(|u| !u.is_empty() && u == lib_uuid)
            };
            let mut by_uuid = t.iter().filter(has_uuid);
            if let (Some(k), None) = (by_uuid.next(), by_uuid.next()) {
                return (r, Ok(Some(*k)));
            }
            let named = sample(t.len(), t.iter().filter_map(|k| lib.get(*k)).map(|p| format!("{} / {}", p.group, p.name)));
            (r, Err(format!("not imported: the versions of its profile replace {} different profiles of the library ({named})", t.len())))
        })
        .collect();
    let group_target: Vec<Result<Option<usize>, String>> = roots.iter().map(|r| resolved.get(r).cloned().unwrap_or(Ok(None))).collect();
    // the files kept, by their place in `looks` (in order): where each keeper lands in `kept` (the keepers of groups
    // that aren't imported land nowhere: counting them would point a later group's rows at the wrong kept file)
    let kept_at: Vec<usize> = (0..n).filter(|i| keeper.get(*i) == Some(i) && group_target.get(*i).is_some_and(Result::is_ok)).collect();
    for (i, (((mut l, by), uuid), target)) in looks.into_iter().zip(names).zip(group_uuid).zip(group_target).enumerate() {
        let target = match target {
            Ok(t) => t,
            Err(why) => {
                skipped.push((json!([l.0.file, why]), None));
                continue;
            }
        };
        if keeper.get(i) == Some(&i) {
            if l.0.info.uuid.is_empty()
                && let Some(u) = uuid
            {
                l.0.info.uuid = u;
            }
            l.1 = target;
            kept.push(l);
        } else {
            let at = keeper.get(i).and_then(|k| kept_at.binary_search(k).ok());
            skipped.push((json!([l.0.file, format!("replaced by {by}")]), at));
        }
    }
    (kept, skipped)
}

/// Each file of `looks` with the profile of the library `lib` it replaces (its index): the one with its UUID, else
/// its namesake without one (that isn't another UUID's namesake too); for a file without a UUID, its namesake with
/// a UUID first. And the files left out (`skipped` rows).
///
/// The UUIDs of the profiles named `name` in `group`, the library's and the batch's, decide: one without a UUID is
/// the same profile as a namesake with one; the namesake of two different UUIDs could be either, so it joins neither:
/// the file is left out (its row says why), a profile of the library is replaced by neither. Which profile each file
/// is, and so what the import keeps, is then the same whatever order the files are read in, and no profile with a
/// UUID is lost to a namesake. Everything is looked up in indexes built once, so a batch of thousands of files over a
/// library of thousands of profiles takes time linear in their sizes.
fn with_targets(looks: Vec<LookFile>, lib: &[LutProfile]) -> (Vec<TargetedLook>, Vec<Value>) {
    use std::collections::{BTreeSet, HashMap};
    let mut named: HashMap<(String, String), BTreeSet<String>> = HashMap::new();
    let entries = lib
        .iter()
        .filter_map(|p| p.look.as_ref().map(|i| (&p.name, &p.group, &i.uuid)))
        .chain(looks.iter().map(|l| (&l.name, &l.group, &l.info.uuid)));
    for (name, group, uuid) in entries.filter(|e| !e.2.is_empty()) {
        named.entry((name.clone(), group.clone())).or_default().insert(uuid.clone());
    }
    // the library's profiles read from XMP: the first with each UUID, and per name and group the first with a UUID,
    // the first without one and the first of all (what a scan of the library in order would find)
    #[derive(Default)]
    struct Firsts {
        with_uuid: Option<usize>,
        without_uuid: Option<usize>,
        any: Option<usize>,
    }
    let mut by_uuid: HashMap<&str, usize> = HashMap::new();
    let mut by_name: HashMap<(&str, &str), Firsts> = HashMap::new();
    for (i, p) in lib.iter().enumerate() {
        let Some(info) = p.look.as_ref() else { continue };
        let f = by_name.entry((p.name.as_str(), p.group.as_str())).or_default();
        f.any.get_or_insert(i);
        if info.uuid.is_empty() {
            f.without_uuid.get_or_insert(i);
        } else {
            f.with_uuid.get_or_insert(i);
            by_uuid.entry(info.uuid.as_str()).or_insert(i);
        }
    }
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    // why a namesake of several UUIDs isn't imported, worked out once per name and group (its rows share it): many
    // files without a UUID that share a name and group with many UUIDs take time and memory linear in their number
    let mut ambiguous: HashMap<(String, String), String> = HashMap::new();
    for l in looks {
        let key = (l.name.clone(), l.group.clone());
        let uuids = named.get(&key).map_or(0, BTreeSet::len);
        let firsts = by_name.get(&(l.name.as_str(), l.group.as_str()));
        let target = if l.info.uuid.is_empty() {
            if uuids > 1 {
                let why = ambiguous.entry(key).or_insert_with_key(|key| {
                    let list = sample(uuids, named.get(key).into_iter().flatten().cloned());
                    format!("not imported: {uuids} profiles with different UUIDs ({list}) have its name and group")
                });
                skipped.push(json!([l.file, why.clone()]));
                continue;
            }
            firsts.and_then(|f| f.with_uuid.or(f.any))
        } else {
            by_uuid.get(l.info.uuid.as_str()).copied().or_else(|| firsts.and_then(|f| f.without_uuid).filter(|_| uuids <= 1))
        };
        out.push((l, target));
    }
    (out, skipped)
}

/// Add `looks` to the imported profiles (`dry`: report only). A profile imported before (the same
/// UUID, or the same name and group when it has none) keeps its id and is replaced: its name,
/// group, settings and the library's copy of its file are the new file's. It is reported as
/// `existing`, so a pack read by both import commands is imported once, and as `updated` too when the
/// file changed what the profile is or renders with (a new version, not the same file again). A file whose copy can't be
/// written is a `failed` row ([`Added::failed`]): the others are still added. Nothing is saved: the caller saves the
/// prefs after its whole batch, and [`Added::replaced`] goes once a save lands
/// ([`Session::remove_copies_after_prefs_save`]).
pub fn add(s: &mut Session, looks: Vec<LookFile>, dry: bool) -> Added {
    let mut out = Added {
        rows: Vec::new(),
        provisional: Vec::new(),
        failed: Vec::new(),
        skipped: Vec::new(),
        changed: false,
        replaced: Vec::new(),
        written: Vec::new(),
    };
    if looks.is_empty() {
        return out;
    }
    let dir = crate::cmd::lut_profiles::profiles_dir(s);
    // (a folder that can't be made fails each file's copy, reported with them)
    let dir_error = if dry { None } else { crate::cmd::lut_profiles::ready_profiles_dir(dir.as_deref()) };
    let mut taken: std::collections::HashSet<String> = s.lut_profiles.iter().map(|x| x.id.clone()).collect();
    let mut next = std::collections::HashMap::new();
    let (looks_with_target, left_out) = with_targets(looks, &s.lut_profiles);
    out.skipped.extend(left_out);
    // two files that replace the same profile keep the last, as two versions of one profile in a batch do: one
    // replacement, and the earlier file's row says which file replaced it
    let (looks, replaced) = last_of_each(looks_with_target, &s.lut_profiles);
    // the kept files that couldn't be added (their place in `looks`): the files they replace aren't either
    let mut kept_failed: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut provisional_ids = std::collections::HashSet::new();
    for (at, (l, target)) in looks.into_iter().enumerate() {
        let before = target.and_then(|i| s.lut_profiles.get(i)).cloned();
        let (mut p, existing) = match &before {
            Some(old) => {
                let mut p = old.clone();
                p.name = l.name.clone();
                p.group = l.group.clone();
                // (a version without a UUID is still the profile it replaces, which keeps its UUID for the presets
                // that name it by it)
                let uuid = p.look.as_ref().map(|i| i.uuid.clone()).filter(|_| l.info.uuid.is_empty());
                p.look = Some(l.info.clone());
                if let (Some(u), Some(i)) = (uuid, p.look.as_mut()) {
                    i.uuid = u;
                }
                (p, true)
            }
            None => {
                let Some(id) = crate::cmd::lut_profiles::mint_id(
                    crate::cmd::lut_profiles::LUT_PREFIX,
                    &format!("{}-{}", l.group, l.name),
                    &mut taken,
                    &mut next,
                ) else {
                    out.failed.push(json!([l.file, "no free profile id is left for it"]));
                    kept_failed.insert(at);
                    continue;
                };
                (
                    LutProfile {
                        id,
                        name: l.name.clone(),
                        group: l.group.clone(),
                        file: String::new(),
                        look: Some(l.info.clone()),
                        imported_as: None,
                    },
                    false,
                )
            }
        };
        if let Some(d) = dir.as_ref().filter(|_| !dry) {
            match write_copy(d, &p.id, &p.file, &l.text, dir_error.as_deref()) {
                Ok((f, old)) => {
                    let path = f.path.to_string_lossy().to_string();
                    // (a file that was there already may be named by other prefs; one restored under the name the
                    // profile has is still the one they may name)
                    if f.created && path != p.file {
                        out.written.push(f.path);
                    }
                    p.file = path;
                    out.replaced.extend(old);
                }
                // this file only: the profiles before and after it are still added
                Err(e) => {
                    if !existing {
                        taken.remove(&p.id);
                    }
                    out.failed.push(json!([l.file, e]));
                    kept_failed.insert(at);
                    continue;
                }
            }
        }
        // what the profile is (its name, group, settings and flags) changed, or what it renders with (its colour table
        // too, which its flags don't show): worked out the same way in a dry run, without publishing anything
        let described = before.as_ref().is_some_and(|b| (&b.name, &b.group, &b.look) != (&p.name, &p.group, &p.look));
        let renders_otherwise = s.media.imported_profiles.fingerprint(&p.id) != p.registration(None, l.table.clone()).fingerprint();
        if dry {
            out.rows.push(row(&p, existing, described || renders_otherwise, &l.unmapped));
            if !provisional_ids.insert(p.id.clone()) {
                out.provisional.retain(|q| q.id != p.id);
            }
            out.provisional.push(p);
            continue;
        }
        p.publish(&mut s.media.imported_profiles, None, l.table);
        out.rows.push(row(&p, existing, described || renders_otherwise, &l.unmapped));
        out.changed = true;
        match target.and_then(|i| s.lut_profiles.get_mut(i)) {
            Some(slot) => *slot = p,
            None => s.lut_profiles.push(p),
        }
    }
    // a file replaced by one that then failed (its copy couldn't be written, the Profiles folder couldn't be made) was
    // not replaced by anything: nothing of its profile was imported, and its row says so
    for (row, by) in replaced {
        match by.filter(|at| kept_failed.contains(at)) {
            Some(_) => {
                let file = row.get(0).cloned().unwrap_or(Value::Null);
                let by = row.get(1).and_then(Value::as_str).and_then(|r| r.strip_prefix("replaced by ")).unwrap_or_default().to_string();
                out.skipped.push(json!([file, format!("not imported: the file that replaces it ({by}) couldn't be imported")]));
            }
            None => out.skipped.push(row),
        }
    }
    if out.changed {
        // presets that name these profiles use them now, whether or not the list can be saved: the profiles are this
        // session's either way. The caller saves the list once, after the rest of its batch (issue #5769: a failed
        // save here stopped the batch midway)
        crate::profile_refs::refresh(s);
    }
    out
}

#[cfg(test)]
mod tests {
    fn file(f: &str, name: &str, uuid: &str) -> super::LookFile {
        let info = crate::cmd::lut_profiles::LookInfo { uuid: uuid.into(), supports_amount: true, ..Default::default() };
        super::LookFile { file: f.into(), name: name.into(), group: "G".into(), info, text: String::new(), table: None, unmapped: Vec::new() }
    }

    /// A group of files that isn't imported (its versions replace two profiles of the library, and none has its UUID)
    /// keeps no file, so its keeper has no place in the kept list: a later group's `replaced by` row points at its own
    /// keeper. Before, the rejected group's keeper was counted, and the row pointed at the next group's file (said
    /// `not imported` when that file then failed, though its own keeper was imported).
    #[test]
    fn a_rejected_groups_keeper_takes_no_place_in_the_kept_list() {
        let lib: Vec<crate::cmd::lut_profiles::LutProfile> = ["A", "B"]
            .iter()
            .map(|n| crate::cmd::lut_profiles::LutProfile {
                id: format!("lut:{n}"),
                name: (*n).into(),
                group: "G".into(),
                file: String::new(),
                look: Some(crate::cmd::lut_profiles::LookInfo::default()),
                imported_as: None,
            })
            .collect();
        let looks = vec![
            (file("r1", "A", "uz"), Some(0)),
            (file("r2", "B", "uz"), Some(1)),
            (file("g1", "C", "c1"), None),
            (file("g2", "C", "c1"), None),
            (file("h", "D", "d1"), None),
        ];
        let (kept, skipped) = super::last_of_each(looks, &lib);
        let kept: Vec<&str> = kept.iter().map(|k| k.0.file.as_str()).collect();
        assert_eq!(kept, ["g2", "h"]);
        let g1 = skipped.iter().find(|(r, _)| r[0] == "g1").unwrap();
        assert_eq!(g1.0[1], "replaced by g2");
        assert_eq!(g1.1.and_then(|at| kept.get(at)).copied(), Some("g2"), "the row points at its own keeper");
        assert!(
            skipped
                .iter()
                .filter(|(r, _)| r[0] == "r1" || r[0] == "r2")
                .all(|(r, at)| at.is_none() && r[1].as_str().unwrap().starts_with("not imported"))
        );
    }

    /// Issue #2565: a profile's saved copy path comes from the library's prefs, which anyone can edit. A path that
    /// only starts with the Profiles folder lexically (`Profiles/../elsewhere.xmp`) is not the library's copy: a
    /// reimport writes the new copy inside the folder, never through that path.
    #[test]
    fn a_reimport_never_writes_outside_the_profiles_folder() {
        let root = std::env::temp_dir().join(format!("lc-look-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Profiles");
        std::fs::create_dir_all(&dir).unwrap();
        let outside = dir.join("..").join("escaped.xmp");
        let (f, replaced) = super::write_copy(&dir, "lut:x", &outside.to_string_lossy(), "text", None).unwrap();
        assert!(!root.join("escaped.xmp").exists(), "written outside the Profiles folder");
        assert_eq!((f.path.parent(), replaced), (Some(dir.as_path()), None), "and the file outside isn't replaced");
        // the library's own copy (directly in the folder) is kept as it is: the same text is the copy already, other
        // text goes to a new file in the folder, and the old one is what the caller removes once the prefs are saved
        let own = dir.join("kept-name.xmp");
        std::fs::write(&own, "text").unwrap();
        let (same, replaced) = super::write_copy(&dir, "lut:x", &own.to_string_lossy(), "text", None).unwrap();
        assert_eq!((same.path, same.created, replaced), (own.clone(), false, None));
        let (new, replaced) = super::write_copy(&dir, "lut:x", &own.to_string_lossy(), "other", None).unwrap();
        let new = new.path;
        assert_eq!(new.parent(), Some(dir.as_path()));
        assert_eq!((std::fs::read_to_string(&new).unwrap(), std::fs::read_to_string(&own).unwrap()), ("other".into(), "text".into()));
        assert_eq!(replaced.as_deref(), Some(own.as_path()));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A saved id that isn't one file name never names the copy: with no copy path of its own, the write is refused
    /// rather than made at `Profiles/../escaped.xmp`.
    #[test]
    fn an_id_that_isnt_one_file_name_never_names_the_copy() {
        let root = std::env::temp_dir().join(format!("lc-look-copy-id-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Profiles");
        std::fs::create_dir_all(&dir).unwrap();
        for id in ["lut:../escaped", "lut:", "lut:..", "lut:a/b", "lut:a\\b", "../escaped"] {
            assert!(super::write_copy(&dir, id, "", "text", None).is_err(), "{id}");
        }
        assert!(!root.join("escaped.xmp").exists(), "written outside the Profiles folder");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        // ordinary slug ids name it as before
        assert_eq!(
            super::write_copy(&dir, "lut:pack-name-2", "", "text", None).unwrap().0.path,
            crate::cmd::lut_profiles::copy_name(&dir, "pack-name-2", "xmp", b"text")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
