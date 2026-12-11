//! Convert to DNG: a raw photo's original is re-encoded as a lossless DNG (its develop settings
//! embedded as XMP) next to it, and the photo is relinked to the DNG. The original stays on
//! disk; undo relinks the photo to it.

use std::path::Path;

use lightcraft_catalog::{MediaKind, Op, Source};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, has_active, has_selection};
use crate::{Result, Session};

/// `<stem>.dng`, then `<stem>-2.dng`, `<stem>-3.dng`… next to `path`.
fn dng_names(path: &str) -> impl Iterator<Item = std::path::PathBuf> {
    let p = Path::new(path);
    let dir = p.parent().unwrap_or(Path::new("")).to_path_buf();
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into());
    (1u64..).map(move |n| if n == 1 { dir.join(format!("{stem}.dng")) } else { dir.join(format!("{stem}-{n}.dng")) })
}

/// Write the DNG for raw file `path` (develop settings in `packet`) next to it under a free name;
/// returns the new path. An empty `packet` writes no XMP.
///
/// The DNG is checked before anyone relies on it (Convert to DNG relinks the photo to it, Copy as
/// DNG deletes the raw copy): the encoded file must decode to the same raw data, and it is
/// written to a temp file, synced, read back identical and only then given its name — never
/// replacing an existing file. On any failure no DNG is left behind and the raw stays in use.
pub(crate) fn write_dng_for(s: &Session, path: &str, packet: String) -> std::result::Result<String, String> {
    write_dng_with(s.media.file_bytes.as_ref(), path, packet)
}

/// [`write_dng_for`] without the session (imports convert on a worker thread).
pub(crate) fn write_dng_with(file_bytes: Option<&crate::merge::ByteReader>, path: &str, packet: String) -> std::result::Result<String, String> {
    let bytes = match file_bytes {
        Some(r) => r(path)?,
        None => std::fs::read(path).map_err(|e| format!("{path}: {e}"))?,
    };
    let mut raw = lightcraft_raw::decode(&bytes).map_err(|e| format!("{path}: {e}"))?;
    crate::camera_preview::with_starting_colour(&mut raw, &bytes);
    drop(bytes);
    let dng = lightcraft_raw::write_dng(&raw, &lightcraft_raw::DngWriteOptions { xmp: (!packet.is_empty()).then_some(packet), ..Default::default() })
        .map_err(|e| e.to_string())?;
    let back = lightcraft_raw::decode(&dng).map_err(|e| format!("{path}: the DNG written for it doesn't decode ({e}); the raw is kept"))?;
    let same = match (&back.data, &raw.data) {
        (lightcraft_raw::RawData::U16(a), lightcraft_raw::RawData::U16(b)) => a == b,
        (lightcraft_raw::RawData::F32(a), lightcraft_raw::RawData::F32(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        _ => false,
    };
    if (back.width, back.height, back.cpp) != (raw.width, raw.height, raw.cpp) || !same {
        return Err(format!("{path}: the DNG written for it doesn't hold the same raw data; the raw is kept"));
    }
    drop((raw, back));
    let out = lightcraft_catalog::safe_file::write_new_unique(&mut dng_names(path), &dng)
        .map_err(|e| format!("{path}: could not write its DNG ({e}); the raw is kept"))?;
    Ok(out.to_string_lossy().to_string())
}

fn convert(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.convertToDng";
    let ids = s.targets(p)?;
    let mut ops = Vec::new();
    let mut converted = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let Some(ph) = s.catalog.photo(id).cloned() else { continue };
        let Source::File { path } = &ph.source else {
            skipped.push(json!([id.0, "not a file"]));
            continue;
        };
        if ph.kind != MediaKind::Raw || ph.format.eq_ignore_ascii_case("DNG") || ph.copy_of.is_some() {
            skipped.push(json!([
                id.0,
                if ph.kind != MediaKind::Raw {
                    "not a raw photo"
                } else if ph.copy_of.is_some() {
                    "a virtual copy"
                } else {
                    "already a DNG"
                }
            ]));
            continue;
        }
        let packet = crate::sidecar::sidecar_packet(&ph, &s.catalog);
        match write_dng_for(s, path, packet) {
            Ok(out) => {
                let file_name = Path::new(&out).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                // the DNG's length, not the raw's, is on record: a folder scan compares the file on disk with it
                let dng_size = std::fs::metadata(&out).map(|m| m.len()).ok();
                // virtual copies of this photo follow it to the DNG
                let mut relinked = Vec::new();
                for c in s.catalog.photos().filter(|c| c.copy_of == Some(id)) {
                    relinked.push(c.id);
                    ops.push(Op::Relink {
                        id: c.id,
                        file_name: file_name.clone(),
                        source: Source::File { path: out.clone() },
                        format: Some("DNG".into()),
                    });
                    ops.extend(dng_size.and_then(|n| size_op(c, n)));
                }
                ops.push(Op::Relink { id, file_name, source: Source::File { path: out.clone() }, format: Some("DNG".into()) });
                ops.extend(dng_size.and_then(|n| size_op(&ph, n)));
                relinked.push(id);
                // the DNG is another file than the one a lens lookup remembered finding nothing in (the decode the
                // lookup reads may differ): the photos pointed at it are looked up again
                ops.extend(clear_lens_stamps(&s.catalog, relinked));
                converted.push(json!({"id": id.0, "path": out, "original": path}));
            }
            Err(e) => skipped.push(json!([id.0, e])),
        }
    }
    if !ops.is_empty() {
        let n = converted.len();
        s.commit(&format!("Convert {n} Photo{} to DNG", if n == 1 { "" } else { "s" }), Op::Batch { ops }).map_err(|e| bad(C, e.to_string()))?;
    }
    Ok(json!({"converted": converted, "skipped": skipped}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "photo.convertToDng",
        "Convert to DNG",
        ["Photo"],
        None,
        "{ids?} — write each raw photo as a lossless DNG next to it (settings embedded) and relink the photo to it; originals are kept → {converted: [{id, path, original}], skipped}",
        has_selection,
        convert
    )]
}

/// Edit in an external editor, the engine half: render the photo with its edits as a 16-bit
/// TIFF (or PSD, or 8-bit) next to the original (`<name>-Edit.tif`, never overwriting), add it to
/// the library and stack it on top of the original. The host opens the file in the editor.
fn edit_external(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.editExternal";
    let mut ids = s.targets(p)?;
    ids.dedup();
    if ids.is_empty() {
        return Err(bad(C, "no active photo"));
    }
    if ids.len() > MAX_EDIT_COPIES {
        return Err(bad(C, format!("{} photos selected: edit at most {MAX_EDIT_COPIES} at a time", ids.len())));
    }
    let space = match super::str_param(p, "colorSpace").unwrap_or("adobeRgb") {
        "srgb" => lightcraft_pipeline::OutputSpace::Srgb,
        "displayP3" => lightcraft_pipeline::OutputSpace::DisplayP3,
        "prophoto" | "proPhoto" => lightcraft_pipeline::OutputSpace::ProPhoto,
        _ => lightcraft_pipeline::OutputSpace::AdobeRgb,
    };
    let format = match super::str_param(p, "format").unwrap_or("tiff") {
        "tiff" | "tif" => crate::export::ExportFormat::Tiff,
        "psd" => crate::export::ExportFormat::Psd,
        f => return Err(bad(C, format!("format {f:?}: use tiff or psd"))),
    };
    let bit_depth = match p.get("bitDepth").and_then(Value::as_u64).unwrap_or(16) {
        8 => 8,
        16 => 16,
        d => return Err(bad(C, format!("bitDepth {d}: use 8 or 16"))),
    };
    let opts = crate::export::ExportOptions {
        format,
        bit_depth: Some(bit_depth),
        color_space: space,
        naming: "{name}-Edit".into(),
        conflict: crate::export::Conflict::Unique,
        ..Default::default()
    };
    let mut copies = Vec::new();
    for id in ids {
        copies.push(edit_copy(s, p, id, &opts)?);
    }
    let new: Vec<lightcraft_catalog::PhotoId> = copies.iter().filter_map(|c| c["id"].as_u64()).map(lightcraft_catalog::PhotoId).collect();
    s.selection = crate::Selection { active: new.first().copied(), ids: new };
    let first = copies.first().cloned().unwrap_or(Value::Null);
    Ok(json!({"path": first["path"], "id": first["id"], "original": first["original"], "copies": copies}))
}

/// Most photos one Edit In renders (each becomes a full-size file on disk and a library photo).
const MAX_EDIT_COPIES: usize = 50;

/// One photo's edit copy for [`edit_external`]: rendered with `opts` next to its original (a demo
/// photo into `dir`), added to the library and stacked on top of the original, expanded.
fn edit_copy(s: &mut Session, p: &Value, id: lightcraft_catalog::PhotoId, opts: &crate::export::ExportOptions) -> Result<Value> {
    const C: &str = "photo.editExternal";
    let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad(C, format!("no photo {}", id.0)))?;
    let dir = match &ph.source {
        Source::File { path } => Path::new(path).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
        Source::Demo { .. } => match super::str_param(p, "dir") {
            Some(d) => d.to_string(),
            None => return Err(bad(C, "a generated demo photo has no folder: give `dir`")),
        },
    };
    let mut written = Vec::new();
    let mut write = |path: &str, bytes: &[u8]| -> std::result::Result<(), String> {
        // durable: the TIFF becomes a library photo the external editor then changes
        crate::export::write_file_durable(path, bytes)?;
        written.push(path.to_string());
        Ok(())
    };
    let to = crate::export::Destination { dir: dir.clone(), exact: None };
    crate::export::export_batch(s, &[id], opts, &to, &mut write, crate::export::Disk::native()).map_err(|e| bad(C, e))?;
    let ext = format!(".{}", opts.format.extension());
    let out = written.into_iter().find(|w| w.ends_with(&ext)).ok_or_else(|| bad(C, "nothing was written"))?;
    let r = s.execute("library.import", &json!({"paths": [out]}))?;
    let Some(new) = r["imported"].get(0).and_then(Value::as_u64) else {
        // the render is the same bytes as a copy the library already has (the last one was never changed): that copy
        // is the one to open, and the file just written is an orphan nobody would ever see (#3617), unless import
        // restored a trashed copy by relinking it to this very file
        let existing = r["restored"]
            .get(0)
            .and_then(Value::as_u64)
            .or_else(|| r["duplicates"].get(0).and_then(|d| d["existing"].as_u64()))
            .and_then(|i| s.catalog.photo(lightcraft_catalog::PhotoId(i)))
            .filter(|p| !p.deleted)
            .and_then(|p| match &p.source {
                // only a copy this command could have made (next to the original, named `<name>-Edit…`: same bytes
                // alone don't make another photo this one's copy) and whose file is still there
                Source::File { path } if is_edit_copy_name(&ph.file_name, &dir, path) && Path::new(path).is_file() => Some((p.id.0, path.clone())),
                _ => None,
            });
        if existing.as_ref().is_none_or(|(_, path)| *path != out) {
            let _ = std::fs::remove_file(&out);
        }
        return match existing {
            Some((copy, path)) => {
                // as for a new copy, it ends on top of the original's stack and the stack is open, so both show: a restored
                // copy left its stack when it was deleted, and one still in it may be under the original or collapsed
                let shown = s
                    .catalog
                    .stack_of(lightcraft_catalog::PhotoId(copy))
                    .is_some_and(|st| st.photos.contains(&id) && st.top().0 == copy && !st.collapsed);
                if !shown {
                    stack_on_top(s, copy, id.0);
                }
                Ok(json!({"path": path, "id": copy, "original": id.0}))
            }
            None => Err(bad(C, "the edit copy could not be added")),
        };
    };
    stack_on_top(s, new, id.0);
    Ok(json!({"path": out, "id": new, "original": id.0}))
}

/// Whether `copy` is where and as `edit_copy` names the copy of the photo called `original_name` in `dir`: in `dir`, with a
/// file name that starts with the original's name and `-Edit` (a `-2` for a taken name follows it).
fn is_edit_copy_name(original_name: &str, dir: &str, copy: &str) -> bool {
    let same = |a: &str, b: &str| a.replace('\\', "/").trim_end_matches('/') == b.replace('\\', "/").trim_end_matches('/');
    let copy = Path::new(copy);
    let stem = Path::new(original_name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let copy_stem = copy.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    !stem.is_empty() && copy.parent().is_some_and(|p| same(&p.to_string_lossy(), dir)) && copy_stem.starts_with(&format!("{stem}-Edit"))
}

/// Stack an edit copy on top of its original, expanded so both show.
fn stack_on_top(s: &mut Session, copy: u64, original: u64) {
    let _ = s.execute("stack.group", &json!({"ids": [copy, original], "top": copy, "collapsed": false}));
}

/// The op that records `file_size` as `ph`'s file's length, everything else about its content kept, or `None` when it
/// already is.
fn size_op(ph: &lightcraft_catalog::Photo, file_size: u64) -> Option<Op> {
    (ph.file_size != file_size).then(|| Op::SetContent {
        id: ph.id,
        width: ph.width,
        height: ph.height,
        file_size,
        content_hash: ph.content_hash.clone(),
        preview_only: ph.preview_only.clone(),
        preview_checked: ph.preview_checked.clone(),
    })
}

/// The op that brings a photo up to date with what its file is now (`info`, a fresh probe), or
/// `None` when nothing changed. Covers a raw that became decodable (or stopped being: a different
/// file relinked), i.e. a change of [`lightcraft_catalog::Photo::preview_only`], and a
/// preview-only photo this version hasn't checked yet: its stamp is refreshed so it isn't probed
/// again (see [`lightcraft_catalog::Photo::preview_checked`]).
pub(crate) fn content_op(id: lightcraft_catalog::PhotoId, ph: &lightcraft_catalog::Photo, info: crate::media::ProbeInfo) -> Option<Op> {
    let preview_checked = ph.preview_stamp(&info.preview_only);
    let same = info.content_hash == ph.content_hash
        && info.file_size == ph.file_size
        && (info.width, info.height) == (ph.width, ph.height)
        && info.preview_only == ph.preview_only
        && preview_checked == ph.preview_checked;
    (!same).then_some(Op::SetContent {
        id,
        width: info.width,
        height: info.height,
        file_size: info.file_size,
        content_hash: info.content_hash,
        preview_only: info.preview_only,
        preview_checked,
    })
}

/// Ops that fill a photo's empty camera fields (camera, lens, exposure, GPS, capture time) from a fresh probe.
fn fill_missing_meta(id: lightcraft_catalog::PhotoId, ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> Vec<Op> {
    let (mut m, src) = (ph.meta.clone(), &info.meta);
    let before = m.clone();
    if m.camera.is_empty() {
        m.camera = src.camera.clone();
    }
    if m.lens.is_empty() {
        m.lens = src.lens.clone();
    }
    if m.make.is_empty() {
        m.make = src.make.clone();
    }
    if m.lens_make.is_empty() {
        m.lens_make = src.lens_make.clone();
    }
    if m.shutter.is_empty() {
        m.shutter = src.shutter.clone();
        m.exposure_time = src.exposure_time;
    } else {
        repair_legacy_shutter(&mut m, src);
    }
    m.focal_mm = m.focal_mm.or(src.focal_mm);
    m.aperture = m.aperture.or(src.aperture);
    m.iso = m.iso.or(src.iso);
    m.flash = m.flash.or(src.flash);
    m.exposure_bias = m.exposure_bias.or(src.exposure_bias);
    if m.serial_number.is_empty() {
        m.serial_number = src.serial_number.clone();
    }
    m.gps = m.gps.or(src.gps);
    // the camera's focus point: photos imported before it was read get it here
    if m.focus.is_none() {
        m.focus = src.focus.clone();
    }
    let mut ops = Vec::new();
    if m != before {
        ops.push(Op::SetMeta { id, meta: Box::new(m) });
    }
    if let Some(op) = captured_op(id, ph, info) {
        ops.push(op);
    }
    ops
}

/// The op that gives a photo the capture time its file reads now (`info`, a fresh probe), or none when
/// the catalog already has it, the file reads none, or the photo's capture time was intentionally edited.
/// File-derived values (embedded EXIF or import fallback) and local browsed photos are refreshed when the
/// file changes on disk; manual edits made via `photo.setCaptureTime` on library photos are preserved.
pub(crate) fn captured_op(id: lightcraft_catalog::PhotoId, ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> Option<Op> {
    let cap = info.captured.as_deref()?;
    if (ph.captured_manual && !ph.local) || (ph.captured.as_deref() == Some(cap) && !ph.captured_manual) {
        return None;
    }
    Some(Op::SetCaptured { id, captured: Some(cap.to_string()), manual: false })
}

/// Repair only the shutter data an old import wrote, keeping independently edited metadata.
fn repair_legacy_shutter(m: &mut lightcraft_catalog::Meta, src: &lightcraft_catalog::Meta) -> bool {
    if m.exposure_time.is_none()
        && let Some(t) = src.exposure_time
        && (m.shutter.trim() == src.shutter || legacy_shutter_text(t).is_some_and(|old| m.shutter.trim() == old))
    {
        m.shutter = src.shutter.clone();
        m.exposure_time = Some(t);
        true
    } else {
        false
    }
}

/// The shutter text an import wrote before the exact exposure time was kept (#1619): whole seconds at
/// one second and over, otherwise `1/n` with `n` rounded. Only for recognising such a text again.
fn legacy_shutter_text(t: f64) -> Option<String> {
    (t.is_finite() && t > 0.0).then(|| if t >= 1.0 { format!("{t:.0}") } else { format!("1/{:.0}", 1.0 / t) })
}

/// Ops that give a photo the lens data its file carries now (`info`, a fresh probe), or none when
/// it already has them. A catalog from before the lens data was read at import has none, so such a
/// photo's correction stayed off. When the photo gains lens data and its develop settings are still
/// what import gave it, the lens correction is turned on as import would; an edited photo keeps
/// its settings.
pub(crate) fn lens_ops(id: lightcraft_catalog::PhotoId, ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> Vec<Op> {
    if info.embedded_lens.as_ref() == ph.embedded_lens.as_deref() {
        return Vec::new();
    }
    let mut ops = vec![Op::SetEmbeddedLens { id, lens: info.embedded_lens.map(Box::new) }];
    // (a photo with a default-preset look keeps it: that look is its import state)
    if ph.embedded_lens.is_none() && info.embedded_lens.is_some() && ph.import_look.is_none() && !ph.is_edited() && !ph.develop.optics.lens_profile {
        let mut d = (*ph.develop).clone();
        d.optics.lens_profile = true;
        ops.push(Op::SetDevelop { id, settings: std::sync::Arc::new(d), label: "Lens Corrections".into(), edited: ph.edited.clone() });
    }
    ops
}

/// The op that gives a raw the as-shot white balance its file reads now (`info`, a fresh probe), or none when the
/// catalog already has it or the photo is not a raw edited in Kelvin. A raw imported before its camera's matrices
/// gave it a Kelvin scale keeps the relative scale's 6500 / 0 until a decode or Reload reads the file (issue #730).
pub(crate) fn as_shot_wb_op(id: lightcraft_catalog::PhotoId, ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> Option<Op> {
    let read = info.as_shot_wb.filter(|(t, tint)| t.is_finite() && tint.is_finite())?;
    (ph.develops_raw() && !ph.relative_wb() && ph.as_shot_wb != Some(read)).then_some(Op::SetAsShotWb { id, wb: Some(read) })
}

/// The ops that bring photo `id` and its virtual copies up to date with what their file is now
/// (`info`, a fresh probe), appended to `ops`; the photos they change are appended to `changed`.
/// Reload and the preview-only recheck (`library.recheckPreviewOnly`) share it.
pub(crate) fn reload_ops(
    cat: &lightcraft_catalog::Catalog,
    id: lightcraft_catalog::PhotoId,
    info: &crate::media::ProbeInfo,
    ops: &mut Vec<Op>,
    changed: &mut Vec<lightcraft_catalog::PhotoId>,
) {
    let Some(ph) = cat.photo(id) else { return };
    // camera fields the catalog lacks (e.g. a raw imported before its format was read) are filled in;
    // nothing already set is overwritten
    let meta_ops = fill_missing_meta(id, ph, info);
    let content = content_op(id, ph, info.clone());
    let lens = lens_ops(id, ph, info);
    // A lens lookup remembered against the file as the catalog knew it then
    // ([`lightcraft_catalog::Photo::lens_checked`]) says nothing once what it keyed on changes:
    // the file's content, the embedded lens data this read brought, or the camera/lens/focal
    // fields it filled in — the last two can arrive with the content unchanged (a catalog that
    // predates the fields being read). The stamp goes in those cases and a later sweep reads
    // the file again (this read may itself have run while no lens database was there to look
    // the file up in).
    // A refresh of only the app-version stamp (`preview_checked`, as an ORF gets after an update) is not a change of
    // the file: [`file_changed`] leaves it out.
    let lookup_meta_changed =
        meta_ops.iter().any(|op| matches!(op, Op::SetMeta { meta, .. } if meta.camera != ph.meta.camera || meta.lens != ph.meta.lens || meta.focal_mm != ph.meta.focal_mm));
    let lookup_changed = file_changed(ph, info) || !lens.is_empty() || lookup_meta_changed;
    let stamp = (lookup_changed && !ph.lens_checked.is_empty()).then(|| Op::SetLensChecked { id, checked: String::new() });
    let mut mine: Vec<Op> = content.into_iter().chain(meta_ops).chain(lens).chain(as_shot_wb_op(id, ph, info)).collect();
    // clearing a stamp alone is not a change of the photo: it is not reloaded, only looked up again later
    let has_changes = !mine.is_empty();
    mine.extend(stamp);
    if !mine.is_empty() {
        ops.append(&mut mine);
        if has_changes {
            changed.push(id);
        }
    }
    // virtual copies share the file
    let mut copy_changed_lookup = false;
    for c in cat.photos().filter(|c| c.copy_of == Some(id)) {
        let content = content_op(c.id, c, info.clone());
        let lens = lens_ops(c.id, c, info);
        // only a copy that refers to the file read shares its lookup; one relinked to a file of its own keeps its stamp
        let copy_lookup = c.source == ph.source && (file_changed(c, info) || !lens.is_empty());
        copy_changed_lookup |= copy_lookup;
        // the metadata fill above changed what a lookup keys on for the shared file, so it
        // stales a copy's stamp too, even when the copy's own content and lens ops are empty
        let stamp = (((lookup_meta_changed && c.source == ph.source) || copy_lookup) && !c.lens_checked.is_empty())
            .then(|| Op::SetLensChecked { id: c.id, checked: String::new() });
        let mut meta = c.meta.clone();
        // Copies share the source file but may have independently edited metadata. Repair only
        // recognizable legacy shutter values, not every missing field on the copy.
        let shutter_op = repair_legacy_shutter(&mut meta, &info.meta).then(|| Op::SetMeta { id: c.id, meta: Box::new(meta) });
        let mut theirs: Vec<Op> =
            content.into_iter().chain(shutter_op).chain(captured_op(c.id, c, info)).chain(lens).chain(as_shot_wb_op(c.id, c, info)).collect();
        let has_changes = !theirs.is_empty();
        theirs.extend(stamp);
        if !theirs.is_empty() {
            ops.extend(theirs);
            if has_changes {
                changed.push(c.id);
            }
        }
    }
    // The lookup keys on the file, not on the record, and the sweep resolves a copy to its original before it looks
    // at the stamp: a read of any photo of the family that changed the lookup inputs stales the remembered miss of
    // every other photo that refers to the same file (the original and its copies, not only the one read).
    if lookup_changed || copy_changed_lookup {
        for member in file_family(cat, id) {
            let stale = cat.photo(member).is_some_and(|m| !m.lens_checked.is_empty());
            if stale && !ops.iter().any(|op| matches!(op, Op::SetLensChecked { id, checked } if *id == member && checked.is_empty())) {
                ops.push(Op::SetLensChecked { id: member, checked: String::new() });
            }
        }
    }
}

/// Photo `id` and the photos of its virtual-copy family (its original when it is a copy, and that original's copies)
/// that refer to the same file as `id` does now. A copy relinked to a file of its own, or an original whose copy
/// was, is not in it: that is another file.
pub(crate) fn file_family(cat: &lightcraft_catalog::Catalog, id: lightcraft_catalog::PhotoId) -> Vec<lightcraft_catalog::PhotoId> {
    let Some(ph) = cat.photo(id) else { return Vec::new() };
    let root = ph.copy_of.unwrap_or(id);
    std::iter::once(id)
        .chain(
            std::iter::once(root)
                .chain(cat.photos().filter(|c| c.copy_of == Some(root)).map(|c| c.id))
                .filter(|m| *m != id && cat.photo(*m).is_some_and(|m| m.source == ph.source)),
        )
        .collect()
}

/// Whether a fresh probe of a photo's file (`info`) shows another file than the catalog has for `ph`, in what a
/// lens lookup reads: its content, size, dimensions, or whether its raw data decodes. Unlike [`content_op`] it
/// leaves out [`lightcraft_catalog::Photo::preview_checked`] and the wording of a preview-only reason: those follow
/// the app version that read the file (an update rechecks ORFs and undecodable raws), not the file.
pub(crate) fn file_changed(ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> bool {
    info.content_hash != ph.content_hash
        || info.file_size != ph.file_size
        || (info.width, info.height) != (ph.width, ph.height)
        || info.preview_only.is_some() != ph.preview_only.is_some()
}

/// The ops that drop the remembered lens miss ([`lightcraft_catalog::Photo::lens_checked`]) of each photo of `ids`
/// and of the photos that refer to the same file ([`file_family`]), for a step that points them at a file not
/// confirmed to have the same content. Each photo once; photos without a stamp get none.
pub(crate) fn clear_lens_stamps(cat: &lightcraft_catalog::Catalog, ids: impl IntoIterator<Item = lightcraft_catalog::PhotoId>) -> Vec<Op> {
    let mut seen = std::collections::HashSet::new();
    ids.into_iter()
        .flat_map(|id| file_family(cat, id))
        .filter(|m| cat.photo(*m).is_some_and(|p| !p.lens_checked.is_empty()) && seen.insert(*m))
        .map(|id| Op::SetLensChecked { id, checked: String::new() })
        .collect()
}

/// Re-read photos whose files changed on disk (an external editor saved them): new size,
/// dimensions and content hash, cached sources dropped. The app runs the same steps
/// ([`crate::cmd::reload`]) with the files read on a worker thread. → {reloaded: [ids]}
fn reload(s: &mut Session, p: &Value) -> Result<Value> {
    use crate::cmd::reload as r;
    let items = r::plan(s, p)?;
    let probe = r::file_probe(s);
    let results = r::probe(probe.as_ref(), &items, &std::sync::atomic::AtomicBool::new(false), &|_| {});
    let reloaded = r::apply(s, items, results)?;
    Ok(r::to_json(&reloaded))
}

/// Duplicate: copy the file next to itself (`<name>-copy`, never overwriting) and add it with the
/// same settings, metadata, rating, flag, label and albums. → {ids}
fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.duplicate";
    let mut made = Vec::new();
    for id in s.targets(p)? {
        let Some(ph) = s.catalog.photo(id).map(|p| (**p).clone()) else { continue };
        let Source::File { path } = &ph.source else { return Err(bad(C, "a generated demo photo has no file to duplicate")) };
        let src = Path::new(path);
        let stem = src.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into());
        let ext = src.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let dir = src.parent().unwrap_or(Path::new(""));
        let mut dst = dir.join(format!("{stem}-copy{ext}"));
        let mut n = 2;
        while dst.exists() {
            dst = dir.join(format!("{stem}-copy-{n}{ext}"));
            n += 1;
        }
        std::fs::copy(src, &dst).map_err(|e| bad(C, format!("{path}: {e}")))?;
        let new = s.catalog.alloc_photo_id();
        let mut q = ph.clone();
        q.id = new;
        q.source = Source::File { path: dst.to_string_lossy().to_string() };
        q.file_name = dst.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        // the same bytes, but its own photo: no duplicate-content clash, no shared history
        q.content_hash = q.content_hash.map(|h| format!("{h}:dup{}", new.0));
        q.copy_of = None;
        q.copy_name = None;
        q.history.clear();
        q.versions.retain(|v| !v.auto);
        let mut ops = vec![Op::AddPhoto { photo: Box::new(q) }];
        for a in s.catalog.albums().filter(|a| !a.is_smart() && !a.folder && a.photos.contains(&id)) {
            let mut photos = a.photos.clone();
            photos.push(new);
            ops.push(Op::SetAlbumPhotos { id: a.id, photos });
        }
        s.commit("Duplicate", Op::Batch { ops })?;
        made.push(new);
    }
    s.merge_undo(made.len(), "Duplicate");
    if let Some(last) = made.last() {
        s.selection = crate::Selection { ids: made.clone(), active: Some(*last) };
    }
    Ok(json!({"ids": made.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

pub fn edit_specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.duplicate",
            "Duplicate",
            ["Photo"],
            None,
            "{ids?} — copy each photo's file next to it (`-copy`) and add it with the same settings, metadata and albums (a real file, unlike a virtual copy) → {ids}",
            has_selection,
            duplicate
        ),
        cmd!(
            "photo.reload",
            "Reload from Disk",
            ["Photo"],
            None,
            "{ids?} — re-read photos whose files changed on disk (e.g. saved by an external editor), or raws shown from their embedded preview that can be decoded now; camera fields the catalog lacks are filled in, and so is the lens data the file carries (an untouched photo then gets its lens correction turned on as import would; an edited one keeps its settings); in the app the files are read in the background (activity row `reload`, cancellable) and the reply is {background: true, count} unless `wait: true` → {reloaded}",
            has_selection,
            reload
        ),
        cmd!(
            "photo.editExternal",
            "Edit Copy for External Editor",
            [],
            None,
            "{ids?, colorSpace?: adobeRgb (default) | proPhoto | displayP3 | srgb, format?: tiff (default) | psd, bitDepth?: 16 (default) | 8, dir?} — render each selected photo (or `ids`, at most 50) with its edits as `<name>-Edit.tif` (or `.psd`, flat, which PhotoCraft saves back to in place) next to it, add each stacked on its original and select the copies → {path, id, original (the first copy), copies: [{path, id, original}]} (the app then opens them in the external editor)",
            has_active,
            edit_external
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::{Photo, PhotoId, Source};

    /// Reload fills camera fields a photo lacks (a CR3 imported before CR3 metadata was read) and keeps
    /// everything already set.
    #[test]
    fn reload_fills_only_missing_camera_fields() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.cr3".into() }, "x.cr3", "CR3", 1620, 1080, "2026-10-06T00:00:00");
        ph.meta.title = "Mine".into();
        ph.meta.iso = Some(800);
        let mut info = crate::media::ProbeInfo { captured: Some("2026-10-04T08:16:11".into()), ..Default::default() };
        info.meta.camera = "Canon EOS R6 Mark III".into();
        info.meta.lens = "RF24-105mm".into();
        info.meta.iso = Some(400);
        info.meta.aperture = Some(6.3);
        let ops = fill_missing_meta(PhotoId(1), &ph, &info);
        let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
        assert_eq!((meta.camera.as_str(), meta.lens.as_str(), meta.aperture), ("Canon EOS R6 Mark III", "RF24-105mm", Some(6.3)));
        assert_eq!((meta.title.as_str(), meta.iso), ("Mine", Some(800)), "set fields are kept");
        assert!(matches!(ops.get(1), Some(Op::SetCaptured { captured: Some(_), .. })));
        // nothing missing → nothing to do
        ph.meta = (**meta).clone();
        ph.captured = Some("2026-10-04T08:16:11".into());
        assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty());
    }

    /// Reload from Disk updates capture time when the file carries a metadata capture time that
    /// differs from the catalog record (e.g. metadata tags were added or edited externally after
    /// an initial fallback to file modification time).
    #[test]
    fn reload_updates_stale_capture_time_from_probe() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/photos/a.jpg".into() }, "a.jpg", "JPEG", 1920, 1080, "2026-10-21T01:00:06");
        ph.captured = Some("2026-10-21T01:00:06".into());
        let info = crate::media::ProbeInfo { captured: Some("2026-10-20T17:05:32+02:00".into()), ..Default::default() };
        let ops = fill_missing_meta(PhotoId(1), &ph, &info);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0], Op::SetCaptured { id: PhotoId(1), captured: Some("2026-10-20T17:05:32+02:00".into()), manual: false });
    }

    /// A photo imported with an embedded capture time updates when the file's embedded capture time
    /// is changed externally (e.g. by ExifTool or an external editor), emitting Op::SetCaptured.
    #[test]
    fn reload_updates_externally_edited_embedded_capture_time() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/photos/a.jpg".into() }, "a.jpg", "JPEG", 1920, 1080, "2026-10-21T01:00:06");
        // Imported with an embedded EXIF capture time (not manual)
        ph.captured = Some("2020-01-01T10:00:00".into());
        ph.captured_manual = false;
        // File on disk now carries an updated embedded capture time
        let info = crate::media::ProbeInfo {
            captured: Some("2020-01-01T11:00:00".into()),
            file_modified: Some("2026-10-27T08:00:00".into()),
            ..Default::default()
        };
        let ops = fill_missing_meta(PhotoId(1), &ph, &info);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0], Op::SetCaptured { id: PhotoId(1), captured: Some("2020-01-01T11:00:00".into()), manual: false });
    }

    #[test]
    fn reload_ops_updates_virtual_copies_capture_time() {
        let mut cat = lightcraft_catalog::Catalog::new();
        let mut master = Photo::new(PhotoId(1), Source::File { path: "/photos/a.jpg".into() }, "a.jpg", "JPEG", 1920, 1080, "2026-10-21T01:00:06");
        master.captured = Some("2026-10-21T01:00:06".into());
        cat.apply(Op::AddPhoto { photo: Box::new(master.clone()) }).unwrap();

        let mut copy = master.clone();
        copy.id = PhotoId(2);
        copy.copy_of = Some(PhotoId(1));
        cat.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();

        let info = crate::media::ProbeInfo {
            captured: Some("2026-10-20T17:05:32+02:00".into()),
            width: 1920,
            height: 1080,
            file_size: master.file_size,
            format: "JPEG".into(),
            ..Default::default()
        };

        let mut ops = Vec::new();
        let mut changed = Vec::new();
        reload_ops(&cat, PhotoId(1), &info, &mut ops, &mut changed);

        assert!(ops.contains(&Op::SetCaptured { id: PhotoId(1), captured: Some("2026-10-20T17:05:32+02:00".into()), manual: false }));
        assert!(ops.contains(&Op::SetCaptured { id: PhotoId(2), captured: Some("2026-10-20T17:05:32+02:00".into()), manual: false }));
        assert_eq!(changed, vec![PhotoId(1), PhotoId(2)]);
    }

    /// A manually edited capture time (`photo.setCaptureTime`) survives reload and is not overwritten
    /// by probe metadata, even if the probe reads a different capture time from the file.
    #[test]
    fn reload_preserves_manually_edited_capture_time() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/photos/a.jpg".into() }, "a.jpg", "JPEG", 1920, 1080, "2026-10-21T01:00:06");
        ph.captured = Some("2024-05-01T12:00:00".into()); // manually edited
        ph.captured_manual = true;
        let info = crate::media::ProbeInfo {
            captured: Some("2020-01-01T10:00:00".into()),
            file_modified: Some("2026-10-21T01:00:06".into()),
            ..Default::default()
        };
        let ops = fill_missing_meta(PhotoId(1), &ph, &info);
        assert!(ops.is_empty(), "manually edited capture time must survive reload");
    }

    #[test]
    fn reload_ops_preserves_manually_edited_capture_time_on_virtual_copy() {
        let mut cat = lightcraft_catalog::Catalog::new();
        let mut master = Photo::new(PhotoId(1), Source::File { path: "/photos/a.jpg".into() }, "a.jpg", "JPEG", 1920, 1080, "2026-10-21T01:00:06");
        master.captured = Some("2026-10-21T01:00:06".into()); // fallback
        master.captured_manual = false;
        cat.apply(Op::AddPhoto { photo: Box::new(master.clone()) }).unwrap();

        let mut copy = master.clone();
        copy.id = PhotoId(2);
        copy.copy_of = Some(PhotoId(1));
        copy.captured = Some("2024-05-01T12:00:00".into()); // intentional edit on copy
        copy.captured_manual = true;
        cat.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();

        let info = crate::media::ProbeInfo {
            captured: Some("2020-01-01T10:00:00".into()),
            file_modified: Some("2026-10-21T01:00:06".into()),
            width: 1920,
            height: 1080,
            file_size: master.file_size,
            format: "JPEG".into(),
            ..Default::default()
        };

        let mut ops = Vec::new();
        let mut changed = Vec::new();
        reload_ops(&cat, PhotoId(1), &info, &mut ops, &mut changed);

        // Master had fallback, so it gets updated
        assert!(ops.contains(&Op::SetCaptured { id: PhotoId(1), captured: Some("2020-01-01T10:00:00".into()), manual: false }));
        // Copy was manually edited, so it must NOT receive Op::SetCaptured
        assert!(!ops.contains(&Op::SetCaptured { id: PhotoId(2), captured: Some("2020-01-01T10:00:00".into()), manual: false }));
    }

    #[test]
    fn photo_set_capture_time_survives_reload() {
        let mut s = crate::Session::new();
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/photos/a.jpg".into() }, "a.jpg", "JPEG", 1920, 1080, "2026-10-21T01:00:06");
        ph.captured = Some("2026-10-21T01:00:06".into()); // initial fallback
        s.catalog.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();
        s.selection = crate::Selection::single(PhotoId(1));

        // 1. Manually edit capture time via command
        s.execute("photo.setCaptureTime", &serde_json::json!({"ids": [1], "time": "2024-05-01T12:00:00"})).unwrap();
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().captured.as_deref(), Some("2024-05-01T12:00:00"));
        assert!(s.catalog.photo(PhotoId(1)).unwrap().captured_manual);

        // 2. Perform reload logic with probe returning a different time from file
        let info = crate::media::ProbeInfo {
            captured: Some("2020-01-01T10:00:00".into()),
            file_modified: Some("2026-10-21T01:00:06".into()),
            width: 1920,
            height: 1080,
            format: "JPEG".into(),
            ..Default::default()
        };
        let mut ops = Vec::new();
        let mut changed = Vec::new();
        reload_ops(&s.catalog, PhotoId(1), &info, &mut ops, &mut changed);
        assert!(ops.is_empty(), "reload must not emit Op::SetCaptured for manually edited photo");
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().captured.as_deref(), Some("2024-05-01T12:00:00"));
    }

    #[test]
    fn local_photo_reloads_capture_time_from_disk() {
        let mut s = crate::Session::new();
        let mut ph =
            Photo::new(PhotoId(1), Source::File { path: "/photos/local.jpg".into() }, "local.jpg", "JPEG", 1920, 1080, "2026-10-27T02:00:04");
        ph.captured = Some("2026-10-27T02:00:04".into());
        ph.local = true;
        ph.captured_manual = true; // e.g. spuriously set by older upgrade
        s.catalog.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();

        let info = crate::media::ProbeInfo {
            captured: Some("2026-10-26T19:53:01+01:00".into()),
            width: 1920,
            height: 1080,
            format: "JPEG".into(),
            ..Default::default()
        };
        let mut ops = Vec::new();
        let mut changed = Vec::new();
        reload_ops(&s.catalog, PhotoId(1), &info, &mut ops, &mut changed);
        assert_eq!(ops, vec![Op::SetCaptured { id: PhotoId(1), captured: Some("2026-10-26T19:53:01+01:00".into()), manual: false }]);
    }

    /// Reload from Disk repairs a shutter speed an older import rounded (0.4 s stored as `1/2`, with no
    /// exact time): the photo takes the file's exact time and today's text. A shutter speed set by hand
    /// that is not what an import wrote, and one that already has its exact time, are kept.
    #[test]
    fn reload_repairs_a_shutter_speed_an_older_import_rounded() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.nef".into() }, "x.nef", "NEF", 6000, 4000, "2026-10-06T00:00:00");
        ph.captured = Some("2026-10-04T08:16:11".into());
        let mut info = crate::media::ProbeInfo { captured: ph.captured.clone(), ..Default::default() };
        for (t, legacy, shown) in [(0.4, "1/2", "0.4"), (2.5, "2", "2.5"), (1.0 / 2.8, "1/3", "0.3571"), (1.0 / 250.0, "1/250", "1/250")] {
            info.meta.exposure_time = Some(t);
            info.meta.shutter = lightcraft_meta::format_exposure_time(t).unwrap();
            ph.meta.shutter = legacy.into();
            ph.meta.exposure_time = None;
            let ops = fill_missing_meta(PhotoId(1), &ph, &info);
            let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{t}: {ops:?}") };
            assert_eq!((meta.shutter.as_str(), meta.exposure_time), (shown, Some(t)), "{t}");
            assert_eq!(meta.shutter_seconds(), Some(t), "{t}");
            // repaired → nothing more to do
            ph.meta = (**meta).clone();
            assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty(), "{t}");
        }
        // typed by hand, not what any import wrote for this file
        info.meta.exposure_time = Some(0.4);
        info.meta.shutter = "0.4".into();
        ph.meta.shutter = "1/8".into();
        ph.meta.exposure_time = None;
        assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty(), "a hand-set shutter speed is kept");
        // already has an exact time (the text was edited afterwards): kept
        ph.meta.shutter = "1/2".into();
        ph.meta.exposure_time = Some(0.4);
        assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty(), "a photo with an exact time is left alone");
    }

    #[test]
    fn reload_repairs_legacy_shutter_on_copies_without_replacing_edits() {
        let mut cat = lightcraft_catalog::Catalog::new();
        let mut source = Photo::new(PhotoId(1), Source::File { path: "/x.nef".into() }, "x.nef", "NEF", 6000, 4000, "");
        source.meta.shutter = "1/2".into();
        cat.apply(Op::AddPhoto { photo: Box::new(source.clone()) }).unwrap();
        for (id, text, exact) in [(2, "1/2", None), (3, "0.4", None), (4, "1/8", None), (5, "1/2", Some(0.4))] {
            let mut copy = source.clone();
            copy.id = PhotoId(id);
            copy.copy_of = Some(source.id);
            copy.meta.shutter = text.into();
            copy.meta.exposure_time = exact;
            copy.meta.title = "My copy".into();
            cat.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
        }
        let mut info = crate::media::ProbeInfo::default();
        info.meta.shutter = "0.4".into();
        info.meta.exposure_time = Some(0.4);
        info.meta.title = "File title".into();
        let mut ops = Vec::new();
        let mut changed = Vec::new();
        reload_ops(&cat, source.id, &info, &mut ops, &mut changed);
        for op in ops {
            cat.apply(op).unwrap();
        }
        for id in [1, 2, 3] {
            let m = &cat.photo(PhotoId(id)).unwrap().meta;
            assert_eq!((m.shutter.as_str(), m.exposure_time), ("0.4", Some(0.4)));
            assert_eq!(m.shutter_seconds(), Some(0.4));
        }
        for (id, text, exact) in [(4, "1/8", None), (5, "1/2", Some(0.4))] {
            let m = &cat.photo(PhotoId(id)).unwrap().meta;
            assert_eq!((m.shutter.as_str(), m.exposure_time), (text, exact));
        }
        for id in [2, 3, 4, 5] {
            assert_eq!(cat.photo(PhotoId(id)).unwrap().meta.title, "My copy");
        }
    }

    /// Reload from Disk gives a photo imported before focus points were read its camera focus point,
    /// and never replaces one it has.
    #[test]
    fn reload_fills_a_missing_focus_point() {
        let fp = |x: f64| lightcraft_meta::FocusPoint {
            rect: lightcraft_meta::Rect { x0: x, y0: 0.4, x1: x + 0.02, y1: 0.42 },
            mode: Some("AF-C".into()),
            area: None,
            tracking: None,
        };
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.arw".into() }, "x.arw", "ARW", 8640, 5760, "2026-10-06T00:00:00");
        ph.captured = Some("2026-10-04T08:16:11".into());
        let mut info = crate::media::ProbeInfo { captured: ph.captured.clone(), ..Default::default() };
        info.meta.focus = Some(fp(0.3));
        let ops = fill_missing_meta(PhotoId(1), &ph, &info);
        let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
        assert_eq!(meta.focus, Some(fp(0.3)));
        ph.meta.focus = Some(fp(0.1));
        assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty(), "a known focus point is kept");
    }

    fn lens() -> lightcraft_develop::EmbeddedLens {
        lightcraft_develop::EmbeddedLens {
            warp: Some(lightcraft_develop::EmbeddedWarp { planes: [[1.0, -0.1, 0.03, 0.0, 0.0, 0.0]; 3], ..Default::default() }),
            vignette: None,
            stages: Default::default(),
            source: Default::default(),
        }
    }
    fn old_rw2() -> lightcraft_catalog::Photo {
        // as an older build catalogued it: no lens data, correction off
        lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            Source::File { path: "/x.rw2".into() },
            "x.rw2",
            "RW2",
            4592,
            3448,
            "2026-10-06T00:00:00",
        )
    }

    #[test]
    fn reload_adds_lens_data_and_turns_the_correction_on_for_an_untouched_photo() {
        let ph = old_rw2();
        let info = crate::media::ProbeInfo { embedded_lens: Some(lens()), ..Default::default() };
        let ops = lens_ops(ph.id, &ph, &info);
        assert!(matches!(ops.first(), Some(Op::SetEmbeddedLens { lens: Some(_), .. })), "{ops:?}");
        let Some(Op::SetDevelop { settings, .. }) = ops.get(1) else { panic!("{ops:?}") };
        assert!(settings.optics.lens_profile);
        // once applied, the photo is still "unedited" and has what import would have given it
        let mut c = lightcraft_catalog::Catalog::default();
        c.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();
        for op in ops {
            c.apply(op).unwrap();
        }
        let after = c.photo(lightcraft_catalog::PhotoId(1)).unwrap();
        assert_eq!(after.embedded_lens, Some(Box::new(lens())));
        assert!(!after.is_edited());
        assert_eq!(*after.develop, after.camera_defaults());
        assert!(lens_ops(after.id, after, &info).is_empty(), "nothing more to do the second time");
    }

    #[test]
    fn reload_adds_lens_data_but_keeps_an_edited_photos_settings() {
        let mut ph = old_rw2();
        let mut d = (*ph.develop).clone();
        d.light.exposure = 0.7;
        ph.develop = std::sync::Arc::new(d);
        assert!(ph.is_edited());
        let info = crate::media::ProbeInfo { embedded_lens: Some(lens()), ..Default::default() };
        let ops = lens_ops(ph.id, &ph, &info);
        assert!(matches!(ops.as_slice(), [Op::SetEmbeddedLens { lens: Some(_), .. }]), "{ops:?}");
    }

    #[test]
    fn reload_leaves_a_photo_whose_user_switched_the_correction_off_alone() {
        let mut ph = old_rw2();
        ph.embedded_lens = Some(Box::new(lens()));
        let mut d = ph.camera_defaults();
        d.optics.lens_profile = false;
        ph.develop = std::sync::Arc::new(d);
        let info = crate::media::ProbeInfo { embedded_lens: Some(lens()), ..Default::default() };
        assert!(lens_ops(ph.id, &ph, &info).is_empty());
    }

    /// End to end on a public Panasonic raw (skipped without the corpus): a catalog from before the lens data was read
    /// gets it on Reload, the render changes to the corrected one, and Undo takes it all back.
    #[test]
    fn corpus_reload_corrects_an_rw2_catalogued_without_lens_data() {
        let root = std::env::var_os("LIGHTCRAFT_CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"));
        let f = root.join("raw/rw2-panasonic-gx80.rw2");
        if !f.exists() {
            lightcraft_testkit::skip!(Corpus, "{} absent", f.display());
            return;
        }
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [f.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        let ph = s.catalog.photo(id).unwrap().clone();
        assert!(ph.embedded_lens.is_some() && ph.develop.optics.lens_profile, "import reads it");
        // back to how 0.4.0 catalogued it
        let mut old = (*ph.develop).clone();
        old.optics.lens_profile = false;
        s.catalog.apply(Op::SetEmbeddedLens { id, lens: None }).unwrap();
        s.catalog.apply(Op::SetDevelop { id, settings: std::sync::Arc::new(old), label: "x".into(), edited: None }).unwrap();
        s.media.forget(id);
        let before = s.render_now(id, 160, 120).unwrap().image.data;
        let r = s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(r["reloaded"], json!([id.0]));
        let now = s.catalog.photo(id).unwrap().clone();
        assert_eq!(now.embedded_lens, ph.embedded_lens);
        assert!(now.develop.optics.lens_profile && !now.is_edited());
        assert_ne!(s.render_now(id, 160, 120).unwrap().image.data, before, "the corrected render differs");
        s.execute("edit.undo", &json!({})).unwrap();
        let undone = s.catalog.photo(id).unwrap();
        assert!(undone.embedded_lens.is_none() && !undone.develop.optics.lens_profile, "one undo step");
    }
}
