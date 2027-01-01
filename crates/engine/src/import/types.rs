use super::{Deserialize, MediaKind, Photo, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImportMode {
    /// Reference the files where they are.
    #[default]
    Add,
    /// Copy the files into the library's `Originals/` folder.
    Copy,
    /// Move the files there: as Copy, then each original (and its sidecars) is removed from the
    /// source once the copy is verified and catalogued.
    Move,
}

/// What an import does with a file the library already has in Recently Deleted.
///
/// Someone who imports such a file wants the photo in the library again, so the default brings
/// it back (issues #298, #706: before, the import skipped it as "already in the library" while
/// the grid showed it deleted, and the user was stuck). Restoring loses nothing — the edits,
/// rating and albums come back with the photo and Reset Edits gives a clean start — where
/// importing afresh would silently drop them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnDeleted {
    /// Leave it there; the report says so ([`Duplicate::existing_deleted`]).
    Skip,
    /// Bring the trashed photo back, with its edits ([`ImportReport::restored`]); a photo whose
    /// file is no longer where the library had it is relinked to the imported file.
    #[default]
    Restore,
    /// Delete the trashed record permanently and import the file as a new photo.
    Fresh,
}

impl OnDeleted {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "skip" => Some(Self::Skip),
            "restore" => Some(Self::Restore),
            "fresh" => Some(Self::Fresh),
            _ => None,
        }
    }
}

/// What an import does besides adding the photos.
#[derive(Clone, Debug, Default)]
pub struct ImportOptions {
    /// Present only on a Copy handed out by a watched-folder scan.
    pub watch: Option<super::WatchBatch>,
    /// A file that is in Recently Deleted: restore (default), skip, or import afresh.
    pub on_deleted: OnDeleted,
    pub mode: ImportMode,
    /// Copy: the files are temporary downloads the caller removes after the commit. No catalog record may point at
    /// one, so a deleted photo whose own file is gone is restored onto a copy in the destination, and each copy is
    /// matched against the library again when it is committed.
    pub temporary_sources: bool,
    /// Applied to every imported photo (one History entry).
    pub preset: Option<lightcraft_develop::Preset>,
    /// Added to every imported photo.
    pub keywords: Vec<String>,
    /// Browsing a folder: photos come in as `local` (not in the library), and a file with the
    /// same content as one already known is still listed.
    pub local: bool,
    /// Copy: where the copies go (default: the library's `Originals/`).
    pub destination: Option<String>,
    /// Copy: the folders inside the destination.
    pub organize: Organize,
    /// Where to file a copy with no capture date in the file or its sidecar.
    pub missing_date: MissingDate,
    /// Text supplied for this import's `{event}` tag in the folder and file-name templates.
    pub event: String,
    /// Copy: a file-name template for the copies ([`crate::rename::expand`] tokens: `{name}`,
    /// `{seq:N}`, `{date:%Y%m%d}`, `{camera}`…), numbered from `rename_start`.
    pub rename: Option<String>,
    pub rename_start: usize,
    /// A metadata preset (by name) applied to every imported photo.
    pub metadata_preset: Option<String>,
    /// Copy: raws are copied as DNG (Copy as DNG).
    pub convert_dng: bool,
    /// Add: describe supported raws from their headers ([`crate::media::MediaCache::header_probe`]).
    /// A file probed this way has no content hash until a later import reads it on demand.
    pub headers_only: bool,
    /// Copy or Move: a backup folder. Each file the import copies or moves into the destination is
    /// copied here too, with the same folders and name as in the destination (a mirror of it, not a
    /// folder of its own), and verified as the main copy is. A file the import adds where it is
    /// gets none, and is reported ([`ImportReport::backup_failed`]). `None` (the default): no backup.
    pub backup: Option<String>,
    /// A duplicate by content is read as a new file is, its XMP sidecar included: the Lightroom
    /// import makes a record of its own from it ([`Duplicate::file`], #2589). Any other import
    /// skips it without looking up its sidecar (a round trip per name on a network share, #2954).
    pub read_duplicates: bool,
    /// A batch-edit recipe: develop control id / value pairs (e.g. `light.exposure` → 0.5),
    /// applied to every imported photo *after* its XMP sidecar, camera default and import preset,
    /// as one more History step (`Import adjustments`). Only the named controls change; the recipe
    /// is a snapshot taken when the import starts, so editing a preset afterwards cannot change it.
    /// It names plain adjustments only (no white balance, geometry or crop: `cmd::check_recipe`),
    /// and [`ImportJob::new`] refuses anything else.
    /// Empty (the default) = no recipe. A photo the library already has keeps its own settings:
    /// one skipped as a duplicate, restored from Recently Deleted, or joined from a browsed
    /// folder (Local) is never touched, as the preset and keywords never are.
    pub recipe: Vec<(String, f64)>,
}

/// A separate folder can keep undated files out of the dated folders, without changing
/// their catalog dates or how they are renamed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MissingDate {
    /// Use the modification date, then the import date (the original behaviour).
    #[default]
    File,
    Unknown,
    Zero,
}

/// How copies are filed in the destination.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Organize {
    /// `YYYY/YYYY-MM-DD/` by capture date.
    #[default]
    ByDay,
    /// `YYYY/YYYY-MM/`.
    ByMonth,
    /// A single `YYYY-MM/` folder, without a separate parent for the year.
    YearMonth,
    /// All in the destination itself.
    Flat,
    /// A folder template, e.g. `{date:%Y}/{date:%Y%m%d}` → `2026/20260114/`: the template's own
    /// `/` make the levels, each expanded with the file-name tokens ([`crate::rename::expand_folder`];
    /// never outside the destination).
    Template(String),
}

impl Organize {
    /// `date` | `month` | `yearMonth` | `flat`, or a folder template (anything with a `{`, `/` or `\`).
    pub fn parse(s: &str) -> Option<Organize> {
        match s {
            "date" | "day" | "byDay" => Some(Organize::ByDay),
            "month" | "byMonth" => Some(Organize::ByMonth),
            "yearMonth" => Some(Organize::YearMonth),
            "flat" | "none" | "intoOneFolder" => Some(Organize::Flat),
            t if t.contains(['{', '/', '\\']) => Some(Organize::Template(t.trim().to_string())),
            _ => None,
        }
    }

    /// The folders (inside the destination) a copy of `p` goes to.
    pub fn folders(&self, p: &Photo) -> Vec<String> {
        self.folders_with_event(p, "")
    }

    /// The folders for this import, with its event name available to a custom template.
    pub fn folders_with_event(&self, p: &Photo, event: &str) -> Vec<String> {
        self.import_folders(p, event, true, MissingDate::File)
    }

    /// Resolve a review example and a real transfer identically. Capture metadata is
    /// distinct from the file date that may already have filled in `p.captured`.
    pub fn import_folders(&self, p: &Photo, event: &str, has_capture: bool, missing: MissingDate) -> Vec<String> {
        if !has_capture && *self != Organize::Flat {
            match missing {
                MissingDate::File => {}
                MissingDate::Unknown => return vec!["Unknown Date".into()],
                MissingDate::Zero => return vec!["0000-00".into()],
            }
        }
        let date = p.date();
        let day = date.get(..10).filter(|d| d.len() == 10).unwrap_or("undated");
        let year = day.get(..4).unwrap_or("undated");
        match self {
            Organize::ByDay => vec![year.into(), day.into()],
            Organize::ByMonth => vec![year.into(), day.get(..7).unwrap_or("undated").into()],
            Organize::YearMonth => vec![day.get(..7).unwrap_or("undated").into()],
            Organize::Flat => Vec::new(),
            Organize::Template(t) => super::naming::folders(t, p, event),
        }
    }
}

/// A file found by [`scan`], for the import review.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportCandidate {
    pub path: String,
    pub name: String,
    pub format: String,
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub captured: Option<String>,
    /// The displayed date came from the file's modification time. A review
    /// must keep this distinction even when a later scan replaces its probes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub date_from_file: bool,
    /// `"path"` (already in the library), `"content"` (same bytes in the library or earlier in this
    /// list): skipped by the import.
    pub duplicate: Option<String>,
    /// The photo that already has it. On a browsed candidate (`local`): its record.
    pub existing: Option<u64>,
    /// The file was only browsed in Local: the library has a record of it (`existing`) that is not in
    /// the library, so it is not a duplicate and importing it promotes that record.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    /// On the first `"content"` duplicate that is a file of its own, when no library photo has its
    /// bytes but a browsed candidate (`local`) earlier in this list does: the path of that browsed
    /// candidate. Adding in place the browsed photo is the one brought in, and this is a copy in the
    /// source; copying and moving leave the browsed photo out (the engine would add it where it is),
    /// and this file is what they bring in instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browsed_twin: Option<String>,
    /// Why restoring the deleted photo that has this file's path would fail: the file at a deleted DNG photo's
    /// path is not the recorded one, and a Restore import refuses it. Such a file is not a `duplicate` (it is not
    /// restorable by path). Importing it as new is not affected, so it is not an `error` either: the review applies
    /// this only when the choice for deleted photos is Restore.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_refused: Option<String>,
    /// Not readable.
    pub error: Option<String>,
    /// A raw variant that can't be decoded yet (why): it imports as preview only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_only: Option<String>,
    /// The colour label the review goes by: the photo's for a file the library has (a `duplicate` of one of its
    /// photos, a deleted one included), the record's for a browsed file, else what the file's XMP says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<lightcraft_catalog::ColorLabel>,
    /// The file is locked (read-only), as a camera's protect button marks it. Not so for a file the library has (a
    /// `duplicate` of one of its photos, a deleted one included); looked at for any other, a browsed one and one whose
    /// restore is refused among them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// On a file of a deleted photo: its own label and lock, which the review goes by instead when such files are
    /// imported as new ([`ImportCandidate::marks`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_new: Option<FileMarks>,
}

/// A file's colour label and lock, as an import review shows and filters them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileMarks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<lightcraft_catalog::ColorLabel>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Duplicate {
    pub path: String,
    /// The photo that already has these bytes (or this path).
    pub existing: Option<u64>,
    /// `"path"` (already imported from there) or `"content"` (same bytes elsewhere).
    pub reason: &'static str,
    /// That photo is in Recently Deleted (see [`OnDeleted`]).
    #[serde(rename = "existingDeleted", skip_serializing_if = "std::ops::Not::not")]
    pub existing_deleted: bool,
    /// What the file itself says, as a file import reads it; `None` when the file wasn't read (a
    /// path match). A Lightroom import makes a record of its own for a duplicate by content and
    /// starts it from these, not from the other photo's record, which may have been edited (#2589).
    #[serde(skip)]
    pub file: Option<Box<FileFacts>>,
}

/// What a file import reads from a file itself, before anything in the library is edited.
#[derive(Clone, Debug, Default)]
pub struct FileFacts {
    /// The metadata the file carries (EXIF, IPTC, embedded XMP).
    pub meta: lightcraft_catalog::Meta,
    /// The capture time a file import gives it: the file's, else its XMP sidecar's, else the
    /// file's modification time.
    pub captured: Option<String>,
    /// The file's own orientation, when it states one ([`crate::media::ProbeInfo::orientation`]): it turns what its
    /// sidecar's regions were drawn on, the photo as stored, upright (#2674).
    pub orientation: Option<lightcraft_geom::Orientation>,
    /// The part of `orientation` the photo is shown by ([`crate::media::ProbeInfo::stated_orientation`]): regions read
    /// as drawn on the photo as stored turn by this alone.
    pub stated_orientation: Option<lightcraft_geom::Orientation>,
    /// Its XMP sidecar (or a raw's embedded XMP), which a file import merges into the record.
    pub sidecar: Option<crate::sidecar::SidecarData>,
    /// An Apple ProRAW carrying its local tone map ([`crate::media::ProbeInfo::proraw_local_tone`]).
    pub proraw_local_tone: bool,
    /// The detail the raw's camera recorded in it ([`crate::media::ProbeInfo::camera_detail`]).
    pub camera_detail: Option<lightcraft_develop::CameraDetail>,
    /// Of a duplicate that gets a record of its own ([`ImportOptions::read_duplicates`]): what the file's negative scan is
    /// read with, and that read ([`super::negative_read`]).
    pub(crate) probe: Option<Box<crate::media::ProbeInfo>>,
    pub(crate) scan: Option<super::negative_read::ScanRead>,
}

/// What an import's folder walk left out (see [`super::Expansion`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Skipped {
    /// Folders whose contents couldn't be listed.
    pub unreadable: usize,
    /// Files in the folders walked that are not a supported photo type (XMP sidecars not counted).
    pub unsupported: usize,
    /// Links dropped after a target metadata error other than `NotFound`.
    #[serde(skip_serializing_if = "is_zero")]
    pub inaccessible: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ImportReport {
    pub imported: Vec<u64>,
    pub duplicates: Vec<Duplicate>,
    /// [`OnDeleted::Restore`]: photos brought back from Recently Deleted instead of imported.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub restored: Vec<u64>,
    /// Move: the originals that were moved (and removed from the source).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<Moved>,
    /// Move: originals (or sidecars) left at the source, and why — the photo may still have been
    /// imported (from its copy, or in place).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<Kept>,
    /// (path, error)
    pub failed: Vec<(String, String)>,
    /// [`ImportOptions::backup`]: the backup copies made.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<BackupCopy>,
    /// [`ImportOptions::backup`]: imported photos with no backup copy, and why. A Move keeps such a
    /// photo's original at the source ([`ImportReport::kept`]).
    #[serde(rename = "backupFailed", skip_serializing_if = "Vec::is_empty")]
    pub backup_failed: Vec<Kept>,
    /// [`ImportOptions::convert_dng`]: raws copied as they are, not as a DNG, and why.
    #[serde(rename = "notConverted", skip_serializing_if = "Vec::is_empty")]
    pub not_converted: Vec<Kept>,
    /// Files found after expanding folders.
    pub scanned: usize,
    /// Photos whose metadata/develop settings were read from an XMP sidecar (or embedded XMP).
    pub sidecars: usize,
    /// What the folder walk left out ([`super::Expansion`]), as `library.importPreview` reports it.
    pub skipped: Skipped,
    /// Per-photo diagnostics from foreign XMP develop settings that could not be fully carried over.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ImportWarning>,
    /// Imported photos whose settings convert a negative and that have no measurement of the scan, and why (Convert
    /// Negative then uses the film preset's levels).
    #[serde(rename = "notMeasured", skip_serializing_if = "Vec::is_empty")]
    pub not_measured: Vec<NotMeasured>,
    /// Photos that kept their own profile because the import's preset (or default preset, or sidecar) names one made
    /// for another camera, as commands report `keptOwnProfile`.
    #[serde(rename = "keptOwnProfile", skip_serializing_if = "is_zero")]
    pub kept_own_profile: usize,
    /// Which photos those are (ids; [`Self::kept_own_profile`] counts them): a catalogue import goes on from what its
    /// file step gave each new photo, so a photo that kept its own profile there and isn't given another by the
    /// catalogue is still reported.
    #[serde(skip)]
    pub kept_own_profile_photos: std::collections::BTreeSet<u64>,
    /// Imported photos (ids) whose import look was to be measured and could not be, and why: a catalogue import's
    /// untouched virtual copy takes that look, and is then reported with this reason.
    #[serde(skip)]
    pub(crate) look_not_measured: std::collections::BTreeMap<u64, String>,
    /// A catalogue import's: the imported photos (ids) whose untouched virtual copy needs a scan read of its own, and that
    /// read ([`super::negative_read::ScanRead::turned`]).
    #[serde(skip)]
    pub(crate) turned_looks: std::collections::BTreeMap<u64, super::negative_read::TurnedLook>,
    /// The ids in [`Self::imported`] that are records browsed in Local and brought into the library, not new ones: a
    /// catalogue import counts the edits they already had as kept.
    #[serde(skip)]
    pub promoted: std::collections::BTreeSet<u64>,
}

/// A photo imported with Convert Negative on and no measurement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NotMeasured {
    pub id: u64,
    pub reason: String,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A structured diagnostic from foreign XMP develop settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportWarningCode {
    /// A named camera profile was found but cannot be applied as Lightroom does.
    CameraProfile,
    /// Lightroom geometry data was found but its saved transform is not retained.
    UprightGeometry,
    /// One or more other XMP develop fields have no LightCraft mapping.
    UnmappedXmp,
    /// Non-rendering XMP bookkeeping (a digest of state LightCraft does not reuse) was skipped:
    /// unlike an adjustment it cannot make the photo differ from Lightroom (#3050).
    SkippedXmpMetadata,
}

/// The saved Lightroom Upright mode associated with a foreign geometry transform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportUprightMode {
    Off,
    Auto,
    Level,
    Vertical,
    Full,
    Guided,
    Unknown,
}

/// One actionable XMP import diagnostic. `path` is filled when its photo is committed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportWarning {
    pub path: String,
    pub code: ImportWarningCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<ImportUprightMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
}

/// A file moved by an import.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Moved {
    pub from: String,
    pub to: String,
    /// Its sidecars' new paths.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sidecars: Vec<String>,
}

/// A backup copy an import made ([`ImportOptions::backup`]).
#[derive(Clone, Debug, Default, Serialize)]
pub struct BackupCopy {
    /// The imported file: the copy in the destination, which the library uses.
    pub path: String,
    /// Its backup.
    pub to: String,
}

/// A source a Move left where it was.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Kept {
    pub path: String,
    pub reason: String,
}
