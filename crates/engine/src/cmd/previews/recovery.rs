//! Keep verified original readings across a crash between proxy publication and catalog sync.
//! The library owns these records. No facts from a possibly stale or shared proxy are replayed.

use super::{Session, SmartWhite, SmartWhites};
use lightcraft_catalog::{OpenedFolder, safe_file};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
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
            None => {
                // Never append through a pre-existing directory entry.
                let mut file = OpenOptions::new().write(true).create_new(true).open(self.folder.path().join(NAME))?;
                file.write_all(MAGIC)?;
                safe_file::sync_file(&file)?;
                safe_file::sync_dir(self.folder.path());
                writer.insert(file)
            }
        };
        let mut bytes = Vec::new();
        for update in updates {
            serde_json::to_writer(&mut bytes, update)?;
            bytes.push(b'\n');
        }
        if file.metadata()?.len().saturating_add(bytes.len() as u64) > LIMIT {
            return Err(io::Error::other("Smart Preview recovery file is full. Reopen the library and retry."));
        }
        if let Err(e) = file.write_all(&bytes).and_then(|()| safe_file::sync_file(file)) {
            // Don't append a later batch to a possibly torn line.
            *writer = None;
            return Err(e);
        }
        Ok(())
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
        // A crash while the file was being created leaves part of the header and no records. Remove it like an
        // empty file: `remember` cannot create a new one beside it.
        let records = if MAGIC.starts_with(&bytes) {
            &[]
        } else {
            bytes.strip_prefix(MAGIC).ok_or_else(|| io::Error::other("Unrecognized Smart Preview recovery file"))?
        };
        // A torn last line precedes publication and can be ignored.
        for line in records.split_inclusive(|b| *b == b'\n').filter(|line| line.ends_with(b"\n")) {
            let update: SmartWhite = serde_json::from_slice(line).map_err(io::Error::other)?;
            self.apply_smart_white(update).map_err(io::Error::other)?;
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
