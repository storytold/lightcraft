//! Imported profiles: `.cube` 3D LUTs used as creative profiles (Amount 0–200 % like the
//! built-in ones), and profiles written as XMP files (`crs:PresetType="Look"`, see
//! [`crate::look_profiles`]), which carry develop settings of their own and may carry a colour
//! table. A library on disk keeps a copy of each file in its `Profiles/` folder; the list lives in
//! the library's prefs, and the session's catalogue of what they render with
//! ([`lightcraft_pipeline::imported::ImportedProfiles`], `Session::media.imported_profiles`) is
//! rebuilt from them when the library opens. Render jobs take a snapshot of that catalogue.

use std::path::{Path, PathBuf};

use lightcraft_pipeline::lut::Lut3d;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// One imported LUT profile.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LutProfile {
    /// `lut:<slug>`.
    pub id: String,
    pub name: String,
    pub group: String,
    /// The library's copy of the `.cube` (or `.xmp`) file (empty without a library on disk).
    pub file: String,
    /// What a profile read from an XMP file brings besides its name (`None`: a `.cube` LUT).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<LookInfo>,
    /// The name and group a `.cube` LUT was imported with, once either was changed (`None`: it still has them): its
    /// file imported again is known by them, whatever the user calls the profile since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_as: Option<ImportedAs>,
}

/// The name and group a file gave its profile ([`LutProfile::imported_as`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImportedAs {
    pub name: String,
    pub group: String,
}

impl LutProfile {
    /// Give it another name, or move it to another group: the ones its file gave it are remembered.
    fn rename(&mut self, name: String) {
        self.keep_origin();
        self.name = name;
    }

    fn move_to(&mut self, group: String) {
        self.keep_origin();
        self.group = group;
    }

    /// (Only a `.cube` LUT's: a profile read from XMP is found by its UUID, else its name, see `look_profiles::add`.)
    fn keep_origin(&mut self) {
        if self.look.is_none() && self.imported_as.is_none() {
            self.imported_as = Some(ImportedAs { name: self.name.clone(), group: self.group.clone() });
        }
    }

    /// Whether its file gave it this name and group.
    fn came_as(&self, name: &str, group: &str) -> bool {
        let (n, g) = self.imported_as.as_ref().map_or((&self.name, &self.group), |o| (&o.name, &o.group));
        n == name && g == group
    }
}

/// A profile read from an XMP file (`crs:PresetType="Look"`).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookInfo {
    /// `crs:UUID`, lower case (empty when the file has none): what presets name it by first.
    #[serde(default)]
    pub uuid: String,
    /// Whether its Amount slider means anything (`crs:SupportsAmount`); without, it applies fully.
    #[serde(default = "yes")]
    pub supports_amount: bool,
    /// Its own develop settings (partial, like a preset's), applied at the profile's Amount.
    #[serde(default)]
    pub settings: Value,
    /// Its colour table's state. The table itself isn't saved: it is read again from the
    /// library's copy of the file when the library opens.
    #[serde(default)]
    pub color_table: ColorTable,
    /// Why its colour table can't be used ([`ColorTable::NotSupported`], [`ColorTable::Unreadable`];
    /// empty otherwise).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub table_error: String,
    /// Its colour table applies with a tone curve LightCraft assumes rather than knows
    /// ([`lightcraft_pipeline::color_table::ColorTable::curve_assumed`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub curve_assumed: bool,
    /// The camera it is made for (`crs:CameraModelRestriction`; empty: any). It is offered, and
    /// renders, only for photos from that camera; `develop.profile` refuses it for another one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub camera_model: String,
    /// It says it is made for standard dynamic range only (`crs:SupportsHighDynamicRange="False"`):
    /// in an HDR render it shapes the range up to SDR white and leaves the headroom as it is.
    /// (`crs:SupportsNormalDynamicRange`, `crs:SupportsColor` and `crs:SupportsMonochrome` are
    /// informational: a profile applies the same way to colour and black-and-white photos and to
    /// SDR renders, so they change nothing here.)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sdr_only: bool,
}

fn yes() -> bool {
    true
}

/// The colour table of a profile read from XMP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColorTable {
    /// It has none: its settings are the whole look.
    #[default]
    None,
    /// It has one, read and applied ([`lightcraft_pipeline::color_table`]).
    Supported,
    /// It has one LightCraft can't use (damaged, or of a kind it doesn't know): the profile
    /// renders without it. (Saved lists from before tables were read say this of every table;
    /// the table is read again from the file when the library opens.)
    NotSupported,
    /// The file names one but doesn't hold it: the profile renders without it.
    Missing,
    /// The library's copy of its file can't be read now (an offline volume, permissions): the
    /// profile renders without it until a later open reads it again. Not a judgement on the table.
    Unreadable,
}

impl LookInfo {
    /// What an import, a preset naming it or the profile list says about its colour table
    /// (`None`: nothing to say: it has none, or it is applied as it is meant to be).
    pub fn table_note(&self) -> Option<String> {
        match self.color_table {
            ColorTable::None => None,
            ColorTable::Supported if self.curve_assumed => Some("its colour table applies with an assumed tone curve (Rec. 2020's)".into()),
            ColorTable::Supported => None,
            ColorTable::NotSupported if self.table_error.is_empty() => Some("its colour table can't be used".into()),
            ColorTable::NotSupported => Some(format!("its colour table can't be used: {}", self.table_error)),
            ColorTable::Missing => Some("its colour table is missing from its file".into()),
            ColorTable::Unreadable if self.table_error.is_empty() => Some("its colour table can't be read now".into()),
            ColorTable::Unreadable => Some(format!("its colour table can't be read now: {}", self.table_error)),
        }
    }
}

impl LookInfo {
    /// Whether a photo from camera `camera` (maker and model, as the catalog has it) may use it.
    pub fn fits_camera<'a>(&self, camera: impl Into<lightcraft_pipeline::imported::PhotoCamera<'a>>) -> bool {
        lightcraft_pipeline::imported::camera_matches(&self.camera_model, camera)
    }
}

impl LutProfile {
    /// The camera it is made for, when it is a profile read from XMP restricted to one.
    pub fn camera_model(&self) -> Option<&str> {
        self.look.as_ref().map(|l| l.camera_model.as_str()).filter(|m| !m.is_empty())
    }

    /// Whether a photo from camera `camera` may use it (any photo, unless it is made for one camera).
    pub fn fits_camera<'a>(&self, camera: impl Into<lightcraft_pipeline::imported::PhotoCamera<'a>>) -> bool {
        let camera = camera.into();
        self.look.as_ref().is_none_or(|l| l.fits_camera(camera))
    }

    /// Its colour table's state, when it is a profile read from XMP that has (or names) one.
    pub fn table_state(&self) -> Option<ColorTable> {
        self.look.as_ref().map(|l| l.color_table).filter(|t| *t != ColorTable::None)
    }

    /// What is said about its colour table (see [`LookInfo::table_note`]).
    pub fn table_note(&self) -> Option<String> {
        self.look.as_ref().and_then(LookInfo::table_note)
    }

    /// Everything said about it in the import's row, the profile list and the profile menu: its
    /// colour table's note and the camera it is made for (`None`: nothing to say).
    pub fn note(&self) -> Option<String> {
        let mut notes: Vec<String> = self.table_note().into_iter().collect();
        if let Some(m) = self.camera_model() {
            notes.push(format!("made for the {m} only: offered for its photos alone"));
        }
        (!notes.is_empty()).then(|| notes.join("; "))
    }

    /// The fields the import's row, the profile list and the profile menu carry about it, beyond
    /// its id, name and group: `colorTable` (its state), `tableError` (why it can't be used, or
    /// read now), `curveAssumed`, `cameraModel` and `note` (all of it in words).
    pub fn report_fields(&self, v: &mut Value) {
        self.report_fields_as(v);
    }

    /// [`Self::report_fields`] as it renders in `profiles` (the session's catalogue): a colour table whose values
    /// failed to decode when a render first needed them is reported as not supported, with why
    /// ([`lightcraft_pipeline::color_table::ColorTable::decode_error`]), like a table that can't be read; the render
    /// goes on without it.
    pub fn report_fields_in(&self, v: &mut Value, profiles: &lightcraft_pipeline::imported::ImportedProfiles) {
        match profiles.table(&self.id).and_then(|t| t.decode_error()) {
            Some(e) => {
                let mut failed = self.clone();
                if let Some(l) = failed.look.as_mut() {
                    l.color_table = ColorTable::NotSupported;
                    l.table_error = e;
                    l.curve_assumed = false;
                }
                failed.report_fields_as(v);
            }
            None => self.report_fields_as(v),
        }
    }

    fn report_fields_as(&self, v: &mut Value) {
        if let Some(t) = self.table_state() {
            v["colorTable"] = json!(t);
        }
        if let Some(l) = self.look.as_ref() {
            if !l.table_error.is_empty() {
                v["tableError"] = json!(l.table_error);
            }
            if l.curve_assumed && l.color_table == ColorTable::Supported {
                v["curveAssumed"] = json!(true);
            }
        }
        if let Some(m) = self.camera_model() {
            v["cameraModel"] = json!(m);
        }
        if let Some(n) = self.note() {
            v["note"] = json!(n);
        }
    }

    /// Read its colour table again from the library's copy of its file (a library opening). Its
    /// state follows what is found (saved lists from before tables were read said "not supported"
    /// of every table). Without a copy (a library not stored on disk keeps none) there is no table
    /// to register, and its state says so: a table the file holds (once read as supported) can't
    /// be read now, never "supported" while the profile renders without it.
    fn reload_table(&mut self) -> Option<lightcraft_pipeline::color_table::ColorTable> {
        if self.look.as_ref().is_none_or(|l| l.color_table == ColorTable::None) {
            return None;
        }
        if self.file.is_empty() {
            if let Some(look) = self.look.as_mut().filter(|l| matches!(l.color_table, ColorTable::Supported | ColorTable::Unreadable)) {
                look.color_table = ColorTable::Unreadable;
                look.table_error = "this library isn't stored on disk and keeps no copy of the profile's file: import it again".into();
                look.curve_assumed = false;
            }
            return None;
        }
        let read = lightcraft_catalog::safe_file::read_regular(Path::new(&self.file), crate::look_profiles::MAX_XMP_BYTES)
            .map_err(|e| format!("the library's copy of its file can't be read ({e})"));
        // (a copy that can't be read now — an offline volume — is not a table of a kind not known:
        // it is read and decoded again on the next open)
        let read = match read {
            Ok(b) => crate::look_profiles::read_xmp(&self.file, &b, None).map_err(|e| (ColorTable::NotSupported, e)),
            Err(e) => Err((ColorTable::Unreadable, e)),
        };
        let (state, error, assumed, table) = match read {
            Ok(Some(l)) => (l.info.color_table, l.info.table_error, l.info.curve_assumed, l.table),
            Ok(None) => (ColorTable::NotSupported, "the library's copy of its file is no longer a profile".into(), false, None),
            Err((state, e)) => (state, e, false, None),
        };
        if let Some(look) = self.look.as_mut() {
            look.color_table = state;
            look.table_error = error;
            look.curve_assumed = assumed;
        }
        table
    }

    /// Its look's settings as the pipeline applies them (`None`: a `.cube` LUT).
    pub fn look_settings(&self) -> Option<lightcraft_pipeline::profiles::Look> {
        let look = self.look.as_ref()?;
        let d = if look.settings.is_object() {
            // (settings saved by a build that read more of them than this one does fall back to none)
            lightcraft_develop::DevelopSettings::default().merged(&look.settings).unwrap_or_default()
        } else {
            lightcraft_develop::DevelopSettings::default()
        };
        // (a style the file states is the look's even when it is the default one)
        let style_stated = look.settings.pointer("/vignette/style").is_some();
        Some(lightcraft_pipeline::profiles::Look::with_style_stated(&d, look.supports_amount, style_stated))
    }

    /// Make everything it renders with its entry in `catalogue` (a session's imported profiles),
    /// replacing whatever was there under its id: `lut` is its `.cube` table (`None` for a profile
    /// read from XMP, or a `.cube` file that can't be read), `table` the colour table of a profile
    /// read from XMP (`None`: it has none it can use; a profile without an Amount applies it fully).
    pub fn publish(
        &self,
        catalogue: &mut lightcraft_pipeline::imported::ImportedProfiles,
        lut: Option<lightcraft_pipeline::lut::Lut3d>,
        table: Option<lightcraft_pipeline::color_table::ColorTable>,
    ) {
        catalogue.set(&self.id, self.registration(lut, table));
    }

    /// Everything it renders with ([`Self::publish`] makes it its entry in a catalogue): what an import compares
    /// with the catalogue's entry, in a dry run as in the import itself, to say whether a file changes what the
    /// profile renders with.
    pub fn registration(
        &self,
        lut: Option<lightcraft_pipeline::lut::Lut3d>,
        table: Option<lightcraft_pipeline::color_table::ColorTable>,
    ) -> lightcraft_pipeline::imported::Registration {
        let look = self.look_settings();
        let (lut, table) = match &self.look {
            Some(info) => (
                None,
                table.map(|mut t| {
                    if !info.supports_amount {
                        t.amount = [1.0, 1.0];
                    }
                    t
                }),
            ),
            None => (lut, None),
        };
        let camera = self.camera_model().map(str::to_string);
        let sdr_only = self.look.as_ref().is_some_and(|l| l.sdr_only);
        lightcraft_pipeline::imported::Registration { lut, look, table, camera, sdr_only }
    }

    /// Whether `develop.profile` can put it on a photo: a LUT that is loaded in `catalogue`, or a
    /// profile read from XMP (its settings are always there; a colour table it can't use is
    /// reported, not refused).
    pub fn usable(&self, catalogue: &lightcraft_pipeline::imported::ImportedProfiles) -> bool {
        self.look.is_some() || catalogue.lut(&self.id).is_some()
    }
}

/// Longest slug an imported profile's id is minted with, in bytes (slugs are ASCII). With its `-n`
/// uniqueness suffix a minted id stays within [`MAX_COPY_STEM`], so it names its copy as it is.
const MAX_ID_SLUG: usize = 96;

/// Longest file stem of a profile's copy in `Profiles/` (file systems take 255 bytes per name).
const MAX_COPY_STEM: usize = 128;

/// Whether `id` has the shape every version of the app has minted imported profile ids in: `prefix`
/// and a non-empty slug of lower-case ASCII letters, digits and `-` ([`crate::presets::slug`], then
/// a `-n` suffix). Earlier versions didn't cap its length, so a long one is still well formed. This
/// one check is what [`mint_id`] holds its ids to and what a library's prefs (anyone's to edit) are
/// held to when the library opens ([`trusted`]): an id of another shape (a path, characters a file
/// system refuses) was never minted.
pub(crate) fn well_formed(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

/// A new id for an imported profile named `text` (`group-name`): `prefix` and its slug capped at
/// [`MAX_ID_SLUG`] bytes, with `-2`, `-3`… when `taken` holds it (`next`: the next suffix per slug,
/// so a bundle of same-named profiles doesn't probe from 2 for each one). It is added to `taken`.
/// `None` only when no well-formed id is left (never, in practice): the caller reports the file.
pub(crate) fn mint_id(
    prefix: &str,
    text: &str,
    taken: &mut std::collections::HashSet<String>,
    next: &mut std::collections::HashMap<String, u32>,
) -> Option<String> {
    let full = crate::presets::slug(text);
    // (a slug is ASCII: any byte length is a char boundary)
    let slug = full.get(..MAX_ID_SLUG).unwrap_or(&full).trim_end_matches('-');
    let slug = if slug.is_empty() { "profile" } else { slug };
    let n = next.entry(slug.to_string()).or_insert(2);
    let mut id = format!("{prefix}{slug}");
    while taken.contains(&id) {
        id = format!("{prefix}{slug}-{n}");
        *n = n.checked_add(1)?;
    }
    if !well_formed(&id, prefix) {
        return None;
    }
    taken.insert(id.clone());
    Some(id)
}

/// The file stem of imported profile `id`'s copy in `Profiles/`: its slug, or for a long id (an
/// earlier version minted them without a cap) the start of its slug and a hash of the whole id, so
/// every well-formed id names one file there and two ids never name the same one. `None` when `id`
/// isn't well formed ([`well_formed`]): it never names a file. The copy's path is checked against
/// this wherever a copy is written, whatever the id came from, for every kind of imported profile
/// (`.cube`, XMP and `.dcp`).
///
/// A stem Windows reserves for a device ([`windows_device_name`]: `con`, `nul`, `com1`…, also before
/// an extension-like tail) gets a `_`: `nul.dcp` would write to the null device, and the profile
/// would be missing or damaged the next time the library opens. No slug holds a `_`, so the name
/// stays one id's.
pub(crate) fn copy_stem(id: &str, prefix: &str) -> Option<String> {
    if !well_formed(id, prefix) {
        return None;
    }
    let stem = id.get(prefix.len()..)?;
    if stem.len() > MAX_COPY_STEM {
        let hash = lightcraft_denoise_core::hash::sha256_hex(id.as_bytes());
        return Some(format!("{}-{}", stem.get(..MAX_COPY_STEM - 17)?.trim_end_matches('-'), hash.get(..16)?));
    }
    Some(if windows_device_name(stem) { format!("{stem}_") } else { stem.to_string() })
}

/// Make the library's Profiles folder `dir` ready for a batch's copies: why it can't be made, if it
/// can't. That fails each file's copy, reported with the file ([`write_profile_copy`]), never the
/// whole batch: the files a batch can't copy are `failed` rows whatever the reason, for every kind of
/// profile.
pub(crate) fn ready_profiles_dir(dir: Option<&Path>) -> Option<String> {
    let d = dir?;
    std::fs::create_dir_all(d).err().map(|e| format!("{}: {e}", d.display()))
}

/// Hex digits of a copy's content hash in its name ([`copy_name`]): 64 bits. Two copies with one stem get one name only
/// when their bytes agree in the first 64 bits of their SHA-256 (about n²/2^65 for n versions of a profile). A name
/// can also be one an earlier version gave (`<id>.xmp` for an id that itself ends in `-` and 16 hex digits). Either
/// way the later copy is refused, never mixed up ([`write_profile_copy`]), and a file is removed only when its bytes
/// have the hash its name gives ([`remove_unnamed_copies`]).
const COPY_HASH_HEX: usize = 16;

/// The name of the copy of `bytes` for the profile whose copy stem ([`copy_stem`]) is `stem`: `<stem>-<hash>.<ext>`,
/// the hash being the first [`COPY_HASH_HEX`] lower-case hex digits of the bytes' SHA-256. The name says what the copy
/// holds, so it never comes to hold anything else: whatever prefs name it (saved by this session, by another process,
/// ones that couldn't be read, a copy put back by hand) either find it missing or find exactly the bytes they were saved
/// with (issue #5769). Lower-case ASCII, `-` and `_`, at most [`MAX_COPY_STEM`] + 21 bytes: valid on every file system,
/// whatever its case rule. (Earlier versions named copies `<stem>.<ext>` or `<stem>_<n>.<ext>`; libraries keep those as
/// they are, and no name of this form is one of them.)
pub(crate) fn copy_name(dir: &Path, stem: &str, ext: &str, bytes: &[u8]) -> PathBuf {
    let hash = lightcraft_denoise_core::hash::sha256_hex(bytes);
    dir.join(format!("{stem}-{}.{ext}", hash.get(..COPY_HASH_HEX).unwrap_or(&hash)))
}

/// The library's copy of `bytes` for the profile whose copy stem ([`copy_stem`]) is `stem`, in the Profiles folder `dir`,
/// at its content name ([`copy_name`]). A file there with the same bytes is that copy, and is left as it is; one with
/// other bytes (edited or damaged by hand, or a 64-bit clash) is never replaced either: this file's copy fails, and the
/// error says which file is in the way. A missing copy is written at the name, published without replacing anything
/// ([`lightcraft_catalog::safe_file::write_new_group_durable`]: a hard link, or on a volume without them an exclusive
/// create), so a file another writer puts there meanwhile is never replaced: it is compared as above. Nothing
/// half-written is left, and a link planted under the name is never written through. `dir_error`: the folder couldn't
/// be made ([`ready_profiles_dir`]). The error is the file's `failed` row; the batch goes on. The one writer of
/// `.cube`, XMP and `.dcp` copies.
pub(crate) fn write_profile_copy(dir: &Path, stem: &str, ext: &str, bytes: &[u8], dir_error: Option<&str>) -> std::result::Result<PathBuf, String> {
    if let Some(e) = dir_error {
        return Err(e.to_string());
    }
    let f = copy_name(dir, stem, ext, bytes);
    match std::fs::symlink_metadata(&f) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(test)]
            if let Some(hook) = BEFORE_PUBLISH.with(std::cell::Cell::take) {
                hook(&f);
            }
            match lightcraft_catalog::safe_file::write_new_group_durable(&[(&f, bytes)]) {
                Ok(()) => return Ok(f),
                // put there since it was looked at: compared below
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("{}: {e}", f.display())),
            }
        }
        Err(e) => return Err(format!("{}: {e}", f.display())),
        Ok(_) => {}
    }
    match lightcraft_catalog::safe_file::read_regular(&f, (bytes.len() as u64).saturating_add(1)) {
        Ok(there) if there == bytes => Ok(f),
        Ok(_) => Err(format!(
            "{}: another file already has the name of this profile's copy; it is left as it is (an earlier LightCraft may have written another version over it: move that file out of the Profiles folder, then import this one again)",
            f.display()
        )),
        Err(e) => Err(format!("{}: {e}; the file under the name of this profile's copy is left as it is", f.display())),
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once, on this thread, between [`write_profile_copy`]'s look at a missing copy and its publication.
    static BEFORE_PUBLISH: std::cell::Cell<Option<fn(&Path)>> = const { std::cell::Cell::new(None) };
}

/// For tests: `hook` runs with the name of the copy the next [`write_profile_copy`] on this thread found missing, just
/// before the copy is published there (another writer putting a file there meanwhile).
#[cfg(test)]
pub(crate) fn before_publish(hook: fn(&Path)) {
    BEFORE_PUBLISH.with(|c| c.set(Some(hook)));
}

/// Whether Windows takes file name `stem` for a device, whatever follows its first `.`: `con`, `prn`,
/// `aux`, `nul`, `com0`–`com9` and `lpt0`–`lpt9`, in any case.
fn windows_device_name(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem).trim_end_matches(' ').to_ascii_lowercase();
    match base.as_bytes() {
        b"con" | b"prn" | b"aux" | b"nul" => true,
        [b'c', b'o', b'm', d] | [b'l', b'p', b't', d] => d.is_ascii_digit(),
        _ => false,
    }
}

/// The imported profiles of a library's prefs (`list`) a session can use, and a note for each it
/// can't: one whose id isn't well formed ([`well_formed`]), so it was never minted and can't name its
/// copy in `Profiles/`. The prefs file is anyone's to edit, so this is where its ids become the
/// session's. A long id an earlier version minted is kept (its copy name is [`copy_stem`]'s).
pub fn trusted(list: Vec<LutProfile>) -> (Vec<LutProfile>, Vec<String>) {
    let (out, refused): (Vec<_>, Vec<_>) = list.into_iter().partition(|p| well_formed(&p.id, LUT_PREFIX));
    let notes = refused
        .iter()
        .map(|p| {
            format!("imported profile “{}” was left out: its id `{}` can't name a file in the library's Profiles folder", p.name, p.id.escape_debug())
        })
        .collect();
    (out, notes)
}

/// The prefix of an imported (`.cube` or XMP) profile's id.
pub(crate) const LUT_PREFIX: &str = "lut:";

pub(crate) fn profiles_dir(s: &Session) -> Option<PathBuf> {
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Profiles"))
}

/// Most bytes of one `.cube` file. The parser accepts `LUT_3D_SIZE` up to 256 (16.8M entries,
/// about 450 MB at 6-decimal lines), so the cap must stay above that or large profiles imported
/// earlier would stop registering.
const MAX_CUBE_BYTES: u64 = 1 << 30;

/// A `.cube` file's text; the opened file must be a regular file within [`MAX_CUBE_BYTES`].
fn read_cube(path: &Path) -> std::io::Result<String> {
    let b = lightcraft_catalog::safe_file::read_regular(path, MAX_CUBE_BYTES)?;
    String::from_utf8(b).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Register every imported profile's LUT with the pipeline (missing or damaged files are skipped: the profile is not
/// accepted by `develop.profile` until its file is back; the entry is kept).
///
/// A library's own copies are found in `profiles`, the `Profiles/` folder of the library being opened (`None`: not on
/// disk), wherever the saved path points: a library moved or restored elsewhere keeps its LUTs (the saved path is
/// updated), as camera profiles do.
///
/// Returns what the user must hear about once (a notice when the library opens): profiles whose colour table can't be
/// read now.
pub fn register_all(s: &mut Session, profiles: Option<&Path>) -> Vec<String> {
    if let Some(dir) = profiles {
        for p in &mut s.lut_profiles {
            if let Some(here) = super::dcp_profiles::library_copy(dir, &p.file) {
                p.file = here.to_string_lossy().to_string();
            }
        }
    }
    // Ids are only unique within a library: the session's catalogue is built anew from this
    // library's list (nothing of the library open before stays under an id), and replaces the old
    // one whole. Render jobs built before keep the snapshot they took.
    let mut catalogue = lightcraft_pipeline::imported::ImportedProfiles::default();
    let mut warnings = Vec::new();
    for p in &mut s.lut_profiles {
        if p.look.is_some() {
            // its settings are in the list; its colour table is read again from its file
            let table = p.reload_table();
            p.publish(&mut catalogue, None, table);
            if let Some(l) = p.look.as_ref().filter(|l| l.color_table == ColorTable::Unreadable) {
                warnings.push(format!(
                    "Profile “{}”: its colour table can't be read now ({}). It renders without it until its file can be read again.",
                    p.name, l.table_error
                ));
            }
            continue;
        }
        // an entry without a file (imported with no library on disk) has only its registration
        if p.file.is_empty() {
            continue;
        }
        // a file that can't be read leaves the profile unloaded (nothing under its id)
        let lut = read_cube(Path::new(&p.file)).ok().and_then(|t| lightcraft_pipeline::lut::Lut3d::parse_cube(&t).ok());
        p.publish(&mut catalogue, lut, None);
    }
    s.media.imported_profiles = catalogue;
    warnings
}

/// `.cube` files in `paths` (folders searched, zip bundles opened), the files that couldn't be read with the reason
/// (`[name, reason]`), and the zips among `paths` that couldn't be read or unpacked (reported here, so the profile XMP
/// half doesn't read them again).
fn cube_files(paths: &[String]) -> (Vec<(String, String, Option<String>)>, Vec<Value>, std::collections::HashSet<String>) {
    // (name, text, group)
    let mut out = Vec::new();
    let mut failed = Vec::new();
    let mut failed_zips = std::collections::HashSet::new();
    let stem = |f: &Path| f.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            let cube = |f: &Path| f.extension().is_some_and(|x| x.eq_ignore_ascii_case("cube"));
            for ep in crate::walk::files_in(path, None, crate::walk::Limits::default(), cube).files {
                match read_cube(&ep) {
                    Ok(t) => {
                        let group = ep.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string());
                        out.push((stem(&ep), t, group));
                    }
                    Err(e) => failed.push(json!([stem(&ep), e.to_string()])),
                }
            }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            let b = match lightcraft_catalog::safe_file::read_regular(path, crate::preset_import::MAX_ZIP_TOTAL as u64) {
                Ok(b) => b,
                Err(e) => {
                    failed.push(json!([stem(path), e.to_string()]));
                    failed_zips.insert(p.clone());
                    continue;
                }
            };
            // an entry that can't be unpacked fails the zip: reported, never passed over as empty
            let entries = match crate::preset_import::read_zip(&b) {
                Ok(e) => e,
                Err(e) => {
                    failed.push(json!([stem(path), e]));
                    failed_zips.insert(p.clone());
                    continue;
                }
            };
            for (inner, data) in entries {
                if inner.to_ascii_lowercase().ends_with(".dcp") {
                    // camera profiles are read from files and folders only (`dcp_profiles::dcp_files`)
                    failed
                        .push(json!([stem(Path::new(&inner)), ".dcp camera profiles inside a zip are not imported; unzip it and import the files"]));
                } else if inner.to_ascii_lowercase().ends_with(".cube") {
                    let ip = Path::new(&inner);
                    if data.len() as u64 > MAX_CUBE_BYTES {
                        failed.push(json!([stem(ip), "file too large for one .cube file"]));
                        continue;
                    }
                    let group = ip
                        .parent()
                        .and_then(|d| d.file_name())
                        .map(|n| n.to_string_lossy().to_string())
                        .or_else(|| path.file_stem().map(|n| n.to_string_lossy().to_string()));
                    out.push((
                        ip.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                        String::from_utf8_lossy(&data).to_string(),
                        group,
                    ));
                }
            }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("cube")) {
            match read_cube(path) {
                Ok(t) => out.push((stem(path), t, None)),
                Err(e) => failed.push(json!([stem(path), e.to_string()])),
            }
        } else if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("dcp") || x.eq_ignore_ascii_case("xmp")) {
            // (a .dcp is a camera profile: `dcp_profiles::import_files` takes it; an .xmp
            // profile is read by `look_profiles::files`)
            failed.push(json!([stem(path), "not a .cube, .dcp, .xmp or .zip file"]));
        }
    }
    (out, failed, failed_zips)
}

/// Whether imported profile `p` holds the table `lut`: with a library on disk (`on_disk`) its copy in Profiles/ (a
/// deleted copy is no match, so the file is imported again), else the session's catalogue.
fn same_copy(s: &Session, on_disk: bool, p: &LutProfile, lut: &Lut3d) -> bool {
    let same_table = |l: &Lut3d| l.size == lut.size && l.data == lut.data && l.domain_min == lut.domain_min && l.domain_max == lut.domain_max;
    if on_disk {
        read_cube(Path::new(&p.file)).ok().and_then(|t| Lut3d::parse_cube(&t).ok()).is_some_and(|l| same_table(&l))
    } else {
        s.media.imported_profiles.lut(&p.id).is_some_and(|l| same_table(&l))
    }
}

/// The library's profile a `.cube` file (its name, group and table) already is: the one that came with that name and
/// group, else one the user has since given both (a second one would leave presets two to choose from). A LUT that only
/// shares the table, or the table and the name, is a profile of its own, as presets name it by both. The name already
/// stands for the title, so a file without a TITLE line, named like it, is the same LUT.
fn already_imported<'a>(s: &'a Session, on_disk: bool, name: &str, group: &str, lut: &Lut3d) -> Option<&'a LutProfile> {
    s.lut_profiles
        .iter()
        .filter(|p| p.look.is_none() && (p.came_as(name, group) || (p.name == name && p.group == group)))
        .filter(|p| same_copy(s, on_disk, p, lut))
        .min_by_key(|p| !p.came_as(name, group))
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "profile.import";
    let paths: Vec<String> =
        p.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    if paths.is_empty() {
        return Err(bad(C, "no paths"));
    }
    let dir = profiles_dir(s);
    // (a folder that can't be made fails each file's copy, reported with them)
    let dir_error = ready_profiles_dir(dir.as_deref());
    let (files, mut failed, failed_zips) = cube_files(&paths);
    let mut imported: Vec<Value> = Vec::new();
    // the ids taken and the next suffix per slug: a bundle of same-titled LUTs doesn't probe the
    // whole list from 2 for each one
    let mut taken: std::collections::HashSet<String> = s.lut_profiles.iter().map(|x| x.id.clone()).collect();
    let mut next_suffix: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for (name, text, group) in files {
        let lut = match Lut3d::parse_cube(&text) {
            Ok(l) => l,
            Err(e) => {
                failed.push(json!([name, e]));
                continue;
            }
        };
        let display = lut.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| name.clone());
        let group = super::super::preset_import::group_from_dir(&group.unwrap_or_default()).unwrap_or_else(|| "Imported".into());
        if let Some(p) = already_imported(s, dir.is_some(), &display, &group, &lut).cloned() {
            // twice in one batch (a folder and its zip): one entry
            if !imported.iter().any(|i| i["id"] == p.id.as_str()) {
                imported.push(json!({"id": p.id, "name": p.name, "group": p.group, "existing": true}));
            }
            // published again: its copy may have been restored or changed since the library opened, so what is
            // registered can be missing or another table
            p.publish(&mut s.media.imported_profiles, Some(lut), None);
            continue;
        }
        let Some(id) = mint_id(LUT_PREFIX, &format!("{group}-{display}"), &mut taken, &mut next_suffix) else {
            failed.push(json!([name, "no free profile id is left for it"]));
            continue;
        };
        let file = match &dir {
            Some(d) => {
                let Some(stem) = copy_stem(&id, LUT_PREFIX) else {
                    taken.remove(&id);
                    failed.push(json!([name, format!("profile id `{}` can't name a file", id.escape_debug())]));
                    continue;
                };
                // a copy that can't be written (disk full, no access, no folder) fails this file only
                match write_profile_copy(d, &stem, "cube", text.as_bytes(), dir_error.as_deref()) {
                    Ok(f) => f.to_string_lossy().to_string(),
                    Err(e) => {
                        taken.remove(&id);
                        failed.push(json!([name, e]));
                        continue;
                    }
                }
            }
            // no library on disk: the registered LUT is all this session needs (a copy would only
            // be read back when a library opens, and that takes its own list from its prefs)
            None => String::new(),
        };
        let p = LutProfile { id: id.clone(), name: display.clone(), group: group.clone(), file, look: None, imported_as: None };
        p.publish(&mut s.media.imported_profiles, Some(lut), None);
        s.lut_profiles.push(p);
        imported.push(json!({"id": id, "name": display, "group": group}));
    }
    // profiles written as XMP (`crs:PresetType="Look"`) among them. A zip the `.cube` half couldn't read or unpack
    // is reported once, by it: it isn't read again. (Not by comparing rows: two files with the same name failing the
    // same way are two rows.)
    let look_paths: Vec<String> = paths.iter().filter(|p| !failed_zips.contains(*p)).cloned().collect();
    let (looks, look_failed) = crate::look_profiles::files(&look_paths);
    failed.extend(look_failed);
    let looks = crate::look_profiles::add(s, looks, false);
    imported.extend(looks.rows);
    failed.extend(looks.failed);
    let skipped = looks.skipped;
    // camera profiles (.dcp) among them
    let (cameras, camera_failed) = super::dcp_profiles::import_files(s, &paths)?;
    imported.extend(cameras);
    failed.extend(camera_failed);
    // presets that name these profiles use them now, also when the list can't be saved (the profiles are this
    // session's either way)
    crate::profile_refs::refresh(s);
    // one save for the whole batch; the copies the new ones replace go only once a save names the new ones (a failed
    // save leaves the saved profiles and their copies as they were, and the next save that lands removes them)
    let mut out = json!({"imported": imported, "failed": failed, "skipped": skipped});
    // the batch is this session's: a save that fails (retried until it lands) is said beside what each file did
    if let Err(e) = s.save_prefs() {
        out["notSaved"] = json!(e.to_string());
    }
    Ok(out)
}

/// A required text parameter: trimmed and not empty.
fn text_param(p: &Value, key: &str, c: &str) -> Result<String> {
    str_param(p, key).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).ok_or_else(|| bad(c, format!("missing {key}")))
}

/// The name of an existing group from `p[key]`, exactly as it is stored (a folder's name may have spaces at its
/// edges): only not empty.
fn existing_group_param(p: &Value, key: &str, c: &str) -> Result<String> {
    str_param(p, key).filter(|n| !n.trim().is_empty()).map(str::to_string).ok_or_else(|| bad(c, format!("missing {key}")))
}

/// A group name from `p[key]`: also not the camera profiles' group (that one is not a folder of LUTs).
fn group_param(p: &Value, key: &str, c: &str) -> Result<String> {
    let name = text_param(p, key, c)?;
    if name.eq_ignore_ascii_case(super::dcp_profiles::DCP_GROUP) {
        return Err(bad(c, format!("`{name}` is the camera profiles' group")));
    }
    Ok(name)
}

/// The group a profile moves to: `p[key]` as an existing group is stored (spaces at the edges and all), else the name
/// trimmed (see `group_param`) and spelled like a group that differs only in case.
/// Profiles for which `ignore` is true don't count for the case match, so a group can still change its own capitalisation.
fn destination_group(s: &Session, p: &Value, key: &str, c: &str, ignore: impl Fn(&LutProfile) -> bool) -> Result<String> {
    let stored = str_param(p, key)
        .filter(|raw| !raw.trim().eq_ignore_ascii_case(super::dcp_profiles::DCP_GROUP) && s.lut_profiles.iter().any(|x| x.group == *raw));
    if let Some(raw) = stored {
        return Ok(raw.to_string());
    }
    Ok(canonical_group(s, group_param(p, key, c)?, ignore))
}

/// The name of a profile already in `target` that one of the `moving` profiles (id, name) would share a name with there:
/// presets name profiles by name, so they could not tell the two apart.
fn name_clash(s: &Session, moving: &[(String, String)], target: &str) -> Option<String> {
    use crate::profile_refs::norm;
    let moving_ids: std::collections::HashSet<&str> = moving.iter().map(|(id, _)| id.as_str()).collect();
    let there: std::collections::HashMap<String, &str> = s
        .lut_profiles
        .iter()
        .filter(|y| y.group == target && !moving_ids.contains(y.id.as_str()))
        .map(|y| (norm(&y.name), y.name.as_str()))
        .collect();
    moving.iter().find_map(|(_, name)| there.get(&norm(name)).map(|n| (*n).to_string()))
}

/// Is `id` an imported LUT profile id?
pub fn is_lut_id(id: &str) -> bool {
    id.starts_with(LUT_PREFIX)
}

/// The spelling of an existing group that `name` matches ignoring case (as the effect presets' groups do), else `name`.
/// Profiles for which `ignore` is true don't count, so a group can still change its own capitalisation.
fn canonical_group(s: &Session, name: String, ignore: impl Fn(&LutProfile) -> bool) -> String {
    s.lut_profiles.iter().filter(|x| !ignore(x)).find(|x| x.group.eq_ignore_ascii_case(&name)).map_or(name, |x| x.group.clone())
}

/// The profile lists a change to them is taken back to when the prefs can't be saved.
type Lists = (Vec<LutProfile>, Vec<super::dcp_profiles::DcpEntry>);

fn lists(s: &Session) -> Lists {
    (s.lut_profiles.clone(), s.dcp_profiles.clone())
}

/// Save the prefs after a change to the profile lists. When that fails the lists go back to `before` and the presets
/// resolve against them again, so an error means nothing changed (and a retry does the same thing).
fn save_lists_or_undo(s: &mut Session, before: Lists) -> Result<()> {
    s.save_prefs_or_undo(|s| {
        (s.lut_profiles, s.dcp_profiles) = before;
        crate::profile_refs::refresh(s);
    })
}

/// The library's copy of `p`'s file: the saved path inside the library's `Profiles/` folder. A path with `..` in it is
/// never the library's copy (it could lead out of the folder), and neither is a file outside it (the user's own).
fn library_file(s: &Session, p: &LutProfile) -> Option<PathBuf> {
    let dir = profiles_dir(s)?;
    let file = Path::new(&p.file);
    (file.starts_with(dir) && !file.components().any(|c| c == std::path::Component::ParentDir)).then(|| file.to_path_buf())
}

/// What one read of a file tells for comparing it with the files profiles name: an identity and the length, or only
/// the length when the identity can't be told (a volume without file ids), or neither when even that can't be read.
enum Identity {
    Missing,
    Known(lightcraft_catalog::safe_file::FileIdentity, u64),
    Unknown(u64),
    /// why the file's metadata can't be read
    Unreadable(String),
}

#[cfg(test)]
thread_local! {
    /// Files whose identity reads as unknown (only their length is known) on this thread, as on a volume that reports
    /// no file ids: the tests of [`NamedFiles`] run where every file has one.
    static NO_FILE_ID: std::cell::Cell<Option<fn(&Path) -> bool>> = const { std::cell::Cell::new(None) };
}

/// For tests: the files `pick` chooses have no readable identity on this thread until the guard drops.
#[cfg(test)]
pub(crate) fn without_file_ids(pick: fn(&Path) -> bool) -> impl Drop {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            NO_FILE_ID.with(|c| c.set(None));
        }
    }
    NO_FILE_ID.with(|c| c.set(Some(pick)));
    Reset
}

fn read_identity(f: &Path) -> Identity {
    match lightcraft_catalog::safe_file::file_identity_strict(f) {
        Ok(None) => Identity::Missing,
        Ok(Some(read)) => {
            #[cfg(test)]
            if NO_FILE_ID.with(std::cell::Cell::get).is_some_and(|pick| pick(f)) {
                return Identity::Unknown(read.len);
            }
            match read.identity {
                Ok(id) => Identity::Known(id, read.len),
                Err(_) => Identity::Unknown(read.len),
            }
        }
        Err(e) => Identity::Unreadable(format!("{}: {e}", f.display())),
    }
}

/// Whether a profile still uses a copy ([`NamedFiles::names`]).
#[derive(Clone, PartialEq, Eq, Debug)]
enum Use {
    /// a profile names it, by its path or as the same file on disk
    Named,
    /// no profile names it
    Free,
    /// it can't be told apart from a file a profile names (an identity that can't be read, of the same length; or
    /// metadata that can't be read): why
    Unsure(String),
}

/// The files the session's imported profiles name, to tell whether one names a copy (the prefs file is anyone's to
/// edit, so two may name the same copy, also under another spelling: `Profiles/../Profiles/x.xmp`, another letter case,
/// a link). Built once per cleanup pass: each named file's identity on disk is read once, however many copies are
/// checked against it, and only when a copy isn't named by its own path. The answer for a copy is what
/// [`lightcraft_catalog::safe_file::same_file_strict`] answers for it and each named file: two files of different
/// lengths are different files even when either identity can't be read.
struct NamedFiles {
    paths: std::collections::HashSet<PathBuf>,
    identities: std::cell::OnceCell<NamedIdentities>,
}

#[derive(Default)]
struct NamedIdentities {
    known: std::collections::HashSet<lightcraft_catalog::safe_file::FileIdentity>,
    /// the lengths of every named file whose length could be read
    lengths: std::collections::HashSet<u64>,
    /// the lengths of the named files whose identity can't be told: a copy of such a length may be one of them
    unknown_lengths: std::collections::HashSet<u64>,
    /// a named file whose metadata can't be read at all (a folder that can't be entered): it may be any copy. Why the
    /// first one can't be read
    unreadable: Option<String>,
}

impl NamedFiles {
    fn of(s: &Session) -> Self {
        let paths = s
            .lut_profiles
            .iter()
            .map(|p| PathBuf::from(&p.file))
            .chain(s.dcp_profiles.iter().map(|p| PathBuf::from(&p.file)))
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        NamedFiles { paths, identities: std::cell::OnceCell::new() }
    }

    fn identities(&self) -> &NamedIdentities {
        self.identities.get_or_init(|| {
            let mut named = NamedIdentities::default();
            for n in &self.paths {
                match read_identity(n) {
                    Identity::Missing => {}
                    Identity::Known(id, len) => {
                        named.known.insert(id);
                        named.lengths.insert(len);
                    }
                    Identity::Unknown(len) => {
                        named.unknown_lengths.insert(len);
                        named.lengths.insert(len);
                    }
                    Identity::Unreadable(e) => {
                        named.unreadable.get_or_insert(e);
                    }
                }
            }
            named
        })
    }

    /// Whether a profile names `f`: the same path first, then the file's identity on disk. When that can't be told,
    /// `f` is [`Use::Unsure`]: a copy is kept rather than taken from a profile that reads it.
    fn names(&self, f: &Path) -> Use {
        if self.paths.contains(f) {
            return Use::Named;
        }
        if self.paths.is_empty() {
            return Use::Free;
        }
        let named = self.identities();
        let copy = read_identity(f);
        if let Identity::Unreadable(e) = copy {
            return Use::Unsure(format!("kept: it can't be read ({e})"));
        }
        if let Some(e) = &named.unreadable {
            return Use::Unsure(format!("kept: a file another imported profile uses can't be read ({e})"));
        }
        let alike = || Use::Unsure("kept: it can't be told apart from a file another imported profile uses".into());
        match copy {
            Identity::Known(id, _) if named.known.contains(&id) => Use::Named,
            Identity::Known(_, len) if named.unknown_lengths.contains(&len) => alike(),
            Identity::Unknown(len) if named.lengths.contains(&len) => alike(),
            _ => Use::Free,
        }
    }
}

/// The hash [`copy_name`] put in file name `name`, when `name` is one it gives: `<stem>-<16 lower-case hex>.<ext>`
/// for a kind of copy, with the most bytes a copy of that kind may have.
fn content_name(name: &str) -> Option<(&str, u64)> {
    let (rest, ext) = name.rsplit_once('.')?;
    let most = match ext {
        "xmp" => crate::look_profiles::MAX_XMP_BYTES,
        "cube" => MAX_CUBE_BYTES,
        "dcp" => lightcraft_raw::dcp::MAX_DCP_BYTES,
        _ => return None,
    };
    let (stem, hash) = rest.rsplit_once('-')?;
    let hex = hash.len() == COPY_HASH_HEX && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (!stem.is_empty() && hex).then_some((hash, most))
}

#[cfg(test)]
thread_local! {
    /// How many files [`remove_unnamed_copies`] read whole on this thread.
    static COPIES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// For tests: how many files [`remove_unnamed_copies`] has read whole on this thread.
#[cfg(test)]
pub(crate) fn copies_read_on_this_thread() -> u64 {
    COPIES_READ.with(std::cell::Cell::get)
}

/// The one rule for removing library copies of imported profiles (issue #5769): a file in the Profiles folder `dir`
/// goes when (a) it is provably ours, its name one [`copy_name`] gives and its bytes having the hash that name says
/// (so it can be made again from the file it was imported from), and (b) no profile names it: by the opener's rule
/// for a saved path ([`super::dcp_profiles::saved_name`], here in any letter case), nor as the same file on disk
/// ([`NamedFiles`]: a link, another spelling). Anything else stays: a foreign file, a copy whose bytes were changed by
/// hand, a name an earlier version gave (`<stem>.xmp`), a file that can't be read or can't be told apart from one a
/// profile names (the next pass looks at it again).
///
/// The caller vouches that the session's profiles are what the saved preferences hold, and that nothing else may name
/// a copy ([`Session::remove_unnamed_profile_copies`]). Names first: a file is read only when it is about to go.
pub(crate) fn remove_unnamed_copies(s: &Session, dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let named: std::collections::HashSet<String> = s
        .lut_profiles
        .iter()
        .map(|p| p.file.as_str())
        .chain(s.dcp_profiles.iter().map(|p| p.file.as_str()))
        .filter_map(super::dcp_profiles::saved_name)
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .collect();
    let files = NamedFiles::of(s);
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let Some((hash, most)) = content_name(&name) else { continue };
        if named.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let f = dir.join(&name);
        if files.names(&f) != Use::Free {
            continue;
        }
        #[cfg(test)]
        COPIES_READ.with(|c| c.set(c.get() + 1));
        let ours = lightcraft_catalog::safe_file::read_regular(&f, most)
            .is_ok_and(|b| lightcraft_denoise_core::hash::sha256_hex(&b).get(..COPY_HASH_HEX) == Some(hash));
        if ours {
            let _ = std::fs::remove_file(&f);
        }
    }
}

/// Forget the imported LUT profiles `ids` (and their place in the favourites and the recent list), then delete the
/// library's copies of their files (never a file outside the library). The profiles go first and the prefs are saved
/// before any file is touched, so a failed save changes nothing; a copy that can't be removed, or that can't be told
/// apart from a file a remaining profile names, stays behind and is returned as `[file, reason]`. The caller refreshes the presets.
fn remove_luts(s: &mut Session, ids: &[String]) -> Result<Vec<Value>> {
    let before = lists(s);
    let (favorites, recent) = (s.profile_favorites.clone(), s.profile_recent.clone());
    let files: Vec<PathBuf> = s.lut_profiles.iter().filter(|x| ids.contains(&x.id)).filter_map(|x| library_file(s, x)).collect();
    s.lut_profiles.retain(|x| !ids.contains(&x.id));
    s.profile_favorites.retain(|f| !ids.contains(f));
    s.profile_recent.retain(|f| !ids.contains(f));
    s.save_prefs_or_undo(|s| {
        (s.lut_profiles, s.dcp_profiles) = before;
        (s.profile_favorites, s.profile_recent) = (favorites, recent);
    })?;
    for id in ids {
        s.media.imported_profiles.remove(id);
    }
    let mut stayed = Vec::new();
    // (two profiles may name one copy: a profile kept still reads it)
    let named = NamedFiles::of(s);
    for f in files {
        match named.names(&f) {
            Use::Named => continue,
            Use::Unsure(why) => {
                stayed.push(json!([f.display().to_string(), why]));
                continue;
            }
            Use::Free => {}
        }
        match std::fs::remove_file(&f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => stayed.push(json!([f.display().to_string(), e.to_string()])),
        }
    }
    Ok(stayed)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "profile.import",
            "Import Profiles",
            [],
            None,
            "{paths: [.cube / .xmp / .dcp file, folder or .zip]} — 3D LUTs become creative profiles (Amount 0–200 %; rendered on the CPU) in the profile browser's groups (folder / zip name, else Imported); profiles written as XMP (crs:PresetType=\"Look\") become creative profiles in their own group whose develop settings apply at the Amount and whose colour table, when they have one, applies too (a row has colorTable: supported | notSupported | missing, and a note when it can't be used); DNG camera profiles (.dcp, the user's own) become camera profiles (dcp: ids, group Camera Profiles) that replace a raw file's colour model when it is decoded → {imported: [{id, name, group | cameraModel, existing?, colorTable?, note?}], failed, skipped: [[file, \"replaced by <file>\" | \"not imported: …\"]], notSaved?} (notSaved: why the library's preferences couldn't be saved; the batch is imported in this session and the save is retried, and a runner of several commands counts the step as failed; existing: true when that profile was already imported and nothing was added; updated: true beside it when the file is a new version of a profile read from XMP that changes what it is or renders with; skipped: profile XMP files a later file of the batch stands in for, the same profile, the last one read wins; or one without a UUID that two profiles with different UUIDs share a name and group with; or one whose profile's versions replace different profiles of the library, none with its UUID)",
            always,
            import
        ),
        cmd!(
            "profile.renameImported",
            "Rename Imported Profile",
            [],
            None,
            "{id: lut:… | dcp:…, name} — the id stays, so photos keep their profile",
            always,
            |s, p| {
                const C: &str = "profile.renameImported";
                let id = text_param(p, "id", C)?;
                let name = text_param(p, "name", C)?;
                // a name another imported profile of the same group has would make presets resolve to either of them
                // (as the presets' resolver tells names apart: not by case or the spaces between words)
                let key = crate::profile_refs::norm(&name);
                let taken = |same: bool, other: &str| same && crate::profile_refs::norm(other) == key;
                let before = lists(s);
                if let Some(group) = s.lut_profiles.iter().find(|x| x.id == id).map(|x| x.group.clone()) {
                    if s.lut_profiles.iter().any(|x| x.id != id && taken(x.group == group, &x.name)) {
                        return Err(bad(C, format!("the group `{group}` already has a profile named `{name}`")));
                    }
                    if let Some(x) = s.lut_profiles.iter_mut().find(|x| x.id == id) {
                        x.rename(name);
                    }
                } else if s.dcp_profiles.iter().any(|x| x.id == id) {
                    if let Some(x) = s.dcp_profiles.iter_mut().find(|x| x.id == id) {
                        x.name = name;
                    }
                } else {
                    return Err(bad(C, format!("no imported profile `{id}`")));
                }
                // presets name profiles by name: they resolve against the new one (before saving, so a failed save
                // cannot leave them behind the profiles in memory)
                crate::profile_refs::refresh(s);
                save_lists_or_undo(s, before)?;
                Ok(json!({"renamed": id}))
            }
        ),
        cmd!(
            "profile.deleteImported",
            "Delete Imported Profile",
            [],
            None,
            "{id: lut:… | dcp:…} → {deleted, failed: [[file, reason]]} (failed: a copy that could not be removed, or that was kept because it can't be told apart from a file another imported profile uses)",
            always,
            |s, p| {
                let id = str_param(p, "id").ok_or_else(|| bad("profile.deleteImported", "missing id"))?.to_string();
                if super::dcp_profiles::is_dcp_id(&id) {
                    return s.execute("profile.deleteCamera", p);
                }
                if !s.lut_profiles.iter().any(|x| x.id == id) {
                    return Err(bad("profile.deleteImported", format!("no imported profile `{id}`")));
                }
                let stayed = remove_luts(s, std::slice::from_ref(&id))?;
                crate::profile_refs::refresh(s);
                Ok(json!({"deleted": id, "failed": stayed}))
            }
        ),
        cmd!(
            "profile.moveImported",
            "Move Imported Profile to Group",
            [],
            None,
            "{id: lut:…, group} — a new group name makes the group; camera and built-in profiles stay where they are",
            always,
            |s, p| {
                const C: &str = "profile.moveImported";
                let id = text_param(p, "id", C)?;
                let group = destination_group(s, p, "group", C, |x| x.id == id)?;
                let Some(moving) = s.lut_profiles.iter().find(|x| x.id == id).map(|x| (x.id.clone(), x.name.clone())) else {
                    return Err(bad(C, format!("`{id}` is not an imported LUT profile; only those can change group")));
                };
                if let Some(other) = name_clash(s, &[moving], &group) {
                    return Err(bad(C, format!("the group `{group}` already has a profile named `{other}`")));
                }
                let before = lists(s);
                if let Some(x) = s.lut_profiles.iter_mut().find(|x| x.id == id) {
                    x.move_to(group);
                }
                // presets prefer the profile of their own group
                crate::profile_refs::refresh(s);
                save_lists_or_undo(s, before)?;
                Ok(json!({"moved": id}))
            }
        ),
        cmd!(
            "profile.renameGroup",
            "Rename Imported Profile Group",
            [],
            None,
            "{group, name} — the imported LUT profiles in `group` go to `name` (joining a group of that name, ignoring case)",
            always,
            |s, p| {
                const C: &str = "profile.renameGroup";
                let group = existing_group_param(p, "group", C)?;
                let name = destination_group(s, p, "name", C, |x| x.group == group)?;
                let moving: Vec<(String, String)> =
                    s.lut_profiles.iter().filter(|x| x.group == group).map(|x| (x.id.clone(), x.name.clone())).collect();
                if let Some(other) = name_clash(s, &moving, &name) {
                    return Err(bad(C, format!("the group `{name}` already has a profile named `{other}`")));
                }
                let before = lists(s);
                let renamed = s.lut_profiles.iter_mut().filter(|x| x.group == group).map(|x| x.move_to(name.clone())).count();
                if renamed == 0 {
                    return Err(bad(C, format!("no imported profile group `{group}`")));
                }
                crate::profile_refs::refresh(s);
                save_lists_or_undo(s, before)?;
                Ok(json!({"renamed": renamed, "group": name}))
            }
        ),
        cmd!(
            "profile.deleteGroup",
            "Delete Imported Profile Group",
            [],
            None,
            "{group} — deletes every imported LUT profile in `group` (the library's copies; the original files stay) → {deleted: [id], failed: [[file, reason]]} (failed: copies that could not be removed, or that were kept because they can't be told apart from a file another imported profile uses)",
            always,
            |s, p| {
                const C: &str = "profile.deleteGroup";
                let group = existing_group_param(p, "group", C)?;
                let ids: Vec<String> = s.lut_profiles.iter().filter(|x| x.group == group).map(|x| x.id.clone()).collect();
                if ids.is_empty() {
                    return Err(bad(C, format!("no imported profile group `{group}`")));
                }
                let stayed = remove_luts(s, &ids)?;
                crate::profile_refs::refresh(s);
                Ok(json!({"deleted": ids, "failed": stayed}))
            }
        ),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::{Value, json};

    use crate::Session;

    /// The table both files of [`twins`] have: they differ in their title only.
    const SAME_TABLE: &str = "LUT_3D_SIZE 2\n0 0 0\n0.8 0 0\n0 1 0\n0.8 1 0\n0 0 1\n0.8 0 1\n0 1 1\n0.8 1 1\n";

    /// A library opened in a new folder, and two `.cube` files beside it titled Warm and Sunny with the same table.
    fn twins(tag: &str) -> (PathBuf, Session, [PathBuf; 2]) {
        let dir = std::env::temp_dir().join(format!("lc-lutprofiles-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files = ["Warm", "Sunny"].map(|title| {
            let f = dir.join(format!("{title}.cube"));
            std::fs::write(&f, format!("TITLE \"{title}\"\n{SAME_TABLE}")).unwrap();
            f
        });
        let mut s = Session::new().with_fs();
        s.open_library(dir.join("lib"), false).unwrap();
        (dir, s, files)
    }

    fn import(s: &mut Session, file: &std::path::Path) -> Value {
        s.execute("profile.import", &json!({"paths": [file.to_string_lossy()]})).unwrap()
    }

    /// Two files with distinct titles and the same table, imported one by one into the default Imported group and neither
    /// renamed, are two profiles with a copy each, and each file imported again is its own one.
    #[test]
    fn cubes_with_the_same_table_and_distinct_titles_imported_separately_stay_two_profiles() {
        let (dir, mut s, files) = twins("separate");
        let copies = || {
            std::fs::read_dir(dir.join("lib").join("Profiles"))
                .unwrap()
                .filter(|e| e.as_ref().is_ok_and(|e| e.path().extension().is_some_and(|x| x == "cube")))
                .count()
        };
        let warm = import(&mut s, &files[0]);
        let sunny = import(&mut s, &files[1]);
        assert_ne!(sunny["imported"][0]["existing"], true, "{sunny}");
        let ids = [&warm, &sunny].map(|r| r["imported"][0]["id"].as_str().unwrap().to_string());
        assert_ne!(ids[0], ids[1], "another title is another profile");
        assert_eq!(s.profile_info(&ids[0]), Some(("Warm", "Imported")));
        assert_eq!(s.profile_info(&ids[1]), Some(("Sunny", "Imported")));
        assert_eq!((s.lut_profiles.len(), copies()), (2, 2), "{:?}", s.lut_profiles);
        for i in [1, 0] {
            let again = import(&mut s, &files[i]);
            assert_eq!(again["imported"][0]["id"], ids[i].as_str(), "{again}");
            assert_eq!(again["imported"][0]["existing"], true, "{again}");
        }
        assert_eq!((s.lut_profiles.len(), copies()), (2, 2), "{:?}", s.lut_profiles);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Of two files with distinct titles and the same table in the Imported group, the one renamed since, imported again,
    /// is the profile there is, with the name the user gave it, and the other file stays its own profile.
    #[test]
    fn renamed_cube_imported_again_beside_a_twin_is_the_profile_there_is() {
        let (dir, mut s, files) = twins("renamedtwin");
        let ids = files.clone().map(|f| import(&mut s, &f)["imported"][0]["id"].as_str().unwrap().to_string());
        s.execute("profile.renameImported", &json!({"id": ids[0], "name": "Mine"})).unwrap();
        let again = import(&mut s, &files[0]);
        assert_eq!(again["imported"][0]["id"], ids[0].as_str(), "the profile there is: {again}");
        assert_eq!(again["imported"][0]["existing"], true, "{again}");
        assert_eq!(s.profile_info(&ids[0]), Some(("Mine", "Imported")), "the name the user gave it stays");
        let twin = import(&mut s, &files[1]);
        assert_eq!(twin["imported"][0]["id"], ids[1].as_str(), "{twin}");
        assert_eq!(s.lut_profiles.len(), 2, "{:?}", s.lut_profiles);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows takes these stems for devices, also before an extension-like tail: a copy never gets one, and the name
    /// it gets instead is no other id's.
    #[test]
    fn a_copy_stem_is_never_a_windows_device_name() {
        for stem in ["con", "prn", "aux", "nul", "com1", "com9", "lpt1", "lpt9"] {
            for prefix in [super::LUT_PREFIX, super::super::dcp_profiles::DCP_PREFIX] {
                let id = format!("{prefix}{stem}");
                let copy = super::copy_stem(&id, prefix).unwrap();
                assert!(!super::windows_device_name(&copy), "{id} → {copy}");
                assert!(!super::well_formed(&format!("{prefix}{copy}"), prefix), "no id has its name: {copy}");
            }
        }
        assert!(super::windows_device_name("CON.something") && super::windows_device_name("nul.tar.gz"));
        for fine in ["console", "com10", "lpt", "nul-2", "aux1"] {
            assert!(!super::windows_device_name(fine), "{fine}");
            assert_eq!(super::copy_stem(&format!("lut:{fine}"), super::LUT_PREFIX).as_deref(), Some(fine));
        }
    }

    /// A copy's name is its profile's stem and a hash of the very bytes written, for every kind of copy: the same bytes
    /// always come back to the same name, written once (the file there is the copy), and other bytes never take it.
    /// The name is valid on every file system: lower-case ASCII and bounded in length.
    #[test]
    fn a_copy_is_named_after_its_bytes() {
        let root = std::env::temp_dir().join(format!("lc-lutprofiles-named-{}", std::process::id()));
        for ext in ["xmp", "cube", "dcp"] {
            let dir = root.join(ext);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let v1 = super::write_profile_copy(&dir, "pack", ext, b"v1", None).unwrap();
            let again = super::write_profile_copy(&dir, "pack", ext, b"v1", None).unwrap();
            assert_eq!(again, v1, ".{ext}: the same bytes are the copy there");
            let v2 = super::write_profile_copy(&dir, "pack", ext, b"v2", None).unwrap();
            assert_ne!(v2, v1, ".{ext}: other bytes have another name");
            assert_eq!((std::fs::read(&v1).unwrap(), std::fs::read(&v2).unwrap()), (b"v1".to_vec(), b"v2".to_vec()), ".{ext}");
            let other = super::write_profile_copy(&dir, "other", ext, b"v1", None).unwrap();
            assert_ne!(other, v1, ".{ext}: another profile's copy of the same bytes is its own");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3, ".{ext}: no other file written");
            // (each name is the profile's stem, then the hash: one profile's names are never another's)
            for f in [&v1, &v2] {
                let name = f.file_name().unwrap().to_str().unwrap();
                assert!(name.starts_with("pack-") && name.ends_with(&format!(".{ext}")), "{name}");
                assert!(name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.'), "{name}");
            }
        }
        // the longest stem a copy may have still names a file every file system takes
        let long = "a".repeat(super::MAX_COPY_STEM);
        let name = super::copy_name(&root, &long, "cube", b"v1");
        assert!(name.file_name().unwrap().len() < 255, "{name:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file under a copy's name with other bytes is never replaced, also when another writer puts it there between
    /// the look and the copy's publication: the copy fails, saying which file is in the way. One with the same bytes is
    /// the copy. For every kind of copy, on a volume with hard links, one without them, and one without file ids.
    #[test]
    fn a_copy_never_replaces_a_file_under_its_name() {
        fn theirs(f: &std::path::Path) {
            std::fs::write(f, "theirs").unwrap();
        }
        fn same(f: &std::path::Path) {
            std::fs::write(f, "ours").unwrap();
        }
        let root = std::env::temp_dir().join(format!("lc-lutprofiles-race-{}", std::process::id()));
        for (mode, volume) in ["hard links", "no hard links", "no file ids"].into_iter().enumerate() {
            let _links = (mode == 1).then(lightcraft_catalog::safe_file::without_hard_links);
            let _ids = (mode == 2).then(lightcraft_catalog::safe_file::without_file_ids);
            for ext in ["xmp", "cube", "dcp"] {
                let dir = root.join(format!("{mode}-{ext}"));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let name = super::copy_name(&dir, "pack", ext, b"ours");
                super::before_publish(theirs);
                let e = super::write_profile_copy(&dir, "pack", ext, b"ours", None).unwrap_err();
                assert!(e.contains(&name.display().to_string()), "{volume}, .{ext}: {e}");
                assert_eq!(std::fs::read_to_string(&name).unwrap(), "theirs", "{volume}, .{ext}: the other writer's file stays");
                // (and when it was there before the look)
                assert!(super::write_profile_copy(&dir, "pack", ext, b"ours", None).is_err(), "{volume}, .{ext}");
                assert_eq!(std::fs::read_to_string(&name).unwrap(), "theirs", "{volume}, .{ext}");
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{volume}, .{ext}: no temp file left");
                std::fs::remove_file(&name).unwrap();
                super::before_publish(same);
                let ours = super::write_profile_copy(&dir, "pack", ext, b"ours", None).unwrap();
                assert_eq!(ours, name, "{volume}, .{ext}: the same bytes are the copy");
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{volume}, .{ext}");
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
