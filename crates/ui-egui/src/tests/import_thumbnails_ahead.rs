//! The import review reads each file once for all thumbnail sizes, and loads the rows in view before the ones the
//! scrolling comes to next (issue #3786).

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use lightcraft_catalog::MediaKind;
use lightcraft_engine::Session;
use lightcraft_engine::import::{ImportCandidate, ReviewFilter};
use lightcraft_engine::memory::WorkGate;
use serde_json::json;

use crate::headless::Headless;
use crate::import::ImportDialog;
use crate::render::{ImportJob, ImportJobs, Renderer, Slot};
use crate::state::Dialog;
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(120);

/// A review of synthetic files that notes each file read, in order.
struct Card {
    h: Headless,
    reads: Arc<Mutex<Vec<usize>>>,
    /// The size each read was asked for.
    edges: Arc<Mutex<Vec<usize>>>,
    /// The files read as background work.
    background: Arc<Mutex<BTreeSet<usize>>>,
    /// The files being read.
    running: Arc<Mutex<BTreeSet<usize>>>,
    /// The files whose reads are held back.
    held: Arc<Mutex<BTreeSet<usize>>>,
    /// Locked for writing, it holds every read back.
    gate: Arc<RwLock<()>>,
    /// Stands for the process-wide memory gate, which other tests use: each read takes one of its hundred bytes.
    memory: Arc<WorkGate>,
    candidates: Vec<ImportCandidate>,
}

impl Card {
    /// `files` files of `kind`, not listed yet; `workers` load them.
    fn new(kind: MediaKind, files: usize, scale: f32, workers: usize) -> Self {
        let reads: Arc<Mutex<Vec<usize>>> = Arc::default();
        let edges: Arc<Mutex<Vec<usize>>> = Arc::default();
        let background: Arc<Mutex<BTreeSet<usize>>> = Arc::default();
        let gate: Arc<RwLock<()>> = Arc::default();
        let running: Arc<Mutex<BTreeSet<usize>>> = Arc::default();
        let held: Arc<Mutex<BTreeSet<usize>>> = Arc::default();
        let memory = Arc::new(WorkGate::new(100));
        let read = {
            let (reads, edges, background, gate) = (reads.clone(), edges.clone(), background.clone(), gate.clone());
            let (running, held, memory) = (running.clone(), held.clone(), memory.clone());
            Arc::new(move |path: &str, edge: usize| {
                let file = path.parse().unwrap();
                if lightcraft_engine::memory::is_background() {
                    background.lock().unwrap().insert(file);
                }
                reads.lock().unwrap().push(file);
                edges.lock().unwrap().push(edge);
                running.lock().unwrap().insert(file);
                let _memory = memory.acquire_for_decode(1);
                drop(gate.read());
                while held.lock().unwrap().contains(&file) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                running.lock().unwrap().remove(&file);
            })
        };
        let mut session = Session::new();
        let file_read = read.clone();
        session.media.file_loader = Some(Arc::new(move |path, edge, _| {
            file_read(path, edge);
            let (width, height) = (edge.min(1600), edge.min(1600) * 3 / 4);
            Ok((lightcraft_raster::Rgb32f { width, height, data: vec![[0.1, 0.2, 0.3]; width * height] }, Default::default()))
        }));
        session.media.preview_loader = Some(Arc::new(move |path, edge| {
            read(path, edge);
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
        Self { h: Headless::new(app, [1300.0, 1000.0], scale), reads, edges, background, running, held, gate, memory, candidates }
    }

    fn open(&mut self) {
        self.open_filtered(ReviewFilter::default());
    }

    fn open_filtered(&mut self, filter: ReviewFilter) {
        let mut dialog = ImportDialog::new(self.candidates.clone());
        dialog.filter = filter;
        self.h.app.ui.dialog = Some(Dialog::Import { opts: Box::new(dialog) });
    }

    /// [`Self::open`] with its only worker held at the first file, whenever that worker gets to run.
    fn open_at_first(&mut self) {
        self.open();
        self.wait(|card| !card.reads().is_empty());
        self.frames();
    }

    /// Run frames until `done`.
    fn wait(&mut self, done: impl Fn(&Self) -> bool) {
        let end = std::time::Instant::now() + T;
        while !done(self) {
            assert!(std::time::Instant::now() < end, "it didn't get there in time");
            self.h.step();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn loaded(&self, tile: usize) -> bool {
        self.h.app.renderer.textures.contains_key(&Slot::Import(tile as u32))
    }

    /// With the memory taken: the file that waits for it once the tiles in view are loaded.
    fn waits_for_memory(&mut self) -> usize {
        self.wait(|card| {
            let in_view = card.h.app.renderer.imports_in_view();
            !in_view.is_empty() && in_view.iter().all(|i| card.loaded(*i as usize)) && !card.running.lock().unwrap().is_empty()
        });
        self.frames();
        let waiting = self.running.lock().unwrap().first().copied().expect("out of view, it waits");
        assert!(self.background.lock().unwrap().contains(&waiting));
        waiting
    }

    /// Run frames for a while, whatever still loads.
    fn frames(&mut self) {
        for _ in 0..50 {
            self.h.step();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Run frames until every thumbnail is loaded. A file still read for a tile scrolled away keeps rows ahead from being
    /// asked for, but not the window from settling: the frame after it ended asks for them.
    fn settle(&mut self) {
        let end = std::time::Instant::now() + T;
        loop {
            assert!(self.h.settle(T));
            assert!(std::time::Instant::now() < end, "thumbnails still load");
            let (done, asked) = (self.h.app.renderer.imports_done(), self.h.app.renderer.import_jobs_built);
            self.h.step();
            if done && self.h.app.renderer.import_jobs_built == asked {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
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

    fn read_more_than_twice(&self) -> Option<usize> {
        let reads = self.reads();
        reads.iter().copied().find(|file| reads.iter().filter(|read| *read == file).count() > 2)
    }

    /// The tiles drawn: the rows in view and one beside them.
    fn drawn(&self) -> BTreeSet<usize> {
        self.h.app.widgets.iter().filter_map(|(id, _)| id.strip_prefix("import:")?.parse().ok()).collect()
    }

    /// Hold back the reads of every tile out of view now, except for `but`.
    fn hold_out_of_view(&self, but: &[usize]) {
        let in_view = self.h.app.renderer.imports_in_view();
        let out = (0..self.candidates.len()).filter(|i| !in_view.contains(&(*i as u32)) && !but.contains(i));
        *self.held.lock().unwrap() = out.collect();
    }

    /// The tiles of the last row drawn, which is below the view.
    fn last_row(&self) -> Vec<usize> {
        let tiles = || self.h.app.widgets.iter().filter_map(|(id, rect)| Some((id.strip_prefix("import:")?.parse().ok()?, rect.min.y)));
        let last = tiles().map(|(_, top)| top).fold(f32::MIN, f32::max);
        tiles().filter(|(_, top)| *top == last).map(|(tile, _)| tile).collect()
    }

    fn picture(&self, tile: u32) -> usize {
        self.h.app.renderer.textures[&Slot::Import(tile)].size.into_iter().max().unwrap()
    }
}

/// Larger thumbnails of a raw are made from what was read for the small ones, and have the pixels their tiles show; the
/// small ones are smaller copies. Another file is read for a small tile at the size that needs, and once more for all
/// larger ones.
#[test]
fn import_thumbnail_sizes_do_not_read_the_files_again() {
    for (kind, scale) in [(MediaKind::Raw, 1.0), (MediaKind::Raw, 2.0), (MediaKind::Image, 1.0), (MediaKind::Image, 2.0)] {
        let mut card = Card::new(kind, 300, scale, 4);
        card.open();
        card.settle();
        let small = card.picture(0);
        let first = card.edges.lock().unwrap().iter().copied().max();
        let most = if kind == MediaKind::Raw { 1 } else { 2 };
        for size in [200.0, 320.0, 80.0, 320.0] {
            card.size(size);
            // (smaller tiles bring files into view that weren't read yet)
            let reads = card.reads();
            let again = reads.iter().find(|file| reads.iter().filter(|read| read == file).count() > most);
            assert_eq!(again, None, "{kind:?} at {scale}: read more than {most} times, now for {size} points: {reads:?}");
            let kept = card.h.app.renderer.import_pictures.mem_usage().0;
            let files = reads.iter().collect::<BTreeSet<_>>().len();
            assert!(kept <= files, "{kind:?} at {scale}: {kept} pictures kept of {files} files");
        }
        if (kind, scale) == (MediaKind::Image, 2.0) {
            assert!(first < card.edges.lock().unwrap().iter().copied().max(), "the first read is no larger than its tile needs");
        }
        let large = card.picture(0);
        assert!(large > small && large as f32 >= (320.0 - 8.0) * scale, "{kind:?} at {scale}: {small}, then {large}");
    }
}

/// A raw whose camera JPEG is missing or too small is decoded for the tile it is shown in, and once more, for all larger
/// sizes, only when larger tiles need it. The JPEG is looked for once.
#[test]
fn import_thumbnails_of_a_raw_without_a_preview_are_decoded_at_the_tile_size() {
    for preview in [None, Some(160)] {
        let mut card = Card::new(MediaKind::Raw, 4, 2.0, 1);
        let looked: Arc<Mutex<Vec<String>>> = Arc::default();
        let looks = looked.clone();
        card.h.app.session.media.preview_loader = Some(Arc::new(move |path, _| {
            looks.lock().unwrap().push(path.into());
            let (width, height) = (preview?, 120);
            Some(lightcraft_raster::Rgba8 { width, height, data: vec![[30, 60, 90, 255]; width * height] })
        }));
        card.h.app.ui.import_thumb_size = 80.0;
        card.open();
        card.settle();
        let largest = |card: &Card| card.edges.lock().unwrap().iter().copied().max();
        let (first, small) = (largest(&card), card.picture(0));
        assert_eq!(card.reads().len(), 4, "{preview:?}: each decoded once");
        let mut shown = small;
        for size in [116.0, 240.0, 320.0] {
            card.size(size);
            assert!(card.picture(0) > shown, "{preview:?}: {shown}, then {} for {size} points", card.picture(0));
            shown = card.picture(0);
            assert_eq!(card.read_more_than_twice(), None, "{preview:?}: now for {size} points: {:?}", card.reads());
        }
        assert!(largest(&card) > first, "{preview:?}: {first:?} for the first tiles, then {:?}", largest(&card));
        let (pictures, bytes) = card.h.app.renderer.import_pictures.mem_usage();
        let edge = crate::import::thumb_edge(320.0, 2.0);
        assert!(bytes <= pictures * (edge * edge * 4 + 64), "{preview:?}: {bytes} bytes for {pictures} pictures, larger than any tile needs");
        assert!(card.picture(0) > small && card.picture(0) as f32 >= (320.0 - 8.0) * 2.0, "{preview:?}: {small}, then {}", card.picture(0));
        let decoded = card.reads().len();
        card.size(80.0);
        card.size(320.0);
        assert_eq!(card.reads().len(), decoded, "{preview:?}: the large picture is kept");
        let mut looked = looked.lock().unwrap().clone();
        looked.sort();
        assert_eq!(looked, ["0", "1", "2", "3"], "{preview:?}: each looked into for its JPEG once");
    }
}

/// A raw that can't be decoded shows its small camera JPEG at every size, and is not read again for each of them.
#[test]
fn import_thumbnails_of_a_raw_that_cannot_be_decoded_are_read_twice_at_most() {
    let mut card = Card::new(MediaKind::Raw, 4, 2.0, 1);
    let read = card.h.app.session.media.file_loader.take().unwrap();
    card.h.app.session.media.file_loader = Some(Arc::new(move |path, edge, with| {
        read(path, edge, with)?;
        Err("cannot be decoded".into())
    }));
    card.h.app.session.media.preview_loader =
        Some(Arc::new(|_, _| Some(lightcraft_raster::Rgba8 { width: 160, height: 120, data: vec![[30, 60, 90, 255]; 160 * 120] })));
    card.h.app.ui.import_thumb_size = 80.0;
    card.open();
    card.settle();
    for size in [116.0, 240.0, 320.0] {
        card.size(size);
        assert_eq!(card.picture(0), 160, "the camera JPEG, at {size} points");
        assert_eq!(card.read_more_than_twice(), None, "now for {size} points: {:?}", card.reads());
    }
}

/// What was read belongs to its review: another card can have files of the same names and sizes.
#[test]
fn import_thumbnails_of_a_new_review_are_read_from_its_files() {
    for close in [("ui.dialog.cancel", json!({})), ("engine.execute", json!({"command": "view.back"}))] {
        let mut card = Card::new(MediaKind::Raw, 4, 1.0, 1);
        card.open();
        card.settle();
        let first = card.reads();
        card.request(close.0, close.1.clone());
        card.settle();
        assert!(card.h.app.ui.dialog.is_none());
        card.open();
        card.settle();
        assert_eq!(card.reads().len(), 2 * first.len(), "closed with {close:?}");
    }
}

/// The rows in view load from the top, then those near them, though the worker was busy when the view moved there; the
/// rows passed on the way are dropped, and those far below are not read.
#[test]
fn import_thumbnails_in_view_load_before_the_rows_ahead() {
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, 1);
    let gate = card.gate.clone();
    let closed = gate.write().unwrap();
    card.open_at_first();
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
    // (the row above the view is drawn too, and comes after it)
    let in_view = after.iter().position(|i| *i < after[0]).unwrap();
    assert!(after[..in_view].is_sorted() && in_view * 2 > drawn.len(), "the view first, from its top: {after:?} for {drawn:?}");
    assert!(after.iter().max() > Some(&last), "rows below the view are loaded ahead: {after:?} for {drawn:?}");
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

/// Rows ahead leave workers free for what comes into view, however slowly they are read.
#[test]
fn import_thumbnails_ahead_never_take_every_worker() {
    let workers = 4;
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, workers);
    card.h.app.renderer.import_kept_override = Some(0);
    card.open();
    card.settle();
    let shown = card.reads().len();
    let gate = card.gate.clone();
    let closed = gate.write().unwrap();
    card.h.app.renderer.import_kept_override = Some(192 << 20);
    card.frames();
    let ahead = card.reads().len() - shown;
    assert!(ahead > 0 && ahead < workers, "{ahead} of {workers} workers");
    drop(closed);
    card.settle();
}

/// Tiles whose files were asked for while in view count as rows ahead once larger tiles leave them below it, those of the
/// row drawn below the view too.
#[test]
fn import_thumbnails_no_longer_in_view_count_as_rows_ahead() {
    let workers = 4;
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, workers);
    let gate = card.gate.clone();
    let closed = gate.write().unwrap();
    card.open();
    card.frames();
    card.request("engine.execute", json!({"command": "view.importThumbSize", "params": {"size": 200.0}}));
    card.frames();
    // the tiles in view load, and the reads of the others are held: whatever may be read at once is
    let started = card.reads();
    card.hold_out_of_view(&[]);
    drop(closed);
    card.frames();
    card.frames();
    let ahead: Vec<usize> = card.running.lock().unwrap().iter().copied().filter(|i| !started.contains(i)).collect();
    assert!(!ahead.is_empty() && ahead.len() <= workers / 2, "{ahead:?} at once, with {:?} drawn", card.drawn());
    card.held.lock().unwrap().clear();
    card.settle();
}

/// Files still being read for tiles scrolled away count as rows ahead: they take workers from the tiles in view too.
#[test]
fn import_thumbnails_scrolled_away_while_read_count_as_rows_ahead() {
    let workers = 4;
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, workers);
    let gate = card.gate.clone();
    let closed = gate.write().unwrap();
    card.open();
    card.wait(|card| card.running.lock().unwrap().len() >= workers);
    card.request("ui.hoverWidget", json!({"id": "import:0"}));
    card.scroll(-4000.0);
    // two of the files go on being read, the other workers load what is in view
    let started: Vec<usize> = card.running.lock().unwrap().iter().copied().collect();
    let (slow, done) = started.split_at(workers / 2);
    card.hold_out_of_view(done);
    drop(closed);
    card.frames();
    card.frames();
    let (running, drawn) = (card.running.lock().unwrap().clone(), card.drawn());
    assert!(started.iter().all(|file| !drawn.contains(file)), "{started:?} scrolled away: {drawn:?}");
    assert!(slow.iter().all(|file| running.contains(file)) && running.len() <= workers / 2, "{running:?} at once, with {drawn:?} drawn");
    card.held.lock().unwrap().clear();
    card.settle();
}

/// With no room for more pictures, the rows ahead take the place of tiles scrolled away, not of those in view.
#[test]
fn import_thumbnails_in_view_keep_their_pictures() {
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, 2);
    card.open();
    card.settle();
    card.request("ui.hoverWidget", json!({"id": "import:0"}));
    let read = card.reads().len();
    {
        let gate = card.gate.clone();
        let _closed = gate.write().unwrap();
        card.scroll(-8000.0);
    }
    card.settle();
    // room for what was read here, the tiles in view first; going up, the rows above are read ahead
    let far = card.reads().len() - read;
    let (entries, bytes) = card.h.app.renderer.import_pictures.mem_usage();
    card.h.app.renderer.import_kept_override = Some(bytes / entries * far);
    let read = card.reads().len();
    card.scroll(300.0);
    card.settle();
    let (drawn, more) = (card.drawn(), card.reads().len() - read);
    assert!(more > drawn.len() / 2, "rows are read ahead: {more} for {drawn:?}, room for {far}");
    let gone: Vec<_> = drawn.iter().filter(|i| !card.h.app.renderer.import_picture_kept(**i as u32)).collect();
    assert!(gone.is_empty(), "{gone:?} of {drawn:?} would be read again");
}

/// A file is read as background work when its tile is out of view as the read starts, wherever it was when it was
/// asked for.
#[test]
fn import_thumbnails_are_background_work_by_where_the_tile_is_now() {
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, 1);
    let gate = card.gate.clone();
    let closed = gate.write().unwrap();
    card.open_at_first();
    let below = card.last_row();
    card.request("ui.hoverWidget", json!({"id": "import:0"}));
    // (the first of that row is asked for already; the view moves to it)
    card.scroll(-400.0);
    let drawn = card.drawn();
    drop(closed);
    card.settle();
    let background = card.background.lock().unwrap().clone();
    assert!(below.iter().all(|i| drawn.contains(i) && !background.contains(i)), "{below:?} of {drawn:?}: {background:?}");
    assert!(background.iter().any(|i| i > drawn.last().unwrap()), "the rows ahead are background work: {background:?}");
}

/// A file read ahead that waits for memory goes on as soon as its tile comes into view, while other work still holds the
/// memory: no second job is asked for it.
#[test]
fn import_thumbnails_waiting_for_memory_load_once_in_view() {
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, 2);
    let memory = card.memory.clone();
    let busy = memory.acquire_urgent(100);
    card.open();
    let waiting = card.waits_for_memory();
    card.request("ui.hoverWidget", json!({"id": "import:0"}));
    card.scroll(-400.0);
    assert!(card.h.app.renderer.imports_in_view().contains(&(waiting as u32)));
    card.wait(|card| card.loaded(waiting));
    assert_eq!(card.reads().iter().filter(|file| **file == waiting).count(), 1);
    drop(busy);
    card.settle();
}

/// One that still waits for memory when its review is closed doesn't keep the next review's tile of that number waiting.
#[test]
fn import_thumbnails_of_a_closed_review_waiting_for_memory_hold_up_no_tile() {
    let mut card = Card::new(MediaKind::Raw, 1000, 1.0, 2);
    let memory = card.memory.clone();
    let busy = memory.acquire_urgent(100);
    card.open();
    let waiting = card.waits_for_memory();
    card.request("engine.execute", json!({"command": "view.back", "params": {}}));
    assert!(card.h.app.ui.dialog.is_none());
    card.frames();
    assert!(card.running.lock().unwrap().contains(&waiting) && !card.loaded(waiting), "it still waits");
    card.open();
    card.frames();
    card.request("ui.hoverWidget", json!({"id": "import:0"}));
    card.scroll(-400.0);
    assert!(card.h.app.renderer.imports_in_view().contains(&(waiting as u32)));
    card.wait(|card| card.loaded(waiting));
    drop(busy);
    card.settle();
}

/// Of the files asked for while in view and started just as the view moves away, only some become background work, which
/// can wait for memory: otherwise no worker might be left for the tiles in view.
#[test]
fn import_thumbnails_scrolled_away_as_they_start_leave_workers_free() {
    let (workers, most) = (4, 2);
    for running in 0..=most {
        let jobs = Arc::new(ImportJobs::default());
        jobs.show((0..workers).collect());
        let started: Vec<ImportJob> = (0..workers).map(|tile| jobs.list(tile)).collect();
        // (these started before the view moved)
        assert!(started.iter().take(running).all(|job| job.start_in_background(most).is_none()));
        jobs.show([100].into());
        let waiting: Vec<_> = started.iter().skip(running).filter_map(|job| job.start_in_background(most)).collect();
        assert_eq!(waiting.len() + running, most, "{running} of {workers} ran already");
        assert!(jobs.list(workers).start_in_background(most).is_none(), "no more start beside them");
        assert!(waiting.iter().all(|urgent| !urgent.load(Ordering::Relaxed)));
        jobs.show((0..workers).collect());
        assert!(waiting.iter().all(|urgent| urgent.load(Ordering::Relaxed)), "none waits for a tile in view");
        assert!(jobs.list(workers).start_in_background(most).is_some(), "those in view make room");
        jobs.show([100].into());
        assert!(jobs.list(workers).start_in_background(most).is_none(), "out of view again, they count again");
        drop(started);
        assert!(jobs.list(workers).start_in_background(most).is_some(), "those that ended make room");
    }
}

/// A file of a closed review is background work, though the next review has a tile of the same number in view.
#[test]
fn import_thumbnails_of_a_closed_review_are_background_work() {
    let jobs = Arc::new(ImportJobs::default());
    let old = jobs.list(0);
    jobs.close();
    jobs.show([0].into());
    let new = jobs.list(0);
    assert!(old.start_in_background(2).is_some() && new.start_in_background(2).is_none());
}

/// Filtering to candidate 90 prioritizes slot 90 at filtered position 0 and triggers no reads for hidden files;
/// filtering to zero shown files clears in-view tracking and retention without reading anything.
#[test]
fn import_thumbnails_filtered_grid_prioritizes_shown_slot_and_skips_hidden() {
    let mut card = Card::new(MediaKind::Raw, 100, 1.0, 1);
    card.candidates[90].locked = true;
    let gate = card.gate.clone();
    let closed = gate.write().unwrap();
    card.open_filtered(ReviewFilter { locked: Some(true), ..Default::default() });
    card.wait(|card| !card.reads().is_empty());
    assert_eq!(card.reads(), [90], "slot 90 is read first");
    assert_eq!(card.h.app.renderer.imports_in_view(), [90].into());
    drop(closed);
    card.settle();
    assert_eq!(card.reads(), [90], "hidden candidates get no reads");
    assert!(card.loaded(90));
    let kept: Vec<u32> = card.h.app.renderer.textures.keys().filter_map(|s| if let Slot::Import(i) = s { Some(*i) } else { None }).collect();
    assert_eq!(kept, [90]);

    card.h.app.renderer.import_kept_override = Some(0);
    if let Some(Dialog::Import { opts }) = &mut card.h.app.ui.dialog {
        opts.filter.types = vec!["DNG".into()];
    }
    card.settle();
    assert!(card.h.app.renderer.imports_in_view().is_empty());
    assert!(card.h.app.renderer.textures.keys().all(|slot| !matches!(slot, Slot::Import(_))));
    assert_eq!(card.reads(), [90], "an empty filter reads nothing");
}

/// With sparse filtered candidates, look-ahead ordering and retention map through `shown()`, never reading or retaining
/// hidden files.
#[test]
fn import_thumbnails_filtered_look_ahead_reads_and_retains_only_shown() {
    let mut card = Card::new(MediaKind::Raw, 400, 1.0, 1);
    let shown: Vec<usize> = [10, 50, 90, 95].into_iter().chain((100..400).step_by(10)).collect();
    for &i in &shown {
        card.candidates[i].locked = true;
    }
    card.h.app.ui.import_thumb_size = 320.0;
    card.open_filtered(ReviewFilter { locked: Some(true), ..Default::default() });
    card.settle();
    let drawn = card.drawn();
    let reads = card.reads();
    let in_view = card.h.app.renderer.imports_in_view();
    assert!(in_view.contains(&10) && in_view.iter().all(|i| shown.contains(&(*i as usize))), "only shown in view: {in_view:?}");
    assert!(reads.len() > drawn.len(), "look-ahead reads beyond drawn tiles: {reads:?} vs {drawn:?}");
    assert!(reads.len() < shown.len(), "far filtered tiles are not read: {reads:?}");
    assert_eq!(reads, &shown[..reads.len()], "reads follow filtered order: {reads:?}");

    card.h.app.renderer.import_kept_override = Some(0);
    card.request("ui.hoverWidget", json!({"id": "import:10"}));
    card.scroll(-20000.0);
    card.settle();
    let kept: BTreeSet<usize> =
        card.h.app.renderer.textures.keys().filter_map(|s| if let Slot::Import(i) = s { Some(*i as usize) } else { None }).collect();
    assert!(!kept.is_empty() && kept.iter().all(|i| shown.contains(i)), "only shown tiles retained: {kept:?}");
    assert!(!kept.contains(&10), "scrolled-away filtered tile was evicted: {kept:?}");
    assert!(kept.contains(shown.last().unwrap()), "bottom filtered tile is retained: {kept:?}");
    assert!(card.reads().iter().all(|i| shown.contains(i)), "hidden candidates still got no reads: {:?}", card.reads());
}
