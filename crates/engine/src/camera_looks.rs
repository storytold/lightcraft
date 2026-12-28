//! Camera looks built into LightCraft (`assets/camera-looks/`, see `assets/ATTRIBUTION.md`): a camera's own
//! renderings of its picture styles, measured from its conversions of charts or photos, each a 3D lookup
//! from white-balanced camera RGB to the camera's output (`lightcraft_pipeline::looks`,
//! `docs/camera-preview-colour.md`). A camera model's looks are profiles (`look:<model>/<look>`) that the profile
//! browser lists for that camera's raws. One JSON file per model holds its looks; they are parsed and registered with
//! the pipeline once per process, and a damaged file is skipped with a warning. They hold measured colour only.
use std::sync::{Arc, OnceLock};

use lightcraft_pipeline::looks::{self, Axis, Look, LookLabel};
use serde::Deserialize;

/// Format version of the look files. Version 1 also stored a look's nodes as hexadecimal (`nodes`), which this build
/// no longer reads.
const VERSION: u32 = 2;

/// Looks built into LightCraft: `(model, JSON)`.
pub const BUNDLED: &[(&str, &str)] =
    &[("X-T4", include_str!("../../../assets/camera-looks/X-T4.json")), ("X-T5", include_str!("../../../assets/camera-looks/X-T5.json"))];

#[derive(Deserialize)]
struct LookFile {
    version: u32,
    /// The camera model as its files report it (Exif `Model`).
    model: String,
    /// The profile browser group the looks are listed under.
    group: String,
    input: Input,
    /// A node value is `n · node_step + node_offset` for its stored 16-bit `n`.
    node_offset: f64,
    node_step: f64,
    looks: Vec<Entry>,
}

#[derive(Deserialize)]
struct Input {
    /// White-balanced camera RGB → CIE XYZ, rows.
    forward_matrix: [[f64; 3]; 3],
    /// The XYZ white CIELAB is taken against.
    white: [f64; 3],
    /// Lightness and a*/b* grids: first node, last node, node count.
    lightness: (f64, f64, usize),
    ab: (f64, f64, usize),
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    name: String,
    description: String,
    /// The look's grid nodes, every node's three channels as 16-bit numbers in grid order (lightness, then a*, then
    /// b*, b* fastest), packed as [`packed_codes`] reads them: base64 of a zlib stream.
    packed: String,
}

/// The profile id of look `look` of camera `model`.
pub fn profile_id(model: &str, look: &str) -> String {
    format!("{}{}/{}", looks::PREFIX, model.trim().to_ascii_lowercase(), look)
}

/// The 16-bit numbers, three per node, of a `packed` grid of `lightness` × `ab` × `ab` nodes. Decoded from base64,
/// the zlib stream inflates to two bytes for each number of each channel: first the high bytes of all of them, then
/// the low bytes, channel by channel and in grid order. Each is a zigzag-coded (0, −1, 1, −2, … as 0, 1, 2, 3, …)
/// 16-bit difference: the channel's number at the node less what the numbers before it in all three directions
/// predict (`n[l,a,b-1] + n[l,a-1,b] + n[l-1,a,b] − n[l,a-1,b-1] − n[l-1,a,b-1] − n[l-1,a-1,b] + n[l-1,a-1,b-1]`,
/// counting a node outside the grid as 0), all modulo 2¹⁶. Summing the differences along b*, then a*, then lightness
/// gives the numbers back.
fn packed_codes(packed: &str, lightness: usize, ab: usize) -> Result<Vec<u16>, String> {
    let n = lightness.checked_mul(ab).and_then(|v| v.checked_mul(ab)).ok_or("too many nodes")?;
    let values = n.checked_mul(3).ok_or("too many nodes")?;
    let size = values.checked_mul(2).ok_or("too many nodes")?;
    if n == 0 {
        return Err("no nodes".into());
    }
    let body = packed.trim_end_matches('=');
    if !packed.len().is_multiple_of(4) || packed.len() - body.len() > 2 || !body.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
    {
        return Err("the packed nodes are not base64".into());
    }
    let z = craft_mime::transfer::base64_decode(body.as_bytes());
    let bytes =
        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&z, size).map_err(|_| format!("the packed nodes don't inflate to {n} nodes"))?;
    if bytes.len() != size {
        return Err(format!("{} packed bytes is not {n} nodes", bytes.len()));
    }
    let (high, low) = bytes.split_at(values);
    let mut grid: Vec<u16> = high
        .iter()
        .zip(low)
        .map(|(h, l)| {
            let z = u16::from_be_bytes([*h, *l]);
            (z >> 1) ^ (z & 1).wrapping_neg()
        })
        .collect();
    for channel in grid.chunks_exact_mut(n) {
        for row in channel.chunks_exact_mut(ab) {
            for b in 1..ab {
                row[b] = row[b].wrapping_add(row[b - 1]);
            }
        }
        for plane in channel.chunks_exact_mut(ab * ab) {
            for i in ab..ab * ab {
                plane[i] = plane[i].wrapping_add(plane[i - ab]);
            }
        }
        for i in ab * ab..n {
            channel[i] = channel[i].wrapping_add(channel[i - ab * ab]);
        }
    }
    Ok((0..values).map(|i| grid[(i % 3) * n + i / 3]).collect())
}

/// Encode interleaved RGB node codes for the version 2 `packed` field. The grid has `lightness` × `ab` × `ab` nodes.
pub fn pack_nodes(codes: &[u16], lightness: usize, ab: usize) -> Result<String, String> {
    let values = lightness.checked_mul(ab).and_then(|v| v.checked_mul(ab)).and_then(|v| v.checked_mul(3));
    if codes.is_empty() || values != Some(codes.len()) {
        return Err("node codes do not match the grid dimensions".into());
    }
    let get = |c: usize, l: Option<usize>, a: Option<usize>, b: Option<usize>| match (l, a, b) {
        (Some(l), Some(a), Some(b)) => codes[((l * ab + a) * ab + b) * 3 + c],
        _ => 0,
    };
    let mut z = Vec::with_capacity(codes.len());
    for c in 0..3 {
        for l in 0..lightness {
            for a in 0..ab {
                for b in 0..ab {
                    let (l0, l1, a0, a1, b0, b1) = (Some(l), l.checked_sub(1), Some(a), a.checked_sub(1), Some(b), b.checked_sub(1));
                    let p = get(c, l0, a0, b1)
                        .wrapping_add(get(c, l0, a1, b0))
                        .wrapping_add(get(c, l1, a0, b0))
                        .wrapping_sub(get(c, l0, a1, b1))
                        .wrapping_sub(get(c, l1, a0, b1))
                        .wrapping_sub(get(c, l1, a1, b0))
                        .wrapping_add(get(c, l1, a1, b1));
                    let d = get(c, l0, a0, b0).wrapping_sub(p).cast_signed();
                    z.push(((d << 1) ^ (d >> 15)).cast_unsigned());
                }
            }
        }
    }
    let mut bytes: Vec<u8> = z.iter().map(|v| v.to_be_bytes()[0]).collect();
    bytes.extend(z.iter().map(|v| v.to_be_bytes()[1]));
    Ok(craft_mime::transfer::base64(&miniz_oxide::deflate::compress_to_vec_zlib(&bytes, 9)))
}

/// The grid nodes of 16-bit `codes`, three per node.
fn decode_nodes(codes: &[u16], offset: f64, step: f64) -> Result<Vec<[f32; 3]>, String> {
    if !(offset.is_finite() && step.is_finite() && step > 0.0) {
        return Err("bad node encoding".into());
    }
    let value = |n: u16| (f64::from(n) * step + offset) as f32;
    Ok(codes.as_chunks::<3>().0.iter().map(|c| c.map(value)).collect())
}

/// Parse and validate a look file (`origin` names it in errors).
fn parse(json: &str, origin: &str) -> Result<Vec<Look>, String> {
    let f: LookFile = serde_json::from_str(json).map_err(|e| format!("{origin}: {e}"))?;
    if f.version != VERSION {
        return Err(format!("{origin}: version {} (this build reads {VERSION})", f.version));
    }
    let axis = |(min, max, n): (f64, f64, usize)| Axis { min: min as f32, max: max as f32, n };
    f.looks
        .iter()
        .map(|e| {
            let nodes = packed_codes(&e.packed, f.input.lightness.2, f.input.ab.2)
                .and_then(|codes| decode_nodes(&codes, f.node_offset, f.node_step))
                .map_err(|why| format!("{origin}, {}: {why}", e.id))?;
            let label = LookLabel { id: &profile_id(&f.model, &e.id), model: &f.model, name: &e.name, group: &f.group, description: &e.description };
            Look::new(label, f.input.forward_matrix, f.input.white, axis(f.input.lightness), axis(f.input.ab), nodes)
                .map_err(|why| format!("{origin}: {why}"))
        })
        .collect()
}

/// Every built-in look, parsed and registered with the pipeline on first use.
pub fn all() -> &'static [Arc<Look>] {
    static ALL: OnceLock<Vec<Arc<Look>>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut out = Vec::new();
        for (model, json) in BUNDLED {
            match parse(json, &format!("built-in looks {model}")) {
                Ok(list) => {
                    for look in list {
                        looks::register(look.clone());
                        out.push(Arc::new(look));
                    }
                }
                Err(e) => eprintln!("lightcraft: ignoring camera looks {e}"),
            }
        }
        out
    })
}

/// The RAF exposure bias (EV) the built-in looks for `model` were measured at, when their file records it.
fn reference_bias(model: &str) -> Option<f64> {
    #[derive(Deserialize)]
    struct Reference {
        raw_exposure_bias: Option<f64>,
    }

    static BIASES: OnceLock<Vec<(&'static str, f64)>> = OnceLock::new();
    let biases = BIASES.get_or_init(|| {
        BUNDLED
            .iter()
            .filter_map(|&(model, json)| {
                let reference: Reference = serde_json::from_str(json).ok()?;
                Some((model, valid_bias(reference.raw_exposure_bias)?))
            })
            .collect()
    });
    biases.iter().find(|(name, _)| name.eq_ignore_ascii_case(model.trim())).map(|(_, bias)| *bias)
}

fn valid_bias(bias: Option<f64>) -> Option<f64> {
    bias.filter(|b| b.is_finite() && b.abs() <= 16.0)
}

/// Gain applied to camera RGB before looking up a measured look. For an X-T5, the difference between the look's
/// reference and the shot's raw exposure bias accounts for both dynamic range and ISO. Without either bias, use
/// the dynamic range setting (DR200 brightens a stop).
pub fn exposure(model: &str, bias: Option<f64>, dynamic_range: Option<u32>) -> f32 {
    match (reference_bias(model), valid_bias(bias)) {
        (Some(reference), Some(bias)) => (reference - bias).exp2() as f32,
        _ => dynamic_range.map_or(1.0, |dr| dr as f32 / 100.0),
    }
}

/// The built-in looks of camera `model` (as its files report it), in the order the file lists them.
pub fn for_model(model: &str) -> Vec<&'static Look> {
    all().iter().map(|l| l.as_ref()).filter(|l| l.fits(model)).collect()
}

/// The built-in looks of a photo shot on `camera` (Exif make and model, as the catalog keeps them: "FUJIFILM X-T4").
pub fn for_camera(camera: &str) -> Vec<&'static Look> {
    let camera = camera.trim();
    all()
        .iter()
        .map(|l| l.as_ref())
        .filter(|l| {
            let tail = camera.len().checked_sub(l.model.len()).and_then(|i| camera.get(i..));
            let before = camera.len().checked_sub(l.model.len() + 1).and_then(|i| camera.get(i..=i));
            tail.is_some_and(|t| l.fits(t)) && before.is_none_or(|c| c == " ")
        })
        .collect()
}

/// The built-in looks photo `p` can render: none unless it is a raw developed from its sensor data, and none for a DNG,
/// which its decoder develops with the file's own colour (a camera raw converted to DNG too).
pub fn for_photo(p: &lightcraft_catalog::Photo) -> Vec<&'static Look> {
    if !p.develops_raw() || p.format.eq_ignore_ascii_case("DNG") {
        return Vec::new();
    }
    for_camera(&p.meta.camera)
}

/// Whether photo `p` can render the built-in look with profile id `id`.
pub fn renders(p: &lightcraft_catalog::Photo, id: &str) -> bool {
    for_photo(p).iter().any(|l| l.id == id)
}

/// Why a render has the starting look instead of the built-in look its settings name ([`missing`]). Displays as the
/// English message; the UI translates it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MissingLook {
    pub look: &'static Look,
    /// The source is a smart preview standing in for an offline original.
    pub smart_preview: bool,
}

impl std::fmt::Display for MissingLook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = &self.look.name;
        if self.smart_preview {
            write!(
                f,
                "The profile “{name}” needs the original file, which is offline: its smart preview was made by an older version and can't render it. Reconnect the original or choose another profile."
            )
        } else {
            write!(f, "The profile “{name}” can't be rendered from this file. Choose another profile.")
        }
    }
}

/// What keeps a render of `settings` from a source with the facts `info` from having the built-in look they name; `None`
/// when it has the look, or none is asked for. `smart_preview`: the source is a smart preview standing in for an offline
/// original.
pub fn missing(settings: &lightcraft_develop::DevelopSettings, info: &lightcraft_pipeline::SourceInfo, smart_preview: bool) -> Option<MissingLook> {
    let look = find(&settings.profile.id).filter(|_| settings.profile.amount > 0.0)?;
    if looks::LookParams::new(settings, info).is_some() {
        return None;
    }
    Some(MissingLook { look, smart_preview })
}

/// The built-in look with profile id `id`.
pub fn find(id: &str) -> Option<&'static Look> {
    if !looks::is_look_profile(id) {
        return None;
    }
    all().iter().map(|l| l.as_ref()).find(|l| l.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A look's name is plain words; which of the camera's film simulations it renders is in the description.
    fn assert_plainly_named(l: &Look) {
        let films = ["velvia", "provia", "astia", "chrome", "neg.", "eterna", "reala", "fuji"];
        let names_a_film = films.iter().any(|w| l.name.to_lowercase().contains(w));
        assert!(!names_a_film && !l.name.contains('('), "“{}” is a plain name", l.name);
        assert!(l.description.contains("film simulation") && l.description.contains(&l.model), "{}: {}", l.name, l.description);
    }

    /// The nine bundled X-T4 looks parse, register, match the camera and render white and grey sensibly.
    #[test]
    fn the_bundled_x_t4_looks_parse_and_register() {
        let list = for_model("X-T4");
        assert_eq!(list.len(), 9, "the nine colour film simulations");
        let mut ids = std::collections::HashSet::new();
        for l in &list {
            assert!(ids.insert(l.id.clone()), "{} twice", l.id);
            assert_plainly_named(l);
            assert!(l.id.starts_with("look:x-t4/"), "{}", l.id);
            assert!(lightcraft_pipeline::looks::get(&l.id).is_some(), "{} registered", l.id);
            assert!(find(&l.id).is_some());
            // camera white renders as white, and a grey of 18 % of the sensor range as a light grey (the looks lift it; Classic Neg. tints it)
            let w = l.apply([1.0, 1.0, 1.0]);
            assert!(w.iter().all(|v| (0.85..=1.01).contains(v)), "{}: white {w:?}", l.id);
            let g = l.apply([0.18, 0.18, 0.18]);
            assert!(g.iter().all(|v| (0.1..=0.6).contains(v)), "{}: grey {g:?}", l.id);
        }
        assert_eq!(find("look:x-t4/velvia").map(|l| l.name.as_str()), Some("Vivid"));
        assert!(for_model("X-T3").is_empty());
        assert_eq!(for_camera("FUJIFILM X-T4").len(), 9);
        assert_eq!(for_camera("X-T4").len(), 9);
        assert!(for_camera("FUJIFILM X-T40").is_empty() && for_camera("FUJIFILM XX-T4").is_empty() && for_camera("").is_empty());
        assert!(find("lc.vivid").is_none());
    }

    /// A public X-T4 raw (raw.pixls.us 3914, DR100) records its camera colour for the looks: with its starting colour's
    /// table applied when decoded plainly, left out when decoded for a look, and the two render alike without a look.
    #[test]
    fn corpus_x_t4_raw_records_its_camera_colour() {
        let path = std::env::var_os("LIGHTCRAFT_CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
            .join("raw/raf-fuji-xt4-3914.raf");
        let Ok(bytes) = std::fs::read(&path) else {
            lightcraft_testkit::skip!(Corpus, "{} absent", path.display());
            return;
        };
        assert_eq!(lightcraft_meta::fujifilm_dynamic_range(&bytes), Some(100));
        let (plain, plain_info) = crate::files::load_vec(bytes.clone(), 400, crate::media::RawDecode::default()).unwrap();
        let (for_look, look_info) = crate::files::load_vec_for_look(bytes, 400, crate::media::RawDecode::default()).unwrap();
        let (a, b) = (plain_info.camera_rgb.clone().unwrap(), look_info.camera_rgb.clone().unwrap());
        assert_eq!((a.model.as_str(), a.exposure, b.exposure), ("X-T4", 1.0, 1.0));
        assert!(a.hue_sat.is_some() && !a.deferred && b.deferred, "the bundled X-T4 profile's table");
        assert_eq!(a.matrix, b.matrix);
        let req = lightcraft_pipeline::RenderRequest::fit(400, 400);
        let mut s = lightcraft_develop::DevelopSettings::default();
        let one = lightcraft_pipeline::render(&plain, &plain_info, &s, &req).image;
        let two = lightcraft_pipeline::render(&for_look, &look_info, &s, &req).image;
        let diff: f64 = one.data.iter().flatten().zip(two.data.iter().flatten()).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>()
            / (one.data.len() * 4) as f64;
        assert!(diff < 0.5, "starting look from the two decodes: mean difference {diff} levels");
        s.profile.id = "look:x-t4/velvia".into();
        let velvia = lightcraft_pipeline::render(&for_look, &look_info, &s, &req).image;
        assert_ne!(velvia.data, two.data, "the look renders");
    }

    /// `develop.profile` sets a look on a raw of its camera and refuses it for any other photo.
    #[test]
    fn a_look_is_set_only_on_a_raw_of_its_camera() {
        use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
        let mut s = crate::Session::new();
        for (id, file, format, kind, camera) in [
            (1, "a.RAF", "RAF", MediaKind::Raw, "FUJIFILM X-T4"),
            (2, "b.JPG", "JPEG", MediaKind::Image, "FUJIFILM X-T4"),
            (3, "c.RAF", "RAF", MediaKind::Raw, "FUJIFILM X-T3"),
            (4, "d.DNG", "DNG", MediaKind::Raw, "FUJIFILM X-T4"),
        ] {
            let mut p = Photo::new(PhotoId(id), Source::File { path: file.into() }, file, format, 6240, 4160, "2026-10-21");
            p.kind = kind;
            p.meta.camera = camera.into();
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let set = |s: &mut crate::Session, id: u64| {
            s.execute("library.select", &serde_json::json!({"ids": [id]})).unwrap();
            s.execute("develop.profile", &serde_json::json!({"id": "look:x-t4/velvia"}))
        };
        assert!(set(&mut s, 1).is_ok());
        assert_eq!(s.develop_of(PhotoId(1)).unwrap().profile.id, "look:x-t4/velvia");
        let e = set(&mut s, 2).unwrap_err().to_string();
        assert!(e.contains("X-T4 raws only") && !e.contains("DNG"), "a JPEG: {e}");
        let e = set(&mut s, 3).unwrap_err().to_string();
        assert!(e.contains("X-T4 raws only") && !e.contains("DNG"), "another camera: {e}");
        let e = set(&mut s, 4).unwrap_err().to_string();
        assert!(e.contains("X-T4 raws only, not DNG files"), "an X-T4 raw converted to DNG: {e}");
        assert_eq!(s.develop_of(PhotoId(4)).unwrap().profile.id, "lc.color");
        assert_eq!(for_photo(s.catalog.photo(PhotoId(1)).unwrap()).len(), 9);
        assert!(for_photo(s.catalog.photo(PhotoId(2)).unwrap()).is_empty());
    }

    /// Paste, Paste from Previous, Sync, presets and Auto Sync carry a look only to the photos that can render it:
    /// another camera's raw or a JPEG keeps its own profile and still takes the other settings.
    #[test]
    fn copied_looks_reach_only_photos_that_render_them() {
        use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
        use serde_json::json;
        let mut s = crate::Session::new();
        for (id, file, format, kind, camera) in [
            (1, "a.RAF", "RAF", MediaKind::Raw, "FUJIFILM X-T4"),
            (2, "b.RAF", "RAF", MediaKind::Raw, "FUJIFILM X-T4"),
            (3, "c.RAF", "RAF", MediaKind::Raw, "FUJIFILM X-T3"),
            (4, "d.JPG", "JPEG", MediaKind::Image, "FUJIFILM X-T4"),
            (5, "e.DNG", "DNG", MediaKind::Raw, "FUJIFILM X-T4"),
        ] {
            let mut p = Photo::new(PhotoId(id), Source::File { path: file.into() }, file, format, 6240, 4160, "2026-10-21");
            p.kind = kind;
            p.meta.camera = camera.into();
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let select = |s: &mut crate::Session, ids: &[u64]| {
            s.execute("library.select", &json!({"ids": ids})).unwrap();
            s.selection.active = Some(PhotoId(ids[0]));
        };
        // the X-T3 raw has a profile of its own; the first X-T4 raw a look and +0.5 EV
        select(&mut s, &[3]);
        s.execute("develop.profile", &json!({"id": "lc.vivid"})).unwrap();
        select(&mut s, &[1]);
        s.execute("develop.profile", &json!({"id": "look:x-t4/velvia"})).unwrap();
        s.execute("develop.set", &json!({"values": {"light.exposure": 0.5}})).unwrap();
        let jpeg_profile = s.develop_of(PhotoId(4)).unwrap().profile.id.clone();
        let dng_profile = s.develop_of(PhotoId(5)).unwrap().profile.id.clone();
        let check = |s: &crate::Session, path: &str, ev: f64| {
            let got = |id| {
                let d = s.develop_of(PhotoId(id)).unwrap();
                (d.profile.id.clone(), d.light.exposure)
            };
            assert_eq!(got(2), ("look:x-t4/velvia".to_string(), ev), "{path}: an X-T4 raw takes the look");
            assert_eq!(got(3), ("lc.vivid".to_string(), ev), "{path}: another camera's raw keeps its profile");
            assert_eq!(got(4), (jpeg_profile.clone(), ev), "{path}: a JPEG keeps its profile");
            assert_eq!(got(5), (dng_profile.clone(), ev), "{path}: a DNG keeps its profile");
        };

        s.execute("develop.copy", &json!({})).unwrap();
        s.execute("develop.paste", &json!({"ids": [2, 3, 4, 5]})).unwrap();
        check(&s, "paste", 0.5);
        s.execute("edit.undo", &json!({})).unwrap();

        select(&mut s, &[2, 3, 4, 5]);
        assert_eq!(s.execute("develop.pastePrevious", &json!({"ids": [2, 3, 4, 5]})).unwrap()["from"], 1);
        check(&s, "paste from previous", 0.5);
        s.execute("edit.undo", &json!({})).unwrap();

        select(&mut s, &[1, 2, 3, 4, 5]);
        s.execute("develop.sync", &json!({})).unwrap();
        check(&s, "sync", 0.5);
        s.execute("edit.undo", &json!({})).unwrap();

        select(&mut s, &[1]);
        let preset = s.execute("preset.create", &json!({"name": "Velvia", "groups": ["profile", "light"]})).unwrap()["id"].clone();
        select(&mut s, &[2, 3, 4, 5]);
        s.execute("preset.apply", &json!({"id": preset, "amount": 100})).unwrap();
        check(&s, "preset", 0.5);
        s.execute("edit.undo", &json!({})).unwrap();

        // Auto Sync carries only the change, the look, and leaves the photos it doesn't reach without a history step
        select(&mut s, &[1]);
        s.execute("develop.profile", &json!({"id": "lc.color"})).unwrap();
        select(&mut s, &[1, 2, 3, 4, 5]);
        let steps = |s: &crate::Session, id| s.catalog.photo(PhotoId(id)).unwrap().history.len();
        let before = (steps(&s, 3), steps(&s, 4));
        s.execute("develop.autoSync", &json!({"on": true})).unwrap();
        s.execute("develop.profile", &json!({"id": "look:x-t4/velvia"})).unwrap();
        check(&s, "auto sync", 0.0);
        assert_eq!((steps(&s, 3), steps(&s, 4)), before, "no step where nothing changed");
    }

    /// An interaction previews its edits without a history step, and still never stores a look the photo can't render:
    /// another camera's raw keeps its profile while the drag lasts and once it is committed.
    #[test]
    fn an_interaction_keeps_a_look_off_a_photo_that_cant_render_it() {
        use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
        use serde_json::json;
        let mut s = crate::Session::new();
        let mut p = Photo::new(PhotoId(1), Source::File { path: "c.RAF".into() }, "c.RAF", "RAF", 6240, 4160, "2026-10-21");
        p.kind = MediaKind::Raw;
        p.meta.camera = "FUJIFILM X-T3".into();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.execute("library.select", &json!({"ids": [1]})).unwrap();
        s.execute("develop.profile", &json!({"id": "lc.vivid"})).unwrap();
        let got = |s: &crate::Session| {
            let d = s.develop_of(PhotoId(1)).unwrap();
            (d.profile.id.clone(), d.light.exposure)
        };
        s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
        s.execute("develop.merge", &json!({"settings": {"profile": {"id": "look:x-t4/velvia"}, "light": {"exposure": 0.5}}})).unwrap();
        assert_eq!(got(&s), ("lc.vivid".to_string(), 0.5), "while the drag lasts");
        s.execute("develop.endInteraction", &json!({})).unwrap();
        assert_eq!(got(&s), ("lc.vivid".to_string(), 0.5), "once it is committed");
    }

    /// `profiles.menu` lists a look, in favourites, recent and its group, only while the active photo renders it.
    #[test]
    fn the_profile_menu_lists_looks_only_for_photos_that_render_them() {
        use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
        use serde_json::{Value, json};
        let mut s = crate::Session::new();
        for (id, file, format, camera) in
            [(1, "a.RAF", "RAF", "FUJIFILM X-T4"), (2, "b.RAF", "RAF", "FUJIFILM X-T3"), (3, "c.DNG", "DNG", "FUJIFILM X-T4")]
        {
            let mut p = Photo::new(PhotoId(id), Source::File { path: file.into() }, file, format, 6240, 4160, "2026-10-21");
            p.kind = MediaKind::Raw;
            p.meta.camera = camera.into();
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let velvia = find("look:x-t4/velvia").unwrap();
        s.execute("library.select", &json!({"ids": [1]})).unwrap();
        s.execute("develop.profile", &json!({"id": velvia.id})).unwrap();
        s.execute("profile.favorite", &json!({"id": velvia.id, "favorite": true})).unwrap();
        let has = |v: &Value| v.as_array().unwrap().iter().any(|p| p["id"] == velvia.id.as_str());
        let looks_group = |m: &Value| m["groups"].as_array().unwrap().iter().find(|g| g["name"] == velvia.group.as_str()).cloned();

        let m = s.execute("profiles.menu", &json!({})).unwrap();
        assert!(has(&m["favorites"]) && has(&m["recent"]), "{m}");
        let group = looks_group(&m).expect("the looks' group for an X-T4 raw");
        assert_eq!(group["profiles"].as_array().unwrap().len(), 9);
        assert!(has(&group["profiles"]));

        for (id, what) in [(2, "another camera's raw"), (3, "an X-T4 raw converted to DNG")] {
            s.execute("library.select", &json!({"ids": [id]})).unwrap();
            let m = s.execute("profiles.menu", &json!({})).unwrap();
            assert!(!has(&m["favorites"]) && !has(&m["recent"]), "{what}: {m}");
            assert!(looks_group(&m).is_none(), "{what}");
        }
    }

    #[test]
    fn the_bundled_x_t5_looks_parse_and_register() {
        let looks = for_camera("FUJIFILM X-T5");
        assert_eq!(looks.len(), 11, "the eleven colour film simulations");
        let mut ids = std::collections::HashSet::new();
        for look in looks {
            assert!(look.id.starts_with("look:x-t5/") && ids.insert(&look.id), "{}", look.id);
            assert_plainly_named(look);
            assert!(lightcraft_pipeline::looks::get(&look.id).is_some(), "{} registered", look.id);
        }
    }

    #[test]
    fn a_reference_bias_matches_the_look_to_the_raw_exposure() {
        // At DR100, X-T5 shots at ISO 125 and 200 are a stop brighter than the looks' ISO 250 reference.
        assert!((exposure("X-T5", Some(-0.72), Some(100)) - 0.5).abs() < 1e-6);
        assert!((exposure("x-t5", Some(-2.72), Some(100)) - 2.0).abs() < 1e-6);
        assert!((exposure("X-T5", Some(-1.72), Some(100)) - 1.0).abs() < 1e-6);

        assert_eq!(exposure("X-T5", None, Some(200)), 2.0);
        assert_eq!(exposure("X-T5", Some(f64::NAN), Some(200)), 2.0);
        assert_eq!(exposure("X-T4", Some(-0.72), Some(200)), 2.0);
        assert_eq!(exposure("X-T4", Some(-0.72), None), 1.0);
    }

    /// Packing gives back every 16-bit number exactly, the extremes and steps that wrap around included.
    #[test]
    fn packed_nodes_round_trip() {
        let (lightness, ab) = (3, 4);
        let codes: Vec<u16> = (0..lightness * ab * ab * 3)
            .map(|i| match i % 7 {
                0 => 0,
                1 => u16::MAX,
                2 => 0x8000,
                _ => (i as u16).wrapping_mul(40_503),
            })
            .collect();
        assert_eq!(packed_codes(&pack_nodes(&codes, lightness, ab).unwrap(), lightness, ab).unwrap(), codes);
        let smooth: Vec<u16> = (0..lightness * ab * ab * 3).map(|i| 30_000 + (i / 3) as u16 * 7 + (i % 3) as u16).collect();
        assert_eq!(packed_codes(&pack_nodes(&smooth, lightness, ab).unwrap(), lightness, ab).unwrap(), smooth);
    }

    /// A look reads the same from its bundled packed nodes as from the same numbers packed again by another zlib
    /// encoder ([`pack_nodes`], miniz), whose stream differs: the loader depends on the numbers, not on how they were
    /// compressed.
    #[test]
    fn a_look_reads_the_same_from_either_encoding() {
        let (_, json) = BUNDLED[0];
        let f: LookFile = serde_json::from_str(json).unwrap();
        let (lightness, ab) = (f.input.lightness.2, f.input.ab.2);
        for e in &f.looks {
            let codes = packed_codes(&e.packed, lightness, ab).unwrap();
            let again = pack_nodes(&codes, lightness, ab).unwrap();
            assert_ne!(again, e.packed, "{}: another stream", e.id);
            assert_eq!(packed_codes(&again, lightness, ab).unwrap(), codes, "{}", e.id);
            let repacked = json.replacen(&format!("\"packed\": \"{}\"", e.packed), &format!("\"packed\": \"{again}\""), 1);
            assert_ne!(repacked, json);
            let (a, b) = (parse(json, "bundled").unwrap(), parse(&repacked, "repacked").unwrap());
            let id = profile_id(&f.model, &e.id);
            let (a, b) = (a.iter().find(|l| l.id == id).unwrap(), b.iter().find(|l| l.id == id).unwrap());
            for c in [[0.02, 0.03, 0.01], [0.18, 0.18, 0.18], [0.6, 0.3, 0.1], [0.1, 0.4, 0.7], [1.0, 1.0, 1.0]] {
                assert_eq!(a.apply(c), b.apply(c), "{}: {c:?}", e.id);
            }
        }
    }

    /// A newer or older format or no step is refused, and so are packed nodes that are cut, altered, not base64 or of
    /// another grid, and a look stored in the hexadecimal `nodes` of version 1.
    #[test]
    fn damaged_look_files_are_refused() {
        let (_, json) = BUNDLED[0];
        assert!(parse(json, "test").is_ok());
        assert!(parse("{}", "test").is_err());
        assert!(parse(&json.replacen("\"version\": 2", "\"version\": 3", 1), "test").is_err(), "a newer format");
        assert!(parse(&json.replacen("\"version\": 2", "\"version\": 1", 1), "test").is_err(), "an older format");
        assert_eq!(decode_nodes(&[0, 0xffff, 0x8000], -4.0, 1.0 / 8192.0).unwrap(), vec![[-4.0, 4.0 - 1.0 / 8192.0, 0.0]]);
        assert!(decode_nodes(&[0, 0xffff, 0x8000], 0.0, 0.0).is_err(), "no step");

        let packed_at = json.find("\"packed\": \"").unwrap() + 11;
        let packed_end = packed_at + json[packed_at..].find('"').unwrap();
        let packed = &json[packed_at..packed_end];
        let with = |p: &str| format!("{}{p}{}", &json[..packed_at], &json[packed_end..]);
        assert!(parse(&with(packed), "test").is_ok());
        assert!(parse(&with(&packed[..packed.len() - 4]), "test").is_err(), "packed nodes cut short");
        let middle = packed.len() / 2;
        let flipped = if &packed[middle..=middle] == "A" { "B" } else { "A" };
        assert!(parse(&with(&format!("{}{flipped}{}", &packed[..middle], &packed[middle + 1..])), "test").is_err(), "packed nodes altered");
        assert!(parse(&with(&format!("{}!{}", &packed[..middle], &packed[middle + 1..])), "test").is_err(), "not base64");
        assert!(parse(&with(""), "test").is_err(), "no packed nodes");
        assert!(packed_codes(&pack_nodes(&[7; 2 * 2 * 2 * 3], 2, 2).unwrap(), 3, 2).is_err(), "another grid");
        assert!(packed_codes("", 0, 0).is_err(), "no nodes");
        // version 1's hexadecimal nodes, the same numbers as the packed ones, are no longer read
        let f: LookFile = serde_json::from_str(json).unwrap();
        let hex: String = packed_codes(packed, f.input.lightness.2, f.input.ab.2).unwrap().iter().map(|c| format!("{c:04x}")).collect();
        let as_hex = with("").replacen("\"packed\": \"\"", &format!("\"nodes\": \"{hex}\""), 1);
        assert_ne!(as_hex, json);
        assert!(parse(&as_hex, "test").is_err(), "hexadecimal nodes");
    }
}
