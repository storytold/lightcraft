//! `lightcraft-cli eye-check FILES… --out DIR`: run Assisted Culling's eye check on real photos and
//! write what it saw, to judge and tune it.
//!
//! The photos are added in place to a new library under `--out` (nothing is written next to them:
//! XMP auto-write is off), `photo.analyze` runs on them with `eyes: true`, and for every face it
//! judged a picture is written: the face, and beside it the two eye patches the measurements ran
//! on, with the verdicts in `report.json` and an `index.html` to look through. Needs the YuNet face
//! detector and MediaPipe's face and iris landmark models (Settings ▸ Faces, or
//! `$LIGHTCRAFT_FACE_MODELS`); `--landmarks FILE` (once for each) installs them from the
//! `face_landmark.tflite` and `iris_landmark.tflite` you downloaded, accepting their licence
//! (Apache-2.0).

use std::path::PathBuf;
use std::time::Instant;

use lightcraft_engine::Session;
use lightcraft_engine::catalog::PhotoId;
use lightcraft_raster::Rgb32f;
use serde_json::{Value, json};

const USAGE: &str = "lightcraft-cli eye-check [FILES…] [--list FILE] [--landmarks face_landmark.tflite --landmarks iris_landmark.tflite] --out DIR";
/// Side of the face picture.
const FACE_SIDE: usize = 192;
/// Eye patches are drawn this many times their size.
const ZOOM: usize = 2;

pub fn run(args: &[String]) -> Result<(), String> {
    let (mut files, mut out, mut landmarks) = (Vec::<String>::new(), None::<PathBuf>, Vec::<String>::new());
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                out = Some(PathBuf::from(args.get(i + 1).ok_or(format!("--out needs a folder\n{USAGE}"))?));
                i += 1;
            }
            "--landmarks" => {
                landmarks.push(args.get(i + 1).ok_or(format!("--landmarks needs a file\n{USAGE}"))?.clone());
                i += 1;
            }
            "--list" => {
                let list = args.get(i + 1).ok_or(format!("--list needs a file\n{USAGE}"))?;
                let text = std::fs::read_to_string(list).map_err(|e| format!("{list}: {e}"))?;
                files.extend(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from));
                i += 1;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            f => files.push(f.to_string()),
        }
        i += 1;
    }
    let out = out.ok_or(format!("--out is required\n{USAGE}"))?;
    if files.is_empty() {
        return Err(format!("no photos given\n{USAGE}"));
    }
    if out.exists() && std::fs::read_dir(&out).map_err(|e| format!("{}: {e}", out.display()))?.next().is_some() {
        return Err(format!("{}: --out must be a new or empty folder", out.display()));
    }
    let faces_dir = out.join("faces");
    std::fs::create_dir_all(&faces_dir).map_err(|e| format!("{}: {e}", faces_dir.display()))?;
    let mut s = Session::new().with_fs().with_system_clock();
    s.open_library(out.join("library"), false).map_err(|e| format!("library: {e}"))?;
    s.execute("library.xmpPreferences", &json!({"autoWrite": false})).map_err(|e| e.to_string())?;
    s.face_models_dir = lightcraft_engine::config::default_face_models_dir();
    for file in &landmarks {
        let r = s.execute("faces.models.install", &json!({"path": file, "acknowledged": true})).map_err(|e| e.to_string())?;
        eprintln!("eye-check: installed {} ({})", r["installed"]["name"], r["installed"]["licence"]["name"]);
    }
    let r = s.execute("library.import", &json!({"paths": files, "mode": "add"})).map_err(|e| e.to_string())?;
    // a photo that did not import would be missing from the report without a word: stop instead
    let ids: Vec<u64> = crate::import_targets(&r)?.iter().filter_map(Value::as_u64).collect();
    eprintln!("eye-check: {} photos added; checking eyes…", ids.len());
    let t = Instant::now();
    let analysis = s.execute("photo.analyze", &json!({"ids": ids, "eyes": true})).map_err(|e| e.to_string())?;
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    eprintln!("eye-check: analysed in {:.1} s ({:.0} ms a photo)", ms / 1000.0, ms / ids.len().max(1) as f64);
    let mut rows = Vec::new();
    let mut html = String::from(
        "<!doctype html><meta charset=utf-8><title>Eye check</title><style>body{font:13px system-ui;background:#222;color:#ddd}\
         .p{margin:12px 0;border-top:1px solid #444;padding-top:6px}.f{display:inline-block;margin:4px;vertical-align:top}\
         .closed{color:#f77}.open{color:#7d7}.unsure{color:#ec6}.best{color:#6cf}</style>\n",
    );
    for p in analysis["photos"].as_array().into_iter().flatten() {
        let Some(id) = p["id"].as_u64() else { continue };
        let name = s.catalog.photo(PhotoId(id)).map(|ph| ph.file_name.clone()).unwrap_or_default();
        let shown = escape(&name);
        let faces = p["eyes"]["faces"].as_array().cloned().unwrap_or_default();
        html.push_str(&format!(
            "<div class=p><b>{shown}</b> burst {} {} · frame focus {} · eye focus {} · {} face(s), {} closed, {} too small<br>\n",
            p["group"],
            if p["best"].as_bool() == Some(true) { "<span class=best>BEST</span>" } else { "" },
            p["sharpness"],
            p["eyes"]["sharpness"],
            faces.len(),
            p["eyes"]["closed"],
            p["eyes"]["tooSmall"],
        ));
        let img = match upright(&mut s, PhotoId(id)) {
            Ok(img) => Some(img),
            Err(e) => {
                eprintln!("eye-check: {name}: {e}");
                None
            }
        };
        for (k, f) in faces.iter().enumerate() {
            // named by photo id, so two file names can never come to the same picture
            let file = format!("{id}-{k}.png");
            if let Some(img) = &img {
                match face_picture(img, f) {
                    Ok(png) => {
                        if let Err(e) = std::fs::write(faces_dir.join(&file), png) {
                            eprintln!("eye-check: {file}: {e}");
                        }
                    }
                    Err(e) => eprintln!("eye-check: {file}: {e}"),
                }
            }
            let eye = |n: usize| {
                let e = &f["eyes"][n];
                format!(
                    "<span class={}>{}</span> open {} bright {} sharp {}",
                    e["state"].as_str().unwrap_or(""),
                    e["state"].as_str().unwrap_or(""),
                    e["openness"],
                    e["bright"],
                    e["sharpness"]
                )
            };
            html.push_str(&format!(
                "<div class=f><img src=\"faces/{file}\"><br>eyes {} px apart · face {}{}<br>R: {}<br>L: {}</div>\n",
                f["eyeDistance"],
                f["presence"],
                if f["closed"].as_bool() == Some(true) { " <span class=closed>CLOSED</span>" } else { "" },
                eye(0),
                eye(1)
            ));
            rows.push(json!({"photo": name, "face": k, "picture": format!("faces/{file}"), "result": f}));
        }
        html.push_str("</div>\n");
    }
    let report = json!({"photos": ids.len(), "ms": ms, "faces": rows, "analysis": analysis});
    let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(out.join("report.json"), text).map_err(|e| format!("report.json: {e}"))?;
    std::fs::write(out.join("index.html"), html).map_err(|e| format!("index.html: {e}"))?;
    println!("eye-check: {} faces judged in {} photos; open {}", rows.len(), ids.len(), out.join("index.html").display());
    Ok(())
}

/// The photo upright at preview size, as the eye check reads it.
fn upright(s: &mut Session, id: PhotoId) -> Result<Rgb32f, String> {
    let orientation = s.catalog.photo(id).ok_or("no such photo")?.develop.orientation;
    let src = s.source_now(id, lightcraft_engine::SourceLevel::Preview)?;
    Ok(src.oriented(orientation))
}

fn num(v: &Value) -> f32 {
    v.as_f64().unwrap_or(0.0) as f32
}

/// The face (colour, `FACE_SIDE` square) with its two eye patches (grey, zoomed) beside it, as PNG.
fn face_picture(img: &Rgb32f, f: &Value) -> Result<Vec<u8>, String> {
    let (iw, ih) = (img.width as f32, img.height as f32);
    let at = |n: usize| (num(&f["eyes"][n]["at"][0]) * iw, num(&f["eyes"][n]["at"][1]) * ih);
    let (r, l) = (at(0), at(1));
    let patches: Vec<(Vec<u8>, usize, usize)> = (0..2).filter_map(|n| lightcraft_pipeline::eyes::patch_grey(img, r, l, n)).collect();
    let (pw, ph) = patches.first().map_or((0, 0), |p| (p.1 * ZOOM, p.2 * ZOOM));
    let (w, h) = (FACE_SIDE + 4 + pw, FACE_SIDE.max(ph * 2 + 4));
    let mut rgb = vec![32u8; w * h * 3];
    // the face: its box, squared and grown a little, brought to a mid grey like the patches
    let rect = &f["rect"];
    let (x0, y0, x1, y1) = (num(&rect["x0"]) * iw, num(&rect["y0"]) * ih, num(&rect["x1"]) * iw, num(&rect["y1"]) * ih);
    let side = (x1 - x0).max(y1 - y0) * 1.3;
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let mut lum = Vec::new();
    for y in 0..FACE_SIDE {
        for x in 0..FACE_SIDE {
            let sx = cx + (x as f32 / FACE_SIDE as f32 - 0.5) * side;
            let sy = cy + (y as f32 / FACE_SIDE as f32 - 0.5) * side;
            lum.push(img.sample_bilinear(sx, sy));
        }
    }
    let mut ls: Vec<f32> = lum.iter().map(|c| 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2]).filter(|v| v.is_finite()).collect();
    ls.sort_by(f32::total_cmp);
    let mid = ls.get(ls.len() / 2).copied().unwrap_or(0.18);
    let gain = if mid > 1e-6 { (0.18 / mid).clamp(0.25, 32.0) } else { 1.0 };
    let enc = |v: f32| (srgb((v * gain).clamp(0.0, 1.0)) * 255.0).round() as u8;
    for (i, c) in lum.iter().enumerate() {
        let (x, y) = (i % FACE_SIDE, i / FACE_SIDE);
        let o = (y * w + x) * 3;
        if let Some(px) = rgb.get_mut(o..o + 3) {
            px.copy_from_slice(&[enc(c[0]), enc(c[1]), enc(c[2])]);
        }
    }
    for (k, (g, pw0, ph0)) in patches.iter().enumerate() {
        let (ox, oy) = (FACE_SIDE + 4, k * (ph + 4));
        for y in 0..ph0 * ZOOM {
            for x in 0..pw0 * ZOOM {
                let v = g.get((y / ZOOM) * pw0 + x / ZOOM).copied().unwrap_or(0);
                let o = ((oy + y) * w + ox + x) * 3;
                if let Some(px) = rgb.get_mut(o..o + 3) {
                    px.copy_from_slice(&[v, v, v]);
                }
            }
        }
    }
    let image = lightcraft_codecs::encode::EncodeImage::new(w as u32, h as u32, 3, lightcraft_codecs::encode::Samples::U8(&rgb));
    lightcraft_codecs::encode::encode_png(&image, &lightcraft_codecs::encode::EncodeMeta::default()).map_err(|e| e.to_string())
}

/// `text` safe to put in HTML.
fn escape(text: &str) -> String {
    text.chars().fold(String::with_capacity(text.len()), |mut out, c| {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
        out
    })
}

/// sRGB encoding of a linear value (0..1).
fn srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}
