//! Test-only fixtures: a small, real, file-backed photo library.
//!
//! The demo library generates 24 MP procedural scenes, which Nextest regenerates in every
//! process. The library/lifecycle tests only need an active detail photo whose file really
//! decodes, so by default this fixture writes 64×48 gradient PNGs and imports them as the only photos.

use std::path::PathBuf;

use lightcraft_catalog::{Op, Photo, Source};

use crate::{LightcraftApp, Services};

/// A temporary folder holding small PNGs; removes only its own folder when dropped.
///
/// Keep this guard alive until after the [`Headless`](crate::headless::Headless) built from
/// [`SyntheticLibrary::app`] is dropped: the renderer reads the photo file from disk.
pub(crate) struct SyntheticLibrary {
    dir: PathBuf,
    photos: Vec<PathBuf>,
    size: [usize; 2],
}

impl SyntheticLibrary {
    /// A fresh folder for `tag`, with a deterministic 64×48 gradient `a.png`.
    pub(crate) fn new(tag: &str) -> SyntheticLibrary {
        SyntheticLibrary::with_photos(tag, 1)
    }

    /// A fresh folder for `tag`, with `n` distinct 64×48 gradient PNGs (`a.png`, `b.png`, …).
    pub(crate) fn with_photos(tag: &str, n: usize) -> SyntheticLibrary {
        Self::with_dimensions(tag, n, [64, 48])
    }

    /// A file-backed gradient large enough for tests that exercise very narrow crops.
    pub(crate) fn with_dimensions(tag: &str, n: usize, size: [usize; 2]) -> SyntheticLibrary {
        assert!((1..=26).contains(&n), "fixture photo names use a through z");
        let dir = std::env::temp_dir().join(format!("lc-ui-fixture-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut photos = Vec::new();
        for i in 0..n {
            let name = format!("{}.png", char::from(b'a' + i as u8));
            let path = dir.join(name);
            write_png(&path, size, |x, y| [((x * 3 + i * 17) % 256) as u8, ((y * 4 + i * 9) % 256) as u8, ((x + y + i) % 256) as u8, 255]);
            photos.push(path);
        }
        SyntheticLibrary { dir, photos, size }
    }

    /// The fixture's photo files, in name order.
    pub(crate) fn paths(&self) -> &[PathBuf] {
        &self.photos
    }

    /// A fresh folder for `tag` whose one photo, `a.png` (64×48), has `pixel(x, y)` at `(x, y)`.
    pub(crate) fn with_image(tag: &str, pixel: impl Fn(usize, usize) -> [u8; 4]) -> SyntheticLibrary {
        let lib = SyntheticLibrary::new(tag);
        write_png(&lib.photos[0], lib.size, pixel);
        lib
    }

    /// A session whose library holds only the fixture photos, the first active and selected, with
    /// the file system loaders installed so Detail really decodes the PNGs.
    pub(crate) fn app(&self) -> LightcraftApp {
        let mut session = lightcraft_engine::Session::new().with_fs();
        let mut ids = Vec::new();
        for (i, path) in self.photos.iter().enumerate() {
            let id = session.catalog.alloc_photo_id();
            // distinct capture times keep the default (newest first) view order deterministic
            let captured = format!("2026-01-01T10:{:02}:00", i % 60);
            let mut photo = Photo::new(
                id,
                Source::File { path: path.to_string_lossy().into_owned() },
                path.file_name().map_or("photo.png", |n| n.to_str().unwrap_or("photo.png")),
                "PNG",
                self.size[0] as u32,
                self.size[1] as u32,
                &captured,
            );
            photo.captured = Some(captured);
            session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            ids.push(id);
        }
        if let Some(first) = ids.first() {
            session.selection = lightcraft_engine::Selection::single(*first);
        }
        LightcraftApp::new(session, Services { png: None, ..Default::default() })
    }

    /// The app of a library on disk (`lib` in the fixture's folder) with the fixture photos
    /// imported: for what only a library on disk does (previews built into its cache, preferences
    /// saved with it). Stop what it started in the background before the fixture is dropped.
    pub(crate) fn on_disk_app(&self) -> LightcraftApp {
        let mut session = lightcraft_engine::Session::new().with_fs();
        session.open_library(self.dir.join("lib"), false).unwrap();
        let paths: Vec<String> = self.photos.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        session.execute("library.import", &serde_json::json!({"paths": paths})).unwrap();
        LightcraftApp::new(session, Services { png: None, ..Default::default() })
    }
}

impl Drop for SyntheticLibrary {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Write a `size` PNG (the size [`SyntheticLibrary::app`] records) with `pixel(x, y)` at `(x, y)`.
fn write_png(path: &std::path::Path, [w, h]: [usize; 2], pixel: impl Fn(usize, usize) -> [u8; 4]) {
    let data: Vec<[u8; 4]> = (0..w * h).map(|p| pixel(p % w, p / w)).collect();
    let img = lightcraft_raster::Rgba8 { width: w, height: h, data };
    let png = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::write(path, png).unwrap();
}

/// The lock on the library at `dir`, held by another process (a child running
/// [`lock_holder_child`] as `program`) until this is dropped. A lock this process held itself would
/// be refused as this process's own (issue #2683).
pub(crate) struct LockInAnotherProcess(std::process::Child);

pub(crate) fn lock_as_another_process(dir: &std::path::Path, program: &str) -> LockInAnotherProcess {
    let locked = dir.join("child-locked");
    let _ = std::fs::remove_file(&locked);
    let exe = std::env::current_exe().unwrap();
    let child = std::process::Command::new(exe)
        .args(["--exact", "tests::fixtures::lock_holder_child", "--ignored", "--test-threads=1"])
        .env("LC_LOCK_CHILD_DIR", dir)
        .env("LC_LOCK_CHILD_PROGRAM", program)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut holder = LockInAnotherProcess(child);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !locked.exists() {
        assert!(holder.0.try_wait().unwrap().is_none(), "child exited before locking");
        assert!(std::time::Instant::now() < deadline, "child never locked");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = std::fs::remove_file(&locked);
    holder
}

impl Drop for LockInAnotherProcess {
    /// The child is killed, and its lock is gone once this returns.
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Run by [`lock_as_another_process`] in a child process: take the lock, say so, and wait to be killed.
#[test]
#[ignore = "helper process for lock_as_another_process"]
fn lock_holder_child() {
    let (Some(dir), Some(program)) = (std::env::var_os("LC_LOCK_CHILD_DIR"), std::env::var("LC_LOCK_CHILD_PROGRAM").ok()) else { return };
    let dir = std::path::Path::new(&dir);
    let _l = lightcraft_catalog::LibraryLock::acquire(dir, &program).unwrap();
    std::fs::write(dir.join("child-locked"), b"").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(120));
}
