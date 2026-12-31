//! The non-destructive edit model of LightCraft.
//!
//! [`DevelopSettings`] is the complete description of a photo's look: pure, serializable data.
//! The pipeline evaluates it; the catalog stores it; presets, copy/paste, sync, versions and history
//! are operations on it. Numeric sliders are addressed by id through [`controls`].
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod controls;
pub mod presets;
pub mod segmask;
pub mod settings;

pub use controls::{CONTROLS, ControlSpec, KelvinScale, Section, Track};
pub use presets::{Preset, SettingsGroup, apply_partial, extract_groups, preset_settings};
pub use segmask::{SegMask, interning_grids, with_grid_interner};
pub use settings::*;

use serde_json::Value;

/// Maximum magnitudes reachable by rotating legal keystone slider values (vertical/horizontal in ±100,
/// rotate in ±10, KEYSTONE_MAX = 0.5 rad): ~111.36 and ~24.68°.
const ROTATED_KEYSTONE_LIMIT: f64 = 112.0;
const ROTATED_ROTATE_LIMIT: f64 = 25.0;

/// Restore finite `geometry.vertical`, `geometry.horizontal`, and `geometry.rotate` values from a
/// stored-settings JSON object within the envelope reachable by rotating legal slider values, so
/// Copy/Paste/Sync transfers preserve generated perspective corrections without loosening explicit
/// slider edits.
pub fn preserve_rotated_geometry(dst: &mut Geometry, geometry: &serde_json::Map<String, Value>) {
    if let Some(v) = geometry.get("vertical").and_then(Value::as_f64).filter(|v| v.is_finite()) {
        dst.vertical = v.clamp(-ROTATED_KEYSTONE_LIMIT, ROTATED_KEYSTONE_LIMIT);
    }
    if let Some(v) = geometry.get("horizontal").and_then(Value::as_f64).filter(|v| v.is_finite()) {
        dst.horizontal = v.clamp(-ROTATED_KEYSTONE_LIMIT, ROTATED_KEYSTONE_LIMIT);
    }
    if let Some(v) = geometry.get("rotate").and_then(Value::as_f64).filter(|v| v.is_finite()) {
        dst.rotate = v.clamp(-ROTATED_ROTATE_LIMIT, ROTATED_ROTATE_LIMIT);
    }
}

/// The settings sections behind an Edit-panel section (its eye switches them all off); none for an unknown panel.
pub fn panel_sections(panel: &str) -> &'static [Section] {
    match panel {
        "light" => &[Section::Light, Section::Curve],
        "color" => &[Section::Color, Section::Mixer, Section::BwMix, Section::Grading, Section::PointColor],
        "effects" => &[Section::Effects, Section::Vignette, Section::Grain],
        "detail" => &[Section::Detail],
        "optics" => &[Section::Optics],
        "lensBlur" => &[Section::LensBlur],
        "channelMixer" => &[Section::ChannelMixer],
        "calibration" => &[Section::Calibration],
        _ => &[],
    }
}

impl DevelopSettings {
    /// Settings for a freshly imported raw file (Lightroom applies capture sharpening and colour
    /// noise reduction by default to raw files).
    pub fn for_raw(as_shot_temp: f64, as_shot_tint: f64) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.wb.temp = as_shot_temp;
        s.wb.tint = as_shot_tint;
        s.detail.sharpen_amount = 40.0;
        s.detail.nr_color = 25.0;
        s.detail.nr_outliers = true;
        s
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn from_json(v: &Value) -> Result<DevelopSettings, serde_json::Error> {
        serde_json::from_value(v.clone())
    }

    /// [`Self::to_json`] with the defaults it leaves out stated explicitly, for JSON that is copied, merged, scaled
    /// or compared key by key (copy / paste, presets, Auto Sync): Remove Hot Pixels, AI Denoise, AI Defringe, Lens
    /// Blur (its bokeh shape included), and the channel mixer when it is the identity. A merge needs to see a default value when copying it must
    /// clear the target's setting, and a partial `channel_mixer` would otherwise zero the coefficients it doesn't name,
    /// a mix returning to the identity would not sync, and a preset applied at an amount would not find its base value
    /// (issue #2158). The stored JSON leaves these defaults out so existing settings keep their hashes. Glow is stated
    /// for the same reason.
    pub fn to_json_for_merge(&self) -> Value {
        let mut v = self.to_json();
        if let Some(effects) = v.get_mut("effects").and_then(Value::as_object_mut) {
            effects.insert("glow".into(), serde_json::to_value(self.effects.glow).unwrap_or(Value::Null));
        }
        if let Some(detail) = v.get_mut("detail").and_then(Value::as_object_mut) {
            detail.insert("nr_outliers".into(), Value::Bool(self.detail.nr_outliers));
        }
        if let Some(enhance) = v.get_mut("enhance").and_then(Value::as_object_mut) {
            enhance.entry("denoise_on").or_insert(Value::Null);
            enhance.entry("denoise_model").or_insert(Value::Null);
        }
        // AI Defringe's Amount and switch are left out at their defaults too: a paste from a photo without it must
        // switch it off
        if let Some(optics) = v.get_mut("optics").and_then(Value::as_object_mut) {
            optics.insert("ai_defringe".into(), Value::from(self.optics.ai_defringe));
            optics.insert("ai_defringe_on".into(), serde_json::json!(self.optics.ai_defringe_on));
        }
        // Lens Blur leaves out its Boost, Transition, focus mask, brushes, fixed shape and focus area at their
        // defaults: copying Lens Blur must bring those back to the source's values too
        if let Some(lens_blur) = v.get_mut("lens_blur").and_then(Value::as_object_mut) {
            let b = &self.lens_blur;
            lens_blur.insert("boost".into(), Value::from(b.boost));
            lens_blur.insert("transition".into(), Value::from(b.transition));
            lens_blur.insert("focus_mask".into(), serde_json::json!(b.focus_mask));
            lens_blur.insert("focus_strokes".into(), serde_json::json!(b.focus_strokes));
            lens_blur.insert("blur_strokes".into(), serde_json::json!(b.blur_strokes));
            lens_blur.insert("shape".into(), serde_json::json!(b.shape));
            lens_blur.insert("area".into(), serde_json::json!(b.area));
            // a Circle bokeh is left out too: copying it over another shape must turn that back into a circle
            lens_blur.insert("bokeh".into(), serde_json::json!(b.bokeh));
        }
        if let (Some(o), Ok(m)) = (v.as_object_mut(), serde_json::to_value(self.channel_mixer)) {
            o.entry("channel_mixer").or_insert(m);
        }
        // (Convert Negative is omitted while it is off at its defaults, and its picks and
        // measurement while unset: state them, so a copy from a photo that isn't a negative switches
        // the conversion off, and one without picks clears the photo's own)
        if let (Some(o), Ok(mut n)) = (v.as_object_mut(), serde_json::to_value(&self.negative)) {
            if let Some(n) = n.as_object_mut() {
                for k in ["base", "gray", "measured"] {
                    n.entry(k).or_insert(Value::Null);
                }
                n.entry("measure_neutral").or_insert(Value::Bool(self.negative.measure_neutral));
                n.entry("measure_border").or_insert(serde_json::json!(self.negative.measure_border));
                // (the Advanced toning controls are left out at their defaults too: state them, so a copy resets them)
                let d = &self.negative;
                for (k, v) in [
                    ("separation", d.separation),
                    ("highlight_hue", d.highlight_hue),
                    ("highlight_amount", d.highlight_amount),
                    ("highlight_reach", d.highlight_reach),
                    ("shadow_hue", d.shadow_hue),
                    ("shadow_amount", d.shadow_amount),
                    ("shadow_reach", d.shadow_reach),
                    ("mid_hue", d.mid_hue),
                    ("mid_amount", d.mid_amount),
                    ("highlight_rolloff", d.highlight_rolloff),
                    ("shadow_rolloff", d.shadow_rolloff),
                ] {
                    n.entry(k).or_insert(serde_json::json!(v));
                }
            }
            o.insert("negative".into(), n);
        }
        v
    }

    /// [`Self::from_json`] for settings from outside the app, such as a sidecar's `lc:settings`
    /// (issue #2555): kept in range as [`Self::merged`] keeps them, except that finite
    /// `geometry.vertical` and `geometry.rotate` keep the slightly wider envelope produced by
    /// rotating legal keystone slider values.
    pub fn from_untrusted_json(v: &Value) -> Result<DevelopSettings, serde_json::Error> {
        let mut s = DevelopSettings::from_json(v)?;
        let (vertical, horizontal, rotate) = (s.geometry.vertical, s.geometry.horizontal, s.geometry.rotate);
        s.keep_in_range(&DevelopSettings::default());
        if vertical.is_finite() {
            s.geometry.vertical = vertical.clamp(-ROTATED_KEYSTONE_LIMIT, ROTATED_KEYSTONE_LIMIT);
        }
        if horizontal.is_finite() {
            s.geometry.horizontal = horizontal.clamp(-ROTATED_KEYSTONE_LIMIT, ROTATED_KEYSTONE_LIMIT);
        }
        if rotate.is_finite() {
            s.geometry.rotate = rotate.clamp(-ROTATED_ROTATE_LIMIT, ROTATED_ROTATE_LIMIT);
        }
        Ok(s)
    }

    /// Merge a partial JSON object into these settings (fields not mentioned are kept). A white balance that
    /// names no [`WbScale`] keeps the meaning it always had (`Legacy`), whatever scale these settings were on: a
    /// partial from before the scale existed, or one that never said, must not become Kelvin by landing on
    /// Kelvin settings. The base states what stored JSON leaves out ([`Self::to_json_for_merge`]), so a partial
    /// `channel_mixer` names single coefficients, not zero-filled rows. Out-of-range values are brought back
    /// into range ([`DevelopSettings::keep_in_range`]).
    pub fn merged(&self, partial: &Value) -> Result<DevelopSettings, serde_json::Error> {
        // a measurement that comes without its border was made at the default one: the photo's own border stays with its own measurement
        let partial = &*presets::with_measurement_border(partial);
        let mut v = self.to_json_for_merge();
        presets::deep_merge(&mut v, partial);
        // An exact model identity is a single choice; a partial must never retain the
        // previous model's SHA when the new identity has no SHA.
        if let Some(model) = partial.get("enhance").and_then(|e| e.get("denoise_model"))
            && let Some(enhance) = v.get_mut("enhance").and_then(Value::as_object_mut)
        {
            enhance.insert("denoise_model".into(), model.clone());
        }
        // A measurement is one scan's, never a mix of two: a partial one replaces the photo's whole.
        if let Some(m) = partial.get("negative").and_then(|n| n.get("measured"))
            && let Some(negative) = v.get_mut("negative").and_then(Value::as_object_mut)
        {
            negative.insert("measured".into(), m.clone());
        }
        let mut out = DevelopSettings::from_json(&v)?;
        if let Some(wb) = partial.get("wb").and_then(Value::as_object)
            && (wb.contains_key("temp") || wb.contains_key("tint"))
            && !wb.contains_key("scale")
        {
            out.wb.scale = WbScale::Legacy;
        }
        out.keep_in_range(self);
        // Rotating a photo with both keystone sliders set can leave vertical, horizontal or rotate
        // past the slider limits to keep the picture identical; an unrelated merge keeps them.
        let geo = partial.get("geometry").and_then(Value::as_object);
        if geo.is_none_or(|g| !g.contains_key("vertical")) && self.geometry.vertical.is_finite() {
            out.geometry.vertical = self.geometry.vertical;
        }
        if geo.is_none_or(|g| !g.contains_key("horizontal")) && self.geometry.horizontal.is_finite() {
            out.geometry.horizontal = self.geometry.horizontal;
        }
        if geo.is_none_or(|g| !g.contains_key("rotate")) && self.geometry.rotate.is_finite() {
            out.geometry.rotate = self.geometry.rotate;
        }
        // Switching to Guided or replacing its guides clears any stored transform unless the partial supplies one.
        if out.geometry.upright == Upright::Guided
            && geo.is_some_and(|g| (g.contains_key("guides") || self.geometry.upright != Upright::Guided) && !g.contains_key("upright_transform"))
        {
            out.geometry.upright_transform = None;
        }
        Ok(out)
    }

    /// What crs XMP import does to the values it reads, for settings that arrive as JSON (presets, `develop.merge`,
    /// `render --settings`; issue #1946): every slider clamped through its control spec, point curves (the Tone
    /// Curve's and each mask's local Curve) in 0..1, and a crop with no area left as it was in `before`. The angle is
    /// kept within ±45° (not finite: 0). Unrotated, the crop is clipped to the photo first; a turned crop may reach past
    /// 0..1 and is bounded where the photo's size is known (`CropGeometry::bounded`, applied by the pipeline).
    fn keep_in_range(&mut self, before: &DevelopSettings) {
        for c in controls::CONTROLS {
            if let Some(v) = controls::get(self, c.id) {
                controls::set(self, c.id, v);
            }
        }
        self.negative = self.negative.sanitized();
        let c = &mut self.curve;
        let masks = self.masks.iter_mut().map(|m| &mut m.curve);
        let local = masks.flat_map(|c| [&mut c.master, &mut c.red, &mut c.green, &mut c.blue]);
        for p in [&mut c.master, &mut c.red, &mut c.green, &mut c.blue].into_iter().chain(local).flatten() {
            *p = lightcraft_geom::Point::new(p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0));
        }
        let g = &mut self.crop.geometry;
        g.angle = if g.angle.is_finite() { g.angle.clamp(-45.0, 45.0) } else { 0.0 };
        if g.angle == 0.0 {
            g.rect = g.rect.intersect(&lightcraft_geom::Rect::UNIT);
        }
        if g.rect.is_empty() {
            let old = before.crop.geometry.rect;
            g.rect = if old.is_empty() { lightcraft_geom::Rect::UNIT } else { old };
        }
    }

    /// Stable 64-bit hash of the settings (FNV-1a over canonical JSON), for preview cache keys.
    pub fn hash64(&self) -> u64 {
        let s = serde_json::to_string(self).unwrap_or_default();
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in s.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    /// True if nothing differs from a fresh default, ignoring as-shot white balance, the
    /// rendering process and a denoiser choice on its own.
    pub fn is_unedited(&self) -> bool {
        let mut a = self.clone();
        let d = DevelopSettings::default();
        a.wb = d.wb;
        a.process = d.process;
        a.enhance.denoise_model = None;
        a == d
    }

    /// Compare to a photo's default look, ignoring only the remembered model when AI Denoise contributes nothing.
    pub fn matches_default_look(&self, mut defaults: Self) -> bool {
        if self.enhance.denoise_model != defaults.enhance.denoise_model && self.denoise_amount() == 0.0 {
            defaults.enhance.denoise_model.clone_from(&self.enhance.denoise_model);
        }
        self == &defaults
    }

    pub fn section_enabled(&self, section: &str) -> bool {
        !self.disabled_sections.iter().any(|s| s == section)
    }

    /// The settings as rendered: an Edit-panel section whose eye is off contributes nothing (issue
    /// #316). Light (with its tone curve), Color (white balance, presence, the mixers, colour grading
    /// and point colour) and Detail are reset to their defaults here; Effects, Optics, Geometry and
    /// Calibration the pipeline switches off where it applies them. Borrowed when every section is on.
    pub fn effective(&self) -> std::borrow::Cow<'_, DevelopSettings> {
        let off = |section: &str| !self.section_enabled(section);
        if !(off("light") || off("color") || off("detail") || self.masks.iter().any(|m| !m.disabled_sections.is_empty())) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut d = self.clone();
        if off("light") {
            d.reset_section(Section::Light);
            d.reset_section(Section::Curve);
        }
        if off("color") {
            for section in [Section::Color, Section::Mixer, Section::BwMix, Section::Grading, Section::PointColor] {
                d.reset_section(section);
            }
            d.point_colors.clear();
        }
        if off("detail") {
            d.reset_section(Section::Detail);
        }
        // a mask's own section eyes (its stored values stay in `self`)
        for m in &mut d.masks {
            if !m.disabled_sections.is_empty() {
                *m = m.effective().into_owned();
            }
        }
        std::borrow::Cow::Owned(d)
    }

    /// Whether a raw is decoded with its single outlier photosites replaced: Remove Hot Pixels is on and the Detail
    /// section's eye is too (an Edit-panel section that is off contributes nothing, as in [`Self::effective`]).
    pub fn removes_hot_pixels(&self) -> bool {
        self.detail.nr_outliers && self.section_enabled("detail")
    }

    /// How much of the AI-denoised picture to mix in, 0 (none) to 1 (all of it): the Denoise amount, unless the Detail
    /// section is switched off or the value is not a number.
    pub fn denoise_amount(&self) -> f32 {
        let a = self.enhance.denoise;
        if a.is_finite() && self.enhance.denoise_enabled() && self.section_enabled("detail") { (a / 100.0).clamp(0.0, 1.0) as f32 } else { 0.0 }
    }

    /// How much of AI Defringe's correction a render uses, 0..1 (0 when it is off or Optics is disabled).
    pub fn ai_defringe_amount(&self) -> f32 {
        let a = self.optics.ai_defringe;
        if a.is_finite() && self.optics.ai_defringe_enabled() && self.section_enabled("optics") { (a / 100.0).clamp(0.0, 1.0) as f32 } else { 0.0 }
    }

    pub fn set_section_enabled(&mut self, section: &str, on: bool) {
        self.disabled_sections.retain(|s| s != section);
        if !on {
            self.disabled_sections.push(section.to_string());
        }
    }

    /// Reset every control in `section` to its default, and the settings of the section that are not
    /// controls (the creative profile, the curve, the white balance mode, the bokeh shape).
    pub fn reset_section(&mut self, section: Section) {
        for c in controls::in_section(section) {
            controls::set(self, c.id, c.default);
        }
        match section {
            Section::Curve => {
                let d = ToneCurve::default();
                self.curve = d;
            }
            Section::Color => self.wb.mode = WbMode::AsShot,
            Section::Optics => self.optics.ai_defringe_on = None,
            Section::Detail => {
                self.enhance.denoise_on = None;
                self.enhance.denoise_model = None;
                // not a slider: reset like them, to the general default (off)
                self.detail.nr_outliers = false;
            }
            // the creative profile is not a control: the chosen look goes back to the default one,
            // and so does the camera's own local tone mapping
            Section::Profile => {
                self.profile = Profile::default();
            }
            Section::Effects => self.effects.glow = Glow::default(),
            // the preset, the mode, the picks and the measurement are not controls: the whole
            // conversion goes back to off
            Section::Negative => self.negative = Negative::default(),
            Section::LensBlur => self.lens_blur.bokeh = Bokeh::default(),
            _ => {}
        }
    }

    /// Whether control `id` differs from the same control in `base`. White balance differs when the mode does; As Shot
    /// on both sides never differs (its numbers are the file's own). A control that either side lacks (an indexed one,
    /// such as a Point Color sample) counts as the control's default. An unknown id differs in nothing.
    pub fn control_differs(&self, base: &DevelopSettings, id: &str) -> bool {
        let Some(spec) = controls::find(id) else { return false };
        if id.starts_with("wb.") {
            if self.wb.mode != base.wb.mode {
                return true;
            }
            if self.wb.mode == WbMode::AsShot {
                return false;
            }
        }
        let v = controls::get(self, id).unwrap_or(spec.default);
        let b = controls::get(base, id).unwrap_or(spec.default);
        (v - b).abs() > 1e-9
    }

    /// Whether the Edit-panel section `panel` (`light`, `color`, `effects`, `detail`, `optics`, `lensBlur`,
    /// `channelMixer` or `calibration`) holds a change from `base`, such as the photo's starting settings. An unknown
    /// panel holds none.
    pub fn panel_differs(&self, base: &DevelopSettings, panel: &str) -> bool {
        panel_sections(panel).iter().any(|&s| self.section_differs(base, s))
    }

    /// Whether `section` differs from `base`: any of its sliders, and the settings of the section that are not sliders
    /// (the ones [`Self::reset_section`] and the panel own, apart from the section's on/off switch and the rendering
    /// process, which are not edits).
    pub fn section_differs(&self, base: &DevelopSettings, section: Section) -> bool {
        if controls::in_section(section).any(|c| self.control_differs(base, c.id)) {
            return true;
        }
        match section {
            Section::Light => self.hdr.enabled != base.hdr.enabled,
            Section::Curve => {
                let (a, b) = (&self.curve, &base.curve);
                // lists that are equal, or that both draw the identity, render the same
                let same = |x: &[lightcraft_geom::Point], y: &[lightcraft_geom::Point]| {
                    x == y || (ToneCurve::point_curve_is_identity(x) && ToneCurve::point_curve_is_identity(y))
                };
                !(same(&a.master, &b.master) && same(&a.red, &b.red) && same(&a.green, &b.green) && same(&a.blue, &b.blue))
            }
            Section::Color => self.treatment != base.treatment || self.wb.mode != base.wb.mode,
            Section::PointColor => self.point_colors != base.point_colors,
            Section::Effects => {
                let (a, b) = (&self.effects.glow, &base.effects.glow);
                let active = |amount: f64| amount.is_finite() && amount > 0.0;
                a.style != b.style && (active(a.amount) || active(b.amount))
            }
            // the style only shows once the vignette has an amount
            Section::Vignette => self.vignette.style != base.vignette.style && (self.vignette.amount != 0.0 || base.vignette.amount != 0.0),
            Section::Detail => {
                // the switch counts by what it does: an unset one follows the amount
                self.enhance.denoise_enabled() != base.enhance.denoise_enabled()
                    // the remembered model is not an edit while AI Denoise contributes nothing
                    || (self.enhance.denoise_model != base.enhance.denoise_model && self.enhance.denoise_enabled())
                    || self.detail.nr_outliers != base.detail.nr_outliers
            }
            Section::Optics => {
                self.optics.remove_ca != base.optics.remove_ca
                    || self.optics.lens_profile != base.optics.lens_profile
                    // the switch counts by what it does: an unset one follows the amount
                    || self.optics.ai_defringe_enabled() != base.optics.ai_defringe_enabled()
            }
            Section::LensBlur => {
                let (a, b) = (&self.lens_blur, &base.lens_blur);
                a.enabled != b.enabled
                    || a.focus_mask != b.focus_mask
                    || a.focus_strokes != b.focus_strokes
                    || a.blur_strokes != b.blur_strokes
                    || a.shape != b.shape
                    || a.area != b.area
                    || a.bokeh != b.bokeh
            }
            _ => false,
        }
    }

    /// The middle of the crop, in normalized photo coordinates (the photo's middle when the crop
    /// isn't a usable rectangle).
    pub fn crop_center(&self) -> lightcraft_geom::Point {
        let r = self.crop.geometry.rect;
        let (x, y) = ((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0);
        if x.is_finite() && y.is_finite() { lightcraft_geom::Point::new(x, y) } else { lightcraft_geom::Point::new(0.5, 0.5) }
    }

    /// Next free mask id: one past the highest, or, when that is `u32::MAX` (ids come from files,
    /// pastes and agents), the lowest one no mask uses.
    pub fn next_mask_id(&self) -> u32 {
        match self.masks.iter().map(|m| m.id).max() {
            None => 1,
            // fewer masks than ids: one of the first `masks.len() + 1` is free
            Some(max) => max
                .checked_add(1)
                .or_else(|| {
                    let used: std::collections::HashSet<u32> = self.masks.iter().map(|m| m.id).collect();
                    (1..=u32::MAX).find(|id| !used.contains(id))
                })
                .unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests_negative;
#[cfg(test)]
mod tests_process;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A point curve is the identity as the spline draws it: fewer than two distinct x values (points within 1e-9
    /// merge), or points on the diagonal that reach both corners.
    #[test]
    fn a_point_curve_is_the_identity_when_the_spline_draws_it_so() {
        let id =
            |v: &[(f64, f64)]| ToneCurve::point_curve_is_identity(&v.iter().map(|&(x, y)| lightcraft_geom::Point::new(x, y)).collect::<Vec<_>>());
        assert!(id(&[]) && id(&[(0.3, 0.7)]));
        assert!(id(&[(0.5, 0.5), (0.5, 0.5)]) && id(&[(0.0, 0.0), (0.0, 0.0)]));
        assert!(id(&[(0.5, 0.5), (0.5 + 5e-10, 0.5 + 5e-10)]), "within the spline's tolerance: one point");
        assert!(id(&[(1.0, 1.0), (0.0, 0.0)]), "order does not matter");
        assert!(id(&[(0.0, 0.0), (0.5, 0.5), (1.0, 1.0)]));
        assert!(!id(&[(0.2, 0.2), (0.8, 0.8)]), "ends moved in");
        assert!(!id(&[(0.5, 0.5), (0.5 + 2e-9, 0.5 + 2e-9)]), "two distinct points that stop short of the corners");
        assert!(!id(&[(0.0, 0.0), (1.0, 0.9)]), "off the diagonal");
    }

    /// Remove Hot Pixels (#1345) is on for a newly imported raw and off for everything else, and an edit saved
    /// before the box existed reads as off, so it renders as it did.
    #[test]
    fn hot_pixel_box_is_on_for_new_raws_only() {
        assert!(DevelopSettings::for_raw(5500.0, 10.0).detail.nr_outliers);
        assert!(!DevelopSettings::default().detail.nr_outliers);
        let mut saved = DevelopSettings::for_raw(5500.0, 10.0).to_json();
        let detail = saved.get_mut("detail").and_then(|d| d.as_object_mut()).unwrap();
        assert!(detail.remove("nr_outliers").is_some());
        let read = DevelopSettings::from_json(&saved).unwrap();
        assert!(!read.detail.nr_outliers);
        assert_eq!(read.detail.nr_color, 25.0, "the rest of the saved edit is kept");
        assert_ne!(read.hash64(), DevelopSettings::for_raw(5500.0, 10.0).hash64(), "cached renders are told apart");
        // off is omitted: an edit saved before the box keeps its JSON, and so its hash and cached thumbnails
        assert_eq!(read.to_json(), saved);
        // copying Detail still carries the box when it is off
        let copied = crate::extract_groups(&read, &[crate::SettingsGroup::Detail]);
        assert_eq!(copied["detail"]["nr_outliers"], false);
        let mut target = DevelopSettings::for_raw(5500.0, 10.0).to_json();
        crate::presets::deep_merge(&mut target, &copied);
        assert!(!DevelopSettings::from_json(&target).unwrap().detail.nr_outliers);
        // the Detail eye switches it off for the decode too, and Reset Detail resets it like the sliders
        let mut raw = DevelopSettings::for_raw(5500.0, 10.0);
        assert!(raw.removes_hot_pixels());
        raw.set_section_enabled("detail", false);
        assert!(!raw.removes_hot_pixels());
        raw.set_section_enabled("detail", true);
        raw.reset_section(Section::Detail);
        assert!(!raw.detail.nr_outliers && !raw.removes_hot_pixels());
    }

    #[test]
    fn serde_roundtrip_default_and_edited() {
        let mut s = DevelopSettings::default();
        controls::set(&mut s, "light.exposure", 1.25);
        s.masks.push(Mask {
            id: 1,
            components: vec![MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial {
                    center: lightcraft_geom::Point::new(0.5, 0.5),
                    rx: 0.2,
                    ry: 0.1,
                    angle: 10.0,
                    feather: 50.0,
                    invert: false,
                },
            }],
            ..Default::default()
        });
        let v = s.to_json();
        let back = DevelopSettings::from_json(&v).unwrap();
        assert_eq!(back, s);
        assert_ne!(back.hash64(), DevelopSettings::default().hash64());
    }

    /// Issue #2158: an untouched channel mixer adds nothing to the settings (so every saved edit and cached preview
    /// keeps its JSON and hash), a touched one round-trips, and the section resets to the identity.
    #[test]
    fn channel_mixer_is_invisible_until_used() {
        let s = DevelopSettings::default();
        assert!(s.to_json().get("channel_mixer").is_none());
        let mut m = s.clone();
        assert!(controls::set(&mut m, "channelMixer.red.blue", 100.0));
        assert!(controls::set(&mut m, "channelMixer.red.red", 0.0));
        assert_eq!(controls::get(&m, "channelMixer.red.blue"), Some(100.0));
        assert_eq!(m.to_json()["channel_mixer"]["red"], json!({"red": 0.0, "green": 0.0, "blue": 100.0}));
        assert_eq!(DevelopSettings::from_json(&m.to_json()).unwrap(), m);
        assert_ne!(m.hash64(), s.hash64());
        assert!(!m.is_unedited());
        // out of range clamps through the control spec
        assert!(controls::set(&mut m, "channelMixer.green.red", 900.0));
        assert_eq!(m.channel_mixer.green.red, 200.0);
        m.reset_section(Section::ChannelMixer);
        assert!(m.channel_mixer.is_identity());
        assert_eq!(m.hash64(), s.hash64());
        // settings saved before the mixer existed read as the identity
        let old = json!({"version": SCHEMA_VERSION, "light": {"exposure": 0.5}});
        assert!(DevelopSettings::from_json(&old).unwrap().channel_mixer.is_identity());
    }

    /// A partial `channel_mixer` merged onto identity settings names single coefficients: the ones it
    /// doesn't mention keep the identity, because `to_json` leaves an identity mixer out and serde would
    /// otherwise fill the missing `MixRow` fields with zero (issue #2158 review).
    #[test]
    fn merged_partial_channel_mixer_keeps_the_unmentioned_coefficients() {
        let s = DevelopSettings::default();
        let m = s.merged(&json!({"channel_mixer": {"red": {"blue": 100.0}}})).unwrap();
        assert_eq!(m.channel_mixer.red, MixRow { red: 100.0, green: 0.0, blue: 100.0 }, "red keeps its own 100 %");
        assert_eq!(m.channel_mixer.green, MixRow { green: 100.0, ..MixRow::default() });
        assert_eq!(m.channel_mixer.blue, MixRow { blue: 100.0, ..MixRow::default() });
        // the same partial over a stored mix keeps the stored coefficients it doesn't name
        let mut mixed = s.clone();
        controls::set(&mut mixed, "channelMixer.green.green", 50.0);
        let m = mixed.merged(&json!({"channel_mixer": {"red": {"blue": 100.0}}})).unwrap();
        assert_eq!(m.channel_mixer.red, MixRow { red: 100.0, green: 0.0, blue: 100.0 });
        assert_eq!(m.channel_mixer.green, MixRow { green: 50.0, ..MixRow::default() });
    }

    #[test]
    fn a_masks_local_curve_is_written_only_when_it_has_points() {
        use lightcraft_geom::Point;
        let mut s = DevelopSettings::default();
        s.masks.push(Mask { id: 1, ..Default::default() });
        // no curve: the mask's JSON (and so `hash64`) is what it was before masks had one
        let plain = s.to_json();
        assert!(plain["masks"][0].get("curve").is_none());
        let old = json!({"masks": [{"id": 1, "name": "Mask 1", "visible": true, "invert": false, "components": [], "adjust": {}}]});
        assert_eq!(DevelopSettings::from_json(&old).unwrap().masks[0].curve, PointCurves::default());
        // a curve is kept channel by channel, and only the channels that have points are written
        s.masks[0].curve.master = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.65), Point::new(1.0, 1.0)];
        s.masks[0].curve.blue = vec![Point::new(0.0, 0.1), Point::new(1.0, 1.0)];
        let v = s.to_json();
        assert_eq!(v["masks"][0]["curve"].as_object().map(|o| o.len()), Some(2));
        let back = DevelopSettings::from_json(&v).unwrap();
        assert_eq!(back, s);
        assert_ne!(back.hash64(), DevelopSettings::from_json(&plain).unwrap().hash64());
        // points along the whole diagonal are linear but still kept as the editor placed them
        let mut diag = PointCurves { red: vec![Point::new(0.0, 0.0), Point::new(0.4, 0.4), Point::new(1.0, 1.0)], ..Default::default() };
        assert!(diag.is_identity() && !diag.is_empty());
        // a lone point draws no curve; a second one off the diagonal does
        diag.channel_mut("rgb").unwrap().push(Point::new(0.2, 0.3));
        assert!(diag.is_identity() && diag.master.len() == 1);
        diag.channel_mut("rgb").unwrap().push(Point::new(1.0, 1.0));
        assert!(!diag.is_identity());
        assert!(diag.channel("alpha").is_none());
        // ends moved in along it are not: the curve holds flat past them
        let inset = PointCurves { blue: vec![Point::new(0.25, 0.25), Point::new(1.0, 1.0)], ..Default::default() };
        assert!(!inset.is_identity());
    }

    #[test]
    fn white_balance_scale_reads_absent_as_legacy_and_writes_only_kelvin() {
        // settings from before the scale existed: no field, `Legacy`, and written back without it
        let old = json!({"wb": {"mode": "custom", "temp": 5800.0, "tint": 3.0}});
        let s = DevelopSettings::from_json(&old).unwrap();
        assert_eq!(s.wb.scale, WbScale::Legacy);
        assert_eq!(s.to_json()["wb"], old["wb"]);
        assert_eq!(DevelopSettings::default().wb.scale, WbScale::Legacy);
        assert!(DevelopSettings::default().to_json()["wb"].get("scale").is_none());
        // written on the Kelvin scale: said so, and read back
        let mut k = s.clone();
        k.wb.scale = WbScale::Kelvin;
        assert_eq!(k.to_json()["wb"]["scale"], json!("kelvin"));
        assert_eq!(DevelopSettings::from_json(&k.to_json()).unwrap(), k);
        assert_ne!(k.hash64(), s.hash64());
        // an unknown scale from a newer build is an error, not a panic
        assert!(DevelopSettings::from_json(&json!({"wb": {"scale": "mired"}})).is_err());
    }

    #[test]
    fn a_partial_white_balance_without_a_scale_is_legacy() {
        let mut base = DevelopSettings::default();
        base.wb.scale = WbScale::Kelvin;
        // an old preset's white balance lands on Kelvin settings: it keeps its relative meaning
        let out = apply_partial(&base, &json!({"wb": {"mode": "custom", "temp": 5800.0}}), 1.0);
        assert_eq!((out.wb.scale, out.wb.temp), (WbScale::Legacy, 5800.0));
        let out = apply_partial(&base, &json!({"wb": {"tint": 12.0}}), 1.0);
        assert_eq!(out.wb.scale, WbScale::Legacy);
        // one that says Kelvin stays Kelvin; a mode alone leaves the scale as it was
        let out = apply_partial(&base, &json!({"wb": {"mode": "custom", "temp": 5800.0, "scale": "kelvin"}}), 1.0);
        assert_eq!(out.wb.scale, WbScale::Kelvin);
        let out = apply_partial(&base, &json!({"wb": {"mode": "cloudy"}}), 1.0);
        assert_eq!(out.wb.scale, WbScale::Kelvin);
        let out = apply_partial(&base, &json!({"light": {"exposure": 1.0}}), 1.0);
        assert_eq!(out.wb.scale, WbScale::Kelvin);
        // the plain merge (`develop.merge`) follows the same rule
        assert_eq!(base.merged(&json!({"wb": {"temp": 5800.0}})).unwrap().wb.scale, WbScale::Legacy);
        assert_eq!(base.merged(&json!({"wb": {"temp": 5800.0, "scale": "kelvin"}})).unwrap().wb.scale, WbScale::Kelvin);
        assert_eq!(base.merged(&json!({"wb": {"mode": "auto"}})).unwrap().wb.scale, WbScale::Kelvin);
    }

    #[test]
    fn default_hdr_is_not_serialized_so_existing_hashes_stay() {
        let s = DevelopSettings::default();
        assert!(s.to_json().get("hdr").is_none(), "HDR off must not change the settings JSON or hash64");
        let mut on = s.clone();
        on.hdr.enabled = true;
        assert!(on.to_json().get("hdr").is_some());
        assert_ne!(on.hash64(), s.hash64());
        assert_eq!(DevelopSettings::from_json(&on.to_json()).unwrap(), on);
    }

    #[test]
    fn a_circle_bokeh_is_not_serialized_so_existing_hashes_stay() {
        let mut s = DevelopSettings::default();
        s.lens_blur.enabled = true;
        s.lens_blur.amount = 40.0;
        assert!(s.to_json()["lens_blur"].get("bokeh").is_none(), "Circle must not change the settings JSON or hash64");
        for b in Bokeh::ALL.into_iter().skip(1) {
            let mut shaped = s.clone();
            shaped.lens_blur.bokeh = b;
            assert!(shaped.to_json()["lens_blur"].get("bokeh").is_some(), "{b:?}");
            assert_ne!(shaped.hash64(), s.hash64(), "{b:?}");
            assert_eq!(DevelopSettings::from_json(&shaped.to_json()).unwrap(), shaped);
        }
        let read = |v: &str| s.merged(&json!({"lens_blur": {"bokeh": v}})).unwrap().lens_blur.bokeh;
        assert_eq!(read("blades5"), Bokeh::Blades5);
        assert_eq!(read("catEye"), Bokeh::CatEye);
        // a shape this build doesn't know is a circle
        assert_eq!(read("heart"), Bokeh::Circle);
    }

    #[test]
    fn hdr_peak_is_finite_for_a_non_finite_headroom() {
        let mut h = Hdr { enabled: true, max_ev: f64::NAN, ..Hdr::default() };
        assert_eq!(h.peak(), (Hdr::DEFAULT_MAX_EV as f32).exp2());
        h.max_ev = f64::INFINITY;
        assert_eq!(h.peak(), (Hdr::DEFAULT_MAX_EV as f32).exp2());
        h.max_ev = -3.0;
        assert_eq!(h.peak(), 1.0);
    }

    #[test]
    fn missing_fields_take_defaults_and_unknown_ignored() {
        let s = DevelopSettings::from_json(&json!({"light": {"exposure": 0.5}, "futureThing": 3})).unwrap();
        assert_eq!(s.light.exposure, 0.5);
        assert_eq!(s.grading.blending, 50.0);
    }

    /// Settings with one colour-range mask of `n` distinct samples (built in code, so not capped).
    fn color_range_settings(n: usize) -> DevelopSettings {
        let samples = (0..n).map(|i| [i as f64 / 1000.0, 0.1, -0.1]).collect();
        let mut s = DevelopSettings::default();
        s.masks.push(Mask {
            id: 1,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: MaskShape::ColorRange { samples, refine: 50.0 } }],
            ..Default::default()
        });
        s
    }

    fn color_range_samples(s: &DevelopSettings) -> &[[f64; 3]] {
        match s.masks.first().and_then(|m| m.components.first()).map(|c| &c.shape) {
            Some(MaskShape::ColorRange { samples, .. }) => samples,
            other => panic!("expected a colour range, got {other:?}"),
        }
    }

    /// Issue #2556: `mask.add`/`mask.update` capped a colour range's samples, but a sidecar `lc:settings`, a
    /// preset, `develop.merge`, `render --settings` or a catalog / history load took any number (render cost is
    /// pixels x samples). Every load now keeps the first [`MAX_COLOR_RANGE_SAMPLES`], in order.
    #[test]
    fn color_range_samples_are_capped_however_settings_load() {
        let big = color_range_settings(1000);
        let want = &color_range_samples(&big)[..MAX_COLOR_RANGE_SAMPLES];
        let v = big.to_json();
        let loaded = DevelopSettings::from_json(&v).unwrap();
        assert_eq!(color_range_samples(&loaded).len(), MAX_COLOR_RANGE_SAMPLES);
        assert_eq!(color_range_samples(&loaded), want);
        let from_str: DevelopSettings = serde_json::from_str(&v.to_string()).unwrap();
        assert_eq!(color_range_samples(&from_str), want);
        // `develop.merge`, `render --settings` and presets merge a partial
        let merged = DevelopSettings::default().merged(&json!({"masks": v["masks"]})).unwrap();
        assert_eq!(color_range_samples(&merged), want);
        let preset =
            Preset { id: "p".into(), name: "P".into(), group: "G".into(), settings: json!({"masks": v["masks"]}), favorite: false, builtin: false };
        assert_eq!(color_range_samples(&preset.apply(&DevelopSettings::default(), 1.0)), want);
        // a capped list round-trips, and a short one is unchanged
        assert_eq!(DevelopSettings::from_json(&loaded.to_json()).unwrap(), loaded);
        let few = color_range_settings(2);
        assert_eq!(DevelopSettings::from_json(&few.to_json()).unwrap(), few);
        // a list that isn't samples is still refused
        let mut bad = v.clone();
        bad["masks"][0]["components"][0]["shape"]["samples"] = json!([[0.1, 0.2]]);
        assert!(DevelopSettings::from_json(&bad).is_err());
    }

    /// A mask's section eyes (Lightroom Classic): off = neutral in the effective copy only, never serialised when all are on.
    #[test]
    fn mask_sections_are_neutral_when_off_and_keep_their_values() {
        let mut s = DevelopSettings::default();
        let adjust = LocalAdjustments {
            exposure: 1.0,
            temp: 20.0,
            color_sat: 50.0,
            clarity: 30.0,
            grain: 40.0,
            sharpness: 10.0,
            amount: 80.0,
            ..Default::default()
        };
        s.masks.push(Mask { id: 1, adjust, ..Default::default() });
        s.masks.push(Mask { id: 2, adjust, ..Default::default() });
        // all eyes on: no key in the JSON, borrowed copy, older JSON loads
        let v = s.to_json();
        assert!(v["masks"][0].get("disabled_sections").is_none(), "{}", v["masks"][0]);
        assert!(matches!(s.effective(), std::borrow::Cow::Borrowed(_)));
        assert_eq!(DevelopSettings::from_json(&v).unwrap(), s);
        let on_hash = s.hash64();
        // tone off on mask 1 only
        s.masks[0].set_section_enabled("tone", false);
        assert_ne!(s.hash64(), on_hash, "the eye is part of the cache key");
        let e = s.effective();
        assert_eq!(e.masks[0].adjust.exposure, 0.0);
        assert_eq!(e.masks[1].adjust.exposure, 1.0);
        let rest = LocalAdjustments { exposure: 0.0, ..adjust };
        assert_eq!(e.masks[0].adjust, rest, "only the tone fields change");
        assert_eq!(s.masks[0].adjust.exposure, 1.0, "the stored value stays");
        assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap(), s);
        // each section reaches its own fields; amount belongs to none
        for (section, f) in [
            ("color", (|a: &LocalAdjustments| (a.temp, a.color_sat)) as fn(&LocalAdjustments) -> (f64, f64)),
            ("effects", |a| (a.clarity, a.grain)),
            ("detail", |a| (a.sharpness, 0.0)),
        ] {
            let mut m = Mask { adjust, ..Default::default() };
            m.set_section_enabled(section, false);
            assert_eq!(f(&m.effective().adjust), (0.0, 0.0), "{section}");
            assert_eq!(m.effective().adjust.amount, 80.0);
            assert_eq!(m.effective().adjust.exposure, 1.0, "{section} leaves tone");
        }
        // pointColor clears the mask's own samples, no slider
        let mut m = Mask { adjust, ..Default::default() };
        m.point_colors.push(PointColor { hue_shift: 40.0, ..Default::default() });
        m.set_section_enabled("pointColor", false);
        assert_eq!(m.effective().adjust, adjust);
        assert!(m.effective().point_colors.is_empty());
        assert_eq!(m.point_colors.len(), 1, "the stored samples stay");
        // and curve the mask's local Curve
        let mut m = Mask { adjust, ..Default::default() };
        m.curve.red.push(lightcraft_geom::Point::new(0.5, 0.7));
        m.set_section_enabled("curve", false);
        assert_eq!(m.effective().adjust, adjust);
        assert!(m.effective().curve.is_empty());
        assert_eq!(m.curve.red.len(), 1, "the stored points stay");
        // back on: same JSON and hash as before
        s.masks[0].set_section_enabled("tone", true);
        assert_eq!(s.hash64(), on_hash);
        assert!(matches!(s.effective(), std::borrow::Cow::Borrowed(_)));
        // the global section eyes still combine with a mask's
        s.masks[0].set_section_enabled("tone", false);
        s.set_section_enabled("detail", false);
        assert_eq!(s.effective().masks[0].adjust.exposure, 0.0);
    }

    #[test]
    fn merge_partial() {
        let s = DevelopSettings::default();
        let m = s.merged(&json!({"light": {"contrast": 20}, "effects": {"clarity": 10}})).unwrap();
        assert_eq!(m.light.contrast, 20.0);
        assert_eq!(m.effects.clarity, 10.0);
        assert_eq!(m.light.exposure, 0.0);
    }

    #[test]
    fn merged_settings_are_kept_in_range() {
        // issue #1946: `develop.merge`, `render --settings` and presets stored whatever the JSON said
        let mut base = DevelopSettings::default();
        base.crop.geometry.rect = lightcraft_geom::Rect::new(0.1, 0.2, 0.8, 0.9);
        let m = base
            .merged(&json!({"light": {"exposure": 1e308}, "vignette": {"amount": -1e308}, "geometry": {"scale": 0}, "optics": {"distortion": 1e308}}))
            .unwrap();
        assert_eq!((m.light.exposure, m.vignette.amount, m.geometry.scale, m.optics.distortion), (5.0, -100.0, 50.0, 100.0));
        // point curves stay in 0..1, as an imported XMP curve does
        let m = base.merged(&json!({"curve": {"master": [{"x": -3, "y": 0}, {"x": 1, "y": 1e308}]}})).unwrap();
        assert_eq!(m.curve.master, vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(1.0, 1.0)]);
        // and so do a mask's local Curves
        let m = base.merged(&json!({"masks": [{"id": 1, "curve": {"blue": [{"x": 2, "y": -1}, {"x": 0.5, "y": 0.5}]}}]})).unwrap();
        assert_eq!(m.masks[0].curve.blue, vec![lightcraft_geom::Point::new(1.0, 0.0), lightcraft_geom::Point::new(0.5, 0.5)]);
        // a crop with no area is left out, as XMP import leaves out one whose edges are inverted
        for rect in
            [json!({"x0": 0.9, "x1": 0.1, "y0": 0, "y1": 1}), json!({"x0": 1e308, "x1": -1e308, "y0": 0, "y1": 1}), json!({"x0": 0.5, "x1": 0.5})]
        {
            let m = base.merged(&json!({"crop": {"geometry": {"rect": rect}}})).unwrap();
            assert_eq!(m.crop.geometry.rect, base.crop.geometry.rect, "{rect}");
        }
        // unrotated, the crop stays inside the photo
        let m = base.merged(&json!({"crop": {"geometry": {"rect": {"x0": -1e308, "y0": 0.25, "x1": 1e308, "y1": 0.75}}}})).unwrap();
        assert_eq!(m.crop.geometry.rect, lightcraft_geom::Rect::new(0.0, 0.25, 1.0, 0.75));
    }

    #[test]
    fn unrelated_merge_keeps_rotated_geometry_past_slider_limits() {
        let mut base = DevelopSettings::default();
        base.geometry.upright = Upright::Guided;
        base.geometry.upright_transform = Some(lightcraft_geom::Homography::IDENTITY);
        base.geometry.vertical = 111.36;
        base.geometry.horizontal = -86.85;
        base.geometry.rotate = 24.68;

        // Merging an unrelated section keeps the rotated values and stored guided transform.
        let m = base.merged(&json!({"light": {"exposure": 1.0}})).unwrap();
        assert_eq!(m.light.exposure, 1.0);
        assert_eq!((m.geometry.vertical, m.geometry.horizontal, m.geometry.rotate), (111.36, -86.85, 24.68));
        assert_eq!(m.geometry.upright_transform, Some(lightcraft_geom::Homography::IDENTITY));

        // Explicit edits to geometry sliders still clamp while leaving untouched ones alone.
        let m = base.merged(&json!({"geometry": {"vertical": 200, "rotate": 50}})).unwrap();
        assert_eq!((m.geometry.vertical, m.geometry.horizontal, m.geometry.rotate), (100.0, -86.85, 10.0));

        // Replacing Guided Upright's guides clears any stored rotated transform so it re-solves.
        let m = base.merged(&json!({"geometry": {"guides": [[{"x": 0.2, "y": 0.1}, {"x": 0.2, "y": 0.9}]]}})).unwrap();
        assert_eq!(m.geometry.upright_transform, None);

        // Switching from another mode to Guided also clears a stale stored transform.
        let mut full = DevelopSettings::default();
        full.geometry.upright = Upright::Full;
        full.geometry.upright_transform = Some(lightcraft_geom::Homography::IDENTITY);
        assert_eq!(full.merged(&json!({"geometry": {"upright": "guided"}})).unwrap().geometry.upright_transform, None);
    }

    #[test]
    fn unedited_and_reset() {
        let mut s = DevelopSettings::default();
        s.wb.temp = 5000.0;
        assert!(s.is_unedited());
        s.light.exposure = 1.0;
        s.light.shadows = 30.0;
        assert!(!s.is_unedited());
        s.reset_section(Section::Light);
        assert!(s.is_unedited());
    }

    #[test]
    fn resetting_the_profile_section_restores_the_default_profile() {
        // the chosen creative profile is not a control, so resetting the section must restore it too
        let mut s = DevelopSettings::default();
        s.profile.id = "lc.muted.matte-soft".into();
        s.profile.amount = 40.0;
        s.reset_section(Section::Profile);
        assert_eq!(s.profile.id, "lc.color", "the creative profile is reset to the default one");
        assert_eq!(s.profile.amount, 100.0);
    }

    #[test]
    fn resetting_the_profile_section_clears_the_camera_local_tone() {
        // the camera's local tone mapping is not a control either: a Profile reset switches it off
        let mut s = DevelopSettings::default();
        s.profile.camera_local_tone = true;
        s.reset_section(Section::Profile);
        assert!(!s.profile.camera_local_tone);
    }

    #[test]
    fn resetting_optics_clears_the_ai_defringe_switch() {
        // switched off by hand, then Optics reset: a later Amount turns it on, as on a fresh photo
        let mut s = DevelopSettings::default();
        s.optics.ai_defringe = 60.0;
        s.optics.ai_defringe_on = Some(false);
        s.reset_section(Section::Optics);
        assert_eq!((s.optics.ai_defringe, s.optics.ai_defringe_on), (0.0, None));
        s.optics.ai_defringe = 30.0;
        assert!(s.optics.ai_defringe_enabled());
    }

    #[test]
    fn pasting_from_a_photo_without_ai_defringe_switches_it_off() {
        let mut target = DevelopSettings::default();
        target.optics.ai_defringe = 60.0;
        target.optics.ai_defringe_on = Some(true);
        let pasted = target.merged(&DevelopSettings::default().to_json_for_merge()).unwrap();
        assert_eq!((pasted.optics.ai_defringe, pasted.optics.ai_defringe_on), (0.0, None));
        assert!(!pasted.optics.ai_defringe_enabled());
    }

    #[test]
    fn copying_a_circle_bokeh_over_a_ring_makes_it_a_circle() {
        let mut target = DevelopSettings::default();
        target.lens_blur.bokeh = Bokeh::Ring;
        let source = DevelopSettings::default();
        assert!(source.to_json()["lens_blur"].get("bokeh").is_none(), "the stored JSON still leaves a circle out");
        let pasted = target.merged(&source.to_json_for_merge()).unwrap();
        assert_eq!(pasted.lens_blur.bokeh, Bokeh::Circle);
        let group = presets::extract_groups(&source, &[presets::SettingsGroup::LensBlur]);
        assert_eq!(presets::apply_partial(&target, &group, 1.0).lens_blur.bokeh, Bokeh::Circle);
    }

    #[test]
    fn copying_lens_blur_brings_back_the_fields_left_out_at_their_defaults() {
        let mut source = DevelopSettings::default();
        source.lens_blur.enabled = true;
        source.lens_blur.amount = 60.0;
        let mut target = source.clone();
        target.lens_blur.boost = 40.0;
        target.lens_blur.transition = 90.0;
        target.lens_blur.focus_mask = Some(3);
        target.lens_blur.focus_strokes = vec![BrushStroke::default()];
        target.lens_blur.blur_strokes = vec![BrushStroke::default()];
        target.lens_blur.shape = FocusShape::Round;
        target.lens_blur.area = Some(FocusArea { center: lightcraft_geom::Point::new(0.3, 0.4), rx: 0.1, ry: 0.1 });
        let group = presets::extract_groups(&source, &[presets::SettingsGroup::LensBlur]);
        assert_eq!(presets::apply_partial(&target, &group, 1.0).lens_blur, source.lens_blur);
    }

    #[test]
    fn section_toggles() {
        let mut s = DevelopSettings::default();
        assert!(s.section_enabled("effects"));
        s.set_section_enabled("effects", false);
        s.set_section_enabled("effects", false);
        assert!(!s.section_enabled("effects"));
        assert_eq!(s.disabled_sections.len(), 1);
        s.set_section_enabled("effects", true);
        assert!(s.section_enabled("effects"));
    }

    #[test]
    fn the_denoise_amount_is_a_slider_and_follows_the_detail_section() {
        let mut s = DevelopSettings::default();
        assert_eq!(s.denoise_amount(), 0.0);
        assert!(controls::set(&mut s, "enhance.denoise", 60.0));
        assert_eq!(controls::get(&s, "enhance.denoise"), Some(60.0));
        assert!((s.denoise_amount() - 0.6).abs() < 1e-6);
        // the slider's range is 0 to 100; values outside it are brought in
        controls::set(&mut s, "enhance.denoise", 500.0);
        assert_eq!(s.denoise_amount(), 1.0);
        controls::set(&mut s, "enhance.denoise", -5.0);
        assert_eq!(s.denoise_amount(), 0.0);
        // switching the Detail section off switches the denoise off with it; a settings file with a bad number does nothing
        controls::set(&mut s, "enhance.denoise", 80.0);
        s.set_section_enabled("detail", false);
        assert_eq!(s.denoise_amount(), 0.0);
        s.set_section_enabled("detail", true);
        s.enhance.denoise = f64::NAN;
        assert_eq!(s.denoise_amount(), 0.0);
        // it is part of Detail: a reset of the section clears it
        controls::set(&mut s, "enhance.denoise", 40.0);
        s.reset_section(Section::Detail);
        assert_eq!(s.enhance.denoise, 0.0);
        // The later independent switch preserves Amount when off, and can be on at zero.
        controls::set(&mut s, "enhance.denoise", 75.0);
        s.enhance.denoise_on = Some(false);
        assert_eq!(s.denoise_amount(), 0.0);
        assert_eq!(s.enhance.denoise, 75.0);
        s.enhance.denoise_on = Some(true);
        assert_eq!(s.denoise_amount(), 0.75);
        controls::set(&mut s, "enhance.denoise", 0.0);
        assert!(s.enhance.denoise_enabled());
        s.reset_section(Section::Detail);
        assert_eq!(s.enhance.denoise_on, None);
    }

    #[test]
    fn detail_copies_the_entire_denoiser_identity_or_clears_it() {
        let original = DevelopSettings::default();
        let saved = original.to_json();
        assert!(saved["enhance"].get("denoise_model").is_none());
        assert_eq!(DevelopSettings::from_json(&saved).unwrap().hash64(), original.hash64());

        let mut target = original.clone();
        target.enhance.denoise_model = Some(DenoiseModelPin { id: "external".into(), version: "1".into(), sha256: Some("a".repeat(64)) });
        assert!(target.is_unedited());
        assert_ne!(target.hash64(), original.hash64());
        target.enhance.denoise_on = Some(false);

        let mut picked = original.clone();
        picked.enhance.denoise_model = Some(DenoiseModelPin { id: "builtin".into(), version: "5".into(), sha256: None });
        let groups = &[SettingsGroup::Detail];
        let patch = extract_groups(&picked, groups);
        assert_eq!(apply_partial(&target, &patch, 0.25).enhance.denoise_model, target.enhance.denoise_model);
        for amount in [0.5, 1.0] {
            let applied = apply_partial(&target, &patch, amount);
            assert_eq!(applied.enhance.denoise_model, picked.enhance.denoise_model);
            assert!(applied.enhance.denoise_on.is_none());
        }
        let cleared = apply_partial(&target, &extract_groups(&original, groups), 1.0);
        assert_eq!(cleared.enhance, original.enhance);
        picked.reset_section(Section::Detail);
        assert!(picked.enhance.denoise_model.is_none());
    }

    #[test]
    fn next_mask_id_after_the_highest_id_is_unused() {
        // ids come from files, pastes and agents: one at the limit must not overflow (a panic in
        // debug builds) or wrap to an id another mask has
        let mut s = DevelopSettings::default();
        assert_eq!(s.next_mask_id(), 1);
        s.masks = vec![Mask { id: u32::MAX, ..Default::default() }, Mask { id: 1, ..Default::default() }];
        let next = s.next_mask_id();
        assert!(!s.masks.iter().any(|m| m.id == next), "{next}");
        assert_eq!(next, 2);
    }

    /// The Edit panel marks a section that holds a change from the photo's starting settings (issue #5674), and only
    /// that one.
    #[test]
    fn panels_differ_where_the_settings_differ() {
        const PANELS: [&str; 8] = ["light", "color", "effects", "detail", "optics", "lensBlur", "channelMixer", "calibration"];
        let base = DevelopSettings::for_raw(5200.0, 4.0);
        let marked = |s: &DevelopSettings| PANELS.into_iter().filter(|p| s.panel_differs(&base, p)).collect::<Vec<_>>();
        assert!(marked(&base).is_empty(), "the starting settings differ from themselves nowhere");

        let mut exposed = base.clone();
        exposed.light.exposure = 0.5;
        assert_eq!(marked(&exposed), ["light"]);
        exposed.light.exposure = 0.0;
        assert!(marked(&exposed).is_empty(), "the mark goes with the last change");

        let mut curved = base.clone();
        curved.curve.master =
            vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(0.5, 0.6), lightcraft_geom::Point::new(1.0, 1.0)];
        assert_eq!(marked(&curved), ["light"], "a tone curve edit belongs to Light");

        // a point curve that still draws the identity is not an edit
        let mut straight = base.clone();
        straight.curve.master =
            vec![lightcraft_geom::Point::new(0.0, 0.0), lightcraft_geom::Point::new(0.5, 0.5), lightcraft_geom::Point::new(1.0, 1.0)];
        assert!(marked(&straight).is_empty());

        // a bokeh shape alone is a Lens Blur edit, and going back to Circle clears it
        let mut ringed = base.clone();
        ringed.lens_blur.bokeh = Bokeh::Ring;
        assert_eq!(marked(&ringed), ["lensBlur"]);
        let mut reset = ringed.clone();
        ringed.lens_blur.bokeh = Bokeh::Circle;
        assert!(marked(&ringed).is_empty());
        reset.reset_section(Section::LensBlur);
        assert!(marked(&reset).is_empty(), "resetting the section clears it too");

        // a switch left explicitly off at amount 0 renders as the unset one
        let mut switched = base.clone();
        switched.enhance.denoise_on = Some(false);
        switched.optics.ai_defringe_on = Some(false);
        assert!(marked(&switched).is_empty());

        // As Shot is the file's own numbers: they are not an edit; leaving As Shot is
        let mut other_numbers = base.clone();
        other_numbers.wb.temp = 3000.0;
        other_numbers.wb.tint = -40.0;
        assert!(!other_numbers.panel_differs(&base, "color"));
        let mut daylight = base.clone();
        daylight.wb.mode = WbMode::Daylight;
        assert!(daylight.panel_differs(&base, "color"));

        assert!(!exposed.panel_differs(&base, "nonsense"));
        let mut all = base.clone();
        all.light.exposure = 1.0;
        all.wb.mode = WbMode::Daylight;
        assert!(!all.panel_differs(&base, "nonsense") && !all.panel_differs(&base, ""));
    }
}

#[cfg(test)]
mod glow_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn glow_style_marks_effects_when_glow_has_an_amount() {
        let mut base = DevelopSettings::default();
        let mut styled = base.clone();
        styled.effects.glow.style = GlowStyle::Streak;
        assert!(!styled.panel_differs(&base, "effects"));

        base.effects.glow.amount = 60.0;
        styled.effects.glow.amount = 60.0;
        assert!(styled.panel_differs(&base, "effects"));
    }

    #[test]
    fn glow_survives_roundtrip_copy_and_reset() {
        let s = DevelopSettings::default().merged(&json!({"effects":{"glow":{"style":"streak","amount":70,"spread":85,"direction":45}}})).unwrap();
        assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap(), s);
        let patch = extract_groups(&s, &[SettingsGroup::Effects]);
        let copied = DevelopSettings::default().merged(&patch).unwrap();
        assert_eq!(copied.effects.glow, s.effects.glow);
        let mut reset = s.clone();
        reset.reset_section(Section::Effects);
        assert_eq!(reset.effects.glow, Glow::default());
        let clamped = s.merged(&json!({"effects":{"glow":{"amount":999,"direction":999,"range":-30}}})).unwrap();
        assert_eq!(clamped.effects.glow.amount, 100.0);
        assert_eq!(clamped.effects.glow.direction, 180.0);
        assert_eq!(clamped.effects.glow.range, 0.0);
        assert!(DevelopSettings::default().to_json().pointer("/effects/glow").is_none());
        let old = DevelopSettings::from_json(&json!({"effects":{"clarity":10}})).unwrap();
        assert_eq!(old.effects.glow, Glow::default());
    }
}
