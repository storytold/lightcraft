//! Fujifilm film-recipe lookups for the Info panel.
//!
//! Import stores the recipe on the photo. Older catalogs did not, so the panel reads the file on a
//! worker thread and remembers the answer. The memory key includes the library generation: photo
//! ids start at 1 in every catalog, and egui would otherwise keep the previous library's text.

use std::collections::{HashSet, VecDeque};

use lightcraft_catalog::{Photo, Source};

/// How many photos to remember. Alternating two, or stepping back through a filmstrip, must not
/// open the files again. Entries from another library are dropped first.
const CACHE_MAX: usize = 64;
/// A missing or unreadable file is tried again after this long, not on every frame.
const RETRY_AFTER: f64 = 5.0;

pub(crate) const TASK: &str = "Film recipe";

/// One file in one library. Photo ids are not part of it: a virtual copy shares the file, and
/// photo ids start over in every catalog (the library generation keeps those apart).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecipeKey {
    pub library: u64,
    pub path: String,
    pub hash: Option<String>,
    pub file_size: u64,
}

impl RecipeKey {
    pub(crate) fn from_photo(library: u64, photo: &Photo) -> Option<Self> {
        let Source::File { path } = &photo.source else { return None };
        if path.is_empty() {
            return None;
        }
        Some(Self { library, path: path.clone(), hash: photo.content_hash.clone(), file_size: photo.file_size })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecipeView {
    pub text: String,
    pub lines: Vec<(String, String)>,
}

impl RecipeView {
    fn from_recipe(recipe: &lightcraft_meta::FujiRecipe) -> Option<Self> {
        if recipe.rows.is_empty() {
            return None;
        }
        Some(Self { text: recipe.text(), lines: recipe.rows.iter().map(|row| (row.label.clone(), row.value.clone())).collect() })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    Absent,
    Ready(RecipeView),
    /// `at` is egui time, seconds. A recent failure stays blank instead of starting another read.
    Failed(f64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    Show(RecipeView),
    Hidden,
    Wait,
    Start(RecipeKey),
}

#[derive(Default)]
pub(crate) struct Recipes {
    entries: VecDeque<(RecipeKey, Outcome)>,
    inflight: Option<RecipeKey>,
    discard_inflight: bool,
    wanted: Option<RecipeKey>,
}

impl Recipes {
    /// A relink may replace a file cached under several paths or hashes.
    pub(crate) fn forget_paths(&mut self, library: u64, paths: &HashSet<&str>) {
        self.forget_matching(|key| key.library == library && paths.contains(key.path.as_str()));
    }

    /// Relinks with unknown paths invalidate recipe reads across the affected library.
    pub(crate) fn forget_library(&mut self, library: u64) {
        self.forget_matching(|key| key.library == library);
    }

    fn forget_matching(&mut self, matches: impl Fn(&RecipeKey) -> bool) {
        self.entries.retain(|(key, _)| !matches(key));
        if self.wanted.as_ref().is_some_and(&matches) {
            self.wanted = None;
        }
        if self.inflight.as_ref().is_some_and(matches) {
            // Keep the reservation until the worker finishes or is abandoned.
            self.discard_inflight = true;
        }
    }

    /// What the Info panel should do for `photo` in `library` at egui time `now`.
    pub(crate) fn plan(&mut self, library: u64, photo: &Photo, now: f64) -> Plan {
        if let Some(view) = photo.meta.fuji_recipe.as_ref().and_then(RecipeView::from_recipe) {
            self.wanted = None;
            return Plan::Show(view);
        }
        if photo.meta.fuji_recipe_known {
            self.wanted = None;
            return Plan::Hidden;
        }
        let Some(key) = RecipeKey::from_photo(library, photo) else {
            self.wanted = None;
            return Plan::Hidden;
        };
        if !photo.meta.fuji_recipe_recheck && !lightcraft_meta::might_hold_fuji_recipe(&photo.meta.camera, &photo.format, &photo.file_name) {
            self.wanted = None;
            return Plan::Hidden;
        }
        if let Some(hit) = self.cached(&key, now) {
            self.wanted = None;
            return hit;
        }
        if self.inflight.as_ref() == Some(&key) {
            // the user came back to this file: don't start the one they left when this read ends
            self.wanted = None;
            return Plan::Wait;
        }
        if self.inflight.is_some() {
            self.wanted = Some(key);
            return Plan::Wait;
        }
        self.wanted = None;
        Plan::Start(key)
    }

    /// Claim the one background read. A second photo waits until this one finishes.
    pub(crate) fn reserve(&mut self, key: &RecipeKey) -> bool {
        if self.inflight.is_some() {
            self.wanted = Some(key.clone());
            return false;
        }
        if self.wanted.as_ref() == Some(key) {
            self.wanted = None;
        }
        self.inflight = Some(key.clone());
        self.discard_inflight = false;
        true
    }

    /// The worker never started. Remember the failure so the next frame does not try again at once.
    pub(crate) fn fail_reserve(&mut self, key: &RecipeKey, now: f64) {
        if self.inflight.as_ref() == Some(key) {
            self.inflight = None;
        }
        self.remember(key.clone(), Outcome::Failed(now));
    }

    /// The worker died without a result (the task row is already gone).
    pub(crate) fn abandon_idle(&mut self, running: bool, now: f64) {
        if running {
            return;
        }
        let Some(key) = self.inflight.take() else { return };
        if !std::mem::take(&mut self.discard_inflight) {
            self.remember(key, Outcome::Failed(now));
        }
    }

    /// Store `result` when it still belongs to the open library. The photo the user moved on to,
    /// if it still needs a read, is returned so the caller can start it.
    pub(crate) fn finish(
        &mut self,
        key: &RecipeKey,
        result: Result<Option<lightcraft_meta::FujiRecipe>, String>,
        library_now: u64,
        now: f64,
    ) -> Option<RecipeKey> {
        if self.inflight.as_ref() != Some(key) {
            return None;
        }
        self.inflight = None;
        if !std::mem::take(&mut self.discard_inflight) && key.library == library_now {
            let outcome = match result {
                Ok(recipe) => match recipe.as_ref().and_then(RecipeView::from_recipe) {
                    Some(view) => Outcome::Ready(view),
                    None => Outcome::Absent,
                },
                Err(_) => Outcome::Failed(now),
            };
            self.remember(key.clone(), outcome);
        }
        self.wanted.take().filter(|next| next.library == library_now && self.inflight.is_none() && !self.fresh(next, now))
    }

    fn cached(&mut self, key: &RecipeKey, now: f64) -> Option<Plan> {
        let outcome = self.touch(key)?.clone();
        Some(match outcome {
            Outcome::Absent => Plan::Hidden,
            Outcome::Ready(view) => Plan::Show(view),
            Outcome::Failed(at) if now < at || now - at < RETRY_AFTER => Plan::Wait,
            Outcome::Failed(_) => return None,
        })
    }

    fn fresh(&self, key: &RecipeKey, now: f64) -> bool {
        match self.entries.iter().find(|(k, _)| k == key).map(|(_, outcome)| outcome) {
            Some(Outcome::Absent | Outcome::Ready(_)) => true,
            Some(Outcome::Failed(at)) => now < *at || now - at < RETRY_AFTER,
            None => false,
        }
    }

    fn touch(&mut self, key: &RecipeKey) -> Option<&Outcome> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos)?;
        self.entries.push_back(entry);
        self.entries.back().map(|(_, outcome)| outcome)
    }

    fn remember(&mut self, key: RecipeKey, outcome: Outcome) {
        let library = key.library;
        self.entries.retain(|(old, _)| old != &key);
        self.entries.push_back((key, outcome));
        while self.entries.len() > CACHE_MAX {
            if let Some(pos) = self.entries.iter().position(|(old, _)| old.library != library) {
                self.entries.remove(pos);
            } else {
                self.entries.pop_front();
            }
        }
    }
}

/// Read a recipe off the UI thread. `reader`, when the session has one, is the in-memory file
/// hook (the browser build). Otherwise only the EXIF window or the RAF's embedded JPEG is read.
pub(crate) fn read_path(reader: Option<lightcraft_engine::merge::ByteReader>, path: &str) -> Result<Option<lightcraft_meta::FujiRecipe>, String> {
    if let Some(read) = reader {
        let bytes = read(path)?;
        return Ok(lightcraft_meta::recipe_from_bytes(&bytes));
    }
    lightcraft_meta::read_recipe_file(std::path::Path::new(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::{PhotoId, Source};

    fn photo(id: u64, path: &str, format: &str) -> Photo {
        Photo::new(PhotoId(id), Source::File { path: path.into() }, path, format, 100, 80, "2026-10-12")
    }

    fn recipe(value: &str) -> lightcraft_meta::FujiRecipe {
        lightcraft_meta::FujiRecipe { rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: value.into() }] }
    }

    fn key(library: u64, photo: &Photo) -> RecipeKey {
        RecipeKey::from_photo(library, photo).expect("file")
    }

    #[test]
    fn a_stored_recipe_is_shown_and_another_library_is_not() {
        let mut cache = Recipes::default();
        let mut first = photo(1, "C:/one/DSCF0001.JPG", "JPEG");
        first.meta.fuji_recipe = Some(recipe("Classic Chrome"));
        first.meta.fuji_recipe_known = true;
        assert!(matches!(cache.plan(1, &first, 0.0), Plan::Show(view) if view.lines[0].1 == "Classic Chrome"));

        let mut second = photo(1, "D:/two/DSCF0001.JPG", "JPEG");
        second.meta.camera = "FUJIFILM X-T5".into();
        assert!(matches!(cache.plan(2, &second, 0.0), Plan::Start(k) if k.library == 2 && k.path.ends_with("DSCF0001.JPG")));
    }

    #[test]
    fn the_same_photo_id_in_another_library_does_not_reuse_the_cache() {
        let mut cache = Recipes::default();
        let shot = photo(1, "C:/roll/DSCF0001.JPG", "JPEG");
        let first = key(1, &shot);
        assert!(cache.reserve(&first));
        assert!(cache.finish(&first, Ok(Some(recipe("Classic Chrome"))), 1, 0.0).is_none());
        assert!(matches!(cache.plan(1, &shot, 1.0), Plan::Show(view) if view.text.contains("Classic Chrome")));

        let mut other = shot.clone();
        other.meta.camera = "FUJIFILM X-T5".into();
        match cache.plan(2, &other, 1.0) {
            Plan::Start(k) => assert_eq!(k.library, 2),
            other => panic!("library 2 must not show library 1's recipe: {other:?}"),
        }
        // a read started in library 1 that finishes after the switch must not replace that
        // library's answer, and must not become library 2's answer
        let late = key(1, &shot);
        assert!(cache.reserve(&late));
        assert!(cache.finish(&late, Ok(Some(recipe("Eterna"))), 2, 1.0).is_none());
        assert!(matches!(cache.plan(2, &other, 1.0), Plan::Start(_)));
        assert!(matches!(cache.plan(1, &shot, 1.0), Plan::Show(view) if view.text.contains("Classic Chrome")));
    }

    #[test]
    fn alternating_photos_and_a_replaced_file_use_the_cache_key() {
        let mut cache = Recipes::default();
        let a = photo(1, "C:/a.jpg", "JPEG");
        let b = photo(2, "C:/b.jpg", "JPEG");
        let ka = key(4, &a);
        let kb = key(4, &b);
        cache.reserve(&ka);
        assert!(cache.finish(&ka, Ok(Some(recipe("Classic Chrome"))), 4, 0.0).is_none());
        cache.reserve(&kb);
        cache.finish(&kb, Ok(None), 4, 0.0);
        assert!(matches!(cache.plan(4, &a, 1.0), Plan::Show(_)));
        assert!(matches!(cache.plan(4, &b, 1.0), Plan::Hidden));

        let mut replaced = a.clone();
        replaced.content_hash = Some("abc".into());
        assert!(matches!(cache.plan(4, &replaced, 1.0), Plan::Start(k) if k.hash.as_deref() == Some("abc")));
        let mut moved = a.clone();
        if let Source::File { path } = &mut moved.source {
            path.push_str(".new");
        }
        assert!(matches!(cache.plan(4, &moved, 1.0), Plan::Start(_)));
    }

    #[test]
    fn legacy_files_are_checked_unless_the_camera_rules_them_out_and_failures_back_off() {
        let mut cache = Recipes::default();
        let mut dng = photo(6, "C:/legacy.DNG", "DNG");
        assert!(matches!(cache.plan(1, &dng, 0.0), Plan::Start(_)));
        dng.meta.camera = "NIKON Z 9".into();
        assert_eq!(cache.plan(1, &dng, 0.0), Plan::Hidden);
        dng.meta.fuji_recipe_recheck = true;
        assert!(matches!(cache.plan(1, &dng, 0.0), Plan::Start(_)));
        let mut nikon = photo(3, "C:/DSC_0001.NEF", "NEF");
        nikon.meta.camera = "NIKON Z 9".into();
        assert!(matches!(cache.plan(1, &nikon, 0.0), Plan::Hidden));
        assert!(matches!(cache.plan(1, &photo(4, "C:/demo.jpg", "JPEG").tap_demo(), 0.0), Plan::Hidden));

        let jpeg = photo(5, "C:/unknown.jpg", "JPEG");
        let k = key(1, &jpeg);
        cache.reserve(&k);
        assert!(cache.finish(&k, Err("offline".into()), 1, 0.0).is_none());
        assert!(matches!(cache.plan(1, &jpeg, 1.0), Plan::Wait));
        assert!(matches!(cache.plan(1, &jpeg, 6.0), Plan::Start(_)));
    }

    #[test]
    fn only_one_read_runs_and_the_photo_the_user_left_is_not_prefetched() {
        let mut cache = Recipes::default();
        let a = photo(1, "C:/a.jpg", "JPEG");
        let b = photo(2, "C:/b.jpg", "JPEG");
        let ka = key(1, &a);
        assert!(cache.reserve(&ka));
        assert!(matches!(cache.plan(1, &b, 0.0), Plan::Wait));
        assert!(!cache.reserve(&key(1, &b)));
        let mut nikon = photo(9, "C:/c.NEF", "NEF");
        nikon.meta.camera = "NIKON Z 6".into();
        assert!(matches!(cache.plan(1, &nikon, 0.0), Plan::Hidden));
        assert!(cache.finish(&ka, Ok(Some(recipe("Acros"))), 1, 1.0).is_none(), "leaving for a Nikon cancels the queued JPEG");
    }

    #[test]
    fn going_back_to_the_file_being_read_drops_the_one_that_was_waiting() {
        let mut cache = Recipes::default();
        let a = photo(1, "C:/a.jpg", "JPEG");
        let b = photo(2, "C:/b.jpg", "JPEG");
        let ka = key(1, &a);
        assert!(cache.reserve(&ka));
        assert!(matches!(cache.plan(1, &b, 0.0), Plan::Wait));
        assert!(matches!(cache.plan(1, &a, 0.5), Plan::Wait));
        assert!(cache.finish(&ka, Ok(Some(recipe("Acros"))), 1, 1.0).is_none());
        assert!(matches!(cache.plan(1, &b, 1.0), Plan::Start(_)));
    }

    #[test]
    fn a_failed_read_still_starts_the_photo_the_user_moved_to() {
        let mut cache = Recipes::default();
        let a = photo(1, "C:/a.jpg", "JPEG");
        let b = photo(2, "C:/b.jpg", "JPEG");
        let ka = key(1, &a);
        assert!(cache.reserve(&ka));
        assert!(matches!(cache.plan(1, &b, 0.0), Plan::Wait));
        let next = cache.finish(&ka, Err("offline".into()), 1, 1.0).expect("the photo on screen is still waiting");
        assert_eq!(next, key(1, &b));
    }

    #[test]
    fn a_virtual_copy_reuses_the_read_of_the_same_file() {
        let mut cache = Recipes::default();
        let original = photo(1, "C:/roll/DSCF0001.JPG", "JPEG");
        let mut copy = photo(2, "C:/roll/DSCF0001.JPG", "JPEG");
        copy.meta.camera = "FUJIFILM X-T5".into();
        let k = key(1, &original);
        assert_eq!(key(1, &copy), k);
        assert!(cache.reserve(&k));
        assert!(matches!(cache.plan(1, &copy, 0.0), Plan::Wait));
        assert!(cache.finish(&k, Ok(Some(recipe("Classic Chrome"))), 1, 1.0).is_none());
        assert!(matches!(cache.plan(1, &copy, 1.0), Plan::Show(view) if view.lines[0].1 == "Classic Chrome"));
    }

    #[test]
    fn the_cache_forgets_entries_past_its_cap_and_other_libraries_first() {
        let mut cache = Recipes::default();
        let foreign = key(1, &photo(1, "C:/old.jpg", "JPEG"));
        cache.reserve(&foreign);
        cache.finish(&foreign, Ok(None), 1, 0.0);
        for i in 0..CACHE_MAX {
            let shot = photo(i as u64 + 10, &format!("C:/{i}.jpg"), "JPEG");
            let k = key(2, &shot);
            cache.reserve(&k);
            cache.finish(&k, Ok(None), 2, 0.0);
        }
        assert!(matches!(cache.plan(1, &photo(1, "C:/old.jpg", "JPEG"), 1.0), Plan::Start(_)));
        assert!(matches!(cache.plan(2, &photo(10, "C:/0.jpg", "JPEG"), 1.0), Plan::Hidden));
    }

    #[test]
    fn forget_drops_only_a_queued_read_of_that_file() {
        let mut cache = Recipes::default();
        let busy = photo(1, "C:/busy.jpg", "JPEG");
        let waiting = photo(2, "C:/waiting.jpg", "JPEG");
        let kb = key(1, &busy);
        assert!(cache.reserve(&kb));
        assert!(matches!(cache.plan(1, &waiting, 0.0), Plan::Wait));
        cache.forget_paths(1, &HashSet::from(["C:/other.jpg"]));
        let next = cache.finish(&kb, Ok(Some(recipe("Acros"))), 1, 1.0).expect("another file stays queued");
        assert_eq!(next, key(1, &waiting));

        assert!(cache.reserve(&kb));
        assert!(matches!(cache.plan(1, &waiting, 2.0), Plan::Wait));
        cache.forget_paths(1, &HashSet::from(["C:/waiting.jpg"]));
        assert!(cache.finish(&kb, Ok(Some(recipe("Acros"))), 1, 3.0).is_none(), "a relinked file must not restart from the old queue");
    }

    #[test]
    fn find_missing_discards_a_cached_recipe_at_the_destination() {
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let shot = photo(1, "old.jpg", "JPEG");
        let id = shot.id;
        app.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(shot) }).unwrap();
        let library = app.session.library_generation();
        let destination = key(library, &photo(1, "found.jpg", "JPEG"));
        assert!(app.recipes.reserve(&destination));
        app.recipes.finish(&destination, Ok(Some(recipe("Acros"))), library, 0.0);
        let busy = key(library, &photo(2, "busy.jpg", "JPEG"));
        assert!(app.recipes.reserve(&busy));
        assert_eq!(app.recipes.plan(library, app.session.catalog.photo(id).unwrap(), 0.0), Plan::Wait);
        let plan = serde_json::json!({"found": [{"id": id.0, "from": "old.jpg", "to": "found.jpg"}]});
        app.run("library.findMissing", plan).unwrap();
        assert!(app.recipes.finish(&busy, Ok(None), library, 1.0).is_none());
        let found = app.session.catalog.photo(id).unwrap();
        assert!(matches!(app.recipes.plan(library, found, 1.0), Plan::Start(k) if k == destination));
    }

    #[test]
    fn find_missing_redo_discards_cached_and_pending_recipe_reads() {
        use serde_json::json;

        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let old = photo(1, "old.jpg", "JPEG");
        app.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(old.clone()) }).unwrap();
        let library = app.session.library_generation();
        app.run("library.findMissing", json!({"found": [{"id": old.id.0, "from": "old.jpg", "to": "found.jpg"}]})).unwrap();
        let found = app.session.catalog.photo(old.id).unwrap();
        let destination = key(library, found);
        assert_eq!(app.recipes.plan(library, found, 0.0), Plan::Start(destination.clone()));
        assert!(app.recipes.reserve(&destination));
        app.recipes.finish(&destination, Ok(Some(recipe("Acros"))), library, 0.0);
        assert!(matches!(app.recipes.plan(library, found, 0.0), Plan::Show(_)));

        app.run("edit.undo", json!({})).unwrap();
        let restored = app.session.catalog.photo(old.id).unwrap();
        let source = key(library, &old);
        assert_eq!(app.recipes.plan(library, restored, 1.0), Plan::Start(source.clone()));
        assert!(app.recipes.reserve(&source));

        app.run("edit.redo", json!({})).unwrap();
        assert!(app.recipes.finish(&source, Ok(Some(recipe("Eterna"))), library, 2.0).is_none());
        let found = app.session.catalog.photo(old.id).unwrap();
        assert_eq!(app.recipes.plan(library, found, 2.0), Plan::Start(destination));
        assert_eq!(app.recipes.plan(library, &old, 2.0), Plan::Start(source));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_unsaved_direct_find_missing_discards_recipe_reads_for_the_open_library() {
        use lightcraft_catalog::{Op, fault};
        use lightcraft_engine::{ErrorKind, Session};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let library_dir = root.join("library");
        let folder = root.join("found");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("photo.jpg");
        std::fs::write(&path, b"replacement").unwrap();
        let old = photo(1, root.join("photo.jpg").to_str().unwrap(), "JPEG");
        let destination = photo(1, path.to_str().unwrap(), "JPEG");
        let busy = photo(2, "busy.jpg", "JPEG");

        fault::write_on_caller(&library_dir, true);
        let mut session = Session::new();
        session.open_library(&library_dir, false).unwrap();
        session.commit("Import", Op::AddPhoto { photo: Box::new(old.clone()) }).unwrap();
        session.persist().unwrap();
        let mut app = crate::LightcraftApp::new(session, crate::Services::default());
        let library = app.session.library_generation();
        for generation in [library, library + 1] {
            let k = key(generation, &destination);
            assert!(app.recipes.reserve(&k));
            app.recipes.finish(&k, Ok(Some(recipe("Acros"))), generation, 0.0);
        }
        let busy_key = key(library, &busy);
        assert!(app.recipes.reserve(&busy_key));
        assert_eq!(app.recipes.plan(library, &old, 0.0), Plan::Wait);

        fault::install(&library_dir, std::sync::Arc::new(|_| Err(std::io::Error::other("disk full"))));
        let result = app.run_typed("library.findMissing", serde_json::json!({"folder": folder}));
        fault::remove(&library_dir);
        fault::write_on_caller(&library_dir, false);

        assert_eq!(result.unwrap_err().kind, ErrorKind::NotSaved);
        let found = app.session.catalog.photo(old.id).unwrap();
        assert_eq!(found.library_file(), path.to_str(), "the relink applied in memory");
        assert_eq!(app.recipes.inflight.as_ref(), Some(&busy_key), "the worker still holds its reservation");
        assert!(app.recipes.finish(&busy_key, Ok(Some(recipe("Eterna"))), library, 1.0).is_none(), "the old request is no longer queued");
        assert_eq!(app.recipes.plan(library, &busy, 1.0), Plan::Start(busy_key));
        assert_eq!(app.recipes.plan(library, found, 1.0), Plan::Start(key(library, &destination)));
        assert!(matches!(app.recipes.plan(library + 1, &destination, 1.0), Plan::Show(_)));
    }

    #[test]
    fn relink_redo_discards_a_recipe_read_after_undo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("destination.jpg");
        std::fs::write(&path, b"replacement").unwrap();
        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let old = photo(1, "old.jpg", "JPEG");
        app.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(old.clone()) }).unwrap();
        let params = serde_json::json!({});
        app.run("photo.relink", serde_json::json!({"id": old.id.0, "path": path})).unwrap();
        let destination = app.session.catalog.photo(old.id).unwrap().clone();
        app.run("edit.undo", params.clone()).unwrap();

        let library = app.session.library_generation();
        let k = key(library, &destination);
        assert!(app.recipes.reserve(&k));
        app.recipes.finish(&k, Ok(Some(recipe("Acros"))), library, 0.0);
        app.run("edit.redo", params.clone()).unwrap();
        let found = app.session.catalog.photo(old.id).unwrap();
        assert_eq!(app.recipes.plan(library, found, 1.0), Plan::Start(k.clone()));

        assert!(app.recipes.reserve(&k));
        app.recipes.finish(&k, Ok(Some(recipe("Eterna"))), library, 1.0);
        app.run("photo.rate", serde_json::json!({"ids": [old.id.0], "rating": 3})).unwrap();
        app.run("edit.undo", params.clone()).unwrap();
        app.run("edit.redo", params).unwrap();
        let rated = app.session.catalog.photo(old.id).unwrap();
        assert!(matches!(app.recipes.plan(library, rated, 2.0), Plan::Show(view) if view.text.contains("Eterna")));
    }

    #[test]
    fn same_path_relink_forgets_only_that_file_including_a_late_read() {
        let path = std::env::temp_dir().join(format!("lc-fuji-relink-{}.jpg", std::process::id()));
        std::fs::write(&path, b"replacement").unwrap();
        for command in ["photo.relink", "photo.locate"] {
            for (pending, moved) in [(false, false), (true, false), (false, true), (true, true)] {
                let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
                let original = if moved { path.with_extension("old.jpg") } else { path.clone() };
                let shot = photo(1, original.to_str().unwrap(), "JPEG");
                let other = photo(2, "C:/other.jpg", "JPEG");
                for ph in [&shot, &other] {
                    app.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(ph.clone()) }).unwrap();
                }
                app.session.selection.active = Some(shot.id);
                let generation = app.session.library_generation();
                let k = key(generation, &shot);
                let other_key = key(generation, &other);
                app.recipes.reserve(&other_key);
                app.recipes.finish(&other_key, Ok(Some(recipe("Eterna"))), generation, 0.0);
                if moved {
                    let destination = key(generation, &photo(3, path.to_str().unwrap(), "JPEG"));
                    app.recipes.reserve(&destination);
                    app.recipes.finish(&destination, Ok(Some(recipe("Acros"))), generation, 0.0);
                }
                app.recipes.reserve(&k);
                if !pending {
                    app.recipes.finish(&k, Ok(Some(recipe("Classic Chrome"))), generation, 0.0);
                }
                assert!(app.run(command, serde_json::json!({"id": 1, "path": path.with_extension("missing")})).is_err());
                if !pending {
                    assert!(matches!(app.recipes.plan(generation, &shot, 1.0), Plan::Show(_)), "failed relink keeps the cache");
                }
                app.run(command, serde_json::json!({"id": 1, "path": path})).unwrap();
                let relinked = app.session.catalog.photo(shot.id).unwrap().clone();
                assert_eq!(key(generation, &relinked) == k, !moved, "no probe changed the hash or size");
                if pending {
                    assert!(matches!(app.recipes.plan(generation, &relinked, 1.0), Plan::Wait));
                    app.recipes.finish(&k, Ok(Some(recipe("Classic Chrome"))), generation, 1.0);
                }
                assert!(matches!(app.recipes.plan(generation, &relinked, 2.0), Plan::Start(_)), "{command}, pending={pending}, moved={moved}");
                assert!(matches!(app.recipes.plan(generation, &other, 2.0), Plan::Show(view) if view.text.contains("Eterna")));
            }
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn relink_invalidates_destination_copies_across_hashes_and_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("destination.jpg");
        let alias = dir.path().join("alias.jpg");
        std::fs::write(&file, b"replacement").unwrap();
        std::fs::hard_link(&file, &alias).unwrap();

        let mut app = crate::LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        let original = photo(1, "old.jpg", "JPEG");
        let mut copy = photo(2, file.to_str().unwrap(), "JPEG");
        copy.copy_of = Some(original.id);
        copy.content_hash = Some("copy-hash".into());
        let mut aliased_copy = photo(3, alias.to_str().unwrap(), "JPEG");
        aliased_copy.copy_of = Some(original.id);
        for photo in [&original, &copy, &aliased_copy] {
            app.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
        }

        let library = app.session.library_generation();
        let copy_key = key(library, &copy);
        let alias_key = key(library, &aliased_copy);
        assert!(app.recipes.reserve(&copy_key));
        app.recipes.finish(&copy_key, Ok(Some(recipe("Acros"))), library, 0.0);
        assert!(app.recipes.reserve(&alias_key));
        assert_eq!(app.recipes.plan(library, &original, 0.0), Plan::Wait);

        app.run("photo.relink", serde_json::json!({"id": original.id.0, "path": file})).unwrap();
        assert!(app.recipes.finish(&alias_key, Ok(Some(recipe("Eterna"))), library, 1.0).is_none());
        assert_eq!(app.recipes.plan(library, &copy, 2.0), Plan::Start(copy_key));
        assert_eq!(app.recipes.plan(library, &aliased_copy, 2.0), Plan::Start(alias_key));
    }

    trait Tap {
        fn tap_demo(self) -> Self;
    }
    impl Tap for Photo {
        fn tap_demo(mut self) -> Self {
            self.source = Source::Demo { scene: 1 };
            self
        }
    }
}
