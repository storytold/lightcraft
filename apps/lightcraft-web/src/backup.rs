//! Library backups for the browser build: a plain zip (entries stored, not compressed — photos
//! don't shrink) of the library files and every stored original, built one entry at a time so
//! only one file is in wasm memory at once, and read back the same way for a restore.
//!
//! Layout of a backup:
//! - `library/catalog.snap`, `library/catalog.log`, `library/presets.json`, … (see
//!   [`crate::files::LIBRARY_FILES`]);
//! - `originals/<content hash>/<file name>`: each imported photo's original bytes, under its own
//!   name so an unzipped backup is browsable;
//! - `README.txt`.
//!
//! Restoring never deletes anything: the library files go to a new library folder in browser
//! storage, originals that aren't stored yet are added (they're named by content, so existing
//! ones are identical; a restored one must match its content hash, see [`verify_original`]),
//! and only then does a small pointer file ([`ACTIVE_LIBRARY`]) switch to the restored library.
//! The library that was there before stays in storage.
//!
//! No zip64: a backup holds at most [`MAX_BYTES`] and 65 535 entries.

/// Storage key of the file naming the library folder in use (absent: `library`).
pub const ACTIVE_LIBRARY: &str = "active-library";

/// The default library folder.
pub const DEFAULT_LIBRARY_DIR: &str = "library";

/// Largest backup (offsets are 32-bit without zip64).
pub const MAX_BYTES: u64 = 0xFFFF_FFFF - (64 << 20);

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const END_SIG: u32 = 0x0605_4b50;
/// General-purpose flag bit 11: names are UTF-8.
const UTF8: u16 = 0x0800;
/// 1980-01-01 00:00 in MS-DOS format (date, time).
const DOS_DATE: u16 = (1 << 5) | 1;

/// The readme inside every backup.
pub const README: &str = "LightCraft library backup (browser version)\n\n\
library/      the catalog (catalog.snap + catalog.log), presets, view state and preferences\n\
originals/    available imported photos, as originals/<content hash>/<file name>\n\n\
Restore it in LightCraft for the web with File > Restore Library from Backup...\n\
The photos in originals/ are the untouched files you imported; edits live in the catalog.\n";

/// A completed backup can preserve edits even when some source photos are unavailable.
#[derive(serde::Serialize)]
pub struct BackupReport {
    pub originals: usize,
    pub bytes: f64,
    pub missing: Vec<String>,
    /// Non-fatal failures that leave the backup's source-photo coverage uncertain.
    pub warnings: Vec<String>,
}

/// Both File backup and graphics recovery must refuse stale small files, even when only the
/// view save failed (that failure does not appear in `Session::unsaved`).
pub fn prepare_library(
    session: &mut lightcraft_engine::Session,
    ui: &lightcraft_ui_egui::UiState,
    files: &crate::files::Files,
) -> Result<crate::files::Files, String> {
    use lightcraft_ui_egui::i18n::tr;
    session.end_interaction().map_err(|e| {
        tr("Backup not started: the current edit could not be saved ({error}). Keep this page open and retry once saving succeeds.")
            .replace("{error}", &e.to_string())
    })?;
    // A previous failed edit remains queued even after storage starts working again. Recovery
    // does not run the ordinary logic pump, so this entry point must retry that save itself.
    session.persist().map_err(|e| {
        tr("Backup not started: library changes could not be saved ({error}). Keep this page open and retry once saving succeeds.")
            .replace("{error}", &e.to_string())
    })?;
    session.save_view();
    if let Some(why) = unsaved_refusal(session.unsaved()) {
        return Err(why);
    }
    if let Some(error) = files.error() {
        return Err(tr(
            "Backup not started: browser storage is failing ({error}), so the backup may miss recent changes. Free up storage space and retry once saving succeeds.",
        ).replace("{error}", &error));
    }
    capture_library(session, ui, files)
}

/// Report delivery, known omissions and uncertain coverage without claiming the user saved the ZIP.
pub fn backup_outcome(result: &Result<BackupReport, String>, hosted: bool) -> String {
    use lightcraft_ui_egui::i18n::tr;
    let report = match result {
        Ok(report) => report,
        Err(error) => return tr("Backup failed. Keep this page open; do not reload until your work is protected. {error}").replace("{error}", error),
    };
    let mut outcome = tr(if hosted {
        "Library backup handed to the host page. Confirm the host saved the ZIP before reloading."
    } else {
        "Library backup download started. Confirm the ZIP is saved before reloading."
    })
    .to_string();
    for warning in &report.warnings {
        outcome.push('\n');
        outcome.push_str(warning);
    }
    if !report.missing.is_empty() {
        outcome.push('\n');
        outcome.push_str(tr("Backup excludes unavailable originals. Keep these source photos separately:"));
        outcome.push('\n');
        outcome.push_str(&report.missing.join("\n"));
    }
    outcome
}

/// Freeze a restorable catalog and small files without writing to the failing browser store.
/// The catalog itself includes pending operations and the current interactive edit.
pub fn capture_library(
    session: &lightcraft_engine::Session,
    ui: &lightcraft_ui_egui::UiState,
    files: &crate::files::Files,
) -> Result<crate::files::Files, String> {
    use lightcraft_engine::catalog::{
        Journal,
        journal::{LOG, SNAPSHOT},
    };
    let captured = crate::files::Files::default();
    for name in crate::files::LIBRARY_FILES {
        if !matches!(name, LOG | SNAPSHOT)
            && let Some(data) = files.get(name)
        {
            captured.preload(name, data);
        }
    }
    let (mut journal, _, _) = Journal::open(Box::new(captured.store())).map_err(|e| e.to_string())?;
    journal.snapshot(&session.catalog).map_err(|e| e.to_string())?;
    captured.preload("ui.json", serde_json::to_vec_pretty(ui).map_err(|e| e.to_string())?);
    Ok(captured)
}

/// Is `name` a safe library folder name (`library` or `library-<letters, digits, ->`)?
pub fn valid_library_dir(name: &str) -> bool {
    name == DEFAULT_LIBRARY_DIR
        || name.strip_prefix("library-").is_some_and(|s| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

/// Is `h` a plausible content hash (used as a storage key segment)?
pub fn valid_hash(h: &str) -> bool {
    !h.is_empty() && h.len() <= 128 && h.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Why a backup can't start yet, given [`lightcraft_engine::Session::unsaved`]: changes applied in
/// the app but not yet written to browser storage (a save failed). The zip copies the stored
/// library files, so it would report success while missing them; `None` when everything is saved.
pub fn unsaved_refusal(unsaved: Option<(usize, &str)>) -> Option<String> {
    let (ops, why) = unsaved?;
    let source = if ops == 1 {
        "Backup not started: {count} change could not be saved to browser storage yet ({error}), so the backup may miss recent changes. Free up storage space and retry once saving succeeds."
    } else {
        "Backup not started: {count} changes could not be saved to browser storage yet ({error}), so the backup may miss recent changes. Free up storage space and retry once saving succeeds."
    };
    Some(lightcraft_ui_egui::i18n::tr(source).replace("{count}", &ops.to_string()).replace("{error}", why))
}

/// Zip entry name for an original.
pub fn original_entry(hash: &str, file_name: &str) -> String {
    let name: String = file_name.chars().map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c }).collect();
    let name = if name.is_empty() || name == "." || name == ".." { "original".to_string() } else { name };
    format!("originals/{hash}/{name}")
}

/// Where a backup entry goes when restoring into library folder `dir`: `Some(storage key)`, or
/// `None` to skip it (README, thumbnails, anything unknown or unsafe).
pub fn restore_key(entry: &str, dir: &str) -> Option<String> {
    if let Some(name) = entry.strip_prefix("library/") {
        return crate::files::LIBRARY_FILES.contains(&name).then(|| format!("{dir}/{name}"));
    }
    let rest = entry.strip_prefix("originals/")?;
    let (hash, _) = rest.split_once('/').unwrap_or((rest, ""));
    valid_hash(hash).then(|| format!("originals/{hash}"))
}

fn u16le(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn u32le(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

struct Central {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

/// Writes a stored (uncompressed) zip piece by piece: [`ZipWriter::entry`] returns the local
/// header to emit before the entry's bytes, [`ZipWriter::finish`] the central directory.
#[derive(Default)]
pub struct ZipWriter {
    entries: Vec<Central>,
    offset: u64,
}

impl ZipWriter {
    /// The local header for `name` holding `data` (emit it, then `data`).
    pub fn entry(&mut self, name: &str, data: &[u8]) -> Result<Vec<u8>, String> {
        let size = u32::try_from(data.len()).map_err(|_| format!("{name}: larger than 4 GB"))?;
        let name_len = u16::try_from(name.len()).map_err(|_| format!("{name}: name too long"))?;
        if self.entries.len() >= usize::from(u16::MAX) {
            return Err("too many files for one backup".into());
        }
        let header_len = 30 + u64::from(name_len);
        if self.offset + header_len + u64::from(size) > MAX_BYTES {
            return Err("the library is too large for one backup file (4 GB)".into());
        }
        let offset = u32::try_from(self.offset).map_err(|_| "backup too large".to_string())?;
        let crc = crc32fast::hash(data);
        let mut h = Vec::with_capacity(header_len as usize);
        u32le(&mut h, LOCAL_SIG);
        u16le(&mut h, 20); // version needed
        u16le(&mut h, UTF8);
        u16le(&mut h, 0); // stored
        u16le(&mut h, 0); // time
        u16le(&mut h, DOS_DATE);
        u32le(&mut h, crc);
        u32le(&mut h, size);
        u32le(&mut h, size);
        u16le(&mut h, name_len);
        u16le(&mut h, 0); // extra
        h.extend_from_slice(name.as_bytes());
        self.offset += header_len + u64::from(size);
        self.entries.push(Central { name: name.to_string(), crc, size, offset });
        Ok(h)
    }

    /// The central directory and end record (emit last).
    pub fn finish(self) -> Result<Vec<u8>, String> {
        let mut cd = Vec::new();
        for e in &self.entries {
            u32le(&mut cd, CENTRAL_SIG);
            u16le(&mut cd, 20); // made by
            u16le(&mut cd, 20); // needed
            u16le(&mut cd, UTF8);
            u16le(&mut cd, 0);
            u16le(&mut cd, 0);
            u16le(&mut cd, DOS_DATE);
            u32le(&mut cd, e.crc);
            u32le(&mut cd, e.size);
            u32le(&mut cd, e.size);
            u16le(&mut cd, e.name.len() as u16);
            u16le(&mut cd, 0); // extra
            u16le(&mut cd, 0); // comment
            u16le(&mut cd, 0); // disk
            u16le(&mut cd, 0); // internal attrs
            u32le(&mut cd, 0); // external attrs
            u32le(&mut cd, e.offset);
            cd.extend_from_slice(e.name.as_bytes());
        }
        let cd_offset = u32::try_from(self.offset).map_err(|_| "backup too large".to_string())?;
        let cd_size = u32::try_from(cd.len()).map_err(|_| "backup too large".to_string())?;
        let n = self.entries.len() as u16;
        let mut out = cd;
        u32le(&mut out, END_SIG);
        u16le(&mut out, 0);
        u16le(&mut out, 0);
        u16le(&mut out, n);
        u16le(&mut out, n);
        u32le(&mut out, cd_size);
        u32le(&mut out, cd_offset);
        u16le(&mut out, 0); // comment
        Ok(out)
    }
}

/// One entry of a zip's central directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub crc: u32,
    pub size: u64,
    /// Offset of the entry's local header.
    pub header: u64,
    /// 0 = stored (the only method a restore reads).
    pub method: u16,
}

fn rd16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn rd32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// How many bytes from the end of a zip to read to find its end record.
pub fn tail_len(file_len: u64) -> u64 {
    file_len.min(22 + 65_535)
}

/// The central directory's (offset, size) from the last [`tail_len`] bytes of a zip.
pub fn find_central(tail: &[u8]) -> Result<(u64, u64), String> {
    let at = (0..tail.len().saturating_sub(21)).rev().find(|&i| rd32(tail, i) == Some(END_SIG)).ok_or("not a zip file (no end record)")?;
    let size = rd32(tail, at + 12).ok_or("truncated zip")?;
    let offset = rd32(tail, at + 16).ok_or("truncated zip")?;
    if size == u32::MAX || offset == u32::MAX {
        return Err("zip64 backups are not supported".into());
    }
    Ok((u64::from(offset), u64::from(size)))
}

/// Parse a central directory.
pub fn parse_central(cd: &[u8]) -> Result<Vec<ZipEntry>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 46 <= cd.len() {
        if rd32(cd, i) != Some(CENTRAL_SIG) {
            return Err("damaged zip directory".into());
        }
        let bad = || "damaged zip directory".to_string();
        let method = rd16(cd, i + 10).ok_or_else(bad)?;
        let crc = rd32(cd, i + 16).ok_or_else(bad)?;
        let size = rd32(cd, i + 24).ok_or_else(bad)?;
        let n = usize::from(rd16(cd, i + 28).ok_or_else(bad)?);
        let extra = usize::from(rd16(cd, i + 30).ok_or_else(bad)?);
        let comment = usize::from(rd16(cd, i + 32).ok_or_else(bad)?);
        let header = rd32(cd, i + 42).ok_or_else(bad)?;
        let name = cd.get(i + 46..i + 46 + n).ok_or_else(bad)?;
        out.push(ZipEntry { name: String::from_utf8_lossy(name).into_owned(), crc, size: u64::from(size), header: u64::from(header), method });
        i += 46 + n + extra + comment;
    }
    Ok(out)
}

/// What a restore writes, each storage key once, checked against the whole directory before any
/// payload is read: a backup names a file once, so a directory naming the same destination again
/// is damaged or altered, and its entries' bytes can't add up to more than the file holds (a
/// directory can point many entries at one stored range and have each read, checked and written).
pub fn restore_plan<'a>(entries: &'a [ZipEntry], dir: &str, file_len: u64) -> Result<Vec<(String, &'a ZipEntry)>, String> {
    let mut seen = std::collections::HashSet::new();
    let mut plan = Vec::new();
    let mut bytes = 0u64;
    for e in entries {
        let Some(key) = restore_key(&e.name, dir) else { continue };
        if !seen.insert(key.clone()) {
            return Err(format!("{}: listed twice (damaged or altered backup)", e.name));
        }
        bytes = bytes.checked_add(e.size).filter(|&b| b <= file_len).ok_or_else(|| format!("{}: entries larger than the backup itself", e.name))?;
        plan.push((key, e));
    }
    Ok(plan)
}

/// Offset of an entry's data from its local header's first 30 bytes.
pub fn data_offset(entry: &ZipEntry, local: &[u8]) -> Result<u64, String> {
    if rd32(local, 0) != Some(LOCAL_SIG) {
        return Err(format!("{}: damaged entry", entry.name));
    }
    let n = rd16(local, 26).ok_or("truncated entry")?;
    let extra = rd16(local, 28).ok_or("truncated entry")?;
    Ok(entry.header + 30 + u64::from(n) + u64::from(extra))
}

/// Check an entry's bytes.
pub fn verify(entry: &ZipEntry, data: &[u8]) -> Result<(), String> {
    if entry.method != 0 {
        return Err(format!("{}: compressed entries are not supported (not a LightCraft backup?)", entry.name));
    }
    if data.len() as u64 != entry.size || crc32fast::hash(data) != entry.crc {
        return Err(format!("{}: damaged (checksum mismatch)", entry.name));
    }
    Ok(())
}

/// Check that an original's bytes are the photo its storage key names: originals are stored
/// under their content hash, and a restore that kept bytes under another photo's hash would
/// give that photo's catalog record a different image (the zip checksum can't tell).
pub fn verify_original(entry: &ZipEntry, hash: &str, data: &[u8]) -> Result<(), String> {
    if crate::store::content_hash(data) != hash {
        return Err(format!("{}: the file doesn't match its content hash (damaged or altered backup)", entry.name));
    }
    Ok(())
}

/// A name for the restored library's folder.
pub fn restored_dir_name(now_ms: f64) -> String {
    format!("library-restored-{}", now_ms.max(0.0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = ZipWriter::default();
        let mut out = Vec::new();
        for (n, d) in files {
            out.extend(w.entry(n, d).unwrap());
            out.extend_from_slice(d);
        }
        out.extend(w.finish().unwrap());
        out
    }

    #[test]
    fn capture_keeps_pending_and_interactive_edits_without_repairing_failed_storage() {
        use lightcraft_engine::{
            Session,
            catalog::{
                Journal,
                journal::{LOG, SNAPSHOT},
            },
        };
        use serde_json::json;
        let live = crate::files::Files::default();
        let mut session = Session::new();
        let stores = lightcraft_engine::library::LibraryStores {
            dir: "browser:test".into(),
            catalog: Box::new(live.store()),
            files: Box::new(live.store()),
            on_disk: false,
        };
        session.open_library_in(stores, true).unwrap();
        let original = live.get(SNAPSHOT).unwrap();
        let id = session.active().unwrap();
        live.set_error(Some("quota exhausted".into()));
        assert!(session.execute("photo.rate", &json!({"rating": 5})).is_err());
        session.begin_interaction("Exposure").unwrap();
        session.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
        let captured = capture_library(&session, &Default::default(), &live).unwrap();
        let (_, recovered, report) = Journal::open(Box::new(captured.store())).unwrap();
        let photo = recovered.photo(id).unwrap();
        assert_eq!(photo.rating, 5);
        assert_eq!(photo.develop.light.exposure, 0.7);
        assert!(report.damaged.is_none());
        assert_eq!(captured.get(LOG).unwrap(), b"");
        assert_eq!(live.get(SNAPSHOT).unwrap(), original);
        assert_eq!(live.error().as_deref(), Some("quota exhausted"));
        assert!(session.unsaved().is_some());
        assert!(session.interaction.is_some());
    }

    #[test]
    fn backup_refuses_view_save_failure_and_recaptures_after_storage_recovers() {
        use lightcraft_engine::{Session, library::LibraryStores};
        use serde_json::json;
        let live = crate::files::Files::default();
        let mut session = Session::new();
        session
            .open_library_in(
                LibraryStores { dir: "browser:test".into(), catalog: Box::new(live.store()), files: Box::new(live.store()), on_disk: false },
                true,
            )
            .unwrap();
        // Opening a new library does not write the unchanged default view. Persist a real
        // selection first, then change it again while the store refuses the view update.
        let initial = session.active().unwrap();
        let (previous, selected) = {
            let mut others = session.catalog.photos().map(|p| p.id).filter(|&id| id != initial);
            (others.next().unwrap(), others.next().unwrap())
        };
        session.execute("library.select", &json!({"ids": [previous.0]})).unwrap();
        session.save_view();
        let old_view = live.get("view.json").unwrap();
        session.execute("library.select", &json!({"ids": [selected.0]})).unwrap();
        live.set_error(Some("view-only quota failure".into()));
        assert!(session.unsaved().is_none(), "view failures do not count as unsaved catalog operations");
        assert!(prepare_library(&mut session, &Default::default(), &live).err().unwrap().contains("view-only quota failure"));
        assert_eq!(live.get("view.json").unwrap(), old_view);
        live.set_error(None);
        let captured = prepare_library(&mut session, &Default::default(), &live).unwrap();
        assert_ne!(captured.get("view.json").unwrap(), old_view);
        let mut restored = Session::new();
        restored
            .open_library_in(
                LibraryStores {
                    dir: "browser:restored".into(),
                    catalog: Box::new(captured.store()),
                    files: Box::new(captured.store()),
                    on_disk: false,
                },
                true,
            )
            .unwrap();
        assert_eq!(restored.selection.active, Some(selected));
    }

    #[test]
    fn backup_retries_a_queued_catalog_save_after_storage_recovers_without_a_logic_tick() {
        use lightcraft_engine::{Session, catalog::Journal, library::LibraryStores};
        use serde_json::json;
        let live = crate::files::Files::default();
        let mut session = Session::new();
        session
            .open_library_in(
                LibraryStores { dir: "browser:test".into(), catalog: Box::new(live.store()), files: Box::new(live.store()), on_disk: false },
                true,
            )
            .unwrap();
        let id = session.active().unwrap();
        live.set_error(Some("synthetic quota failure".into()));
        assert!(session.execute("photo.rate", &json!({"rating": 5})).is_err());
        assert!(prepare_library(&mut session, &Default::default(), &live).is_err());
        assert!(session.unsaved().is_some());
        live.set_error(None);
        let captured = prepare_library(&mut session, &Default::default(), &live).unwrap();
        let (_, restored, _) = Journal::open(Box::new(captured.store())).unwrap();
        assert_eq!(restored.photo(id).unwrap().rating, 5);
        assert!(session.unsaved().is_none());
    }

    #[test]
    fn backup_outcome_keeps_unknown_coverage_separate_from_named_missing_photos() {
        let report = BackupReport {
            originals: 1,
            bytes: 10.0,
            missing: vec!["missing.raw (abc)".into()],
            warnings: vec!["Unlisted originals may be omitted".into()],
        };
        let outcome = backup_outcome(&Ok(report), true);
        assert!(outcome.contains("host page"));
        assert!(outcome.contains("Unlisted originals may be omitted"));
        assert!(outcome.contains("missing.raw (abc)"));
        assert!(!outcome.contains("download started"));
        let failed = backup_outcome(&Err("synthetic ZIP failure".into()), false);
        assert!(failed.contains("do not reload"));
        assert!(failed.contains("synthetic ZIP failure"));
    }

    #[test]
    fn written_backups_read_back() {
        let files: [(&str, &[u8]); 3] =
            [("README.txt", README.as_bytes()), ("library/catalog.log", b"{\"seq\":1}\n"), ("originals/abc123/IMG 1.jpg", &[0, 1, 2, 3, 255])];
        let zip = build(&files);
        let tail = &zip[zip.len() - tail_len(zip.len() as u64) as usize..];
        let (off, size) = find_central(tail).unwrap();
        let entries = parse_central(&zip[off as usize..(off + size) as usize]).unwrap();
        assert_eq!(entries.len(), 3);
        for (e, (name, data)) in entries.iter().zip(files) {
            assert_eq!(e.name, name);
            let start = data_offset(e, &zip[e.header as usize..e.header as usize + 30]).unwrap() as usize;
            let got = &zip[start..start + e.size as usize];
            assert_eq!(got, data);
            verify(e, got).unwrap();
        }
        // damage is caught
        let e = &entries[2];
        assert!(verify(e, &[0, 1, 2, 3, 254]).is_err());
        assert!(find_central(b"not a zip at all, just some text").is_err());
    }

    #[test]
    fn originals_must_match_their_content_hash() {
        let red: &[u8] = b"red corner photo";
        let blue: &[u8] = b"blue corner photo";
        let hash = crate::store::content_hash(red);
        let name = original_entry(&hash, "IMG 1.png");
        let key = restore_key(&name, "d").unwrap();
        let key_hash = key.strip_prefix("originals/").unwrap();
        assert_eq!(key_hash, hash);
        // the entry's own bytes pass; other bytes under the same name (valid zip CRC) don't
        let zip = build(&[(name.as_str(), blue)]);
        let tail = &zip[zip.len() - tail_len(zip.len() as u64) as usize..];
        let (off, size) = find_central(tail).unwrap();
        let entries = parse_central(&zip[off as usize..(off + size) as usize]).unwrap();
        let entry = &entries[0];
        verify(entry, blue).unwrap();
        let err = verify_original(entry, key_hash, blue).unwrap_err();
        assert!(err.contains(&name), "{err}");
        verify_original(entry, key_hash, red).unwrap();
    }

    #[test]
    fn restore_keys_are_safe() {
        assert_eq!(restore_key("library/catalog.snap", "library-restored-1").as_deref(), Some("library-restored-1/catalog.snap"));
        assert_eq!(restore_key("library/../../x", "library-r"), None);
        assert_eq!(restore_key("library/evil.bin", "library-r"), None);
        assert_eq!(restore_key("originals/abc123/IMG.jpg", "d").as_deref(), Some("originals/abc123"));
        assert_eq!(restore_key("originals/../library/catalog.log", "d"), None);
        assert_eq!(restore_key("README.txt", "d"), None);
        assert_eq!(restore_key("thumbs/x.jpg", "d"), None);
        assert_eq!(original_entry("abc", "a/b\\c.jpg"), "originals/abc/a_b_c.jpg");
        assert_eq!(original_entry("abc", ".."), "originals/abc/original");
        assert!(valid_library_dir("library") && valid_library_dir("library-restored-17"));
        assert!(!valid_library_dir("library-../x") && !valid_library_dir("originals") && !valid_library_dir("library-"));
    }

    #[test]
    fn restore_plan_refuses_repeated_and_oversized_entries() {
        let entry = |name: &str, size: u64| ZipEntry { name: name.into(), crc: 0, size, header: 0, method: 0 };
        let ok = [entry("README.txt", 10), entry("library/catalog.log", 10), entry("originals/abc123/a.jpg", 100)];
        let plan = restore_plan(&ok, "d", 200).unwrap();
        assert_eq!(plan.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["d/catalog.log", "originals/abc123"]);
        // one stored range named 3 times would be read, checked and written 3 times
        let twice = [entry("originals/abc123/a.jpg", 100), entry("originals/abc123/b.jpg", 100)];
        assert!(restore_plan(&twice, "d", 1000).unwrap_err().contains("twice"));
        let twice = [entry("library/catalog.log", 10), entry("library/catalog.log", 10)];
        assert!(restore_plan(&twice, "d", 1000).is_err());
        // entries claiming more bytes than the file has
        let big = [entry("library/catalog.log", 150), entry("originals/abc123/a.jpg", 100)];
        assert!(restore_plan(&big, "d", 200).is_err());
        assert!(restore_plan(&[entry("library/catalog.log", u64::MAX), entry("library/presets.json", 1)], "d", u64::MAX).is_err());
    }

    #[test]
    fn size_limits_are_errors_not_panics() {
        let mut w = ZipWriter { offset: MAX_BYTES - 10, ..Default::default() };
        assert!(w.entry("x", &[0; 64]).is_err());
    }
}
