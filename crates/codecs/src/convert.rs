//! Shared tail of every decoder: interpret device samples (with ICC / container hints), linearize,
//! split alpha, and optionally downscale in linear light.

use crate::icc::{self, IccColorModel, IccKind};
use crate::space::{NamedSpace, SourceSpace, SpaceOrigin, Trc};
use crate::{DecodeOptions, Decoded, Error, Format, Result, exif};
use lightcraft_raster::resample::{Filter, fit_size, resize};
use lightcraft_raster::{Plane, Rgb32f, par_rows};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Model {
    Gray,
    Rgb,
    /// Subtractive CMYK, 0 = no ink.
    Cmyk,
}

impl Model {
    pub fn channels(self) -> usize {
        match self {
            Model::Gray => 1,
            Model::Rgb => 3,
            Model::Cmyk => 4,
        }
    }
}

pub(crate) enum Buf {
    U8(Vec<u8>),
    U16(Vec<u16>),
    F32(Vec<f32>),
}

impl Buf {
    fn len(&self) -> usize {
        match self {
            Buf::U8(v) => v.len(),
            Buf::U16(v) => v.len(),
            Buf::F32(v) => v.len(),
        }
    }
    #[inline]
    fn norm(&self, i: usize) -> f32 {
        match self {
            Buf::U8(v) => v[i] as f32 / 255.0,
            Buf::U16(v) => v[i] as f32 / 65535.0,
            Buf::F32(v) => normalize_float(v[i]),
        }
    }
}

/// Clip non-finite device samples before colour conversion, preserving finite extended range.
#[inline]
fn normalize_float(value: f32) -> f32 {
    if value == f32::INFINITY {
        1.0
    } else if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// Interleaved device samples as produced by a format decoder.
pub(crate) struct Raw {
    pub width: usize,
    pub height: usize,
    pub model: Model,
    /// One extra (last) channel of alpha.
    pub alpha: bool,
    /// Alpha is premultiplied into the colour channels.
    pub premultiplied: bool,
    pub buf: Buf,
    pub bit_depth: u8,
}

/// Metadata and colour hints gathered from the container.
#[derive(Default)]
pub(crate) struct Meta {
    pub icc: Option<Vec<u8>>,
    /// An ICC profile was declared by the container but its sequence was invalid.
    pub icc_invalid: bool,
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<String>,
    /// Orientation from the container itself (e.g. TIFF tag); EXIF blob is consulted otherwise.
    pub orientation: Option<u16>,
    /// Container-level colour description (PNG cHRM/gAMA/sRGB/cICP, JXL enum encoding, …).
    pub hint: Option<SourceSpace>,
    /// `image` already went through a CMS/transform producing this space (skip interpretation).
    pub already_linear: Option<SourceSpace>,
}

pub(crate) fn check_size(format: Format, w: u64, h: u64, opts: &DecodeOptions) -> Result<()> {
    if w == 0 || h == 0 {
        return Err(Error::Malformed(format, "zero dimension".into()));
    }
    if w.saturating_mul(h) > opts.max_pixels {
        return Err(Error::TooLarge(w, h));
    }
    Ok(())
}

/// The size [`finish`] fits a decoded picture of `raw` px to within `opts` (`source_dims`: the file's own size),
/// and the filter it uses; `None`: it is kept as decoded.
pub(crate) fn fit_target(format: Format, raw: (usize, usize), source_dims: (u32, u32), opts: &DecodeOptions) -> Option<(usize, usize, Filter)> {
    let (mw, mh) = opts.max_size?;
    if mw == 0 || mh == 0 || (raw.0 <= mw as usize && raw.1 <= mh as usize) {
        return None;
    }
    let factor = (raw.0 as f64 / mw as f64).max(raw.1 as f64 / mh as f64);
    // Keep detail near the output resolution and avoid aliasing finer detail.
    let filter = if factor >= 2.0 { Filter::Lanczos3 } else { Filter::Mitchell };
    // Reduced JPEGs round each side up separately. Fit the original
    // aspect so odd dimensions give the same result at every scale.
    let (w, h) = if format == Format::Jpeg { (source_dims.0 as usize, source_dims.1 as usize) } else { raw };
    let (tw, th) = fit_size(w, h, mw as usize, mh as usize);
    Some((tw.min(raw.0), th.min(raw.1), filter))
}

/// Whether the conversion of a picture `raw_width` px wide to float fits it to `target_width` while it reads it,
/// without a full-size float picture first: a JPEG without alpha, at most half as wide (of 8-bit samples; one
/// the CMS converts, [`converted_by_cms`], is converted whole, and fitted only when the CMS can't be built).
pub(crate) fn fitted_while_converted(format: Format, alpha: bool, target_width: usize, raw_width: usize) -> bool {
    format == Format::Jpeg && !alpha && target_width <= raw_width / 2
}

/// Whether a picture with this ICC profile is converted by the CMS, whole (an RGB or grey profile other than
/// a matrix and curves, matching the samples).
pub(crate) fn converted_by_cms(info: &icc::IccInfo, gray: bool) -> bool {
    let wanted = if gray { IccColorModel::Gray } else { IccColorModel::Rgb };
    matches!(info.kind, IccKind::NeedsCms) && info.model == wanted
}

pub(crate) fn finish(format: Format, raw: Raw, meta: Meta, source_dims: (u32, u32), opts: &DecodeOptions) -> Result<Decoded> {
    let ch = raw.model.channels() + raw.alpha as usize;
    let buf_len =
        crate::checked_sample_buf_len(raw.width, raw.height, ch).ok_or_else(|| Error::Malformed(format, "sample buffer too short".into()))?;
    if (raw.buf.len() as u64) < buf_len {
        return Err(Error::Malformed(format, "sample buffer too short".into()));
    }
    let float = matches!(raw.buf, Buf::F32(_));

    // Alpha plane (straight).
    let alpha = raw.alpha.then(|| {
        let mut a = Plane::new(raw.width, raw.height);
        for (i, o) in a.data.iter_mut().enumerate() {
            *o = raw.buf.norm(i * ch + ch - 1).clamp(0.0, 1.0);
        }
        a
    });

    let target = fit_target(format, (raw.width, raw.height), source_dims, opts);
    let parsed_icc = meta.icc.as_deref().and_then(icc::parse);
    let (image, space) = if let Some(space) = meta.already_linear.clone() {
        (to_rgb_passthrough(&raw, ch), space)
    } else if raw.model == Model::Cmyk {
        cmyk(&raw, ch, meta.icc.as_deref(), parsed_icc.as_ref(), meta.icc_invalid)
    } else {
        let preview = target.filter(|&(tw, _, _)| fitted_while_converted(format, raw.alpha, tw, raw.width));
        rgb_or_gray(&raw, ch, &meta, parsed_icc.as_ref(), float, preview)
    };

    let mut image = image;
    if raw.premultiplied
        && let Some(a) = &alpha
    {
        for (p, &av) in image.data.iter_mut().zip(&a.data) {
            if av > 0.0 {
                *p = p.map(|c| c / av);
            }
        }
    }

    let summary = meta.exif.as_deref().map(exif::summarize).unwrap_or_default();
    let orientation = meta.orientation.or(summary.orientation).filter(|o| (1..=8).contains(o)).unwrap_or(1);

    let (image, alpha) = match target {
        Some((tw, th, filter)) if (image.width, image.height) != (tw, th) => resize_decoded(image, alpha, tw, th, filter),
        _ => (image, alpha),
    };

    Ok(Decoded {
        format,
        width: image.width as u32,
        height: image.height as u32,
        image,
        has_alpha: alpha.is_some(),
        alpha,
        space,
        bit_depth: raw.bit_depth,
        float,
        grayscale: raw.model == Model::Gray,
        cmyk: raw.model == Model::Cmyk,
        orientation,
        exif: meta.exif,
        xmp: meta.xmp,
        icc: meta.icc,
        source_width: source_dims.0,
        source_height: source_dims.1,
    })
}

/// Resize colour and coverage together so hidden colour cannot bleed into visible edges.
fn resize_decoded(mut image: Rgb32f, alpha: Option<Plane>, width: usize, height: usize, filter: Filter) -> (Rgb32f, Option<Plane>) {
    let alpha = match alpha {
        Some(a) if a.data.iter().any(|&v| v < 1.0) => a,
        a => return (resize(&image, width, height, filter), a.map(|a| resize(&a, width, height, filter))),
    };
    for (pixel, &coverage) in image.data.iter_mut().zip(&alpha.data) {
        *pixel = pixel.map(|c| c * coverage);
    }
    let mut image = resize(&image, width, height, filter);
    let mut alpha = resize(&alpha, width, height, filter);
    for (pixel, coverage) in image.data.iter_mut().zip(&mut alpha.data) {
        if coverage.is_finite() && *coverage >= 1.0 / 1024.0 {
            // Negative filter weights can push a channel below zero at low coverage.
            *pixel = pixel.map(|c| (c / *coverage).max(0.0));
        }
        *coverage = if coverage.is_finite() { coverage.clamp(0.0, 1.0) } else { 0.0 };
    }
    (image, Some(alpha))
}

fn to_rgb_passthrough(raw: &Raw, ch: usize) -> Rgb32f {
    let gray = raw.model == Model::Gray;
    let mut img = Rgb32f::new(raw.width, raw.height);
    par_rows(&mut img.data, raw.width, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let i = (y * raw.width + x) * ch;
            *o = if gray {
                let v = raw.buf.norm(i);
                [v, v, v]
            } else {
                [raw.buf.norm(i), raw.buf.norm(i + 1), raw.buf.norm(i + 2)]
            };
        }
    });
    img
}

/// Per-channel linearization via LUTs (8/16-bit) or direct evaluation (float).
fn linearize(raw: &Raw, ch: usize, trc: &[Trc; 3], preview: Option<(usize, usize, Filter)>) -> Rgb32f {
    let gray = raw.model == Model::Gray;
    let w = raw.width;
    match &raw.buf {
        Buf::U8(v) => {
            let luts: Vec<Vec<f32>> = trc.iter().map(|t| t.lut8()).collect();
            let fill = |y: usize, row: &mut [[f32; 3]]| {
                for (x, o) in row.iter_mut().enumerate() {
                    let i = (y * w + x) * ch;
                    *o = if gray {
                        let l = luts[1][v[i] as usize];
                        [l, l, l]
                    } else {
                        [luts[0][v[i] as usize], luts[1][v[i + 1] as usize], luts[2][v[i + 2] as usize]]
                    };
                }
            };
            if let Some((tw, th, filter)) = preview {
                return lightcraft_raster::resample::downsample_rows((w, raw.height), (tw, th), filter, fill);
            }
            let mut img = Rgb32f::new(w, raw.height);
            par_rows(&mut img.data, w, fill);
            img
        }
        Buf::U16(v) => {
            let mut img = Rgb32f::new(w, raw.height);
            let same = trc[0] == trc[1] && trc[1] == trc[2];
            let l0 = trc[1].lut16();
            let (l1, l2) = if same || gray { (None, None) } else { (Some(trc[0].lut16()), Some(trc[2].lut16())) };
            let lr = l1.as_ref().unwrap_or(&l0);
            let lb = l2.as_ref().unwrap_or(&l0);
            par_rows(&mut img.data, w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let i = (y * w + x) * ch;
                    *o = if gray {
                        let l = l0[v[i] as usize];
                        [l, l, l]
                    } else {
                        [lr[v[i] as usize], l0[v[i + 1] as usize], lb[v[i + 2] as usize]]
                    };
                }
            });
            img
        }
        Buf::F32(v) => {
            let mut img = Rgb32f::new(w, raw.height);
            let lin = trc.iter().all(|t| t.is_linear());
            par_rows(&mut img.data, w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let i = (y * w + x) * ch;
                    let s = |c: usize| normalize_float(v[i + c]);
                    *o = if gray {
                        let l = if lin { s(0) } else { trc[1].to_linear(s(0)) };
                        [l, l, l]
                    } else if lin {
                        [s(0), s(1), s(2)]
                    } else {
                        [trc[0].to_linear(s(0)), trc[1].to_linear(s(1)), trc[2].to_linear(s(2))]
                    };
                }
            });
            img
        }
    }
}

fn device_samples(raw: &Raw, ch: usize, n_color: usize) -> Vec<f32> {
    let n = raw.width * raw.height;
    let mut out = Vec::with_capacity(n * n_color);
    for p in 0..n {
        for c in 0..n_color {
            out.push(raw.buf.norm(p * ch + c).clamp(0.0, 1.0));
        }
    }
    out
}

fn from_vec(w: usize, h: usize, data: Vec<[f32; 3]>) -> Rgb32f {
    Rgb32f { width: w, height: h, data }
}

fn rgb_or_gray(
    raw: &Raw,
    ch: usize,
    meta: &Meta,
    info: Option<&icc::IccInfo>,
    float: bool,
    preview: Option<(usize, usize, Filter)>,
) -> (Rgb32f, SourceSpace) {
    let gray = raw.model == Model::Gray;
    let convert = |trc: &[Trc; 3]| linearize(raw, ch, trc, preview);
    if let (Some(bytes), Some(info)) = (meta.icc.as_deref(), info) {
        match (&info.kind, gray) {
            (IccKind::MatrixTrc { to_xyz_d50, trc }, false) => {
                let space = SourceSpace { named: info.named, to_xyz_d50: *to_xyz_d50, trc: Some(trc.clone()), origin: SpaceOrigin::IccMatrixTrc };
                return (convert(trc), space);
            }
            (IccKind::MatrixTrc { to_xyz_d50, trc }, true) => {
                // Gray data with an RGB profile: neutral axis only needs the green curve.
                let t = [trc[1].clone(), trc[1].clone(), trc[1].clone()];
                let space = SourceSpace { named: info.named, to_xyz_d50: *to_xyz_d50, trc: Some(t.clone()), origin: SpaceOrigin::IccMatrixTrc };
                return (convert(&t), space);
            }
            (IccKind::Gray { trc }, true) => {
                let t = [trc.clone(), trc.clone(), trc.clone()];
                let mut space = SourceSpace::named(NamedSpace::Srgb, SpaceOrigin::IccMatrixTrc);
                space.trc = Some(t.clone());
                return (convert(&t), space);
            }
            (IccKind::NeedsCms, _) if converted_by_cms(info, gray) => {
                let nc = raw.model.channels();
                let samples = device_samples(raw, ch, nc);
                if let Some(px) = icc::cms_to_linear_rec2020(bytes, &samples, nc) {
                    let mut s = SourceSpace::named(NamedSpace::Rec2020, SpaceOrigin::IccCms);
                    s.trc = None;
                    return (from_vec(raw.width, raw.height, px), s);
                }
            }
            _ => {}
        }
    }
    if meta.icc.is_some() || meta.icc_invalid {
        // Present but unusable (malformed, mismatched model, CMS failure): assume sRGB.
        let s = SourceSpace::named(NamedSpace::Srgb, SpaceOrigin::IccUnsupported);
        let t = NamedSpace::Srgb.trc();
        return (convert(&[t.clone(), t.clone(), t]), s);
    }
    if let Some(h) = &meta.hint {
        let t = h.trc.clone().unwrap_or([Trc::Srgb, Trc::Srgb, Trc::Srgb]);
        return (convert(&t), h.clone());
    }
    let adobe = meta.exif.as_deref().map(exif::summarize).is_some_and(|s| s.adobe_rgb_hint);
    let mut s = if adobe {
        SourceSpace::named(NamedSpace::AdobeRgb, SpaceOrigin::Container)
    } else {
        SourceSpace::named(NamedSpace::Srgb, SpaceOrigin::Untagged)
    };
    if float {
        // Untagged float data is conventionally scene-linear.
        s.trc = Some([Trc::Linear, Trc::Linear, Trc::Linear]);
    }
    let t = s.trc.clone().unwrap_or([Trc::Srgb, Trc::Srgb, Trc::Srgb]);
    (convert(&t), s)
}

fn cmyk(raw: &Raw, ch: usize, icc_bytes: Option<&[u8]>, info: Option<&icc::IccInfo>, icc_invalid: bool) -> (Rgb32f, SourceSpace) {
    let samples = device_samples(raw, ch, 4);
    if let (Some(bytes), Some(info)) = (icc_bytes, info)
        && info.model == IccColorModel::Cmyk
        && let Some(px) = icc::cms_to_linear_rec2020(bytes, &samples, 4)
    {
        let mut s = SourceSpace::named(NamedSpace::Rec2020, SpaceOrigin::IccCms);
        s.trc = None;
        return (from_vec(raw.width, raw.height, px), s);
    }
    // Naive: RGB = (1 - C)(1 - K) … treated as sRGB-encoded.
    let px = samples
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            let k = 1.0 - c[3];
            [(1.0 - c[0]) * k, (1.0 - c[1]) * k, (1.0 - c[2]) * k].map(lightcraft_color::transfer::srgb_to_linear)
        })
        .collect();
    let origin = if icc_bytes.is_some() || icc_invalid { SpaceOrigin::IccUnsupported } else { SpaceOrigin::Naive };
    (from_vec(raw.width, raw.height, px), SourceSpace::named(NamedSpace::Srgb, origin))
}
