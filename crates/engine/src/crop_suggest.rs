//! Crop suggestions from a small uncropped preview. Suggestions are in the straightened
//! frame used by crop.set. The outlines go back onto the preview, including its flips.
use std::sync::Arc;

use lightcraft_catalog::{Photo, PhotoId};
use lightcraft_geom::{Affine, CropGeometry, Point, Rect, crop_fit_angle};
use lightcraft_meta::RegionKind;
use lightcraft_pipeline::geometry::Frame;
use lightcraft_raster::Rgba8;

use crate::{
    Session,
    media::{RenderJob, SourceLevel, SourceRef},
};

const PREVIEW: usize = 320;
/// By default a suggestion keeps at least 55% of the entire picture.
pub const DEFAULT_MAX_TRIM: f64 = 0.45;

pub struct Job {
    render: RenderJob,
    photo: Arc<Photo>,
    target: Target,
    aspect: f64,
    keep: f64,
}

pub struct Suggestions {
    pub preview: Rgba8,
    pub choices: Vec<Choice>,
    pub faces: usize,
    /// Why there are no safe choices.
    pub reason: Option<&'static str>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Choice {
    pub rect: [f64; 4],
    pub kept: f64,
    #[serde(rename = "suggestionFor")]
    target: Target,
    #[serde(skip)]
    pub outline: [[f32; 2]; 4],
}

/// The render key covers the source and edits. The recorded face boxes also
/// constrain the choice, even though changing them doesn't change the pixels.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Target {
    photo: u64,
    edit: String,
}

/// Current inputs to a suggestion, including corrections that can arrive
/// without replacing the photo in the catalog.
pub fn target(s: &Session, photo: &Photo) -> Target {
    let mut key = lightcraft_preview::Hasher128::new();
    key.u64(s.crop_session).u64(s.library_generation()).str(&s.view_keys(photo, true).0.to_string());
    key.u64(photo.width.into()).u64(photo.height.into());
    for face in photo.meta.regions.iter().filter(|r| r.kind == RegionKind::Face) {
        let r = face.rect;
        key.u64(r.x0.to_bits()).u64(r.y0.to_bits()).u64(r.x1.to_bits()).u64(r.y1.to_bits());
    }
    Target { photo: photo.id.0, edit: key.finish().to_string() }
}

/// Automatic lateral CA is estimated from decoded pixels, even if it is
/// the only warp. Keep that input for the candidate checks and decode once.
struct AutoCa {
    pixels: Option<Arc<lightcraft_raster::Rgb32f>>,
    smallest_edge: usize,
    info: lightcraft_pipeline::SourceInfo,
}

impl AutoCa {
    fn enabled(render: &RenderJob) -> bool {
        render.settings.optics.remove_ca && render.settings.section_enabled("optics")
    }

    fn needs_ai(render: &RenderJob) -> bool {
        render.settings.denoise_amount() > 0.0 || render.settings.ai_defringe_amount() > 0.0
    }

    fn prepare(render: &mut RenderJob, photo: &Photo) -> Result<Option<Self>, String> {
        if !Self::enabled(render) {
            return Ok(None);
        }
        let source = render.source.load_source()?;
        if source.from_proxy || source.reduced {
            return Err("Crop suggestions with automatic chromatic aberration correction need the original photo".into());
        }
        // Even a small export can measure CA independently on the thumbnail
        // level. Only measure once if every level uses the same native pixels
        // and no export-only AI step could change the edges.
        let native = (photo.width as usize, photo.height as usize);
        let loaded = (source.image.width, source.image.height);
        let smallest_edge = SourceLevel::Thumb.max_edge().min(loaded.0.max(loaded.1));
        let exact = loaded == native && native.0.max(native.1) <= smallest_edge && !Self::needs_ai(render);
        let pixels = exact.then(|| source.image.clone());
        let info = source.info_or(render.info.clone());
        render.source = SourceRef::Loaded(Box::new(source));
        Ok(Some(Self { pixels, info, smallest_edge }))
    }

    fn trial_frame(&self, native: &Frame, trial: &lightcraft_develop::DevelopSettings) -> Frame {
        if let Some(pixels) = &self.pixels {
            return lightcraft_pipeline::frame_for(pixels, &self.info, trial, true);
        }
        let mut frame = Frame::with_lens(native.src_w, native.src_h, trial, true, self.info.lens.as_ref());
        frame.constrain_for_unmeasured_ca(trial.geometry.constrain_crop, self.smallest_edge);
        frame
    }
}

impl Job {
    pub fn prepare(s: &mut Session, id: PhotoId, aspect: Option<f64>, max_trim: f64) -> Result<Self, String> {
        if !(0.0..=0.8).contains(&max_trim) {
            return Err("maxTrim must be a fraction from 0 to 0.8".into());
        }
        let photo = s.catalog.photo(id).cloned().ok_or("Photo unavailable")?;
        if photo.is_video() {
            return Err("Crop suggestions need a still photo".into());
        }
        // Never check face bounds against identity while the renderer
        // solves a different perspective for each source level.
        if lightcraft_pipeline::upright::needs_resolution(&photo.develop) {
            return Err("Apply Perspective Correction (geometry.upright) to store the transform before requesting crop suggestions".into());
        }
        let (mut w, mut h) = (photo.width.max(1) as f64, photo.height.max(1) as f64);
        if photo.develop.orientation.swaps_axes() {
            std::mem::swap(&mut w, &mut h);
        }
        let aspect = aspect.unwrap_or_else(|| photo.develop.crop.geometry.bounded(w, h).rect_px(w, h).aspect());
        if !(1.0 / lightcraft_geom::MAX_RATIO..=lightcraft_geom::MAX_RATIO).contains(&aspect) {
            return Err("Crop suggestions need an aspect ratio between 1:20 and 20:1".into());
        }
        let mut render = s.render_job(id, PREVIEW, PREVIEW, false, false).ok_or("Cannot prepare the photo preview")?;
        // An embedded reduced DNG image isn't the photo the exporter uses.
        // Decode the original at preview size, including when AI is enabled.
        if AutoCa::enabled(&render) && matches!(&render.source,SourceRef::Loaded(src) | SourceRef::Fit{from:src,..} if src.reduced) {
            render.source = s.media.source_ref_uncached(&photo, render.level);
        }
        Ok(Self { render, target: target(s, &photo), photo, aspect, keep: 1.0 - max_trim })
    }

    pub fn run(mut self) -> Result<Suggestions, String> {
        let photo = self.photo;
        let ca = AutoCa::prepare(&mut self.render, &photo)?;
        let img = self.render.run().rendered?.image;
        let d = &photo.develop;
        let frame = Frame::with_lens(photo.width.max(1) as usize, photo.height.max(1) as usize, d, false, photo.embedded_lens.as_deref());
        let (w, h) = (frame.ow, frame.oh);
        let current = d.crop.geometry.bounded(w, h);
        let angle = current.angle;
        let base = CropGeometry { rect: Rect::UNIT, angle };
        let straight = base.output_to_source(w, h, 1.0, 1.0).inverse().ok_or("Invalid photo dimensions")? * frame.out_to_oriented(1, 1);
        let preview = straight.inverse().ok_or("Invalid crop transform")?;
        let faces = face_bounds(&photo, &frame, straight)?;
        let detail = Detail::measure(&img, straight);
        let mut choices = Vec::new();
        let best = crop_fit_angle(w, h, angle, Some(self.aspect));
        let reason = if best.rect.area() + 1e-9 < self.keep {
            Some("This aspect ratio would remove too much of the photo.")
        } else if detail.cells.is_empty() && faces.is_none() {
            Some("No detail or face regions to frame.")
        } else {
            let candidates = detail.rank(best, (w, h), self.keep, faces);
            let mut corrected = (frame.warp.is_some() || ca.is_some()).then(|| (**d).clone());
            for rect in candidates {
                if similar(rect, current.rect) || choices.iter().any(|c: &Choice| similar(rect, as_rect(c.rect))) {
                    continue;
                }
                // A lens correction or constrained perspective can shrink a crop again
                // during export. Only offer a rectangle the renderer can actually keep.
                if let Some(trial) = corrected.as_mut() {
                    trial.crop.geometry.rect = rect;
                    let actual = match &ca {
                        Some(input) => input.trial_frame(&frame, trial),
                        None => Frame::with_lens(frame.src_w, frame.src_h, trial, true, photo.embedded_lens.as_deref()),
                    }
                    .crop
                    .rect;
                    if (actual.area() - rect.area()).abs() > 1e-8 {
                        continue;
                    }
                }
                let outline = rect.corners().map(|p| {
                    let p = preview.apply(p);
                    [p.x as f32, p.y as f32]
                });
                choices.push(Choice { rect: [rect.x0, rect.y0, rect.x1, rect.y1], kept: rect.area(), target: self.target.clone(), outline });
                if choices.len() == 3 {
                    break;
                }
            }
            choices.is_empty().then_some("No other crop keeps the subject and enough of the photo.")
        };
        let faces = photo.meta.regions.iter().filter(|r| r.kind == RegionKind::Face).count();
        Ok(Suggestions { preview: img, choices, faces, reason })
    }
}

fn as_rect([x0, y0, x1, y1]: [f64; 4]) -> Rect {
    Rect::new(x0, y0, x1, y1)
}

fn similar(a: Rect, b: Rect) -> bool {
    let both = a.intersect(&b).area();
    both > 0.89 * (a.area() + b.area() - both)
}

/// Honor existing face regions, including those recorded by faces.detect. Map
/// the perimeter through any lens and perspective correction as well as rotation.
fn face_bounds(photo: &Photo, frame: &Frame, straight: Affine) -> Result<Option<Rect>, String> {
    let map = frame.for_mask(true).mask_to_out(1, 1);
    let mut bounds: Option<Rect> = None;
    for face in photo.meta.regions.iter().filter(|r| r.kind == RegionKind::Face) {
        let corners = frame.orient.map_norm_rect(face.rect).corners();
        for (i, p) in corners.iter().enumerate() {
            for j in 0..8 {
                let v = p.lerp(corners[(i + 1) % 4], f64::from(j) / 8.0);
                let out = map(v).ok_or("Cannot map the face regions to this view")?;
                let q = straight.apply(out);
                let r = Rect::new(q.x, q.y, q.x, q.y);
                bounds = Some(bounds.map_or(r, |b| b.union(&r)));
            }
        }
    }
    Ok(bounds)
}

#[derive(Default)]
struct Detail {
    cells: Vec<(Point, f64)>,
    compact: Option<Rect>,
}

impl Detail {
    /// Accumulate local RGB contrast in small tiles. Broad low-contrast areas
    /// should not pull the subject away from the busiest part of the picture.
    fn measure(img: &Rgba8, straight: Affine) -> Self {
        const GRID: usize = 32;
        let (w, h) = (img.width, img.height);
        let mut tiles = vec![(0.0, 0.0, 0.0); GRID * GRID];
        let mut bounds: Option<Rect> = None;
        for y in 1..h {
            for x in 1..w {
                let p = img.get(x, y);
                let left = img.get(x - 1, y);
                let up = img.get(x, y - 1);
                if p[3] == 0 || up[3] == 0 || left[3] == 0 {
                    continue;
                }
                let contrast: u32 = (0..3).map(|k| u32::from(p[k].abs_diff(left[k])) + u32::from(p[k].abs_diff(up[k]))).sum();
                if contrast <= 24 {
                    continue;
                }
                let weight = f64::from(contrast - 24);
                let q = straight.apply(Point::new(x as f64 / w as f64, y as f64 / h as f64));
                let tile = &mut tiles[(y * GRID / h) * GRID + x * GRID / w];
                tile.0 += q.x * weight;
                tile.1 += q.y * weight;
                tile.2 += weight;
                let b = Rect::new(q.x, q.y, q.x, q.y);
                bounds = Some(bounds.map_or(b, |r| r.union(&b)));
            }
        }
        let cells = tiles.into_iter().filter(|v| v.2 > 0.0).map(|(x, y, m)| (Point::new(x / m, y / m), m)).collect();
        Self { cells, compact: bounds.filter(|r| r.width() <= 0.5 && r.height() <= 0.5) }
    }

    /// Sample several sizes and positions. Protect faces and a localized detail
    /// patch, prefer retaining detail, then bring the subject close to a third.
    fn rank(&self, best: CropGeometry, (w, h): (f64, f64), keep: f64, faces: Option<Rect>) -> Vec<Rect> {
        let mass = self.cells.iter().map(|(_, m)| *m).sum::<f64>().max(1.0);
        let subject = faces.map(|r| r.center()).unwrap_or_else(|| {
            let x = self.cells.iter().map(|(p, m)| p.x * m).sum::<f64>() / mass;
            let y = self.cells.iter().map(|(p, m)| p.y * m).sum::<f64>() / mass;
            Point::new(x, y)
        });
        let required = [faces, self.compact].into_iter().flatten().reduce(|a, b| a.union(&b));
        let mut ranked = Vec::new();
        let min = (keep / best.rect.area()).sqrt().min(1.0);
        for size in 0..=6 {
            let scale = min + (1.0 - min) * f64::from(size) / 6.0;
            let (cw, ch) = (best.rect.width() * scale, best.rect.height() * scale);
            let xs = origins(cw, required.map(|r| (r.x0, r.x1)));
            let ys = origins(ch, required.map(|r| (r.y0, r.y1)));
            for left in xs {
                for &top in &ys {
                    let r = Rect::new(left, top, left + cw, top + ch);
                    if required.is_some_and(|b| r.x0 > b.x0 || r.y0 > b.y0 || r.x1 < b.x1 || r.y1 < b.y1)
                        || !(CropGeometry { rect: r, ..best }).is_within_image(w, h)
                    {
                        continue;
                    }
                    let lost = self.cells.iter().filter(|(p, _)| !r.contains(*p)).map(|(_, m)| *m).sum::<f64>() / mass;
                    let third = |t: f64| ((t - 0.5).abs() - 1.0 / 6.0).abs();
                    let distance = third((subject.x - left) / cw) + third((subject.y - top) / ch);
                    ranked.push((lost * 3.0 + distance + 0.12 * r.area(), r));
                }
            }
        }
        ranked.sort_by(|a, b| a.0.total_cmp(&b.0));
        ranked.into_iter().map(|(_, r)| r).collect()
    }
}

/// Keep the usual grid (including the centred crop when straightening). The
/// interval that covers the subject can lie entirely between two samples.
fn origins(size: f64, subject: Option<(f64, f64)>) -> Vec<f64> {
    let room = 1.0 - size;
    if room <= 0.0 {
        return vec![0.0];
    }
    let mut positions = Vec::with_capacity(16);
    positions.extend((0..=12).map(|i| room * f64::from(i) / 12.0));
    if let Some((start, end)) = subject {
        let lo = (end - size).max(0.0);
        let hi = start.min(room);
        // Straightening may leave just one end of the interval inside the photo.
        positions.extend([lo, lo.midpoint(hi), hi]);
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn suggestions_fit_a_tight_subject_between_the_regular_samples() {
        let landscape = Rect::new(0.12, 0.22, 0.78, 0.58);
        let portrait = Rect::new(0.22, 0.12, 0.58, 0.78);
        for (w, h, angle, keep, required) in [
            (300.0, 200.0, 0.0, 0.55, landscape),
            (200.0, 300.0, 0.0, 0.55, portrait),
            // Centring the crop on this subject would spill outside the straightened photo.
            (300.0, 200.0, -38.0, 0.2, Rect::new(0.24, 0.18, 0.59, 0.72)),
        ] {
            let best = crop_fit_angle(w, h, angle, Some(1.0));
            let choices = Detail::default().rank(best, (w, h), keep, Some(required));
            assert!(!choices.is_empty());
            for rect in choices {
                assert_eq!(rect.intersect(&required), required);
                assert!((CropGeometry { rect, angle }).is_within_image(w, h));
            }
        }
        // A face and a separate patch of detail can constrain opposite edges.
        let best = crop_fit_angle(300.0, 200.0, 0.0, Some(1.0));
        let face = Rect::new(0.12, 0.22, 0.24, 0.38);
        let mut detail = Detail { compact: Some(Rect::new(0.68, 0.44, 0.78, 0.58)), ..Default::default() };
        let choices = detail.rank(best, (300.0, 200.0), 0.55, Some(face));
        assert!(!choices.is_empty());
        assert!(choices.iter().all(|r| r.intersect(&landscape) == landscape));
        detail.compact = Some(Rect::new(0.68, 0.44, 0.84, 0.58));
        assert!(detail.rank(best, (300.0, 200.0), 0.55, Some(face)).is_empty());
    }

    #[test]
    fn crop_suggestions_keep_an_off_centre_patch_at_the_requested_ratio() {
        // Original synthetic pattern with detail confined to a single object.
        let img = Rgba8::from_fn(160, 120, |x, y| {
            if (117..138).contains(&x) && (25..48).contains(&y) && (x + y) % 2 == 0 { [255, 170, 30, 255] } else { [24, 24, 24, 255] }
        });
        let detail = Detail::measure(&img, Affine::IDENTITY);
        let best = crop_fit_angle(160.0, 120.0, 0.0, Some(1.0));
        let choices = detail.rank(best, (160.0, 120.0), 0.55, None);
        assert!(!choices.is_empty());
        for rect in choices {
            let px = rect.scale(160.0, 120.0);
            assert!(px.contains(Point::new(117.0, 25.0)) && px.contains(Point::new(137.0, 47.0)));
            assert!((px.aspect() - 1.0).abs() < 1e-8);
            assert!(rect.area() >= 0.55 - 1e-8 && rect.intersect(&Rect::UNIT) == rect);
        }
    }

    #[test]
    fn a_restarted_backend_cannot_reuse_a_choice_with_the_same_library_counter() {
        let mut first = Session::with_demo();
        let mut second = Session::with_demo();
        // A fresh process can open the same photo and edit at the same counter.
        second.library_generation = first.library_generation();
        let request = json!({"aspect":[1,1],"maxTrim":0.65});
        let choice = first.execute("crop.suggest", &request).unwrap()["suggestions"][0].clone();
        let id = second.active().unwrap();
        let before = second.develop_of(id).unwrap();
        assert!(second.execute("crop.applySuggestion", &choice).is_err());
        assert_eq!(second.develop_of(id).unwrap(), before);
        let current = second.execute("crop.suggest", &request).unwrap()["suggestions"][0].clone();
        assert_eq!(current["rect"], choice["rect"]);
        second.execute("crop.applySuggestion", &current).unwrap();
        assert_ne!(second.develop_of(id).unwrap().crop, before.crop);
    }

    #[test]
    fn automatic_perspective_needs_a_stored_transform_before_suggesting_a_crop() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let mut settings = (*s.develop_of(id).unwrap()).clone();
        settings.geometry.upright = lightcraft_develop::Upright::Auto;
        settings.geometry.upright_transform = None;
        settings.geometry.constrain_crop = true;
        let install = |s: &mut Session, d| {
            s.catalog
                .apply(lightcraft_catalog::Op::SetDevelop { id, settings: Arc::new(d), label: "Imported settings".into(), edited: None })
                .unwrap();
        };
        install(&mut s, settings.clone());
        let request = json!({"aspect":[1,1],"maxTrim":0.65});
        let refusal = s.execute("crop.suggest", &request).unwrap_err();
        assert!(refusal.to_string().contains("geometry.upright"));
        assert_eq!(*s.develop_of(id).unwrap(), settings);
        let mut disabled = settings.clone();
        disabled.set_section_enabled("geometry", false);
        install(&mut s, disabled);
        assert!(s.execute("crop.suggest", &request).is_ok());
        install(&mut s, settings);
        s.execute("geometry.upright", &json!({"mode":"auto"})).unwrap();
        assert!(s.execute("crop.suggest", &request).is_ok());
    }

    #[test]
    fn a_suggestion_must_still_belong_to_the_active_photo_and_its_edit() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let other = s.catalog.photos().find(|p| p.id != id).unwrap().id;
        let suggest = |s: &mut Session| {
            let result = s.execute("crop.suggest", &json!({"aspect":[1,1],"maxTrim":0.65})).unwrap();
            result["suggestions"].as_array().unwrap().first().expect("a choice").clone()
        };
        let choice = suggest(&mut s);
        s.execute("library.select", &json!({"ids":[other.0]})).unwrap();
        let other_edit = s.develop_of(other).unwrap();
        let before = s.undo.len();
        assert!(s.execute("crop.set", &choice).is_err());
        assert_eq!(s.develop_of(other).unwrap(), other_edit);
        assert_eq!(s.undo.len(), before);
        s.execute("library.select", &json!({"ids":[id.0]})).unwrap();
        s.execute("photo.rotateRight", &json!({})).unwrap();
        let rotated = s.develop_of(id).unwrap();
        let before = s.undo.len();
        assert!(s.execute("crop.set", &choice).is_err());
        assert_eq!(s.develop_of(id).unwrap(), rotated);
        assert_eq!(s.undo.len(), before);
        let current = suggest(&mut s);
        s.execute("crop.set", &current).unwrap();
        assert_ne!(s.develop_of(id).unwrap().crop.geometry.rect, rotated.crop.geometry.rect);
    }

    #[test]
    fn a_suggestion_must_not_auto_sync_to_unchecked_photos() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let other = s.catalog.photos().find(|p| p.id != id).unwrap().id;
        s.execute("library.select", &json!({"ids":[id.0,other.0],"active":id.0})).unwrap();
        s.auto_sync = true;
        let result = s.execute("crop.suggest", &json!({"aspect":[1,1],"maxTrim":0.65})).unwrap();
        let choice = result["suggestions"].as_array().unwrap().first().expect("a choice");
        let before = [id, other].map(|p| s.develop_of(p).unwrap());
        let undo = s.undo.len();
        let apply = result["applyCommand"].as_str().expect("a guarded apply command");
        assert!(s.execute(apply, choice).is_err());
        assert!(s.execute("crop.set", choice).is_err());
        assert_eq!([id, other].map(|p| s.develop_of(p).unwrap()), before);
        assert_eq!(s.undo.len(), undo);
        s.auto_sync = false;
        assert!(s.execute(apply, &json!({"rect": choice["rect"]})).is_err());
        s.execute("library.select", &json!({"ids":[other.0]})).unwrap();
        assert!(s.execute(apply, choice).is_err());
        s.execute("library.select", &json!({"ids":[id.0]})).unwrap();
        s.execute(apply, choice).unwrap();
        assert_ne!(s.develop_of(id).unwrap().crop, before[0].crop);
        assert_eq!(s.develop_of(other).unwrap(), before[1]);
    }

    #[test]
    fn automatic_ca_reloads_a_reduced_thumbnail_when_ai_is_enabled() {
        use crate::media::DecodedSource;
        use lightcraft_raster::Rgb32f;
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let mut settings = (*s.develop_of(id).unwrap()).clone();
        settings.optics.remove_ca = true;
        settings.optics.ai_defringe = 60.0;
        s.catalog.apply(lightcraft_catalog::Op::SetDevelop { id, settings: Arc::new(settings), label: "Correct".into(), edited: None }).unwrap();
        let mut small = DecodedSource::new(Arc::new(Rgb32f::from_fn(160, 120, |_, _| [0.2; 3])), None);
        small.reduced = true;
        s.media.insert_source(id, SourceLevel::Thumb, small);
        let result = Job::prepare(&mut s, id, None, DEFAULT_MAX_TRIM).unwrap().run().unwrap();
        assert!(result.preview.width > 160);
    }

    #[test]
    fn automatic_ca_protects_faces_when_a_small_export_measures_a_stronger_correction() {
        use lightcraft_catalog::{Op, Source};
        use lightcraft_raster::Rgb32f;
        // Two synthetic source levels. The native image has coincident
        // edges, but the thumbnail has the red plane shifted outwards.
        let pixels = |w: usize, h: usize, scale: f64| {
            Arc::new(Rgb32f::from_fn(w, h, |x, y| {
                let grid = |z: f64| {
                    let u = (x as f64 - (w as f64 - 1.0) * 0.5) * 0.095 / z;
                    let v = (y as f64 - (h as f64 - 1.0) * 0.5) * 0.12 / z;
                    (0.5 + 0.4 * (8.0 * u.cos() * v.cos()).tanh()) as f32
                };
                [grid(scale), grid(1.0), grid(1.0)]
            }))
        };
        let small = pixels(512, 340, 1.008);
        let large = pixels(1024, 680, 1.0);
        let mut s = Session::new();
        let id = PhotoId(1);
        let mut p = Photo::new(id, Source::File { path: "grid.jpg".into() }, "grid.jpg", "JPEG", 1024, 680, "2026-01-01T00:00:00");
        let face = Rect::new(0.42, 0.0, 0.58, 1.0);
        p.meta.regions.push(lightcraft_meta::Region { rect: face, kind: RegionKind::Face, name: None, description: None, rejected: Vec::new() });
        Arc::make_mut(&mut p.develop).optics.remove_ca = true;
        let mut trial = (*p.develop).clone();
        trial.crop.geometry = crop_fit_angle(1024.0, 680.0, 0.0, Some(1.0));
        let crop = |pixels| lightcraft_pipeline::frame_for(pixels, &Default::default(), &trial, true).crop.rect;
        assert_eq!(crop(&large).intersect(&face), face);
        assert_ne!(crop(&small).intersect(&face), face);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.media.insert(id, SourceLevel::Thumb, small);
        s.media.insert(id, SourceLevel::Full, large);
        let result = Job::prepare(&mut s, id, Some(1.0), DEFAULT_MAX_TRIM).unwrap().run().unwrap();
        assert!(result.choices.is_empty(), "a full-height face would be cut on export");
    }

    #[test]
    fn automatic_ca_suggestions_do_not_require_an_export_model() {
        use crate::media::SourceLevel;
        use lightcraft_catalog::{Op, Source};
        use lightcraft_raster::Rgb32f;

        let mut s = Session::new();
        let id = PhotoId(1);
        let mut p = Photo::new(id, Source::File { path: "detail.jpg".into() }, "detail.jpg", "JPEG", 1600, 1200, "2026-01-01T00:00:00");
        let settings = Arc::make_mut(&mut p.develop);
        settings.optics.remove_ca = true;
        settings.optics.ai_defringe = 60.0;
        let face = Rect::new(0.35, 0.30, 0.50, 0.50);
        p.meta.regions.push(lightcraft_meta::Region { rect: face, kind: RegionKind::Face, name: None, description: None, rejected: Vec::new() });
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.media.insert(id, SourceLevel::Thumb, Arc::new(Rgb32f::from_fn(400, 300, |_, _| [0.2; 3])));
        let suggestions = Job::prepare(&mut s, id, Some(1.0), 0.55).unwrap().run().unwrap();
        assert!(!suggestions.choices.is_empty(), "{:?}", suggestions.reason);
        for choice in suggestions.choices {
            assert_eq!(as_rect(choice.rect).intersect(&face), face);
        }
    }

    #[test]
    fn automatic_ca_suggestions_do_not_limit_the_input_to_export_dimensions() {
        use lightcraft_catalog::{Op, Source};

        let mut s = Session::new();
        let id = PhotoId(1);
        let mut p = Photo::new(id, Source::File { path: "long.tif".into() }, "long.tif", "TIFF", 66000, 4000, "2026-01-01T00:00:00");
        Arc::make_mut(&mut p.develop).optics.remove_ca = true;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        // Preparing a small preview must not request a 66,000-pixel output.
        Job::prepare(&mut s, id, Some(12.0), 0.55).unwrap();
    }

    #[test]
    fn automatic_ca_must_not_shrink_a_suggestion_past_a_face() {
        use crate::media::SourceLevel;
        use lightcraft_catalog::{Op, Source};
        use lightcraft_raster::Rgb32f;

        // Original synthetic pattern. A slightly enlarged red plane puts its
        // edges farther from the centre than the matching green and blue ones.
        let image = Arc::new(Rgb32f::from_fn(600, 400, |x, y| {
            let grid = |scale: f64| {
                let u = (x as f64 - 299.5) * 0.095 / scale;
                let v = (y as f64 - 199.5) * 0.12 / scale;
                (0.5 + 0.4 * (8.0 * u.cos() * v.cos()).tanh()) as f32
            };
            [grid(1.004), grid(1.0), grid(1.0)]
        }));
        let mut s = Session::new();
        let id = PhotoId(1);
        let mut p = Photo::new(id, Source::File { path: "grid.jpg".into() }, "grid.jpg", "JPEG", 600, 400, "2026-01-01T00:00:00");
        let face = Rect::new(0.42, 0.0, 0.58, 1.0);
        p.meta.regions.push(lightcraft_meta::Region { rect: face, kind: RegionKind::Face, name: None, description: None, rejected: Vec::new() });
        Arc::make_mut(&mut p.develop).optics.remove_ca = false;
        let mut corrected = (*p.develop).clone();
        corrected.optics.remove_ca = true;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.media.insert(id, SourceLevel::Thumb, image.clone());
        let suggest = |s: &mut Session| Job::prepare(s, id, Some(1.0), 0.45).unwrap().run().unwrap().choices;
        let plain = suggest(&mut s);
        let mut trial = corrected.clone();
        trial.crop.geometry.rect = as_rect(plain.first().expect("a full-height crop fits without correction").rect);
        let rendered = lightcraft_pipeline::frame_for(&image, &Default::default(), &trial, true);
        assert_ne!(rendered.crop.rect.intersect(&face), face, "automatic CA would cut into the recorded face");
        s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(corrected.clone()), label: "Correct".into(), edited: None }).unwrap();
        assert!(suggest(&mut s).is_empty(), "every safe square would have to be full height");
        // AI Defringe can change the edges used to estimate CA. Even when
        // only a preview is available, a full-height face cannot be clipped.
        corrected.optics.ai_defringe = 60.0;
        s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(corrected), label: "Defringe".into(), edited: None }).unwrap();
        assert!(suggest(&mut s).is_empty(), "unknown CA cannot be treated as no correction");
    }

    #[test]
    fn a_wide_crop_must_keep_faces_after_the_exports_full_size_ca_estimate() {
        use crate::media::SourceLevel;
        use lightcraft_catalog::{Op, Source};
        use lightcraft_raster::{Rgb32f, resample};

        // Original panorama with a magnified red channel. At thumbnail size
        // the short edge is too small to measure the shift.
        let full = Arc::new(Rgb32f::from_fn(1920, 96, |x, y| {
            let grid = |scale: f64| {
                let u = (x as f64 - 959.5) * 0.095 / scale;
                let v = (y as f64 - 47.5) * 0.12 / scale;
                (0.5 + 0.4 * (8.0 * u.cos() * v.cos()).tanh()) as f32
            };
            [grid(1.002), grid(1.0), grid(1.0)]
        }));
        let thumb = Arc::new(resample::fit(&full, 512, 512, resample::Filter::Lanczos3));
        let mut s = Session::new();
        let id = PhotoId(1);
        let mut p = Photo::new(id, Source::File { path: "wide.jpg".into() }, "wide.jpg", "JPEG", 1920, 96, "2026-01-01T00:00:00");
        let face = Rect::new(0.42, 0.0, 0.58, 1.0);
        p.meta.regions.push(lightcraft_meta::Region { rect: face, kind: RegionKind::Face, name: None, description: None, rejected: Vec::new() });
        Arc::make_mut(&mut p.develop).optics.remove_ca = false;
        let mut corrected = (*p.develop).clone();
        corrected.optics.remove_ca = true;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.media.insert(id, SourceLevel::Full, full.clone());
        s.media.insert(id, SourceLevel::Thumb, thumb.clone());
        let suggest = |s: &mut Session| Job::prepare(s, id, Some(12.0), 0.45).unwrap().run().unwrap().choices;
        let plain = suggest(&mut s);
        let mut trial = corrected.clone();
        trial.crop.geometry.rect = as_rect(plain.first().expect("a full-height crop fits").rect);
        let crop = |pixels| lightcraft_pipeline::frame_for(pixels, &Default::default(), &trial, true).crop.rect;
        assert_eq!(crop(&thumb).intersect(&face), face);
        assert_ne!(crop(&full).intersect(&face), face);
        s.catalog.apply(Op::SetDevelop { id, settings: Arc::new(corrected), label: "Correct".into(), edited: None }).unwrap();
        assert!(suggest(&mut s).is_empty(), "the original needs a tighter crop than its thumbnail");
    }

    #[test]
    fn crop_suggestions_protect_recorded_faces_after_rotation_and_never_change_edits() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let face = Rect::new(0.73, 0.20, 0.84, 0.43);
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.regions = vec![lightcraft_meta::Region { rect: face, kind: RegionKind::Face, name: None, description: None, rejected: Vec::new() }];
        s.commit("setup", lightcraft_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        s.execute("photo.rotateRight", &json!({})).unwrap();
        let d = s.develop_of(id).unwrap();
        let saved = s.undo.len();
        let result = s.execute("crop.suggest", &json!({"aspect":[1.0,1.0], "maxTrim":0.65})).unwrap();
        let choices = result["suggestions"].as_array().unwrap();
        assert!(!choices.is_empty(), "{result}");
        let protected = d.orientation.map_norm_rect(face);
        for c in choices {
            let rect = as_rect(serde_json::from_value(c["rect"].clone()).unwrap());
            assert_eq!(rect.intersect(&protected), protected);
            assert!(rect.area() >= 0.35 - 1e-8);
        }
        let no_fit = s.execute("crop.suggest", &json!({"aspect":[8,1],"maxTrim":0.1})).unwrap();
        assert!(no_fit["suggestions"].as_array().unwrap().is_empty() && no_fit["reason"].is_string());
        for p in [json!({"aspect":[0,1]}), json!({"aspect":"round"}), json!({"maxTrim":-0.1})] {
            assert!(s.execute("crop.suggest", &p).is_err());
        }
        assert_eq!(s.develop_of(id).unwrap(), d);
        assert_eq!(s.undo.len(), saved);
    }
}
