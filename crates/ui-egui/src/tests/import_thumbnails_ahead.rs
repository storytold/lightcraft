//! The import review reads each file once for all thumbnail sizes, and loads the rows in view before the ones the
//! scrolling comes to next (issue #3786).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use lightcraft_catalog::MediaKind;
use lightcraft_engine::Session;
use lightcraft_engine::import::ImportCandidate;
use serde_json::json;

use crate::headless::Headless;
use crate::import::ImportDialog;
use crate::render::{Renderer, Slot};
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(120);

/// A review of synthetic files that notes each file read, in order.
struct Card {
    h: Headless,
    reads: Arc<Mutex<Vec<usize>>>,
    /// Locked for writing, it holds every read back.
    gate: Arc<RwLock<()>>,
    candidates: Vec<ImportCandidate>,
}

impl Card {
    /// `files` files of `kind`, not listed yet; `workers` load them.
    fn new(kind: MediaKind, files: usize, scale: f32, workers: usize) -> Self {
        let reads: Arc<Mutex<Vec<usize>>> = Arc::default();
        let gate: Arc<RwLock<()>> = Arc::default();
        let read = {
            let (reads, gate) = (reads.clone(), gate.clone());
            Arc::new(move |path: &str| {
                reads.lock().unwrap().push(path.parse().unwrap());
                drop(gate.read());
            })
        };
        let mut session = Session::new();
        let file_read = read.clone();
        session.media.file_loader = Some(Arc::new(move |path, edge, _| {
            file_read(path);
            let (width, height) = (edge.min(1600), edge.min(1600) * 3 / 4);
            Ok((lightcraft_raster::Rgb32f { width, height, data: vec![[0.1, 0.2, 0.3]; width * height] }, Default::default()))
        }));
        session.media.preview_loader = Some(Arc::new(move |path, edge| {
            read(path);
            let (width, height) = (edge.min(1600), edge.min(1600) * 3 / 4);
            Some(lightcraft_raster::Rgba8 { width, height, data: vec![[30, 60, 90, 255]; width * height] })
        }));
        let candidates = (0..files)
            .map(|i| ImportCandidate {
                path: i.to_string(),
                name: format!("IMG_{i:04}"),
                format: if kind == MediaKind::Raw { "CR2" } else { "JPEG" }.into(),
                kind,
                width: 6000,
                height: 4500,
                ..Default::default()
            })
            .collect();
        let mut app = LightcraftApp::new(session, Services { png: None, ..Default::default() });
        app.renderer = Renderer::with_worker_threads(workers);
        // (not the process-wide memory budget's share: other tests lower that)
        app.renderer.import_kept_override = Some(192 << 20);
        Self { h: Headless::new(app, [1300.0, 1000.0], scale), reads, gate, candidates }
    }

    fn open(&mut self) {
        self.h.app.ui.dialog = Some(Dialog::Import { opts: Box::new(ImportDialog::new(self.candidates.clone())) });
    }

    fn settle(&mut self) {
        assert!(self.h.settle(T));
    }

    fn request(&mut self, method: &str, params: serde_json::Value) {
        let response = self.h.request(method, params, T);
        assert_eq!(response["ok"], true, "{method}: {response}");
    }

    /// Scroll the grid and let it come to rest, whatever still loads.
    fn scroll(&mut self, dy: f32) {
        self.request("ui.scroll", json!({"dy": dy}));
        for _ in 0..200 {
            self.h.step();
        }
    }

    fn size(&mut self, size: f32) {
        self.request("engine.execute", json!({"command": "view.importThumbSize", "params": {"size": size}}));
        self.settle();
    }

    fn reads(&self) -> Vec<usize> {
        self.reads.lock().unwrap().clone()
    }

    /// The tiles drawn: the rows in view and one beside them.
    fn drawn(&self) -> BTreeSet<usize> {
        self.h.app.widgets.iter().filter_map(|(id, _)| id.strip_prefix("import:")?.parse().ok()).collect()
    }

    fn picture(&self, tile: u32) -> usize {
        self.h.app.renderer.textures[&Slot::Import(tile)].size.into_iter().max().unwrap()
    }
}

/// Larger thumbnails are made from what was read for the small ones, and have the pixels their tiles show; the small
/// ones are smaller copies.
#[test]
fn import_thumbnail_sizes_do_not_read_the_files_again() {
    for (kind, scale) in [(MediaKind::Raw, 1.0), (MediaKind::Raw, 2.0), (MediaKind::Image, 1.0), (MediaKind::Image, 2.0)] {
        let mut card = Card::new(kind, 300, scale, 4);
        card.open();
        card.settle();
        let small = card.picture(0);
        for size in [200.0, 320.0, 80.0, 320.0] {
            card.size(size);
            // (smaller tiles bring files into view that weren't read yet)
            let reads = card.reads();
            let files: BTreeSet<usize> = reads.iter().copied().collect();
            assert_eq!(files.len(), reads.len(), "{kind:?} at {scale}: a file was read again for {size} points: {reads:?}");
        }
        let large = card.picture(0);
        assert!(large > small && large as f32 >= (320.0 - 8.0) * scale, "{kind:?} at {scale}: {small}, then {large}");
    }
}

/// What was read belongs to its review: another card can have files of the same names and sizes.
#[test]
fn import_thumbnails_of_a_new_review_are_read_from_its_files() {
    let mut card = Card::new(MediaKind::Raw, 4, 1.0, 1);
    card.open();
    card.settle();
    let first = card.reads();
    card.request("ui.dialog.cancel", json!({}));
    card.settle();
    card.open();
    card.settle();
    assert_eq!(card.reads().len(), 2 * first.len());
}

/// The rows in view load from the top, then the rows below, though the worker was busy when the view moved there; the
/// rows passed on the way are dropped, and those far below are not read.
#[test]
fn import_thumbnails_in_view_load_before_the_rows_ahead() {
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, 1);
    let gate = card.gate.clone();
    let closed = gate.write().unwrap();
    card.open();
    for _ in 0..20 {
        card.h.step();
    }
    let top = card.drawn();
    card.request("ui.hoverWidget", json!({"id": "import:0"}));
    card.scroll(-4000.0);
    let drawn = card.drawn();
    let (first, last) = (*drawn.first().unwrap(), *drawn.last().unwrap());
    assert!(first > *top.last().unwrap(), "the first rows scrolled away: {top:?}, {drawn:?}");
    let started = card.reads().len();
    drop(closed);
    card.settle();
    let after = card.reads().split_off(started);
    assert!(drawn.iter().all(|i| after.contains(i)), "every tile drawn is loaded: {after:?} for {drawn:?}");
    // (the row above the view is drawn too, and comes last)
    let (above, down): (Vec<usize>, Vec<usize>) = after.iter().partition(|i| **i < after[0]);
    assert!(above.len() * 2 < drawn.len(), "the top of the view comes first: {after:?} for {drawn:?}");
    assert!(down.is_sorted() && after.ends_with(&above), "from the top of the view down, then above it: {after:?}");
    assert!(down.last() > Some(&last), "rows below the view are loaded ahead: {after:?} for {drawn:?}");
    assert!(after.iter().all(|i| (first..last + 3 * drawn.len()).contains(i)), "only near the view: {after:?} for {drawn:?}");
}

/// Scrolling up loads the rows above ahead; without room to keep them no row is loaded ahead.
#[test]
fn import_thumbnails_ahead_follow_the_scrolling_and_the_room_kept() {
    for room in [true, false] {
        let mut card = Card::new(MediaKind::Raw, 1000, 1.0, 1);
        if !room {
            card.h.app.renderer.import_kept_override = Some(0);
        }
        card.open();
        card.settle();
        card.request("ui.hoverWidget", json!({"id": "import:0"}));
        let gate = card.gate.clone();
        let closed = gate.write().unwrap();
        card.scroll(-6000.0);
        card.scroll(1500.0);
        let (started, drawn) = (card.reads().len(), card.drawn());
        drop(closed);
        card.settle();
        let after = card.reads().split_off(started);
        assert_eq!(after.iter().any(|i| Some(i) < drawn.first()), room, "{after:?} around {drawn:?}");
        assert!(after.iter().all(|i| Some(i) <= drawn.last()), "nothing below while going up: {after:?} around {drawn:?}");
    }
}
