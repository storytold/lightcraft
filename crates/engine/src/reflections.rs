//! Local reflection correction: a small, source-bound linear Rec.2020 delta grid.
//! The original is never rewritten. Rendering, history, thumbnails and exports use the same delta.
//!
//! A correction is a file `<library>/reflections/<id>.lcr`. The develop settings keep only its
//! `id`: 16 hex digits derived from the model, the photo's content and the quality, never a path.
//! So the correction moves with the library, an imported XMP, preset or catalog can't point the
//! app at another file, and calculating the same correction again reuses one file.
use lightcraft_develop::Reflection;
use lightcraft_pipeline::masks::Mattes;
use lightcraft_preview::{Hash128, Hasher128};
use lightcraft_raster::Rgb32f;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

const MAGIC: &[u8; 8] = b"LCREFL01";
const MAX_EDGE: usize = 1024;
/// Part of every correction id: a change to the correction format makes new ids.
const VERSION: &str = "reflection-1";
/// The folder in the library that holds the corrections.
pub const DIR: &str = "reflections";
/// Correction grids kept in memory (each at most 1024² × 12 bytes).
const GRIDS_IN_MEMORY: usize = 8;

/// The last result, held weakly: a hit needs the same source picture, the same settings and the
/// same sky matte, and the memo never keeps a full-size picture alive on its own.
struct Memo {
    settings: Reflection,
    source: Weak<Rgb32f>,
    mattes: Option<Weak<Mattes>>,
    result: Weak<Rgb32f>,
}
#[derive(Default)]
struct Cache {
    /// Least recently used first.
    grids: Vec<(String, Arc<Rgb32f>)>,
    memo: Option<Memo>,
}
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
/// The cache, for a moment: no file is read and no pixel touched while it is held.
fn cache() -> std::sync::MutexGuard<'static, Cache> {
    CACHE.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn identity(key: Option<Hash128>) -> String {
    key.map(|k| format!("{k:?}")).unwrap_or_default()
}

/// The id of the correction `model` makes at `edge` for the photo whose content is `source_key`.
pub fn correction_id(model: &str, source_key: &str, edge: u32) -> String {
    let pinned = lightcraft_reflections::pinned_sha256(model).unwrap_or(model);
    let h = Hasher128::new().str(VERSION).str(pinned).str(source_key).u64(edge as u64).finish();
    format!("{:016x}", h.0 as u64)
}
/// An id as [`correction_id`] writes it: anything else (an old absolute path, a name with a
/// separator) never reaches the file system.
pub fn valid_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn file(dir: &Path, id: &str) -> Result<PathBuf, String> {
    if !valid_id(id) {
        return Err("This reflection correction was made by an older version or elsewhere. Recalculate or reset reflection removal.".into());
    }
    Ok(dir.join(format!("{id}.lcr")))
}

impl crate::Session {
    /// The library's `reflections` folder; `None` when the library is not on disk.
    pub fn reflections_dir(&self) -> Option<PathBuf> {
        self.reflections_dir_override.clone().or_else(|| self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(DIR)))
    }

    /// Delete the correction files no photo uses any more (after resets, recalculations with
    /// another model or quality, or removed photos). Returns (files, bytes). Undo can bring back
    /// a correction deleted here only by recalculating it.
    pub fn reflections_clear_unused(&mut self) -> Result<(usize, u64), String> {
        let Some(dir) = self.reflections_dir() else { return Ok((0, 0)) };
        let used: std::collections::HashSet<String> =
            self.catalog.photos().map(|p| p.develop.reflection.correction.clone()).filter(|c| valid_id(c)).collect();
        let Ok(entries) = std::fs::read_dir(&dir) else { return Ok((0, 0)) };
        let (mut files, mut bytes) = (0, 0);
        for entry in entries.flatten() {
            let path = entry.path();
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if path.extension().is_some_and(|e| e == "lcr") && valid_id(stem) && !used.contains(stem) {
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(&path).is_ok() {
                    files += 1;
                    bytes += len;
                }
            }
        }
        cache().grids.retain(|(id, _)| used.contains(id));
        Ok((files, bytes))
    }
}

/// Zero strength is exactly the unchanged input, including HDR values above white.
pub fn apply(
    src: &Arc<Rgb32f>,
    r: &Reflection,
    key: Option<Hash128>,
    dir: Option<&Path>,
    mattes: Option<&Arc<Mattes>>,
) -> Result<Arc<Rgb32f>, String> {
    if !r.enabled || r.amount == 0.0 || r.correction.is_empty() {
        return Ok(src.clone());
    }
    if src.width == 0 || src.height == 0 || src.width.checked_mul(src.height) != Some(src.data.len()) {
        return Err("Invalid reflection source dimensions".into());
    }
    if !r.amount.is_finite() || !(0.0..=100.0).contains(&r.amount) {
        return Err("Invalid reflection strength".into());
    }
    if r.source_key.is_empty() || r.source_key != identity(key) {
        return Err("The photo changed. Recalculate or reset reflection removal.".into());
    }
    if ![r.left, r.top, r.right, r.bottom, r.detail_protection].iter().all(|v| v.is_finite() && (0.0..=100.0).contains(v))
        || (r.limit_region && (r.left >= r.right || r.top >= r.bottom))
    {
        return Err("Invalid reflection protection area".into());
    }
    let path = file(dir.ok_or("Reflection corrections need a library saved on disk")?, &r.correction)?;
    {
        let cache = cache();
        if let Some(m) = &cache.memo
            && m.settings == *r
            && m.source.upgrade().is_some_and(|x| Arc::ptr_eq(&x, src))
            && match (&m.mattes, mattes) {
                (None, None) => true,
                (Some(a), Some(b)) => a.upgrade().is_some_and(|a| Arc::ptr_eq(&a, b)),
                _ => false,
            }
            && let Some(result) = m.result.upgrade()
        {
            return Ok(result);
        }
    }
    let grid = grid(&r.correction, &path)?;
    let image = Arc::new(mix(src, r, &grid, mattes.map(|m| &**m)));
    cache().memo =
        Some(Memo { settings: r.clone(), source: Arc::downgrade(src), mattes: mattes.map(Arc::downgrade), result: Arc::downgrade(&image) });
    Ok(image)
}

/// The grid of correction `id`, from memory or read (outside the lock) from `path`.
fn grid(id: &str, path: &Path) -> Result<Arc<Rgb32f>, String> {
    {
        let mut cache = cache();
        if let Some(i) = cache.grids.iter().position(|(k, _)| k == id) {
            let hit = cache.grids.remove(i);
            let g = hit.1.clone();
            cache.grids.push(hit);
            return Ok(g);
        }
    }
    let g = Arc::new(read_grid(path)?);
    let mut cache = cache();
    cache.grids.retain(|(k, _)| k != id);
    if cache.grids.len() >= GRIDS_IN_MEMORY {
        cache.grids.remove(0);
    }
    cache.grids.push((id.to_string(), g.clone()));
    Ok(g)
}

fn mix(src: &Rgb32f, r: &Reflection, grid: &Rgb32f, mattes: Option<&Mattes>) -> Rgb32f {
    let resized = lightcraft_raster::resample::resize(grid, src.width, src.height, lightcraft_raster::resample::Filter::Bilinear);
    let sky = if r.protect_sky {
        let small = lightcraft_raster::resample::fit(src, 384, 384, lightcraft_raster::resample::Filter::Lanczos3);
        let frame = lightcraft_pipeline::frame_for(&small, &Default::default(), &Default::default(), false);
        let alpha = lightcraft_pipeline::masks::shape_alpha(
            &lightcraft_develop::MaskShape::Sky,
            &frame,
            small.width,
            small.height,
            &small,
            &small.map(lightcraft_pipeline::local::log_lum),
            0.0,
            mattes,
        );
        Some(lightcraft_raster::resample::resize(&alpha, src.width, src.height, lightcraft_raster::resample::Filter::Bilinear))
    } else {
        None
    };
    let mut image = src.clone();
    let amount = r.amount as f32 / 100.0;
    for (i, (pixel, delta)) in image.data.iter_mut().zip(&resized.data).enumerate() {
        let x = (i % src.width) as f64 + 0.5;
        let y = (i / src.width) as f64 + 0.5;
        if r.limit_region
            && (x * 100.0 / (src.width as f64) < r.left
                || x * 100.0 / (src.width as f64) > r.right
                || y * 100.0 / (src.height as f64) < r.top
                || y * 100.0 / (src.height as f64) > r.bottom)
        {
            continue;
        }
        let mut a = amount * (1.0 - sky.as_ref().and_then(|s| s.data.get(i)).copied().unwrap_or(0.0).clamp(0.0, 1.0));
        if r.detail_protection > 0.0 {
            let brightness = pixel.iter().copied().fold(0.0f32, f32::max);
            let largest = delta.iter().map(|v| v.abs()).fold(0.0f32, f32::max);
            let cap = brightness * (1.0 - r.detail_protection as f32 / 100.0);
            if largest > cap && largest > 0.0 {
                a *= cap / largest;
            }
        }
        if a <= 0.0 {
            continue;
        }
        for (v, d) in pixel.iter_mut().zip(delta) {
            *v = (*v - a * d).max(0.0);
        }
    }
    image
}

fn read_grid(path: &Path) -> Result<Rgb32f, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("Reflection correction missing: {e}. Recalculate or reset reflection removal."))?;
    let mut bytes = Vec::new();
    file.by_ref().take((16 + MAX_EDGE * MAX_EDGE * 12 + 1) as u64).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.get(..8) != Some(MAGIC.as_slice()) {
        return Err("Invalid reflection correction".into());
    }
    let u32_at = |n| -> Result<usize, String> {
        let b: [u8; 4] = bytes.get(n..n + 4).ok_or("Truncated correction")?.try_into().map_err(|_| "Truncated correction")?;
        Ok(u32::from_le_bytes(b) as usize)
    };
    let (w, h) = (u32_at(8)?, u32_at(12)?);
    if w == 0 || h == 0 || w > MAX_EDGE || h > MAX_EDGE || bytes.len() != 16 + w * h * 12 {
        return Err("Invalid reflection dimensions".into());
    }
    let mut data = Vec::with_capacity(w * h);
    for b in bytes.get(16..).ok_or("Truncated correction")?.as_chunks::<12>().0 {
        let mut p = [0.0; 3];
        for (v, b) in p.iter_mut().zip(b.as_chunks::<4>().0.iter()) {
            *v = f32::from_le_bytes(*b);
            if !v.is_finite() || v.abs() > 4.0 {
                return Err("Invalid reflection values".into());
            }
        }
        data.push(p);
    }
    Ok(Rgb32f { width: w, height: h, data })
}

/// Models live under the platform's application support directory, or an explicit override.
pub fn models_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("LIGHTCRAFT_REFLECTION_MODELS")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| crate::config::config_dir().map(|p| p.join("reflection-models")))
}
pub fn valid_model(model: &str) -> bool {
    lightcraft_reflections::pinned_sha256(model).is_some()
}
#[cfg(not(target_arch = "wasm32"))]
pub fn available_model(model: &str) -> bool {
    valid_model(model) && models_dir().is_some_and(|p| lightcraft_reflections::installed(&p.join(model)))
}
#[cfg(target_arch = "wasm32")]
pub fn available_model(_model: &str) -> bool {
    false
}
/// The installed models, largest first.
pub fn installed_models() -> Vec<&'static str> {
    ["dsrnet-l-nature", "dsrnet-l", "dsrnet-s"].into_iter().filter(|m| available_model(m)).collect()
}
/// Whether any reflection model is installed.
pub fn available() -> bool {
    !installed_models().is_empty()
}

#[cfg(not(target_arch = "wasm32"))]
pub fn make(source: crate::media::SourceRef, key: Option<Hash128>, edge: u32, model: &str, dir: Option<&Path>) -> Result<Reflection, String> {
    use std::io::{BufWriter, Write};
    if !matches!(edge, 384 | 768 | 1024) || !valid_model(model) {
        return Err("Invalid reflection model or quality".into());
    }
    let source_key = identity(key);
    if source_key.is_empty() {
        return Err("This photo has no content identity, so a reflection correction can't be bound to it".into());
    }
    let root = dir.ok_or("Reflection removal needs a library saved on disk")?;
    let id = correction_id(model, &source_key, edge);
    let path = file(root, &id)?;
    let net = lightcraft_reflections::Net::load(&models_dir().ok_or("No reflection model directory")?.join(model), false)?;
    let src = source.load()?;
    let small = lightcraft_raster::resample::fit(&src, edge as usize, edge as usize, lightcraft_raster::resample::Filter::Lanczos3);
    let matrix = lightcraft_color::REC2020.to_space(&lightcraft_color::SRGB);
    let bytes: Vec<u8> = small.data.iter().flat_map(|p| matrix.apply_f32(*p).map(lightcraft_color::transfer::encode_srgb8)).collect();
    let clean = net.infer(&bytes, small.width, small.height)?;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    // Written beside the final name and renamed into place: a reader never sees half a file,
    // and two calculations of the same correction leave one complete file.
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
    let tmp = root.join(format!(".{id}.{}-{nonce}.tmp", std::process::id()));
    let file = std::fs::OpenOptions::new().create_new(true).write(true).open(&tmp).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut f = BufWriter::new(file);
        f.write_all(MAGIC)
            .and_then(|_| f.write_all(&(small.width as u32).to_le_bytes()))
            .and_then(|_| f.write_all(&(small.height as u32).to_le_bytes()))
            .map_err(|e| e.to_string())?;
        let to_working = lightcraft_color::SRGB.to_space(&lightcraft_color::REC2020);
        for (a, b) in bytes.as_chunks::<3>().0.iter().zip(clean) {
            let a = *a;
            let a = to_working.apply_f32(a.map(lightcraft_color::transfer::decode_srgb8));
            let b = to_working.apply_f32(b.map(lightcraft_color::transfer::srgb_to_linear));
            for (a, b) in a.iter().zip(b) {
                f.write_all(&(a - b).to_le_bytes()).map_err(|e| e.to_string())?;
            }
        }
        f.flush().map_err(|e| e.to_string())?;
        f.get_ref().sync_all().map_err(|e| e.to_string())?;
        drop(f);
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        // A grid of this id read before (an earlier calculation) is stale now.
        cache().grids.retain(|(k, _)| *k != id);
        Ok(Reflection {
            enabled: true,
            correction: id.clone(),
            source_key,
            amount: 35.0,
            quality: edge,
            model: model.into(),
            protect_sky: true,
            detail_protection: 60.0,
            ..Default::default()
        })
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

#[cfg(not(target_arch = "wasm32"))]
pub fn install_check(path: &std::path::Path) -> Result<(String, Vec<u8>), String> {
    let (manifest, bytes) = lightcraft_reflections::verified_weights(path)?;
    Ok((manifest.architecture, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A fresh folder with a 1×1 correction grid of `value` named `id`.
    fn grid(tag: &str, id: &str, value: f32) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-reflection-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut b = MAGIC.to_vec();
        b.extend(1u32.to_le_bytes());
        b.extend(1u32.to_le_bytes());
        for _ in 0..3 {
            b.extend(value.to_le_bytes());
        }
        std::fs::write(dir.join(format!("{id}.lcr")), b).unwrap();
        dir
    }
    fn reflection(id: &str, key: Option<Hash128>, amount: f64) -> Reflection {
        Reflection { enabled: true, correction: id.into(), source_key: identity(key), amount, quality: 384, ..Default::default() }
    }
    #[test]
    fn reflection_is_source_bound_zero_is_exact_and_strength_is_linear() {
        let id = "00000000000000a1";
        let dir = grid("linear", id, 0.2);
        let key = Some(Hash128(123));
        let mut r = reflection(id, key, 50.0);
        let src = Arc::new(Rgb32f::filled(2, 2, [0.5, 0.5, 2.0]));
        let out = apply(&src, &r, key, Some(&dir), None).unwrap();
        assert!((out.data[0][0] - 0.4).abs() < 1e-5);
        assert!((out.data[0][2] - 1.9).abs() < 1e-5);
        // (the memo is shared with tests running beside this one: compare values, not pointers)
        assert_eq!(*out, *apply(&src, &r, key, Some(&dir), None).unwrap());
        assert!(apply(&src, &r, Some(Hash128(456)), Some(&dir), None).is_err());
        r.amount = 0.0;
        assert!(Arc::ptr_eq(&src, &apply(&src, &r, key, Some(&dir), None).unwrap()));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_stored_path_never_reaches_the_file_system() {
        let id = "00000000000000a2";
        let dir = grid("paths", id, 0.2);
        let key = Some(Hash128(7));
        let src = Arc::new(Rgb32f::filled(1, 1, [0.5; 3]));
        // what an imported XMP, preset or an older catalog could carry
        for bad in [dir.join(format!("{id}.lcr")).to_string_lossy().into_owned(), "../00000000000000a2".into(), "00000000000000A2".into(), "x".into()]
        {
            let e = apply(&src, &reflection(&bad, key, 50.0), key, Some(&dir), None).unwrap_err();
            assert!(e.contains("Recalculate"), "{bad}: {e}");
        }
        assert!(apply(&src, &reflection(id, key, 50.0), key, None, None).unwrap_err().contains("library"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn ids_follow_model_content_and_quality_only() {
        let a = correction_id("dsrnet-s", "k1", 768);
        assert!(valid_id(&a));
        assert_eq!(a, correction_id("dsrnet-s", "k1", 768));
        assert_ne!(a, correction_id("dsrnet-l", "k1", 768));
        assert_ne!(a, correction_id("dsrnet-s", "k2", 768));
        assert_ne!(a, correction_id("dsrnet-s", "k1", 1024));
    }
    #[test]
    fn the_memo_follows_the_sky_matte_and_keeps_no_picture_alive() {
        let id = "00000000000000a3";
        let dir = grid("memo", id, 0.2);
        let key = Some(Hash128(9));
        let r = reflection(id, key, 50.0);
        let src = Arc::new(Rgb32f::filled(2, 2, [0.5; 3]));
        let plain = apply(&src, &r, key, Some(&dir), None).unwrap();
        let matte = Arc::new(Mattes::default());
        let with_matte = apply(&src, &r, key, Some(&dir), Some(&matte)).unwrap();
        assert!(!Arc::ptr_eq(&plain, &with_matte), "another matte is another result");
        let weak = Arc::downgrade(&with_matte);
        drop((plain, with_matte));
        assert!(weak.upgrade().is_none(), "the memo must not keep a full-size result alive");
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn concurrent_renders_do_not_wait_for_each_other() {
        // One render holding a large picture must not block a small one: the lock is held only
        // for lookups. A worker that kept it through its pixel loop would starve this loop.
        let id = "00000000000000a4";
        let dir = grid("concurrent", id, 0.1);
        let key = Some(Hash128(11));
        let r = reflection(id, key, 50.0);
        let big = Arc::new(Rgb32f::filled(1500, 1500, [0.5; 3]));
        let (d2, r2) = (dir.clone(), r.clone());
        let worker = std::thread::spawn(move || {
            for _ in 0..3 {
                let _ = apply(&big, &r2, key, Some(&d2), None).unwrap();
            }
        });
        let small = Arc::new(Rgb32f::filled(2, 2, [0.5; 3]));
        let t = std::time::Instant::now();
        for _ in 0..50 {
            let fresh = Arc::new((*small).clone());
            apply(&fresh, &r, key, Some(&dir), None).unwrap();
        }
        let small_time = t.elapsed();
        worker.join().unwrap();
        assert!(small_time < std::time::Duration::from_secs(2), "{small_time:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn reflection_survives_settings_roundtrip_and_affects_view_and_export() {
        let mut session = crate::Session::with_demo();
        let id = session.active().unwrap();
        let plain = session.render_job(id, 128, 128, false, true).unwrap().run().rendered.unwrap().image;
        let plain_export = session
            .export_job(id, plain.width, plain.height, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8)
            .unwrap()
            .run()
            .rendered
            .unwrap()
            .image;
        let job = session.render_job(id, 128, 128, false, true).unwrap();
        let cid = "00000000000000a5";
        let dir = grid("render", cid, 0.15);
        session.reflections_dir_override = Some(dir.clone());
        let mut d = (*session.develop_of(id).unwrap()).clone();
        d.reflection = reflection(cid, job.source_key, 100.0);
        let json = serde_json::to_vec(&d).unwrap();
        let restored = serde_json::from_slice(&json).unwrap();
        session.set_develop(id, restored, "Reflections").unwrap();
        let view = session.render_job(id, 128, 128, false, true).unwrap().run().rendered.unwrap().image;
        assert_ne!(plain.data, view.data);
        let export = session
            .export_job(id, view.width, view.height, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8)
            .unwrap()
            .run()
            .rendered
            .unwrap()
            .image;
        // (an export is rendered on its own path, so it is compared with the plain export)
        assert_ne!(plain_export.data, export.data, "the export carries the correction too");
        session.execute("develop.set", &serde_json::json!({"control":"reflection.amount","value":0})).unwrap();
        let zero = session.render_job(id, 128, 128, false, true).unwrap().run().rendered.unwrap().image;
        assert_eq!(plain, zero);
        let zero_export = session
            .export_job(id, plain.width, plain.height, lightcraft_pipeline::OutputSpace::Srgb, lightcraft_pipeline::OutputDepth::U8)
            .unwrap()
            .run()
            .rendered
            .unwrap()
            .image;
        assert_eq!(plain_export, zero_export);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unused_corrections_are_deleted_and_used_ones_kept() {
        let mut session = crate::Session::with_demo();
        let id = session.active().unwrap();
        let (used, unused) = ("00000000000000b1", "00000000000000b2");
        let dir = grid("unused", used, 0.1);
        std::fs::copy(dir.join(format!("{used}.lcr")), dir.join(format!("{unused}.lcr"))).unwrap();
        std::fs::write(dir.join("notes.txt"), b"the user's own").unwrap();
        session.reflections_dir_override = Some(dir.clone());
        let mut d = (*session.develop_of(id).unwrap()).clone();
        d.reflection = reflection(used, Some(Hash128(1)), 50.0);
        session.set_develop(id, d, "Reflections").unwrap();
        let (files, bytes) = session.reflections_clear_unused().unwrap();
        assert_eq!((files, bytes), (1, 28));
        assert!(dir.join(format!("{used}.lcr")).exists() && dir.join("notes.txt").exists());
        assert!(!dir.join(format!("{unused}.lcr")).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn region_and_detail_protection_preserve_clouds_and_cache_keys() {
        let id = "00000000000000a6";
        let dir = grid("protection", id, 1.0);
        let key = Some(Hash128(888));
        let src = Arc::new(Rgb32f::filled(4, 4, [0.8, 0.9, 1.0]));
        let mut r = reflection(id, key, 100.0);
        let unprotected = apply(&src, &r, key, Some(&dir), None).unwrap();
        assert_eq!(unprotected.data[0], [0.0, 0.0, 0.0]);
        r.detail_protection = 80.0;
        let gentle = apply(&src, &r, key, Some(&dir), None).unwrap();
        assert!(gentle.data[0][0] > 0.59, "clouds must not disappear");
        r.limit_region = true;
        r.top = 50.0;
        let limited = apply(&src, &r, key, Some(&dir), None).unwrap();
        assert_eq!(&limited.data[..8], &src.data[..8]);
        assert_ne!(&limited.data[8..], &src.data[8..]);
        r.detail_protection = 100.0;
        assert_eq!(*apply(&src, &r, key, Some(&dir), None).unwrap(), *src);
        let small = Arc::new(lightcraft_raster::resample::resize(&src, 2, 2, lightcraft_raster::resample::Filter::Bilinear));
        r.detail_protection = 80.0;
        let scaled = apply(&small, &r, key, Some(&dir), None).unwrap();
        assert_eq!(&scaled.data[..2], &small.data[..2]);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn default_settings_stay_compatible_and_area_controls_do_not_cross() {
        let mut d = lightcraft_develop::DevelopSettings::default();
        let json = serde_json::to_value(&d).unwrap();
        assert!(json.get("reflection").is_none());
        assert!(lightcraft_develop::controls::set(&mut d, "reflection.left", 100.0));
        assert!(d.reflection.left < d.reflection.right);
        assert!(lightcraft_develop::controls::set(&mut d, "reflection.bottom", 0.0));
        assert!(d.reflection.top < d.reflection.bottom);
        // a protection set without a correction is saved, not dropped
        let json = serde_json::to_value(&d).unwrap();
        assert!(json.get("reflection").is_some());
    }
    #[test]
    fn a_photo_without_content_identity_gets_no_correction() {
        let mut session = crate::Session::with_demo();
        let id = session.active().unwrap();
        let job = session.render_job(id, 64, 64, false, false).unwrap();
        let e = make(job.source, None, 384, "dsrnet-s", Some(Path::new("/nonexistent"))).unwrap_err();
        assert!(e.contains("content identity"), "{e}");
    }
    #[test]
    fn corrupt_reflection_file_is_an_error_not_a_panic() {
        let path = std::env::temp_dir().join(format!("lc-reflection-corrupt-{}", std::process::id()));
        std::fs::write(&path, b"LCREFL01").unwrap();
        assert!(read_grid(&path).is_err());
        let dir = grid("nan", "00000000000000a7", f32::NAN);
        assert!(read_grid(&dir.join("00000000000000a7.lcr")).is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
