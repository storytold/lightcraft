//! The monitor profile (`app.displayProfile`): previews shown on a wide-gamut or calibrated
//! display through its ICC profile.
//!
//! The frontend holds the profile in use (Settings ▸ Display, the UI command `app.displayProfile`).
//! With a profile, the loupe renders into the display's own primaries
//! ([`RenderJob::with_display`](crate::media::RenderJob::with_display)) and everything else made
//! for sRGB (thumbnails, cached previews, embedded camera JPEGs) is converted to it
//! ([`present`]). Histograms and the preview caches stay sRGB, and exports never use it.

pub use lightcraft_codecs::display::DisplayKind;
use lightcraft_codecs::display::{DisplayProfile, MAX_PROFILE_BYTES};
use lightcraft_pipeline::DisplaySpace;
use lightcraft_raster::{Histogram, Rgba8};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::media::RenderResult;

/// A loaded display profile: its transforms and the pipeline target.
#[derive(Debug)]
pub struct Display {
    /// The file it came from.
    pub path: String,
    pub profile: DisplayProfile,
    pub space: DisplaySpace,
}

impl Display {
    /// Load the ICC profile at `path`.
    pub fn load(path: &str) -> Result<Display, String> {
        let path = path.trim();
        crate::file_access::check_read(path)?;
        let bytes = crate::read_file::read_regular(path, MAX_PROFILE_BYTES as u64).map_err(|e| format!("{path}: {e} (an ICC profile)"))?;
        Display::from_bytes(path, &bytes)
    }

    pub fn from_bytes(path: &str, bytes: &[u8]) -> Result<Display, String> {
        let profile = DisplayProfile::from_icc(bytes).map_err(|e| format!("{path}: {e}"))?;
        let space = DisplaySpace::new(profile.to_rec2020, profile.id).ok_or_else(|| format!("{path}: the profile's primaries are degenerate"))?;
        Ok(Display { path: path.to_string(), profile, space })
    }

    pub fn id(&self) -> u64 {
        self.profile.id
    }

    /// Load the profile at `path` (`""`: none, the display is treated as sRGB).
    pub fn load_opt(path: &str) -> Result<Option<Arc<Display>>, String> {
        if path.trim().is_empty() { Ok(None) } else { Display::load(path).map(|d| Some(Arc::new(d))) }
    }

    /// For `app.displayProfile` and Settings: path, description, kind, primaries (xy).
    pub fn describe(&self) -> Value {
        let to_xyz = lightcraft_color::REC2020.to_xyz().mul(&self.profile.to_rec2020).0;
        let xy = |c: usize| {
            let (x, y, z) = (to_xyz[0][c], to_xyz[1][c], to_xyz[2][c]);
            let s = x + y + z;
            if s.abs() < 1e-12 { json!([0.0, 0.0]) } else { json!([round4(x / s), round4(y / s)]) }
        };
        json!({
            "path": self.path,
            "description": self.profile.description,
            "kind": self.profile.kind.label(),
            "primaries": {"red": xy(0), "green": xy(1), "blue": xy(2)},
        })
    }
}

fn round4(v: f64) -> f64 {
    (v * 1e4).round() / 1e4
}

/// Make `r` ready for `display`: an sRGB image (thumbnail, cached preview, camera JPEG) is
/// converted to the display's values. A render made for the display (see
/// [`RenderJob::with_display`](crate::media::RenderJob::with_display)) is already.
pub fn present(r: &mut RenderResult, display: &Display) {
    if r.display.is_some() {
        return;
    }
    if let Ok(rendered) = &mut r.rendered {
        match display.profile.from_srgb(&mut rendered.image) {
            Ok(()) => r.display = Some(display.id()),
            Err(e) => log::warn!("display profile: {e}"),
        }
    }
}

/// A render into `display`'s primaries (sRGB curve) → in place, the display's device values; and
/// its sRGB histogram, plus (`full_srgb`: for the cached view preview) its whole sRGB version.
/// The histogram samples the same pixels [`Histogram::of_srgb8`] would, so only those are
/// converted when the sRGB image itself isn't needed (slider drags).
pub(crate) fn finish_render(image: &mut Rgba8, display: &Display, full_srgb: bool) -> (Option<Rgba8>, Option<Histogram>) {
    let warn = |e: String| log::warn!("display profile: {e}");
    let (srgb, histogram) = if full_srgb {
        let srgb = display.profile.to_srgb(image).map_err(warn).ok();
        let h = srgb.as_ref().map(Histogram::of_srgb8);
        (srgb, h)
    } else {
        let sample = histogram_sample(image);
        (None, display.profile.to_srgb(&sample).map_err(warn).ok().map(|s| Histogram::of_srgb8(&s)))
    };
    if let Err(e) = display.profile.correct(image) {
        warn(e);
    }
    (srgb, histogram)
}

/// The pixels [`Histogram::of_srgb8`] reads (at most ~1 MP, a regular grid), as an image of
/// their own (which it then reads whole).
fn histogram_sample(img: &Rgba8) -> Rgba8 {
    let step = ((img.len() as f64 / 1_000_000.0).sqrt().ceil() as usize).max(1);
    if step == 1 {
        return img.clone();
    }
    let (w, h) = (img.width.div_ceil(step), img.height.div_ceil(step));
    let mut data = Vec::with_capacity(w * h);
    for y in (0..img.height).step_by(step) {
        for x in (0..img.width).step_by(step) {
            data.push(img.get(x, y));
        }
    }
    Rgba8 { width: w, height: h, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p3() -> Display {
        Display::from_bytes("p3.icc", &lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::DisplayP3)).unwrap()
    }

    fn picture(w: usize, h: usize) -> Rgba8 {
        Rgba8 { width: w, height: h, data: (0..w * h).map(|i| [(i * 7 % 256) as u8, (i * 13 % 256) as u8, (i * 29 % 256) as u8, 255]).collect() }
    }

    /// The sampled histogram of a drag render is exactly the histogram of the whole sRGB image.
    #[test]
    fn sampled_histogram_matches_the_full_one() {
        let d = p3();
        for (w, h) in [(40, 30), (1500, 1100), (2561, 1709)] {
            let img = picture(w, h);
            let (mut a, mut b) = (img.clone(), img.clone());
            let (srgb, full) = finish_render(&mut a, &d, true);
            let (none, sampled) = finish_render(&mut b, &d, false);
            assert!(srgb.is_some() && none.is_none());
            assert_eq!(full.unwrap(), sampled.unwrap(), "{w}x{h}");
            assert_eq!(a, b);
        }
    }

    #[test]
    fn on_screen_overlay_keeps_pixels_and_tracks_display_switches() {
        use lightcraft_codecs::{NamedSpace, icc};
        use lightcraft_pipeline::Overlay;

        let mut session = crate::Session::with_demo();
        let id = session.visible_cloned()[0];
        let job = session.loupe_job(id, 64, 48, true).unwrap().draft().with_overlay(Overlay::ClipShadows);
        let mut ids = Vec::new();
        for space in [NamedSpace::DisplayP3, NamedSpace::AdobeRgb] {
            let display = Arc::new(Display::from_bytes("monitor.icc", &icc::write_named(space)).unwrap());
            let job = job.clone().with_display(Some(display.clone()));
            let want = job.clone().run().rendered.unwrap();
            let result = job.on_screen().run();
            assert!(result.frame.is_none(), "overlays need the pixel path");
            assert_eq!(result.display, Some(display.id()));
            let got = result.rendered.unwrap();
            assert_eq!(got.image.data, want.image.data);
            assert_eq!(got.histogram, want.histogram);
            ids.push(result.display);
        }
        assert_ne!(ids[0], ids[1]);
    }

    /// Alt-drag previews on a profiled display (issue #937): the histogram stays the photo's (not
    /// the preview's), and the clipping view is tested and drawn in sRGB, so it stays black and white.
    #[test]
    fn diagnostic_views_keep_the_photos_histogram() {
        use lightcraft_pipeline::Overlay;
        let mut session = crate::Session::with_demo();
        let id = session.visible_cloned()[0];
        let d = std::sync::Arc::new(p3());
        let mut run = |o| session.loupe_job(id, 320, 240, true).unwrap().with_display(Some(d.clone())).with_overlay(o).run().rendered.unwrap();
        let plain = run(Overlay::None);
        let clip = run(Overlay::ClipShadows);
        let (a, b) = (plain.histogram.mean_luma(), clip.histogram.mean_luma());
        assert!((a - b).abs() < 0.02, "the photo's histogram: {a} vs {b}");
        let px = &clip.image.data;
        // (the profile may round white to 254)
        let binary = px.iter().filter(|p| p[..3].iter().all(|v| *v <= 2 || *v >= 253)).count();
        assert!(binary as f64 > 0.99 * px.len() as f64, "{binary} of {}", px.len());
    }

    /// Alt-drag on a Color Mixer slider on a profiled display: the band's range is classified from sRGB
    /// values (its weights follow the mixer's hue bands), so, like the clipping views, it is drawn in
    /// sRGB and converted for the display, not classified from the display's own primaries.
    #[test]
    fn a_colour_mixer_range_is_drawn_in_srgb_then_converted_for_the_display() {
        use lightcraft_pipeline::Overlay;
        // between the Orange and Yellow bands, where the weights change quickly
        // with hue, so reading the colour in the wrong primaries shows
        let (w, h) = (24usize, 16usize);
        let data = vec![[255, 168, 0, 255]; w * h];
        let png =
            lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&Rgba8 { width: w, height: h, data }), &Default::default()).unwrap();
        let dir = std::env::temp_dir().join(format!("lc-mixer-display-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("amber.png");
        std::fs::write(&path, png).unwrap();
        let mut session = crate::Session::new().with_fs();
        session.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = session.visible_cloned()[0];
        let d = std::sync::Arc::new(p3());
        let overlay = Overlay::MixerBand { band: 1, sat: false };
        let job = session.loupe_job(id, 24, 16, true).unwrap();
        let plain = job.clone().run().rendered.unwrap();
        let mut preview = job.with_overlay(overlay);
        std::sync::Arc::make_mut(&mut preview.settings).mixer.orange.hue = 80.0;
        let mut srgb = preview.clone().run().rendered.unwrap().image;
        let shown = preview.with_display(Some(d.clone())).run().rendered.unwrap();
        assert_eq!(shown.histogram, plain.histogram, "the histogram precedes both the band's edit and the grey overlay");
        let at = srgb.data[w * 8 + 12];
        assert!(at[2] > 40 && at[2] < 200, "the overlay ran: the amber is part in colour, part grey: {at:?}");
        d.profile.from_srgb(&mut srgb).unwrap();
        let (a, b) = (srgb.data[w * 8 + 12], shown.image.data[w * 8 + 12]);
        assert!((0..3).all(|c| a[c].abs_diff(b[c]) <= 2), "classified in sRGB, then converted: {a:?} vs {b:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_reports_and_rejects() {
        let dir = std::env::temp_dir().join(format!("lightcraft-display-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("p3.icc");
        std::fs::write(&good, lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::DisplayP3)).unwrap();
        let bad = dir.join("bad.icc");
        std::fs::write(&bad, b"not a profile").unwrap();

        let d = Display::load_opt(&good.to_string_lossy()).unwrap().unwrap();
        let r = d.describe();
        assert_eq!(r["kind"], "matrix");
        assert_eq!(r["description"], "Display P3");
        let red = r["primaries"]["red"].as_array().unwrap();
        assert!((red[0].as_f64().unwrap() - 0.68).abs() < 2e-3 && (red[1].as_f64().unwrap() - 0.32).abs() < 2e-3, "{r}");
        // A trailing non-breaking space distinguishes two valid filenames.
        let exact = dir.join("p3.icc\u{a0}");
        std::fs::write(&exact, lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::AdobeRgb)).unwrap();
        let other = Display::load_opt(&exact.to_string_lossy()).unwrap().unwrap();
        assert_ne!(other.id(), d.id());
        assert_eq!(other.path, exact.to_string_lossy());
        assert!(Display::load_opt("  ").unwrap().is_none());
        let e = Display::load(&bad.to_string_lossy()).unwrap_err();
        assert!(e.contains("not a valid ICC profile"), "{e}");
        assert!(Display::load(&dir.join("missing.icc").to_string_lossy()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
