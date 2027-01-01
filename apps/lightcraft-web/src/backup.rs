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
originals/    every imported photo, as originals/<content hash>/<file name>\n\n\
Restore it in LightCraft for the web with File > Restore Library from Backup...\n\
The photos in originals/ are the untouched files you imported; edits live in the catalog.\n";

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
    let changes = if ops == 1 { "1 change".to_string() } else { format!("{ops} changes") };
    Some(format!(
        "Backup not started: {changes} could not be saved to browser storage yet ({why}), so the backup would miss them. \
         Free up storage space; LightCraft retries the save with every change. Back up once nothing is left unsaved."
    ))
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
    /// Stream the library entries without changing the source, including during read-only recovery.
    #[cfg(any(test, target_arch = "wasm32"))]
    pub(crate) fn library_entries(&mut self, files: &crate::files::Files, mut emit: impl FnMut(&[u8], &[u8])) -> Result<(), String> {
        for name in crate::files::LIBRARY_FILES {
            if let Some(bytes) = files.get(name) {
                let data = if name == "ui.json" { crate::ui_prefs::for_backup(bytes) } else { bytes };
                emit(&self.entry(&format!("library/{name}"), &data)?, &data);
            }
        }
        Ok(())
    }

    /// The local header for `name` holding `data` (emit it, then `data`).
    pub fn entry(&mut self, name: &str, data: &[u8]) -> Result<Vec<u8>, String> {
        self.entry_with_crc(name, data.len() as u64, crc32fast::hash(data))
    }

    /// A header for browser-managed content whose checksum was computed in bounded chunks.
    pub fn entry_with_crc(&mut self, name: &str, size: u64, crc: u32) -> Result<Vec<u8>, String> {
        let size = u32::try_from(size).map_err(|_| format!("{name}: larger than 4 GB"))?;
        let name_len = u16::try_from(name.len()).map_err(|_| format!("{name}: name too long"))?;
        if self.entries.len() >= usize::from(u16::MAX) {
            return Err("too many files for one backup".into());
        }
        let header_len = 30 + u64::from(name_len);
        if self.offset + header_len + u64::from(size) > MAX_BYTES {
            return Err("the library is too large for one backup file (4 GB)".into());
        }
        let offset = u32::try_from(self.offset).map_err(|_| "backup too large".to_string())?;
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
    verify_checksum(entry, data.len() as u64, crc32fast::hash(data))
}

/// Check a streamed entry without materialising all its bytes.
pub fn verify_checksum(entry: &ZipEntry, size: u64, crc: u32) -> Result<(), String> {
    if entry.method != 0 {
        return Err(format!("{}: compressed entries are not supported (not a LightCraft backup?)", entry.name));
    }
    if size != entry.size || crc != entry.crc {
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

/// The parts of a backup being assembled, in file order: a part is bytes made here or a payload
/// the browser streams from storage (`P`), so an original is never copied into memory whole.
pub struct BackupParts<P> {
    pub parts: Vec<P>,
    pub bytes: u64,
}

impl<P> BackupParts<P> {
    pub fn new() -> Self {
        Self { parts: Vec::new(), bytes: 0 }
    }

    /// One original: its local header (`bytes` turns it into a part), then its `payload` of
    /// `size` bytes whose CRC-32 is `crc`.
    pub fn push_original(
        &mut self,
        zip: &mut ZipWriter,
        entry: &str,
        payload: P,
        size: u64,
        crc: u32,
        bytes: impl Fn(&[u8]) -> P,
    ) -> Result<(), String> {
        let header = zip.entry_with_crc(entry, size, crc)?;
        self.parts.push(bytes(&header));
        self.parts.push(payload);
        self.bytes = self.bytes.saturating_add(header.len() as u64).saturating_add(size);
        Ok(())
    }
}

impl<P> Default for BackupParts<P> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each original's payload follows its header in the backup, and reads back whole.
    #[test]
    fn a_backup_carries_each_originals_payload() {
        let originals: [(&str, &[u8]); 2] = [("clip.mp4", b"first original payload"), ("IMG 2.jpg", &[9, 8, 7, 6, 5])];
        let mut zip = ZipWriter::default();
        let mut parts = BackupParts::<Vec<u8>>::new();
        for (name, data) in originals {
            let entry = original_entry(&crate::store::content_hash(data), name);
            parts.push_original(&mut zip, &entry, data.to_vec(), data.len() as u64, crc32fast::hash(data), <[u8]>::to_vec).unwrap();
        }
        let tail = zip.finish().unwrap();
        let mut file: Vec<u8> = parts.parts.concat();
        assert_eq!(file.len() as u64, parts.bytes);
        file.extend(tail);
        let (off, size) = find_central(&file[file.len() - tail_len(file.len() as u64) as usize..]).unwrap();
        let entries = parse_central(&file[off as usize..(off + size) as usize]).unwrap();
        assert_eq!(entries.len(), 2);
        for (e, (_, data)) in entries.iter().zip(originals) {
            let start = data_offset(e, &file[e.header as usize..e.header as usize + 30]).unwrap() as usize;
            let got = &file[start..start + e.size as usize];
            assert_eq!(got, data);
            verify_original(e, &crate::store::content_hash(data), got).unwrap();
        }
    }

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
    fn streamed_entries_match_buffered_headers_and_validate_checksums() {
        let data = b"streamed original";
        let mut crc = crc32fast::Hasher::new();
        for chunk in data.chunks(3) {
            crc.update(chunk);
        }
        let checksum = crc.finalize();
        let mut buffered = ZipWriter::default();
        let mut streamed = ZipWriter::default();
        assert_eq!(streamed.entry_with_crc("original.mp4", data.len() as u64, checksum).unwrap(), buffered.entry("original.mp4", data).unwrap());
        assert_eq!(streamed.finish().unwrap(), buffered.finish().unwrap());
        let entry = ZipEntry { name: "original.mp4".into(), crc: checksum, size: data.len() as u64, header: 0, method: 0 };
        verify_checksum(&entry, data.len() as u64, checksum).unwrap();
        assert!(verify_checksum(&entry, data.len() as u64 + 1, checksum).is_err());
        assert!(verify_checksum(&entry, data.len() as u64, checksum ^ 1).is_err());
        assert!(verify_checksum(&ZipEntry { method: 8, ..entry }, data.len() as u64, checksum).is_err());
        assert!(ZipWriter::default().entry_with_crc("too-large.mp4", MAX_BYTES + 1, 0).is_err());
    }

    #[test]
    fn frozen_click_zoom_backup_is_readable_by_older_builds_without_mutating_the_mirror() {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct OlderPrefs {
            click_zoom: u32,
            filmstrip: bool,
        }

        let original = br#"{"clickZoom":"lastUsed","filmstrip":false,"extra":42}"#;
        let files = crate::files::Files::default();
        files.preload("ui.json", original.to_vec());
        let ui = crate::ui_prefs::load(&files, false, false, 1, None).ui.unwrap();
        assert!(ui.click_zoom_last_used);

        let mut zip = Vec::new();
        let mut writer = ZipWriter::default();
        writer
            .library_entries(&files, |header, bytes| {
                zip.extend_from_slice(header);
                zip.extend_from_slice(bytes);
            })
            .unwrap();
        zip.extend(writer.finish().unwrap());
        let (off, size) = find_central(&zip).unwrap();
        let entries = parse_central(&zip[off as usize..(off + size) as usize]).unwrap();
        let entry = entries.iter().find(|e| e.name == "library/ui.json").unwrap();
        let start = data_offset(entry, &zip[entry.header as usize..entry.header as usize + 30]).unwrap() as usize;
        let archived = &zip[start..start + entry.size as usize];
        verify(entry, archived).unwrap();
        let old: OlderPrefs = serde_json::from_slice(archived).unwrap();
        assert_eq!(old.click_zoom, ui.click_zoom);
        assert!(!old.filmstrip);
        let saved: serde_json::Value = serde_json::from_slice(archived).unwrap();
        assert_eq!(saved["clickZoomLastUsed"], true);
        assert_eq!(saved["extra"], 42);
        assert_eq!(files.get("ui.json").as_deref(), Some(original.as_slice()));
        assert!(!files.is_dirty());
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
