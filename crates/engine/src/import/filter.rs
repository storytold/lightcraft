//! Which files of an import review are shown ([`ReviewFilter`]), and what a scan reads for it: whether a file is
//! locked, and its colour label (issue #7337).

use super::scan::ScanOutput;
use super::{Deserialize, ImportCandidate, ListedFolders, Path, Serialize};
use lightcraft_catalog::{Catalog, ColorLabel};
use serde_json::Value;
use std::borrow::Cow;

/// Whether the file is locked: read-only, as a camera's protect button marks a photo on the card. On a Mac a card's
/// read-only mark is the file's "immutable" flag.
pub(crate) fn is_locked(meta: &std::fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        // UF_IMMUTABLE and SF_IMMUTABLE of <sys/stat.h>
        if meta.st_flags() & (0x2 | 0x2_0000) != 0 {
            return true;
        }
    }
    meta.permissions().readonly()
}

/// The type name `format` (a format or an extension) goes by: upper case, `JPEG` as `JPG` and `TIFF` as `TIF`. The name
/// is borrowed when it is already upper-case ASCII, so a review that asks for every candidate's type each frame builds
/// a string for the others only.
fn type_name(format: &str) -> Cow<'_, str> {
    let f = format.trim();
    if f.is_empty() {
        return Cow::Borrowed("?");
    }
    let upper: Cow<'_, str> =
        if f.is_ascii() && !f.bytes().any(|b| b.is_ascii_lowercase()) { Cow::Borrowed(f) } else { Cow::Owned(f.to_uppercase()) };
    match upper.as_ref() {
        "JPEG" => Cow::Borrowed("JPG"),
        "TIFF" => Cow::Borrowed("TIF"),
        _ => upper,
    }
}

impl ImportCandidate {
    /// The candidate's file type, as a review groups them: its format, or its extension when the probe named none
    /// (`JPEG` and `JPG` are one type).
    pub fn file_type(&self) -> Cow<'_, str> {
        if self.format.trim().is_empty() {
            type_name(Path::new(&self.path).extension().and_then(|e| e.to_str()).unwrap_or_default())
        } else {
            type_name(&self.format)
        }
    }
}

/// Which candidates a review shows: those that pass every part that is set. The default shows all.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReviewFilter {
    /// The file types shown ([`ImportCandidate::file_type`]); empty: any.
    pub types: Vec<String>,
    /// The colour labels shown (`None`: no label); empty: any.
    pub labels: Vec<Option<ColorLabel>>,
    /// Only the locked files, or only the others.
    pub locked: Option<bool>,
}

impl ReviewFilter {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn shows(&self, c: &ImportCandidate) -> bool {
        (self.types.is_empty() || self.types.iter().any(|t| *t == c.file_type()))
            && (self.labels.is_empty() || self.labels.contains(&c.label))
            && self.locked.is_none_or(|locked| locked == c.locked)
    }

    /// The `filter` param of `library.importPreview`: `{types?, labels?, locked?}`. An unknown key or value is an
    /// error, not a filter that shows everything.
    pub fn parse(v: &Value) -> Result<Self, String> {
        let map = match v {
            Value::Null => return Ok(Self::default()),
            Value::Object(map) => map,
            _ => return Err("`filter` must be an object".into()),
        };
        let names = |key: &str, v: &Value| -> Result<Vec<String>, String> {
            let wrong = || format!("`filter.{key}` must be a list of names");
            v.as_array().ok_or_else(wrong)?.iter().map(|t| t.as_str().map(str::to_owned).ok_or_else(wrong)).collect()
        };
        let label = |t: &String| {
            if t.eq_ignore_ascii_case("none") { Ok(None) } else { ColorLabel::parse(t).map(Some).ok_or_else(|| format!("unknown label `{t}`")) }
        };
        let mut out = Self::default();
        for (key, v) in map {
            match key.as_str() {
                "types" => out.types = names(key, v)?.iter().map(|t| type_name(t.trim().trim_start_matches('.')).into_owned()).collect(),
                "labels" => out.labels = names(key, v)?.iter().map(label).collect::<Result<_, _>>()?,
                "locked" => out.locked = Some(v.as_bool().ok_or("`filter.locked` must be true or false")?),
                _ => return Err(format!("unknown filter `{key}` (types, labels, locked)")),
            }
        }
        Ok(out)
    }
}

/// The label an XMP packet names, as it is written there ("" for none).
fn packet_label(xmp: &str) -> Option<String> {
    lightcraft_meta::parse_xmp(xmp).ok()?.metadata.label
}

/// Read the colour label of each file `out` lists from what an import of it would read: its embedded XMP and its XMP
/// sidecar, whose label wins. Several files at once; the ones not reached once `cancel` is set have no label. A file
/// the library knows by path keeps its photo's and doesn't count as locked, also a deleted one that can be restored, and
/// a browsed one is looked at for its lock.
pub(super) fn read_marks(out: &mut ScanOutput, library: &Catalog, naming: crate::sidecar::SidecarNaming, cancel: &std::sync::atomic::AtomicBool) {
    // (the web has no files to look at)
    if cfg!(target_arch = "wasm32") {
        return;
    }
    // the folders of files picked one by one were not listed by the walk: one listing each says which have sidecars
    let probed: Vec<String> = out.candidates.iter().filter(|c| out.probes.contains_key(&c.path)).map(|c| c.path.clone()).collect();
    let picked_from = out.listed.unlisted(&probed);
    let mut picked = ListedFolders::default();
    picked.list(&picked_from, &Default::default(), cancel);
    let picked_from: std::collections::HashSet<&Path> = picked_from.iter().map(std::path::PathBuf::as_path).collect();
    // (every file listed takes part in who owns a shared `IMG_0001.xmp`, as in an import of them all)
    let arriving = out.candidates.iter().filter(|c| c.error.is_none()).map(|c| (c.path.as_str(), c.kind));
    let stems = crate::sidecar::ImportStems::for_moves(Some(library), arriving, &Default::default());
    let marks = super::files::at_once(&out.candidates, cancel, |c| {
        let Some(info) = out.probes.get(&c.path) else {
            let locked = c.local && std::fs::metadata(&c.path).is_ok_and(|m| is_locked(&m));
            return (locked, c.label);
        };
        if c.duplicate.as_deref() == Some("path") {
            return (false, c.label);
        }
        let by_hand = Path::new(&c.path).parent().is_some_and(|dir| picked_from.contains(dir));
        let listed = if by_hand { &picked } else { &out.listed };
        let sidecar = listed.find_for_import(&stems, naming, &c.path).and_then(|f| crate::sidecar::read_import_sidecar(&f));
        let name = sidecar.as_deref().and_then(packet_label).or_else(|| info.xmp.as_deref().and_then(packet_label));
        (info.locked, name.and_then(|name| library.label_from_name(&name)))
    });
    for (c, mark) in out.candidates.iter_mut().zip(marks) {
        if let Some((locked, label)) = mark {
            (c.locked, c.label) = (locked, label);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Issue #7337: every part that is set narrows the review, and a filter that can't be read is refused.
    #[test]
    fn a_filter_shows_what_passes_all_its_parts() {
        let file = |path: &str, label, locked| ImportCandidate { path: path.into(), label, locked, ..Default::default() };
        let files = [
            file("a.nef", None, true),
            file("b.nef", Some(ColorLabel::Red), false),
            file("c.JPEG", Some(ColorLabel::Red), true),
            file("d.jpg", None, false),
        ];
        let shown = |filter: Value| -> String {
            let filter = ReviewFilter::parse(&filter).unwrap();
            files.iter().filter(|c| filter.shows(c)).map(|c| &c.path[..1]).collect()
        };
        assert_eq!(shown(Value::Null), "abcd");
        assert_eq!(shown(json!({"types": ["NEF"]})), "ab");
        assert_eq!(shown(json!({"types": [".jpeg"]})), "cd");
        assert_eq!(shown(json!({"labels": ["red"]})), "bc");
        assert_eq!(shown(json!({"labels": ["none", "blue"]})), "ad");
        assert_eq!(shown(json!({"labels": ["None", "RED"]})), "abcd");
        assert_eq!(shown(json!({"locked": true})), "ac");
        assert_eq!(shown(json!({"locked": false, "types": ["JPG"]})), "d");
        assert_eq!(shown(json!({"locked": true, "labels": ["red"], "types": ["NEF"]})), "");
        for bad in [json!([]), json!({"type": ["NEF"]}), json!({"types": "NEF"}), json!({"labels": ["teal"]}), json!({"locked": "yes"})] {
            assert!(ReviewFilter::parse(&bad).is_err(), "{bad}");
        }
    }
}
