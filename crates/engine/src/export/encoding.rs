use super::options::{ExportFormat, MetadataPolicy, SharpenAmount, SharpenFor};
use super::watermark::{Watermark, draw_watermark, draw_watermark_deep_over};
use super::{
    ChromaSubsampling, DateTime, DeepImage, DeepSamples, EncodeImage, EncodeMeta, ExportOptions, Gps, Metadata, NamedSpace, OutputDepth, OutputSpace,
    Plane, Rgba8, Samples, encode, icc,
};
use std::borrow::Cow;

/// Output sharpening of an 8-bit image: an unsharp mask on its luma ([`unsharp`]).
pub fn output_sharpen(img: &mut Rgba8, target: SharpenFor, amount: SharpenAmount) {
    let load = |p: &[u8; 4]| [p[0] as f32, p[1] as f32, p[2] as f32];
    unsharp(&mut img.data, img.width, img.height, target, amount, load, |p, v| {
        for c in 0..3 {
            p[c] = v[c].round().clamp(0.0, 255.0) as u8;
        }
    });
}

/// [`output_sharpen`] on a high-bit-depth image (float images are sharpened in linear light).
pub fn output_sharpen_deep(img: &mut DeepImage, target: SharpenFor, amount: SharpenAmount) {
    let (w, h) = (img.width, img.height);
    match &mut img.samples {
        DeepSamples::U16(v) => {
            let load = |p: &[u16; 3]| p.map(|x| x as f32);
            unsharp(v.as_chunks_mut::<3>().0, w, h, target, amount, load, |p, v| *p = v.map(|s| s.round().clamp(0.0, 65535.0) as u16));
        }
        DeepSamples::F32(v) => {
            // A NaN or infinite sample would poison its neighbours' blur and local range; treat it as black.
            let load = |p: &[f32; 3]| p.map(|x| if x.is_finite() { x } else { 0.0 });
            unsharp(v.as_chunks_mut::<3>().0, w, h, target, amount, load, |p, v| *p = v.map(|s| s.max(0.0)));
        }
    }
}

/// Whether output sharpening for `target` changes a `w × h` image ([`unsharp`] leaves it as it is otherwise).
fn sharpens(w: usize, h: usize, target: SharpenFor) -> bool {
    target != SharpenFor::None && w >= 3 && h >= 3
}

/// How far a sharpened pixel may pass the darkest and lightest of its 3×3 neighbours, as a share
/// of their difference: enough for crisp edges, too little for the light and dark rims (halos)
/// a plain unsharp mask draws along strong edges.
pub(super) const SHARPEN_OVERSHOOT: f32 = 0.1;

/// Rows [`unsharp`] sharpens at a time: about 50 MB of `Line`s for a 6000 pixel wide image. Shorter bands are
/// slower on a busy machine, as every band waits twice for all its rows.
pub(super) const SHARPEN_BAND: usize = 512;

/// Sharpen `px` (`w × h`) in place, reading and writing pixels as RGB with `load` and `store`: an
/// unsharp mask at the output's own pixel scale (a Gaussian of radius `sigma` output pixels), on luma
/// only (no colour fringes), with its overshoot past the local range limited ([`SHARPEN_OVERSHOOT`]).
/// Print media blur more than a screen and get a wider, stronger mask. The values may be on any scale.
///
/// Works down the image a band of [`SHARPEN_BAND`] rows at a time, so its memory does not grow with the height.
fn unsharp<P: Send + Sync>(
    px: &mut [P],
    w: usize,
    h: usize,
    target: SharpenFor,
    amount: SharpenAmount,
    load: impl Fn(&P) -> [f32; 3] + Sync + Send,
    store: impl Fn(&mut P, [f32; 3]) + Sync + Send,
) {
    if !sharpens(w, h, target) {
        return;
    }
    let (sigma, base) = match target {
        SharpenFor::None => return,
        SharpenFor::Screen => (0.7f32, 0.65f32),
        SharpenFor::Glossy => (0.8, 0.85),
        SharpenFor::Matte => (1.0, 1.05),
    };
    let k = base
        * match amount {
            SharpenAmount::Low => 0.5,
            SharpenAmount::Standard => 1.0,
            SharpenAmount::High => 1.6,
        };
    let r = (3.0 * sigma).ceil() as usize;
    let taps: Vec<f32> = (-(r as isize)..=r as isize).map(|d| (-((d * d) as f32) / (2.0 * sigma * sigma)).exp()).collect();
    let norm: f32 = taps.iter().sum();
    let taps: Vec<f32> = taps.iter().map(|t| t / norm).collect();

    // The band's rows and `r` more on either side, edges repeated: `lines` row `i` is image row `y0 + i - r`.
    let len = (SHARPEN_BAND.min(h) + 2 * r) * w;
    let mut lines = vec![Line::default(); len];
    for y0 in (0..h).step_by(SHARPEN_BAND) {
        let band = SHARPEN_BAND.min(h - y0);
        // The rows shared with the band above come from `lines`: that band has overwritten some of them in `px`.
        let kept = if y0 == 0 { 0 } else { 2 * r };
        lines.copy_within(len - kept * w.., 0);
        let src = &*px;
        lightcraft_raster::par_rows(&mut lines[kept * w..(band + 2 * r) * w], w, |i, line| {
            let y = (y0 + kept + i).saturating_sub(r).min(h - 1);
            filter_line(&src[y * w..][..w], line, &taps, &load);
        });
        lightcraft_raster::par_rows(&mut px[y0 * w..][..band * w], w, |i, row| {
            for (x, p) in row.iter_mut().enumerate() {
                let at = |j: usize| &lines[(i + j) * w + x];
                let blur = taps.iter().enumerate().fold(0.0, |acc, (j, t)| acc + at(j).blur * t);
                let lo = (r - 1..=r + 1).fold(f32::INFINITY, |acc, j| acc.min(at(j).lo));
                let hi = (r - 1..=r + 1).fold(f32::NEG_INFINITY, |acc, j| acc.max(at(j).hi));
                let (y, margin) = (at(r).luma, (hi - lo) * SHARPEN_OVERSHOOT);
                // max/min rather than clamp: never panics, even on bounds a non-finite input left inverted or NaN.
                let sharp = (y + (y - blur) * k).max(lo - margin).min(hi + margin);
                let rgb = load(p).map(|v| v + sharp - y);
                store(p, rgb);
            }
        });
    }
}

/// A pixel's luma, and the blur and range of the luma along its row.
#[derive(Clone, Copy, Default)]
struct Line {
    luma: f32,
    blur: f32,
    lo: f32,
    hi: f32,
}

/// The horizontal pass of [`unsharp`] over one row, edges repeated.
fn filter_line<P>(src: &[P], line: &mut [Line], taps: &[f32], load: impl Fn(&P) -> [f32; 3]) {
    for (l, p) in line.iter_mut().zip(src) {
        let p = load(p);
        l.luma = 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2];
    }
    let (r, last) = (taps.len() / 2, src.len() - 1);
    for x in 0..src.len() {
        // The luma `j - r` pixels along.
        let at = |j: usize| line[(x + j).saturating_sub(r).min(last)].luma;
        let blur = taps.iter().enumerate().fold(0.0, |acc, (j, t)| acc + at(j) * t);
        let lo = (r - 1..=r + 1).fold(f32::INFINITY, |acc, j| acc.min(at(j)));
        let hi = (r - 1..=r + 1).fold(f32::NEG_INFINITY, |acc, j| acc.max(at(j)));
        line[x] = Line { luma: line[x].luma, blur, lo, hi };
    }
}

/// Encode a rendered display-referred image according to `o` (its pixels must already be in
/// `o.effective_space()`). Resizing to `long_edge` is the
/// caller's job (render at that size); sharpening is applied here.
pub fn encode_image(img: &Rgba8, o: &ExportOptions) -> Result<Vec<u8>, String> {
    encode_with_metadata(img, o, None)
}

/// Like [`encode_image`], embedding `meta` (already filtered by the policy) as EXIF + XMP.
pub fn encode_with_metadata(img: &Rgba8, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    encode_8bit(img, o, meta).map(|(bytes, _)| bytes)
}

/// [`encode_with_metadata`], with the JPEG quality a file-size limit settled on (None without one).
fn encode_8bit(img: &Rgba8, o: &ExportOptions, meta: Option<&Metadata>) -> Result<(Vec<u8>, Option<u8>), String> {
    let img = finish_8bit(img, o);
    let space = o.effective_space();
    let profile = icc::write_named(named_space(space));
    let exif = meta.map(lightcraft_meta::write_exif);
    let xmp = meta.map(|m| lightcraft_meta::write_xmp(m, None));
    let meta = EncodeMeta { icc: Some(&profile), exif: exif.as_deref(), xmp: xmp.as_deref(), ppi: Some(o.ppi) };
    // Opaque photo exports need no alpha channel (#1670). Keep real transparency for
    // callers of this encoder, and leave unrelated formats on their existing path.
    let rgb: Option<Vec<u8>> = (matches!(o.format, ExportFormat::Png | ExportFormat::Tiff | ExportFormat::Webp)
        && img.data.iter().all(|p| p.last() == Some(&255)))
    .then(|| img.data.iter().flat_map(|p| p.iter().take(3).copied()).collect());
    let e = match &rgb {
        Some(data) => EncodeImage::new(img.width as u32, img.height as u32, 3, Samples::U8(data)),
        None => EncodeImage::rgba8(&img),
    };
    let r = match o.format {
        ExportFormat::Jpeg => {
            // 4:4:4 normally; 4:2:0 when targeting a file size (much smaller at equal visual quality).
            let sub = if o.limit_kb.is_some() { ChromaSubsampling::S420 } else { ChromaSubsampling::S444 };
            return encode_with_limit(o, |q| encode::encode_jpeg(&e, q, sub, &meta));
        }
        ExportFormat::Png => encode::encode_png_with(&e, &meta, o.png_compression),
        ExportFormat::Tiff => encode::encode_tiff(&e, o.tiff_compression, &meta),
        ExportFormat::Psd => encode::encode_psd(&e, &meta),
        ExportFormat::Webp => encode::encode_webp_lossless(&e, &meta),
        ExportFormat::Avif => encode::encode_avif(&e, o.quality, 8, &meta),
        ExportFormat::Heic => return encode_with_limit(o, |q| encode::encode_heic(&e, q, &meta)),
        ExportFormat::Jxl => lightcraft_codecs::encode_jxl(&e, &o.jxl(space, false), &meta),
        f @ (ExportFormat::Original | ExportFormat::Dng) => return Err(format!("{f:?} export does not encode pixels")),
        ExportFormat::RenderedDng => return Err("Render to DNG needs a float render".into()),
    };
    r.map(|bytes| (bytes, None)).map_err(|e| e.to_string())
}

/// Apply the same file-size policy to ordinary JPEGs, complete HDR gain map JPEGs and HEICs: the file and,
/// with `o.limit_kb`, the quality it was written at: a bisection up to `o.quality` for the highest
/// that fits. It assumes the size grows with the quality, which holds but for slight dips (a few
/// bytes, up to about 24 in measurements), so the result can be a little below the true highest. The
/// quality returned is always that of the file returned.
fn encode_with_limit(o: &ExportOptions, encode: impl Fn(u8) -> lightcraft_codecs::Result<Vec<u8>>) -> Result<(Vec<u8>, Option<u8>), String> {
    let Some(kb) = o.limit_kb else { return encode(o.quality).map(|b| (b, None)).map_err(|e| e.to_string()) };
    let limit = u64::from(kb) * 1024;
    let (mut lo, mut hi) = (1u8, o.quality.min(100));
    let mut best = None;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let b = encode(mid).map_err(|e| e.to_string())?;
        if b.len() as u64 <= limit {
            best = Some((b, Some(mid)));
            lo = mid + 1;
        } else if mid == 1 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    best.ok_or_else(|| format!("cannot fit within {kb} KB"))
}

/// Output sharpening and the watermark on an 8-bit render in `o.effective_space()`: the render itself when
/// there is neither (a copy is ~100 MB at 24 MP).
fn finish_8bit<'a>(img: &'a Rgba8, o: &ExportOptions) -> Cow<'a, Rgba8> {
    if o.watermark.is_none() && !sharpens(img.width, img.height, o.sharpen) {
        return Cow::Borrowed(img);
    }
    let mut img = img.clone();
    finish_8bit_in_place(&mut img, o, None);
    Cow::Owned(img)
}

/// Apply the same sharpening and watermark to an owned image. Clipboard renders
/// supply the graphic they validated before starting the job.
pub(super) fn finish_8bit_in_place(img: &mut Rgba8, o: &ExportOptions, logo: Option<&Rgba8>) {
    output_sharpen(img, o.sharpen, o.sharpen_amount);
    let space = o.effective_space();
    if let Some(wm) = &o.watermark {
        let wm = Watermark { color: srgb8_in(space, wm.color), target: Some(space), ..wm.clone() };
        if let Some(logo) = logo {
            super::watermark::draw_logo(img, &wm, logo);
        } else {
            draw_watermark(img, &wm);
        }
    }
}

/// Output sharpening and the watermark on a high-bit-depth render (the render itself when there is neither).
/// A watermark also updates the straight alpha plane when one is present.
fn finish_deep<'a>(img: &'a DeepImage, alpha: Option<&mut Plane>, o: &ExportOptions) -> Cow<'a, DeepImage> {
    if o.watermark.is_none() && !sharpens(img.width, img.height, o.sharpen) {
        return Cow::Borrowed(img);
    }
    let mut img = img.clone();
    output_sharpen_deep(&mut img, o.sharpen, o.sharpen_amount);
    if let Some(wm) = &o.watermark {
        let wm = Watermark { color: srgb8_in(img.space, wm.color), target: Some(img.space), ..wm.clone() };
        draw_watermark_deep_over(&mut img, alpha, &wm);
    }
    Cow::Owned(img)
}

/// Encode an ISO 21496-1 gain map JPEG from the SDR rendition `sdr` (8-bit, in the output space)
/// and the HDR rendition `hdr` (float linear, same space and size). The gain map is measured
/// against the base as written, so its 8-bit rounding is handed back by the map.
pub fn encode_gain_map_jpeg(sdr: &Rgba8, hdr: &DeepImage, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    let o = ExportOptions { format: ExportFormat::Jpeg, ..o.clone() };
    encode_gain_map_with_quality(sdr, None, hdr, &o, meta).map(|(bytes, _)| bytes)
}

/// The gain map file of `o.format` (JPEG or HEIC), with the quality a file-size limit settled on (None without one).
/// `deep` is the SDR rendition at 16 bits, the base of a 10-bit HEIC; every other base is `sdr`.
pub(super) fn encode_gain_map_with_quality(
    sdr: &Rgba8,
    deep: Option<&DeepImage>,
    hdr: &DeepImage,
    o: &ExportOptions,
    meta: Option<&Metadata>,
) -> Result<(Vec<u8>, Option<u8>), String> {
    use lightcraft_codecs::gainmap;
    let space = o.effective_space();
    let trc = space.trc();
    // the base as the SDR export writes it: its samples, and the light they stand for
    let deep = deep.filter(|_| o.effective_depth() != OutputDepth::U8).map(|d| finish_deep(d, None, o));
    let deep = match deep.as_deref() {
        Some(DeepImage { width, height, samples: DeepSamples::U16(v), .. }) => Some((*width, *height, v)),
        _ => None,
    };
    let eight = deep.is_none().then(|| finish_8bit(sdr, o));
    let (base, sdr_lin, w, h): (EncodeImage, Vec<[f32; 3]>, usize, usize) = match (&eight, deep) {
        (_, Some((w, h, v))) => {
            let lin = v.as_chunks::<3>().0.iter().map(|p| p.map(|c| trc.decode(f32::from(c) / 65535.0))).collect();
            (EncodeImage::new(w as u32, h as u32, 3, Samples::U16(v)), lin, w, h)
        }
        (Some(img), None) => {
            let lin = img.data.iter().map(|p| [0, 1, 2].map(|c| trc.decode(p[c] as f32 / 255.0))).collect();
            (EncodeImage::rgba8(img), lin, img.width, img.height)
        }
        (None, None) => return Err("HDR export needs an SDR render".into()),
    };
    let hdr = finish_deep(hdr, None, o);
    let DeepSamples::F32(hv) = &hdr.samples else {
        return Err("HDR export needs a float HDR render".into());
    };
    if (hdr.width, hdr.height) != (w, h) || sdr_lin.len() < w * h || hv.len() < w * h * 3 {
        return Err("HDR and SDR renders differ in size".into());
    }
    let hdr_lin: &[[f32; 3]] = hv.as_chunks::<3>().0;
    let (map, gm) = gainmap::compute(&sdr_lin, hdr_lin, w, h, space.luma(), &gainmap::GainMapOptions::default()).map_err(|e| e.to_string())?;
    let profile = icc::write_named(named_space(space));
    let exif = meta.map(lightcraft_meta::write_exif);
    let xmp = meta.map(|m| lightcraft_meta::write_xmp(m, None));
    let em = EncodeMeta { icc: Some(&profile), exif: exif.as_deref(), xmp: xmp.as_deref(), ppi: Some(o.ppi) };
    if o.format == ExportFormat::Heic {
        return encode_with_limit(o, |q| encode::encode_heic_gain_map(&base, &map, &gm, q, &em));
    }
    let sub = if o.limit_kb.is_some() { ChromaSubsampling::S420 } else { ChromaSubsampling::S444 };
    encode_with_limit(o, |q| gainmap::encode_jpeg(&base, &map, &gm, q, sub, &em))
}

/// The codecs' name of an output space (for its ICC profile).
pub fn named_space(s: OutputSpace) -> NamedSpace {
    match s {
        OutputSpace::Srgb => NamedSpace::Srgb,
        OutputSpace::DisplayP3 => NamedSpace::DisplayP3,
        OutputSpace::AdobeRgb => NamedSpace::AdobeRgb,
        OutputSpace::ProPhoto => NamedSpace::ProPhoto,
        OutputSpace::Rec2020 => NamedSpace::Rec2020,
    }
}

/// An 8-bit sRGB colour expressed in `space` (encoded with its curve).
pub fn srgb8_in(space: OutputSpace, c: [u8; 3]) -> [u8; 3] {
    if space == OutputSpace::Srgb {
        return c;
    }
    let lin = c.map(lightcraft_color::transfer::decode_srgb8);
    let m = lightcraft_color::SRGB.to_space(&space.rgb_space()).to_f32();
    let t = space.trc();
    std::array::from_fn(|i| {
        let v = m[i][0] * lin[0] + m[i][1] * lin[1] + m[i][2] * lin[2];
        (t.encode(v) * 255.0 + 0.5) as u8
    })
}

/// Encode a render according to `o`: its high-bit-depth samples when it has them (16-bit PNG/TIFF,
/// 10-bit AVIF, 32-bit float linear TIFF), else its 8-bit image.
///
/// A render with alpha ([`lightcraft_pipeline::Rendered::alpha`]) keeps it in the formats that
/// can ([`ExportFormat::keeps_alpha`]) when it is not opaque everywhere (issue #2976).
pub fn encode_rendered(r: &lightcraft_pipeline::Rendered, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    encode_rendered_with_quality(r, o, meta).map(|(bytes, _)| bytes)
}

/// [`encode_rendered`], with the JPEG quality a file-size limit settled on (None without one).
pub(super) fn encode_rendered_with_quality(
    r: &lightcraft_pipeline::Rendered,
    o: &ExportOptions,
    meta: Option<&Metadata>,
) -> Result<(Vec<u8>, Option<u8>), String> {
    let alpha = r.alpha.as_ref().filter(|_| o.format.keeps_alpha() && !o.hdr_output());
    match &r.deep {
        Some(d) if o.effective_depth() != OutputDepth::U8 => encode_deep_with_alpha(d, alpha, o, meta),
        _ => match alpha {
            Some(a) => encode_8bit(&with_alpha(&r.image, a)?, o, meta),
            None => encode_8bit(&r.image, o, meta),
        },
    }
}

/// `img` with straight alpha `a` (its size) in its fourth channel.
fn with_alpha(img: &Rgba8, a: &Plane) -> Result<Rgba8, String> {
    if (a.width, a.height) != (img.width, img.height) || a.data.len() != img.data.len() {
        return Err("export: the transparency does not match the rendered image".into());
    }
    let mut out = img.clone();
    for (p, &av) in out.data.iter_mut().zip(&a.data) {
        p[3] = if av.is_finite() { (av.clamp(0.0, 1.0) * 255.0).round() as u8 } else { 255 };
    }
    Ok(out)
}

/// Encode a high-bit-depth image (see [`encode_rendered`]).
pub fn encode_deep(img: &DeepImage, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    encode_deep_with_alpha(img, None, o, meta).map(|(bytes, _)| bytes)
}

/// [`encode_deep`] keeping straight alpha `alpha` (the image's size) in PNG and TIFF when it is
/// not opaque everywhere. Also the quality a file-size limit settled on (HEIC only; None without one).
fn encode_deep_with_alpha(
    img: &DeepImage,
    alpha: Option<&Plane>,
    o: &ExportOptions,
    meta: Option<&Metadata>,
) -> Result<(Vec<u8>, Option<u8>), String> {
    let meta_src = meta;
    let mut alpha = match alpha {
        Some(a) if (a.width, a.height) != (img.width, img.height) || a.data.len() != img.width.saturating_mul(img.height) => {
            return Err("export: the transparency does not match the rendered image".into());
        }
        a => a.cloned(),
    };
    let img = finish_deep(img, alpha.as_mut(), o);
    let alpha = alpha.filter(|a| match img.samples {
        DeepSamples::U16(_) => a.data.iter().any(|&v| (v.clamp(0.0, 1.0) * 65535.0).round() < 65535.0),
        DeepSamples::F32(_) => a.data.iter().any(|&v| v < 1.0),
    });
    let profile = match img.samples {
        DeepSamples::F32(_) => icc::write_matrix_trc(&img.space.rgb_space(), &lightcraft_codecs::Trc::Linear),
        DeepSamples::U16(_) => icc::write_named(named_space(img.space)),
    };
    let exif = meta.map(lightcraft_meta::write_exif);
    let xmp = meta.map(|m| lightcraft_meta::write_xmp(m, None));
    let meta = EncodeMeta { icc: Some(&profile), exif: exif.as_deref(), xmp: xmp.as_deref(), ppi: Some(o.ppi) };
    let (w, h) = (img.width as u32, img.height as u32);
    // RGB plus the alpha as a fourth sample
    fn rgba<T: Copy>(v: &[T], a: &Plane, alpha: impl Fn(f32) -> T) -> Vec<T> {
        v.as_chunks::<3>()
            .0
            .iter()
            .zip(&a.data)
            .flat_map(|(p, &av)| [p[0], p[1], p[2], alpha(if av.is_finite() { av.clamp(0.0, 1.0) } else { 1.0 })])
            .collect()
    }
    let (rgba16, rgba32);
    let e = match (&img.samples, alpha.as_ref().filter(|_| matches!(o.format, ExportFormat::Png | ExportFormat::Tiff))) {
        (DeepSamples::U16(v), Some(a)) => {
            rgba16 = rgba(v, a, |av| (av * 65535.0).round() as u16);
            EncodeImage::new(w, h, 4, Samples::U16(&rgba16))
        }
        (DeepSamples::F32(v), Some(a)) => {
            rgba32 = rgba(v, a, |av| av);
            EncodeImage::new(w, h, 4, Samples::F32(&rgba32))
        }
        (DeepSamples::U16(v), None) => EncodeImage::new(w, h, 3, Samples::U16(v)),
        (DeepSamples::F32(v), None) => EncodeImage::new(w, h, 3, Samples::F32(v)),
    };
    let r = match (o.format, &img.samples) {
        (ExportFormat::Png, DeepSamples::F32(v)) if img.space == OutputSpace::Rec2020 => {
            lightcraft_codecs::encode_png_pq(w, h, v, &meta, o.png_compression)
        }
        (ExportFormat::Png, _) => encode::encode_png_with(&e, &meta, o.png_compression),
        (ExportFormat::Tiff, _) => encode::encode_tiff(&e, o.tiff_compression, &meta),
        (ExportFormat::Psd, _) => encode::encode_psd(&e, &meta),
        (ExportFormat::RenderedDng, DeepSamples::F32(v)) => {
            let m = meta_src.cloned().unwrap_or_default();
            return lightcraft_raw::write_rendered_dng(img.width, img.height, v, &img.space.rgb_space(), &m, xmp.clone())
                .map(|bytes| (bytes, None))
                .map_err(|e| e.to_string());
        }
        (ExportFormat::Avif, DeepSamples::F32(v)) if img.space == OutputSpace::Rec2020 => {
            lightcraft_codecs::encode_avif_hdr(w, h, v, o.quality, 8, &meta, o.hdr_transfer.codec())
        }
        (ExportFormat::Avif, _) => encode::encode_avif(&e, o.quality, 8, &meta),
        (ExportFormat::Heic, _) => return encode_with_limit(o, |q| encode::encode_heic(&e, q, &meta)),
        (ExportFormat::Jxl, DeepSamples::F32(_)) if img.space == OutputSpace::Rec2020 => {
            lightcraft_codecs::encode_jxl(&e, &o.jxl(img.space, true), &meta)
        }
        (ExportFormat::Jxl, DeepSamples::U16(_)) => lightcraft_codecs::encode_jxl(&e, &o.jxl(img.space, false), &meta),
        (f, _) => return Err(format!("{f:?} export is 8-bit only")),
    };
    r.map(|bytes| (bytes, None)).map_err(|e| e.to_string())
}

/// Whether the export of `photo` under `o` leaves out its location (GPS and place names).
/// (`photo` and `catalog` let library-level privacy rules add to the export option.)
pub fn removes_location(_photo: &lightcraft_catalog::Photo, _catalog: &lightcraft_catalog::Catalog, o: &ExportOptions) -> bool {
    o.remove_location
}

/// The metadata to embed for `photo` under `o.metadata` / `o.remove_location`. `None` = embed nothing.
/// `o.rights` replaces the rights fields (creator, notice, status, terms, URL) under every policy that embeds them.
/// Keywords follow the catalog's keyword list (`Catalog::export_keywords`).
pub fn export_metadata(photo: &lightcraft_catalog::Photo, catalog: &lightcraft_catalog::Catalog, o: &ExportOptions) -> Option<Metadata> {
    let m = &photo.meta;
    let text = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    // copyright info (also under "copyright only"): notice, creator, status, usage terms, info URL
    let mut out = Metadata {
        copyright: text(&m.copyright),
        copyright_marked: m.copyright_status.marked(),
        usage_terms: text(&m.usage_terms),
        copyright_url: text(&m.copyright_url),
        artist: text(&m.creator),
        software: Some("LightCraft".into()),
        ..Default::default()
    };
    if let Some(r) = &o.rights {
        r.apply(&mut out);
    }
    match o.metadata {
        MetadataPolicy::None => return None,
        MetadataPolicy::Copyright => return Some(out),
        MetadataPolicy::All | MetadataPolicy::AllExceptCamera => {}
    }
    // what was shot on film: the stock under both policies, the film camera and lens only where the camera is
    out.film.stock = text(&m.film_stock);
    out.title = text(&m.title);
    out.caption = text(&m.caption);
    out.alt_text = text(&m.alt_text);
    out.extended_description = text(&m.extended_description);
    if !o.remove_location {
        out.sublocation = text(&m.location);
        out.city = text(&m.city);
        out.state = text(&m.state);
        out.country = text(&m.country);
    }
    let keywords = catalog.export_keywords(&m.keywords);
    out.keywords = keywords.flat;
    out.hierarchical_keywords = keywords.hierarchical;
    out.capture_time = photo.captured.as_deref().and_then(DateTime::parse_iso);
    out.rating = (photo.rating > 0).then_some(photo.rating as i8);
    out.label = photo.label.map(|l| catalog.label_name(l));
    // Pixels are exported upright: orientation is baked in.
    out.orientation = Some(lightcraft_meta::Orientation::Normal);
    if !o.remove_location {
        out.gps = m.gps.map(|(latitude, longitude)| Gps { latitude, longitude, altitude: None });
    }
    if o.metadata == MetadataPolicy::All {
        // `camera` is maker and model together: Exif keeps them apart, and a photo from before
        // the maker was read keeps the whole string as its Model
        out.make = text(&m.make);
        out.model = text(m.camera.strip_prefix(m.make.as_str()).and_then(|rest| rest.strip_prefix(' ')).unwrap_or(&m.camera));
        out.lens_make = text(&m.lens_make);
        out.lens_model = text(&m.lens);
        out.focal_length = m.focal_mm.map(f64::from);
        out.f_number = m.aperture.map(f64::from);
        out.exposure_time = m.shutter_seconds();
        out.iso = m.iso;
        out.exposure_bias = m.exposure_bias.map(f64::from);
        out.film.camera = text(&m.film_camera);
        out.film.lens = text(&m.film_lens);
        // a format without XMP would lose the scanner with the substitution (nothing records it), so its Exif stays the scanner's
        if o.film_camera_as_exif && o.format.carries_xmp() {
            // the scanner (or the camera that copied the negative) goes to `lc:`, so the file still names it
            if let Some(camera) = text(&m.film_camera) {
                // a blank field is recorded as blank (`Some("")`), so a re-import does not read the film camera as the device
                (out.film.scan_camera, out.film.scan_make) = (Some(m.camera.trim().to_owned()), text(&m.make));
                (out.make, out.model) = (None, Some(camera));
            }
            if let Some(lens) = text(&m.film_lens) {
                (out.film.scan_lens, out.film.scan_lens_make) = (Some(m.lens.trim().to_owned()), text(&m.lens_make));
                (out.lens_make, out.lens_model) = (None, Some(lens));
            }
        }
    }
    Some(out)
}
