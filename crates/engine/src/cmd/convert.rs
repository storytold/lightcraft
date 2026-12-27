//! Convert to DNG: a raw photo's original is re-encoded as a lossless DNG (its develop settings
//! embedded as XMP) next to it, and the photo is relinked to the DNG. The original stays on
//! disk; undo relinks the photo to it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{MediaKind, Op, Photo, Source};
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

/// The DNGs already next to `path` under a name [`dng_names`] gives, whatever numbers are missing between them, in
/// number order and with the names they have on disk (ASCII case ignored). Empty when the folder can't be listed.
fn existing_dng_names(path: &str) -> Vec<PathBuf> {
    let p = Path::new(path);
    let dir = p.parent().unwrap_or(Path::new(""));
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into());
    let Ok(entries) = std::fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir }) else { return Vec::new() };
    let mut found: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let text = name.to_string_lossy();
            let (base, ext) = text.rsplit_once('.')?;
            if !ext.eq_ignore_ascii_case("dng") || !base.get(..stem.len())?.eq_ignore_ascii_case(&stem) {
                return None;
            }
            let rest = base.get(stem.len()..)?;
            let n = if rest.is_empty() {
                1
            } else {
                let digits = rest.strip_prefix('-')?;
                if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                digits.parse::<u64>().ok().filter(|n| *n >= 2)?
            };
            Some((n, dir.join(&name)))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, p)| p).collect()
}

#[derive(Debug)]
pub(crate) enum CopyDngError {
    Changed,
    Conversion(String),
}

/// The path of a verified raw copy may have been reused. Only give the resulting DNG the
/// original raw's alias if the bytes supplied to the encoder really have that hash.
pub(crate) fn write_dng_with(
    file_bytes: Option<&crate::merge::ByteReader>,
    path: &str,
    expected: Option<&str>,
) -> std::result::Result<WrittenDng, CopyDngError> {
    let (bytes, hash) = raw_input(file_bytes, path).map_err(CopyDngError::Conversion)?;
    if expected.is_some_and(|h| h != hash) {
        return Err(CopyDngError::Changed);
    }
    let (dng, _) = encode_verified_dng(bytes, path, String::new()).map_err(CopyDngError::Conversion)?;
    write_verified_dng(path, &dng).map_err(CopyDngError::Conversion)
}

type WrittenDng = (String, crate::media::ProbeInfo, std::fs::File);

/// A matching DNG whose path is free is preferred. When every match is taken, return the first
/// match for the caller to handle. Probe the actual bytes of a reused file, including its own hash.
fn write_or_find_dng_for(
    s: &Session,
    path: &str,
    packet: String,
    taken: &dyn Fn(&str) -> bool,
) -> std::result::Result<(WrittenDng, bool, String, DngImage), String> {
    let file_bytes = s.media.file_bytes.as_ref();
    let (bytes, input_hash) = raw_input(file_bytes, path)?;
    let (dng, decoded) = encode_verified_dng(bytes, path, packet)?;
    let image = DngImage::of(&decoded);
    if let Some((existing, info)) = find_same_dng(file_bytes, path, &decoded, taken) {
        let file = crate::read_file::open_regular(&existing).map_err(|e| format!("{existing}: {e}"))?;
        return Ok(((existing, info, file), true, input_hash, image));
    }
    drop(decoded);
    write_verified_dng(path, &dng).map(|written| (written, false, input_hash, image))
}

fn write_verified_dng(path: &str, dng: &[u8]) -> std::result::Result<WrittenDng, String> {
    let info = crate::files::probe_bytes("converted.dng", dng)?;
    let (out, file) = lightcraft_catalog::safe_file::write_new_unique_open(&mut dng_names(path), dng)
        .map_err(|e| format!("{path}: could not write its DNG ({e}); the raw is kept"))?;
    Ok((out.to_string_lossy().to_string(), info, file))
}

pub(crate) fn converted_lens(photo: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> Option<lightcraft_develop::EmbeddedLens> {
    use lightcraft_develop::LensSource;
    let stored = photo.embedded_lens.as_deref().copied();
    stored
        .filter(|lens| lens.source == LensSource::Chosen)
        .or(info.embedded_lens)
        .or_else(|| stored.filter(|lens| lens.source == LensSource::Database))
}

/// Do two decoded rasters hold the same raw data (dimensions, channels and every sample)?
pub(crate) fn same_raw_samples(a: &lightcraft_raw::RawImage, b: &lightcraft_raw::RawImage) -> bool {
    (a.width, a.height, a.cpp) == (b.width, b.height, b.cpp)
        && match (&a.data, &b.data) {
            (lightcraft_raw::RawData::U16(a), lightcraft_raw::RawData::U16(b)) => a == b,
            (lightcraft_raw::RawData::F32(a), lightcraft_raw::RawData::F32(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
            }
            _ => false,
        }
}

/// Keep the same evidence as `same_dng_image` for Redo without retaining the raster
/// or depending on the original raw still being available.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DngImage {
    tags: lightcraft_raw::RawInfo,
    black: lightcraft_raw::BlackLevel,
    white: Vec<f32>,
    linearized: bool,
    samples: lightcraft_preview::Hash128,
}

fn image_tags(raw: &lightcraft_raw::RawImage) -> lightcraft_raw::RawInfo {
    lightcraft_raw::RawInfo { metadata: Default::default(), ..raw.info() }
}

impl DngImage {
    pub(crate) fn of(raw: &lightcraft_raw::RawImage) -> Self {
        let mut hash = lightcraft_preview::Hasher128::new();
        match &raw.data {
            lightcraft_raw::RawData::U16(data) => {
                hash.str("u16");
                for v in data.iter() {
                    hash.update(&v.to_le_bytes());
                }
            }
            lightcraft_raw::RawData::F32(data) => {
                hash.str("f32");
                for v in data.iter() {
                    hash.update(&v.to_le_bytes());
                }
            }
        }
        Self { tags: image_tags(raw), black: raw.black.clone(), white: raw.white.clone(), linearized: raw.linearized, samples: hash.finish() }
    }
}

/// Would two decoded DNGs develop the same: the same raw data, levels and sensor/colour tags? The metadata (and the
/// develop settings in it) is not compared.
pub(crate) fn same_dng_image(a: &lightcraft_raw::RawImage, b: &lightcraft_raw::RawImage) -> bool {
    same_raw_samples(a, b) && a.black == b.black && a.white == b.white && a.linearized == b.linearized && image_tags(a) == image_tags(b)
}

/// A DNG path and its size, read once, so that comparing many paths with one costs one stat each and only paths of
/// the same size are compared as files.
struct DngRef {
    path: String,
    len: Option<u64>,
}

impl DngRef {
    fn new(path: &str) -> Self {
        Self { path: path.to_string(), len: std::fs::metadata(path).ok().map(|m| m.len()) }
    }

    /// Do the two name the same DNG: the same text, or the same file on disk (a case-insensitive volume, a folder
    /// reached through a symlink or `..`, a hard link)? Files that can't be read, or differ in size, are not.
    fn same_file_as(&self, other: &DngRef) -> bool {
        self.path == other.path
            || (self.len.is_some()
                && self.len == other.len
                && lightcraft_catalog::safe_file::same_file(Path::new(&self.path), Path::new(&other.path)))
    }
}

/// A catalog photo that is on a DNG.
struct DngHolder {
    id: lightcraft_catalog::PhotoId,
    copy_of: Option<lightcraft_catalog::PhotoId>,
    local: bool,
    deleted: bool,
    dng: DngRef,
}

/// Every catalog photo on a `.dng` file (ASCII case ignored); only such a file can be a DNG this command picked.
fn dng_holders(catalog: &lightcraft_catalog::Catalog) -> Vec<DngHolder> {
    catalog
        .photos()
        .filter_map(|o| match &o.source {
            Source::File { path } if Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("dng")) => {
                Some(DngHolder { id: o.id, copy_of: o.copy_of, local: o.local, deleted: o.deleted, dng: DngRef::new(path) })
            }
            _ => None,
        })
        .collect()
}

/// The first DNG next to `path` (not `path` itself) that decodes to the same image as `dng` ([`same_dng_image`]) and
/// is not `taken`; when every match is taken, the first of them.
fn find_same_dng(
    file_bytes: Option<&crate::merge::ByteReader>,
    path: &str,
    dng: &lightcraft_raw::RawImage,
    taken: &dyn Fn(&str) -> bool,
) -> Option<(String, crate::media::ProbeInfo)> {
    let mut first_taken = None;
    for cand in existing_dng_names(path) {
        let cand = cand.to_string_lossy().to_string();
        if Path::new(&cand) == Path::new(path) || !std::fs::symlink_metadata(&cand).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let bytes = match file_bytes {
            Some(r) => r(&cand).ok(),
            None => crate::read_file::read_regular(&cand, crate::read_file::MAX_MEDIA_BYTES).ok(),
        };
        let Some(bytes) = bytes else { continue };
        let Ok(other) = lightcraft_raw::decode(&bytes) else { continue };
        if same_dng_image(&other, dng)
            && let Ok(info) = crate::files::probe_bytes(&cand, &bytes)
        {
            if !taken(&cand) {
                return Some((cand, info));
            }
            first_taken.get_or_insert((cand, info));
        }
    }
    first_taken
}

fn raw_input(file_bytes: Option<&crate::merge::ByteReader>, path: &str) -> std::result::Result<(Vec<u8>, String), String> {
    let bytes = match file_bytes {
        Some(r) => r(path)?,
        None => crate::read_file::read_regular(path, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| format!("{path}: {e}"))?,
    };
    let input_hash = lightcraft_preview::hash_bytes(&bytes).to_string();
    Ok((bytes, input_hash))
}

fn encode_verified_dng(bytes: Vec<u8>, path: &str, packet: String) -> std::result::Result<(Vec<u8>, lightcraft_raw::RawImage), String> {
    let mut raw = lightcraft_raw::decode(&bytes).map_err(|e| format!("{path}: {e}"))?;
    crate::camera_preview::with_starting_colour(&mut raw, &bytes);
    drop(bytes);
    let dng = lightcraft_raw::write_dng(&raw, &lightcraft_raw::DngWriteOptions { xmp: (!packet.is_empty()).then_some(packet), ..Default::default() })
        .map_err(|e| e.to_string())?;
    let back = lightcraft_raw::decode(&dng).map_err(|e| format!("{path}: the DNG written for it doesn't decode ({e}); the raw is kept"))?;
    if !same_raw_samples(&back, &raw) {
        return Err(format!("{path}: the DNG written for it doesn't hold the same raw data; the raw is kept"));
    }
    Ok((dng, back))
}

/// Keep the relinks and any Local removals together until the batch's final verification.
struct PlannedConversion {
    id: lightcraft_catalog::PhotoId,
    original: String,
    dng: DngRef,
    reused: bool,
    input_hash: String,
    input_stamp: Option<crate::import::RestoreStamp>,
    output_hash: String,
    image: std::sync::Arc<DngImage>,
    output: crate::import::CopyOutput,
    ops: Vec<Op>,
}

fn convert(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.convertToDng";
    s.refuse_while_trashing(C)?;
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<_> = s.targets(p)?.into_iter().filter(|id| seen.insert(*id)).collect();
    let mut prepared = false;
    let mut batch: Vec<PlannedConversion> = Vec::new();
    // the catalog's photos on DNGs, listed (and their sizes read) once, when a DNG is first reused; the catalog does
    // not change until the batch is committed
    let holders = std::cell::OnceCell::new();
    let copies_by_original = std::cell::OnceCell::new();
    let mut skipped = Vec::new();
    // the photos whose own profile, or a virtual copy's, is a measured look, with that look: listed once for the batch
    // (the catalog does not change until it is committed), the first in catalog order for a photo
    let mut with_look = std::collections::HashMap::new();
    for c in s.catalog.photos() {
        if let Some(look) = crate::camera_looks::find(&c.develop.profile.id) {
            with_look.entry(c.id).or_insert(look);
            if let Some(original) = c.copy_of {
                with_look.entry(original).or_insert(look);
            }
        }
    }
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
        let copies = copies_by_original.get_or_init(|| {
            let mut copies: HashMap<_, Vec<_>> = HashMap::new();
            for copy in s.catalog.photos() {
                if let Some(original) = copy.copy_of
                    && seen.contains(&original)
                {
                    copies.entry(original).or_default().push(copy.clone());
                }
            }
            copies
        });
        let group = converted_source_group(&ph, copies.get(&id).map_or(&[], Vec::as_slice));
        if let Some(p) = group.clone().find(|p| crate::media::uses_infrared(p, &p.develop)) {
            let name = p.copy_name.as_deref().unwrap_or(&p.file_name);
            skipped.push(json!([
                id.0,
                format!(
                    "DNG cannot preserve the Infrared camera look on {name} (photo {}). Keep the original raw to retain the look, or turn off Infrared camera look before converting.",
                    p.id.0
                )
            ]));
            continue;
        }
        // a measured look renders from the camera's own raw only: converted, the photo (or a virtual copy, which follows
        // it) would lose the look without a word
        if let Some(look) = with_look.get(&id) {
            skipped.push(json!([id.0, format!("the profile “{}” doesn't render on a DNG: choose another profile first", look.name)]));
            continue;
        }
        if !prepared {
            s.prepare_dng_save()?;
            prepared = true;
        }
        let packet = s.sidecar_packet_of(&ph);
        // A record of any photo in the library, a deleted one too (restoring it must not leave two photos on one
        // file), or a deleted record of only having browsed it in Local (restoring that one would do the same),
        // other than this photo and its virtual copies, that is on the DNG.
        let held_in_library = |dng: &DngRef| {
            holders
                .get_or_init(|| dng_holders(&s.catalog))
                .iter()
                .any(|o| (!o.local || o.deleted) && o.id != id && o.copy_of != Some(id) && o.dng.same_file_as(dng))
        };
        // earlier in this batch (nothing is committed yet)
        let held_in_batch = |dng: &DngRef| batch.iter().any(|b| b.dng.same_file_as(dng));
        let input_stamp = crate::import::restore_stamp(path);
        match write_or_find_dng_for(s, path, packet, &|dng| {
            let dng = DngRef::new(dng);
            held_in_library(&dng) || held_in_batch(&dng)
        }) {
            Ok(((out, info, file), reused, input_hash, image)) => {
                let mut ops = Vec::new();
                let file_name = Path::new(&out).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let out_ref = DngRef::new(&out);
                // another photo uses it already
                if reused && held_in_library(&out_ref) {
                    skipped.push(json!([id.0, format!("its DNG {file_name} is already in the library")]));
                    continue;
                }
                if reused && held_in_batch(&out_ref) {
                    skipped.push(json!([id.0, format!("its DNG {file_name} is already taken by another photo in this batch")]));
                    continue;
                }
                // A record of only having browsed the DNG (Local) gives way to the photo that comes to its file, in
                // this batch, so undo brings it back; one that holds something of the person's (a rating, an edit, a
                // place in an album) is kept, and then the DNG is not taken: two records would save to one sidecar.
                if reused {
                    let browsed: std::collections::HashSet<String> = holders
                        .get_or_init(|| dng_holders(&s.catalog))
                        .iter()
                        .filter(|o| o.local && !o.deleted && o.id != id && o.copy_of != Some(id) && o.dng.same_file_as(&out_ref))
                        .map(|o| o.dng.path.clone())
                        .collect();
                    let local = s.catalog.local_records_of(&browsed);
                    if !local.kept.is_empty() {
                        skipped.push(json!([
                            id.0,
                            format!("its DNG {file_name} was rated, edited or put in an album while browsing it in Local: it was not taken")
                        ]));
                        continue;
                    }
                    ops.extend(local.untouched.into_iter().map(|id| Op::RemovePhoto { id }));
                }
                let Some(output_hash) = info.content_hash.clone() else {
                    skipped.push(json!([id.0, format!("its DNG {file_name} could not be verified")]));
                    continue;
                };
                let output = crate::import::CopyOutput::new(file, Some(&output_hash), &out);
                relink_converted_source(group, &out, &file_name, &info, &mut ops);
                // A physical Duplicate deliberately does not claim another import of the original.
                if input_hash != output_hash && !ph.content_hash.as_deref().is_some_and(|h| h.contains(":dup")) {
                    ops.push(Op::SetDngOrigin { id, origin: Some(Box::new((input_hash.clone(), output_hash.clone()))) });
                }
                batch.push(PlannedConversion {
                    id,
                    original: path.clone(),
                    dng: out_ref,
                    reused,
                    input_hash,
                    input_stamp,
                    output_hash,
                    image: std::sync::Arc::new(image),
                    output,
                    ops,
                });
            }
            Err(e) => skipped.push(json!([id.0, e])),
        }
    }
    let mut ops = Vec::new();
    let mut converted = Vec::new();
    let mut verified = std::collections::HashMap::new();
    // A changed stamp can require an expensive read. Finish all such reads
    // before checking the whole batch again with only metadata lookups.
    let stamps: Vec<_> = batch
        .iter()
        .map(|plan| {
            let path = &plan.dng.path;
            crate::import::copy_path_stamp(path).filter(|_| plan.output.is_current(path, Some(&plan.output_hash)))
        })
        .collect();
    for (plan, stamp) in batch.iter_mut().zip(stamps) {
        let Some(output_stamp) = stamp.filter(|stamp| crate::import::copy_path_stamp(&plan.dng.path) == Some(*stamp)) else {
            skipped.push(json!([plan.id.0, format!("{} changed before conversion could be committed", plan.dng.path)]));
            continue;
        };
        for op in &plan.ops {
            if let Op::Relink { id, .. } = op
                && let Some(previous) = s.catalog.photo(*id)
            {
                // A stale RAW hash rules out reusing faces, but Redo still
                // has to check the destination against the verified DNG.
                let input = plan.input_stamp.filter(|_| super::missing::stored_hash(previous).is_none_or(|h| h == plan.input_hash));
                verified.insert(
                    *id,
                    crate::ConversionProof {
                        raw: plan.original.clone(),
                        before: input,
                        after: output_stamp,
                        hash: plan.output_hash.clone(),
                        image: plan.image.clone(),
                    },
                );
            }
        }
        converted.push(json!({"id": plan.id.0, "path": plan.dng.path, "original": plan.original, "reused": plan.reused}));
        ops.append(&mut plan.ops);
    }
    let mut result = json!({});
    if !ops.is_empty() {
        let n = converted.len();
        let before: Vec<_> =
            verified.iter().filter(|(_, proof)| proof.before.is_some()).filter_map(|(id, _)| s.catalog.photo(*id).cloned()).collect();
        s.commit_lossless_conversion(&format!("Convert {n} Photo{} to DNG", if n == 1 { "" } else { "s" }), Op::Batch { ops }, verified)
            .map_err(|e| bad(C, e.to_string()))?;
        let warnings = carry_conversion_caches(s, &before);
        if !warnings.is_empty() {
            result["warnings"] = json!(warnings);
        }
    }
    result["converted"] = Value::Array(converted);
    result["skipped"] = Value::Array(skipped);
    Ok(result)
}

/// The conversion keeps the raw data and gives the photo the DNG's content identity: what was made from the
/// raw under the old one (its Smart Preview, its AI Denoise picture) moves to the new, so the photo keeps editing
/// offline and keeps its denoised picture. A proxy the new identity cannot use (another raw interpretation, an
/// ORF's of unknown decoder) is left alone.
fn carry_conversion_caches(s: &mut Session, before: &[std::sync::Arc<lightcraft_catalog::Photo>]) -> Vec<Value> {
    #[cfg(target_arch = "wasm32")]
    let warnings = Vec::new();
    #[cfg(not(target_arch = "wasm32"))]
    let mut warnings = Vec::new();
    for old in before {
        let Some(new) = s.catalog.photo(old.id).cloned() else { continue };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = s.media.smart_dir.as_deref() {
            let target = crate::smart::PreviewPath::new(dir, &new);
            match crate::smart::PreviewPath::new(dir, old).carry_to(&target) {
                Ok(true) => s.media.smart_availability.invalidate(&target.candidates()),
                Ok(false) => {}
                Err(e) => warnings.push(json!([
                    old.id.0,
                    format!("DNG converted but Smart Preview could not be copied. Run Build Smart Previews before going offline. {e}")
                ])),
            }
        }
        s.denoise_carry_over(old, &new);
    }
    warnings
}

fn converted_source_group<'a>(photo: &'a Photo, copies: &'a [Arc<Photo>]) -> impl Iterator<Item = &'a Photo> + Clone {
    // Independently relinked copies keep their own source.
    copies.iter().map(Arc::as_ref).filter(move |copy| shares_reload_source(copy, photo)).chain(std::iter::once(photo))
}

fn relink_converted_source<'a>(
    group: impl Iterator<Item = &'a Photo> + Clone,
    path: &str,
    file_name: &str,
    info: &crate::media::ProbeInfo,
    ops: &mut Vec<Op>,
) {
    for copy in group.clone() {
        ops.push(Op::Relink {
            id: copy.id,
            file_name: file_name.into(),
            source: Source::File { path: path.into() },
            format: Some(info.format.clone()),
            kind: Some(info.kind),
        });
        ops.extend(content_facts_op(copy.id, copy, &info.format, info));
        ops.extend(reload_wb_op(copy, info, &info.meta.camera, false));
        ops.extend(fuji_recipe_op(copy, &info.meta));
        let lens = converted_lens(copy, info);
        if lens.as_ref() != copy.embedded_lens.as_deref() {
            ops.push(Op::SetEmbeddedLens { id: copy.id, lens: lens.map(Box::new) });
        }
    }
    // A lens lookup may obtain different facts from the converted file.
    ops.extend(group.filter_map(clear_lens_miss));
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "photo.convertToDng",
        "Convert to DNG",
        ["Photo"],
        None,
        "{ids?} — write each raw photo as a lossless DNG next to it (settings embedded) and relink the photo to it; originals are kept. A DNG next to it that holds the same raw data and sensor/colour tags is reused instead of writing another (`reused`); a reused DNG keeps the settings it was written with, which may be older than the library's, and Local browse records of it that hold nothing of the person's are removed. Skip a photo if another photo (including a deleted one) already uses its DNG, or if the photo or a virtual copy sharing its source uses the Infrared camera look. → {converted: [{id, path, original, reused}], skipped, warnings?: [[id, message]]}",
        has_selection,
        convert
    )]
}

/// Edit in an external editor, the engine half: render the photo with its edits as a 16-bit
/// TIFF (or PSD, or 8-bit) next to the original (`<name>-Edit.tif`, never overwriting), add it to
/// the library and stack it on top of the original. The host opens the file in the editor.
/// A photo that fails after another got its copy is reported in the result's `notMade`, not as an error.
fn edit_external(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.editExternal";
    s.refuse_while_trashing(C)?;
    let mut ids = s.targets(p)?;
    // one copy a photo, however often `ids` names it: never both copied and in `notMade`
    let mut named = std::collections::HashSet::new();
    ids.retain(|id| named.insert(*id));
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
    // one undo step for what Edit In did (a copy refreshed from its file, the render added, stacked): even when a later
    // photo fails, what was done for the earlier ones is one step. The first failure ends it (a full disk should not
    // render 50 times). The copies made before it are in the library, so they are the result, with the photos that got
    // none (#6116)
    let commits = s.commits();
    let mut failed = None;
    let mut not_made = Vec::new();
    let mut ids = ids.into_iter();
    for id in ids.by_ref() {
        match edit_copy(s, p, id, &opts) {
            Ok(copy) => copies.push(copy),
            Err(e) => {
                failed = Some((id, e));
                break;
            }
        }
    }
    s.merge_undo(usize::try_from(s.commits().wrapping_sub(commits)).unwrap_or(usize::MAX), "Edit Copy for External Editor");
    if let Some((id, e)) = failed {
        // (the error's message says what was left as it was for that photo)
        if copies.is_empty() {
            return Err(e);
        }
        not_made.push(json!({"id": id.0, "error": e.to_string()}));
    }
    not_made.extend(ids.map(|id| json!({"id": id.0})));
    // the copies made before a failure stay in the library, so what was left as it was for them is told too
    let warnings: Vec<Value> = copies.iter().filter_map(|c| c["warnings"].as_array()).flatten().cloned().collect();
    let new: Vec<lightcraft_catalog::PhotoId> = copies.iter().filter_map(|c| c["id"].as_u64()).map(lightcraft_catalog::PhotoId).collect();
    s.selection = crate::Selection { active: new.first().copied(), ids: new };
    let first = copies.first().cloned().unwrap_or(Value::Null);
    let mut result = stacked_result(
        json!({"path": first["path"], "id": first["id"], "original": first["original"], "copies": copies}),
        copies.iter().all(|c| c["stacked"] == true),
    );
    if !not_made.is_empty() {
        result["notMade"] = Value::Array(not_made);
    }
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    // a full disk can fail a render and then the catalog save: the copies on disk are still told
    s.not_saved_in_result = true;
    Ok(result)
}

/// Most photos one Edit In renders (each becomes a full-size file on disk and a library photo).
const MAX_EDIT_COPIES: usize = 50;

/// `e` with what Edit In left as it was (`warnings`, each with its `warning` text) said in its message, so a failure
/// after some photos were handled does not hide them.
fn with_warnings(e: crate::EngineError, warnings: &[Value]) -> crate::EngineError {
    if warnings.is_empty() {
        return e;
    }
    let said: Vec<&str> = warnings.iter().filter_map(|w| w["warning"].as_str()).collect();
    let also = |msg: String| format!("{msg} (also: {})", said.join("; "));
    match e {
        crate::EngineError::BadParams { cmd, msg } => crate::EngineError::BadParams { cmd, msg: also(msg) },
        crate::EngineError::Other(msg) => crate::EngineError::Other(also(msg)),
        // (a catalog error carries what the session needs to take back a partly applied step: left as it is)
        other => other,
    }
}

/// One photo's edit copy for [`edit_external`]: rendered with `opts` next to its original (a demo
/// photo into `dir`), added to the library and stacked on top of the original, expanded. Its result
/// carries the `warnings` gathered on the way, and so does the message of an error.
fn edit_copy(s: &mut Session, p: &Value, id: lightcraft_catalog::PhotoId, opts: &crate::export::ExportOptions) -> Result<Value> {
    let mut warnings = Vec::new();
    match edit_copy_inner(s, p, id, opts, &mut warnings) {
        Ok(mut copy) => {
            if !warnings.is_empty() {
                copy["warnings"] = json!(warnings);
            }
            Ok(copy)
        }
        Err(e) => Err(with_warnings(e, &warnings)),
    }
}

fn edit_copy_inner(
    s: &mut Session,
    p: &Value,
    id: lightcraft_catalog::PhotoId,
    opts: &crate::export::ExportOptions,
    warnings: &mut Vec<Value>,
) -> Result<Value> {
    const C: &str = "photo.editExternal";
    let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad(C, format!("no photo {}", id.0)))?;
    let dir = match &ph.source {
        Source::File { path } => Path::new(path).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
        Source::Demo { .. } => match super::str_param(p, "dir") {
            Some(d) => d.to_string(),
            None => return Err(bad(C, "a generated demo photo has no folder: give `dir`")),
        },
    };
    let mut write = crate::export::write_file_durable;
    let to = crate::export::Destination { dir: dir.clone(), exact: None };
    // The render is never placed at a path a library record holds, in the library or in Recently Deleted, even when no
    // file is there now (a copy trashed and its file deleted): import would take it for that photo by its path alone,
    // a duplicate that proves nothing about the content, and that record would then stand for a file it never read
    // (other dimensions and content once the original's edits changed). Beside it, the render is matched by content:
    // an unchanged one still brings back and relinks a trashed copy whose file is gone ([`prove_match`]).
    // A record can spell its path another way than the render's (`dir/./beach-Edit.tif`, another letter case, a linked
    // folder): its file is gone, so only the path tells, and it is compared by file name (letter case and Unicode form
    // ignored, whatever the volume: on one that tells them apart, the render then only takes another free name) and folder
    // ([`same_place`]).
    let mut held: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for p in s.catalog.photos() {
        if let Source::File { path } = &p.source {
            held.entry(name_key(path)).or_default().push(path.clone());
        }
    }
    let native = crate::export::Disk::native();
    let taken = |path: &str| held.get(&name_key(path)).is_some_and(|paths| paths.iter().any(|h| same_place(h, path))) || (native.exists)(path);
    // The edit copy becomes a library photo. Publish it durably even under Unique.
    let disk = crate::export::Disk { publish_new: Some(lightcraft_catalog::safe_file::write_new_group_durable), exists: &taken, ..native };
    let files = crate::export::export_batch(s, &[id], opts, &to, &mut write, disk).map_err(|e| bad(C, e))?;
    let out = files.first().and_then(|entry| entry["path"].as_str()).ok_or_else(|| bad(C, "nothing was written"))?.to_string();
    // A photo in Recently Deleted is matched by its content too: import is told to leave a trashed match where it is
    // (`onDeleted: skip`, so it comes back among the duplicates, as a photo in the library does), and Edit In restores
    // only its own edit copy ([`prove_match`]).
    // A match counts only while the photo's file still holds the content the library stored for it: once an editor
    // saved over the last edit copy, the render is no copy of it, so import adds it and names that photo among
    // `changed` ([`crate::import::holder`]).
    let name = opts.file_name_for(&ph, 1);
    // An edit copy whose file is gone has no file that could prove it ([`prove_match`]), and import still takes the
    // render for its duplicate (a missing file counts, so Find Missing can relink it), but an unchanged render is that
    // copy again: it is relinked to the render (#3628), and restored when it is in Recently Deleted (#3617), as Restore
    // follows a photo's content
    if let Some(copy) = gone_copy_for(s, &out, &name, &dir) {
        let (copy, path, restored, stacked) = reused_copy(s, copy, id, &out)?;
        let mut copy = stacked_result(json!({"path": path, "id": copy, "original": id.0}), stacked);
        if restored {
            copy["restored"] = json!(true);
        }
        return Ok(copy);
    }
    let r = s.execute("library.import", &json!({"paths": [out], "onDeleted": "skip"}))?;
    // Each photo import found changed on disk: only this photo's own edit copy (in its folder, named as Edit In names
    // it: [`is_edit_copy_name`]) is reloaded from disk once the render is in the library, by Reload from Disk itself
    // (`photo.reload`: everything its file says now, for it and the virtual copies that share the file). Any other
    // photo that once held these bytes (a delivery copy in another folder, say) is no business of Edit In: its record
    // is left as it was (Synchronize Folder finds it changed) and a warning says so, as for one in Recently Deleted,
    // which stays exactly as the person trashed it. One whose file is gone is left as it is, flagged missing.
    let mut to_reload: Vec<(lightcraft_catalog::PhotoId, String)> = Vec::new();
    let mut seen_files: Vec<String> = Vec::new();
    let changed = r["changed"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(lightcraft_catalog::PhotoId);
    for stale in changed {
        let file = photo_path(s, stale);
        if file.is_empty() || seen_files.contains(&file) || !Path::new(&file).exists() {
            continue;
        }
        seen_files.push(file.clone());
        let family: Vec<&Photo> = s.catalog.photos().filter(|p| matches!(&p.source, Source::File { path } if *path == file)).map(|p| &**p).collect();
        // (`reason`, for a frontend to tell them apart: "trashed" or "changed")
        if family.iter().any(|p| p.deleted) {
            let why = format!("{file} changed on disk since the library read it, and its photo is in Recently Deleted");
            push_failure(s, warnings, stale, file, "trashed", why);
        } else if !is_edit_copy_name(&name, &dir, &file) {
            push_failure(s, warnings, stale, file.clone(), "changed", format!("{file} changed on disk since the library read it"));
        } else {
            let owner = s.catalog.photo(stale).and_then(|p| file_owner(s, p)).map_or(stale, |o| o.id);
            to_reload.push((owner, file));
        }
    }
    let reuse = prove_match(s, &r, &out, &name, &dir);
    // the warnings gathered on the way are the caller's: in the result, or said in the message of an error
    let (copy, path, restored, stacked) = match (r["imported"].get(0).and_then(Value::as_u64), reuse) {
        (Some(new), _) => {
            let stacked = stack_on_top(s, new, id.0);
            (new, out, false, stacked)
        }
        (None, Some(copy)) => match reused_copy(s, copy, id, &out) {
            Ok(reused) => reused,
            Err(e) => {
                left_changed(s, warnings, &to_reload);
                return Err(e);
            }
        },
        (None, None) => {
            let _ = std::fs::remove_file(&out);
            left_changed(s, warnings, &to_reload);
            return Err(bad(C, not_added_reason(s, &r)));
        }
    };
    // The render is in the library: only now is each changed photo in the library proved stale reloaded, by Reload
    // from Disk itself (when it fails, the photo keeps its record and a warning says so)
    for (stale, file) in to_reload {
        let failure = match s.execute("photo.reload", &json!({"ids": [stale.0]})) {
            Ok(reloaded) => reloaded["failed"].get(0).map(|f| {
                let path = f["path"].as_str().map_or_else(|| file.clone(), str::to_string);
                let why = f["error"].as_str().unwrap_or("it could not be read");
                (path.clone(), format!("{path} changed on disk since the library read it, and could not be read again ({why})"))
            }),
            Err(e) => Some((file.clone(), format!("{file} changed on disk since the library read it, and could not be read again ({e})"))),
        };
        if let Some((path, why)) = failure {
            push_failure(s, warnings, stale, path, "unreadable", why);
        }
    }
    let mut copy = stacked_result(json!({"path": path, "id": copy, "original": id.0}), stacked);
    if restored {
        // a copy brought back from Recently Deleted is said, never restored silently
        copy["restored"] = json!(true);
    }
    Ok(copy)
}

/// Add to `warnings` that Edit In left library photo `stale` (a photo import matched) as it was: `path` changed on disk,
/// `why` in words and `reason` for a frontend ("unreadable", "trashed", or "changed": a photo that is not this photo's
/// edit copy, or one left as it was because Edit In failed).
fn push_failure(s: &Session, warnings: &mut Vec<Value>, stale: lightcraft_catalog::PhotoId, path: String, reason: &str, why: String) {
    // (named by the photo whose file it is, not by whichever of its virtual copies import matched, nor by a master
    // removed for good: [`file_owner`]; with no owner, by the photo import matched)
    let master = s.catalog.photo(stale).and_then(|p| file_owner(s, p)).map_or(stale, |o| o.id);
    warnings.push(json!({"id": master.0, "path": path, "reason": reason, "warning": format!("{why}: its photo was left as it was")}));
}

/// Add to `warnings`, when Edit In fails, that each photo in `to_reload` (proved changed on disk, its file read) was left
/// as it was: it is reloaded only once the render is in the library.
fn left_changed(s: &Session, warnings: &mut Vec<Value>, to_reload: &[(lightcraft_catalog::PhotoId, String)]) {
    for (stale, file) in to_reload {
        push_failure(s, warnings, *stale, file.clone(), "changed", format!("{file} changed on disk since the library read it"));
    }
}

/// The edit copy of this photo that the import of the render `out` (`r`) matched, to reuse (and restore from Recently
/// Deleted), if it is one. `name` is the render's file name and `dir` its folder.
///
/// Import matched it by content only while its file holds the content the library stored for it, or can't be looked
/// at ([`crate::import::holder`]), so its file is asked again here, as the import found it (its stamp and what the
/// import read of it; nothing is read again here): a copy is reused only while its file holds exactly the render. A
/// file that can't be looked at proves nothing.
///
/// Only the name proves which photo a copy was made from: in `dir` and named as Edit In names this photo's copy now
/// (`<name>-Edit…`). Nothing else does. Same bytes don't; neither does a stack with the original (anyone can stack an
/// unrelated photo with it by hand) nor a name shaped like an edit copy of some other photo (`holiday-Edit.tif`). A
/// photo that isn't proved is never handed to the editor, which would save over it. So a copy made before the original
/// was renamed is not reused while it holds exactly the render: Edit In fails with the "same content" error and
/// changes nothing (that copy and its file are left as they were). Only a stored link from a copy to its original
/// can prove the rename case (#6138).
fn prove_match(s: &Session, r: &Value, out: &str, name: &str, dir: &str) -> Option<lightcraft_catalog::PhotoId> {
    if r["imported"].get(0).is_some() {
        return None;
    }
    let ph = r["duplicates"].get(0).and_then(|d| d["existing"].as_u64()).and_then(|i| s.catalog.photo(lightcraft_catalog::PhotoId(i)))?;
    let Source::File { path } = &ph.source else { return None };
    // Of the photos holding the matched content, import names the newest: a virtual copy of the edit copy shares its
    // file, bytes and hash. The edit copy is the photo whose file it is ([`file_owner`]): a virtual copy is never
    // restacked or restored while its master holds the file.
    let owner = file_owner(s, ph)?;
    // A match by the render's own path proves nothing about content (that record never read this file): the render is
    // never placed at a path a record holds ([`edit_copy`]), so such a record was not made from it and is never reused.
    // The record can still name the render's own file by another spelling of its path (a `.` or `..` segment, the other
    // slash, another letter case, a linked folder: #6158), when that record's file was gone. It is then this photo's
    // copy only when the content hash it stored is the render's, and its name is the render's own; the render is kept
    // as its file ([`reused_copy`]).
    if path == out {
        return None;
    }
    let stored = crate::cmd::missing::stored_hash(ph)?;
    let is_render = is_same_file(path, out);
    if is_render && crate::cmd::missing::file_hash(out).as_deref() != Some(stored) {
        return None;
    }
    let copy = is_render || s.content_memo.holds(path, stored, &ph.imported, &crate::import::Reading::NONE) == crate::import::Holds::Yes;
    // only a copy this command could have made: next to the original and named `<name>-Edit…` (see above)
    let named = if is_render { out } else { path.as_str() };
    (copy && is_edit_copy_name(name, dir, named)).then_some(owner.id)
}

/// The edit copy of this photo, in the library or in Recently Deleted, that the render `out` stands in for
/// ([`edit_copy`]): its file is gone, it is the one record of that file and no virtual copy (relinking one record while
/// another still points at the old path would leave a master and its virtual copies on different files), it is named
/// and placed as this photo's edit copy ([`is_edit_copy_name`]), and the content hash it stored is the render's. The
/// newest such copy; the render is read only when there is one to compare.
fn gone_copy_for(s: &Session, out: &str, name: &str, dir: &str) -> Option<lightcraft_catalog::PhotoId> {
    // (relinked only onto a path no other record holds, as import does)
    if s.catalog.photos().any(|p| matches!(&p.source, Source::File { path } if path == out)) {
        return None;
    }
    let mut candidates: Vec<&Photo> = s
        .catalog
        .photos()
        .filter(|p| !p.local && p.copy_of.is_none())
        .filter(|p| match &p.source {
            Source::File { path } => {
                is_edit_copy_name(name, dir, path)
                    && matches!(Path::new(path).try_exists(), Ok(false))
                    && !s.catalog.photos().any(|q| q.id != p.id && q.source == p.source)
            }
            Source::Demo { .. } => false,
        })
        .map(|p| &**p)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let render = crate::cmd::missing::file_hash(out)?;
    candidates.sort_by_key(|p| std::cmp::Reverse(p.id.0));
    candidates.into_iter().find(|p| crate::cmd::missing::stored_hash(p) == Some(render.as_str())).map(|p| p.id)
}

/// The photo whose file `ph`, a photo import matched, holds: the one Edit In may reuse. A photo that is no virtual copy
/// owns its file. A virtual copy's master owns it only while the master still holds that file (one relinked elsewhere
/// does not). A master removed for good leaves its virtual copies with a `copy_of` naming no photo; they are then the
/// only records of the file (as [`file_family`] counts them), and the oldest of them in the library owns it, its
/// settings untouched. One in Recently Deleted is never the owner: Edit In would restore it.
fn file_owner<'a>(s: &'a Session, ph: &'a lightcraft_catalog::Photo) -> Option<&'a lightcraft_catalog::Photo> {
    let Some(master) = ph.copy_of else { return Some(ph) };
    if let Some(m) = s.catalog.photo(master) {
        return (m.source == ph.source).then_some(&**m);
    }
    s.catalog.photos().filter(|p| p.copy_of == Some(master) && p.source == ph.source && !p.deleted).min_by_key(|p| p.id.0).map(|p| &**p)
}

/// Reuse `copy`, an edit copy of `original` that [`prove_match`] proved holds the render `out`, or one whose file is gone
/// that [`gone_copy_for`] found → (its id, its path): it is restored from Recently Deleted, relinked to `out` when its
/// own file is gone, ends on top of the original's
/// stack, and the render, an orphan nobody would ever see (#3617), is removed unless the copy now uses it. Whether it
/// was restored, and whether it is stacked with the original, come back too.
fn reused_copy(
    s: &mut Session,
    copy: lightcraft_catalog::PhotoId,
    original: lightcraft_catalog::PhotoId,
    out: &str,
) -> Result<(u64, String, bool, bool)> {
    const C: &str = "photo.editExternal";
    let Some((deleted, path)) = s.catalog.photo(copy).and_then(|p| match &p.source {
        Source::File { path } => Some((p.deleted, path.clone())),
        Source::Demo { .. } => None,
    }) else {
        let _ = std::fs::remove_file(out);
        return Err(bad(C, "the edit copy was not added: the photo it matched has no file"));
    };
    let mut path = path;
    // as import brings back a trashed photo whose file it is given
    let mut ops = Vec::new();
    if deleted {
        ops.push(Op::SetDeleted { id: copy, deleted: false, deleted_at: None });
    }
    if path != out && !Path::new(&path).exists() {
        ops.push(crate::cmd::missing::relink_op(copy, out));
        path = out.to_string();
    }
    if !ops.is_empty() {
        let label = if deleted { "Restore Edit Copy" } else { "Relink Edit Copy" };
        if let Err(e) = s.commit(label, Op::Batch { ops }) {
            // (no record holds the render: it would stay beside the original as an orphan)
            let _ = std::fs::remove_file(out);
            return Err(bad(C, e.to_string()));
        }
    }
    // (the copy's record can name the render's file by another spelling: then it is the copy's file and stays, #6158)
    if !is_same_file(&path, out) {
        let _ = std::fs::remove_file(out);
    }
    // as for a new copy, it ends on top of the original's stack and the stack is open, so both show: a restored
    // copy left its stack when it was deleted, and one still in it may be under the original or collapsed
    let shown = s.catalog.stack_of(copy).is_some_and(|st| st.photos.contains(&original) && st.top() == copy && !st.collapsed);
    let stacked = shown || stack_on_top(s, copy.0, original.0);
    Ok((copy.0, path, deleted, stacked))
}

/// Whether paths `a` and `b` name one file, whatever their spelling (as export placement checks it).
fn is_same_file(a: &str, b: &str) -> bool {
    a == b || (crate::export::Disk::native().same_file)(a, b)
}

/// The file name of `path` as export compares names ([`crate::export::fold_key`]: letter case and Unicode forms
/// ignored): the key under which [`edit_copy`] finds the records that may hold it.
fn name_key(path: &str) -> String {
    Path::new(path).file_name().map(|n| crate::export::fold_key(&n.to_string_lossy())).unwrap_or_default()
}

/// Whether paths `a` and `b` may name one place, whether or not a file is there: the same file name
/// ([`name_key`]) in one folder, its path spelled with `.` or `..` segments or not, or a folder that is the other one on disk
/// (a linked folder, another letter case on a volume that ignores it).
fn same_place(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let key = name_key(a);
    if key.is_empty() || key != name_key(b) {
        return false;
    }
    let (a, b) = (Path::new(a), Path::new(b));
    let (Some(da), Some(db)) = (a.parent(), b.parent()) else { return false };
    let (la, lb) = (lexical(da), lexical(db));
    la == lb || is_same_file(&da.to_string_lossy(), &db.to_string_lossy()) || is_same_file(&la.to_string_lossy(), &lb.to_string_lossy())
}

/// `path` with its `.` segments dropped and each `..` taking back the folder before it, as written (no link followed).
fn lexical(path: &Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The file path of library photo `id`, for a message (empty when it has none).
fn photo_path(s: &Session, id: lightcraft_catalog::PhotoId) -> String {
    match s.catalog.photo(id).map(|p| &p.source) {
        Some(Source::File { path }) => path.clone(),
        _ => String::new(),
    }
}

/// Why Edit In's render was not added to the library (`r`, its import's report), for the error it returns.
fn not_added_reason(s: &Session, r: &Value) -> String {
    if let Some(f) = r["failed"].get(0) {
        // (`[path, error]`)
        return format!("the edit copy could not be added to the library: {}", f[1].as_str().unwrap_or("its file could not be read"));
    }
    let existing = r["duplicates"].get(0).and_then(|d| d["existing"].as_u64()).and_then(|i| s.catalog.photo(lightcraft_catalog::PhotoId(i)));
    // Import names the newest photo holding the content, which may be a virtual copy of the file's owner: the reason
    // is the owner ([`file_owner`]), the photo Edit In would have reused. A virtual copy is named only when no photo
    // owns the file (its master was removed for good and every copy is in Recently Deleted).
    let Some((ph, Source::File { path })) = existing.map(|p| (p, &p.source)) else {
        return "the edit copy was not added: the library already has a photo with the same content".into();
    };
    // (a match whose file is missing or can't be read counts for import, and proves nothing here: [`gone_copy_for`] takes
    // only a copy that is its file's one record)
    if !Path::new(path).is_file() {
        let place = if ph.deleted { "Recently Deleted has" } else { "the library already has" };
        return format!(
            "the edit copy was not added: {place} a photo with the same content whose file is missing or can't be read ({path}): it was left as it was"
        );
    }
    match file_owner(s, ph).map(|o| o.deleted) {
        Some(true) => format!(
            "the edit copy was not added: Recently Deleted has a photo with the same content ({path}), which is not an edit copy of this photo: it was left there"
        ),
        // (Edit In never restores a virtual copy, also when its master was removed for good)
        None if ph.deleted => format!(
            "the edit copy was not added: Recently Deleted has a virtual copy with the same content ({path}), which Edit In does not restore: it was left there"
        ),
        _ => format!(
            "the edit copy was not added: the library already has a photo with the same content ({path}), which is not an edit copy of this photo or has no file there"
        ),
    }
}

/// A duplicate is eligible only in the destination folder and under a name this export can produce.
fn is_edit_copy_name(export_name: &str, dir: &str, copy: &str) -> bool {
    let copy = Path::new(copy);
    // The folder by any spelling of its path (a record may name it with a `..` segment), but only as the folder itself on
    // disk: `edit/link/..` is not `edit` when `link` is a linked folder elsewhere, so `..` is never taken back by the
    // spelling alone ([`lexical`] would make a copy in another folder this photo's, to be handed to the editor). A folder
    // whose identity can't be read is not this one.
    copy.parent().is_some_and(|p| p == Path::new(dir) || is_same_file(&p.to_string_lossy(), dir))
        && copy.file_name().and_then(|s| s.to_str()).is_some_and(|name| crate::export::matches_export_name(export_name, name))
}

/// Stack an edit copy on top of its original, expanded so both show. Whether it worked.
fn stack_on_top(s: &mut Session, copy: u64, original: u64) -> bool {
    match s.execute("stack.group", &json!({"ids": [copy, original], "top": copy, "collapsed": false})) {
        Ok(_) => true,
        Err(e) => {
            log::warn!("the edit copy was added but not stacked with its original: {e}");
            false
        }
    }
}

/// An edit copy's result, which says when the copy was added but not stacked with its original (#5982).
fn stacked_result(mut result: Value, stacked: bool) -> Value {
    result["stacked"] = json!(stacked);
    if !stacked {
        result["warning"] = json!("the edit copy was added but could not be stacked with its original");
    }
    result
}

/// The op that brings a photo up to date with what its file is now (`info`, a fresh probe), or
/// `None` when nothing changed. Covers a raw that became decodable (or stopped being: a different
/// file relinked), i.e. a change of [`lightcraft_catalog::Photo::preview_only`], and a
/// preview-only photo this version hasn't checked yet: its stamp is refreshed so it isn't probed
/// again (see [`lightcraft_catalog::Photo::preview_checked`]).
pub(crate) fn content_op(id: lightcraft_catalog::PhotoId, ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> Option<Op> {
    // A partial probe must not erase the catalog's classification when it has no format.
    let known_type = !info.format.is_empty();
    let format = if known_type { &info.format } else { &ph.format };
    let classification = (known_type && (ph.kind != info.kind || ph.format != info.format)).then(|| Op::Relink {
        id,
        file_name: ph.file_name.clone(),
        source: ph.source.clone(),
        format: Some(info.format.clone()),
        kind: Some(info.kind),
    });
    match (classification, content_facts_op(id, ph, format, info)) {
        (Some(classification), Some(content)) => Some(Op::Batch { ops: vec![classification, content] }),
        (Some(op), None) | (None, Some(op)) => Some(op),
        (None, None) => None,
    }
}

/// Content facts after a caller's classification change, stamped for its effective format.
pub(crate) fn content_facts_op(
    id: lightcraft_catalog::PhotoId,
    ph: &lightcraft_catalog::Photo,
    format: &str,
    info: &crate::media::ProbeInfo,
) -> Option<Op> {
    let preview_checked = if info.kind == MediaKind::Raw
        && info.preview_only.is_none()
        && !format.eq_ignore_ascii_case("ORF")
        && (ph.preview_only.is_some() || ph.sensor_promoted)
    {
        lightcraft_catalog::SENSOR_PROMOTION_STAMP.to_owned()
    } else {
        lightcraft_catalog::preview_stamp_for(format, &info.preview_only)
    };
    let same = info.content_hash == ph.content_hash
        && info.file_size == ph.file_size
        && (info.width, info.height) == (ph.width, ph.height)
        && info.preview_only == ph.preview_only
        && preview_checked == ph.content_stamp();
    (!same).then(|| Op::SetContent {
        id,
        width: info.width,
        height: info.height,
        file_size: info.file_size,
        content_hash: info.content_hash.clone(),
        preview_only: info.preview_only.clone(),
        preview_checked,
    })
}

/// What a read of its file gives a chosen photo ([`fill_missing_meta_for`]): a current one (`current`) takes the names
/// the file states and may replace the file's recipe; otherwise it only fills empty fields.
#[cfg(test)]
pub(crate) fn fill_missing_meta(
    id: lightcraft_catalog::PhotoId,
    ph: &lightcraft_catalog::Photo,
    info: &crate::media::ProbeInfo,
    current: bool,
) -> Vec<Op> {
    fill_missing_meta_for(id, ph, info, current, current.then_some(NameRule::File), is_generated_dng(ph, info))
}

/// Whether `info` probed a DNG LightCraft wrote, byte for byte as `ph` has it: the file holds no MakerNote.
/// Either the photo records that conversion ([`lightcraft_catalog::Photo::dng_origin`]), or the file says
/// so itself ([`crate::media::ProbeInfo::generated_dng`]) and is the one the photo stored (a converted
/// physical Duplicate records no origin). A DNG replaced since, or any other file, is not.
pub(crate) fn is_generated_dng(ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> bool {
    let hash = info.content_hash.as_deref().map(|h| h.split(':').next().unwrap_or(h));
    let origin = ph.dng_origin.as_deref().is_some_and(|(_, output)| hash == Some(output.as_str()));
    origin || (info.generated_dng && hash.is_some() && hash == super::missing::stored_hash(ph))
}

/// [`is_generated_dng`] for a photo that may be a virtual copy: the conversion is recorded on its original.
pub(crate) fn shares_generated_dng(cat: &lightcraft_catalog::Catalog, ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> bool {
    is_generated_dng(ph, info) || ph.copy_of.and_then(|id| cat.photo(id)).is_some_and(|root| is_generated_dng(root, info))
}

/// Whether the catalog records `ph` (or the original it is a copy of) as the DNG a conversion wrote, as it
/// stands now. Without a probe of the file nothing else can tell: that file holds no MakerNote, so no
/// later read gives the recipe stored from the raw back, and the paths that cannot probe keep it.
pub(crate) fn converted_dng(cat: &lightcraft_catalog::Catalog, ph: &lightcraft_catalog::Photo) -> bool {
    let hash = super::missing::stored_hash(ph);
    hash.is_some()
        && std::iter::once(ph)
            .chain(ph.copy_of.and_then(|id| cat.photo(id)).map(|root| root.as_ref()))
            .any(|p| p.dng_origin.as_deref().is_some_and(|(_, output)| Some(output.as_str()) == hash))
}

/// Fills empty camera fields and the capture time; `names` also replaces camera and lens names ([`take_source_names`]).
fn fill_missing_meta_for(
    id: lightcraft_catalog::PhotoId,
    ph: &lightcraft_catalog::Photo,
    info: &crate::media::ProbeInfo,
    refresh_recipe: bool,
    names: Option<NameRule>,
    generated_dng: bool,
) -> Vec<Op> {
    let mut m = ph.meta.clone();
    if let Some(rule) = names {
        take_source_names(&mut m, &info.meta, lens_chosen(ph), rule);
    }
    fill_empty_meta(&mut m, &info.meta);
    if refresh_recipe {
        adopt_fuji_recipe(&mut m, &info.meta, generated_dng);
    }
    let mut ops = Vec::new();
    if m != ph.meta {
        ops.push(Op::SetMeta { id, meta: Box::new(m) });
    }
    if ph.captured.is_none() && info.captured.is_some() {
        ops.push(Op::SetCaptured { id, captured: info.captured.clone() });
    }
    ops
}

/// Which camera and lens names of a photo a read of its file replaces ([`take_source_names`]).
pub(crate) enum NameRule<'a> {
    /// Each name the file states (a photo chosen for Reload, or Relink to another file).
    File,
    /// Only an empty name: Relink found the same bytes at a new place, and a name the catalog has may be the person's
    /// correction.
    Empty,
    /// A photo of the virtual-copy family that was not chosen, and the stored metadata, from before the read, of the
    /// family members it is measured against (they share its file). Such a photo keeps its metadata as it has it (an
    /// empty field is not filled): a name follows the file only where it is one of theirs, the name of the shared file,
    /// so the camera and lens filters list one body and one lens for the file. A copy with a name of its own keeps it.
    Shared(&'a [&'a lightcraft_catalog::Meta]),
}

/// The camera or lens name a read of a photo's file gives it: the one the file states (it was corrected since), else the
/// names stored by an earlier read, as a file that states none says nothing (issue #4182).
/// `keep_catalog`: a name the catalog has stays ([`NameRule::Empty`]); only an empty one is filled.
pub(crate) fn source_name<'a>(file: &'a str, catalog: &'a str, keep_catalog: bool) -> &'a str {
    if file.trim().is_empty() || (keep_catalog && !catalog.is_empty()) { catalog } else { file }
}

/// Gives `m` the camera and lens names (camera, make, lens, lens make) of `src`, its file's, by [`source_name`];
/// returns whether any changed. Relink and Reload share it.
///
/// A file whose camera or lens name is the photo's film camera or film lens states the film gear, not the device that
/// took the picture: an export can put the film camera in the Exif and record the device only in the file's XMP or
/// the sidecar (`lc:scanCamera`), which a read of the file without it does not give. The photo keeps its device then.
///
/// `lens_chosen`: the photo's lens profile was chosen by hand, which gave its Lens field the profile's name (issue
/// #1049); the lens name stays, as the profile does. The lens make was not chosen and follows the file.
///
/// `rule`: which of the photo's names the file's replace.
pub(crate) fn take_source_names(m: &mut lightcraft_catalog::Meta, src: &lightcraft_catalog::Meta, lens_chosen: bool, rule: NameRule) -> bool {
    let own = |mine: &str, of: fn(&lightcraft_catalog::Meta) -> &str| match rule {
        NameRule::Shared(stored) => mine.is_empty() || !stored.iter().any(|stored| of(stored) == mine),
        NameRule::File | NameRule::Empty => false,
    };
    let keep_catalog = matches!(rule, NameRule::Empty);
    let (film_camera, film_lens) = states_film_gear(m, src);
    let mut changed = false;
    let fields: [(&mut String, &String, bool, fn(&lightcraft_catalog::Meta) -> &str); 4] = [
        (&mut m.camera, &src.camera, film_camera, |m| &m.camera),
        (&mut m.make, &src.make, film_camera, |m| &m.make),
        (&mut m.lens, &src.lens, film_lens || lens_chosen, |m| &m.lens),
        (&mut m.lens_make, &src.lens_make, film_lens, |m| &m.lens_make),
    ];
    for (mine, file, film, of) in fields {
        let name = if film || own(mine, of) { mine.as_str() } else { source_name(file, mine, keep_catalog) };
        if name != mine.as_str() {
            *mine = name.to_owned();
            changed = true;
        }
    }
    changed
}

/// Whether `src`, a file's metadata, names `m`'s film camera and film lens as its camera and lens: it states the film
/// gear, not the device ([`take_source_names`]), so those names give the photo neither a device nor its make.
///
/// A file's camera name is its make and model joined ([`lightcraft_catalog::Meta::make`]), so a film camera named by
/// its model alone ("K1000") is also the one a file names as make "Pentax" and model "K1000". The lens name is the
/// file's lens model as it stands.
fn states_film_gear(m: &lightcraft_catalog::Meta, src: &lightcraft_catalog::Meta) -> (bool, bool) {
    // the names are typed by hand, so their letter case says nothing
    let film = |gear: &str, named: &str| !gear.trim().is_empty() && named.trim().eq_ignore_ascii_case(gear.trim());
    let (camera, make) = (src.camera.trim(), src.make.trim());
    let model = camera.strip_prefix(make).filter(|rest| !make.is_empty() && rest.starts_with(char::is_whitespace));
    let film_camera = film(&m.film_camera, camera) || model.is_some_and(|model| film(&m.film_camera, model));
    (film_camera, film(&m.film_lens, &src.lens))
}

/// `info` without the camera and lens names that are film gear noted on one of `family` ([`states_film_gear`]), the
/// photos whose names go with this file's: for each of them such a name, and its make, states no device.
pub(crate) fn without_film_gear<'a>(
    info: &crate::media::ProbeInfo,
    family: impl IntoIterator<Item = &'a lightcraft_catalog::Meta>,
) -> crate::media::ProbeInfo {
    let mut device = info.clone();
    for m in family {
        let (camera, lens) = states_film_gear(m, &info.meta);
        if camera {
            device.meta.camera.clear();
            device.meta.make.clear();
        }
        if lens {
            device.meta.lens.clear();
            device.meta.lens_make.clear();
        }
    }
    device
}

/// Whether `ph`'s lens profile was chosen by hand ([`lightcraft_develop::LensSource::Chosen`]).
pub(crate) fn lens_chosen(ph: &lightcraft_catalog::Photo) -> bool {
    ph.embedded_lens.as_ref().is_some_and(|l| l.source == lightcraft_develop::LensSource::Chosen)
}

/// Fills the empty camera fields of `m` (camera, lens, exposure, GPS, focus point) from `src`, a file's. A camera or
/// lens name that is the photo's film camera or film lens, and its make, fill nothing ([`take_source_names`]).
pub(crate) fn fill_empty_meta(m: &mut lightcraft_catalog::Meta, src: &lightcraft_catalog::Meta) {
    let (film_camera, film_lens) = states_film_gear(m, src);
    if m.camera.is_empty() && !film_camera {
        m.camera = src.camera.clone();
    }
    if m.lens.is_empty() && !film_lens {
        m.lens = src.lens.clone();
    }
    if m.make.is_empty() && !film_camera {
        m.make = src.make.clone();
    }
    if m.lens_make.is_empty() && !film_lens {
        m.lens_make = src.lens_make.clone();
    }
    if m.shutter.is_empty() {
        m.shutter = src.shutter.clone();
        m.exposure_time = src.exposure_time;
    } else {
        repair_legacy_shutter(m, src);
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
}

/// `SetMeta` that stores the probe's film recipe on `ph`, or nothing when the photo already has it.
/// The DNG a conversion just wrote has no MakerNote: it never replaces the raw's recipe with an absence.
fn fuji_recipe_op(ph: &lightcraft_catalog::Photo, fresh: &lightcraft_catalog::Meta) -> Option<Op> {
    let mut meta = ph.meta.clone();
    adopt_fuji_recipe(&mut meta, fresh, true).then(|| Op::SetMeta { id: ph.id, meta: Box::new(meta) })
}

/// Drop a stored film recipe. The photo now points at a file that was not confirmed to be the same
/// bytes, and there is no probe of it. The Info panel may read that file. Nothing when the photo
/// had no recipe and had not been checked.
pub(crate) fn forget_fuji_recipe_op(ph: &lightcraft_catalog::Photo) -> Option<Op> {
    let mut meta = ph.meta.clone();
    forget_fuji_recipe(&mut meta).then(|| Op::SetMeta { id: ph.id, meta: Box::new(meta) })
}

/// Drop a stored film recipe from `meta`; returns whether it changed.
pub(crate) fn forget_fuji_recipe(meta: &mut lightcraft_catalog::Meta) -> bool {
    if meta.fuji_recipe.is_none() && !meta.fuji_recipe_known {
        return false;
    }
    meta.fuji_recipe = None;
    meta.fuji_recipe_known = false;
    true
}

/// Accept a known fresh recipe, including absence. Reload also refreshes labels after parser
/// improvements when the file's bytes did not change. Returns whether `meta` changed.
///
/// `generated_dng`: the probed file is a DNG LightCraft wrote from the decoded raster. It carries no
/// MakerNote, so its probe finding no recipe says nothing about the capture: the stored answer stays
/// (a recipe, or not yet known), and only a recipe the DNG does hold replaces it.
pub(crate) fn adopt_fuji_recipe(meta: &mut lightcraft_catalog::Meta, fresh: &lightcraft_catalog::Meta, generated_dng: bool) -> bool {
    if !fresh.fuji_recipe_known || (generated_dng && fresh.fuji_recipe.is_none()) {
        return false;
    }
    if meta.fuji_recipe == fresh.fuji_recipe && meta.fuji_recipe_known {
        return false;
    }
    meta.fuji_recipe.clone_from(&fresh.fuji_recipe);
    meta.fuji_recipe_known = true;
    meta.fuji_recipe_recheck = false;
    true
}

/// A change to a metadata field the decode of the file may read (what the cached decode of a photo was made with).
pub(crate) fn decoded_metadata_changed(old: &lightcraft_catalog::Meta, new: &lightcraft_catalog::Meta) -> bool {
    old.camera != new.camera
        || old.make != new.make
        || old.lens != new.lens
        || old.lens_make != new.lens_make
        || old.shutter != new.shutter
        || old.exposure_time != new.exposure_time
        || old.focal_mm != new.focal_mm
}

/// A change to any metadata field a pending file probe could write back.
pub(crate) fn render_metadata_changed(old: &lightcraft_catalog::Meta, new: &lightcraft_catalog::Meta) -> bool {
    old.camera != new.camera
        || old.make != new.make
        || old.lens != new.lens
        || old.lens_make != new.lens_make
        || old.shutter != new.shutter
        || old.exposure_time != new.exposure_time
        || old.focal_mm != new.focal_mm
        || old.aperture != new.aperture
        || old.iso != new.iso
        || old.flash != new.flash
        || old.exposure_bias != new.exposure_bias
        || old.serial_number != new.serial_number
        || old.focus != new.focus
        || old.fuji_recipe_known != new.fuji_recipe_known
        || old.fuji_recipe_recheck != new.fuji_recipe_recheck
        || old.fuji_recipe != new.fuji_recipe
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
    // a profile the user chose stays whatever the file says (issue #1049)
    if info.embedded_lens.as_ref() == ph.embedded_lens.as_deref() || lens_chosen(ph) {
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

/// Evaluate white balance using the source classification the same batch will apply.
pub(crate) fn reload_wb_op(ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo, camera: &str, same_path: bool) -> Option<Op> {
    let (kind, format) = if info.format.is_empty() { (ph.kind, ph.format.as_str()) } else { (info.kind, info.format.as_str()) };
    let (wb, mode) = if kind == lightcraft_catalog::MediaKind::Raw && info.preview_only.is_none() {
        let same_source = match (super::missing::stored_hash(ph), info.content_hash.as_deref()) {
            (Some(old), Some(new)) => old == new,
            _ => same_path && (info.file_size == 0 || ph.file_size == 0 || ph.file_size == info.file_size),
        };
        let inferred = lightcraft_catalog::relative_wb_camera(format, camera);
        let relative = if !info.meta.camera.is_empty() {
            lightcraft_catalog::relative_wb_camera(format, &info.meta.camera)
        } else if same_source && format.eq_ignore_ascii_case(&ph.format) {
            ph.source_relative_wb.unwrap_or(inferred)
        } else {
            inferred
        };
        let previous = ph.as_shot_wb.filter(|_| same_source && ph.relative_wb() == relative);
        let measured = info.as_shot_wb.filter(|(t, tint)| !relative && t.is_finite() && tint.is_finite());
        (measured.or(previous), (relative != inferred).then_some(relative))
    } else if info.format.is_empty() {
        return None;
    } else {
        (None, None)
    };
    if mode != ph.source_relative_wb {
        Some(Op::SetSourceWb { id: ph.id, wb, relative: mode })
    } else {
        (wb != ph.as_shot_wb).then_some(Op::SetAsShotWb { id: ph.id, wb })
    }
}

/// The ops that bring photo `id` and its same-file family up to date with what their file is now
/// (`info`, a fresh probe), appended to `ops`; the photos they change are appended to `changed`.
/// Reload and the preview-only recheck (`library.recheckPreviewOnly`) use [`reload_ops_held`]; tests use this.
#[cfg(test)]
pub(crate) fn reload_ops(
    cat: &lightcraft_catalog::Catalog,
    id: lightcraft_catalog::PhotoId,
    info: &crate::media::ProbeInfo,
    ops: &mut Vec<Op>,
    changed: &mut Vec<lightcraft_catalog::PhotoId>,
    targets: impl IntoIterator<Item = lightcraft_catalog::PhotoId>,
    metadata_target: impl Fn(lightcraft_catalog::PhotoId) -> bool,
) {
    let member = |id| if metadata_target(id) { Member::Chosen } else { Member::Follows };
    reload_ops_held(cat, id, info, ops, changed, targets.into_iter().map(|id| (id, false)), member);
}

/// How a read of a family's file treats one of its photos ([`reload_ops_held`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Member {
    /// A metadata target: its empty fields are filled and it takes the names the file states.
    Chosen,
    /// A metadata target whose names the read only fills where it has none: the read is automatic (the preview-only
    /// recheck, which records no undo step and would split the names a virtual copy shares), or may be older than the
    /// names the catalog has now (an import's promotion of a browsed photo, read when the import was prepared).
    Fills,
    /// Not chosen: it keeps its metadata, but a camera or lens name follows the file where it was the shared one
    /// ([`NameRule::Shared`]).
    Follows,
    /// Not chosen, and its names stay too (the preview-only recheck, which keeps virtual-copy metadata).
    Keeps,
}

/// The names a member of `ph`'s file family that was not chosen is measured against ([`NameRule::Shared`]), as stored
/// before the read: the original's (`root`) when it shares the file (its own names always follow, and so do its
/// copies' that had them), else those of every chosen member (each of them takes the file's names, whichever was read
/// first). With neither there is no shared name, and every name stays.
fn shared_names<'a>(root: Option<&'a lightcraft_catalog::Photo>, chosen: Vec<&'a lightcraft_catalog::Meta>) -> Vec<&'a lightcraft_catalog::Meta> {
    root.map_or(chosen, |root| vec![&root.meta])
}

/// What a read still gives the photos of its file when a later one has already given them its source facts
/// ([`crate::cmd::reload::Item::read_ops`]): camera fields only, to those of `targets` whose recorded bytes are the ones
/// it read. A `chosen` photo's empty fields are filled. With `take_names` (no later read took names) the camera and
/// lens names follow too, as in [`reload_ops_held`]. Returns whether it took names.
pub(crate) fn superseded_read_ops(
    cat: &lightcraft_catalog::Catalog,
    info: &crate::media::ProbeInfo,
    ops: &mut Vec<Op>,
    changed: &mut Vec<lightcraft_catalog::PhotoId>,
    targets: &[lightcraft_catalog::PhotoId],
    chosen: impl Fn(lightcraft_catalog::PhotoId) -> bool,
    take_names: bool,
) -> bool {
    let Some(ph) = targets.first().and_then(|id| cat.photo(*id)) else { return false };
    let family: Vec<_> = targets.iter().filter_map(|id| cat.photo(*id)).filter(|c| shares_reload_source(c, ph)).collect();
    let root = cat.photo(ph.copy_of.unwrap_or(ph.id)).filter(|root| shares_reload_source(root, ph)).map(|root| &**root);
    let device = &without_film_gear(info, family.iter().map(|c| &c.meta).chain(root.map(|root| &root.meta)));
    let same_bytes: Vec<_> = family.into_iter().filter(|c| info.content_hash.is_some() && c.content_hash == info.content_hash).collect();
    let shared = shared_names(root, same_bytes.iter().filter(|c| chosen(c.id)).map(|c| &c.meta).collect());
    let mut lookup = Vec::new();
    for c in &same_bytes {
        let metadata = if chosen(c.id) {
            fill_missing_meta_for(c.id, c, device, false, take_names.then_some(NameRule::File), false)
        } else {
            let mut meta = c.meta.clone();
            let names = take_names && take_source_names(&mut meta, &device.meta, lens_chosen(c), NameRule::Shared(&shared));
            names.then(|| Op::SetMeta { id: c.id, meta: Box::new(meta) }).into_iter().collect()
        };
        if lookup_meta_changed(c, &metadata) {
            lookup.push(c.id);
        }
        if !metadata.is_empty() {
            changed.push(c.id);
            ops.extend(metadata);
        }
    }
    ops.extend(clear_lens_stamps(cat, lookup));
    take_names && !shared.is_empty() && !same_bytes.is_empty()
}

/// [`reload_ops`] where a target flagged `true` is held back: its promotion to sensor decoding waits, so it takes
/// every fact of the file except that promotion. It keeps its preview-only state and the stamp that state had (so
/// it is checked again), and gets no sensor white balance.
/// `member` tells how each target is treated. Returns whether there were names to measure the family against
/// ([`shared_names`]): without them a read gives no photo that was not chosen a name, and no chosen one is left.
pub(crate) fn reload_ops_held(
    cat: &lightcraft_catalog::Catalog,
    id: lightcraft_catalog::PhotoId,
    info: &crate::media::ProbeInfo,
    ops: &mut Vec<Op>,
    changed: &mut Vec<lightcraft_catalog::PhotoId>,
    targets: impl IntoIterator<Item = (lightcraft_catalog::PhotoId, bool)>,
    member: impl Fn(lightcraft_catalog::PhotoId) -> Member,
) -> bool {
    let Some(ph) = cat.photo(id) else { return false };
    let mut lookup_changed = false;
    let mut clear_misses = Vec::new();
    // Only current same-file family members share a probe.
    let targets: Vec<_> =
        targets.into_iter().filter_map(|(id, held)| Some((cat.photo(id)?, held))).filter(|(c, _)| shares_reload_source(c, ph)).collect();
    let root = cat.photo(ph.copy_of.unwrap_or(ph.id)).filter(|root| shares_reload_source(root, ph)).map(|root| &**root);
    let chosen = targets.iter().filter(|(c, _)| member(c.id) == Member::Chosen).map(|(c, _)| &c.meta).collect();
    let shared = shared_names(root, chosen);
    // film gear noted on any photo of the file is not the device, for every one of them
    let device = without_film_gear(info, targets.iter().map(|(c, _)| &c.meta).chain(root.map(|root| &root.meta)));
    for (c, held) in targets {
        let info = &super::missing::facts_for(info.clone(), c, held);
        let generated = shares_generated_dng(cat, c, info);
        let role = member(c.id);
        let metadata = if matches!(role, Member::Chosen | Member::Fills) {
            fill_missing_meta_for(c.id, c, &device, true, (role == Member::Chosen).then_some(NameRule::File), generated)
        } else {
            // Repair recognizable legacy shutter values without filling a copy's independent metadata.
            // A recipe and the camera and lens names are file metadata; a name follows the file where it was the
            // shared one.
            let mut meta = c.meta.clone();
            let names = role == Member::Follows && take_source_names(&mut meta, &device.meta, lens_chosen(c), NameRule::Shared(&shared));
            let shutter = repair_legacy_shutter(&mut meta, &info.meta);
            let recipe = adopt_fuji_recipe(&mut meta, &info.meta, generated);
            (names || shutter || recipe).then(|| Op::SetMeta { id: c.id, meta: Box::new(meta) }).into_iter().collect()
        };
        let camera = metadata
            .iter()
            .rev()
            .find_map(|op| match op {
                Op::SetMeta { meta, .. } => Some(meta.camera.as_str()),
                _ => None,
            })
            .unwrap_or(&c.meta.camera);
        let wb = reload_wb_op(c, info, camera, true);
        let lens = lens_ops(c.id, c, info);
        lookup_changed |= file_changed(c, info) || !lens.is_empty() || lookup_meta_changed(c, &metadata);
        clear_misses.extend(clear_lens_miss(c));
        let before = ops.len();
        let content = content_op(c.id, c, info).map(|op| super::missing::keep_stamp(op, c, held)).filter(|op| !(held && restates(c, op)));
        ops.extend(content.into_iter().chain(metadata).chain(lens).chain(wb));
        if ops.len() != before {
            changed.push(c.id);
        }
    }
    // A changed lookup input makes every remembered miss for this read's file stale.
    // Clearing the stamp alone does not count as reloading a photo.
    if lookup_changed {
        ops.extend(clear_misses);
    }
    !shared.is_empty()
}

/// Whether `op` only sets the content facts `ph` already has (a held-back photo's stamp, kept as it was).
fn restates(ph: &lightcraft_catalog::Photo, op: &Op) -> bool {
    matches!(op, Op::SetContent { width, height, file_size, content_hash, preview_only, preview_checked, .. }
        if (*width, *height) == (ph.width, ph.height)
            && *file_size == ph.file_size
            && *content_hash == ph.content_hash
            && *preview_only == ph.preview_only
            && preview_checked == ph.content_stamp())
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

/// Whether `metadata`'s ops give `ph` another camera, lens, lens make or focal length: what a lens lookup reads of its
/// metadata.
pub(crate) fn lookup_meta_changed(ph: &lightcraft_catalog::Photo, metadata: &[Op]) -> bool {
    metadata.iter().any(|op| {
        matches!(op, Op::SetMeta { meta, .. } if meta.camera != ph.meta.camera
            || meta.lens != ph.meta.lens
            || meta.lens_make != ph.meta.lens_make
            || meta.focal_mm != ph.meta.focal_mm)
    })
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
/// confirmed to have the same content. Each photo once; pending database replacements stay queued.
pub(crate) fn clear_lens_stamps(cat: &lightcraft_catalog::Catalog, ids: impl IntoIterator<Item = lightcraft_catalog::PhotoId>) -> Vec<Op> {
    clear_lens_misses(cat, ids.into_iter().flat_map(|id| file_family(cat, id)))
}

/// Drop remembered misses for these exact photos, keeping pending database replacements.
pub(crate) fn clear_lens_misses(cat: &lightcraft_catalog::Catalog, ids: impl IntoIterator<Item = lightcraft_catalog::PhotoId>) -> Vec<Op> {
    let mut seen = std::collections::HashSet::new();
    ids.into_iter().filter(|id| seen.insert(*id)).filter_map(|id| clear_lens_miss(cat.photo(id)?)).collect()
}

fn clear_lens_miss(p: &lightcraft_catalog::Photo) -> Option<Op> {
    let checked = super::lens_refresh::without_lens_miss(&p.lens_checked)?;
    Some(Op::SetLensChecked { id: p.id, checked })
}

/// Copies share probe results only while both the family and the actual file agree.
pub(crate) fn shares_reload_source(a: &lightcraft_catalog::Photo, b: &lightcraft_catalog::Photo) -> bool {
    a.copy_of.unwrap_or(a.id) == b.copy_of.unwrap_or(b.id)
        && matches!((&a.source, &b.source), (Source::File { path: a }, Source::File { path: b }) if a == b)
}

/// Re-read photos whose files changed on disk (an external editor saved them): new size,
/// dimensions and content hash, cached sources dropped. The app runs the same steps
/// ([`crate::cmd::reload`]) with the files read on a worker thread. → {reloaded: [ids], failed?: [{id, path, error}]}
fn reload(s: &mut Session, p: &Value) -> Result<Value> {
    use crate::cmd::reload as r;
    let mut items = r::plan(s, p)?;
    if items.is_empty() {
        return Ok(r::Reloaded::default().to_json());
    }
    let probe = r::file_probe(s).ok_or_else(|| bad("photo.reload", "this session has no file access"))?;
    let upgrade = r::upgrade_job(s, &items);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut results = r::probe(Some(&probe), &items, &cancel, &|_| {});
    upgrade(&mut items, &mut results, &cancel);
    Ok(r::apply(s, items, results)?.to_json())
}

/// Duplicate: copy the file next to itself (`<name>-copy`, never overwriting) and add it with the
/// same settings, metadata, rating, flag, label and albums. → {ids}
fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.duplicate";
    s.refuse_while_trashing(C)?;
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
        // a duplicate of a photo in Recently Deleted is there too, from the moment it is made
        q.deleted_at = q.deleted.then(|| (s.clock)());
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
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.reload",
                "Reload from Disk",
                ["Photo"],
                None,
                "{ids?} — re-read photos whose files changed on disk (e.g. saved by an external editor), or raws shown from their embedded preview that can be decoded now; camera fields the catalog lacks are filled in, the camera and lens names (camera, make, lens, lens make) follow the file wherever it states one (on the photo's original and virtual copies of the same file too, where a copy had the name it shared with them; a lens name a chosen lens profile gave stays, its lens make follows the file; where the file names the film camera or film lens noted on the photo, its original or a virtual copy of the same file, the camera or lens and its make stay as they are, empty ones too), and so does the lens data the file carries (an untouched photo then gets its lens correction turned on as import would; an edited one keeps its settings); in the app the files are read in the background (activity row `reload`, cancellable), and the reply is {background: true, count} unless `wait: true`; a session without file access rejects file targets; a raw that decodes now is switched to its raw data once its old Smart Preview without decoder facts is replaced by a verified sensor one, and when that fails (a failed decode, a preview that can't be written) the photo still takes the file's other facts and stays preview-only; a chosen Smart Previews folder that can't be read does not hold it back, and a preview there without decoder facts is not used afterwards → {reloaded, failed?: [{id, path, error}], warnings?: [why]}",
                has_selection,
                reload
            )
        },
        cmd!(
            "photo.editExternal",
            "Edit Copy for External Editor",
            [],
            None,
            "{ids?, colorSpace?: adobeRgb (default) | proPhoto | displayP3 | srgb, format?: tiff (default) | psd, bitDepth?: 16 (default) | 8, dir?} — render each selected photo (or `ids`, at most 50) with its edits as `<name>-Edit.tif` (or `.psd`, flat, which PhotoCraft saves back to in place) next to it, add each stacked on its original and select the copies → {path, id, original (the first copy), stacked, warning?, copies: [{path, id, original, stacked, warning?, restored?, warnings?}], notMade?: [{id, error?}], warnings?: [{id, path, reason: unreadable | trashed | changed, warning}], notSaved?}; `stacked` is false, with a `warning`, when a copy was added but could not be stacked with its original (the top-level `stacked` is true only when every copy is stacked); the first photo that fails ends it: with no copy made that is the error, otherwise the result is of the copies made, and `notMade` names in order the photo that failed (with its `error`) and those not tried after it; `notSaved` is the error when the catalog could not be saved (the copies stay in the library and the save is retried) (the app then opens the copies in the external editor); `restored`: an edit copy made before was in Recently Deleted and is back in the library; a warning in `warnings` names a photo whose file changed on disk and that was left as it was, the render added all the same: `unreadable`, it could not be read again; `trashed`, it is in Recently Deleted; `changed`, it was read but is not this photo's edit copy, so Synchronize Folder or Reload from Disk brings it up to date",
            has_active,
            edit_external
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::{Photo, PhotoId, Source};

    fn write_compatible_proxy(dir: &Path, photo: &Photo) {
        let proxy = crate::smart::PreviewPath::new(dir, photo);
        let path = proxy.write_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let image = lightcraft_raster::Rgb32f::new(8, 8);
        let source = crate::media::source_info(photo);
        std::fs::write(path, crate::smart::encode(&image, Some(&source)).unwrap()).unwrap();
    }

    #[test]
    fn review_reload_reads_white_balance_after_classification_and_camera() {
        use lightcraft_catalog::MediaKind;
        for selected_copy in [false, true] {
            let mut s = Session::new();
            let mut photo = Photo::new(PhotoId(1), Source::File { path: "/source.arw".into() }, "source.arw", "PNG", 8, 8, "");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
            for id in [PhotoId(2), PhotoId(3)] {
                photo.id = id;
                photo.copy_of = Some(PhotoId(1));
                photo.kind = MediaKind::Raw;
                photo.format = "ARW".into();
                photo.preview_only = Some("old unsupported raw".into());
                photo.meta.camera = if id.0 == 2 { "SONY ILCE-7M2".into() } else { String::new() };
                s.catalog.apply(Op::AddPhoto { photo: Box::new(photo.clone()) }).unwrap();
            }
            let mut info =
                crate::media::ProbeInfo { kind: MediaKind::Raw, format: "ARW".into(), as_shot_wb: Some((4300.0, 7.0)), ..Default::default() };
            info.meta.camera = "SONY ILCA-99M2".into();
            let ids = if selected_copy { vec![1, 3] } else { vec![1] };
            let items = crate::cmd::reload::plan(&mut s, &json!({"ids": ids})).unwrap();
            crate::cmd::reload::apply(&mut s, items, vec![Ok(info)]).unwrap();
            for id in [PhotoId(1), PhotoId(2)] {
                let photo = s.catalog.photo(id).unwrap();
                assert_eq!(photo.as_shot_wb, Some((4300.0, 7.0)), "{id:?}");
                assert!(!photo.relative_wb(), "{id:?}");
            }
            assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().meta.camera, "SONY ILCE-7M2");
            let copy = s.catalog.photo(PhotoId(3)).unwrap();
            assert_eq!(copy.as_shot_wb, Some((4300.0, 7.0)));
            assert!(!copy.relative_wb());
            assert_eq!(copy.meta.camera, if selected_copy { "SONY ILCA-99M2" } else { "" });
        }
    }

    #[test]
    fn reload_changes_the_offline_render_key_when_white_balance_mode_changes_without_a_measurement() {
        const OLD_CAMERA: &str = "Unprofiled test camera";
        let id = PhotoId(1);
        let mut s = Session::new();
        let dir = crate::tests::TestDir::new("reload-offline-wb");
        s.media.smart_dir = Some(dir.to_path_buf());
        s.media.availability.set_probe(std::sync::Arc::new(|path| path != "/source.arw"));
        let mut photo = Photo::new(id, Source::File { path: "/source.arw".into() }, "source.arw", "ARW", 8, 8, "");
        photo.kind = lightcraft_catalog::MediaKind::Raw;
        photo.meta.camera = OLD_CAMERA.into();
        assert!(photo.relative_wb(), "the original catalog record must begin in relative mode");
        write_compatible_proxy(&dir, &photo);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let old = s.render_job(id, 32, 32, false, true).unwrap();
        let mut info =
            crate::media::ProbeInfo { kind: lightcraft_catalog::MediaKind::Raw, format: "ARW".into(), width: 8, height: 8, ..Default::default() };
        info.meta.camera = "SONY ILCA-99M2".into();
        let items = crate::cmd::reload::plan(&mut s, &json!({"id": id.0})).unwrap();
        crate::cmd::reload::apply(&mut s, items, vec![Ok(info)]).unwrap();
        let p = s.catalog.photo(id).unwrap();
        assert_eq!(p.meta.camera, "SONY ILCA-99M2", "the camera the file states replaces the catalog's (#4182)");
        assert!(p.as_shot_wb.is_none() && !p.relative_wb());
        let updated = s.render_job(id, 32, 32, false, true).unwrap();
        assert_eq!(old.source_key, updated.source_key, "the original decode supplies its own white balance");
        assert_ne!(old.key, updated.key);
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(s.catalog.photo(id).unwrap().relative_wb());
        assert_eq!(old.key, s.render_job(id, 32, 32, false, true).unwrap().key);
    }

    #[test]
    fn reclassification_changes_the_offline_render_identity_for_legacy_white_balance() {
        let id = PhotoId(1);
        let mut s = Session::new();
        let dir = crate::tests::TestDir::new("reclassify-offline-wb");
        s.media.smart_dir = Some(dir.to_path_buf());
        s.media.availability.set_probe(std::sync::Arc::new(|path| path != "/source.dng"));
        let source = Source::File { path: "/source.dng".into() };
        let mut photo = Photo::new(id, source.clone(), "source.dng", "ARW", 8, 8, "");
        photo.kind = lightcraft_catalog::MediaKind::Raw;
        photo.meta.camera = "SONY ILCA-99M2".into();
        photo.as_shot_wb = Some((4300.0, 7.0));
        photo.content_hash = Some("same bytes".into());
        write_compatible_proxy(&dir, &photo);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let before = s.render_job(id, 32, 32, false, true).unwrap();
        assert!(crate::media::source_info(s.catalog.photo(id).unwrap()).legacy_relative_wb);
        s.catalog.apply(Op::Relink { id, file_name: "source.dng".into(), source, format: Some("DNG".into()), kind: None }).unwrap();
        let after = s.render_job(id, 32, 32, false, true).unwrap();
        assert!(!crate::media::source_info(s.catalog.photo(id).unwrap()).legacy_relative_wb);
        assert_eq!(before.source_key, after.source_key, "the original decode supplies its own white balance");
        assert_ne!(before.key, after.key);
    }

    /// Reload fills camera fields a photo lacks (a CR3 imported before CR3 metadata was read) and keeps
    /// everything already set.
    #[test]
    fn reload_fills_only_missing_camera_fields() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.cr3".into() }, "x.cr3", "CR3", 1620, 1080, "2026-10-06T00:00:00");
        ph.meta.title = "Mine".into();
        ph.meta.iso = Some(800);
        // whatever code the photo has (here "FR") is kept: the file read again has none (files do not carry it yet)
        ph.meta.country_code = "FR".into();
        let mut info = crate::media::ProbeInfo { captured: Some("2026-10-04T08:16:11".into()), ..Default::default() };
        info.meta.camera = "Canon EOS R6 Mark III".into();
        info.meta.lens = "RF24-105mm".into();
        info.meta.iso = Some(400);
        info.meta.aperture = Some(6.3);
        let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
        let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
        assert_eq!((meta.camera.as_str(), meta.lens.as_str(), meta.aperture), ("Canon EOS R6 Mark III", "RF24-105mm", Some(6.3)));
        assert_eq!((meta.title.as_str(), meta.iso, meta.country_code.as_str()), ("Mine", Some(800), "FR"), "set fields are kept");
        assert!(matches!(ops.get(1), Some(Op::SetCaptured { captured: Some(_), .. })));
        // nothing missing → nothing to do
        ph.meta = (**meta).clone();
        ph.captured = Some("2026-10-04T08:16:11".into());
        assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty());
    }

    /// Reload takes the camera and lens names the file states now (corrected with a metadata editor since import, issue
    /// #4182). A name the file does not state is kept, and so is
    /// every other field already set; reading the same file again changes nothing.
    #[test]
    fn reload_takes_the_camera_and_lens_names_the_file_states() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.dng".into() }, "x.dng", "DNG", 1620, 1080, "2026-10-06T00:00:00");
        ph.captured = Some("2026-10-04T08:16:11".into());
        ph.meta.title = "Mine".into();
        ph.meta.iso = Some(800);
        for (field, value) in [("camera", "Body A"), ("make", "Maker A"), ("lens", "Zoom A"), ("lens_make", "Lens Maker A")] {
            let mut info = crate::media::ProbeInfo::default();
            info.meta.iso = Some(400);
            let mut want = ph.meta.clone();
            want.camera = "Old Body".into();
            want.make = "Old Maker".into();
            want.lens = "Old Zoom".into();
            want.lens_make = "Old Lens Maker".into();
            ph.meta = want.clone();
            let (stated, kept) = match field {
                "camera" => (&mut info.meta.camera, &mut want.camera),
                "make" => (&mut info.meta.make, &mut want.make),
                "lens" => (&mut info.meta.lens, &mut want.lens),
                _ => (&mut info.meta.lens_make, &mut want.lens_make),
            };
            *stated = value.into();
            *kept = value.into();
            let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
            let [Op::SetMeta { meta, .. }] = ops.as_slice() else { panic!("{field}: {ops:?}") };
            assert_eq!(**meta, want, "{field}: the stated name replaces the catalog's, the others and the set fields stay");
            assert_eq!(lookup_meta_changed(&ph, &ops), field != "make", "{field}: the lens lookup reads the names again");
            ph.meta = (**meta).clone();
            assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty(), "{field}: a second read changes nothing");
        }
        // a file that states no name (or only blanks) keeps the catalog's
        let mut info = crate::media::ProbeInfo::default();
        info.meta.lens = "  ".into();
        let before = ph.meta.clone();
        assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty());
        assert_eq!(ph.meta, before);
        // a file that names the photo's film camera and lens in its Exif (an export that kept the device only in XMP
        // or the sidecar) states the film gear: the photo keeps the device
        ph.meta.film_camera = "Film Body".into();
        ph.meta.film_lens = "Film Lens".into();
        let mut info = crate::media::ProbeInfo::default();
        (info.meta.camera, info.meta.lens) = ("Film Body".into(), "Film Lens".into());
        assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty());
        // a lens profile chosen by hand named the Lens field: the choice and its name stay; the camera and the lens
        // make, which the choice did not set, follow the file
        ph.embedded_lens = Some(Box::new(lightcraft_develop::EmbeddedLens { source: lightcraft_develop::LensSource::Chosen, ..Default::default() }));
        let mut info = crate::media::ProbeInfo::default();
        (info.meta.camera, info.meta.lens, info.meta.lens_make) = ("Body B".into(), "File Zoom".into(), "File Lens Maker".into());
        let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
        let [Op::SetMeta { meta, .. }] = ops.as_slice() else { panic!("{ops:?}") };
        assert_eq!(meta.lens, ph.meta.lens);
        assert_eq!((meta.camera.as_str(), meta.lens_make.as_str()), ("Body B", "File Lens Maker"));
    }

    /// A file that names only the photo's film camera and film lens states the film gear: a read leaves the photo's
    /// empty device fields (camera, make, lens, lens make) empty instead of filling them with the film gear, and still
    /// fills its other empty fields. A file that states another device fills them.
    #[test]
    fn a_read_does_not_fill_an_empty_device_with_the_film_gear() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.tif".into() }, "x.tif", "TIFF", 1620, 1080, "2026-10-06T00:00:00");
        (ph.meta.film_camera, ph.meta.film_lens) = ("Film Body".into(), "Film Lens".into());
        let mut info = crate::media::ProbeInfo::default();
        (info.meta.camera, info.meta.make) = ("Film Body".into(), "Film Maker".into());
        (info.meta.lens, info.meta.lens_make) = ("Film Lens".into(), "Film Lens Maker".into());
        info.meta.iso = Some(400);
        let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
        let [Op::SetMeta { meta, .. }] = ops.as_slice() else { panic!("{ops:?}") };
        assert_eq!(meta.iso, info.meta.iso, "the other empty fields are filled");
        let device = |m: &lightcraft_catalog::Meta| [m.camera.clone(), m.make.clone(), m.lens.clone(), m.lens_make.clone()];
        assert_eq!(device(meta), device(&ph.meta), "the film gear is not the device");
        // control: a file that states another device fills the empty fields
        (info.meta.camera, info.meta.lens) = ("Scanner".into(), "Scanner Lens".into());
        let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
        let [Op::SetMeta { meta, .. }] = ops.as_slice() else { panic!("{ops:?}") };
        assert_eq!(device(meta), device(&info.meta));
    }

    /// A film camera named by its model alone is the one a file names as make and model, which a read joins
    /// ("Pentax" and "K1000" give "Pentax K1000"): a Reload keeps the photo's scanner and its make. Only a whole word
    /// after the make counts ("PentaxK1000" or a make "Pen" is another camera), and only for the camera.
    #[test]
    fn a_reload_keeps_the_device_when_the_file_names_the_film_camera_by_make_and_model() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.tif".into() }, "x.tif", "TIFF", 1620, 1080, "2026-10-06T00:00:00");
        (ph.meta.camera, ph.meta.make) = ("Scanner Co Scan 9".into(), "Scanner Co".into());
        (ph.meta.lens, ph.meta.lens_make) = ("Scan Lens".into(), "Scanner Co".into());
        (ph.meta.film_camera, ph.meta.film_lens) = ("K1000".into(), "50mm f/2".into());
        let mut info = crate::media::ProbeInfo::default();
        (info.meta.camera, info.meta.make) = ("Pentax K1000".into(), "Pentax".into());
        assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty(), "the file names the film camera: the device stays");
        // typed in another letter case than the file's, it is the same camera
        for film_camera in ["k1000", "Pentax k1000"] {
            ph.meta.film_camera = film_camera.into();
            (info.meta.camera, info.meta.make) = ("PENTAX K1000".into(), "PENTAX".into());
            assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty(), "{film_camera}: the device stays");
        }
        ph.meta.film_camera = "K1000".into();
        // control: the same model under a make that is not a whole word of the name is another camera
        for (camera, make) in [("PentaxK1000", "Pentax"), ("Pentax K1000", "Pen")] {
            (info.meta.camera, info.meta.make) = (camera.into(), make.into());
            let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
            let [Op::SetMeta { meta, .. }] = ops.as_slice() else { panic!("{camera}/{make}: {ops:?}") };
            assert_eq!((meta.camera.as_str(), meta.make.as_str()), (camera, make), "{camera}/{make} names another camera");
        }
        // the lens is not joined with its make: a lens make before the film lens's name is another lens
        let mut info = crate::media::ProbeInfo::default();
        (info.meta.lens, info.meta.lens_make) = ("Pentax 50mm f/2".into(), "Pentax".into());
        let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
        let [Op::SetMeta { meta, .. }] = ops.as_slice() else { panic!("{ops:?}") };
        assert_eq!(meta.lens, "Pentax 50mm f/2");
    }

    /// The film camera and film lens noted on any photo of a file are the film gear for all of them: a copy without the
    /// original's notes keeps the device they share, filled or empty, and so does the original when only its copy has
    /// the notes (#4182).
    #[test]
    fn a_reload_keeps_the_device_of_every_photo_of_a_file_with_film_notes() {
        for (noted, chosen) in [(1, vec![1]), (1, vec![1, 2, 3]), (2, vec![2])] {
            let mut cat = lightcraft_catalog::Catalog::new();
            let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.tif".into() }, "x.tif", "TIFF", 1620, 1080, "");
            for id in [1, 2, 3] {
                ph.id = PhotoId(id);
                ph.copy_of = (id != 1).then_some(PhotoId(1));
                // the second copy has no device yet
                (ph.meta.camera, ph.meta.lens) = if id == 3 { Default::default() } else { ("Scanner".into(), "Scan Lens".into()) };
                (ph.meta.film_camera, ph.meta.film_lens) = if id == noted { ("K1000".into(), "50mm".into()) } else { Default::default() };
                cat.apply(Op::AddPhoto { photo: Box::new(ph.clone()) }).unwrap();
            }
            let mut info = crate::media::ProbeInfo::default();
            (info.meta.camera, info.meta.lens) = ("K1000".into(), "50mm".into());
            let (mut ops, mut changed) = (Vec::new(), Vec::new());
            reload_ops(&cat, PhotoId(1), &info, &mut ops, &mut changed, [1, 2, 3].map(PhotoId), |id| chosen.contains(&id.0));
            for op in ops {
                cat.apply(op).unwrap();
            }
            for (id, camera, lens) in [(1, "Scanner", "Scan Lens"), (2, "Scanner", "Scan Lens"), (3, "", "")] {
                let m = &cat.photo(PhotoId(id)).unwrap().meta;
                assert_eq!((m.camera.as_str(), m.lens.as_str()), (camera, lens), "{id}: noted on {noted}, chosen {chosen:?}");
            }
        }
    }

    fn eterna() -> lightcraft_meta::FujiRecipe {
        lightcraft_meta::FujiRecipe { rows: vec![lightcraft_meta::FujiRow { tag: 0x1401, label: "Film simulation".into(), value: "Eterna".into() }] }
    }

    /// Reload stores a recipe the file already had when the photo was imported before recipes were
    /// kept, and replaces it when a different file is now at that path. A virtual copy shares the file.
    #[test]
    fn reload_adopts_a_fuji_recipe_and_refreshes_it_when_the_file_changes() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/a.jpg".into() }, "a.jpg", "JPEG", 100, 80, "2026-10-12T00:00:00");
        ph.meta.title = "Mine".into();
        ph.content_hash = Some("old".into());
        let mut info = crate::media::ProbeInfo { content_hash: Some("old".into()), ..Default::default() };
        info.meta.fuji_recipe_known = true;
        info.meta.fuji_recipe = Some(eterna());
        let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
        let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
        assert_eq!(meta.title, "Mine");
        assert!(meta.fuji_recipe_known);
        assert_eq!(meta.fuji_recipe.as_ref().map(|r| r.rows[0].value.as_str()), Some("Eterna"));
        ph.meta = (**meta).clone();
        assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty(), "the same file is not written again");

        info.content_hash = Some("new".into());
        info.meta.fuji_recipe = None;
        let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
        let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
        assert!(meta.fuji_recipe_known && meta.fuji_recipe.is_none(), "a replaced file drops the old recipe");

        let mut cat = lightcraft_catalog::Catalog::new();
        let id = cat.alloc_photo_id();
        let original = Photo::new(id, Source::File { path: "/a.jpg".into() }, "a.jpg", "JPEG", 100, 80, "t");
        cat.apply(Op::AddPhoto { photo: Box::new(original.clone()) }).unwrap();
        let cid = cat.alloc_photo_id();
        let mut copy = original.clone();
        copy.id = cid;
        copy.copy_of = Some(id);
        copy.copy_name = Some("Copy 1".into());
        cat.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
        info.meta.fuji_recipe = Some(eterna());
        info.content_hash = Some("old".into());
        let mut ops = Vec::new();
        let mut changed = Vec::new();
        reload_ops(&cat, id, &info, &mut ops, &mut changed, cat.photos().map(|p| p.id), |target| target == id);
        let recipes: Vec<_> = ops
            .iter()
            .filter_map(|op| match op {
                Op::SetMeta { id, meta } if meta.fuji_recipe.is_some() => Some(id.0),
                _ => None,
            })
            .collect();
        assert!(recipes.contains(&id.0) && recipes.contains(&cid.0), "{ops:?}");
    }

    #[test]
    fn reload_refreshes_a_known_recipe_from_the_same_bytes() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/a.jpg".into() }, "a.jpg", "JPEG", 100, 80, "t");
        ph.content_hash = Some("same".into());
        ph.meta.title = "Mine".into();
        ph.meta.fuji_recipe_known = true;
        let mut old = eterna();
        old.rows[0].value = "F2/Fujichrome (Velvia)".into();
        ph.meta.fuji_recipe = Some(old);
        let mut fresh = eterna();
        fresh.rows[0].value = "Velvia/Vivid".into();
        for recipe in [Some(fresh), None] {
            let info = crate::media::ProbeInfo {
                content_hash: ph.content_hash.clone(),
                meta: lightcraft_catalog::Meta { fuji_recipe: recipe.clone(), fuji_recipe_known: true, ..Default::default() },
                ..Default::default()
            };
            let ops = fill_missing_meta(ph.id, &ph, &info, true);
            let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
            assert_eq!(meta.fuji_recipe, recipe);
            assert!(meta.fuji_recipe_known);
            assert_eq!(meta.title, "Mine");
            assert!(fill_missing_meta(ph.id, &ph, &info, false).is_empty(), "a superseded probe cannot change the recipe");
            let mut refreshed = ph.clone();
            refreshed.meta = (**meta).clone();
            assert!(fill_missing_meta(ph.id, &refreshed, &info, true).is_empty(), "unchanged recipes add no operation");
        }
    }

    /// A DNG LightCraft wrote has no MakerNote: Reload and Relink of it, for the photo or a virtual copy,
    /// keep the recipe stored from the raw. A DNG that is not the recorded output is read as any file.
    #[test]
    fn a_generated_dng_never_replaces_a_stored_recipe_with_an_absence() {
        let mut cat = lightcraft_catalog::Catalog::new();
        let id = cat.alloc_photo_id();
        let mut original = Photo::new(id, Source::File { path: "/a.dng".into() }, "a.dng", "DNG", 100, 80, "t");
        original.content_hash = Some("dng".into());
        original.dng_origin = Some(Box::new(("raw".into(), "dng".into())));
        original.meta.fuji_recipe_known = true;
        original.meta.fuji_recipe = Some(eterna());
        cat.apply(Op::AddPhoto { photo: Box::new(original.clone()) }).unwrap();
        let cid = cat.alloc_photo_id();
        let mut copy = original.clone();
        copy.id = cid;
        copy.copy_of = Some(id);
        copy.copy_name = Some("Copy 1".into());
        copy.dng_origin = None;
        cat.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();

        let mut info = crate::media::ProbeInfo { content_hash: Some("dng".into()), ..Default::default() };
        info.meta.fuji_recipe_known = true;
        let (mut ops, mut changed) = (Vec::new(), Vec::new());
        reload_ops(&cat, id, &info, &mut ops, &mut changed, cat.photos().map(|p| p.id), |_| true);
        assert!(ops.iter().all(|op| !matches!(op, Op::SetMeta { .. })), "{ops:?}");
        assert!(fill_missing_meta(id, &original, &info, true).is_empty());

        // the DNG holds a recipe of its own: that one is taken
        let mut held = info.clone();
        held.meta.fuji_recipe = Some(eterna());
        let mut other = eterna();
        other.rows[0].value = "Acros".into();
        let mut stored = original.clone();
        stored.meta.fuji_recipe = Some(other);
        assert!(!fill_missing_meta(id, &stored, &held, true).is_empty());

        // another file at the path: its absence is the answer
        info.content_hash = Some("replaced".into());
        let ops = fill_missing_meta(id, &original, &info, true);
        let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
        assert!(meta.fuji_recipe_known && meta.fuji_recipe.is_none());
    }

    /// A converted physical Duplicate records no origin, and Find Missing and Redo have no probe: Reload
    /// knows the DNG by its Software tag while the bytes are the stored ones, and the paths without a probe
    /// keep the recipe of a photo the catalog records as a conversion's output.
    #[test]
    fn a_generated_dng_keeps_its_recipe_without_an_origin_or_a_probe() {
        let mut cat = lightcraft_catalog::Catalog::new();
        let id = cat.alloc_photo_id();
        let mut dup = Photo::new(id, Source::File { path: "/dup.dng".into() }, "dup.dng", "DNG", 100, 80, "t");
        dup.content_hash = Some("dng".into());
        dup.meta.fuji_recipe_known = true;
        dup.meta.fuji_recipe = Some(eterna());
        cat.apply(Op::AddPhoto { photo: Box::new(dup.clone()) }).unwrap();
        let mut info = crate::media::ProbeInfo { content_hash: Some("dng".into()), generated_dng: true, ..Default::default() };
        info.meta.fuji_recipe_known = true;
        assert!(fill_missing_meta(id, &dup, &info, true).is_empty(), "the Software tag and the stored bytes keep the recipe");
        info.content_hash = Some("replaced".into());
        assert!(!fill_missing_meta(id, &dup, &info, true).is_empty(), "another file at the path is read as any file");
        info.content_hash = Some("dng".into());
        info.generated_dng = false;
        assert!(!fill_missing_meta(id, &dup, &info, true).is_empty(), "a DNG not written by LightCraft says what it holds");

        assert!(!converted_dng(&cat, &dup), "no origin recorded");
        let mut converted = dup.clone();
        converted.dng_origin = Some(Box::new(("raw".into(), "dng".into())));
        assert!(converted_dng(&cat, &converted));
        converted.content_hash = Some("replaced".into());
        assert!(!converted_dng(&cat, &converted), "the file is not the recorded output any more");
        let mut op = Op::Batch {
            ops: vec![Op::Relink { id, file_name: "dup.dng".into(), source: Source::File { path: "/b.dng".into() }, format: None, kind: None }],
        };
        let mut origin = (*cat.photo(id).unwrap().clone()).clone();
        origin.dng_origin = Some(Box::new(("raw".into(), "dng".into())));
        let mut cat = lightcraft_catalog::Catalog::new();
        cat.apply(Op::AddPhoto { photo: Box::new(origin) }).unwrap();
        crate::cmd::missing::redo_find(&cat, &mut op);
        let Op::Batch { ops } = &op else { panic!() };
        assert_eq!(ops.len(), 1, "Redo of Find Missing adds no SetMeta that clears the recipe: {ops:?}");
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
            let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
            let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{t}: {ops:?}") };
            assert_eq!((meta.shutter.as_str(), meta.exposure_time), (shown, Some(t)), "{t}");
            assert_eq!(meta.shutter_seconds(), Some(t), "{t}");
            // repaired → nothing more to do
            ph.meta = (**meta).clone();
            assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty(), "{t}");
        }
        // typed by hand, not what any import wrote for this file
        info.meta.exposure_time = Some(0.4);
        info.meta.shutter = "0.4".into();
        ph.meta.shutter = "1/8".into();
        ph.meta.exposure_time = None;
        assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty(), "a hand-set shutter speed is kept");
        // already has an exact time (the text was edited afterwards): kept
        ph.meta.shutter = "1/2".into();
        ph.meta.exposure_time = Some(0.4);
        assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty(), "a photo with an exact time is left alone");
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
        reload_ops(&cat, source.id, &info, &mut ops, &mut changed, cat.photos().map(|p| p.id), |id| id == source.id);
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
        let ops = fill_missing_meta(PhotoId(1), &ph, &info, true);
        let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
        assert_eq!(meta.focus, Some(fp(0.3)));
        ph.meta.focus = Some(fp(0.1));
        assert!(fill_missing_meta(PhotoId(1), &ph, &info, true).is_empty(), "a known focus point is kept");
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

    /// A Kelvin-edited raw at `/x.arw` whose Smart Preview belongs in `smart_dir`; the switches say
    /// whether the original and the Smart Preview are there.
    fn kelvin_raw(
        smart_dir: &Path,
    ) -> (Session, PhotoId, std::sync::Arc<std::sync::atomic::AtomicBool>, std::sync::Arc<std::sync::atomic::AtomicBool>) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut s = Session::new();
        let id = PhotoId(1);
        let mut ph = Photo::new(id, Source::File { path: "/x.arw".into() }, "x.arw", "ARW", 64, 64, "2026-10-06T00:00:00");
        ph.kind = lightcraft_catalog::MediaKind::Raw;
        ph.meta.camera = "SONY ILCE-7M3".into();
        ph.as_shot_wb = Some((6500.0, 0.0));
        assert!(!ph.relative_wb());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();
        s.selection.ids = vec![id];
        s.selection.active = Some(id);
        s.media.smart_dir = Some(smart_dir.to_path_buf());
        let online = Arc::new(AtomicBool::new(true));
        let source_online = online.clone();
        let proxy_present = Arc::new(AtomicBool::new(false));
        let proxy_online = proxy_present.clone();
        s.media.availability.set_probe(Arc::new(move |path| {
            if path == "/x.arw" { source_online.load(Ordering::Relaxed) } else { proxy_online.load(Ordering::Relaxed) }
        }));
        (s, id, online, proxy_present)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_offline_smart_preview_reads_the_originals_cached_renders_first() {
        use crate::media::{OriginalKeys, QuickSource, THUMB_SIZES};
        use lightcraft_raster::Rgba8;
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        let dir = crate::tests::TestDir::new("offline-original-keys");
        let (mut s, id, online, proxy) = kelvin_raw(&dir);
        write_compatible_proxy(&dir, s.catalog.photo(id).unwrap());

        let marker = crate::prep::prepared_marker(&s, 1, &[id.0]);
        let thumb = s.thumb_job(id, THUMB_SIZES[0]).unwrap();
        assert_eq!(thumb.original_keys, OriginalKeys::default());
        let (cache, thumb_key) = thumb.cache.clone().unwrap();
        let view_key = s.loupe_job(id, 64, 64, true).unwrap().view_cache.unwrap().1;
        let thumb_image = Rgba8::from_fn(64, 64, |_, _| [7, 19, 31, 255]);
        let view_image = Rgba8::from_fn(64, 64, |_, _| [200, 90, 10, 255]);
        cache.put(thumb_key, Arc::new(thumb_image.clone()));
        cache.put(view_key, Arc::new(view_image.clone()));

        online.store(false, Ordering::Relaxed);
        proxy.store(true, Ordering::Relaxed);
        assert_eq!(crate::prep::prepared_marker(&s, 1, &[id.0]), marker, "going offline doesn't re-plan");
        let job = s.thumb_job(id, THUMB_SIZES[0]).unwrap();
        assert_eq!(job.original_keys.cache, Some(thumb_key));
        assert_ne!(job.cache.as_ref().unwrap().1, thumb_key);
        assert_eq!(job.run().rendered.unwrap().image.data, thumb_image.data);
        assert_eq!(s.loupe_job(id, 64, 64, true).unwrap().cached_view().unwrap().data, view_image.data);
        let quick = s.quick_view_job(id, 64, true).unwrap().run();
        assert_eq!(quick.quick, Some(QuickSource::Cached));
        assert_eq!(quick.rendered.unwrap().image.data, view_image.data);

        // a size the original never had renders from the Smart Preview, under the salted key only
        let other = s.thumb_job(id, THUMB_SIZES[1]).unwrap();
        let (own, original) = (other.cache.as_ref().unwrap().1, other.original_keys.cache.unwrap());
        // The synchronous job already validated and decoded the proxy. Its pixels remain
        // usable if the file disappears or availability is invalidated before rendering.
        let path = crate::smart::PreviewPath::new(&dir, s.catalog.photo(id).unwrap());
        std::fs::remove_file(path.write_path()).unwrap();
        let result = other.run();
        assert!(result.rendered.is_ok());
        assert!(cache.get(own).is_some());
        assert!(cache.get(original).is_none());
        s.accept(&result);
        let held = s.thumb_job(id, THUMB_SIZES[1]).unwrap();
        assert_eq!(held.cache.as_ref().unwrap().1, own);
        assert_eq!(held.original_keys.cache, Some(original));
    }

    #[test]
    fn reload_refreshes_offline_wb_without_changing_online_cache_keys() {
        use crate::SourceLevel;
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        // The keys hash the process-wide lens database generation, which other tests bump by reloading it, so
        // the comparisons run alone in a child process.
        const CHILD: &str = "LIGHTCRAFT_TEST_RELOAD_WB_KEYS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "cmd::convert::tests::reload_refreshes_offline_wb_without_changing_online_cache_keys", "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let dir = crate::tests::TestDir::new("smart-preview-key-test");
        let (mut s, id, online, proxy_present) = kelvin_raw(&dir);
        let keys = |s: &mut Session| {
            let ph = s.catalog.photo(id).unwrap().clone();
            (
                s.loupe_job(id, 64, 64, true).unwrap().key,
                s.quick_view_job(id, 64, true).unwrap().key,
                s.thumb_job(id, 64).unwrap().cache.unwrap().1,
                s.variant_job(id, &ph.develop, 64).unwrap().key,
                s.view_key(&ph, true),
            )
        };
        let original_keys = keys(&mut s);
        online.store(false, Ordering::Relaxed);
        assert_eq!(keys(&mut s), original_keys, "an offline photo without a Smart Preview can use its existing cached renders");
        let p = s.catalog.photo(id).unwrap();
        let proxy = crate::smart::PreviewPath::new(&dir, p);
        let path = proxy.write_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let image = lightcraft_raster::Rgb32f::new(8, 8);
        std::fs::write(path, crate::smart::encode(&image, None).unwrap()).unwrap();
        assert_eq!(keys(&mut s), original_keys, "an incompatible Smart Preview cannot claim the render cache slot");
        write_compatible_proxy(&dir, s.catalog.photo(id).unwrap());
        proxy_present.store(true, Ordering::Relaxed);
        let proxy_keys = keys(&mut s);
        online.store(true, Ordering::Relaxed);
        s.media.insert(id, SourceLevel::Thumb, Arc::new(lightcraft_raster::Rgb32f::new(64, 64)));

        let info = crate::media::ProbeInfo { width: 64, height: 64, as_shot_wb: Some((4986.0, -2.0)), ..Default::default() };
        s.media.file_probe = Some(Arc::new(move |_| Ok(info.clone())));
        assert_eq!(s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap()["reloaded"], json!([id.0]));
        assert_eq!(s.catalog.photo(id).unwrap().as_shot_wb, Some((4986.0, -2.0)));
        assert_eq!(keys(&mut s), original_keys);
        assert!(s.media.has_source(id, SourceLevel::Thumb), "learning WB does not change the decoded source");

        online.store(false, Ordering::Relaxed);
        let updated = keys(&mut s);
        assert_ne!(updated.0, proxy_keys.0);
        assert_ne!(updated.1, proxy_keys.1);
        assert_ne!(updated.2, proxy_keys.2);
        assert_ne!(updated.3, proxy_keys.3);
        assert_ne!(updated.4, proxy_keys.4);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(keys(&mut s), proxy_keys);
    }

    /// End to end on a public Panasonic raw (skipped without the corpus): a catalog from before the lens data was read
    /// gets it on Reload, the render changes to the corrected one, and Undo takes it all back.
    #[test]
    fn corpus_reload_corrects_an_rw2_catalogued_without_lens_data() {
        let root = std::env::var_os("LIGHTCRAFT_CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("../../corpus"));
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

    #[test]
    fn reload_classifies_only_copies_using_the_probed_file() {
        let mut cat = lightcraft_catalog::Catalog::new();
        let mut original = Photo::new(PhotoId(1), Source::File { path: "/original.dng".into() }, "original.dng", "DNG", 8, 8, "");
        original.kind = lightcraft_catalog::MediaKind::Raw;
        cat.apply(Op::AddPhoto { photo: Box::new(original.clone()) }).unwrap();
        for (id, path) in [(2, "/original.dng"), (3, "/other.dng")] {
            let mut copy = original.clone();
            copy.id = PhotoId(id);
            copy.copy_of = Some(original.id);
            copy.source = Source::File { path: path.into() };
            cat.apply(Op::AddPhoto { photo: Box::new(copy) }).unwrap();
        }
        let info =
            crate::media::ProbeInfo { width: 8, height: 8, format: "PNG".into(), kind: lightcraft_catalog::MediaKind::Image, ..Default::default() };
        let mut ops = Vec::new();
        let mut changed = Vec::new();
        reload_ops(&cat, original.id, &info, &mut ops, &mut changed, cat.photos().map(|p| p.id), |id| id == original.id);
        cat.apply(Op::Batch { ops }).unwrap();
        for id in [1, 2] {
            let p = cat.photo(PhotoId(id)).unwrap();
            assert_eq!((p.kind, p.format.as_str()), (lightcraft_catalog::MediaKind::Image, "PNG"));
        }
        let other = cat.photo(PhotoId(3)).unwrap();
        assert_eq!((other.kind, other.format.as_str()), (lightcraft_catalog::MediaKind::Raw, "DNG"));
    }
}
