//! What a view of the catalog reads of a photo, so that it can be kept through an edit that changed nothing it reads
//! ([`Catalog::unchanged_for`], on [`Catalog::aspects_since`]). A slider drag applies a develop op per tick: a
//! view that doesn't read develop state (most filters and sorts, the sidebar's trees and counts) is kept through
//! the whole drag.
//!
//! Some views *do* read develop state: "edited" filters and rules, Edit Date, Cropped, Treatment and the size rules
//! (crop and orientation change a photo's shown size), and so does any filter or rule that tests a smart album whose
//! rules read it. Those follow every develop edit ([`Catalog::filter_reads`]).

use std::collections::HashSet;

use crate::{AlbumId, Aspects, Catalog, Filter, Rule, RuleSet, Sort, SortKey};

/// Smart-album rule fields whose matches don't depend on a photo's develop state. Every other field (including one
/// added later and not listed here) counts as reading it, so a forgotten field costs a query per slider tick, never
/// a stale view.
const FIELDS_WITHOUT_DEVELOP: &[&str] = &[
    "rating",
    "flag",
    "label",
    "text",
    "missing",
    // an album rule reads what that album holds: see `Catalog::filter_reads_develop`
    "album",
    "virtualCopy",
    "copyName",
    "stacked",
    "fileName",
    "extension",
    "filePath",
    "kind",
    "format",
    "duration",
    // whether another photo has the same file content (content hash; copies, deleted and Local photos have none)
    "sameContent",
    "captureDate",
    "importDate",
    "keywords",
    "keywordCount",
    "person",
    "personCount",
    "title",
    "caption",
    "altText",
    "creator",
    "copyright",
    "copyrightStatus",
    "camera",
    "lens",
    "focalLength",
    "aperture",
    "shutterSpeed",
    "iso",
    "flash",
    "exposureBias",
    "cameraSerial",
    "filmStock",
    "filmCamera",
    "filmLens",
    "location",
    "city",
    "state",
    "country",
    "hasGps",
    // a GPS position inside an area or a circle
    "gpsArea",
    "gpsRadius",
    "sharpness",
    "bestOfGroup",
];

/// Search-text fields (`field:value` in [`Filter::text`]) whose matches don't depend on a photo's develop state. A
/// token on any other field (`edited:`, one added later and not listed here, or a word with a colon in it such as
/// "10:30") counts as reading it, so a forgotten field costs a query per slider tick, never a stale view.
const SEARCH_FIELDS_WITHOUT_DEVELOP: &[&str] = &[
    "rating",
    "stars",
    "flag",
    "label",
    "color",
    "iso",
    "f",
    "aperture",
    "focal",
    "camera",
    "lens",
    "keyword",
    "kw",
    "person",
    "who",
    "type",
    "kind",
    "date",
    "copy",
    "virtual",
    "name",
    "file",
    "film",
    "filmstock",
    "filmcamera",
    "filmlens",
    "-keyword",
    "-kw",
];

/// Whether a search-text word can match differently after a develop edit: a `field:value` word on a field not known
/// to be free of develop state (a quoted one too: erring that way costs a query, never a stale view). A word without
/// a colon is text, which a develop edit doesn't change.
fn token_reads_develop(token: &str) -> bool {
    token.split_once(':').is_some_and(|(field, _)| !SEARCH_FIELDS_WITHOUT_DEVELOP.contains(&field.to_lowercase().as_str()))
}

/// Whether a rule on `field` can match differently after a develop edit (Has Edits, Edit Date, Cropped, Treatment,
/// and the sizes a crop or rotation changes).
pub fn field_reads_develop(field: &str) -> bool {
    !FIELDS_WITHOUT_DEVELOP.contains(&field)
}

impl RuleSet {
    /// Whether any of the rules (nested groups included) tests develop state itself; the albums an Album rule tests
    /// are [`Catalog::filter_reads_develop`]'s concern.
    pub fn reads_develop(&self) -> bool {
        let mut next = vec![self];
        while let Some(set) = next.pop() {
            for rule in &set.rules {
                match rule {
                    Rule::Group { group } => next.push(group),
                    Rule::Field { field, .. } if field_reads_develop(field) => return true,
                    Rule::Field { .. } => {}
                }
            }
        }
        false
    }
}

impl Filter {
    /// Whether the filter itself tests develop state: Edited, an `edited:` (or unlisted) search token or a rule that
    /// does. The albums it tests are [`Catalog::filter_reads_develop`]'s concern.
    pub fn reads_develop(&self) -> bool {
        self.edited.is_some() || self.text.split_whitespace().any(token_reads_develop) || self.rule_set.as_ref().is_some_and(RuleSet::reads_develop)
    }
}

impl Sort {
    /// Whether the order depends on develop state (Edit Date: every edit moves the photo). Every field and key is
    /// named, with no wildcard: a new one doesn't compile until it is put on its side here.
    pub fn reads_develop(&self) -> bool {
        // the date headers (`group`) follow the key's date
        let Sort { key, ascending: _, group: _, seed: _ } = self;
        match key {
            SortKey::EditDate => true,
            SortKey::CaptureDate
            | SortKey::ImportDate
            | SortKey::FileName
            | SortKey::Rating
            | SortKey::Flag
            | SortKey::FileSize
            | SortKey::Random
            | SortKey::Custom
            | SortKey::DeleteDate => false,
        }
    }
}

impl Catalog {
    /// Whether which photos `filter` lets through can change with a develop edit: the filter's own fields and rules,
    /// and those of every smart album it tests, directly or through other smart albums (loops in saved rules end the
    /// search).
    pub fn filter_reads_develop(&self, filter: &Filter) -> bool {
        filter.reads_develop() || self.albums_test(filter.albums_tested(), Filter::reads_develop)
    }

    /// Whether which photos `rules` match can change with a develop edit: the rules themselves, and those of every
    /// smart album they test ([`Catalog::filter_reads_develop`] for rules on their own, such as a view's narrowing).
    pub fn rules_read_develop(&self, rules: &RuleSet) -> bool {
        rules.reads_develop() || self.albums_test(rules.albums_tested(), Filter::reads_develop)
    }

    /// Whether what album `id` holds can change with a develop edit (a smart album whose rules, or those of the
    /// smart albums they test, read develop state). Plain albums never do.
    pub fn album_reads_develop(&self, id: AlbumId) -> bool {
        self.albums_test(vec![id], Filter::reads_develop)
    }

    /// Whether a query can change membership as the clock moves, including smart albums it tests.
    pub fn filter_depends_on_clock(&self, filter: &Filter) -> bool {
        filter.depends_on_now() || self.albums_test(filter.albums_tested(), Filter::depends_on_now)
    }

    /// Whether a rule set can change its matches as the clock moves, including smart albums it tests.
    pub fn rules_depend_on_clock(&self, rules: &RuleSet) -> bool {
        rules.depends_on_now() || self.albums_test(rules.albums_tested(), Filter::depends_on_now)
    }

    fn albums_test(&self, mut next: Vec<AlbumId>, reads: impl Fn(&Filter) -> bool) -> bool {
        let mut seen: HashSet<AlbumId> = HashSet::new();
        while let Some(id) = next.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(rules) = self.album(id).and_then(|a| a.smart.as_deref()) else { continue };
            if reads(rules) {
                return true;
            }
            next.extend(rules.albums_tested());
        }
        false
    }

    /// What of a photo `filter` can read: everything but develop state, unless it (or a smart album it tests) reads
    /// that too.
    pub fn filter_reads(&self, filter: &Filter) -> Aspects {
        if self.filter_reads_develop(filter) { Aspects::ALL } else { Aspects::ALL_BUT_DEVELOP }
    }

    /// Whether something worked out from the catalog at `revision`, reading only `reads` of a photo, is still right:
    /// nothing changed since, or only other things of some photos did (a slider changes no folder's count). `false`
    /// when that is not known ([`Catalog::aspects_since`]).
    pub fn unchanged_for(&self, revision: u64, reads: Aspects) -> bool {
        revision == self.revision || self.aspects_since(revision).is_some_and(|changed| !changed.any_of(reads))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::{Album, Op, Photo, PhotoId, Source};

    fn photo(id: u64) -> Photo {
        Photo::new(PhotoId(id), Source::Demo { scene: 0 }, &format!("IMG_{id}.jpg"), "JPEG", 6000, 4000, "2026-01-01T00:00:00")
    }

    fn rules(v: serde_json::Value) -> RuleSet {
        serde_json::from_value(v).unwrap()
    }

    fn smart(id: u64, rules: RuleSet) -> Op {
        let mut a = Album::new(AlbumId(id), format!("Smart {id}"));
        a.smart = Some(Box::new(Filter { rule_set: Some(rules), ..Default::default() }));
        Op::AddAlbum { album: a }
    }

    #[test]
    fn filters_sorts_and_rules_that_read_develop_state() {
        assert!(!Filter::default().reads_develop());
        assert!(!Filter { text: "harbour rating:3".into(), rating: 2, keyword: Some("travel".into()), ..Default::default() }.reads_develop());
        assert!(Filter { edited: Some(false), ..Default::default() }.reads_develop());
        assert!(Filter { text: "harbour Edited:yes".into(), ..Default::default() }.reads_develop());
        // a search field not known to be free of develop state counts as reading it
        assert!(Filter { text: "cropped:yes".into(), ..Default::default() }.reads_develop());
        assert!(!Filter { text: "harbour kw:travel F:<4 camera:x100".into(), ..Default::default() }.reads_develop());
        assert!(Sort { key: SortKey::EditDate, ..Default::default() }.reads_develop());
        assert!(!Sort { key: SortKey::FileName, ..Default::default() }.reads_develop());
        assert!(!Sort { key: SortKey::Random, seed: 7, ..Default::default() }.reads_develop());
        for field in ["edited", "cropped", "treatment", "editDate", "longEdge", "shortEdge", "aspect", "megapixels"] {
            let nested = rules(
                json!({"rules": [{"field": "rating", "op": ">=", "value": 1}, {"group": {"match": "any", "rules": [{"field": field, "op": "is", "value": true}]}}]}),
            );
            assert!(nested.reads_develop(), "{field}");
        }
        assert!(
            !rules(json!({"rules": [{"field": "rating", "op": ">=", "value": 1}, {"field": "keywords", "op": "contains", "value": "x"}]}))
                .reads_develop()
        );
    }

    /// Every rule field is either known not to read develop state or counts as reading it: a new field must be put
    /// on one side on purpose.
    #[test]
    fn every_rule_field_is_classified() {
        let reads: Vec<&str> = crate::rules::FIELDS.iter().map(|f| f.0).filter(|f| field_reads_develop(f)).collect();
        assert_eq!(reads, ["editDate", "longEdge", "shortEdge", "aspect", "megapixels", "edited", "cropped", "treatment"]);
        for f in FIELDS_WITHOUT_DEVELOP {
            assert!(crate::rules::FIELDS.iter().any(|x| x.0 == *f), "{f} is not a rule field");
        }
    }

    /// Every filter field is classified: a field added to `Filter` stops this from compiling until it is listed
    /// here, on the side it belongs to (and in `Filter::reads_develop` if it reads develop state).
    #[test]
    fn every_filter_field_is_classified() {
        #[rustfmt::skip]
        let Filter {
            // read develop state (`Filter::reads_develop`)
            edited: _, text: _, rule_set: _,
            // what an album holds: `Catalog::filter_reads_develop` follows it
            album: _,
            // don't
            rating: _, rating_op: _, flag: _, label: _, only: _, only_none: _, labels: _, kind: _, deleted: _, date: _,
            library_folder: _, keyword: _, missing: _, jpeg_only: _, person: _, camera: _, lens: _,
            film_stock: _, film_camera: _, film_lens: _, date_from: _, date_to: _, imported: _,
            imported_from: _, merged: _, folder: _, subfolders: _, flags: _, unlabeled: _, virtual_copy: _,
        } = Filter::default();
    }

    #[test]
    fn smart_albums_read_develop_through_the_albums_they_test() {
        let mut c = Catalog::new();
        c.apply(smart(1, rules(json!({"rules": [{"field": "rating", "op": ">=", "value": 3}]})))).unwrap();
        c.apply(smart(2, rules(json!({"rules": [{"field": "edited", "op": "is", "value": true}]})))).unwrap();
        // 3 tests 2 (which reads develop); 4 and 5 test each other (a loop) and 1
        c.apply(smart(3, rules(json!({"rules": [{"field": "album", "op": "is", "value": 2}]})))).unwrap();
        c.apply(smart(4, rules(json!({"rules": [{"field": "album", "op": "is", "value": 5}, {"field": "album", "op": "is", "value": 1}]})))).unwrap();
        c.apply(smart(5, rules(json!({"rules": [{"field": "album", "op": "is", "value": 4}]})))).unwrap();
        c.apply(Op::AddAlbum { album: Album::new(AlbumId(6), "Plain") }).unwrap();
        let reads = |id: u64| c.album_reads_develop(AlbumId(id));
        assert_eq!([1, 2, 3, 4, 5, 6, 7].map(reads), [false, true, true, false, false, false, false]);
        assert!(c.filter_reads_develop(&Filter { album: Some(AlbumId(3)), ..Default::default() }));
        assert!(!c.filter_reads_develop(&Filter { album: Some(AlbumId(4)), ..Default::default() }));
        assert_eq!(c.filter_reads(&Filter { album: Some(AlbumId(3)), ..Default::default() }), Aspects::ALL);
        assert_eq!(c.filter_reads(&Filter { album: Some(AlbumId(4)), ..Default::default() }), Aspects::ALL_BUT_DEVELOP);
    }

    /// A develop edit (settings and a History step, as a slider tick commits them) leaves what reads everything but
    /// develop state; a rating, or a change whose reach isn't known, doesn't.
    #[test]
    fn develop_edits_leave_what_reads_no_develop_state() {
        let mut c = Catalog::new();
        c.apply(Op::AddPhoto { photo: Box::new(photo(1)) }).unwrap();
        let start = c.revision;
        let mut s = (*c.photo(PhotoId(1)).unwrap().develop).clone();
        s.light.exposure = 1.0;
        let set =
            Op::SetDevelop { id: PhotoId(1), settings: Arc::new(s.clone()), label: "Exposure".into(), edited: Some("2026-02-01T00:00:00".into()) };
        let step = Op::PushHistory {
            id: PhotoId(1),
            step: crate::HistoryStep { label: "Exposure".into(), settings: Arc::new(s), start: false, by_no_one: false },
        };
        c.apply(Op::Batch { ops: vec![set, step] }).unwrap();
        assert!(c.unchanged_for(start, Aspects::ALL_BUT_DEVELOP));
        assert!(!c.unchanged_for(start, Aspects::ALL));
        assert!(c.unchanged_for(c.revision, Aspects::ALL), "nothing since");
        let before_rating = c.revision;
        c.apply(Op::SetRating { id: PhotoId(1), rating: 3 }).unwrap();
        assert!(!c.unchanged_for(start, Aspects::ALL_BUT_DEVELOP));
        assert!(!c.unchanged_for(before_rating, Aspects::ALL_BUT_DEVELOP));
        // an album: what it changed for which photos is not known
        let before_album = c.revision;
        c.apply(Op::AddAlbum { album: Album::new(AlbumId(1), "Trip") }).unwrap();
        assert!(!c.unchanged_for(before_album, Aspects::ALL_BUT_DEVELOP));
    }
}
