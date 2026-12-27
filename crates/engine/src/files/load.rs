use super::colour::bin_factor;
use super::preview::{fit_box, load_embedded_preview_within};
use super::probe::preview_reason;
use super::{Arc, CameraColourModel, DcpProfile, DenoiseSpec, Filter, HIGHLIGHT_CLIP, Orientation, Rgb32f, SourceInfo, fit, xy_to_temp_tint};
use crate::media::RawDecode;
use crate::memory::admission::Ceiling;

/// Decode a file into a linear Rec.2020 image no larger than `max_edge`, oriented.
///
/// Runs on a rayon worker: its many short parallel loops then start on the worker's own queue
/// instead of each one waking the pool from outside and waiting for it (which costs more than the
/// loops themselves when the machine is busy).
pub fn load_bytes(bytes: &[u8], max_edge: usize) -> Result<(Rgb32f, SourceInfo), String> {
    load_bytes_decoded(bytes, max_edge, RawDecode::default())
}

/// [`load_bytes`] developing a raw file with an imported camera profile (`dcp`) in place of its own colour model.
pub fn load_bytes_with(bytes: &[u8], max_edge: usize, dcp: Option<&DcpProfile>) -> Result<(Rgb32f, SourceInfo), String> {
    load_bytes_decoded(bytes, max_edge, RawDecode { dcp, ..RawDecode::default() })
}

/// [`load_bytes`] decoding a raw file as `with` says.
pub fn load_bytes_decoded(bytes: &[u8], max_edge: usize, with: RawDecode<'_>) -> Result<(Rgb32f, SourceInfo), String> {
    rayon::scope(|_| {
        load_bytes_now(std::borrow::Cow::Borrowed(bytes), max_edge, None, false, with, Ceiling::of_process()).map(|(img, _, info, _)| (img, info))
    })
}

/// [`load_bytes`] taking the file's bytes: a raw file's bytes are freed as soon as it is decoded
/// (less memory held while it is developed).
pub fn load_vec(bytes: Vec<u8>, max_edge: usize, with: RawDecode<'_>) -> Result<(Rgb32f, SourceInfo), String> {
    rayon::scope(move |_| {
        load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, None, false, with, Ceiling::of_process()).map(|(img, _, info, _)| (img, info))
    })
}

/// [`load_vec`] for a thumbnail: a DNG that keeps reduced-resolution copies of its raw image (Lightroom's HDR and
/// panorama merges) develops the smallest that covers `max_edge` instead of the whole image. The flag says whether
/// it did: such a picture is not the full image, and an export never renders from it.
pub fn load_vec_reduced(bytes: Vec<u8>, max_edge: usize, with: RawDecode<'_>) -> Result<(Rgb32f, SourceInfo, bool), String> {
    rayon::scope(move |_| {
        load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, None, true, with, Ceiling::of_process())
            .map(|(img, _, info, reduced)| (img, info, reduced))
    })
}

/// [`load_vec`] for a photo whose profile is a measured look (`lightcraft_pipeline::looks`): a camera with looks
/// is developed with its starting colour's matrix alone, and the finishing stage applies the rest. Other files
/// decode as [`load_vec`] does.
pub fn load_vec_for_look(bytes: Vec<u8>, max_edge: usize, with: RawDecode<'_>) -> Result<(Rgb32f, SourceInfo), String> {
    load_vec(bytes, max_edge, RawDecode { for_look: true, ..with })
}

/// [`load_vec`] that also develops the photo's cached denoised picture (`spec`) from the same decode: the plain
/// picture, the denoised one (`None` when it cannot be read or does not fit this raw: the plain one is then all
/// there is) and the source facts. Both pictures are the same size.
pub fn load_vec_pair(
    bytes: Vec<u8>,
    max_edge: usize,
    spec: &DenoiseSpec,
    with: RawDecode<'_>,
) -> Result<(Rgb32f, Option<Rgb32f>, SourceInfo), String> {
    rayon::scope(move |_| {
        load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, Some(spec), false, with, Ceiling::of_process())
            .map(|(img, twin, info, _)| (img, twin, info))
    })
}

/// The denoised camera RGB of `raw` from its cached product, as the plain development would have it: the default
/// crop, and `factor` × `factor` blocks averaged into one pixel when the plain one was binned. Unbinned twins are
/// already RGB (cell-protected by the product), so highlight reconstruction on them is value-based; binned twins
/// still share the block clip mask with the plain development. `None` when the product is missing, damaged, made
/// from something else or not the size of this raw's active area.
fn denoised_camera_rgb(raw: &lightcraft_raw::RawImage, spec: &DenoiseSpec, factor: usize) -> Option<Rgb32f> {
    use lightcraft_denoise::product::{self, Window};
    let a = raw.active_area;
    let header = product::read_header_at(&spec.product).ok()?;
    if header.key != spec.key || (header.width, header.height) != (a.width, a.height) {
        return None;
    }
    if raw.opcodes.list3.is_empty() {
        let c = raw.develop_crop(a.width, a.height);
        let window = Window { x: c.x, y: c.y, width: c.width, height: c.height };
        product::read_window(&spec.product, &spec.key, Some(window), factor, None).ok()
    } else {
        // (the plain development is not binned either when the file has opcodes of this kind: `factor` is 1)
        let whole = product::read(&spec.product, &spec.key, 1).ok()?;
        Some(raw.finish_demosaiced(whole))
    }
}

/// [`load_vec`] (a full read, as export makes) within `ceiling`, for tests that ask what a smaller computer would admit.
#[cfg(test)]
pub(crate) fn load_vec_within(bytes: Vec<u8>, max_edge: usize, ceiling: Ceiling) -> Result<(Rgb32f, SourceInfo), String> {
    load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, None, false, RawDecode::default(), ceiling).map(|(img, _, info, _)| (img, info))
}

/// [`load_vec_reduced`] within `ceiling`, for tests that ask what a smaller computer would admit.
#[cfg(test)]
pub(crate) fn load_vec_reduced_within(bytes: Vec<u8>, max_edge: usize, ceiling: Ceiling) -> Result<(Rgb32f, SourceInfo, bool), String> {
    load_bytes_now(std::borrow::Cow::Owned(bytes), max_edge, None, true, RawDecode::default(), ceiling)
        .map(|(img, _, info, reduced)| (img, info, reduced))
}

/// How a raw of a camera with measured looks relates to its camera colour ([`lightcraft_pipeline::looks::CameraRgb`]):
/// the decode multiplies the developed camera RGB (black 0, the file's white level 1) by `t.wb`, the starting
/// colour's matrix and the baseline exposure. The looks were measured on camera RGB white-balanced with the file's
/// own multipliers (green 1) and scaled so 1 is the sensor's full range (the white level is the top of the data when
/// the frame is clipped, a little below full range), so the matrix recorded here takes that camera RGB to the decoded
/// pixels. `for_look`: the decode leaves the starting colour's hue/saturation table out.
/// `None` without the file's multipliers.
fn look_camera_rgb(
    raw: &lightcraft_raw::RawImage,
    t: &lightcraft_raw::color::CameraTransform,
    look: Option<&crate::camera_preview::CameraLook>,
    model: String,
    dynamic_range: Option<u32>,
    for_look: bool,
) -> Option<lightcraft_pipeline::looks::CameraRgb> {
    let own = raw.wb_multipliers.filter(|m| m.iter().all(|v| v.is_finite() && *v > 0.0))?;
    let full = ((1u32 << raw.bits.clamp(1, 16)) - 1) as f32;
    let black = raw.black.mean();
    let (white, top) = (raw.white_at(0) - black, full - black);
    if !(white > 0.0 && top > 0.0) {
        return None;
    }
    // camera RGB as the looks take it = own ⊙ developed · white / top; decoded = gain · M · (t.wb ⊙ developed)
    let k = 2f64.powf(t.baseline_exposure) * f64::from(top / white);
    let wb = std::array::from_fn::<f64, 3, _>(|i| f64::from(t.wb[i] / own[i]));
    let m = look.map_or(t.matrix, |l| l.matrix.mul(&t.matrix)).mul(&lightcraft_color::Mat3::diag(wb[0], wb[1], wb[2]));
    let matrix = lightcraft_color::Mat3(m.0.map(|r| r.map(|v| v * k))).to_f32();
    let hue_sat = look.and_then(|l| l.hue_sat.clone()).map(std::sync::Arc::new);
    Some(lightcraft_pipeline::looks::CameraRgb {
        model,
        matrix,
        deferred: for_look,
        hue_sat,
        exposure: dynamic_range.map_or(1.0, |dr| dr as f32 / 100.0),
    })
}

/// Decode `bytes` into the picture the pipeline takes, with its denoised twin when `denoise` asks for one;
/// `with.for_look`: a camera with measured looks leaves its starting colour's hue/saturation table to the finishing
/// stage ([`lightcraft_pipeline::looks::CameraRgb::deferred`]).
fn load_bytes_now(
    bytes: std::borrow::Cow<'_, [u8]>,
    max_edge: usize,
    denoise: Option<&DenoiseSpec>,
    allow_reduced: bool,
    with: RawDecode<'_>,
    ceiling: Ceiling,
) -> Result<(Rgb32f, Option<Rgb32f>, SourceInfo, bool), String> {
    let (dcp, for_look) = (with.dcp, with.for_look);
    // a thumbnail (`allow_reduced`, never an export) of a DNG that keeps smaller copies of its raw image
    // (merges) develops the smallest that covers it; a denoised photo's twin needs the full mosaic
    let may_reduce = allow_reduced && denoise.is_none() && max_edge < usize::MAX;
    // A picture this computer could never hold is refused before any of it is decoded (#4790): a smaller
    // copy kept in the file by its decoder, which refuses one past the ceiling before reading it; the
    // whole picture before it is decoded, as the loader will read it.
    let admit = || crate::memory::admission::admit_file(&bytes, max_edge, ceiling);
    if lightcraft_raw::probe(&bytes).is_some() {
        use crate::memory::admission;
        let reduced =
            may_reduce.then(|| lightcraft_raw::decode_reduced_within(&bytes, max_edge, ceiling.raw_copy_samples()).ok().flatten()).flatten();
        let used_reduced = reduced.is_some();
        let decoded = match reduced {
            Some(r) => Ok(r),
            // decoded once: its samples are held to what the ceiling holds by the decoder itself, which counts what the
            // header declares before it unpacks any (no header is read before the decode: a few formats' header reads
            // unpack the samples themselves); what is developed from them is admitted below, from what was decoded, so
            // a raw that can't be decoded still shows its embedded JPEG; only a refusal by the cap itself is a memory error
            // (`decode_within` tells it from the decoder's other limits, which show that JPEG too)
            None => match lightcraft_raw::decode_within(&bytes, ceiling.raw_samples()) {
                Ok(raw) => Ok(raw),
                Err(lightcraft_raw::WithinError::OverCap) => return Err(admission::samples_refused(ceiling)),
                Err(lightcraft_raw::WithinError::Raw(e)) => Err(e),
            },
        };
        let mut raw = match decoded.map_err(|e| preview_reason(&bytes, e)) {
            Ok(r) => r,
            Err(Ok(why)) => {
                // show the camera's embedded JPEG (rendered, not raw) until the variant is supported, admitted as the
                // picture it is before it is decoded
                return match load_embedded_preview_within(&bytes, max_edge, ceiling) {
                    Some(preview) => preview.map(|(img, info)| (img, None, info, false)),
                    None => Err(super::probe::no_preview_error(&why)),
                };
            }
            Err(Err(e)) => return Err(e),
        };
        // A raw whose development can't be held is an error for every caller, also one with an embedded JPEG: its
        // callers (export, Smart Previews, white balance measurements, caches) take what is returned as the photo,
        // and a photo with a Smart Preview falls back to it on an error. Its samples are dropped before the error
        // is returned. A smaller copy is priced as the whole raw is, and refused, not traded for the larger picture.
        let info = raw.info();
        if let Err(why) = admission::admit_raw(&info, bytes.len() as u64, max_edge, ceiling) {
            drop(raw);
            return Err(why);
        }
        // single outlier photosites, replaced in the mosaic before anything is developed from it (#1345)
        if with.outliers {
            let t = web_time::Instant::now();
            let n = raw.suppress_hot_pixels_with(super::hot_pixel_limit());
            if lightcraft_pipeline::profiling() {
                eprintln!("[profile] raw outliers: {n} photosites replaced in {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
            }
        }
        // Embedded lens corrections are applied by the pipeline ("Enable Profile Corrections"), not baked in
        // (removed before the camera look's binned sensor proxy too, which needs an empty `OpcodeList3`).
        let lens = crate::lens_profiles::for_raw(&info, || lightcraft_meta::extract(&bytes));
        // the camera look is fitted with the profile the render applies: one chosen by hand over one looked up here, as a
        // looked-up one would be (the share its camera JPEG shows); a file's own correction is what that JPEG shows, so
        // it stays (issue #1049)
        let fitted = match (lens, with.lens) {
            (Some(own), _) if own.source == lightcraft_develop::LensSource::File => Some(own),
            (_, Some(chosen)) => Some(*chosen),
            (lens, None) => lens,
        };
        // (the camera look still pairs the sensor with the camera JPEG through the warp the camera applied to it)
        let lens_geometry = crate::camera_preview::lens_geometry(&raw.opcodes.list3);
        // A DNG's preview already has its lens opcodes applied. Keep them for its single tone fit,
        // then remove them again: the rendered source leaves those corrections to the pipeline.
        let dng_lens_ops = (raw.format == lightcraft_raw::RawFormat::Dng && raw.opcodes.list3.iter().any(|op| op.is_lens_correction()))
            .then(|| raw.opcodes.list3.clone());
        raw.opcodes.list3.retain(|op| !op.is_lens_correction());
        // A camera profile without a tone curve of its own (most chart-made ones: a matrix, maybe a hue/saturation map)
        // keeps the contrast the photo has without it: the file's own DNG tone curve, else the tone of the look fitted
        // to its camera JPEG. (A chart pins colour, not a rendering: its curve would be a choice, and this one is the
        // camera's.)
        let kept_tone = match dcp {
            Some(p) if p.color.profile.tone_curve.is_none() => raw.color.profile.tone_curve.as_ref().and_then(dng_tone_curve).or_else(|| {
                let own = raw.color.clone();
                // the same proxy as the starting colour's fit below: the DNG's lens opcodes back in, no embedded lens
                // (fitted with the file's baseline exposure on, as this profile's render keeps it: `applied_to` adds it)
                let tone = with_dng_lens_ops(&mut raw, dng_lens_ops.as_ref(), fitted.as_ref(), list3, |raw, embedded| {
                    crate::camera_preview::starting_colour_at_file_gain(raw, &bytes, lens_geometry.as_ref(), embedded)
                })
                .2
                .map(|look| look.tone);
                raw.color = own;
                tone
            }),
            _ => None,
        };
        // An imported camera profile replaces the file's colour model (its matrices and look; the shot's white stays), so
        // the starting colour and the white balance scale below come from it, not from a fitted or built-in look.
        // (the white balance stays on the scale the file and its camera give, the one the catalog's
        // `Photo::relative_wb` and the quick previews use: a profile's matrices must not turn a relative white balance
        // into Kelvin, which would read existing edits as absolute temperatures)
        let own_scale = dcp.map(|_| WbScaleOf::new(raw.format, &raw.color, raw.wb_multipliers, &raw.metadata));
        if let Some(p) = dcp {
            raw.color = p.applied_to(&raw.color);
        }
        // Which scale white balance is edited on, and the as-shot white on it, from the file's own colour tags or
        // the camera's measured matrices (`Photo::relative_wb` decides the same from the catalog's camera)
        let scale = WbScaleOf::new(raw.format, &raw.color, raw.wb_multipliers, &raw.metadata);
        let scale = match &own_scale {
            Some(own) => scale.keeping_classification_of(own),
            None => scale,
        };
        // the source's segmentation mattes (DNG semantic masks), read while the starting colour is fitted
        let ((xy, t, camera_look, edited_dng_preview), mattes) = rayon::join(
            || {
                with_dng_lens_ops(&mut raw, dng_lens_ops.as_ref(), fitted.as_ref(), list3, |raw, embedded| {
                    crate::camera_preview::starting_colour_for_photo(raw, &bytes, lens_geometry.as_ref(), embedded, with.infrared && dcp.is_none())
                })
            },
            || dng_mattes(&bytes, &info),
        );
        // a camera with measured looks: the dynamic range the camera developed the shot at (its looks start a stop
        // brighter at DR200)
        let look_model =
            raw.metadata.model.clone().filter(|m| raw.format != lightcraft_raw::RawFormat::Dng && !crate::camera_looks::for_model(m).is_empty());
        let dynamic_range = look_model.as_ref().and_then(|_| lightcraft_meta::fujifilm_dynamic_range(&bytes));
        drop(bytes);
        // Previews and thumbnails bin the mosaic straight to (about) the size they need; only
        // larger levels (exports, 1:1) demosaic the whole sensor.
        let t0 = web_time::Instant::now();
        let bin = bin_factor(&raw, max_edge);
        // (binned: block means, and which colours had a clipped sample in each block)
        let binned = match bin {
            Some(k) => raw.develop_binned_masked(k, HIGHLIGHT_CLIP).map_err(|e| e.to_string())?,
            None => None,
        };
        let factor = if binned.is_some() { bin.unwrap_or(1) } else { 1 };
        let use_twin_mask = binned.is_some();
        let (img, clip_mask) = match binned {
            Some((img, mask)) => (img, Some(mask)),
            None => {
                let method = if max_edge <= 600 { lightcraft_raw::Method::Bilinear } else { lightcraft_raw::Method::Ahd };
                // demosaiced white balanced (the as-shot white the colour model below applies), camera RGB after it
                // (demosaiced on the sensor's own scale, neutral edges get coloured outlines), and which channels
                // were interpolated from clipped samples (issue #1328)
                raw.take_develop_balanced_masked(method, t.wb, HIGHLIGHT_CLIP).map_err(|e| e.to_string())?
            }
        };
        // the same development from the denoised mosaic, when the photo has been denoised
        let twin = denoise.and_then(|spec| denoised_camera_rgb(&raw, spec, factor)).filter(|d| d.width == img.width && d.height == img.height);
        // the samples aren't needed any more (the colour model below reads only the tags)
        raw.data = lightcraft_raw::RawData::U16(Vec::new());
        // A DNG's own profile look (hue/saturation map, look table), DNG spec chapter 6.
        let tables = lightcraft_raw::profile::ProfileTables::new(&raw.color.profile, lightcraft_raw::color::illuminant_weight(&raw.color, xy));
        let camera_rgb = look_model
            .filter(|_| tables.is_none())
            .and_then(|model| look_camera_rgb(&raw, &t, camera_look.as_ref(), model, dynamic_range, for_look).map(std::sync::Arc::new));
        let deferred = camera_rgb.as_ref().is_some_and(|c| c.deferred);
        let hue_sat = camera_look.as_ref().and_then(|p| p.hue_sat.as_ref()).filter(|_| !deferred).and_then(crate::camera_preview::HueSat::new);
        let colour = CameraColourModel {
            wb: t.wb,
            matrix: t.matrix,
            gain: 2f32.powf(t.baseline_exposure as f32),
            tables: tables.as_ref(),
            hue_sat: hue_sat.as_ref(),
        };
        // camera RGB → what the pipeline takes: clipped highlights rebuilt, white balance and the colour model applied,
        // fitted to `max_edge` and upright (the same for the plain and the denoised picture)
        // Unbinned denoised twins are already RGB (the product's cell-protected representation). The
        // ordinary demosaic's sensor mask does not describe them; applying it would put Bayer-pattern
        // colour into a uniform protected cell. Binned twins keep the existing block mask.
        let finish = |mut img: Rgb32f, use_mask: bool| {
            let mut stages = vec![("develop", t0.elapsed())];
            stages.push(("transform", t0.elapsed()));
            match (use_mask, &clip_mask) {
                (true, Some(mask)) => colour.rebuild_highlights_masked(&mut img, mask),
                _ => colour.rebuild_highlights(&mut img),
            }
            stages.push(("highlights", t0.elapsed()));
            colour.apply(&mut img);
            stages.push(("colour", t0.elapsed()));
            // a full-size render keeps the picture (fitting it to its own size would copy it, ~390 MB at 33 MP)
            let img = if img.width.max(img.height) > max_edge { fit(&img, max_edge, max_edge, Filter::Box) } else { img };
            stages.push(("fit", t0.elapsed()));
            let img = img.into_oriented(raw.orientation);
            stages.push(("orient", t0.elapsed()));
            (img, stages)
        };
        let (img, stages) = finish(img, true);
        if lightcraft_pipeline::profiling() {
            let mut prev = std::time::Duration::ZERO;
            let parts: Vec<String> = stages
                .iter()
                .map(|(n, t)| {
                    let d = *t - prev;
                    prev = *t;
                    format!("{n} {:.1}", d.as_secs_f64() * 1e3)
                })
                .collect();
            eprintln!("[profile] raw source {}×{} (max {max_edge}, ms after decode): {}", img.width, img.height, parts.join(", "));
        }
        let twin = twin.map(|picture| finish(picture, use_twin_mask).0);
        // White balance re-evaluates the file's own colour model (when it has one and no file-local look sits
        // on top of it, whose matrix an accepted fit has already folded into the camera transform). A model's measured matrices never do: they only give the Kelvin scale its numbers, and the
        // picture is adapted from the as-shot white as every fitted look is (so settings from before that scale
        // existed render exactly as they did, `lightcraft_pipeline::local::legacy_white`).
        let camera_color = (scale.own_matrix && !t.matrix_is_fallback && (camera_look.is_none() || raw.format == lightcraft_raw::RawFormat::Dng))
            .then(|| {
                let tags = lightcraft_raw::ColorData { profile: Default::default(), ..raw.color.clone() };
                Arc::new(lightcraft_pipeline::CameraColor { tags, developed_for: xy })
            });
        let profile_curve = raw.color.profile.tone_curve.as_ref().and_then(dng_tone_curve);
        // an imported profile's own curve is applied per channel, as Adobe applies it (issue #5147)
        let camera_tone_rgb = dcp.is_some() && profile_curve.is_some();
        let camera_tone = camera_tone_of(dcp.is_some(), camera_look.as_ref().map(|p| p.tone), profile_curve, kept_tone);
        // Apple ProRAW's own profile curve renders in Lightroom's chain from process V17, whose
        // Contrast adapts to the image as decoded (at its own exposure, before any edit).
        // An eligible DNG with a skipped tone fit has no such curve.
        let proraw = (dcp.is_none() && camera_look.is_none() && !edited_dng_preview)
            .then(|| proraw_tone(&raw, t.baseline_exposure as f32, &img.data))
            .flatten()
            .map(Arc::new);
        let local_tone = local_tone(&raw);
        // From process V18 a curve-less imported profile or an edited DNG that skipped the preview
        // fit uses the default curve, shifted by the camera's measured exposure offset.
        let default_tone = dcp.map_or(edited_dng_preview, |p| p.color.profile.tone_curve.is_none()).then(|| {
            let m = &raw.metadata;
            lightcraft_pipeline::default_tone::camera_ev(m.make.as_deref().unwrap_or(""), m.model.as_deref().unwrap_or(""))
        });
        let (temp, tint) = scale.as_shot(balanced_white(&raw.color, xy));
        return Ok((
            img,
            twin,
            SourceInfo {
                raw: true,
                as_shot_temp: temp,
                as_shot_tint: tint,
                lens,
                relative_wb: scale.relative,
                legacy_relative_wb: scale.legacy_relative,
                camera_color,
                camera_tone,
                camera_rgb,
                camera_tone_rgb,
                default_tone,
                mattes,
                local_tone,
                proraw,
                // (the catalog knows the original's size: `media::source_info`)
                native_long: None,
                native_size: None,
                // (the render job's snapshot: `MediaCache::with_profiles`)
                profiles: Default::default(),
                alpha: None,
            },
            used_reduced,
        ));
    }
    // Every picture the decoder may pick is priced before it is decoded: the whole one by its admission, a smaller copy
    // kept in the file (a HEIF's thumbnail, which serves a small request even when the whole picture can't be held) by
    // the decoder, against the ceiling, whichever way the whole one's admission went.
    let whole = admit();
    let d = match (lightcraft_codecs::decode_within(&bytes, fit_box(max_edge), ceiling.image_copy_pixels(), whole.is_ok()), whole) {
        (Ok(Some(d)), _) => d,
        (_, Err(why)) => return Err(why),
        (Err(e), Ok(())) => return Err(e.to_string()),
        (Ok(None), Ok(())) => return Err("no image decoded".into()),
    };
    drop(bytes);
    let orientation = Orientation::from_exif(d.orientation);
    let (img, alpha) = d.into_working_with_alpha();
    // Decoder fits can bring opaque samples back just below 1.0. Keep a plane only
    // when the source has actual transparency, and fit and orient it with the pixels.
    const OPAQUE: f32 = 1.0 - 1e-4;
    let alpha = alpha.filter(|a| (a.width, a.height) == (img.width, img.height) && a.data.iter().any(|&v| v < OPAQUE)).map(|a| {
        let a = if a.width.max(a.height) > max_edge { fit(&a, max_edge, max_edge, Filter::Mitchell) } else { a };
        Arc::new(a.into_oriented(orientation))
    });
    let img = if img.width.max(img.height) > max_edge { fit(&img, max_edge, max_edge, Filter::Mitchell) } else { img };
    Ok((img.into_oriented(orientation), None, SourceInfo { alpha, ..SourceInfo::default() }, false))
}

/// Which white-balance scale a raw is edited on, decided from the file alone, the way the catalog decides it from
/// the photo's format and camera (`lightcraft_catalog::relative_wb_camera`; a test keeps the two in step).
///
/// A file with colour matrices of its own (DNG) has an absolute scale from its tags. A file without
/// (`camera_preview::file_local_look`) has one when its camera's matrices are measured
/// (`lightcraft_raw::spectral`), else when its camera's white-balance presets give one
/// (`lightcraft_raw::kelvin_presets`): either turns its as-shot multipliers into Kelvin and tint, nothing else — the
/// look stays the file's fit. Any other raw is edited relative to its as-shot look (6500 K / 0 means as shot).
pub(crate) struct WbScaleOf {
    pub(super) own_matrix: bool,
    pub(super) relative: bool,
    /// Kelvin through the camera's measured matrices or presets: edited on the relative scale before those were used.
    pub(super) legacy_relative: bool,
    /// The as-shot white through the measured matrices or the presets, when that is where the scale comes from.
    pub(super) scale_white: Option<lightcraft_color::Xy>,
    /// The camera's measured matrices, when they give the scale.
    camera: Option<&'static lightcraft_raw::spectral::Camera>,
}

/// The white balance a DNG of a raw's camera RGB (Photo Merge) declares so that it shows as its source does
/// ([`WbScaleOf::dng_white`]).
pub(crate) enum DngWhite {
    /// Colour tags with the camera's measured matrices: the DNG reads every white through them, as the source does.
    Matrices(Box<lightcraft_raw::ColorData>),
    /// The white the source's scale shows at As Shot.
    At(lightcraft_color::Xy),
}

impl WbScaleOf {
    pub(crate) fn new(
        format: lightcraft_raw::RawFormat,
        color: &lightcraft_raw::ColorData,
        wb_multipliers: Option<[f32; 3]>,
        meta: &lightcraft_meta::Metadata,
    ) -> Self {
        let own_matrix = lightcraft_raw::color::has_matrix(color);
        let fitted = crate::camera_preview::file_local_look(format) && !own_matrix;
        let model = meta.model.as_deref().filter(|_| fitted);
        let camera = model.and_then(|model| lightcraft_raw::spectral::find(meta.make.as_deref(), model));
        let presets = camera.is_none() && model.is_some_and(|model| lightcraft_raw::kelvin_presets::covers(meta.make.as_deref(), model));
        // For Sony M / S ARWs the converter folds the recorded balance into AnalogBalance.
        // The unit multipliers then give the shot white through the adjusted matrices (#4078).
        let as_shot = usable_balance(color).or(wb_multipliers);
        let scale_white = match camera {
            Some(c) => lightcraft_raw::spectral::as_shot_white_through(c, color, as_shot),
            None if presets => lightcraft_raw::kelvin_presets::as_shot_white(color, as_shot),
            None => None,
        };
        let covered = camera.is_some() || presets;
        WbScaleOf { own_matrix, relative: fitted && !covered, legacy_relative: fitted && covered, scale_white, camera }
    }

    /// This scale (a raw's, with an imported camera profile's colour model) on the white-balance scale `own` (the
    /// same raw's with its own colour) gives: relative, or Kelvin edited on the relative scale before. The matrices,
    /// and so the colour and the as-shot reading, stay this scale's.
    pub(super) fn keeping_classification_of(self, own: &WbScaleOf) -> Self {
        WbScaleOf { relative: own.relative, legacy_relative: own.legacy_relative, ..self }
    }

    /// What a DNG of this raw's camera RGB declares so that it shows the white balance as this scale does: the
    /// camera's measured matrices when they give the scale, else the white the scale shows at As Shot (the presets'
    /// reading; 6500 K / 0 on the relative scale; else `own`, the white the file's tags give).
    pub(crate) fn dng_white(&self, color: &lightcraft_raw::ColorData, own: lightcraft_color::Xy) -> DngWhite {
        if let Some(camera) = self.camera {
            let mut c = lightcraft_raw::ColorData { profile: Default::default(), kelvin_presets: None, ..color.clone() };
            if camera.fill(&mut c) {
                return DngWhite::Matrices(Box::new(c));
            }
        }
        if self.relative {
            return DngWhite::At(lightcraft_color::cct::temp_tint_to_xy(6500.0, 0.0));
        }
        DngWhite::At(self.scale_white.unwrap_or(own))
    }
    /// The as-shot temperature and tint on the file's scale: the relative scale's reference, the white through
    /// the measured matrices or the presets, else `own` (the white the file's own tags give). Whole numbers, as the
    /// catalog keeps them. A covered camera whose file names no white (no multipliers, or no presets) falls back to
    /// `own`, D65.
    pub(super) fn as_shot(&self, own: lightcraft_color::Xy) -> (f64, f64) {
        if self.relative {
            return (6500.0, 0.0);
        }
        let (t, tint) = xy_to_temp_tint(self.scale_white.unwrap_or(own));
        (t.round(), tint.round())
    }
}

/// The as-shot white `xy` (read from the file's tags or its multipliers) unless the samples were balanced before
/// they reached us ([`lightcraft_raw::ColorData::balanced_with`], Sony M / S ARWs): then the white they were balanced
/// to, through `color`'s matrices, explicit as-shot tags first. [`WbScaleOf`] does this through the camera's measured
/// matrices; this covers an imported camera profile's, where the scale has no white of its own (issue #4078).
/// It sets As Shot only: under a camera profile the picture is still developed for `xy`
/// ([`lightcraft_pipeline::CameraColor::developed_for`]), so the converter must not set `balanced_with` before
/// that follows.
pub(super) fn balanced_white(color: &lightcraft_raw::ColorData, xy: lightcraft_color::Xy) -> lightcraft_color::Xy {
    match usable_balance(color) {
        Some(m) => lightcraft_raw::color::as_shot_white_of(color, Some(m)),
        None => xy,
    }
}

/// The multipliers a pre-balanced raw's samples were balanced with, when every gain is positive and finite.
fn usable_balance(color: &lightcraft_raw::ColorData) -> Option<[f32; 3]> {
    color.balanced_with.filter(|m| m.iter().all(|v| *v > 0.0 && v.is_finite()))
}

/// The raw's gain table map with where its developed picture (the default crop, oriented) sits in
/// the active area: rendered when the photo's "Camera local tone mapping" option is on.
fn local_tone(raw: &lightcraft_raw::RawImage) -> Option<Arc<lightcraft_pipeline::local_tone::LocalTone>> {
    let map = raw.color.profile.gain_table_map.clone()?;
    let a = raw.active_area;
    let (aw, ah) = (a.width.max(1) as f64, a.height.max(1) as f64);
    let c = raw.develop_crop(a.width, a.height);
    let rect = [c.x as f64 / aw, c.y as f64 / ah, c.width as f64 / aw, c.height as f64 / ah];
    let placement = lightcraft_raw::gaintable::SourcePlacement { rect, orientation: raw.orientation };
    Some(Arc::new(lightcraft_pipeline::local_tone::LocalTone { map, placement }))
}

/// The semantic masks of a DNG that AI masks understand, over the developed image (default crop,
/// oriented like it). Person mattes without a confidently selected pixel are left out (the
/// Subject mask then falls back to its heuristic); a sky matte counts even when empty (no sky).
fn dng_mattes(bytes: &[u8], raw: &lightcraft_raw::RawInfo) -> Option<Arc<lightcraft_pipeline::masks::Mattes>> {
    use lightcraft_pipeline::masks::{MatteKind, Mattes};
    use lightcraft_raw::semantic::SemanticMaskExt;
    if raw.format != lightcraft_raw::RawFormat::Dng {
        return None;
    }
    let mut mattes = Mattes::default();
    for m in lightcraft_raw::semantic_masks(bytes) {
        let Some(kind) = matte_kind(&m.name) else { continue };
        let Some(img) = m.developed(raw.active_area, raw.crop) else { continue };
        if kind != MatteKind::Sky && !img.data.iter().any(|&v| v >= 128) {
            continue;
        }
        mattes.push(kind, img.into_oriented(raw.orientation));
    }
    (!mattes.is_empty()).then(|| Arc::new(mattes))
}

/// What a semantic mask selects, by its `SemanticName`: Apple's (iPhone ProRAW) are named after
/// their auxiliary image types, `urn:com:apple:photo:<year>:aux:<type>`. Other names: `None`.
fn matte_kind(name: &str) -> Option<lightcraft_pipeline::masks::MatteKind> {
    use lightcraft_pipeline::masks::MatteKind::*;
    let kind = name.strip_prefix("urn:com:apple:photo:")?.rsplit(':').next()?;
    Some(match kind {
        "semanticskymatte" => Sky,
        "semanticskinmatte" => Skin,
        "semantichairmatte" => Hair,
        "semanticteethmatte" => Teeth,
        "semanticglassesmatte" => Glasses,
        "portraiteffectsmatte" => Person,
        _ => return None,
    })
}

/// A DNG `ProfileToneCurve` (linear in, linear out, 1.0 = white after exposure compensation) as the
/// finish stage's camera tone curve: 32 knots, log-spaced over 12 stops below white; above white
/// the camera tone's shoulder continues it.
pub(crate) fn dng_tone_curve(curve: &lightcraft_raw::profile::ToneCurve) -> Option<lightcraft_pipeline::tone::CameraTone> {
    use lightcraft_raw::profile::ToneCurveEval;
    let knots: [[f32; 2]; 32] = std::array::from_fn(|i| {
        let x = 2f32.powf(-12.0 + 12.0 * i as f32 / 31.0);
        [x, curve.eval(x).min(0.9995)]
    });
    lightcraft_pipeline::tone::CameraTone::new(knots)
}

/// Apple ProRAW: a DNG whose EXIF `Make` is Apple and that carries a `ProfileToneCurve`, the one
/// camera Lightroom's tone operators were measured on (`lightcraft_pipeline::proraw`).
pub(crate) fn is_apple_proraw(raw: &lightcraft_raw::RawImage) -> bool {
    raw.format == lightcraft_raw::RawFormat::Dng
        && raw.color.profile.tone_curve.is_some()
        && raw.metadata.make.as_deref().is_some_and(|m| m.trim().eq_ignore_ascii_case("apple"))
}

/// Apple ProRAW's `ProfileToneCurve` for Lightroom's tone chain: [`PRORAW_TONE_KNOTS`] knots
/// (within 0.03 L* of its 257-point curve), log-spaced over 12 stops below white, with the file's
/// BaselineExposure `baseline_ev` and the Contrast key of its decoded `pixels` (scene-linear, with
/// that exposure in them). `None` for any other raw.
///
/// [`PRORAW_TONE_KNOTS`]: lightcraft_pipeline::proraw::PRORAW_TONE_KNOTS
pub(crate) fn proraw_tone(raw: &lightcraft_raw::RawImage, baseline_ev: f32, pixels: &[[f32; 3]]) -> Option<lightcraft_pipeline::proraw::ProRawTone> {
    use lightcraft_pipeline::proraw::{PRORAW_TONE_KNOTS, ProRawTone, lr_key};
    use lightcraft_raw::profile::ToneCurveEval;
    let curve = raw.color.profile.tone_curve.as_ref().filter(|_| is_apple_proraw(raw))?;
    let last = (PRORAW_TONE_KNOTS - 1) as f32;
    let knots = (0..PRORAW_TONE_KNOTS)
        .map(|i| {
            let x = 2f32.powf(-12.0 + 12.0 * i as f32 / last);
            [x, curve.eval(x).min(0.9995)]
        })
        .collect();
    let tone = ProRawTone::new(knots, baseline_ev, None)?;
    let key = lr_key(pixels, tone.baseline_exposure());
    Some(tone.with_key(key))
}

/// A raw's `OpcodeList3`.
fn list3(raw: &mut lightcraft_raw::RawImage) -> &mut Vec<lightcraft_raw::Opcode> {
    &mut raw.opcodes.list3
}

/// `fit(raw, embedded)` with a DNG's lens opcodes `ops` back in `raw`'s `OpcodeList3` (`list3`), as its preview has
/// them applied, and the list as it was afterwards. With the opcodes restored the proxy already includes the
/// vignetting, so `embedded` is `None` then (else `lens`): every tone fit of one photo sees the same proxy.
fn with_dng_lens_ops<R, L, T>(
    raw: &mut R,
    ops: Option<&Vec<lightcraft_raw::Opcode>>,
    lens: Option<&L>,
    list3: fn(&mut R) -> &mut Vec<lightcraft_raw::Opcode>,
    fit: impl FnOnce(&mut R, Option<&L>) -> T,
) -> T {
    let removed = ops.map(|ops| std::mem::replace(list3(raw), ops.clone()));
    let embedded = if removed.is_some() { None } else { lens };
    let out = fit(raw, embedded);
    if let Some(ops) = removed {
        *list3(raw) = ops;
    }
    out
}

/// The tone a raw's starting look gets from its camera: `look` (the tone of the look fitted to the camera JPEG),
/// `curve` (the colour model's own tone curve: the file's, or with an imported camera profile, the profile's) and
/// `kept` (the photo's own tone, kept for a profile without a curve). With a camera profile (`profile`), its curve
/// comes first, then the kept tone, and the fitted look's only last: the look was fitted without the profile, so it
/// must not replace the profile's curve or the contrast kept for it. Without one, the fitted look leads as before.
fn camera_tone_of<T>(profile: bool, look: Option<T>, curve: Option<T>, kept: Option<T>) -> Option<T> {
    if profile { curve.or(kept).or(look) } else { look.or(curve).or(kept) }
}

#[cfg(test)]
mod camera_tone_tests {
    use super::camera_tone_of;

    /// CodeRabbit on #1063: with an imported camera profile, a fitted camera look's tone replaced the profile's own
    /// tone curve and the tone kept for a profile without one. Without a profile the order is unchanged.
    #[test]
    fn a_camera_profiles_curve_and_kept_tone_come_before_the_fitted_look() {
        assert_eq!(camera_tone_of(true, Some("look"), Some("profile"), Some("kept")), Some("profile"));
        assert_eq!(camera_tone_of(true, Some("look"), None, Some("kept")), Some("kept"));
        assert_eq!(camera_tone_of(true, Some("look"), None, None), Some("look"));
        assert_eq!(camera_tone_of(false, Some("look"), Some("file"), Some("kept")), Some("look"));
        assert_eq!(camera_tone_of(false, None, Some("file"), Some("kept")), Some("file"));
        assert_eq!(camera_tone_of::<&str>(false, None, None, None), None);
    }
}

#[cfg(test)]
mod wb_scale_tests {
    use super::WbScaleOf;

    /// CodeRabbit on #1063: a raw edited on the relative white-balance scale (no colour matrices, none measured for
    /// its camera) turned to Kelvin once an imported camera profile's matrices replaced its colour, so its existing
    /// edits (6500 K / 0 = as shot) were read as absolute temperatures, and the catalog and quick previews still
    /// used the relative scale. The profile's matrices stay; the scale is the file's.
    #[test]
    fn a_camera_profile_keeps_a_relative_white_balance_relative() {
        let format = lightcraft_raw::RawFormat::Cr3;
        let meta = lightcraft_meta::Metadata::default();
        let own_color = lightcraft_raw::ColorData::default();
        let own = WbScaleOf::new(format, &own_color, Some([2.0, 1.0, 1.5]), &meta);
        assert!(own.relative && !own.own_matrix, "a matrix-less raw of an unmeasured camera is relative");
        let m = lightcraft_color::Mat3([[0.9, 0.1, 0.0], [0.1, 0.8, 0.1], [0.0, 0.2, 0.8]]);
        let profiled = lightcraft_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(m), None], ..Default::default() };
        let with = WbScaleOf::new(format, &profiled, Some([2.0, 1.0, 1.5]), &meta);
        assert!(!with.relative, "the profile's matrices alone would make it Kelvin");
        let kept = with.keeping_classification_of(&own);
        assert!(kept.relative && !kept.legacy_relative && kept.own_matrix, "relative, with the profile's matrices");
        assert_eq!(kept.as_shot(lightcraft_color::Xy { x: 0.3127, y: 0.329 }), (6500.0, 0.0));
    }
}

#[cfg(test)]
mod lens_ops_tests {
    use lightcraft_raw::Opcode;

    use super::with_dng_lens_ops;

    fn same(v: &mut Vec<Opcode>) -> &mut Vec<Opcode> {
        v
    }

    /// Both tone fits of a DNG (the kept tone for a camera profile without a curve, and the starting colour) see its
    /// lens opcodes restored and no embedded lens; the list is as it was afterwards (CodeRabbit on #1063: the
    /// kept-tone fit ran without the opcodes and with the embedded lens).
    #[test]
    fn a_dngs_tone_fit_sees_its_lens_opcodes_and_no_embedded_lens() {
        let vignette = Opcode::FixVignetteRadial { k: [0.1, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5] };
        let ops = vec![vignette.clone()];
        let mut list: Vec<Opcode> = Vec::new();
        let lens = 7;
        let seen = with_dng_lens_ops(&mut list, Some(&ops), Some(&lens), same, |l, embedded| (l.clone(), embedded.copied()));
        assert_eq!(seen, (vec![vignette], None), "the opcodes are in, the embedded lens is not");
        assert!(list.is_empty(), "the list is as it was");
        let seen = with_dng_lens_ops(&mut list, None, Some(&lens), same, |l, embedded| (l.len(), embedded.copied()));
        assert_eq!(seen, (0, Some(7)), "without DNG lens opcodes the embedded lens is used");
    }
}
