//! Missing originals: photos whose file is no longer where the library expects it (moved,
//! renamed, on an unplugged drive), and relinking them — one at a time (`photo.relink`) or by
//! searching a folder for files with the same name and size, or the same content
//! (`library.findMissing`).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lightcraft_catalog::safe_file::{same_file, same_file_identity};
use lightcraft_catalog::{Aspects, Catalog, Meta, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, convert, str_param};
use crate::import::RestoreStamp;
use crate::media::ProbeInfo;
use crate::sidecar::SidecarEnding;
use crate::{Result, Session};

/// Every in-scope photo's file ([`Photo::library_file`]: the rule the sidebar count, the Missing
/// Photos view, `library.missing` and Find Missing Photos all use), without touching the disk.
pub fn candidates(cat: &Catalog) -> Vec<String> {
    cat.photos().filter_map(|p| p.library_file().map(str::to_string)).collect()
}

/// [`missing`] with the existence check supplied (tests count the file-system calls).
pub fn missing_with(cat: &Catalog, mut exists: impl FnMut(&str) -> bool) -> Vec<(PhotoId, String)> {
    cat.photos().filter_map(|p| p.library_file().filter(|f| !exists(f)).map(|f| (p.id, f.to_string()))).collect()
}

/// Library photos whose original file can't be found: (id, path).
pub fn missing(s: &Session) -> Vec<(PhotoId, String)> {
    if cfg!(target_arch = "wasm32") {
        return Vec::new();
    }
    let exists = s.media.availability.probe();
    missing_with(&s.catalog, |f| exists(f))
}

/// Every in-scope photo with its file ([`Photo::library_file`]), without touching the disk: what a
/// sweep ([`sweep`]) goes through, so a caller can take the list on its own thread and check
/// the files on another.
pub fn checked(cat: &Catalog) -> Vec<(PhotoId, String)> {
    cat.photos().filter_map(|p| p.library_file().map(|f| (p.id, f.to_string()))).collect()
}

fn fingerprint_of<'a>(entries: impl Iterator<Item = (PhotoId, &'a str)>) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    entries.fold(0u64, |sum, entry| {
        let mut h = DefaultHasher::new();
        entry.hash(&mut h);
        sum.wrapping_add(h.finish())
    })
}

/// What [`checked`] lists, as one number (the photos in scope and the file each one points at,
/// whatever their order), without building the list. A caller that took `checked` and checked its
/// files on another thread compares it with [`fingerprint_of_checked`] to know whether the photos
/// changed meanwhile.
pub fn fingerprint(cat: &Catalog) -> u64 {
    fingerprint_of(cat.photos().filter_map(|p| p.library_file().map(|f| (p.id, f))))
}

/// [`fingerprint`] of the list [`checked`] gave.
pub fn fingerprint_of_checked(files: &[(PhotoId, String)]) -> u64 {
    fingerprint_of(files.iter().map(|(id, f)| (*id, f.as_str())))
}

/// What of `gone` (a sweep's answer, of the catalog as it was) still holds in `cat` as it is now: the
/// photos still in scope that still point at the file that was not found. A photo removed, moved to
/// Recently Deleted or relinked since is not reported as missing; one added since was not checked.
pub fn still_missing(cat: &Catalog, gone: Vec<(PhotoId, String)>) -> Vec<(PhotoId, String)> {
    gone.into_iter().filter(|(id, file)| cat.photo(*id).and_then(|p| p.library_file()) == Some(file.as_str())).collect()
}

/// How many files [`sweep`] checks between two reports of its progress.
const PROGRESS_EVERY: usize = 64;

/// The files among `files` that `exists` doesn't find, in order: [`missing`] for a caller that
/// checks on a thread of its own. `stop` is asked before every check (`None`: it said yes, and
/// the rest was not looked at); `progress` is told how many files are done every few dozen.
pub fn sweep(
    files: Vec<(PhotoId, String)>,
    exists: impl Fn(&str) -> bool,
    stop: impl Fn() -> bool,
    progress: impl Fn(usize),
) -> Option<Vec<(PhotoId, String)>> {
    let mut gone = Vec::new();
    for (done, (id, file)) in files.into_iter().enumerate() {
        if stop() {
            return None;
        }
        if done % PROGRESS_EVERY == 0 {
            progress(done);
        }
        if !exists(&file) {
            gone.push((id, file));
        }
    }
    // (a stop that came during the last check is honoured too)
    (!stop()).then_some(gone)
}

/// `library.missing`'s answer: `[{id, path}]`.
pub fn missing_json(gone: Vec<(PhotoId, String)>) -> Value {
    Value::Array(gone.into_iter().map(|(id, path)| json!({"id": id.0, "path": path})).collect())
}

/// Whether photo `id` is in scope and its file is gone (the Missing Photos view checks only
/// the photos its query already narrowed to). In the app `avail` answers from its cache (files
/// not checked yet count as present until the background check finds them gone).
pub fn is_missing(cat: &Catalog, avail: &crate::availability::Availability, id: PhotoId) -> bool {
    !cfg!(target_arch = "wasm32") && cat.photo(id).and_then(|p| p.library_file()).is_some_and(|f| avail.is_offline(f))
}

pub(crate) fn relink_op(id: PhotoId, path: &str) -> Op {
    let file_name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    Op::Relink { id, file_name, source: Source::File { path: path.to_string() }, format: None, kind: None }
}

fn relink_recipe(cat: &Catalog, ph: &Photo, meta: &mut Meta, info: Option<&ProbeInfo>) -> bool {
    match info {
        // a DNG LightCraft wrote has no MakerNote: its absence does not replace the stored recipe
        Some(info) if info.meta.fuji_recipe_known => convert::adopt_fuji_recipe(meta, &info.meta, convert::shares_generated_dng(cat, ph, info)),
        Some(info) if info.content_hash.is_some() && !convert::file_changed(ph, info) => false,
        _ => convert::forget_fuji_recipe(meta),
    }
}

pub(crate) const RELINK_LABEL: &str = "Relink Photo";
pub(crate) const FIND_LABEL: &str = "Find Missing Photos";

/// The old camera cannot rule out a replacement JPEG, TIFF or DNG.
fn invalidate_recipe(meta: &mut Meta, format: &str, name: &str) -> bool {
    let recheck = !lightcraft_meta::might_hold_fuji_recipe(&meta.camera, format, name) && lightcraft_meta::might_hold_fuji_recipe("", format, name);
    let changed = convert::forget_fuji_recipe(meta) || meta.fuji_recipe_recheck != recheck;
    meta.fuji_recipe_recheck = recheck;
    changed
}

/// A verified search need not have recorded a SetMeta. Redo cannot reuse its
/// verification. Update the entire batch without reading each original.
pub(crate) fn redo_find(cat: &Catalog, op: &mut Op) {
    let Op::Batch { ops } = op else { return };
    let mut targets = HashMap::new();
    for op in ops.iter_mut() {
        match op {
            Op::Relink { id, file_name, .. } => {
                targets.insert(*id, file_name.as_str());
            }
            Op::SetMeta { id, meta } => {
                if let Some(name) = targets.remove(id)
                    && let Some(photo) = cat.photo(*id)
                    && !convert::converted_dng(cat, photo)
                {
                    invalidate_recipe(meta, &photo.format, name);
                }
            }
            _ => {}
        }
    }
    let mut extra = Vec::new();
    for (id, name) in targets {
        if let Some(photo) = cat.photo(id).filter(|photo| !convert::converted_dng(cat, photo)) {
            let mut meta = photo.meta.clone();
            if invalidate_recipe(&mut meta, &photo.format, name) {
                extra.push(Op::SetMeta { id, meta: Box::new(meta) });
            }
        }
    }
    ops.extend(extra);
}

/// Whether `path` and `destination` name one file: the same string, or the same file under another spelling (case, a
/// symlinked folder, `..`). The files' identities decide where they can be read: [`same_file`] alone also takes two
/// files a case-sensitive Windows folder holds as `IMG.JPG` and `img.jpg`, of one size, for one.
fn one_file(path: &str, destination: &str) -> bool {
    path == destination
        || lightcraft_sysmem::quiet_drive_errors(|| {
            let (a, b) = (Path::new(path), Path::new(destination));
            same_file_identity(a, b).unwrap_or_else(|| same_file(a, b))
        })
}

fn at_destination(member: &Photo, root: PhotoId, destination: &str) -> bool {
    member.copy_of.unwrap_or(member.id) == root && matches!(&member.source, Source::File { path } if one_file(path, destination))
}

/// Redo restores paths and file facts without probing the original. The destination
/// can have been replaced since Undo, even when the recorded size and hash match.
/// Invalidate the recorded answer so the normal recipe reader checks the file.
pub(crate) fn redo_relink(cat: &Catalog, op: Op) -> Op {
    let mut ops = match op {
        Op::Batch { ops } => ops,
        single => vec![single],
    };
    let Some((Op::Relink { id, source: Source::File { path }, format, file_name, .. }, rest)) = ops.split_first_mut() else {
        return Op::Batch { ops };
    };
    let Some(original) = cat.photo(*id) else { return Op::Batch { ops } };
    let root = original.copy_of.unwrap_or(*id);
    let format = format.as_deref().unwrap_or(&original.format);
    // Leave unrelated formats alone. An extra SetMeta would cancel a copy's pending reload.
    // Keep offline history intact when the old camera ruled out a recipe.
    let online = std::cell::LazyCell::new(|| lightcraft_sysmem::quiet_drive_errors(|| Path::new(path).is_file()));
    let needs_read = |meta: &Meta| {
        meta.fuji_recipe.is_some()
            || lightcraft_meta::might_hold_fuji_recipe(&meta.camera, format, file_name)
            || (lightcraft_meta::might_hold_fuji_recipe("", format, file_name) && *online)
    };
    let mut targets: HashSet<_> = cat.photos().filter(|p| p.id == *id || at_destination(p, root, path)).map(|p| p.id).collect();
    for op in rest {
        if let Op::SetMeta { id, meta } = op {
            targets.remove(id);
            // a DNG a conversion wrote has no MakerNote: the recorded recipe cannot be read back
            if needs_read(meta) && !cat.photo(*id).is_some_and(|p| convert::converted_dng(cat, p)) {
                invalidate_recipe(meta, format, file_name);
            }
        }
    }
    // A matching recipe at the original relink produced no SetMeta to edit.
    let extra: Vec<_> = targets
        .into_iter()
        .filter_map(|id| cat.photo(id))
        .filter(|p| needs_read(&p.meta) && !convert::converted_dng(cat, p))
        .filter_map(|p| {
            let mut meta = p.meta.clone();
            invalidate_recipe(&mut meta, format, file_name).then(|| Op::SetMeta { id: p.id, meta: Box::new(meta) })
        })
        .collect();
    ops.extend(extra);
    Op::Batch { ops }
}

/// Whether a family member already at the destination takes the probed file's facts. Find Missing
/// verifies a stored recipe against the photo's content hash. When neither file has a recipe, the
/// copy's pending source reads are left alone.
fn takes_destination_facts(member: &Photo, info: &ProbeInfo) -> bool {
    info.meta.fuji_recipe_known && (info.meta.fuji_recipe.is_some() || member.meta.fuji_recipe.is_some())
}

/// Photos this relink would turn from preview-only into sensor decoding whose old Smart Preview
/// without decoder facts could not be replaced, with why. A failed decode or write must not stop the
/// relink itself: those photos keep their preview-only state, and a later Recheck or Reload
/// promotes them. The file probed is read from `abs`, where the catalog
/// does not yet record the photo.
#[cfg(not(target_arch = "wasm32"))]
fn held_back(s: &mut Session, id: PhotoId, abs: &str, info: &ProbeInfo) -> HashMap<PhotoId, String> {
    let mut held = HashMap::new();
    if info.preview_only.is_some() {
        return held;
    }
    let Some(root) = s.catalog.photo(id).map(|ph| ph.copy_of.unwrap_or(id)) else { return held };
    let promoted: Vec<PhotoId> = s
        .catalog
        .photos()
        .filter(|ph| ph.preview_only.is_some() && (ph.id == id || (at_destination(ph, root, abs) && takes_destination_facts(ph, info))))
        .map(|ph| ph.id)
        .collect();
    for photo in promoted {
        if let Some(upgrade) = super::previews::promotion_upgrade(s, photo, false, Some(abs))
            && let Err(reason) = upgrade(info, &std::sync::atomic::AtomicBool::new(false))
        {
            held.insert(photo, reason);
        }
    }
    held
}

/// The probed facts as `photo` takes them: one held back stays preview-only.
pub(crate) fn facts_for(info: ProbeInfo, photo: &Photo, held: bool) -> ProbeInfo {
    if held { ProbeInfo { preview_only: photo.preview_only.clone(), ..info } } else { info }
}

/// A photo held back keeps the stamp its preview-only state already had, so it is checked again.
pub(crate) fn keep_stamp(op: Op, photo: &Photo, held: bool) -> Op {
    if !held {
        return op;
    }
    match op {
        Op::SetContent { id, width, height, file_size, content_hash, preview_only, .. } => {
            Op::SetContent { id, width, height, file_size, content_hash, preview_only, preview_checked: photo.preview_checked.clone() }
        }
        Op::Batch { ops } => Op::Batch { ops: ops.into_iter().map(|op| keep_stamp(op, photo, true)).collect() },
        other => other,
    }
}

fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.relink";
    s.refuse_while_trashing(C)?;
    let id = super::photo_id(p, C)?.or(s.active()).ok_or_else(|| bad(C, "no photo (give `id`)"))?;
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path`"))?;
    let abs = std::path::absolute(path).map_err(|e| bad(C, e.to_string()))?;
    if !abs.is_file() {
        return Err(bad(C, format!("{path}: no such file")));
    }
    let only_files = || bad(C, "only photos from files can be relinked");
    s.catalog.photo(id).filter(|p| matches!(p.source, Source::File { .. })).ok_or_else(only_files)?;
    let abs = abs.to_string_lossy().to_string();
    // the file may differ from the one imported (another export, a raw that decodes now or not):
    // its size, dimensions and preview-only state follow it, and so does its film recipe
    let mut ops = vec![relink_op(id, &abs)];
    let probed =
        s.media.file_probe.as_ref().and_then(|_| crate::import::probe_paths(s, std::slice::from_ref(&abs)).pop()).and_then(std::result::Result::ok);
    // An old Smart Preview without decoder facts could hold the embedded preview's pixels, which a
    // promotion would let the sensor identity adopt: a verified sensor proxy replaces it first, from
    // the file just probed. A photo whose proxy cannot be replaced is relinked but not promoted.
    #[cfg(not(target_arch = "wasm32"))]
    let held = probed.as_ref().map(|info| held_back(s, id, &abs, info)).unwrap_or_default();
    #[cfg(target_arch = "wasm32")]
    let held: HashMap<PhotoId, String> = HashMap::new();
    let ph = s.catalog.photo(id).ok_or_else(only_files)?;
    // Relink moves only the selected photo. Its recipe also belongs to family members already at the destination.
    let root = ph.copy_of.unwrap_or(id);
    let mut stale_misses = Vec::new();
    for member in s.catalog.photos().filter(|member| member.id != id && at_destination(member, root, &abs)) {
        if let Some(info) = &probed
            && takes_destination_facts(member, info)
        {
            let member_held = held.contains_key(&member.id);
            let info = &facts_for(info.clone(), member, member_held);
            let lens = convert::lens_ops(member.id, member, info);
            if convert::file_changed(member, info) || !lens.is_empty() {
                stale_misses.push(member.id);
            }
            ops.extend(convert::content_op(member.id, member, info).map(|op| keep_stamp(op, member, member_held)));
            ops.extend(convert::reload_wb_op(member, info, &member.meta.camera, true));
            ops.extend(lens);
        }
        let mut meta = member.meta.clone();
        if relink_recipe(&s.catalog, member, &mut meta, probed.as_ref()) {
            ops.push(Op::SetMeta { id: member.id, meta: Box::new(meta) });
        }
    }
    let mut confirmed = false;
    let mut never_read = false;
    if let Some(info) = probed {
        let photo_held = held.contains_key(&id);
        let info = facts_for(info, ph, photo_held);
        confirmed = info.content_hash.is_some() && !convert::file_changed(ph, &info);
        let known_type = !info.format.is_empty();
        if known_type && let Some(Op::Relink { format, kind, .. }) = ops.first_mut() {
            *format = Some(info.format.clone());
            *kind = (ph.kind != info.kind).then_some(info.kind);
        }
        let format = if known_type { &info.format } else { &ph.format };
        ops.extend(convert::content_facts_op(id, ph, format, &info).map(|op| keep_stamp(op, ph, photo_held)));
        // the same bytes at a new place keep the person's corrected names (only empty fields are filled);
        // a replacement is another file, and its facts win
        let same_content = confirmed;
        let mut meta = ph.meta.clone();
        // film gear noted on the photo's original, or on a photo of the family already at this file, is not the device
        let family = s.catalog.photos().filter(|member| member.id == root || at_destination(member, root, &abs));
        let device = convert::without_film_gear(&info, family.map(|member| &member.meta));
        let facts_meta_changed = convert::take_source_names(
            &mut meta,
            &device.meta,
            convert::lens_chosen(ph),
            if same_content { convert::NameRule::Empty } else { convert::NameRule::File },
        );
        let camera = meta.camera.clone();
        let recipe_changed = relink_recipe(&s.catalog, ph, &mut meta, Some(&info));
        // a record that was never read (a catalog import whose file was absent) has no content hash: this is
        // the first read of its file, so its other empty fields (exposure, capture time) are filled as Reload does
        never_read = stored_hash(ph).is_none() && ph.copy_of.is_none();
        if never_read {
            crate::cmd::convert::fill_empty_meta(&mut meta, &device.meta);
            // a position set or removed by hand stays as it is: the file's does not come back
            if s.gps_edited.contains(&id) {
                meta.gps = ph.meta.gps;
            }
        }
        if facts_meta_changed || recipe_changed || meta != ph.meta {
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
        // a date the catalog does not take (a year alone, as on a scan) is left out: `SetCaptured` would refuse
        // it and the relink with it
        let captured = info.captured.as_deref().filter(|c| lightcraft_catalog::dates::iso_seconds(c).is_some());
        if let Some(captured) = captured.filter(|_| never_read && ph.captured.is_none()) {
            ops.push(Op::SetCaptured { id, captured: Some(captured.to_string()) });
        }
        let same_path = matches!(&ph.source, Source::File { path } if *path == abs);
        ops.extend(convert::reload_wb_op(ph, &info, &camera, same_path));
        confirmed &= !facts_meta_changed;
        // a profile the user chose stays whatever the file says (as in Reload)
        let chosen = ph.embedded_lens.as_ref().is_some_and(|l| l.source == lightcraft_develop::LensSource::Chosen);
        let lens_differs = !chosen && info.embedded_lens.as_ref() != ph.embedded_lens.as_deref();
        confirmed &= !lens_differs;
        if lens_differs {
            ops.push(Op::SetEmbeddedLens { id, lens: info.embedded_lens.map(Box::new) });
        }
    } else {
        // A virtual copy has its original's content facts. At another file that can't be read they are not its own:
        // unknown until Reload reads it. (An original without a hash counts as never read, so it keeps its facts.)
        // The same file under another spelling (case, a symlinked folder, `..`) is not a move, as in `at_destination`.
        let moved = !matches!(&ph.source, Source::File { path } if one_file(path, &abs));
        if moved && ph.copy_of.is_some() && ph.content_hash.is_some() {
            ops.push(Op::SetContent {
                id,
                width: ph.width,
                height: ph.height,
                file_size: 0,
                content_hash: None,
                preview_only: ph.preview_only.clone(),
                preview_checked: ph.content_stamp().to_owned(),
            });
        }
        ops.extend(convert::forget_fuji_recipe_op(ph));
    }
    // Only a verified match keeps the remembered lens miss for the original and its copies.
    // Pending database replacements still need a read at the new path.
    if !confirmed {
        stale_misses.extend(convert::file_family(&s.catalog, id));
    }
    ops.extend(convert::clear_lens_misses(&s.catalog, stale_misses));
    ops.extend(crate::sidecar::sidecar_unread_at(ph, &abs, &mut Default::default()));
    let op = match <[Op; 1]>::try_from(ops) {
        Ok([op]) => op,
        Err(ops) => Op::Batch { ops },
    };
    let commits = s.commits();
    let committed = s.commit(RELINK_LABEL, op);
    // (a relink only partly applied has its undo step too, and fails: that step is marked all the same)
    if never_read && s.commits() != commits {
        // the sidecar beside the file was never read either: a write now, or by undo and redo, would drop what it
        // says (its title)
        s.skip_auto_write |= committed.is_ok();
        if let Some(step) = s.undo.last_mut() {
            step.leave_sidecars = true;
        }
    }
    committed?;
    s.media.forget(id);
    let mut result = json!({"id": id.0, "path": abs});
    if !held.is_empty() {
        let mut warnings: Vec<_> = held.into_values().collect();
        warnings.sort();
        warnings.dedup();
        result["warnings"] = json!(warnings);
    }
    Ok(result)
}

/// The stored content hash of a photo, without the `:dupN` suffix duplicates get.
pub(crate) fn stored_hash(p: &Photo) -> Option<&str> {
    p.content_hash.as_deref().map(|h| h.split(':').next().unwrap_or(h)).filter(|h| !h.is_empty())
}

/// The content hash of the file at `path` (as import computes it), if it can be read. Read in
/// pieces: the file is whatever is on the disk, of any size.
pub(crate) fn file_hash(path: &str) -> Option<String> {
    use std::io::Read;
    // the opened file must be regular (a FIFO or device would never end), and no more than its size at open is read
    let file = crate::read_file::open_for_read(path).ok()?;
    let meta = file.metadata().ok().filter(|m| m.is_file())?;
    hash_reader(file.take(meta.len()))
}

/// The content hash of what `r` gives, read in pieces (the hash import computes of the whole).
pub(crate) fn hash_reader(mut r: impl std::io::Read) -> Option<String> {
    let mut hasher = lightcraft_preview::Hasher128::new();
    let mut piece = vec![0u8; 1 << 16];
    loop {
        match r.read(&mut piece) {
            Ok(0) => return Some(hasher.finish().to_string()),
            Ok(n) => {
                hasher.update(piece.get(..n)?);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that gives its bytes a few at a time, and an interruption in between.
    struct Trickle<'a>(&'a [u8], bool);

    impl std::io::Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let n = self.0.len().min(buf.len()).min(7);
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn a_hash_read_in_pieces_is_the_hash_of_the_whole() {
        // longer than one piece, so the read loop runs more than once
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let whole = lightcraft_preview::hash_bytes(&bytes).to_string();
        assert_eq!(hash_reader(bytes.as_slice()).as_deref(), Some(whole.as_str()));
        assert_eq!(hash_reader(Trickle(&bytes[..1000], false)).as_deref(), Some(lightcraft_preview::hash_bytes(&bytes[..1000]).to_string().as_str()));
        assert_eq!(hash_reader(std::io::empty()).as_deref(), Some(lightcraft_preview::hash_bytes(&[]).to_string().as_str()));
    }

    /// A scratch folder that goes away with the test, however it ends.
    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_hash_is_the_import_hash_and_a_missing_file_has_none() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-file-hash-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let f = dir.0.join("a.bin");
        std::fs::write(&f, b"pixels").unwrap();
        assert_eq!(file_hash(f.to_str().unwrap()), Some(lightcraft_preview::hash_bytes(b"pixels").to_string()));
        assert_eq!(file_hash(dir.0.join("nope").to_str().unwrap()), None);
        assert_eq!(file_hash(dir.0.to_str().unwrap()), None, "a folder has no content hash");
        #[cfg(unix)]
        assert_eq!(file_hash("/dev/zero"), None, "a device never ends");
    }

    /// Issue #5329: a camera's file counter wraps, so an old photo with no size or hash on record and a
    /// newer one with both can share a file name. The newer photo's file is found by its content; the
    /// old photo, earlier in the catalog, must not take that file by its name alone first.
    #[test]
    fn a_content_match_takes_its_file_before_a_name_only_match() {
        let dir = Scratch(std::env::temp_dir().join(format!("lc-find-verified-first-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(dir.0.join("moved")).unwrap();
        let bytes = b"the newer photo's pixels";
        std::fs::write(dir.0.join("moved").join("DSC09354.png"), bytes).unwrap();
        let at = |sub: &str| dir.0.join(sub).join("DSC09354.png").to_string_lossy().into_owned();
        let old = FindCandidate { id: PhotoId(1), path: at("2025"), size: 0, hash: None, captured: None };
        let new = FindCandidate {
            id: PhotoId(2),
            path: at("2026"),
            size: bytes.len() as u64,
            hash: Some(lightcraft_preview::hash_bytes(bytes).to_string()),
            captured: None,
        };
        let plan = plan_find_missing(
            &FindSnapshot { library: 0, revision: 0, photos: vec![old, new], sidecars: HashMap::new(), compared: Arc::default() },
            dir.0.join("moved").to_str().unwrap(),
        )
        .unwrap();
        let found: Vec<(PhotoId, bool)> = plan.found.iter().map(|f| (f.id, f.verified)).collect();
        assert_eq!(found, vec![(PhotoId(2), true)], "{plan:?}");
        assert_eq!(plan.missing, 1, "the old photo stays missing: {plan:?}");
    }
}

/// An in-scope photo ([`Photo::library_file`]) as Find Missing Photos sees it: its file, the size and
/// content hash the library knows (0 / `None` = unknown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindCandidate {
    pub id: PhotoId,
    pub path: String,
    pub size: u64,
    pub hash: Option<String>,
    /// When the photo was taken, as the library knows it (from the file, or a Lightroom catalog).
    pub captured: Option<String>,
}

/// The photos and catalog revision at the start of one search. Even photos
/// that are present then can become missing before the plan is applied.
pub struct FindSnapshot {
    library: u64,
    revision: u64,
    photos: Vec<FindCandidate>,
    /// The sidecar beside its file that each photo had read ([`crate::sidecar::sidecar_read`]).
    sidecars: HashMap<PhotoId, SidecarEnding>,
    /// Where the search leaves what it compared, for [`commit_find`].
    compared: Arc<Mutex<ComparedSidecars>>,
}

/// The files that the session's last search found beside the sidecar their photo had read (one folder under two paths).
/// Kept in the session and not in the plan, which comes back through a public command: one made by hand, or long ago,
/// could say so of a sidecar that was never read, and the next save would remove what that one holds.
#[derive(Default)]
pub(crate) struct ComparedSidecars {
    library: u64,
    revision: u64,
    same: HashMap<PhotoId, SameSidecar>,
}

struct SameSidecar {
    from: String,
    to: String,
    ending: SidecarEnding,
    /// The sidecar as the search saw it.
    seen: RestoreStamp,
}

/// The sidecar that a photo had read, beside the file it was relinked to, as the search saw it. One that was put in its
/// place since was never read: the next save looks at that ([`crate::sidecar::ProfileAtSave::seen`]), as the relink, on the
/// app's drawing thread, must not wait for the drive. The photo's own record names no sidecar until then
/// ([`note_found_sidecars`]).
pub(crate) struct FoundSidecar {
    /// Which of the sidecars beside the photo's file it is, so that it goes along when that is renamed: a photo can have two
    /// (`IMG_1.xmp` and `IMG_1.CR3.xmp`), and this says nothing of the other. More than one once a rename gave it
    /// another ending ([`Session::found_sidecar_renamed`]).
    pub endings: Vec<SidecarEnding>,
    /// Which file it was, and each copy that a move made of that very one.
    pub seen: Vec<RestoreStamp>,
}

impl ComparedSidecars {
    /// What the search that made `plan` compared, once: nothing when that isn't the session's last one.
    fn take_for(latest: &Mutex<Self>, plan: &FindPlan) -> HashMap<PhotoId, SameSidecar> {
        let mut latest = latest.lock().unwrap_or_else(PoisonError::into_inner);
        if plan.snapshot_library != Some(latest.library) || plan.snapshot_revision != Some(latest.revision) {
            return HashMap::new();
        }
        std::mem::take(&mut latest.same)
    }
}

impl SameSidecar {
    /// Whether it was compared for this match.
    fn is_of(&self, f: &FoundFile) -> bool {
        self.from == f.from && self.to == f.to
    }
}

impl FindSnapshot {
    /// Restrict the search to a folder without losing the snapshot revision.
    pub fn retain(&mut self, keep: impl FnMut(&FindCandidate) -> bool) {
        self.photos.retain(keep);
    }
}

/// Every in-scope photo, for [`plan_find_missing`]: the missing ones are looked for, and no
/// photo's file is used for another. No file-system calls, so the app takes this snapshot on the
/// UI thread and plans on a worker without holding the session.
pub fn find_candidates(s: &Session) -> FindSnapshot {
    let photos = s
        .catalog
        .photos()
        .filter_map(|p| {
            p.library_file().map(|f| FindCandidate {
                id: p.id,
                path: f.to_string(),
                size: p.file_size,
                hash: stored_hash(p).map(str::to_string),
                captured: p.captured.clone(),
            })
        })
        .collect();
    let sidecars = s.catalog.photos().filter_map(|p| Some((p.id, crate::sidecar::sidecar_to_compare(p)?))).collect();
    FindSnapshot { library: s.library_generation(), revision: s.catalog.revision, photos, sidecars, compared: s.compared_sidecars.clone() }
}

/// How a missing photo's file was recognised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchBy {
    /// Same name and size (and content, when the library knows its hash).
    Name,
    /// Renamed: same content hash (and size, when the library knows it).
    Content,
    /// The same path on another drive ([`plan_other_drives`]).
    Drive,
}

impl MatchBy {
    pub fn as_str(self) -> &'static str {
        match self {
            MatchBy::Name => "name",
            MatchBy::Content => "content",
            MatchBy::Drive => "drive",
        }
    }
}

/// A missing photo and the file found for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundFile {
    pub id: PhotoId,
    pub from: String,
    pub to: String,
    pub by: MatchBy,
    /// The file's content hash was read and is the one the library recorded. Without it (same name and size
    /// only) the file is not known to be the same, and relinking it drops the photo's remembered lens miss
    /// and the stored film recipe. When a plan is submitted later this is only a planning hint: recipes are
    /// invalidated rather than trusting it as current proof.
    pub verified: bool,
    // Only a pending worker match needs the value it actually checked.
    verified_hash: Option<String>,
}

/// A missing photo with several look-alike files (same name and size, no hash to tell them
/// apart), or one that a search which didn't see the whole folder can't be sure of
/// ([`FindPlan::incomplete`]): skipped, never guessed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbiguousFile {
    pub id: PhotoId,
    pub from: String,
    pub candidates: Vec<String>,
}

/// What Find Missing Photos found ([`plan_find_missing`]), before relinking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindPlan {
    /// Only worker plans carry a revision. Command results and explicit
    /// relink lists from older callers have none.
    pub snapshot_revision: Option<u64>,
    snapshot_library: Option<u64>,
    pub found: Vec<FoundFile>,
    /// In-scope photos that stay missing (the ambiguous ones included).
    pub missing: usize,
    pub ambiguous: Vec<AmbiguousFile>,
    /// Part of the folder couldn't be searched (a subfolder that can't be listed, a file whose size or
    /// content can't be read, more files than a walk looks at): a photo's file may be there, and so may a
    /// look-alike of a file that was found.
    pub incomplete: bool,
}

impl FindPlan {
    /// Note each found file that is beside the sidecar the photo had read (one folder under two paths). The photo's old
    /// folder can be on a drive that takes long to answer or never does, so the search asks and [`commit_find`] doesn't.
    fn compare_sidecars(&self, snapshot: &FindSnapshot) {
        let mut folders = crate::sidecar::SameFolders::default();
        let mut same = HashMap::new();
        for f in &self.found {
            // (at an unchanged path it needs no proof: [`crate::sidecar::sidecar_unread_after_search`])
            if let Some(read) = snapshot.sidecars.get(&f.id)
                && read.beside(&f.from) != read.beside(&f.to)
                && folders.same_sidecar(read, &f.from, &f.to)
                && let Some(seen) = read.beside(&f.to).and_then(|at| crate::sidecar::sidecar_stamp(&at))
            {
                same.insert(f.id, SameSidecar { from: f.from.clone(), to: f.to.clone(), ending: read.clone(), seen });
            }
        }
        let compared = ComparedSidecars { library: snapshot.library, revision: snapshot.revision, same };
        *snapshot.compared.lock().unwrap_or_else(PoisonError::into_inner) = compared;
    }

    /// `{found: [{id, from, to, by, verified}], missing, ambiguous: [{id, from, candidates}]}`, and
    /// `incomplete: true` when part of the folder couldn't be searched — the command's result.
    /// Snapshot fields and verified hashes travel only from a worker to the commit, never in a
    /// public command result. Compared sidecars are left out even there ([`ComparedSidecars`]).
    pub fn to_json(&self) -> Value {
        let found: Vec<Value> = self
            .found
            .iter()
            .map(|f| {
                let mut hit = json!({"id": f.id.0, "from": f.from, "to": f.to, "by": f.by.as_str(), "verified": f.verified});
                if self.snapshot_revision.is_some()
                    && let Some(hash) = &f.verified_hash
                {
                    hit["verifiedHash"] = json!(hash);
                }
                hit
            })
            .collect();
        let ambiguous: Vec<Value> = self.ambiguous.iter().map(|a| json!({"id": a.id.0, "from": a.from, "candidates": a.candidates})).collect();
        let mut result = json!({"found": found, "missing": self.missing, "ambiguous": ambiguous});
        if self.incomplete {
            result["incomplete"] = json!(true);
        }
        if let Some(revision) = self.snapshot_revision {
            result["snapshotRevision"] = json!(revision);
            if let Some(library) = self.snapshot_library {
                result["snapshotLibrary"] = json!(library);
            }
        }
        result
    }

    /// The inverse of [`FindPlan::to_json`] (entries it can't read are dropped).
    pub fn from_json(v: &Value) -> FindPlan {
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let found = list("found")
            .iter()
            .filter_map(|f| {
                let by = match f.get("by").and_then(Value::as_str) {
                    Some("content") => MatchBy::Content,
                    Some("drive") => MatchBy::Drive,
                    _ => MatchBy::Name,
                };
                Some(FoundFile {
                    id: PhotoId(f.get("id")?.as_u64()?),
                    from: str_param(f, "from")?.to_string(),
                    to: str_param(f, "to")?.to_string(),
                    by,
                    // (not said: not known to be the same file)
                    verified: f.get("verified").and_then(Value::as_bool).unwrap_or(false),
                    verified_hash: str_param(f, "verifiedHash").map(str::to_owned),
                })
            })
            .collect();
        let ambiguous = list("ambiguous")
            .iter()
            .filter_map(|a| {
                let candidates = a.get("candidates")?.as_array()?.iter().filter_map(|c| c.as_str().map(str::to_string)).collect();
                Some(AmbiguousFile { id: PhotoId(a.get("id")?.as_u64()?), from: str_param(a, "from")?.to_string(), candidates })
            })
            .collect();
        let missing = v.get("missing").and_then(Value::as_u64).map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
        FindPlan {
            snapshot_library: v.get("snapshotLibrary").and_then(Value::as_u64),
            snapshot_revision: v.get("snapshotRevision").and_then(Value::as_u64),
            found,
            missing,
            ambiguous,
            incomplete: v.get("incomplete").and_then(Value::as_bool).unwrap_or(false),
        }
    }
}

/// How Find Missing compares file names: the part after the last `/` or `\`, in lower case. A
/// library made on Windows keeps Windows paths, whose `\` isn't a separator to `Path` on macOS or
/// Linux. Files on disk are named by the same rule, so a macOS or Linux file name that holds a
/// `\` (`a\b.jpg`) still meets its photo, and a `b.jpg` beside it makes that match ambiguous
/// rather than a guess. With no `a\b.jpg` there, such a photo may be found as `b.jpg`, if the
/// size on record agrees.
fn name_key(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or_default().to_lowercase()
}

/// The file-system half of Find Missing Photos: which `candidates` are gone, and which file in
/// `folder` (recursively) is each one's. Touches only the disk — never the session — so the app
/// runs it on a worker thread (walking a big folder on a network share and hashing look-alikes
/// takes a while) and relinks the result with `library.findMissing {found, missing, ambiguous}`.
///
/// Matching, per photo:
/// 1. a file with the same name ([`name_key`]: any letter case), the same size and the same
///    content hash;
/// 2. renamed: a file with the same content hash (and the same size, when one is on record; with
///    no size on record every file is read, but the hash alone confirms identity);
/// 3. without a hash to confirm (or the file was edited in place): the one file with the same
///    name and size. Several such files are ambiguous: the photo is skipped and reported in
///    `ambiguous`, never guessed (two cameras' `IMG_0001.CR3` of one size are different photos).
///    So is a single one when part of the folder couldn't be searched ([`FindPlan::incomplete`]):
///    another may be in that part.
///
/// Rules 1 and 2 run for every photo before rule 3: a file a photo's content confirms is that
/// photo's, even when another photo with the same name and no size or hash on record comes first
/// (camera file counters wrap, so an old and a new photo can share a name). Files that are already
/// some photo's original, or that another photo was just matched with, are not used.
pub fn plan_find_missing(snapshot: &FindSnapshot, folder: &str) -> std::result::Result<FindPlan, String> {
    plan_find_missing_until(snapshot, folder, &AtomicBool::new(false))
}

/// [`plan_find_missing`] that leaves the disk alone from its next step on, and fails, once `cancel` is set.
pub fn plan_find_missing_until(snapshot: &FindSnapshot, folder: &str, cancel: &AtomicBool) -> std::result::Result<FindPlan, String> {
    let stopped = || cancel.load(Ordering::Relaxed);
    let go_on = || if stopped() { Err(STOPPED.to_string()) } else { Ok(()) };
    go_on()?;
    if !Path::new(folder).is_dir() {
        return Err(format!("{folder}: not a folder"));
    }
    if cfg!(target_arch = "wasm32") {
        return Ok(FindPlan::default());
    }
    let candidates = &snapshot.photos;
    let mut plan = FindPlan { snapshot_library: Some(snapshot.library), snapshot_revision: Some(snapshot.revision), ..FindPlan::default() };
    let lost: Vec<&FindCandidate> = candidates.iter().filter(|c| !stopped() && !Path::new(&c.path).exists()).collect();
    go_on()?;
    if lost.is_empty() {
        return Ok(plan);
    }
    // the walk below skips the folders it can't list: a search that saw nothing must not end as "found 0"
    if let Err(e) = std::fs::read_dir(folder) {
        return Err(format!("{folder}: this folder couldn't be listed: {e}"));
    }
    let in_use: HashSet<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
    // file name (lower case) → candidate paths; size → paths (filled lazily)
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let walked = crate::walk::files_in_until(Path::new(folder), crate::walk::Limits::default(), crate::import::is_supported, cancel);
    go_on()?;
    // whether something in the folder went unseen: known in part now, and in part when a file's size or content is read
    let unseen = std::cell::Cell::new(walked.truncated || walked.unreadable > 0 || walked.inaccessible > 0 || walked.unexamined > 0);
    let mut files: Vec<String> = walked.files.iter().map(|f| f.to_string_lossy().into_owned()).filter(|f| !in_use.contains(f.as_str())).collect();
    // (names that aren't text can read the same: such a path counts once, not as two places for the photo)
    {
        let mut seen = HashSet::new();
        files.retain(|f| seen.insert(f.clone()));
    }
    for f in &files {
        let name = name_key(f);
        if !name.is_empty() {
            by_name.entry(name).or_default().push(f.clone());
        }
    }
    let mut by_size: Option<HashMap<u64, Vec<String>>> = None;
    let mut hashes: HashMap<String, Option<String>> = HashMap::new();
    let size_of = |f: &str| {
        if stopped() {
            return None;
        }
        match std::fs::metadata(f) {
            Ok(m) => Some(m.len()),
            // (a link to a file that is gone hides nothing)
            Err(e) => {
                unseen.set(unseen.get() || e.kind() != std::io::ErrorKind::NotFound);
                None
            }
        }
    };
    let mut hash_of = |f: &str| {
        let read = || {
            if stopped() {
                return None;
            }
            let hash = file_hash(f);
            if hash.is_none() && size_of(f).is_some() {
                unseen.set(true);
            }
            hash
        };
        hashes.entry(f.to_string()).or_insert_with(read).clone()
    };
    let mut used: HashSet<String> = HashSet::new();
    // 1 and 2 read the file's content and find the library's: they run for every photo before 3, so a
    // file that one photo's content confirms is never taken first by another photo's name alone (a
    // camera's file counter wraps, and an older photo of the same name may have no size or hash)
    let mut confirmed: Vec<Option<(String, MatchBy)>> = vec![None; lost.len()];
    for (c, slot) in lost.iter().zip(confirmed.iter_mut()) {
        go_on()?;
        let Some(h) = c.hash.as_deref() else { continue };
        let size = c.size;
        // 1. same name and size, confirmed by the content hash
        let mut hit: Option<(String, MatchBy)> = by_name
            .get(&name_key(&c.path))
            .and_then(|v| v.iter().find(|f| !used.contains(*f) && (size == 0 || size_of(f) == Some(size)) && hash_of(f).as_deref() == Some(h)))
            .map(|f| (f.clone(), MatchBy::Name));
        // 2. renamed: same content, and same size when one is on record
        if hit.is_none() {
            if size > 0 {
                let sizes = by_size.get_or_insert_with(|| {
                    let mut m: HashMap<u64, Vec<String>> = HashMap::new();
                    for f in &files {
                        if let Some(n) = size_of(f) {
                            m.entry(n).or_default().push(f.clone());
                        }
                    }
                    m
                });
                hit = sizes
                    .get(&size)
                    .and_then(|v| v.iter().find(|f| !used.contains(*f) && hash_of(f).as_deref() == Some(h)))
                    .map(|f| (f.clone(), MatchBy::Content));
            } else {
                hit = files.iter().find(|f| !used.contains(*f) && hash_of(f).as_deref() == Some(h)).map(|f| (f.clone(), MatchBy::Content));
            }
        }
        if let Some((path, _)) = &hit {
            used.insert(path.clone());
        }
        *slot = hit;
    }
    // every size 3 compares is read before it decides anything: one that can't be read makes the search incomplete
    // for every photo, those before it too
    let mut sizes: HashMap<&str, Option<u64>> = HashMap::new();
    for (c, _) in lost.iter().zip(&confirmed).filter(|(c, confirmed)| confirmed.is_none() && c.size > 0) {
        go_on()?;
        for f in by_name.get(&name_key(&c.path)).into_iter().flatten().filter(|f| !used.contains(*f)) {
            sizes.entry(f.as_str()).or_insert_with(|| size_of(f));
        }
    }
    for (c, confirmed) in lost.iter().zip(confirmed) {
        go_on()?;
        // (1 and 2 read the file's content and found the library's)
        let verified = confirmed.is_some();
        let mut hit = confirmed;
        // 3. same name and size only (no hash, or the file was edited in place): one candidate
        //    is taken, several are ambiguous and skipped rather than guessed. The bytes were not
        //    confirmed, so a stored film recipe must not be kept.
        if hit.is_none() {
            let size = c.size;
            let named: Vec<&String> = by_name
                .get(&name_key(&c.path))
                .map(|v| v.iter().filter(|f| !used.contains(*f) && (size == 0 || sizes.get(f.as_str()) == Some(&Some(size)))).collect())
                .unwrap_or_default();
            match named.as_slice() {
                // (when part of the folder couldn't be searched, another may be there: ambiguous too)
                [one] if !unseen.get() => hit = Some(((*one).clone(), MatchBy::Name)),
                [] => {}
                _ => {
                    plan.ambiguous.push(AmbiguousFile { id: c.id, from: c.path.clone(), candidates: named.iter().map(|f| (*f).clone()).collect() });
                    continue;
                }
            }
        }
        let Some((path, by)) = hit else { continue };
        used.insert(path.clone());
        plan.found.push(FoundFile {
            id: c.id,
            from: c.path.clone(),
            to: path,
            by,
            verified,
            verified_hash: if verified { c.hash.clone() } else { None },
        });
    }
    go_on()?;
    plan.compare_sidecars(snapshot);
    plan.missing = lost.len() - plan.found.len();
    plan.incomplete = unseen.get();
    go_on().map(|()| plan)
}

/// The error of a search that was stopped.
const STOPPED: &str = "the search was stopped";

/// The account's name, for the mounts under `/media/<user>` and `/run/media/<user>`: `USER`, else `LOGNAME`, else
/// the home folder's name (a session without `USER` would otherwise take `/media/<user>` for a disk).
fn account_name() -> Option<String> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    var("USER")
        .or_else(|| var("LOGNAME"))
        .or_else(|| var("HOME").and_then(|home| Path::new(&home).file_name().map(|n| n.to_string_lossy().into_owned())))
}

/// Where `path` starts on its drive, and the rest of it: a Windows drive (`D:\`, `D:/`), or a mount point
/// (`/Volumes/<name>`, `/mnt/<name>`, `/media/<name>`, `/media/<user>/<name>` and `/run/media/<user>/<name>`,
/// `user` being the account's name), whether or not that drive is there now. `None` for other paths, and for a
/// drive root itself (no rest).
pub fn split_volume<'a>(path: &'a str, user: Option<&str>) -> Option<(&'a str, &'a str)> {
    let b = path.as_bytes();
    if b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
        return Some((&path[..3], &path[3..]));
    }
    let parts: Vec<&str> = path.split('/').collect();
    // the number of leading components (after the empty one before the first `/`) that make the mount point
    let depth = match parts.get(1).copied() {
        Some("Volumes" | "mnt") => 2,
        Some("media") if user.is_some_and(|u| parts.get(2) == Some(&u)) => 3,
        Some("media") => 2,
        Some("run") if parts.get(2) == Some(&"media") => 4,
        _ => return None,
    };
    if !parts.first().is_some_and(|p| p.is_empty()) || parts.len() <= depth + 1 || parts[1..=depth].iter().any(|p| p.is_empty()) {
        return None;
    }
    let root_len: usize = parts[..=depth].iter().map(|p| p.len() + 1).sum::<usize>() - 1;
    let rest = &path[root_len + 1..];
    (!rest.is_empty()).then_some((&path[..root_len], rest))
}

/// The drives there are now, to look for missing files on ([`plan_other_drives`]): on Windows the drive letters
/// C: to Z: that exist, probed without the system's "No Disk" dialog for a drive with no medium in it
/// ([`lightcraft_sysmem::quiet_drive_errors`]); on macOS the volumes under `/Volumes`; elsewhere the mounts under
/// `/media/<user>`, `/run/media/<user>`, `/media` and `/mnt`. Once `cancel` is set no more of them are probed.
pub fn drive_roots(cancel: &AtomicBool) -> Vec<String> {
    use crate::walk::unless_stopped;
    let stopped = || cancel.load(Ordering::Relaxed);
    let mut roots = Vec::new();
    if cfg!(windows) {
        return lightcraft_sysmem::quiet_drive_errors(|| {
            unless_stopped('C'..='Z', stopped).map(|letter| format!("{letter}:\\")).filter(|root| Path::new(root).is_dir()).collect()
        });
    }
    let user = account_name();
    let parents: Vec<String> = if cfg!(target_os = "macos") {
        vec!["/Volumes".into()]
    } else {
        let mut v = Vec::new();
        if let Some(u) = &user {
            v.push(format!("/media/{u}"));
            v.push(format!("/run/media/{u}"));
        }
        v.extend(["/media".to_string(), "/mnt".to_string()]);
        v
    };
    for parent in unless_stopped(parents, stopped) {
        let Ok(dir) = std::fs::read_dir(&parent) else { continue };
        for entry in unless_stopped(dir, stopped).flatten() {
            let path = entry.path();
            // `/media/<user>` is a parent of mounts, not a mount
            let user_dir = parent == "/media" && user.as_deref().is_some_and(|u| entry.file_name() == u);
            if !user_dir && path.is_dir() {
                roots.push(path.to_string_lossy().to_string());
            }
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

/// `rest` (a path below a drive, as [`split_volume`] gives it) on drive `root`, with the separators `root` uses.
fn on_drive(root: &str, rest: &str) -> String {
    let windows = root.len() >= 2 && root.as_bytes()[1] == b':' && root.as_bytes()[0].is_ascii_alphabetic();
    let rest = if windows { rest.replace('/', "\\") } else { rest.replace('\\', "/") };
    let sep = if windows { "\\" } else { "/" };
    format!("{}{sep}{rest}", root.trim_end_matches(['\\', '/']))
}

/// Whether `path` starts with a Windows drive (`D:\`, `d:/`).
fn windows_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')
}

/// Whether drive roots `a` and `b` are the same drive: Windows drive letters in any case, mount points exactly
/// (`/media/Photos` and `/media/photos` are two disks).
fn same_root(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim_end_matches(['\\', '/']), b.trim_end_matches(['\\', '/']));
    if windows_drive(a) && windows_drive(b) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// The key two spellings of one file share: a Windows path (`E:/Photos/a.ARW`, `e:\photos\a.arw`) in one case
/// with `\`; any other path as it is.
pub fn path_key(path: &str) -> String {
    if windows_drive(path) { path.replace('/', "\\").to_lowercase() } else { path.to_string() }
}

/// The seconds of a capture time (`2024-05-01T12:34:56.78`, `2024:05:01 12:34:56`…) as its 14 digits; `None` when it
/// doesn't hold a date and a time to the second.
fn capture_key(t: &str) -> Option<String> {
    let digits: String = t.chars().filter(char::is_ascii_digit).take(14).collect();
    (digits.len() == 14).then_some(digits)
}

/// How many bytes of a file [`file_capture_time`] reads: a raw's or JPEG's Exif sits at its start.
const CAPTURE_PREFIX: u64 = 512 * 1024;

/// When the file at `path` was taken, from the Exif at its start ([`CAPTURE_PREFIX`] bytes are read, never the
/// whole file); `None` when it can't be read there.
pub fn file_capture_time(path: &str) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(CAPTURE_PREFIX).read_to_end(&mut bytes).ok()?;
    let m = match lightcraft_meta::embedded(&bytes).exif {
        Some(e) => lightcraft_meta::read_exif(&e),
        None => lightcraft_meta::read_exif(&bytes),
    };
    m.capture_time.map(|d| d.to_iso())
}

/// What [`plan_other_drives_with`] asks of the disk.
pub struct DriveIo<'a> {
    pub exists: &'a dyn Fn(&str) -> bool,
    pub is_file: &'a dyn Fn(&str) -> bool,
    pub size: &'a dyn Fn(&str) -> Option<u64>,
    pub captured: &'a dyn Fn(&str) -> Option<String>,
    pub hash: &'a dyn Fn(&str) -> Option<String>,
}

/// Find Missing Photos on other drives: each missing photo's file looked for at the same path on every other
/// drive in `roots` ([`split_volume`], [`drive_roots`]), so a library whose drive letter or mount changed, or that
/// has its photos on a copy of the drive, finds them without walking any folder. A file found there is another
/// photo, and skipped, when
/// 1. its size isn't the one on record (when there is one);
/// 2. with `verify_hash`, its content hash isn't the one on record (when the library knows one; the whole file is
///    read).
///
/// What remains is taken only on positive evidence that it is this photo: the content hash confirmed, or a size
/// on record and a capture time known on both sides that both match (the time it was taken, read from its first
/// [`CAPTURE_PREFIX`] bytes, to the second). A file without that evidence (no size or capture time to compare, a
/// capture time that differs, no hash) is reported in `ambiguous` for the user to confirm, never relinked by
/// itself; a confirmed hash wins over a capture time edited since.
/// Found on several drives, a file whose hash confirms it everywhere is taken from the first; otherwise the photo
/// is ambiguous too.
///
/// Files that are already some photo's original (in any spelling, [`path_key`]), or that another photo was just
/// matched with, are not used. With `only` (keys of [`path_key`]), just the missing photos at those paths are
/// looked for (after a Lightroom import, the originals it couldn't find); the files every photo uses still count.
/// Touches only the disk, so the app runs it on a worker thread and relinks with `library.findMissing {found, …}`.
///
/// The plan carries `snapshot`'s library and catalog revision, so relinking it checks that neither changed in a
/// way that matters ([`commit_find`]). Once `cancel` is set the disk is left alone, and the plan means nothing.
pub fn plan_other_drives(
    snapshot: &FindSnapshot,
    roots: &[String],
    verify_hash: bool,
    only: Option<&HashSet<String>>,
    cancel: &AtomicBool,
) -> FindPlan {
    let mut plan = FindPlan { snapshot_library: Some(snapshot.library), snapshot_revision: Some(snapshot.revision), ..FindPlan::default() };
    if cfg!(target_arch = "wasm32") {
        return plan;
    }
    let user = account_name();
    let stopped = || cancel.load(Ordering::Relaxed);
    let io = DriveIo {
        exists: &|f| stopped() || Path::new(f).exists(),
        is_file: &|f| !stopped() && Path::new(f).is_file(),
        size: &|f| if stopped() { None } else { std::fs::metadata(f).map(|m| m.len()).ok() },
        captured: &|f| if stopped() { None } else { file_capture_time(f) },
        hash: &|f| if stopped() { None } else { file_hash(f) },
    };
    // (a missing photo's own path, or a drive, may be a card reader with no card in it: no "No Disk" dialog)
    let found = lightcraft_sysmem::quiet_drive_errors(|| {
        let found = plan_other_drives_with(&snapshot.photos, roots, verify_hash, only, user.as_deref(), &io);
        found.compare_sidecars(snapshot);
        found
    });
    (plan.found, plan.missing, plan.ambiguous) = (found.found, found.missing, found.ambiguous);
    plan
}

/// [`plan_other_drives`] with the disk and the account's name supplied (tests use a pretend disk).
pub fn plan_other_drives_with(
    candidates: &[FindCandidate],
    roots: &[String],
    verify_hash: bool,
    only: Option<&HashSet<String>>,
    user: Option<&str>,
    io: &DriveIo<'_>,
) -> FindPlan {
    let lost: Vec<&FindCandidate> =
        candidates.iter().filter(|c| only.is_none_or(|o| o.contains(&path_key(&c.path))) && !(io.exists)(&c.path)).collect();
    let in_use: HashSet<String> = candidates.iter().map(|c| path_key(&c.path)).collect();
    let mut used: HashSet<String> = HashSet::new();
    let mut plan = FindPlan::default();
    for c in &lost {
        let Some((root, rest)) = split_volume(&c.path, user) else { continue };
        let want_time = c.captured.as_deref().and_then(capture_key);
        let hash = c.hash.as_deref().filter(|_| verify_hash);
        let mut hits: Vec<Hit> = Vec::new();
        for r in roots {
            if same_root(r, root) {
                continue;
            }
            let file = on_drive(r, rest);
            let key = path_key(&file);
            if in_use.contains(&key) || used.contains(&key) || !(io.is_file)(&file) {
                continue;
            }
            // 1. a size on record must match
            let size_known = c.size > 0;
            if size_known && (io.size)(&file) != Some(c.size) {
                continue;
            }
            // 2. the content hash on record, when asked for and known, must match: it decides even when the capture
            //    times differ (one edited since)
            let hashed = match hash {
                Some(h) if (io.hash)(&file).as_deref() != Some(h) => continue,
                Some(_) => true,
                None => false,
            };
            // 3. otherwise a size and a capture time known on both sides must match, to the second; a file of
            //    another time isn't taken, but left for the user to confirm
            //    (read only when it can decide: the file isn't hashed, and a size and a time are on record)
            let time_matches = !hashed
                && size_known
                && want_time.as_ref().is_some_and(|want| (io.captured)(&file).as_deref().and_then(capture_key).as_ref() == Some(want));
            hits.push(Hit { file, proven: hashed || time_matches, hashed });
        }
        let pick = match hits.as_slice() {
            [] => None,
            [one] if one.proven => Some((one.file.clone(), one.hashed)),
            // identical copies on several drives: the hash confirms each, take the first
            [first, ..] if hits.len() > 1 && hits.iter().all(|h| h.hashed) => Some((first.file.clone(), true)),
            // without positive evidence, or several unconfirmed: for the user to confirm, never guessed
            _ => {
                plan.ambiguous.push(AmbiguousFile { id: c.id, from: c.path.clone(), candidates: hits.into_iter().map(|h| h.file).collect() });
                continue;
            }
        };
        if let Some((to, hashed)) = pick {
            used.insert(path_key(&to));
            // (a hash read and confirmed is the content's proof: kept, like a folder search's, should the library
            // change before the relink)
            let verified_hash = if hashed { c.hash.clone() } else { None };
            plan.found.push(FoundFile { id: c.id, from: c.path.clone(), to, by: MatchBy::Drive, verified: hashed, verified_hash });
        }
    }
    plan.missing = lost.len() - plan.found.len();
    plan
}

/// A file at a missing photo's path on another drive that passed every check it could be put to: `proven` when
/// the hash, or both a size and a capture time, say it is this photo; `hashed` when the hash did.
struct Hit {
    file: String,
    proven: bool,
    hashed: bool,
}

/// The `paths` of a `findMissingOnOtherDrives` request, as [`path_key`]s (`None`: every missing photo). Anything
/// but an array of paths is refused, never read as every photo or as none.
pub fn only_paths(p: &Value) -> std::result::Result<Option<HashSet<String>>, String> {
    match p.get("paths") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(path_key).ok_or_else(|| format!("`paths` must hold file paths, not {v}")))
            .collect::<std::result::Result<HashSet<_>, _>>()
            .map(Some),
        Some(other) => Err(format!("`paths` must be an array of file paths, not {other}")),
    }
}

/// The `hash` of a `findMissingOnOtherDrives` request (`default` when absent); anything but true or false is refused.
pub fn hash_param(p: &Value, default: bool) -> std::result::Result<bool, String> {
    match p.get("hash") {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(other) => Err(format!("`hash` must be true or false, not {other}")),
    }
}

/// `library.findMissingOnOtherDrives {hash?, paths?}`: [`plan_other_drives`] over [`drive_roots`], relinked in one undo step.
fn find_missing_on_other_drives(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.findMissingOnOtherDrives";
    s.refuse_while_trashing(C)?;
    let verify_hash = hash_param(p, true).map_err(|e| bad(C, e))?;
    let only = only_paths(p).map_err(|e| bad(C, e))?;
    let cancel = AtomicBool::new(false);
    let plan = plan_other_drives(&find_candidates(s), &drive_roots(&cancel), verify_hash, only.as_ref(), &cancel);
    commit_find(s, plan, true, C)
}

/// Relink what [`plan_find_missing`] found, in one undoable step, re-checked against the
/// catalog as it is now (the search may have run on a worker while the library changed): a
/// photo that no longer points at the path it was missing from (relinked, removed) is left
/// alone, and a file that is now some photo's original — or that the plan names twice — is not
/// used (that photo stays missing). `missing` is the plan's count, corrected for what changed
/// among the photos the plan names. A synchronous search keeps a recipe when the plan verified the
/// file's hash and the photo still stores that hash (no file is read again); submitted plans
/// invalidate recipes without reading whole files on the UI thread. Like `photo.relink`, it is
/// refused (as command `c`) while Move Files to Trash is at work, before anything is checked:
/// a photo must not be pointed at a file that run is about to move.
fn commit_find(s: &mut Session, plan: FindPlan, verify_recipes: bool, c: &str) -> Result<Value> {
    s.refuse_while_trashing(c)?;
    if plan.snapshot_library.is_some_and(|library| library != s.library_generation()) {
        return Err(bad("library.findMissing", "another library was opened before the search ended"));
    }
    let compared = ComparedSidecars::take_for(&s.compared_sidecars, &plan);
    let still_at = |cat: &Catalog, id: PhotoId, from: &str| cat.photo(id).and_then(|p| p.library_file()) == Some(from);
    // A fallback depends on *every* missing photo having had first pick by
    // content. Undo can restore another photo's missing path without changing
    // either endpoint of this match. If that pass may be stale, leave the
    // fallback for a new search.
    let stale = plan.snapshot_revision.is_some_and(|revision| {
        revision != s.catalog.revision
            // Only photo changes matter. Album edits and browsing a Local
            // folder invalidate catalog-wide tallies but leave these claims intact.
            && s.catalog.photos_changed_since(revision, Aspects::FILE.with(Aspects::PRESENCE)).is_none_or(|ids| !ids.is_empty())
    });
    let mut in_use: HashSet<String> = candidates(&s.catalog).iter().map(|c| path_key(c)).collect();
    let mut found = Vec::new();
    let mut missing = plan.missing;
    for mut f in plan.found {
        if !still_at(&s.catalog, f.id, &f.from) {
            continue;
        }
        // Reload or Undo may have changed even the recorded hash at the
        // same path. The worker verified that previous value only.
        let still_verified =
            || f.verified && f.verified_hash.as_deref().is_some_and(|hash| s.catalog.photo(f.id).and_then(|photo| stored_hash(photo)) == Some(hash));
        if (stale && !still_verified()) || in_use.contains(&path_key(&f.to)) {
            missing = missing.saturating_add(1);
            continue;
        }
        // A synchronous command built the plan in this very call, so the hash the plan verified is
        // trusted: the match stays verified only while the photo still stores it. No file is read
        // again. The UI submits a worker's plan on its drawing thread, where the flag is only a
        // hint: it must invalidate recipes instead.
        if verify_recipes {
            // `still_verified` holds `f.verified` and compares the plan's `verified_hash` with
            // this photo's stored hash: a match the plan never verified stays unverified.
            let verified = f.verified && still_verified();
            f.verified = verified;
        }
        in_use.insert(path_key(&f.to));
        found.push(f);
    }
    let planned = plan.ambiguous.len();
    let ambiguous: Vec<AmbiguousFile> = plan.ambiguous.into_iter().filter(|a| still_at(&s.catalog, a.id, &a.from)).collect();
    // ambiguous photos relinked meanwhile aren't missing any more
    missing = missing.saturating_sub(planned - ambiguous.len());
    if !found.is_empty() {
        // (the app relinks on its drawing thread: only what the search compared, no look at any folder. By the records as
        // the search saw them, before what it found of the sidecars is noted)
        let unread = |f: &FoundFile| {
            let same = compared.get(&f.id).filter(|same| same.is_of(f)).map(|same| &same.ending);
            crate::sidecar::sidecar_unread_after_search(s.catalog.photo(f.id)?, &f.to, same)
        };
        let mut unread: Vec<Option<Op>> = found.iter().map(unread).collect();
        note_found_sidecars(s, &found, &compared)?;
        let mut ops: Vec<Op> = Vec::new();
        for (f, unread) in found.iter().zip(&mut unread) {
            ops.push(relink_op(f.id, &f.to));
            ops.extend(unread.take());
            // A submitted plan's verified flag is only a planning hint, not proof of current contents.
            // The Info panel reads invalidated recipes on its worker, and undo restores them.
            // A DNG a conversion wrote has no MakerNote to read the recipe back from: that one is kept.
            if (!verify_recipes || !f.verified)
                && let Some(ph) = s.catalog.photo(f.id)
                && !convert::converted_dng(&s.catalog, ph)
            {
                ops.extend(crate::cmd::convert::forget_fuji_recipe_op(ph));
            }
        }
        // a file found by name and size alone is not known to be the one a lens lookup remembered finding nothing
        // in ([`lightcraft_catalog::Photo::lens_checked`]): the photos that refer to it are looked up again
        ops.extend(crate::cmd::convert::clear_lens_stamps(&s.catalog, found.iter().filter(|f| !f.verified).map(|f| f.id)));
        s.commit(FIND_LABEL, Op::Batch { ops })?;
        for f in &found {
            s.media.forget(f.id);
        }
    }
    Ok(FindPlan { found, missing, ambiguous, incomplete: plan.incomplete, ..FindPlan::default() }.to_json())
}

/// Keep what the search saw of the sidecars that the `found` photos had read, for the next save. Only the session knows it,
/// so the photo's record stops saying which sidecar was read: after a restart, what that one holds counts as unread.
/// Not part of the undo step: undone after a save, it would say again that a sidecar was read which that save found
/// replaced.
fn note_found_sidecars(s: &mut Session, found: &[FoundFile], compared: &HashMap<PhotoId, SameSidecar>) -> Result<()> {
    let mut ops = Vec::new();
    let mut seen = Vec::new();
    for f in found {
        let Some(same) = compared.get(&f.id).filter(|same| same.is_of(f)) else { continue };
        // (a photo saved since the search, or that read its other sidecar, keeps its record)
        if let Some(record) = s.catalog.photo(f.id).and_then(|p| crate::sidecar::record_without_read(p, &same.ending)) {
            ops.push(Op::SetSidecarReadProfile { id: f.id, profile: Some(record) });
            seen.push((f.id, FoundSidecar { endings: vec![same.ending.clone()], seen: vec![same.seen] }));
        }
    }
    if !ops.is_empty() {
        s.apply_system(Op::Batch { ops })?;
        s.found_sidecars.lock().unwrap_or_else(PoisonError::into_inner).extend(seen);
    }
    Ok(())
}

/// Search `folder` (recursively) for each missing photo's file ([`plan_find_missing`]) and
/// relink every match in one undoable step. With `found` instead (what a search on a worker
/// thread returned, as `{found, missing, ambiguous}`), only the relinking is done.
fn find_missing(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.findMissing";
    s.refuse_while_trashing(C)?;
    if p.get("found").is_some_and(Value::is_array) {
        // An explicit list without a stamp is supported. A damaged worker
        // stamp must never silently downgrade to such a list.
        let plan = FindPlan::from_json(p);
        if (p.get("snapshotRevision").is_some() || p.get("snapshotLibrary").is_some())
            && (plan.snapshot_revision.is_none() || plan.snapshot_library.is_none())
        {
            return Err(bad(C, "invalid search snapshot"));
        }
        return commit_find(s, plan, false, C);
    }
    let folder = str_param(p, "folder").ok_or_else(|| bad(C, "missing `folder`"))?;
    let plan = plan_find_missing(&find_candidates(s), folder).map_err(|e| bad(C, e))?;
    commit_find(s, plan, true, C)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "library.missing", "Missing Photos", [], None, "{} → [{id, path}] — photos whose original file isn't where the library expects it (every file is looked at: on a network share that takes minutes, so the desktop app, asked over its control channel, checks on a worker thread, with a row in the activity stack that can stop it, and answers when it is done)", always, |s, _| {
            Ok(missing_json(missing(s)))
        }),
        cmd!(
            "photo.relink",
            "Locate Photo",
            [],
            None,
            "{id?, path} — point a photo at its file's new location; the file's kind and type, white balance and lens profile follow it, and camera and lens names too when it is another file, except a lens name that a chosen lens profile gave, and the camera or lens (and its make) when the file names the film camera or film lens noted on the photo, its original or a virtual copy already at that file; the same bytes at a new place only fill empty names. A photo whose file was never read also gets its empty exposure, position and capture time from the file. A preview-only raw that decodes now is promoted once its old Smart Preview without decoder facts, if any, is replaced by a verified sensor one; when that fails the photo is relinked but stays preview-only (recheck it later). A chosen Smart Previews folder that can't be read does not hold the promotion back: a preview there without decoder facts is not used afterwards. Undo restores the earlier facts and never moves files → {id, path, warnings?: [why]}",
            always,
            relink
        ),
        cmd!(
            "library.findMissingOnOtherDrives",
            "Find Missing Photos on Other Drives",
            [],
            None,
            "{hash?, paths?} — relink every missing photo (with paths, only those at these paths) whose file is at the same path on another drive (another drive letter, or another mount under /Volumes, /media, /run/media or /mnt), on proof that it is that photo: a size on record must match, and then either its content hash (with hash, default true, when the library knows one; the whole file is read) or the capture time in its Exif must match the one on record; a file without that proof, or found unconfirmed on several drives, is not relinked but listed in ambiguous for the user to check → {found: [{id, from, to, by: drive, verified: the content hash matched}], missing, ambiguous: [{id, from, candidates}]}",
            always,
            find_missing_on_other_drives
        ),
        cmd!(
            "library.findMissing",
            "Find Missing Photos",
            [],
            None,
            "{folder} — relink every missing photo whose file is somewhere in the folder: same name and size (and content, when the library knows its hash), or — renamed — same size and content; or {found, missing, ambiguous} — relink what a search already found (the app searches on a worker thread; photos relinked meanwhile and files now in use are skipped) → {found: [{id, from, to, by: name|content, verified: the content hash matched}], missing, ambiguous: [{id, from, candidates}] (several same-name candidates and no hash to tell them apart: skipped), incomplete: true when part of the folder couldn't be searched (left out otherwise; a file with the same name and size but no matching hash is then listed in ambiguous, not relinked)}",
            always,
            find_missing
        ),
    ]
}

#[cfg(test)]
mod drive_tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn a_path_splits_into_its_drive_and_the_rest() {
        assert_eq!(split_volume(r"D:\Photos\2020\a.ARW", None), Some((r"D:\", r"Photos\2020\a.ARW")));
        assert_eq!(split_volume("e:/Photos/a.ARW", None), Some(("e:/", "Photos/a.ARW")));
        assert_eq!(split_volume("/Volumes/Archive/2020/a.ARW", None), Some(("/Volumes/Archive", "2020/a.ARW")));
        assert_eq!(split_volume("/mnt/backup/2020/a.ARW", None), Some(("/mnt/backup", "2020/a.ARW")));
        assert_eq!(split_volume("/media/john/Disk/2020/a.ARW", Some("john")), Some(("/media/john/Disk", "2020/a.ARW")));
        assert_eq!(split_volume("/media/Disk/2020/a.ARW", Some("john")), Some(("/media/Disk", "2020/a.ARW")));
        assert_eq!(split_volume("/run/media/john/Disk/a.ARW", Some("john")), Some(("/run/media/john/Disk", "a.ARW")));
        // not on a drive we know how to swap, or no file below the drive
        assert_eq!(split_volume("/home/john/a.ARW", Some("john")), None);
        assert_eq!(split_volume(r"D:\", None), None);
        assert_eq!(split_volume("/mnt/backup", None), None);
        assert_eq!(split_volume("relative/a.ARW", None), None);
    }

    #[test]
    fn the_rest_takes_the_new_drives_separators() {
        assert_eq!(on_drive(r"E:\", r"Photos\2020\a.ARW"), r"E:\Photos\2020\a.ARW");
        assert_eq!(on_drive("/media/john/Disk", r"Photos\2020\a.ARW"), "/media/john/Disk/Photos/2020/a.ARW");
        assert_eq!(on_drive(r"F:\", "Photos/a.ARW"), r"F:\Photos\a.ARW");
    }

    /// A pretend disk: files with a size, a capture time and a hash.
    struct Disk(HashMap<String, (u64, Option<&'static str>, &'static str)>);

    impl Disk {
        fn plan(&self, candidates: &[FindCandidate], roots: &[&str], verify_hash: bool) -> FindPlan {
            self.plan_only(candidates, roots, verify_hash, None)
        }

        fn plan_only(&self, candidates: &[FindCandidate], roots: &[&str], verify_hash: bool, only: Option<&[&str]>) -> FindPlan {
            let roots: Vec<String> = roots.iter().map(|r| r.to_string()).collect();
            let only: Option<HashSet<String>> = only.map(|o| o.iter().map(|p| path_key(p)).collect());
            let io = DriveIo {
                exists: &|f| self.0.contains_key(f),
                is_file: &|f| self.0.contains_key(f),
                size: &|f| self.0.get(f).map(|e| e.0),
                captured: &|f| self.0.get(f).and_then(|e| e.1.map(str::to_string)),
                hash: &|f| self.0.get(f).map(|e| e.2.to_string()),
            };
            plan_other_drives_with(candidates, &roots, verify_hash, only.as_ref(), Some("john"), &io)
        }
    }

    fn photo(id: u64, path: &str, size: u64, captured: Option<&str>, hash: Option<&str>) -> FindCandidate {
        FindCandidate { id: PhotoId(id), path: path.into(), size, hash: hash.map(str::to_string), captured: captured.map(str::to_string) }
    }

    #[test]
    fn a_missing_photo_is_found_at_the_same_path_on_another_drive() {
        let disk = Disk(HashMap::from([
            (r"E:\Photos\2020\a.ARW".to_string(), (100, Some("2020:05:01 10:00:00"), "h1")),
            (r"E:\Photos\2020\b.ARW".to_string(), (100, None, "h2")),
        ]));
        let lost =
            [photo(1, r"D:\Photos\2020\a.ARW", 100, Some("2020-05-01T10:00:00.12"), None), photo(2, r"D:\Photos\2020\b.ARW", 100, None, Some("h2"))];
        let plan = disk.plan(&lost, &[r"C:\", r"E:\"], true);
        assert_eq!(
            plan.found.iter().map(|f| (f.id.0, f.to.as_str(), f.by)).collect::<Vec<_>>(),
            [(1, r"E:\Photos\2020\a.ARW", MatchBy::Drive), (2, r"E:\Photos\2020\b.ARW", MatchBy::Drive)]
        );
        assert_eq!(plan.missing, 0);
    }

    #[test]
    fn the_search_can_be_limited_to_some_photos_and_still_respects_every_photos_files() {
        let disk = Disk(HashMap::from([
            (r"E:\Import\a.ARW".to_string(), (100, None, "ha")),
            (r"E:\Old\b.ARW".to_string(), (100, None, "hb")),
            (r"E:\Import\c.ARW".to_string(), (100, None, "hc")),
        ]));
        let photos = [
            photo(1, r"D:\Import\a.ARW", 100, None, Some("ha")),
            // missing before the import: not in the scope, so left alone
            photo(2, r"D:\Old\b.ARW", 100, None, Some("hb")),
            // in the scope, but its file on E: is another photo's original (outside the scope)
            photo(3, r"D:\Import\c.ARW", 100, None, Some("hc")),
            photo(4, r"E:\Import\c.ARW", 100, None, None),
        ];
        let plan = disk.plan_only(&photos, &[r"E:\"], true, Some(&[r"d:/import/a.arw", r"D:\Import\c.ARW"]));
        assert_eq!(plan.found.iter().map(|f| f.id.0).collect::<Vec<_>>(), [1]);
        assert_eq!(plan.missing, 1, "photo 3 stays missing; photo 2 wasn't looked for");
        assert_eq!(disk.plan_only(&photos, &[r"E:\"], true, Some(&[])).missing, 0, "an empty scope looks for nothing");
    }

    #[test]
    fn mount_points_differing_in_case_are_different_disks() {
        let disk = Disk(HashMap::from([("/media/john/photos/2020/a.ARW".to_string(), (100, None, "h1"))]));
        let lost = [photo(1, "/media/john/Photos/2020/a.ARW", 100, None, Some("h1"))];
        let plan = disk.plan(&lost, &["/media/john/photos"], true);
        assert_eq!(plan.found.iter().map(|f| f.to.as_str()).collect::<Vec<_>>(), ["/media/john/photos/2020/a.ARW"]);
        // a Windows drive letter in another case is the same drive, not another one
        let disk = Disk(HashMap::from([(r"d:\2020\a.ARW".to_string(), (100, None, "h1"))]));
        let plan = disk.plan(&[photo(1, r"D:\2020\a.ARW", 100, None, Some("h1"))], &[r"d:\"], true);
        assert!(plan.found.is_empty(), "{:?}", plan.found);
    }

    #[test]
    fn a_file_in_use_under_another_spelling_is_not_taken() {
        let disk = Disk(HashMap::from([(r"E:\Photos\a.ARW".to_string(), (100, None, "h1"))]));
        // photo 2 has the same file, written with forward slashes and in lower case
        let photos = [photo(1, r"D:\Photos\a.ARW", 100, None, Some("h1")), photo(2, "e:/photos/a.arw", 100, None, None)];
        let plan = disk.plan(&photos, &[r"E:\"], true);
        assert!(plan.found.is_empty(), "{:?}", plan.found);
    }

    #[test]
    fn an_unverified_file_at_the_same_path_stays_missing() {
        // nothing contradicts these files, but nothing proves they are the photos either: no hash, and a size or
        // a capture time missing on one side
        let disk = Disk(HashMap::from([
            (r"E:\Import\a.ARW".to_string(), (100, None, "h1")),
            (r"E:\Import\b.ARW".to_string(), (100, Some("2020:05:01 10:00:00"), "h2")),
            (r"E:\Import\c.ARW".to_string(), (100, None, "h3")),
        ]));
        let lost = [
            photo(1, r"D:\Import\a.ARW", 100, None, None),
            // no size on record
            photo(2, r"D:\Import\b.ARW", 0, Some("2020:05:01 10:00:00"), None),
            // the file has no capture time to compare
            photo(3, r"D:\Import\c.ARW", 100, Some("2020:05:01 10:00:00"), None),
        ];
        for verify_hash in [true, false] {
            let plan = disk.plan(&lost, &[r"E:\"], verify_hash);
            assert!(plan.found.is_empty(), "{:?}", plan.found);
            assert_eq!(plan.missing, 3);
            // offered for the user to confirm, with the file found
            assert_eq!(
                plan.ambiguous.iter().map(|a| (a.id.0, a.candidates.clone())).collect::<Vec<_>>(),
                [(1, vec![r"E:\Import\a.ARW".to_string()]), (2, vec![r"E:\Import\b.ARW".to_string()]), (3, vec![r"E:\Import\c.ARW".to_string()])]
            );
        }
    }

    #[test]
    fn another_photo_at_the_same_path_is_never_relinked() {
        // the same name, folder and size, but taken at another time (left for the user to confirm), or with
        // another content, or another size (skipped)
        let disk = Disk(HashMap::from([
            (r"E:\Import\DSC00001.ARW".to_string(), (100, Some("2019:01:01 09:00:00"), "other")),
            (r"E:\Import\DSC00002.ARW".to_string(), (100, Some("2020:05:01 10:00:02"), "other")),
            (r"E:\Import\DSC00003.ARW".to_string(), (101, None, "h3")),
        ]));
        let lost = [
            photo(1, r"D:\Import\DSC00001.ARW", 100, Some("2020:05:01 10:00:01"), None),
            photo(2, r"D:\Import\DSC00002.ARW", 100, Some("2020:05:01 10:00:02"), Some("h2")),
            photo(3, r"D:\Import\DSC00003.ARW", 100, None, None),
        ];
        let plan = disk.plan(&lost, &[r"E:\"], true);
        assert!(plan.found.is_empty(), "{:?}", plan.found);
        assert_eq!(plan.missing, 3);
        assert_eq!(plan.ambiguous.iter().map(|a| a.id.0).collect::<Vec<_>>(), [1], "another time: not sure");
        // with the full check off, the hash isn't read: only the size and the time decide
        let plan = disk.plan(&lost, &[r"E:\"], false);
        assert_eq!(plan.found.iter().map(|f| f.id.0).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn a_photo_whose_capture_time_was_edited_is_found_by_its_content() {
        let disk = Disk(HashMap::from([(r"E:\Import\a.ARW".to_string(), (100, Some("2020:05:01 10:00:00"), "h1"))]));
        // the library's capture time was corrected (a camera clock an hour off) after the import
        let lost = [photo(1, r"D:\Import\a.ARW", 100, Some("2020:05:01 11:00:00"), Some("h1"))];
        let plan = disk.plan(&lost, &[r"E:\"], true);
        assert_eq!(plan.found.iter().map(|f| f.id.0).collect::<Vec<_>>(), [1], "{plan:?}");
        // without the hash, another time is only a guess: for the user to confirm
        let plan = disk.plan(&lost, &[r"E:\"], false);
        assert!(plan.found.is_empty());
        assert_eq!(plan.ambiguous.iter().map(|a| a.id.0).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn copies_on_several_drives_are_taken_only_when_the_hash_confirms_them() {
        let disk = Disk(HashMap::from([
            (r"E:\Photos\a.ARW".to_string(), (100, None, "h1")),
            (r"F:\Photos\a.ARW".to_string(), (100, None, "h1")),
            (r"E:\Photos\b.ARW".to_string(), (100, None, "x")),
            (r"F:\Photos\b.ARW".to_string(), (100, None, "y")),
        ]));
        let lost = [photo(1, r"D:\Photos\a.ARW", 100, None, Some("h1")), photo(2, r"D:\Photos\b.ARW", 100, None, None)];
        let plan = disk.plan(&lost, &[r"E:\", r"F:\"], true);
        assert_eq!(plan.found.iter().map(|f| (f.id.0, f.to.as_str())).collect::<Vec<_>>(), [(1, r"E:\Photos\a.ARW")]);
        assert_eq!(plan.ambiguous.iter().map(|a| a.id.0).collect::<Vec<_>>(), [2], "two unconfirmed look-alikes: skipped, never guessed");
        assert_eq!(plan.missing, 1);
    }

    #[test]
    fn a_library_from_windows_finds_its_photos_on_a_linux_mount() {
        let disk = Disk(HashMap::from([("/media/john/Photos/2020/a.ARW".to_string(), (100, None, "h"))]));
        let plan = disk.plan(&[photo(1, r"D:\2020\a.ARW", 100, None, Some("h"))], &["/media/john/Photos"], true);
        assert_eq!(plan.found.iter().map(|f| f.to.as_str()).collect::<Vec<_>>(), ["/media/john/Photos/2020/a.ARW"]);
    }

    #[test]
    fn photos_still_there_and_files_in_use_are_not_touched() {
        let disk = Disk(HashMap::from([
            (r"D:\Photos\here.ARW".to_string(), (100, None, "h")),
            (r"E:\Photos\here.ARW".to_string(), (100, None, "h")),
            (r"E:\Photos\taken.ARW".to_string(), (100, None, "t")),
        ]));
        let photos = [
            photo(1, r"D:\Photos\here.ARW", 100, None, None),
            // another photo already points at E:'s file
            photo(2, r"E:\Photos\taken.ARW", 100, None, None),
            photo(3, r"D:\Photos\taken.ARW", 100, None, Some("t")),
        ];
        let plan = disk.plan(&photos, &[r"D:\", r"E:\"], true);
        assert!(plan.found.is_empty(), "{:?}", plan.found);
        assert_eq!(plan.missing, 1);
    }

    #[test]
    fn a_drive_match_round_trips_through_the_plan_the_app_hands_back() {
        let plan = FindPlan {
            found: vec![FoundFile {
                id: PhotoId(7),
                from: r"D:\a.ARW".into(),
                to: r"E:\a.ARW".into(),
                by: MatchBy::Drive,
                verified: false,
                verified_hash: None,
            }],
            missing: 2,
            ambiguous: Vec::new(),
            ..FindPlan::default()
        };
        assert_eq!(FindPlan::from_json(&plan.to_json()), plan);
    }

    /// The capture time costs a read of the file's start: it is read only for a file it can prove, not for one the
    /// hash proved or a photo without a capture time on record.
    #[test]
    fn the_capture_time_is_read_only_when_it_can_decide() {
        let disk = Disk(HashMap::from([
            (r"E:\a.ARW".to_string(), (100, Some("2020:05:01 10:00:00"), "h1")),
            (r"E:\b.ARW".to_string(), (100, Some("2020:05:01 10:00:00"), "h2")),
            (r"E:\c.ARW".to_string(), (100, Some("2020:05:01 10:00:00"), "h3")),
        ]));
        let read = std::cell::RefCell::new(Vec::new());
        let io = DriveIo {
            exists: &|f| disk.0.contains_key(f),
            is_file: &|f| disk.0.contains_key(f),
            size: &|f| disk.0.get(f).map(|e| e.0),
            captured: &|f| {
                read.borrow_mut().push(f.to_string());
                disk.0.get(f).and_then(|e| e.1.map(str::to_string))
            },
            hash: &|f| disk.0.get(f).map(|e| e.2.to_string()),
        };
        let photos = [
            photo(1, r"D:\a.ARW", 100, Some("2020-05-01T10:00:00"), Some("h1")),
            photo(2, r"D:\b.ARW", 100, None, None),
            photo(3, r"D:\c.ARW", 100, Some("2020-05-01T10:00:00"), None),
        ];
        let plan = plan_other_drives_with(&photos, &[r"E:\".to_string()], true, None, None, &io);
        assert_eq!(read.borrow().as_slice(), [r"E:\c.ARW"]);
        assert_eq!(plan.found.iter().map(|f| f.id.0).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(plan.ambiguous.iter().map(|a| a.id.0).collect::<Vec<_>>(), [2]);
    }

    /// `paths` that aren't an array of paths, or a `hash` that isn't true or false, are refused: never read as
    /// every missing photo, as none, or as the default.
    #[test]
    fn malformed_parameters_are_refused() {
        let mut s = Session::new();
        for p in [json!({"paths": r"D:\a.ARW"}), json!({"paths": [1]}), json!({"hash": "false"})] {
            let r = s.execute("library.findMissingOnOtherDrives", &p);
            assert!(r.is_err(), "{p}: {r:?}");
        }
        assert!(s.execute("library.findMissingOnOtherDrives", &json!({"paths": [], "hash": false})).is_ok());
    }

    #[test]
    fn the_capture_time_is_read_from_the_files_start() {
        // a real file: a TIFF-based raw's Exif, followed by more data than is read
        let dir = std::env::temp_dir().join(format!("lc-drives-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.ARW");
        let mut bytes = lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
            capture_time: lightcraft_meta::DateTime::parse_iso("2021-06-07T08:09:10"),
            ..Default::default()
        });
        bytes.resize(bytes.len() + 2 * CAPTURE_PREFIX as usize, 0);
        std::fs::write(&path, &bytes).unwrap();
        let t = file_capture_time(&path.to_string_lossy());
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(t.as_deref().and_then(capture_key).as_deref(), Some("20210607080910"), "{t:?}");
    }
}
