//! Write, per raw, the CIELAB colour each pixel hands a measured look, as the app renders the photo, encoded as below:
//! the input of a fitted look (`tools/fit_look.py` pairs it with the camera's conversion of the same raw).
//!
//! The look `ID` (a built-in look of the raws' camera, e.g. `look:x-t5/provia`) is swapped, in this process only, for
//! a probe whose nodes hold their own CIELAB coordinates, scaled to 0..1: trilinear interpolation reproduces a linear
//! function exactly, so a 32-bit linear Adobe RGB export of the photo with that profile holds, per pixel,
//! `((L/100, (a-min)/(max-min), (b-min)/(max-min)))^(563/256)`, clamped to the grid as the look clamps it.
//!
//! usage: cargo run --release -p lightcraft-engine --example probe_look -- ID LONG_EDGE OUT_DIR RAF…
//! Writes OUT_DIR/<raf stem>.tif (float32 RGB) and, once that is complete, OUT_DIR/<raf stem>.json: the raw it was made
//! from and the camera calibration compiled into this build, which `tools/fit_look.py` checks against the look file it
//! fits. The raws' earlier probes in OUT_DIR are removed before the first export; inputs are only read. A run holds a
//! lock on OUT_DIR (`.probe_look.lock`) until it ends, and another run into the same folder is refused while it does.
use lightcraft_engine::Session;
use lightcraft_engine::catalog::PhotoId;
use lightcraft_engine::export::{ExportOptions, export_photo};
use lightcraft_pipeline::looks::{self, Axis, Look, LookLabel};
use serde_json::json;

const LIGHTNESS: Axis = Axis { min: 0.0, max: 100.0, n: 17 };
const AB: Axis = Axis { min: -168.0, max: 168.0, n: 29 };

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [id, edge, out, rafs @ ..] = args.as_slice() else {
        return Err("usage: probe_look ID LONG_EDGE OUT_DIR RAF…".into());
    };
    let edge: u64 = edge.parse().map_err(|_| "LONG_EDGE is a number")?;
    let real = lightcraft_engine::camera_looks::find(id).ok_or(format!("{id}: not a built-in look"))?;
    let at = |a: Axis, i: usize| a.min + (a.max - a.min) * i as f32 / (a.n - 1) as f32;
    let mut nodes = Vec::new();
    for l in 0..LIGHTNESS.n {
        for a in 0..AB.n {
            for b in 0..AB.n {
                let unit = |x: Axis, i: usize| (at(x, i) - x.min) / (x.max - x.min);
                nodes.push([unit(LIGHTNESS, l), unit(AB, a), unit(AB, b)]);
            }
        }
    }
    // the look file's camera colour (the input every look of the model shares)
    let file = lightcraft_engine::camera_looks::BUNDLED.iter().find(|(m, _)| real.fits(m)).ok_or("no look file")?.1;
    let v: serde_json::Value = serde_json::from_str(file).map_err(|e| e.to_string())?;
    let forward: [[f64; 3]; 3] = serde_json::from_value(v["input"]["forward_matrix"].clone()).map_err(|e| e.to_string())?;
    let white: [f64; 3] = serde_json::from_value(v["input"]["white"].clone()).map_err(|e| e.to_string())?;
    let label = LookLabel { id, model: &real.model, name: &real.name, group: &real.group, description: "probe" };
    let probe = Look::new(label, forward, white, LIGHTNESS, AB, nodes)?;
    looks::register(probe);
    std::fs::create_dir_all(out).map_err(|e| format!("{out}: {e}"))?;
    // one run at a time per folder, from the check of the old records to the last write: two overlapping runs would both
    // pass the check below and could leave one raw's TIFF beside the other's record. The lock is the OS's, so it goes
    // with the process, however it ends, and needs no cleaning up.
    let claim_path = std::path::Path::new(out).join(".probe_look.lock");
    let claim = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&claim_path)
        .map_err(|e| format!("{}: {e}", claim_path.display()))?;
    match claim.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(format!("{out}: another probe_look run is writing into this folder: wait for it, or probe into another folder"));
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(format!("{}: {e}", claim_path.display())),
    }
    let o =
        ExportOptions::from_params(&json!({"format": "tiff", "bitDepth": 32, "colorSpace": "adobeRgb", "longEdge": edge, "tiffCompression": "none"}))
            .map_err(|e| e.to_string())?;
    // one probe per file name: two raws of the same name (another folder, a camera's numbering wrapping round) would
    // overwrite each other's probe, and the fit would pair one raw's probe with the other's conversion. Case is ignored,
    // as the file systems of Windows and macOS do.
    let stem_of = |raf: &str| std::path::Path::new(raf).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut seen = std::collections::HashMap::new();
    for raf in rafs {
        if let Some(first) = seen.insert(stem_of(raf).to_lowercase(), raf) {
            return Err(format!("{first} and {raf} have the same name: rename one, or probe them into different folders"));
        }
    }
    // the same across runs into one folder: a probe made from another raw is not replaced
    let mut probes = Vec::new();
    for raf in rafs {
        let path = std::fs::canonicalize(raf).map_err(|e| format!("{raf}: {e}"))?.to_string_lossy().to_string();
        let stem = stem_of(raf);
        let dst = std::path::Path::new(out).join(format!("{stem}.tif"));
        let record = dst.with_extension("json");
        match std::fs::read_to_string(&record) {
            Ok(text) => {
                let old: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}; delete it", record.display()))?;
                if old["raw"].as_str() != Some(path.as_str()) {
                    return Err(format!("{}: the probe of another raw ({}): delete it, or probe into another folder", record.display(), old["raw"]));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", record.display())),
        }
        probes.push((path, stem, dst, record));
    }
    // none of these raws keeps an older probe if this run stops part-way (the record goes first: it vouches for the TIFF)
    for (_, _, dst, record) in &probes {
        for old in [record, dst] {
            match std::fs::remove_file(old) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", old.display())),
            }
        }
    }
    let input = json!({
        "forward_matrix": forward,
        "white": white,
        "lightness": [f64::from(LIGHTNESS.min), f64::from(LIGHTNESS.max), LIGHTNESS.n as f64],
        "ab": [f64::from(AB.min), f64::from(AB.max), AB.n as f64],
    });
    for (path, stem, dst, record) in probes {
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [path]})).map_err(|e| e.to_string())?;
        let pid = r["imported"][0].as_u64().ok_or(format!("{path}: not imported"))?;
        s.execute("library.select", &json!({"ids": [pid], "active": pid})).map_err(|e| e.to_string())?;
        // Discard any develop edits read from a sidecar before applying the probe.
        s.execute("develop.reset", &json!({})).map_err(|e| e.to_string())?;
        // Export runs the normal RAW loader, including its look exposure correction.
        s.execute("develop.profile", &json!({"id": id, "amount": 100})).map_err(|e| e.to_string())?;
        let e = export_photo(&mut s, PhotoId(pid), &o, 1)?;
        std::fs::write(&dst, &e.bytes).map_err(|err| format!("{}: {err}", dst.display()))?;
        let made = json!({"raw": path, "model": v["model"], "input": input, "raw_exposure_bias": v["raw_exposure_bias"]});
        std::fs::write(&record, made.to_string()).map_err(|err| format!("{}: {err}", record.display()))?;
        eprintln!("{stem}: {}x{}", e.width, e.height);
    }
    drop(claim);
    Ok(())
}
