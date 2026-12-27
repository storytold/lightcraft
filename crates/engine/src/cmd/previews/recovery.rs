//! Keep verified original readings across a crash between proxy publication and catalog sync.
//! The library owns these records. No facts from a possibly stale or shared proxy are replayed.

use super::{Session, SmartWhite, SmartWhites};
use lightcraft_catalog::{OpenedFolder, safe_file};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

const NAME: &str = "smart-whites.pending";
const MAGIC: &[u8] = b"LightCraft Smart Whites 1\n";
const LIMIT: u64 = 64 << 20;

pub(super) struct Recovery {
    folder: OpenedFolder,
    writer: Mutex<Option<File>>,
}

impl Recovery {
    pub(super) fn remember(&self, updates: &[SmartWhite]) -> io::Result<()> {
        self.folder.check()?;
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let file = match writer.as_mut() {
            Some(file) => file,
            None => writer.insert(self.open()?),
        };
        let mut bytes = Vec::new();
        for update in updates {
            serde_json::to_writer(&mut bytes, update)?;
            bytes.push(b'\n');
        }
        let before = file.metadata()?.len();
        if before.saturating_add(bytes.len() as u64) > LIMIT {
            return Err(io::Error::other("Smart Preview recovery file is full. Reopen the library and retry."));
        }
        if let Err(e) = file.write_all(&bytes).and_then(|()| safe_file::sync_file(file)) {
            // Don't append a later batch to a possibly torn line: cut the file back to what it held. If that fails
            // too, the next batch starts on a line of its own (see `reopen`).
            let restored = file.set_len(before).and_then(|()| file.seek(SeekFrom::Start(before)));
            if restored.is_err() {
                *writer = None;
            }
            return Err(e);
        }
        Ok(())
    }

    /// The file to append to: a new one, or the previous session's (or a failed batch's) when it is still there.
    fn open(&self) -> io::Result<File> {
        let path = self.folder.path().join(NAME);
        // Never append through a pre-existing directory entry.
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Self::reopen(&path),
            Err(e) => return Err(e),
        };
        if let Err(e) = file.write_all(MAGIC).and_then(|()| safe_file::sync_file(&file)) {
            // A header that was not written whole would be refused at every open.
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        safe_file::sync_dir(self.folder.path());
        Ok(file)
    }

    /// Go on with a file left on disk, so one failure does not block every later reading. Its records are replayed
    /// at the next open, and a catalog already past them ignores them.
    fn reopen(path: &Path) -> io::Result<File> {
        let unusable = || io::Error::other("Unrecognized Smart Preview recovery file");
        let mut file = safe_file::open_regular(path, OpenOptions::new().read(true).write(true))?.ok_or_else(unusable)?;
        let mut head = vec![0; MAGIC.len()];
        file.read_exact(&mut head).map_err(|_| unusable())?;
        if head != MAGIC {
            return Err(unusable());
        }
        let end = file.seek(SeekFrom::End(0))?;
        if end > MAGIC.len() as u64 {
            let mut last = [0];
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
            if last != *b"\n" {
                // a torn last line: end it, so recovery skips it alone
                file.write_all(b"\n")?;
            }
        }
        Ok(file)
    }
}

impl SmartWhites {
    pub(crate) fn for_library(folder: Option<OpenedFolder>) -> Self {
        let recovery = folder.map(|folder| Arc::new(Recovery { folder, writer: Mutex::default() }));
        Self(Arc::new(super::SmartWhiteQueue { recovery, ..Default::default() }))
    }
}

impl Session {
    /// Run after profiles are loaded and before launching the first refresh. Only discard
    /// the previous session's records once their catalog changes are durable.
    pub(crate) fn recover_smart_whites(&mut self) -> io::Result<()> {
        let Some(recovery) = self.smart_whites.0.recovery.clone() else { return Ok(()) };
        let folder = &recovery.folder;
        let path = folder.path().join(NAME);
        folder.check()?;
        let Some(file) = safe_file::open_regular(&path, OpenOptions::new().read(true))? else { return Ok(()) };
        let bytes = safe_file::read_capped(file, LIMIT)?;
        // A crash while the file was being created leaves part of the header and no records: it counts as empty.
        let records: &[u8] = if MAGIC.starts_with(&bytes) {
            &[]
        } else if let Some(records) = bytes.strip_prefix(MAGIC) {
            records
        } else {
            // Another program's file, or a newer format: it would be refused at every open and `remember` could not
            // append to it. Keep it for inspection, out of the way.
            let aside = folder.path().join(format!("{NAME}.unrecognized"));
            std::fs::rename(&path, &aside)?;
            log::warn!("library: unrecognized Smart Preview recovery file moved to {}", aside.display());
            return Ok(());
        };
        // A torn last line precedes publication and can be ignored; so is a complete line that does not parse
        // (a batch cut short before a later one, or damage), which must not block every later open.
        for line in records.split_inclusive(|b| *b == b'\n').filter(|line| line.ends_with(b"\n")) {
            match serde_json::from_slice::<SmartWhite>(line) {
                Ok(update) => self.apply_smart_white(update).map_err(io::Error::other)?,
                Err(e) => log::warn!("library: skipped an unreadable Smart Preview recovery record: {e}"),
            }
        }
        self.persist().map_err(io::Error::other)?;
        self.flush_log().map_err(io::Error::other)?;
        folder.check()?;
        std::fs::remove_file(path)?;
        Ok(())
    }
}

#[test]
fn reopening_offline_recovers_the_original_reading_before_the_next_refresh() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};

    let dir = crate::tests::TestDir::new("smart-white-crash");
    let mut s = Session::new();
    s.open_library(&*dir, false).unwrap();
    let path = dir.join("original.arw").to_string_lossy().into_owned();
    std::fs::write(&path, b"original camera data").unwrap();
    let mut photo = Photo::new(PhotoId(1), Source::File { path: path.clone() }, "original.arw", "ARW", 32, 24, "");
    photo.kind = MediaKind::Raw;
    photo.content_hash = crate::cmd::missing::file_hash(&path);
    photo.source_relative_wb = Some(false);
    photo.as_shot_wb = Some((6500.0, 0.0));
    let mut copy = photo.clone();
    copy.id = PhotoId(2);
    copy.copy_of = Some(photo.id);
    for p in [photo, copy] {
        s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    s.persist().unwrap();
    s.flush_log().unwrap();
    s.media.file_loader = Some(Arc::new(|_, _, _| {
        let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 3.0, ..Default::default() };
        Ok((lightcraft_raster::Rgb32f::new(32, 24), info))
    }));
    let result = super::smart(&mut s, &serde_json::json!({"ids": [1, 2]})).unwrap();
    assert_eq!(result["built"], 2, "{result}");
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().as_shot_wb, Some((6500.0, 0.0)));
    drop(s); // no frame, persist or close after the worker's write
    std::fs::remove_file(path).unwrap();
    let pending = dir.join(NAME);
    OpenOptions::new().append(true).open(&pending).unwrap().write_all(b"{").unwrap();
    for _ in 0..2 {
        let mut reopened = Session::new();
        reopened.open_library(&*dir, false).unwrap();
        for id in [PhotoId(1), PhotoId(2)] {
            assert_eq!(reopened.catalog.photo(id).unwrap().as_shot_wb, Some((5100.0, 3.0)));
        }
        assert!(!pending.exists(), "the second reopen has only the catalog journal");
    }
}

#[test]
fn a_recovery_file_cut_short_in_its_header_does_not_block_later_readings() {
    let dir = crate::tests::TestDir::new("smart-white-torn-header");
    let mut s = Session::new();
    s.open_library(&*dir, false).unwrap();
    drop(s);
    let pending = dir.join(NAME);
    for kept in [0, MAGIC.len() / 2] {
        std::fs::write(&pending, &MAGIC[..kept]).unwrap();
        let mut reopened = Session::new();
        reopened.open_library(&*dir, false).unwrap();
        assert!(!pending.exists());
        reopened.smart_whites.0.recovery.as_ref().unwrap().remember(&[]).unwrap();
        drop(reopened);
    }
}

/// A Smart Preview build over a library whose recovery file can't take the reading, with the photo's original.
#[cfg(test)]
fn build_one_with_pending(dir: &crate::tests::TestDir, tamper: impl FnOnce(&Path)) -> (Session, serde_json::Value) {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};

    let mut s = Session::new();
    s.open_library(&**dir, false).unwrap();
    let path = dir.join("original.arw").to_string_lossy().into_owned();
    std::fs::write(&path, b"original camera data").unwrap();
    let mut photo = Photo::new(PhotoId(1), Source::File { path: path.clone() }, "original.arw", "ARW", 32, 24, "");
    photo.kind = MediaKind::Raw;
    photo.content_hash = crate::cmd::missing::file_hash(&path);
    photo.source_relative_wb = Some(false);
    photo.as_shot_wb = Some((6500.0, 0.0));
    s.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.persist().unwrap();
    s.flush_log().unwrap();
    s.media.file_loader = Some(Arc::new(|_, _, _| {
        let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 3.0, ..Default::default() };
        Ok((lightcraft_raster::Rgb32f::new(32, 24), info))
    }));
    tamper(&dir.join(NAME));
    let result = super::smart(&mut s, &serde_json::json!({"ids": [1]})).unwrap();
    (s, result)
}

#[test]
fn a_recovery_file_that_cannot_take_a_reading_does_not_stop_the_proxy() {
    use lightcraft_catalog::PhotoId;

    type Tamper = fn(&Path);
    let cases: [(&str, Tamper); 4] = [
        ("unknown header", |p| std::fs::write(p, b"not a recovery file\n").unwrap()),
        ("header cut short", |p| std::fs::write(p, &MAGIC[..MAGIC.len() / 2]).unwrap()),
        ("a directory in its place", |p| std::fs::create_dir(p).unwrap()),
        ("a leftover with a torn line", |p| {
            let mut bytes = MAGIC.to_vec();
            bytes.extend_from_slice(b"{\"id\":");
            std::fs::write(p, bytes).unwrap();
        }),
    ];
    for (case, tamper) in cases {
        let dir = crate::tests::TestDir::new("smart-white-blocked");
        let (mut s, result) = build_one_with_pending(&dir, tamper);
        assert_eq!(result["built"], 1, "{case}: {result}");
        assert!(result["failed"].as_array().is_none_or(Vec::is_empty), "{case}: {result}");
        assert_eq!(crate::smart::stats(s.media.smart_dir.as_ref().unwrap()).0, 1, "{case}: the proxy is written");
        s.apply_smart_whites();
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().as_shot_wb, Some((5100.0, 3.0)), "{case}: the reading is still queued");
    }
}

#[test]
fn a_failed_batch_leaves_a_recovery_file_the_next_one_can_use() {
    let dir = crate::tests::TestDir::new("smart-white-retry");
    let mut s = Session::new();
    s.open_library(&*dir, false).unwrap();
    let recovery = s.smart_whites.0.recovery.clone().unwrap();
    let update = |id| SmartWhite { id: lightcraft_catalog::PhotoId(id), version: 1, proxy: "p".into(), previous: None, read: (5000.0, 1.0) };
    recovery.remember(&[update(1)]).unwrap();
    // a writer lost after a batch that was cut short
    *recovery.writer.lock().unwrap() = None;
    let pending = dir.join(NAME);
    OpenOptions::new().append(true).open(&pending).unwrap().write_all(b"{\"id\":").unwrap();
    recovery.remember(&[update(2)]).unwrap();
    let text = std::fs::read_to_string(&pending).unwrap();
    let parsed = text.lines().skip(1).filter(|line| serde_json::from_str::<SmartWhite>(line).is_ok()).count();
    assert_eq!(parsed, 2, "both batches are whole lines: {text:?}");
    // a file that is not ours is moved aside, not left to block the next batch
    drop(recovery);
    drop(s);
    std::fs::write(&pending, b"garbage\n").unwrap();
    let mut reopened = Session::new();
    reopened.open_library(&*dir, false).unwrap();
    assert!(!pending.exists());
    assert!(dir.join(format!("{NAME}.unrecognized")).exists());
    reopened.smart_whites.0.recovery.as_ref().unwrap().remember(&[update(3)]).unwrap();
    assert!(pending.exists());
}

/// Asking whether the catalog can be saved takes in a reading that has just been finished. When the answer is no, the
/// reading still waits to be saved, and is saved once it can be (review of #6905).
#[test]
fn a_reading_survives_the_question_whether_the_catalog_saves() {
    use lightcraft_catalog::{Op, PhotoId, fault};
    use std::time::Duration;

    let dir = crate::tests::TestDir::new("smart-white-check");
    let (mut s, result) = build_one_with_pending(&dir, |_| {});
    assert_eq!(result["built"], 1, "{result}");
    fault::install(&dir, Arc::new(|_| Err(io::Error::other("the drive is gone (test)"))));
    // (the log's thread finds that out from an edit before the reading)
    let readings = std::mem::take(&mut *s.smart_whites.0.updates.lock().unwrap());
    s.execute("photo.rate", &serde_json::json!({"ids": [1], "rating": 4})).unwrap();
    let t0 = std::time::Instant::now();
    while s.unsaved().is_none() {
        assert!(t0.elapsed() < Duration::from_secs(20), "the edit can't be saved");
        std::thread::sleep(Duration::from_millis(5));
        s.refresh_unsaved();
    }
    *s.smart_whites.0.updates.lock().unwrap() = readings;
    assert!(s.check_catalog_saves().is_err());
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().as_shot_wb, Some((5100.0, 3.0)));
    assert!(matches!(s.pending_log.as_slice(), [Op::SetAsShotWb { .. }]), "{:?}", s.pending_log);
    fault::remove(&dir);
    s.flush_log().unwrap();
    assert!(s.check_catalog_saves().unwrap().is_some());
    s.flush_log().unwrap();
    // (the log alone says so: the recovery file has nothing left to add)
    let _ = std::fs::remove_file(dir.join(NAME));
    drop(s);
    let mut reopened = Session::new();
    reopened.open_library(&*dir, false).unwrap();
    let photo = reopened.catalog.photo(PhotoId(1)).unwrap();
    assert_eq!((photo.as_shot_wb, photo.rating), (Some((5100.0, 3.0)), 4));
}
