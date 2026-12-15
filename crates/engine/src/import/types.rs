use super::{Deserialize, HashMap, MediaKind, Photo, PhotoId, Serialize};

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
    /// A file that is in Recently Deleted: restore (default), skip, or import afresh.
    pub on_deleted: OnDeleted,
    pub mode: ImportMode,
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
    /// Copy: a file-name template for the copies ([`crate::rename::expand`] tokens: `{name}`,
    /// `{seq:N}`, `{date:%Y%m%d}`, `{camera}`…), numbered from `rename_start`.
    pub rename: Option<String>,
    pub rename_start: usize,
    /// A metadata preset (by name) applied to every imported photo.
    pub metadata_preset: Option<String>,
    /// Copy: raws are copied as DNG (Copy as DNG).
    pub convert_dng: bool,
    /// Copy or Move: a backup folder. Each file the import copies or moves into the destination is
    /// copied here too, with the same folders and name as in the destination (a mirror of it, not a
    /// folder of its own), and verified as the main copy is. A file the import adds where it is
    /// gets none, and is reported ([`ImportReport::backup_failed`]). `None` (the default): no backup.
    pub backup: Option<String>,
    /// What the import makes of a file whose bytes a library photo already has.
    pub same_content: SameContent,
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

/// What an import makes of a file whose bytes a library photo already has (a duplicate by
/// content). What is read of the file follows from it: a file the job makes a record of is read in
/// full, its XMP sidecar included; one it only matches to a library photo needs no more than its
/// capture time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SameContent {
    /// No record: the report lists it in [`ImportReport::duplicates`]. Its sidecar is read only for
    /// the capture time its file lacks, and not looked up otherwise (a round trip per name on a
    /// network share, #2954).
    #[default]
    Skip,
    /// A record of its own ([`Origin::Created`]), which the Lightroom catalog import makes from
    /// [`Duplicate::file`] (catalogs hold distinct originals with identical bytes): read as any
    /// file the job makes a record of, its XMP sidecar included (#2589).
    Create,
}

/// Where a library record an import job made or landed on came from. The job keeps one origin per
/// record ([`Origins`]), set where the record is made or first matched, and what the import does
/// to a record follows from it: whether its develop settings are an edit to keep, and how the
/// report counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// This job made it, from a file (its metadata, the import defaults, its XMP sidecar) or from a
    /// Lightroom catalog, or it is a photo browsed in Local and not changed since, which holds only
    /// what browsing read from its file, as a record made from that file would (#3434): nothing in
    /// it is an edit made in the library.
    Created,
    /// A photo browsed in Local and changed since browsing that this job brought into the library:
    /// there before the job, with the user's changes.
    Promoted,
    /// In the library before the job.
    Existing,
}

impl Origin {
    /// The origin of `p`, a record that was in the library or browsed in Local when the job found
    /// it: [`Origin::Created`] if browsed and untouched since ([`Photo::untouched_local`]: any
    /// change counts, a rating or keyword too), [`Origin::Promoted`] if browsed and changed,
    /// [`Origin::Existing`] otherwise. Read before the job promotes it (a promoted record is no
    /// longer Local).
    pub fn of(p: &Photo) -> Origin {
        if p.untouched_local() {
            Origin::Created
        } else if p.local {
            Origin::Promoted
        } else {
            Origin::Existing
        }
    }

    /// There before the job: what it has may be the user's own work.
    pub fn was_there(self) -> bool {
        self != Origin::Created
    }
}

/// The origin of each record an import job made or landed on ([`Origin`]): the file import
/// records the ones it makes and promotes ([`ImportReport::origins`]), and a Lightroom catalog
/// import goes on with the same record for the ones it matches and makes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origins(HashMap<PhotoId, Origin>);

impl Origins {
    /// `id`'s origin in this job: the one recorded first. A record the job made stays
    /// [`Origin::Created`] when a later step of the job finds it in the library.
    pub fn record(&mut self, id: PhotoId, origin: Origin) -> Origin {
        *self.0.entry(id).or_insert(origin)
    }
}

/// How copies are filed in the destination. The date is the capture time, else the time of the
/// import.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Organize {
    /// `YYYY/YYYY-MM-DD/` by capture date.
    #[default]
    ByDay,
    /// `YYYY/YYYY-MM/`.
    ByMonth,
    /// All in the destination itself.
    Flat,
    /// A folder template, e.g. `{date:%Y}/{date:%Y%m%d}` → `2026/20260114/`: the template's own
    /// `/` make the levels, each expanded with the file-name tokens ([`crate::rename::expand_folder`];
    /// never outside the destination).
    Template(String),
}

impl Organize {
    /// `date` | `month` | `flat`, or a folder template (anything with a `{`, `/` or `\`).
    pub fn parse(s: &str) -> Option<Organize> {
        match s {
            "date" | "day" | "byDay" => Some(Organize::ByDay),
            "month" | "byMonth" => Some(Organize::ByMonth),
            "flat" | "none" | "intoOneFolder" => Some(Organize::Flat),
            t if t.contains(['{', '/', '\\']) => Some(Organize::Template(t.trim().to_string())),
            _ => None,
        }
    }

    /// The folders (inside the destination) a copy of `p` goes to.
    pub fn folders(&self, p: &Photo) -> Vec<String> {
        let date = p.date();
        let day = date.get(..10).filter(|d| d.len() == 10).unwrap_or("undated");
        let year = day.get(..4).unwrap_or("undated");
        match self {
            Organize::ByDay => vec![year.into(), day.into()],
            Organize::ByMonth => vec![year.into(), day.get(..7).unwrap_or("undated").into()],
            Organize::Flat => Vec::new(),
            Organize::Template(t) => crate::rename::expand_folder(t, p, 1),
        }
    }
}

/// A file found by [`scan`], for the import review.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    /// Not readable.
    pub error: Option<String>,
    /// A raw variant that can't be decoded yet (why): it imports as preview only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_only: Option<String>,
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
}

/// Files an import's folder walk left out ([`super::Expansion::unreadable`], [`super::Expansion::unsupported`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Skipped {
    /// Folders whose contents couldn't be listed.
    pub unreadable: usize,
    /// Files in the folders walked that are not a supported photo type (XMP sidecars not counted).
    pub unsupported: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ImportReport {
    pub imported: Vec<u64>,
    /// The origin of each record in `imported`: made from its file, or a photo browsed in Local
    /// that joined the library. (Not in the report.)
    #[serde(skip)]
    pub origins: Origins,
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
    /// Files found after expanding folders.
    pub scanned: usize,
    /// Photos whose metadata/develop settings were read from an XMP sidecar (or embedded XMP).
    pub sidecars: usize,
    /// What the folder walk left out ([`super::Expansion`]), as `library.importPreview` reports it.
    pub skipped: Skipped,
    /// Per-photo diagnostics from foreign XMP develop settings that could not be fully carried over.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ImportWarning>,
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

#[cfg(test)]
mod tests {
    use super::{Origin, Origins, Photo, PhotoId};

    fn photo(local: bool) -> Photo {
        let source = lightcraft_catalog::Source::File { path: "/photos/a.jpg".into() };
        let mut p = Photo::new(PhotoId(1), source, "a.jpg", "JPEG", 20, 10, "before");
        p.local = local;
        p.set_local_baseline();
        p
    }

    /// A photo browsed in Local and untouched since holds only what browsing read from its file,
    /// so the job counts it as one it made (#3434); any change since browsing, a rating too, makes
    /// it Promoted; a library record is Existing. Only a record the job made wasn't there before.
    #[test]
    fn a_record_s_origin_follows_from_what_it_was_when_the_job_found_it() {
        let mut browsed = photo(true);
        assert!(browsed.untouched_local());
        assert_eq!(Origin::of(&browsed), Origin::Created);
        browsed.rating = 3;
        assert_eq!(Origin::of(&browsed), Origin::Promoted);
        assert_eq!(Origin::of(&photo(false)), Origin::Existing);
        let there: Vec<bool> = [Origin::Created, Origin::Promoted, Origin::Existing].map(Origin::was_there).into();
        assert_eq!(there, [false, true, true]);
    }

    /// The first origin recorded for a record stands for the whole job: a record the job made stays
    /// Created when a later step finds it in the library, and every later `record` returns it.
    #[test]
    fn the_first_origin_recorded_for_a_record_stands() {
        let mut origins = Origins::default();
        assert_eq!(origins.record(PhotoId(1), Origin::Created), Origin::Created);
        assert_eq!(origins.record(PhotoId(1), Origin::Existing), Origin::Created);
        assert_eq!(origins.record(PhotoId(1), Origin::Promoted), Origin::Created);
        assert_eq!(origins.record(PhotoId(2), Origin::Promoted), Origin::Promoted);
        assert_eq!(origins.record(PhotoId(2), Origin::Created), Origin::Promoted);
        assert_eq!(origins.record(PhotoId(3), Origin::Existing), Origin::Existing);
    }
}
