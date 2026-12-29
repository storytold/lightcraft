//! The develop settings schema. Every field has a neutral default; serde uses `#[serde(default)]` so
//! older/newer files load (unknown fields are ignored, missing fields take defaults). The one
//! exception is `process`: missing (or unreadable), it is V1, the rendering those older files were
//! made with.

use lightcraft_geom::{CropGeometry, Homography, Orientation, Point};
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

/// The rendering process a photo's settings are interpreted by (what Lightroom calls the process
/// version). A change that would alter how existing settings render ships as a new process, so a
/// photo keeps its look until someone updates it (`develop.updateProcess`). See
/// `docs/process-versions.md`.
///
/// Stored as a plain number: one written by a newer LightCraft loads, is kept as it is, and
/// renders with the newest process this build knows ([`ProcessVersion::process`]). Reading is
/// lenient: a whole number from 0 to 2^32 - 1 (also written as `2.0`) is that process; anything
/// else (negative, fractional, too large, text, null, a list…) reads as V1, like a missing field,
/// so a damaged value never costs the rest of the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProcessVersion(pub u32);

impl<'de> Deserialize<'de> for ProcessVersion {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Whole(u64),
            Number(f64),
            Other(serde::de::IgnoredAny),
        }
        Ok(match Wire::deserialize(d)? {
            Wire::Whole(n) => u32::try_from(n).map_or_else(|_| ProcessVersion::legacy(), ProcessVersion),
            Wire::Number(x) if x.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&x) => ProcessVersion(x as u32),
            Wire::Number(_) | Wire::Other(_) => ProcessVersion::legacy(),
        })
    }
}

impl ProcessVersion {
    /// The first process: LightCraft's rendering from before process versions existed. Frozen.
    pub const V1: ProcessVersion = Process::V1.version();
    /// The process new photos and Reset get.
    pub const LATEST: ProcessVersion = Process::LATEST.version();

    /// The process of settings saved without one (catalogs, snapshots, XMP sidecars and browser
    /// libraries written before process versions existed): V1, whatever [`Self::LATEST`] becomes.
    pub fn legacy() -> ProcessVersion {
        ProcessVersion::V1
    }

    /// Saved settings leave the field out for V1, so files and preview-cache keys of settings made
    /// before process versions existed stay byte for byte what they were.
    pub fn is_legacy(&self) -> bool {
        *self == ProcessVersion::legacy()
    }

    /// The process this build renders with: the newest one it knows that isn't newer than this
    /// number (a number from a newer LightCraft renders with [`Process::LATEST`]; one below V1,
    /// which no LightCraft writes, with V1).
    pub fn process(self) -> Process {
        Process::ALL.into_iter().rev().find(|p| p.version() <= self).unwrap_or(Process::V1)
    }

    /// A process this build implements.
    pub fn is_known(self) -> bool {
        Process::ALL.iter().any(|p| p.version() == self)
    }

    /// Older than [`Self::LATEST`]: Update to Current Process applies.
    pub fn is_outdated(self) -> bool {
        self < ProcessVersion::LATEST
    }
}

/// A rendering process this build implements. Matches on it are exhaustive, so adding a process
/// makes the compiler point at every stage whose behaviour depends on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Process {
    /// The rendering of LightCraft before process versions existed (2026-10).
    V1,
    /// Highlights and Shadows keep the local contrast of the tones they move: their edge-aware base
    /// is taken of a fine median of log luminance (issue #632).
    V2,
    /// Pixel-scale sharpening with working Radius and Detail controls.
    V3,
    /// V3, with Contrast and Blacks on a raw's camera look calibrated to Lightroom: the
    /// camera curve keeps V2 Whites and fitted pointwise operators follow it
    /// (`lightcraft_pipeline::light_v3`, `docs/light-v3.md`).
    V4,
    /// V4, with a raw's tone curve rolling off into white in stops past its last fitted knot, so
    /// highlights the sensor recorded keep their detail when Exposure lifts them (issue #1632).
    V5,
    /// V5, with colour noise reduction on the linear colour differences R−Y and B−Y, leaving Y alone, with
    /// edge-aware weights from a denoised guide and a brake for isolated colour specks (issue #815).
    V6,
    /// V6, with film grain from a stack of crystal layers (after Aurélien Pierre's model): resolution
    /// independent, fading out at black and white; V1 to V6 keep their value noise.
    V7,
    /// V7, with the Highlights/Shadows base taken of log luminance without its fine detail (clamped
    /// between a fine and a 3× wider median), so gaps in dark lettering aren't lifted into bright blocks.
    V8,
    /// V8, with the checked Bradford white-balance fallback (`Mat3::IDENTITY` when a source
    /// illuminant's Bradford blue cone response is `<= 0.0`, `craft-libs#587`).
    /// `ProcessVersion(9)` names no process: a saved 9 renders as V8.
    V10,
    /// V10, calibrated against Lightroom exports of real edits: global Shadows answers large amounts
    /// compressively (`lightcraft_pipeline::finish::tone_slider`), a negative Texture smooths less
    /// (`finish::texture_slider`) and the Global grading wheel tints less (`colorops::global_wheel`).
    /// `ProcessVersion(11)` and `ProcessVersion(12)` name no process: a saved 11 or 12 renders as V10.
    V13,
    /// V13, with Heal and Remove spots pinned to the photo on the spot's edge: the correction is a
    /// membrane fill of the log ratio of photo to source, the source's fine detail is matched to its
    /// surroundings, and every spot reads its source at whole pixels
    /// (`lightcraft_pipeline::spots::HealMethod`).
    V14,
    /// V14, with brush Flow as the coverage a stroke adds per brush radius it travels, as in
    /// Lightroom: a dab adds `1 − (1 − flow)^(distance from the previous dab / radius)`, so a
    /// stroke's strength no longer depends on how densely its dabs lie; V1 to V14 add `flow` per dab.
    V15,
    /// V15, with a brush stroke's edge feathered as one dab's is: a stroke's coverage is its Flow
    /// build-up times the highest falloff of the dabs that reach a point, so overlapping dabs no
    /// longer pile their soft edges up into a hard one; V1 to V15 accumulate each dab's falloff.
    V16,
    /// V16, with Apple ProRAW's tone sliders running in Lightroom's fitted tone chain
    /// (`lightcraft_pipeline::proraw`).
    V17,
    /// V17, with Whites and the parametric curve from a fitted model, and the tone curves applied
    /// hue-preserving: Whites, the parametric and point curve in linear ProPhoto RGB, then the red, green and
    /// blue curves per channel, before the colour stage (`lightcraft_pipeline::curve_stage`,
    /// `docs/curve-stage.md`). Global Shadows takes its amount linearly again, without V13's easing
    /// (`lightcraft_pipeline::finish::tone_slider`, `docs/hs-range.md`).
    V18,
    /// V18 with signed shadow samples retained through RAW joint colour noise reduction.
    V19,
    /// V19, with Exposure on a display-referred source (a JPEG, PNG or TIFF) compressing towards white instead of
    /// clipping: past half of white a brightening gain follows a shoulder that keeps every lighter tone lighter and
    /// puts white on white, and what is already above white grows with the gain, so raising Exposure never darkens
    /// a pixel (`lightcraft_pipeline::finish::expose`, issue #4586); V1 to V19 multiply by the gain.
    /// `ProcessVersion(20)` and `ProcessVersion(21)` name no process: a saved 20 or 21 renders as V19.
    V22,
    /// V22, with an imported camera profile's own tone curve (a `.dcp`'s `ProfileToneCurve`) applied hue preserving
    /// on linear ProPhoto channels, as Adobe applies it, instead of on luminance
    /// (`lightcraft_pipeline::SourceInfo::camera_tone_rgb`, issue #5147); V1 to V22 keep it on luminance.
    V23,
    /// V23, with the vignette's Paint style flattening the corner onto a paint level of its own
    /// (`lightcraft_pipeline::finish::PAINT_LEVEL`) instead of rendering as Color (issue #905); V1 to V23
    /// render Paint like Color.
    V24,
    /// V24 with a positive cone-response floor for Bradford white balance at extreme tint (issue #5615).
    /// `ProcessVersion(25)` names no process and renders as V24 in this build.
    V26,
    /// V26 with the fitted camera chroma constrained along each colour ray (#3865).
    /// `ProcessVersion(27)` names no process and renders as V26 in this build.
    V28,
    /// V28 with a guided patch dark channel and a gentler Dehaze response (#1237).
    /// Process 29 is reserved by #5563 and renders as V28 in this build.
    V30,
    /// V30, with global Blacks on a raw (outside the ProRAW chain, with its own camera curve, the fitted
    /// default curve or the generic curve) moving the shadows in even steps: one operator after the tone map and
    /// Contrast that scales the fitted Blacks displacements in proportion to the slider
    /// (`lightcraft_pipeline::light_v3`, issue #1371); V1 to V30 keep their Blacks.
    V31,
    /// V31, with local Moiré and positive local Noise blurring each pixel's chromaticity weighted by its luminance over
    /// the luminance around it (`lightcraft_pipeline::local::chroma_plane`, issue #2866), so dark noisy pixels no longer
    /// tint the shadows of a mask; V1 to V31 average every pixel's chromaticity alike.
    /// Processes 32 to 36 are taken by open work and render as V31 in this build.
    V37,
    /// V37, with Vibrance on a raw acting on the scene's light right before the tone curve, by a rule measured
    /// against Lightroom (`lightcraft_pipeline::vibrance_stage`, `docs/vibrance-stage.md`, issue #521); V1 to V37
    /// scale OkLCh chroma after the tone map.
    /// Processes 38 to 40 are taken by open work and render as V37 in this build.
    V41,
}

impl Process {
    /// Every process, oldest first (`ProcessVersion(9)` names none and renders as V8; 11 and 12 name none and
    /// render as V10; 20 and 21 name none and render as V19; 25 names none and renders as V24; 27 names none and
    /// renders as V26; 29 names none and renders as V28; 32 to 36 name none and render as V31; 38 to 40
    /// name none and render as V37).
    pub const ALL: [Process; 25] = [
        Process::V1,
        Process::V2,
        Process::V3,
        Process::V4,
        Process::V5,
        Process::V6,
        Process::V7,
        Process::V8,
        Process::V10,
        Process::V13,
        Process::V14,
        Process::V15,
        Process::V16,
        Process::V17,
        Process::V18,
        Process::V19,
        Process::V22,
        Process::V23,
        Process::V24,
        Process::V26,
        Process::V28,
        Process::V30,
        Process::V31,
        Process::V37,
        Process::V41,
    ];
    pub const LATEST: Process = Process::V41;

    pub const fn version(self) -> ProcessVersion {
        match self {
            Process::V1 => ProcessVersion(1),
            Process::V2 => ProcessVersion(2),
            Process::V3 => ProcessVersion(3),
            Process::V4 => ProcessVersion(4),
            Process::V5 => ProcessVersion(5),
            Process::V6 => ProcessVersion(6),
            Process::V7 => ProcessVersion(7),
            Process::V8 => ProcessVersion(8),
            Process::V10 => ProcessVersion(10),
            Process::V13 => ProcessVersion(13),
            Process::V14 => ProcessVersion(14),
            Process::V15 => ProcessVersion(15),
            Process::V16 => ProcessVersion(16),
            Process::V17 => ProcessVersion(17),
            Process::V18 => ProcessVersion(18),
            Process::V19 => ProcessVersion(19),
            Process::V22 => ProcessVersion(22),
            Process::V23 => ProcessVersion(23),
            Process::V24 => ProcessVersion(24),
            Process::V26 => ProcessVersion(26),
            Process::V28 => ProcessVersion(28),
            Process::V30 => ProcessVersion(30),
            Process::V31 => ProcessVersion(31),
            Process::V37 => ProcessVersion(37),
            Process::V41 => ProcessVersion(41),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DevelopSettings {
    /// Schema version of this structure (not the rendering process, see `process`).
    pub version: u32,
    /// The rendering process ([`ProcessVersion`]): the latest for new settings, V1 for settings
    /// saved without the field (the field-level default: not the struct's `Default`) or with a
    /// value that isn't a process number.
    #[serde(default = "ProcessVersion::legacy", skip_serializing_if = "ProcessVersion::is_legacy")]
    pub process: ProcessVersion,
    /// Convert Negative: a scanned film negative rendered as a positive, first in the scene-linear
    /// stage (after the geometry stage).
    /// Not written while it is the default, so settings of ordinary photos keep their JSON and
    /// `hash64` (and every cached preview stays valid).
    #[serde(skip_serializing_if = "Negative::is_default")]
    pub negative: Negative,
    /// Fit this RAW's colour to its infrared preview. This belongs to the photo, not a creative profile.
    #[serde(skip_serializing_if = "is_false")]
    pub infrared: bool,
    pub profile: Profile,
    pub treatment: Treatment,
    pub wb: WhiteBalance,
    pub light: Light,
    /// HDR editing: highlights above SDR white, and the SDR rendition derived from them. Not written while it is
    /// the default, so settings without HDR keep their JSON and `hash64` (and every cached preview stays valid).
    #[serde(skip_serializing_if = "Hdr::is_default")]
    pub hdr: Hdr,
    pub curve: ToneCurve,
    pub color: ColorAdj,
    pub mixer: Mixer,
    /// Point Color: up to [`MAX_POINT_COLORS`] sampled colours, each with its own adjustment.
    pub point_colors: Vec<PointColor>,
    pub bw_mix: BwMix,
    pub grading: ColorGrading,
    pub effects: Effects,
    pub vignette: Vignette,
    pub grain: Grain,
    pub detail: Detail,
    pub optics: Optics,
    pub geometry: Geometry,
    pub crop: Crop,
    pub orientation: Orientation,
    pub masks: Vec<Mask>,
    pub spots: Vec<Spot>,
    /// Red eye corrections; the first [`MAX_RED_EYES`] render.
    pub red_eye: Vec<RedEye>,
    pub lens_blur: LensBlur,
    pub enhance: Enhance,
    /// Camera calibration: shadows tint and primary hue/saturation (applied before tone mapping).
    pub calibration: Calibration,
    /// RGB channel mixer; see [`ChannelMixer`] for where it runs and how it is stored (left out of the JSON while it
    /// is the identity).
    #[serde(skip_serializing_if = "ChannelMixer::is_identity")]
    pub channel_mixer: ChannelMixer,
    /// Section on/off toggles (the "eye" buttons on panel headers): section id → enabled.
    pub disabled_sections: Vec<String>,
}

impl Default for DevelopSettings {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            process: ProcessVersion::LATEST,
            negative: Negative::default(),
            infrared: false,
            profile: Profile::default(),
            treatment: Treatment::Color,
            wb: WhiteBalance::default(),
            light: Light::default(),
            hdr: Hdr::default(),
            curve: ToneCurve::default(),
            color: ColorAdj::default(),
            mixer: Mixer::default(),
            point_colors: Vec::new(),
            bw_mix: BwMix::default(),
            grading: ColorGrading::default(),
            effects: Effects::default(),
            vignette: Vignette::default(),
            grain: Grain::default(),
            detail: Detail::default(),
            optics: Optics::default(),
            geometry: Geometry::default(),
            crop: Crop::default(),
            orientation: Orientation::Normal,
            masks: Vec::new(),
            spots: Vec::new(),
            red_eye: Vec::new(),
            lens_blur: LensBlur::default(),
            enhance: Enhance::default(),
            calibration: Calibration::default(),
            channel_mixer: ChannelMixer::default(),
            disabled_sections: Vec::new(),
        }
    }
}

/// Convert Negative: the photo is a scan of a film negative (a camera or scanner capture of colour
/// or black-and-white film), rendered as a positive by the film model of `lightcraft-film`. The
/// conversion opens the scene-linear stage, after the geometry stage, and the stages after it edit
/// the positive as usual.
///
/// What belongs to the scan (the film base, each channel's black and white point, the neutral
/// balance) is a whole-scan measurement kept in [`Negative::measured`], so every render of the
/// photo converts with the same numbers. This crate only stores and applies it; the engine's
/// `develop.negative` and `develop.negativePick` measure the scan and switch the conversion on.
/// What belongs to the film is the
/// [`Negative::preset`]; the sliders are the panel's. Without [`Negative::advanced`] the preset
/// and the basic sliders apply; with it the rest apply too.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Negative {
    pub enabled: bool,
    /// The Advanced panel: the film base and gray point picked from the scan, tone, white balance
    /// and colour controls apply. Off, the conversion is the Simple one and those are ignored.
    pub advanced: bool,
    /// The film preset's name (`lightcraft_film::PRESETS`; any spelling, unknown names are
    /// Standard).
    pub preset: String,
    /// Stops.
    pub exposure: f64,
    /// −50..50 (the film model's units, as are the rest).
    pub brightness: f64,
    pub contrast: f64,
    pub temp: f64,
    pub tint: f64,
    pub saturation: f64,
    /// Advanced: the tone profile (`lightcraft_film::Tone` names); empty is the preset's.
    pub tone: String,
    /// Advanced: the colour model (`lightcraft_film::Look` names); empty is the preset's.
    pub look: String,
    /// Advanced: a white-balance preset (`lightcraft_film::WbPreset` names); empty is As Shot.
    pub wb: String,
    pub highlights: f64,
    pub shadows: f64,
    pub whites: f64,
    pub blacks: f64,
    /// −100..100.
    pub fade: f64,
    pub glow: f64,
    /// Stops of scene brightness between black and white (1..10).
    pub range: f64,
    /// Advanced: the film base picked from the unexposed border (linear sRGB, 0..1). Over the
    /// measured base; the measured white point still applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<[f64; 3]>,
    /// Advanced: a scan colour that should come out grey (linear sRGB, 0..1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gray: Option<[f64; 3]>,
    /// The whole-scan measurement; `None` converts from the film base alone (the picked one in
    /// Advanced, else the preset's typical mask colour).
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "complete_measurement")]
    pub measured: Option<NegativeMeasurement>,
    /// How the measurement balances colour: on (the default), it brings each channel's median to
    /// the common one, which makes a grey scene average and over-corrects a scene dominated by one
    /// colour; off, the black and white points are neutral and the scene keeps its own colour. It
    /// is the choice the stored measurement was made with, so changing it measures again. The
    /// measurement belongs to the scan and applies in Simple too, though only Advanced offers the
    /// choice. Left out of the stored JSON while on.
    #[serde(skip_serializing_if = "is_true")]
    pub measure_neutral: bool,
    /// The share of each edge the measurement leaves out (0..0.45), as the stored measurement was
    /// made with and as every later measurement of the photo is, unless it states another. It
    /// lives here, not in the measurement, so a cleared measurement keeps it. Left out of the
    /// stored JSON at [`DEFAULT_MEASURE_BORDER`].
    #[serde(skip_serializing_if = "is_default_border")]
    pub measure_border: f64,
    /// Advanced: added to the film's colour separation (its pre-saturation), -50..50; 0 keeps the preset's.
    #[serde(skip_serializing_if = "is_zero")]
    pub separation: f64,
    /// Advanced: hue (degrees) of the highlight toning added to the preset's.
    #[serde(skip_serializing_if = "is_zero")]
    pub highlight_hue: f64,
    /// Advanced: strength of that toning (0 adds none).
    #[serde(skip_serializing_if = "is_zero")]
    pub highlight_amount: f64,
    /// Advanced: how far down the tones the highlight toning reaches.
    #[serde(skip_serializing_if = "is_default_reach")]
    pub highlight_reach: f64,
    /// Advanced: hue (degrees) of the shadow toning added to the preset's.
    #[serde(skip_serializing_if = "is_zero")]
    pub shadow_hue: f64,
    /// Advanced: strength of that toning.
    #[serde(skip_serializing_if = "is_zero")]
    pub shadow_amount: f64,
    /// Advanced: how far up the tones the shadow toning reaches.
    #[serde(skip_serializing_if = "is_default_reach")]
    pub shadow_reach: f64,
    /// Advanced: hue (degrees) of the mid-tone balance added to the preset's.
    #[serde(skip_serializing_if = "is_zero")]
    pub mid_hue: f64,
    /// Advanced: strength of the mid-tone balance.
    #[serde(skip_serializing_if = "is_zero")]
    pub mid_amount: f64,
    /// Advanced: roll-off of the highlights into white.
    #[serde(skip_serializing_if = "is_zero")]
    pub highlight_rolloff: f64,
    /// Advanced: roll-off of the shadows into black.
    #[serde(skip_serializing_if = "is_zero")]
    pub shadow_rolloff: f64,
}

/// The border a photo's measurement leaves out until one is stated: 8 % of each edge.
pub const DEFAULT_MEASURE_BORDER: f64 = 0.08;

/// How far the highlight and shadow toning reach until a photo states another (0..100): the film
/// model's own default.
pub const DEFAULT_TONING_REACH: f64 = 30.0;

fn is_default_reach(v: &f64) -> bool {
    *v == DEFAULT_TONING_REACH
}

fn is_default_border(b: &f64) -> bool {
    *b == DEFAULT_MEASURE_BORDER
}

fn is_true(b: &bool) -> bool {
    *b
}

/// A measurement that states all of `base`, `black` and `white` (the balance defaults to none);
/// one that leaves a level out is no measurement, as a missing level would read as an extreme
/// point nobody measured.
fn complete_measurement<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<NegativeMeasurement>, D::Error> {
    #[derive(Deserialize)]
    struct Stated {
        base: Option<[f64; 3]>,
        black: Option<[f64; 3]>,
        white: Option<[f64; 3]>,
        balance: Option<[f64; 3]>,
    }
    let stated = Option::<Stated>::deserialize(d)?;
    Ok(stated.and_then(|m| Some(NegativeMeasurement { base: m.base?, black: m.black?, white: m.white?, balance: m.balance.unwrap_or([1.0; 3]) })))
}

/// Whether `v` reads as a stored measurement, as [`complete_measurement`] reads it: an object with all its levels. One
/// without them (`{}`, say) is no measurement.
pub(crate) fn is_complete_measurement(v: &serde_json::Value) -> bool {
    complete_measurement(v).ok().flatten().is_some()
}

impl Default for Negative {
    fn default() -> Self {
        Self {
            enabled: false,
            advanced: false,
            preset: "Standard".into(),
            exposure: 0.0,
            brightness: 0.0,
            contrast: 0.0,
            temp: 0.0,
            tint: 0.0,
            saturation: 0.0,
            tone: String::new(),
            look: String::new(),
            wb: String::new(),
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            fade: 0.0,
            glow: 0.0,
            range: 3.0,
            base: None,
            gray: None,
            measured: None,
            measure_neutral: true,
            measure_border: DEFAULT_MEASURE_BORDER,
            separation: 0.0,
            highlight_hue: 0.0,
            highlight_amount: 0.0,
            highlight_reach: DEFAULT_TONING_REACH,
            shadow_hue: 0.0,
            shadow_amount: 0.0,
            shadow_reach: DEFAULT_TONING_REACH,
            mid_hue: 0.0,
            mid_amount: 0.0,
            highlight_rolloff: 0.0,
            shadow_rolloff: 0.0,
        }
    }
}

impl Default for NegativeMeasurement {
    /// No measurement: the levels at 0 and the balance neutral (1 = none).
    fn default() -> Self {
        Self { base: [0.0; 3], black: [0.0; 3], white: [0.0; 3], balance: [1.0; 3] }
    }
}

/// A tint hue in degrees brought into 0..360 by going round the circle (400° is 40°, −30° is 330°). A hue
/// already in 0..=360 is kept as it is, so the slider's end stays at 360. Not finite: `default`.
pub(crate) fn wrap_hue(v: f64, default: f64) -> f64 {
    if !v.is_finite() {
        default
    } else if (0.0..=360.0).contains(&v) {
        v
    } else {
        v.rem_euclid(360.0)
    }
}

impl Negative {
    pub fn is_default(&self) -> bool {
        *self == Negative::default()
    }

    /// `self` with every number finite and inside its control's range, and every scan colour in
    /// 0..1 (a value that is not a number becomes the default, as [`controls::ControlSpec::clamp`]
    /// does). Settings read from a file or a client are untrusted until they pass here.
    pub fn sanitized(&self) -> Negative {
        let fit = |v: f64, lo: f64, hi: f64, d: f64| if v.is_finite() { v.clamp(lo, hi) } else { d };
        let unit = |c: [f64; 3]| c.map(|v| fit(v, 0.0, 1.0, 0.0));
        let mut n = self.clone();
        n.exposure = fit(n.exposure, -5.0, 5.0, 0.0);
        for v in [
            &mut n.brightness,
            &mut n.contrast,
            &mut n.temp,
            &mut n.tint,
            &mut n.saturation,
            &mut n.highlights,
            &mut n.shadows,
            &mut n.whites,
            &mut n.blacks,
        ] {
            *v = fit(*v, -50.0, 50.0, 0.0);
        }
        n.fade = fit(n.fade, -100.0, 100.0, 0.0);
        n.glow = fit(n.glow, -100.0, 100.0, 0.0);
        n.range = fit(n.range, 1.0, 10.0, 3.0);
        n.measure_border = fit(n.measure_border, 0.0, 0.45, DEFAULT_MEASURE_BORDER);
        n.separation = fit(n.separation, -50.0, 50.0, 0.0);
        n.highlight_hue = wrap_hue(n.highlight_hue, 0.0);
        n.highlight_amount = fit(n.highlight_amount, 0.0, 100.0, 0.0);
        n.highlight_reach = fit(n.highlight_reach, 0.0, 100.0, DEFAULT_TONING_REACH);
        n.shadow_hue = wrap_hue(n.shadow_hue, 0.0);
        n.shadow_amount = fit(n.shadow_amount, 0.0, 100.0, 0.0);
        n.shadow_reach = fit(n.shadow_reach, 0.0, 100.0, DEFAULT_TONING_REACH);
        n.mid_hue = wrap_hue(n.mid_hue, 0.0);
        n.mid_amount = fit(n.mid_amount, 0.0, 100.0, 0.0);
        n.highlight_rolloff = fit(n.highlight_rolloff, 0.0, 100.0, 0.0);
        n.shadow_rolloff = fit(n.shadow_rolloff, 0.0, 100.0, 0.0);
        n.base = n.base.map(unit);
        n.gray = n.gray.map(unit);
        n.measured = n.measured.map(|m| NegativeMeasurement {
            base: unit(m.base),
            black: unit(m.black),
            white: unit(m.white),
            balance: m.balance.map(|v| fit(v, 0.4, 2.5, 1.0)),
        });
        n
    }
}

/// A scan's measurement for [`Negative`]: scan values in linear sRGB, 0..1, per channel.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NegativeMeasurement {
    /// The film base (unexposed film): scene black.
    pub base: [f64; 3],
    /// The brightest value that still counts as exposed, and the densest: black and white.
    pub black: [f64; 3],
    pub white: [f64; 3],
    /// Per-channel mid-tone gammas that make the scene average grey (1 = none).
    pub balance: [f64; 3],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Treatment {
    #[default]
    Color,
    Bw,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// Profile id from the profile registry (e.g. `lc.color`, `lc.vivid`, `lc.mono`).
    pub id: String,
    /// Creative profile amount 0..200 (%).
    pub amount: f64,
    /// Render the raw's own local tone mapping (DNG `ProfileGainTableMap`, Apple ProRAW), as the
    /// camera does. Off: rendered as Lightroom Classic does, without it. Omitted when off, so
    /// settings without it keep their JSON (and hash).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub camera_local_tone: bool,
}

impl Default for Profile {
    fn default() -> Self {
        Self { id: "lc.color".into(), amount: 100.0, camera_local_tone: false }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WbMode {
    #[default]
    AsShot,
    Auto,
    Daylight,
    Cloudy,
    Shade,
    Tungsten,
    Fluorescent,
    Flash,
    Custom,
}

impl WbMode {
    pub const ALL: [WbMode; 9] = [
        WbMode::AsShot,
        WbMode::Auto,
        WbMode::Daylight,
        WbMode::Cloudy,
        WbMode::Shade,
        WbMode::Tungsten,
        WbMode::Fluorescent,
        WbMode::Flash,
        WbMode::Custom,
    ];
    pub fn label(self) -> &'static str {
        match self {
            WbMode::AsShot => "As Shot",
            WbMode::Auto => "Auto",
            WbMode::Daylight => "Daylight",
            WbMode::Cloudy => "Cloudy",
            WbMode::Shade => "Shade",
            WbMode::Tungsten => "Tungsten",
            WbMode::Fluorescent => "Fluorescent",
            WbMode::Flash => "Flash",
            WbMode::Custom => "Custom",
        }
    }
    /// Preset temperature/tint for raw files with a Kelvin scale (K, tint): the CIE daylight series D55 / D65 /
    /// D75 (5503, 6504, 7504 K; CIE 15:2004) for Daylight / Cloudy / Shade, CIE Illuminant A (2856 K) for
    /// Tungsten, a typical cool-white fluorescent (CIE F2, 4230 K, is the lamp; 3800 K with a magenta correction
    /// is what a camera's preset neutralises) and a flash at daylight; the tints are the small magenta
    /// corrections daylight-series whites need above the Planckian locus, as Lightroom's presets of the same
    /// names show them in its panel (observed values, no Adobe data). On the relative scale (rendered files, raws
    /// without matrices) `develop.wb` scales them around 6500 K = as shot.
    pub fn preset(self) -> Option<(f64, f64)> {
        match self {
            WbMode::Daylight => Some((5500.0, 10.0)),
            WbMode::Cloudy => Some((6500.0, 10.0)),
            WbMode::Shade => Some((7500.0, 10.0)),
            WbMode::Tungsten => Some((2850.0, 0.0)),
            WbMode::Fluorescent => Some((3800.0, 21.0)),
            WbMode::Flash => Some((5500.0, 0.0)),
            _ => None,
        }
    }
}

/// Which scale a [`WhiteBalance`]'s `temp` / `tint` were written on.
///
/// Raws whose camera has colour matrices (in the file, or measured for the model) edit white balance in Kelvin;
/// before that, raws without matrices in the file were all edited relative to their as-shot look, where 6500 K / 0
/// means *as shot*. Settings written then carry no scale and keep that meaning (`Legacy`): the pipeline turns them
/// into the same colour change on the Kelvin scale (`lightcraft_pipeline::local::legacy_to_kelvin`), so no photo's
/// look changes. Settings written on the Kelvin scale say so (`Kelvin`). The scale is irrelevant on files the
/// Kelvin scale does not reach (rendered photos, raws without matrices): their values keep the relative meaning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WbScale {
    /// Written before the scale existed, or by a preset / partial JSON without one: relative (6500 K / 0 = as shot)
    /// on a raw developed from a fitted look, Kelvin on a raw whose file carries matrices. Not written.
    #[default]
    Legacy,
    /// Absolute Kelvin and tint, as Lightroom writes them for raws.
    Kelvin,
}

impl WbScale {
    fn is_legacy(&self) -> bool {
        *self == WbScale::Legacy
    }
}

/// White balance. For raw files with colour matrices `temp` is the scene illuminant in Kelvin (`scale` says the
/// values were written on that scale); for rendered files (JPEG etc.) and raws without matrices the image is
/// assumed D65-balanced and `temp`/`tint` are the same model with an "as shot" of 6500 K / 0 (the UI shows a
/// relative −100..100 scale for those, like Lightroom).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WhiteBalance {
    pub mode: WbMode,
    pub temp: f64,
    /// Correction direction: negative adds green, positive adds magenta.
    pub tint: f64,
    /// The scale `temp` / `tint` were written on; left out of the JSON when [`WbScale::Legacy`], so settings
    /// from before it existed read and write unchanged.
    #[serde(skip_serializing_if = "WbScale::is_legacy")]
    pub scale: WbScale,
}

impl Default for WhiteBalance {
    fn default() -> Self {
        // (`Legacy`, like an absent field: a default photo's settings JSON stays what it was; the engine marks the
        // scale when white balance is written on a raw that has one, `lightcraft_pipeline::local::normalize_wb`)
        Self { mode: WbMode::AsShot, temp: 6500.0, tint: 0.0, scale: WbScale::Legacy }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Light {
    pub exposure: f64,
    pub contrast: f64,
    pub highlights: f64,
    pub shadows: f64,
    pub whites: f64,
    pub blacks: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToneCurve {
    pub highlights: f64,
    pub lights: f64,
    pub darks: f64,
    pub shadows: f64,
    /// Region split points (percent), Lightroom defaults 25/50/75.
    pub split_shadows: f64,
    pub split_mid: f64,
    pub split_highlights: f64,
    /// Point curves in 0..1 (identity = empty or [(0,0),(1,1)]).
    pub master: Vec<Point>,
    pub red: Vec<Point>,
    pub green: Vec<Point>,
    pub blue: Vec<Point>,
    /// Refine Saturation 0..100: 100 keeps the saturation a curve produces, lower values pull it
    /// back towards the saturation before the curve (strong contrast curves oversaturate).
    pub refine_saturation: f64,
}

impl Default for ToneCurve {
    fn default() -> Self {
        Self {
            highlights: 0.0,
            lights: 0.0,
            darks: 0.0,
            shadows: 0.0,
            split_shadows: 25.0,
            split_mid: 50.0,
            split_highlights: 75.0,
            master: Vec::new(),
            red: Vec::new(),
            green: Vec::new(),
            blue: Vec::new(),
            refine_saturation: 100.0,
        }
    }
}

impl ToneCurve {
    /// Fewer than two distinct x values (counted as the spline counts them: finite points sorted by x,
    /// those within 1e-9 of the one before merged, which it draws as the identity), or points on the
    /// diagonal that reach both corners. Ends moved in along the diagonal are not: the curve holds flat
    /// below the black point and above the white one.
    pub fn point_curve_is_identity(pts: &[Point]) -> bool {
        let mut p: Vec<&Point> = pts.iter().filter(|p| p.x.is_finite() && p.y.is_finite()).collect();
        p.sort_by(|a, b| a.x.total_cmp(&b.x));
        p.dedup_by(|a, b| (a.x - b.x).abs() < 1e-9);
        if p.len() < 2 {
            return true;
        }
        let (lo, hi) = (p[0].x, p[p.len() - 1].x);
        p.iter().all(|p| (p.x - p.y).abs() < 1e-9) && lo <= 1e-9 && hi >= 1.0 - 1e-9
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorAdj {
    pub vibrance: f64,
    pub saturation: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hsl {
    pub hue: f64,
    pub sat: f64,
    pub lum: f64,
}

/// The 8 colour-mixer bands in Lightroom order.
pub const MIXER_BANDS: [&str; 8] = ["red", "orange", "yellow", "green", "aqua", "blue", "purple", "magenta"];
/// Centre hue of each band in degrees (sRGB-ish HSV hue).
pub const MIXER_HUES: [f64; 8] = [0.0, 30.0, 60.0, 120.0, 180.0, 225.0, 270.0, 315.0];

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mixer {
    pub red: Hsl,
    pub orange: Hsl,
    pub yellow: Hsl,
    pub green: Hsl,
    pub aqua: Hsl,
    pub blue: Hsl,
    pub purple: Hsl,
    pub magenta: Hsl,
}

impl Mixer {
    pub fn bands(&self) -> [Hsl; 8] {
        [self.red, self.orange, self.yellow, self.green, self.aqua, self.blue, self.purple, self.magenta]
    }
    pub fn is_neutral(&self) -> bool {
        self.bands().iter().all(|b| *b == Hsl::default())
    }
}

/// Most Point Color samples per photo (Lightroom's limit).
pub const MAX_POINT_COLORS: usize = 8;

/// One Point Color sample: a colour picked on the image (OkLCh, at the stage where Point Color
/// applies: after the colour mixer) and the adjustment of the colours around it. The range is a
/// box in OkLCh around the sample, widened by `range` (overall) and the per-axis widths, with a
/// soft edge.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointColor {
    /// Sampled OkLab lightness (0..1).
    pub lum: f64,
    /// Sampled OkLCh chroma (0..~0.37).
    pub chroma: f64,
    /// Sampled OkLCh hue, degrees.
    pub hue: f64,
    /// Hue shift −100..100 (±~29° at the sample).
    pub hue_shift: f64,
    /// Saturation shift −100..100 (chroma scale).
    pub sat_shift: f64,
    /// Luminance shift −100..100.
    pub lum_shift: f64,
    /// −100 compresses the colour spread within the range towards the sample (evens out e.g.
    /// skin), +100 expands it.
    pub variance: f64,
    /// Overall range 0..100 (scales all three widths).
    pub range: f64,
    pub hue_range: f64,
    pub sat_range: f64,
    pub lum_range: f64,
}

impl Default for PointColor {
    fn default() -> Self {
        Self {
            lum: 0.5,
            chroma: 0.1,
            hue: 0.0,
            hue_shift: 0.0,
            sat_shift: 0.0,
            lum_shift: 0.0,
            variance: 0.0,
            range: 50.0,
            hue_range: 50.0,
            sat_range: 50.0,
            lum_range: 50.0,
        }
    }
}

impl PointColor {
    /// True when the sample changes nothing.
    pub fn is_neutral(&self) -> bool {
        self.hue_shift == 0.0 && self.sat_shift == 0.0 && self.lum_shift == 0.0 && self.variance == 0.0
    }
}

/// B&W mix (used when treatment = Bw): per-band luminance contribution −100..100.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BwMix {
    pub red: f64,
    pub orange: f64,
    pub yellow: f64,
    pub green: f64,
    pub aqua: f64,
    pub blue: f64,
    pub purple: f64,
    pub magenta: f64,
}

impl BwMix {
    pub fn bands(&self) -> [f64; 8] {
        [self.red, self.orange, self.yellow, self.green, self.aqua, self.blue, self.purple, self.magenta]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wheel {
    /// Hue in degrees 0..360.
    pub hue: f64,
    /// Saturation 0..100.
    pub sat: f64,
    /// Luminance −100..100.
    pub lum: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorGrading {
    pub shadows: Wheel,
    pub midtones: Wheel,
    pub highlights: Wheel,
    pub global: Wheel,
    /// 0..100, default 50.
    pub blending: f64,
    /// −100..100.
    pub balance: f64,
}

impl Default for ColorGrading {
    fn default() -> Self {
        Self {
            shadows: Wheel::default(),
            midtones: Wheel::default(),
            highlights: Wheel::default(),
            global: Wheel::default(),
            blending: 50.0,
            balance: 0.0,
        }
    }
}

impl ColorGrading {
    pub fn is_neutral(&self) -> bool {
        [self.shadows, self.midtones, self.highlights, self.global].iter().all(|w| w.sat == 0.0 && w.lum == 0.0)
    }
}

/// Camera calibration (Lightroom Classic's Calibration panel): a green/magenta tint of the shadows,
/// and a hue rotation / saturation scale of each working-space primary (−100..100), i.e. a
/// white-preserving 3×3 matrix applied in scene-linear light before tone mapping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Calibration {
    pub shadows_tint: f64,
    pub red_hue: f64,
    pub red_sat: f64,
    pub green_hue: f64,
    pub green_sat: f64,
    pub blue_hue: f64,
    pub blue_sat: f64,
}

impl Calibration {
    /// (hue, saturation) of the red, green and blue primaries.
    pub fn primaries(&self) -> [(f64, f64); 3] {
        [(self.red_hue, self.red_sat), (self.green_hue, self.green_sat), (self.blue_hue, self.blue_sat)]
    }
    pub fn is_neutral(&self) -> bool {
        *self == Calibration::default()
    }
}

/// One output channel of the [`ChannelMixer`]: how much of the red, green and blue input it takes, in percent.
/// Each field ranges over −200..200 (the `channelMixer.*` controls); 100 is all of that input, 0 none of it, and a
/// negative value subtracts it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MixRow {
    /// Share of the red input, in percent (−200..200).
    pub red: f64,
    /// Share of the green input, in percent (−200..200).
    pub green: f64,
    /// Share of the blue input, in percent (−200..200).
    pub blue: f64,
}

impl Default for MixRow {
    fn default() -> Self {
        MixRow { red: 0.0, green: 0.0, blue: 0.0 }
    }
}

/// RGB channel mixer (issue #2158): each output channel as a weighted sum of the input channels, in percent
/// (−200..200). Mainly for infrared, where it swaps red and blue or pulls down a channel white balance can't reach.
///
/// This is the one place its behaviour is described:
/// - **Working space:** scene-linear Rec.2020, after white balance and Exposure.
/// - **Order:** the mixer matrix is applied before the calibration matrix, and both before the tone map.
/// - **Identity and storage:** the default is the identity (each output 100 % of its own input, 0 % of the others),
///   which leaves the photo as it is. [`DevelopSettings::channel_mixer`] is not serialized while it is the identity,
///   so settings that never used the mixer keep their JSON and `hash64`, and every cached preview stays valid.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelMixer {
    /// The red output channel.
    pub red: MixRow,
    /// The green output channel.
    pub green: MixRow,
    /// The blue output channel.
    pub blue: MixRow,
}

impl Default for ChannelMixer {
    fn default() -> Self {
        ChannelMixer {
            red: MixRow { red: 100.0, ..MixRow::default() },
            green: MixRow { green: 100.0, ..MixRow::default() },
            blue: MixRow { blue: 100.0, ..MixRow::default() },
        }
    }
}

impl ChannelMixer {
    /// Whether this is the default mixer (each output 100 % of its own input), which renders as no mixer at all and
    /// is left out of the stored settings.
    pub fn is_identity(&self) -> bool {
        *self == ChannelMixer::default()
    }
    /// The mixer as a 3×3 matrix of percentages: rows are the red, green and blue outputs; within a row, columns
    /// are the red, green and blue inputs (−200..200; divide by 100 for the linear matrix the pipeline applies).
    pub fn rows(&self) -> [[f64; 3]; 3] {
        [self.red, self.green, self.blue].map(|r| [r.red, r.green, r.blue])
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    pub texture: f64,
    pub clarity: f64,
    pub dehaze: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VignetteStyle {
    #[default]
    HighlightPriority,
    ColorPriority,
    PaintOverlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vignette {
    pub amount: f64,
    pub midpoint: f64,
    pub roundness: f64,
    pub feather: f64,
    pub highlights: f64,
    pub style: VignetteStyle,
}

impl Default for Vignette {
    fn default() -> Self {
        Self { amount: 0.0, midpoint: 50.0, roundness: 0.0, feather: 50.0, highlights: 0.0, style: VignetteStyle::HighlightPriority }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grain {
    pub amount: f64,
    pub size: f64,
    pub roughness: f64,
    /// Seed for the procedural grain (stable per photo).
    pub seed: u32,
}

impl Default for Grain {
    fn default() -> Self {
        Self { amount: 0.0, size: 25.0, roughness: 50.0, seed: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Detail {
    pub sharpen_amount: f64,
    pub sharpen_radius: f64,
    pub sharpen_detail: f64,
    pub sharpen_masking: f64,
    pub nr_luminance: f64,
    pub nr_detail: f64,
    pub nr_contrast: f64,
    pub nr_color: f64,
    pub nr_color_detail: f64,
    pub nr_color_smoothness: f64,
    /// Replace single outlier photosites (noise spikes far above all their same-colour neighbours) in the
    /// raw mosaic before demosaicing, so they do not become coloured dots (#1345). On for newly imported
    /// raws ([`crate::DevelopSettings::for_raw`]); off for edits saved before it existed, so they look the
    /// same. Raw files only. Omitted when off, so settings saved before it keep their JSON (and hash, and with it
    /// their cached thumbnails).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub nr_outliers: bool,
}

impl Default for Detail {
    /// Lightroom's raw defaults are sharpening 40/1.0/25/0 and colour NR 25/50/50; we use neutral
    /// values for rendered files and apply raw defaults at import time (`DevelopSettings::for_raw`).
    fn default() -> Self {
        Self {
            sharpen_amount: 0.0,
            sharpen_radius: 1.0,
            sharpen_detail: 25.0,
            sharpen_masking: 0.0,
            nr_luminance: 0.0,
            nr_detail: 50.0,
            nr_contrast: 0.0,
            nr_color: 0.0,
            nr_color_detail: 50.0,
            nr_color_smoothness: 50.0,
            nr_outliers: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Optics {
    pub remove_ca: bool,
    pub lens_profile: bool,
    pub profile_distortion: f64,
    pub profile_vignetting: f64,
    pub defringe_purple_amount: f64,
    pub defringe_purple_hue_lo: f64,
    pub defringe_purple_hue_hi: f64,
    pub defringe_green_amount: f64,
    pub defringe_green_hue_lo: f64,
    pub defringe_green_hue_hi: f64,
    pub distortion: f64,
    pub vignetting: f64,
    pub vignetting_midpoint: f64,
    /// Manual lateral chromatic aberration (red/cyan, blue/yellow fringes), −100..100, added to the
    /// automatic estimate when `remove_ca` is on.
    pub ca_red: f64,
    pub ca_blue: f64,
    /// AI Defringe's Amount, 0..100 (docs/ai-defringe.md).
    #[serde(skip_serializing_if = "is_zero")]
    pub ai_defringe: f64,
    /// Whether AI Defringe is on (`None`: on when its Amount is above 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_defringe_on: Option<bool>,
}

impl Optics {
    pub fn ai_defringe_enabled(&self) -> bool {
        self.ai_defringe_on.unwrap_or(self.ai_defringe > 0.0)
    }
}

impl Default for Optics {
    fn default() -> Self {
        Self {
            remove_ca: false,
            lens_profile: false,
            profile_distortion: 100.0,
            profile_vignetting: 100.0,
            defringe_purple_amount: 0.0,
            defringe_purple_hue_lo: 30.0,
            defringe_purple_hue_hi: 70.0,
            defringe_green_amount: 0.0,
            defringe_green_hue_lo: 40.0,
            defringe_green_hue_hi: 60.0,
            distortion: 0.0,
            vignetting: 0.0,
            vignetting_midpoint: 50.0,
            ca_red: 0.0,
            ca_blue: 0.0,
            ai_defringe: 0.0,
            ai_defringe_on: None,
        }
    }
}

/// Detail and local-contrast settings the camera itself recorded in the raw file, on Camera Raw's slider scale: the
/// `camera-raw-defaults` (`crd:`) XMP that Nikon Z bodies write from their Picture Control and noise reduction
/// (issue #6397). Camera/file data like [`EmbeddedLens`], read from the file at import and, when the Import setting
/// asks for it, applied over the camera defaults to make the photo's import look. Nothing is stored on the photo
/// record. `None` fields keep LightCraft's own raw default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CameraDetail {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharpen_amount: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharpen_radius: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharpen_detail: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharpen_masking: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_luminance: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_detail: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_contrast: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_color: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_color_detail: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_color_smoothness: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clarity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub texture: Option<f64>,
}

impl CameraDetail {
    /// The recorded values over `s`, each kept within its slider's range.
    pub fn apply_to(&self, s: &mut DevelopSettings) {
        let set = |slot: &mut f64, v: Option<f64>, id: &str| {
            if let Some(v) = v.filter(|v| v.is_finite()) {
                *slot = crate::controls::find(id).map_or(v, |c| c.clamp(v));
            }
        };
        let d = &mut s.detail;
        set(&mut d.sharpen_amount, self.sharpen_amount, "detail.sharpenAmount");
        set(&mut d.sharpen_radius, self.sharpen_radius, "detail.sharpenRadius");
        set(&mut d.sharpen_detail, self.sharpen_detail, "detail.sharpenDetail");
        set(&mut d.sharpen_masking, self.sharpen_masking, "detail.sharpenMasking");
        set(&mut d.nr_luminance, self.nr_luminance, "detail.nrLuminance");
        set(&mut d.nr_detail, self.nr_detail, "detail.nrDetail");
        set(&mut d.nr_contrast, self.nr_contrast, "detail.nrContrast");
        set(&mut d.nr_color, self.nr_color, "detail.nrColor");
        set(&mut d.nr_color_detail, self.nr_color_detail, "detail.nrColorDetail");
        set(&mut d.nr_color_smoothness, self.nr_color_smoothness, "detail.nrColorSmoothness");
        set(&mut s.effects.clarity, self.clarity, "effects.clarity");
        set(&mut s.effects.texture, self.texture, "effects.texture");
    }
}

/// Lens corrections embedded in the file, converted to the oriented, default-cropped image: a DNG's `OpcodeList3`
/// (`WarpRectilinear`, `FixVignetteRadial`), or a raw reader's equivalent of the camera's own correction (Panasonic /
/// Leica RW2 distortion, `lightcraft_raw`'s `vendor/rw2.rs`). This is camera/file data (stored on the photo record, not in the develop
/// settings); "Enable Profile Corrections" applies it, scaled by the profile distortion/vignetting amounts.
/// LightCraft never uses Adobe LCP lens profiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbeddedLens {
    pub warp: Option<EmbeddedWarp>,
    pub vignette: Option<EmbeddedVignette>,
    /// Where the correction came from: the file itself, or a lens database looked up by the
    /// lens named in the file (what the Optics panel says is loaded).
    #[serde(skip_serializing_if = "LensSource::is_file")]
    pub source: LensSource,
    /// A DNG 1.6 `WarpRectilinear2` chain (up to [`WARP_STAGES`] stages, in `OpcodeList3` order; each stage warps
    /// the result of the one before it). When any is set, `warp` is `None`: the chain holds every warp opcode.
    pub stages: [Option<EmbeddedWarpStage>; WARP_STAGES],
}

/// Where an [`EmbeddedLens`] came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LensSource {
    /// The file's own correction (DNG opcodes, a camera's correction a raw reader converts).
    #[default]
    File,
    /// A profile from a lensfun-format lens database, matched by the lens named in the file.
    Database,
    /// A lens database profile the user chose for the photo (issue #1049): kept when the file is read again or the
    /// database is looked up again, and preferred to the file's own correction.
    Chosen,
}

impl LensSource {
    pub fn is_file(&self) -> bool {
        *self == LensSource::File
    }

    /// A profile the catalog holds for the photo (looked up in or chosen from a lens database), not the file's own.
    pub fn from_database(&self) -> bool {
        matches!(self, LensSource::Database | LensSource::Chosen)
    }
}

/// Most warp stages an [`EmbeddedLens`] chain keeps.
pub const WARP_STAGES: usize = 3;

/// One DNG `WarpRectilinear2` (or a `WarpRectilinear` in a chain with one): per plane (R, G, B)
/// `[kr0 .. kr14, kt0, kt1, min_valid_radius, max_valid_radius]`. For an output point at offset
/// `d = (p − center) / radius` with `r = |d|` and `f = Σ krₚ·clamp(r, min, max)ᵖ`, the source point is
/// `center + radius · (d·f + tangential(d))`, or `d / f` for the radial part when `reciprocal`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EmbeddedWarpStage {
    pub planes: [[f64; 19]; 3],
    /// Optical centre, normalized to the oriented image (0..1).
    pub center: Point,
    /// Normalisation radius as a fraction of the oriented image's long edge.
    pub radius: f64,
    pub reciprocal: bool,
}

impl EmbeddedLens {
    /// Whether a `WarpRectilinear2` chain is set.
    pub fn has_stages(&self) -> bool {
        self.stages.iter().any(Option::is_some)
    }
}

/// DNG `WarpRectilinear`: per plane (R, G, B) `[kr0, kr1, kr2, kr3, kt0, kt1]`. For an output (corrected) point at
/// offset `d = (p − center) / radius`, the source point is `center + radius · (d·f(r²) + tangential(d))`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EmbeddedWarp {
    pub planes: [[f64; 6]; 3],
    /// Optical centre, normalized to the oriented image (0..1).
    pub center: Point,
    /// Normalisation radius as a fraction of the oriented image's long edge.
    pub radius: f64,
}

/// A DNG gain polynomial or a measured lens database attenuation. The five-element
/// array is the original catalog representation. An older reader must reject the
/// attenuation object even if a deferred upgrade has only written a journal entry.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VignettePolynomial {
    Gain([f64; 5]),
    Attenuation { attenuation: [f64; 3] },
}

// The engine hashes the lens's debug representation into per-photo preview keys. Preserve the
// original array representation for unchanged gain profiles so their previews remain usable.
impl std::fmt::Debug for VignettePolynomial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gain(k) => std::fmt::Debug::fmt(k, f),
            Self::Attenuation { attenuation } => f.debug_struct("Attenuation").field("attenuation", attenuation).finish(),
        }
    }
}

impl From<[f64; 5]> for VignettePolynomial {
    fn from(k: [f64; 5]) -> Self {
        Self::Gain(k)
    }
}

impl Default for VignettePolynomial {
    fn default() -> Self {
        Self::Gain([0.0; 5])
    }
}

impl VignettePolynomial {
    pub fn coefficients(self) -> [f64; 5] {
        match self {
            Self::Gain(k) => k,
            Self::Attenuation { attenuation: [a, b, c] } => [a, b, c, 0.0, 0.0],
        }
    }
}

/// Radial shading polynomial in `r = |p − center| / radius`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EmbeddedVignette {
    pub k: VignettePolynomial,
    pub center: Point,
    pub radius: f64,
}

impl EmbeddedVignette {
    /// The darkest calibrated shading can amplify a sample by at most 20×.
    pub const MIN_ATTENUATION: f64 = 0.05;

    /// Gain at a squared radius measured in this profile's normalized frame.
    pub fn gain_at_radius_squared(&self, r2: f64) -> f64 {
        let mut value = 1.0;
        let mut power = r2;
        for k in self.k.coefficients() {
            value += k * power;
            power *= r2;
        }
        match self.k {
            VignettePolynomial::Gain(_) => value,
            VignettePolynomial::Attenuation { .. } => 1.0 / value.max(Self::MIN_ATTENUATION),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Upright {
    #[default]
    Off,
    Auto,
    Guided,
    Level,
    Vertical,
    Full,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Geometry {
    pub upright: Upright,
    /// Guided Upright guides, up to 4 line segments, in normalized coordinates of the lens-corrected
    /// (pre-perspective) oriented image.
    pub guides: Vec<(Point, Point)>,
    /// The automatic Upright correction found by analysis for `upright` (Auto/Level/Vertical/Full), as a
    /// homography lens-corrected → transformed in centred coordinates (`(p − centre) / (long edge / 2)`).
    /// Stored so previews and exports use the identical transform; recomputed by `geometry.upright`.
    pub upright_transform: Option<Homography>,
    pub vertical: f64,
    pub horizontal: f64,
    pub rotate: f64,
    pub aspect: f64,
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub constrain_crop: bool,
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            upright: Upright::Off,
            guides: Vec::new(),
            upright_transform: None,
            vertical: 0.0,
            horizontal: 0.0,
            rotate: 0.0,
            aspect: 0.0,
            scale: 100.0,
            offset_x: 0.0,
            offset_y: 0.0,
            constrain_crop: false,
        }
    }
}

impl Geometry {
    pub fn is_identity(&self) -> bool {
        self.upright == Upright::Off
            && self.vertical == 0.0
            && self.horizontal == 0.0
            && self.rotate == 0.0
            && self.aspect == 0.0
            && self.scale == 100.0
            && self.offset_x == 0.0
            && self.offset_y == 0.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    pub geometry: CropGeometry,
    /// Locked aspect (w, h); None = free / original.
    pub aspect: Option<(u32, u32)>,
    pub flip_h: bool,
    pub flip_v: bool,
}

// ---------------------------------------------------------------------------------------------
// Masks and local adjustments

/// The sliders available inside a mask (Lightroom's local adjustments).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalAdjustments {
    pub temp: f64,
    pub tint: f64,
    pub exposure: f64,
    pub contrast: f64,
    pub highlights: f64,
    pub shadows: f64,
    pub whites: f64,
    pub blacks: f64,
    pub texture: f64,
    pub clarity: f64,
    pub dehaze: f64,
    pub hue: f64,
    pub saturation: f64,
    pub sharpness: f64,
    pub noise: f64,
    pub moire: f64,
    pub defringe: f64,
    /// Lens Blur inside the mask, 0..100 (`lightcraft_pipeline::lens_blur`): disc (bokeh) blur
    /// whose radius follows the mask's strength. Omitted while 0, so masks without it keep their
    /// JSON (and hash).
    #[serde(skip_serializing_if = "is_zero")]
    pub lens_blur: f64,
    /// The mask's Lens Blur block switched off (its values kept).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lens_blur_off: bool,
    /// Blur what the mask leaves out instead of what it selects (the mask's other adjustments
    /// still go where it selects).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lens_blur_outside: bool,
    /// Brighter bokeh highlights in the mask's blur, 0..100.
    #[serde(skip_serializing_if = "is_zero")]
    pub lens_blur_boost: f64,
    /// How gradually the mask's blur grows away from what stays sharp, 0..100 (0: it follows the
    /// mask's own edge).
    #[serde(skip_serializing_if = "is_zero")]
    pub lens_blur_transition: f64,
    /// Colour overlay (hue degrees, saturation 0..100); sat 0 = none.
    pub color_hue: f64,
    pub color_sat: f64,
    /// Film grain amount 0..100 inside the mask (added to the global Grain amount). Size, roughness and
    /// seed stay the global ones. Skipped from JSON at 0, so older settings and render caches are unchanged.
    #[serde(skip_serializing_if = "is_zero")]
    pub grain: f64,
    /// Local vignette is not in Lightroom; we keep the struct extensible.
    pub amount: f64,
}

impl Default for LocalAdjustments {
    fn default() -> Self {
        Self {
            temp: 0.0,
            tint: 0.0,
            exposure: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            texture: 0.0,
            clarity: 0.0,
            dehaze: 0.0,
            hue: 0.0,
            saturation: 0.0,
            sharpness: 0.0,
            noise: 0.0,
            moire: 0.0,
            defringe: 0.0,
            lens_blur: 0.0,
            lens_blur_off: false,
            lens_blur_outside: false,
            lens_blur_boost: 0.0,
            lens_blur_transition: 0.0,
            color_hue: 0.0,
            color_sat: 0.0,
            grain: 0.0,
            amount: 100.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MaskOp {
    #[default]
    Add,
    Subtract,
    Intersect,
}

/// Which `mask.brushStroke` of this session placed a stroke: the `stroke` number it returned, which the same stroke
/// sends back as it grows (`continue`) to take exactly its own preview away. Session memory only: never saved (the
/// library, XMP, presets and the web wire skip it), gone on reload, and never compared: two strokes that differ only
/// in it are equal. (A mask such a stroke made is the session's to know, not the mask's: see the engine's `LiveMade`.)
/// The second number is the send that placed it (sends are numbered in order, from the same count as strokes): the
/// mask's stroke with the greatest is the one most recently sent to it ([`Mask::last_live_stroke`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveMark(pub Option<u64>, pub u64);

impl PartialEq for LiveMark {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// One brush dab sequence. Coordinates normalized to the uncropped oriented image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrushStroke {
    pub points: Vec<Point>,
    /// Radius as a fraction of the image's long edge.
    pub size: f64,
    /// 0..100.
    pub feather: f64,
    pub flow: f64,
    pub density: f64,
    pub erase: bool,
    pub auto_mask: bool,
    /// Pen pressure (0..1) at each of `points`, recorded when the brush's pressure switch is on: it scales each dab's
    /// radius and flow. Empty (the default, a mouse or the switch off) is full pressure everywhere; a point past the
    /// end of a shorter list takes the last value.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pressure: Vec<f32>,
    /// A paint stroke whose coverage adds to what the brush has (`o + a - o·a`) instead of
    /// combining by `max`: an erase stored as paint in a brush a stroke started
    /// ([`Mask::brush_for_stroke_mut`]; the Subtract one, or the Add one under a whole-mask Invert),
    /// so separate soft erases over one spot keep taking from it, as erase strokes in a brush do.
    /// Off (absent) everywhere else, so saved edits render as before. Ignored on an erase stroke.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub accumulate: bool,
    /// A piece of the same tapered ⇧-click line as the stroke before it (every piece after a line's first, whatever
    /// the stroke is). The line's pieces overlap, so their coverage is taken by `max`, and the line then combines
    /// with what the brush had before it once, by its own [`StrokeRule`], however many pieces cross a pixel. Off
    /// (absent) on a line's first piece and everywhere else. It changes nothing for paint, which combines by `max`
    /// piece by piece too ([`BrushStroke::continues_line`]); a piece of another rule than the stroke before it starts
    /// a line of its own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub joins_previous: bool,
    /// The `mask.brushStroke` that placed it ([`LiveMark`]).
    #[serde(skip)]
    pub live: LiveMark,
}

/// How a brush stroke's coverage `a` combines with what its brush had before it, `o`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrokeRule {
    /// Paint: the larger of the two, `max(o, a)`.
    Max,
    /// An erase stroke: takes its coverage away, `o·(1 - a)`.
    Erase,
    /// Paint whose coverage adds up ([`BrushStroke::accumulate`]): `o + a - o·a`.
    Add,
}

impl BrushStroke {
    /// How the stroke combines with its brush.
    pub fn rule(&self) -> StrokeRule {
        match (self.erase, self.accumulate) {
            (true, _) => StrokeRule::Erase,
            (false, true) => StrokeRule::Add,
            (false, false) => StrokeRule::Max,
        }
    }

    /// Whether the stroke is a further piece of the ⇧-click line of the stroke before it in a way that renders
    /// ([`BrushStroke::joins_previous`]): only where its rule is not `max`, under which a line's pieces combine one
    /// by one as they would as a line.
    pub fn continues_line(&self) -> bool {
        self.joins_previous && self.rule() != StrokeRule::Max
    }

    /// The pressure at point `i` (0..1; 1 without pressure data, a hostile value clamped, NaN as 1).
    pub fn pressure_at(&self, i: usize) -> f32 {
        let p = self.pressure.get(i).or(self.pressure.last()).copied().unwrap_or(1.0);
        if p.is_nan() { 1.0 } else { p.clamp(0.0, 1.0) }
    }
}

impl Default for BrushStroke {
    fn default() -> Self {
        Self {
            points: Vec::new(),
            size: 0.03,
            feather: 50.0,
            flow: 100.0,
            density: 100.0,
            erase: false,
            auto_mask: false,
            pressure: Vec::new(),
            accumulate: false,
            joins_previous: false,
            live: LiveMark::default(),
        }
    }
}

/// Most samples a colour-range mask keeps. It compares every pixel against every sample, so render and export cost
/// is pixels x samples; the interactive sampler stops at 5, and a sidecar, preset or `mask.add` with thousands could
/// stall a render or lose the GPU device (issue #2556).
pub const MAX_COLOR_RANGE_SAMPLES: usize = 64;

/// Deserialize a colour range's samples, keeping the first [`MAX_COLOR_RANGE_SAMPLES`] (the rest are skipped without
/// being stored), however the settings arrive: sidecar, catalog, history, preset or merge.
fn de_color_range_samples<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<[f64; 3]>, D::Error> {
    struct Capped;
    impl<'de> serde::de::Visitor<'de> for Capped {
        type Value = Vec<[f64; 3]>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a list of OkLab colours")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<[f64; 3]>, A::Error> {
            let mut out = Vec::new();
            while out.len() < MAX_COLOR_RANGE_SAMPLES {
                match seq.next_element::<[f64; 3]>()? {
                    Some(s) => out.push(s),
                    None => return Ok(out),
                }
            }
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(out)
        }
    }
    d.deserialize_seq(Capped)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MaskShape {
    Brush {
        strokes: Vec<BrushStroke>,
    },
    /// Linear gradient: full effect at `start`, fading to none at `end` (normalized coords).
    Linear {
        start: Point,
        end: Point,
    },
    /// Radial gradient: ellipse centre, radii (normalized to the long edge), rotation (deg), feather 0..100.
    Radial {
        center: Point,
        rx: f64,
        ry: f64,
        angle: f64,
        feather: f64,
        invert: bool,
    },
    /// Colour range: sampled OkLab colours (at most [`MAX_COLOR_RANGE_SAMPLES`]) with a refine amount 0..100.
    ColorRange {
        #[serde(deserialize_with = "de_color_range_samples")]
        samples: Vec<[f64; 3]>,
        refine: f64,
    },
    /// Luminance range (0..1 bounds with feathered falloff 0..1).
    LuminanceRange {
        lo: f64,
        hi: f64,
        lo_feather: f64,
        hi_feather: f64,
    },
    DepthRange {
        lo: f64,
        hi: f64,
        feather: f64,
    },
    /// AI / automatic selections, evaluated by a segmenter.
    Subject,
    Sky,
    Background,
    /// One object picked by clicks (SAM 3 point prompts): `hint` holds the clicks that include,
    /// `exclude` the ones that exclude; `seg` the segmentation computed from them.
    Object {
        hint: Vec<Point>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exclude: Vec<Point>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seg: Option<crate::SegMask>,
        /// Zoomed-in passes over parts of the image (higher resolution than `seg`), used
        /// inside their rectangles.
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::segmask::de_detail")]
        detail: Vec<crate::SegMask>,
        /// Edge −100..100: below 0 harder (a steeper transition), above 0 softer (feathered).
        #[serde(default, skip_serializing_if = "is_zero")]
        edge: f64,
    },
    /// Everything a description names ("sky", "the red car": SAM 3 concept prompts); `seg` is
    /// the segmentation computed for it.
    Prompt {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seg: Option<crate::SegMask>,
        #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "crate::segmask::de_detail")]
        detail: Vec<crate::SegMask>,
        /// Edge −100..100, as for `Object`.
        #[serde(default, skip_serializing_if = "is_zero")]
        edge: f64,
    },
    People {
        person: u32,
        parts: Vec<String>,
    },
    Landscape {
        class: String,
    },
}

impl MaskComponent {
    /// Its strokes forget which `mask.brushStroke` placed them ([`LiveMark`]).
    pub fn forget_live(&mut self) {
        if let MaskShape::Brush { strokes } = &mut self.shape {
            strokes.iter_mut().for_each(|st| st.live = LiveMark::default());
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaskComponent {
    /// A name given in the Masking panel (Rename); `None` shows the shape's kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub op: MaskOp,
    #[serde(default)]
    pub invert: bool,
    pub shape: MaskShape,
    /// A brush `mask.brushStroke` added on the user's behalf (every brush it starts on a mask that
    /// has shapes or is inverted; [`Mask::new_stroke_brush`]), its operation following what the
    /// stroke meant to do to the visible selection (Add to paint, Subtract to erase) rather than a
    /// choice the user made. Strokes go into it only while they mean the same, see
    /// [`Mask::brush_for_stroke_mut`]. Choosing its operation (even the one it has), inversion or name makes it the user's.
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_stroke: bool,
}

/// The Inverts of a mask between its shapes ([`Mask::inverted_prefixes`]): how many came before shape `p` (position
/// `p`, a count of shapes; on a mask with no shapes, position 0).
///
/// The model. A mask is a list read left to right from the empty selection: each Invert complements what is built so
/// far, each shape combines with it by its operation, except that the first shape is used as is (whatever its
/// operation) when no Invert came before it. Inverts after the last shape are the mask's own Invert
/// ([`Mask::invert`]; with no shapes, a boundary at 0, see [`Mask::toggle_invert`]): only whether there is an odd
/// number of them counts, and adding a shape turns an odd number into one Invert before it. Removing a shape leaves
/// the list without it ([`Mask::remove_component`]): the Inverts on its two sides come together. So any number of
/// removals, in any order, gives what the list without those shapes says.
///
/// What a count does is all that is kept of it, so one list has one form: an odd count complements (stored as 1); an
/// even one complements nothing but still says that an Invert came there (stored as 2), which matters once that
/// position comes before the first shape (the first shape then combines with the empty selection by its operation,
/// [`Mask::first_as_is`]); none is not stored. Two counts that come together add up. Saved as a list with a position
/// once per Invert (`[0, 0, 2]`): a list without repeats is how earlier builds of this format saved a set of
/// boundaries, and it reads the same.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "Vec<usize>", into = "Vec<usize>")]
pub struct Inversions(std::collections::BTreeMap<usize, u8>);

impl Inversions {
    /// A count as it is kept: 1 odd, 2 even and not none.
    fn kept(count: usize) -> u8 {
        if count % 2 == 1 { 1 } else { 2 }
    }

    /// Whether any Invert came at position `p`.
    pub fn any_at(&self, p: usize) -> bool {
        self.0.contains_key(&p)
    }

    /// Whether the Inverts at position `p` complement the selection built so far (an odd number of them).
    pub fn complements(&self, p: usize) -> bool {
        self.0.get(&p) == Some(&1)
    }

    /// The positions where the selection is complemented, in order.
    pub fn complemented(&self) -> impl DoubleEndedIterator<Item = usize> + '_ {
        self.0.iter().filter(|(_, c)| **c == 1).map(|(p, _)| *p)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// One more Invert at position `p`.
    pub fn add(&mut self, p: usize) {
        let count = self.0.remove(&p).map_or(0, usize::from);
        self.0.insert(p, Self::kept(count.saturating_add(1)));
    }

    /// Takes away the Inverts at position `p`: whether they complemented.
    fn take(&mut self, p: usize) -> bool {
        self.0.remove(&p) == Some(1)
    }

    /// Shape `index` is gone: the Inverts before it and after it come together, and later positions move down one.
    fn remove_shape(&mut self, index: usize) {
        let mut out = std::collections::BTreeMap::new();
        for (p, c) in std::mem::take(&mut self.0) {
            let at = if p > index { p - 1 } else { p };
            let sum = out.remove(&at).map_or(0, usize::from).saturating_add(usize::from(c));
            out.insert(at, Self::kept(sum));
        }
        self.0 = out;
    }

    /// A shape was put right after shape `index`, with no Invert before it: later positions move up one.
    fn insert_shape_after(&mut self, index: usize) {
        self.0 = std::mem::take(&mut self.0).into_iter().map(|(p, c)| (if p > index { p.saturating_add(1) } else { p }, c)).collect();
    }

    /// Only positions before a shape have meaning, and 0 on a mask with no shapes (`len` of them), where only whether
    /// the count is odd does ([`Inversions`]: those Inverts come after the last shape).
    fn settle(&mut self, len: usize) {
        self.0.retain(|&p, c| p < len || (p == 0 && *c == 1));
    }
}

impl From<Vec<usize>> for Inversions {
    fn from(positions: Vec<usize>) -> Self {
        let mut out = Self::default();
        positions.into_iter().for_each(|p| out.add(p));
        out
    }
}

impl<const N: usize> From<[usize; N]> for Inversions {
    fn from(positions: [usize; N]) -> Self {
        Self::from(positions.to_vec())
    }
}

impl From<Inversions> for Vec<usize> {
    fn from(i: Inversions) -> Self {
        i.0.into_iter().flat_map(|(p, c)| std::iter::repeat_n(p, usize::from(c))).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mask {
    pub id: u32,
    pub name: String,
    pub visible: bool,
    pub invert: bool,
    /// The Inverts before each shape ([`Inversions`], where the model is written down). Absent on older masks, whose
    /// inversion stays last. One that complements at 0 complements the empty selection: the mask starts from the
    /// whole frame and its first shape combines with that by its operation (Add keeps the whole frame, Intersect gives
    /// the shape, Subtract its complement). On a mask with no components a boundary at 0 is how a selection of the
    /// whole frame is saved ([`Mask::toggle_invert`]); `invert` alone there selects nothing, as such masks always
    /// rendered.
    #[serde(skip_serializing_if = "Inversions::is_empty")]
    pub inverted_prefixes: Inversions,
    pub components: Vec<MaskComponent>,
    pub adjust: LocalAdjustments,
    /// Refine Edges 0..100: the mask's edges snap to the photo's (guided filter).
    #[serde(skip_serializing_if = "is_zero")]
    pub refine: f64,
    /// Where its coordinates (gradients, brush strokes, AI selections) live: `true`, on the photo as
    /// shot (user orientation, before lens corrections, Upright and Transform), so the mask stays
    /// on the same content whatever those do; `false`, a mask from before that, on the corrected
    /// frame. Read as `false` when absent; [`Mask::default`] (every new mask) is `true`, and an
    /// edit converts an old one (`lightcraft_pipeline::mask_space::attach`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_photo: bool,
    /// Sections of this mask whose eye is off (Lightroom Classic's per-section eye): their adjustments are kept
    /// but render as neutral, see [`Mask::effective`]. Names in [`Mask::SECTIONS`]. Skipped from JSON when empty,
    /// so older settings and render caches are unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_sections: Vec<String>,
    /// This mask's own Point Color samples (Lightroom Classic's mask "Point Color" section), the same samples as the
    /// photo's [`DevelopSettings::point_colors`] (at most [`MAX_POINT_COLORS`]): applied inside the mask, weighted by
    /// its alpha, after the colour tools. Skipped from JSON while empty, so older settings and render caches are
    /// unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub point_colors: Vec<PointColor>,
}

impl Mask {
    /// The section names a mask's eyes can switch off.
    pub const SECTIONS: [&'static str; 5] = ["tone", "color", "pointColor", "effects", "detail"];

    /// True when the section's eye is on (every section is, by default).
    pub fn section_enabled(&self, section: &str) -> bool {
        !self.disabled_sections.iter().any(|s| s == section)
    }

    /// Switches a section's eye; the adjustments in it are kept either way.
    pub fn set_section_enabled(&mut self, section: &str, on: bool) {
        self.disabled_sections.retain(|s| s != section);
        if !on {
            self.disabled_sections.push(section.to_string());
        }
    }

    /// This mask as rendered: the fields of every section whose eye is off are neutral (the stored values stay).
    /// Sections of the sliders in [`LocalAdjustments`]: tone = exposure, contrast, highlights, shadows, whites,
    /// blacks; color = temp, tint, hue, saturation, color_hue, color_sat; effects = texture, clarity, dehaze,
    /// grain; detail = sharpness, noise, moire, defringe; pointColor = `point_colors`. `amount` (the
    /// mask's strength) belongs to no section.
    pub fn effective(&self) -> std::borrow::Cow<'_, Mask> {
        if self.disabled_sections.is_empty() {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut m = self.clone();
        let d = LocalAdjustments::default();
        let a = &mut m.adjust;
        if !self.section_enabled("tone") {
            (a.exposure, a.contrast, a.highlights, a.shadows, a.whites, a.blacks) =
                (d.exposure, d.contrast, d.highlights, d.shadows, d.whites, d.blacks);
        }
        if !self.section_enabled("color") {
            (a.temp, a.tint, a.hue, a.saturation, a.color_hue, a.color_sat) = (d.temp, d.tint, d.hue, d.saturation, d.color_hue, d.color_sat);
        }
        if !self.section_enabled("effects") {
            (a.texture, a.clarity, a.dehaze, a.grain) = (d.texture, d.clarity, d.dehaze, d.grain);
        }
        if !self.section_enabled("detail") {
            (a.sharpness, a.noise, a.moire, a.defringe) = (d.sharpness, d.noise, d.moire, d.defringe);
        }
        if !self.section_enabled("pointColor") {
            m.point_colors.clear();
        }
        std::borrow::Cow::Owned(m)
    }
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl Mask {
    /// True when none of the mask's Point Color samples changes anything (a sample with no shift and no variance is
    /// neutral): the cheap test that keeps photos without a mask point colour on the old path.
    pub fn point_colors_are_neutral(&self) -> bool {
        self.point_colors.iter().all(PointColor::is_neutral)
    }
}

impl Default for Mask {
    fn default() -> Self {
        Self {
            id: 0,
            name: "Mask 1".into(),
            visible: true,
            invert: false,
            inverted_prefixes: Inversions::default(),
            components: Vec::new(),
            adjust: LocalAdjustments::default(),
            refine: 0.0,
            on_photo: true,
            disabled_sections: Vec::new(),
            point_colors: Vec::new(),
        }
    }
}

impl Mask {
    /// Only boundaries before an existing component have meaning, and one at 0: the whole frame
    /// the first shape combines with, or, with no components, the whole frame selected
    /// ([`Mask::selects`]). A stale entry at the end of an imported mask must not spring into
    /// effect on a later Add.
    pub(crate) fn retain_interior_inversions(&mut self) {
        self.inverted_prefixes.settle(self.components.len());
    }

    /// The Inverts as they change what the mask selects now: those that complement, and an even count before a first
    /// shape that is not an Add (combined with the empty selection by its operation it selects nothing; an Add
    /// selects itself, as when used as is). Two masks with the same shapes select the same exactly when these are
    /// equal: the one place that compares inversions by what they select (preset dedupe, the catalog format guard).
    pub fn selection_inversions(&self) -> Inversions {
        let mut out = self.inverted_prefixes.clone();
        let first_by_op_selects_less = self.components.first().is_some_and(|c| c.op != MaskOp::Add);
        out.0.retain(|&p, c| *c == 1 || (p == 0 && first_by_op_selects_less));
        out
    }

    /// Invert what the mask selects (Invert Mask). A mask with shapes complements its whole
    /// expression ([`Mask::invert`]). One with none goes between selecting nothing and selecting
    /// the whole frame, which it stores as a boundary at 0, never as `invert`: an inverted mask with
    /// no components was saved by earlier versions, which skipped it, and it must still render
    /// nothing when such a file is opened (#5582).
    pub fn toggle_invert(&mut self) {
        if self.components.is_empty() {
            let all = self.selects();
            self.invert = false;
            self.inverted_prefixes = Inversions::default();
            if !all {
                self.inverted_prefixes.add(0);
            }
        } else {
            self.invert = !self.invert;
        }
    }

    /// Whether the mask is shown inverted (the Invert Mask button's state): its whole-mask
    /// inversion, or, with no components, whether it selects the whole frame.
    pub fn shows_inverted(&self) -> bool {
        if self.components.is_empty() { self.selects() } else { self.invert }
    }

    /// Add a shape to the visible selection. Inversion belongs to the expression
    /// built so far: max(1-a, c) differs from both 1-max(a,c) and 1-a*(1-c).
    /// On an inverted mask with no shapes that selection is the whole frame (the
    /// complement of nothing), so the boundary goes at 0 and the shape combines with
    /// it by its operation: Add keeps the whole frame, Intersect gives the shape and
    /// Subtract its complement. The selection of the whole frame on a mask with no shapes is that
    /// boundary at 0 already ([`Mask::toggle_invert`]); `invert` alone there selects nothing
    /// ([`Mask::selects`]) and is dropped, so the shape is used as is. Every Invert of a mask with no shapes comes after
    /// the last one ([`Inversions`]): whether it selects the whole frame is all that is kept of them.
    pub fn append_component(&mut self, component: MaskComponent) {
        if self.components.is_empty() {
            let whole = self.selects();
            self.inverted_prefixes = Inversions::default();
            if whole {
                self.inverted_prefixes.add(0);
            }
        } else if self.invert {
            self.inverted_prefixes.add(self.components.len());
        }
        self.invert = false;
        self.components.push(component);
    }

    /// The first component a change to the visible selection may extend: the ones before the last
    /// inversion sit under it, so growing one of them shrinks what is shown selected. A pending
    /// whole-mask [`Mask::invert`] over existing components is such an inversion too, after them all:
    /// none can be extended, and [`Mask::append_component`] turns it into a boundary between
    /// components when the next shape is added.
    pub fn visible_group_start(&self) -> usize {
        if self.invert && !self.components.is_empty() {
            return self.components.len();
        }
        let len = self.components.len();
        self.inverted_prefixes.complemented().rfind(|&p| p <= len).unwrap_or(0)
    }

    /// Whether the mask selects anything the renderer must evaluate: it has components, or it has
    /// none and a boundary at 0 (not undone by `invert`), which selects everything (the complement of
    /// nothing; [`Mask::toggle_invert`]). Any other mask with no components selects nothing and is
    /// skipped: one with `invert` alone is how earlier versions saved a mask they skipped, and it
    /// renders as it did (#5582). Rendering, the overlays and stroke routing
    /// ([`Mask::new_stroke_brush`]) all read an empty mask this way.
    pub fn selects(&self) -> bool {
        !self.components.is_empty() || (self.inverted_prefixes.complements(0) && !self.invert)
    }

    /// The index of the last Brush component at or after [`Mask::visible_group_start`]: the brush a
    /// change to the visible selection may extend. `None` right after a whole-mask invert, whose
    /// brushes are all under it.
    fn visible_brush(&self) -> Option<usize> {
        let start = self.visible_group_start();
        (start..self.components.len()).rev().find(|&k| matches!(self.components.get(k).map(|c| &c.shape), Some(MaskShape::Brush { .. })))
    }

    /// Whether the first component is used as is, whatever its operation: it is unless an Invert came before it
    /// ([`Inversions`]), complementing the empty selection into the whole frame or not (two that came together), which
    /// it then combines with by its operation. The renderers (CPU and GPU) and stroke routing read it here.
    pub fn first_as_is(&self) -> bool {
        !self.inverted_prefixes.any_at(0)
    }

    /// Whether painting into component `k` grows what the mask selects (as the renderer combines
    /// it: the first component is used as is, whatever its operation, see [`Mask::first_as_is`]; a
    /// later one is added, intersected or subtracted; the component's own inversion reverses that).
    fn grows_selection(&self, k: usize) -> bool {
        self.components.get(k).is_some_and(|c| ((k == 0 && self.first_as_is()) || c.op != MaskOp::Subtract) != c.invert)
    }

    /// Whether painting into component `k` grows the visible selection: [`Mask::grows_selection`],
    /// reversed by each inversion over it (a boundary after it, and the whole-mask [`Mask::invert`]).
    fn grows_visible(&self, k: usize) -> bool {
        let len = self.components.len();
        let boundaries = self.inverted_prefixes.complemented().filter(|&p| p > k && p <= len).count();
        let reversed = (boundaries % 2 == 1) != self.invert;
        self.grows_selection(k) != reversed
    }

    /// The brush a stroke goes into, and the `erase` flag to store the stroke with there; `None`
    /// when the stroke must start a new brush ([`Mask::new_stroke_brush`]). `erase` is what the
    /// stroke means: paint grows the visible selection, erase takes from it.
    ///
    /// A brush the user made (a brush mask's first brush, Add/Subtract/Intersect → Brush) is painted
    /// as it always was: the stroke goes into the last brush at or after
    /// [`Mask::visible_group_start`] as sent, and follows that brush's operation (painting into a
    /// Subtract brush subtracts). A brush this method's caller added for a stroke
    /// ([`MaskComponent::from_stroke`]) only takes strokes that mean what it was made for: it must
    /// be the mask's last component (a later shape would hide or override the stroke) and painting
    /// into it must move the visible selection the stroke's way. Such strokes are stored as paint
    /// (an Add brush collects paint, a Subtract brush collects erases); an erase stored as paint
    /// there is an [`BrushStroke::accumulate`] stroke, so separate soft erases over one spot keep
    /// taking from it, as erase strokes in a brush do. Any other stroke gets a new brush, so
    /// painting after an erase never shrinks the selection and erasing after painting never grows
    /// it.
    pub fn brush_for_stroke_mut(&mut self, erase: bool) -> Option<(&mut Vec<BrushStroke>, bool)> {
        let k = self.visible_brush().filter(|&k| {
            let Some(c) = self.components.get(k) else { return false };
            !c.from_stroke || (k + 1 == self.components.len() && self.grows_visible(k) != erase)
        })?;
        // a stroke's own brush stores it as what it does there: paint when painting into the brush moves
        // the visible selection the stroke's way (always, for a brush that took it as a new stroke), else an
        // erase (a paint stroke on an inverted, empty mask, whose brush stays under that inversion)
        let stored = if self.components.get(k)?.from_stroke { self.grows_visible(k) == erase } else { erase };
        match &mut self.components.get_mut(k)?.shape {
            MaskShape::Brush { strokes } => Some((strokes, stored)),
            _ => None,
        }
    }

    /// The brush a stroke starts when [`Mask::brush_for_stroke_mut`] has none for it: `(op, erase,
    /// from_stroke)`, its operation, the `erase` flag to store the stroke with, and whether it is
    /// [`MaskComponent::from_stroke`]. Paint starts an Add brush. An erase takes from the visible
    /// selection: it starts a Subtract brush painted with the stroke (an erase stroke in a new,
    /// empty brush would take nothing).
    ///
    /// On an empty mask the brush is the first component. Uninverted, nothing is selected: the brush
    /// is the user's (a brush mask, as before) and an erase stays an erase stroke in it, taking
    /// nothing. Inverted, everything is selected: the inversion becomes a boundary at 0
    /// ([`Mask::append_component`]) and the brush combines with the whole frame like any later
    /// one, so an erase paints a Subtract brush (the spot is unselected) and paint goes into an Add
    /// brush (everything stays selected).
    ///
    /// On a mask with shapes (or inverted), the user never picked a brush to paint into: the brush is
    /// the stroke's, so a later stroke of the other intent starts a brush of its own.
    pub fn new_stroke_brush(&self, erase: bool) -> (MaskOp, bool, bool) {
        let empty = self.components.is_empty();
        // with no shapes, inverted means selecting the whole frame ([`Mask::selects`])
        let inverted = if empty { self.selects() } else { self.invert };
        let takes = erase && (inverted || !empty);
        let op = if takes { MaskOp::Subtract } else { MaskOp::Add };
        // used as is only as the first shape of an uninverted mask: a pending whole-mask inversion
        // becomes a boundary before the new brush ([`Mask::append_component`]), never over it
        let grows_visible = (empty && !inverted) || op != MaskOp::Subtract;
        (op, grows_visible == erase, inverted || !empty)
    }

    /// The last stroke of the mask's last Brush component, before an inversion or not (where a
    /// ⇧-click line starts).
    pub fn last_brush_stroke(&self) -> Option<&BrushStroke> {
        let strokes = self.components.iter().rev().find_map(|c| match &c.shape {
            MaskShape::Brush { strokes } => Some(strokes),
            _ => None,
        });
        strokes?.last()
    }

    /// The `stroke` number of the `mask.brushStroke` most recently sent here, of those whose strokes it still holds
    /// ([`LiveMark`]: by the send, not the stroke number: a stroke sent again keeps its number).
    pub fn last_live_stroke(&self) -> Option<u64> {
        self.brush_strokes().filter_map(|st| Some((st.live.1, st.live.0?))).max().map(|(_, n)| n)
    }

    fn brush_strokes(&self) -> impl Iterator<Item = &BrushStroke> {
        self.components.iter().flat_map(|c| match &c.shape {
            MaskShape::Brush { strokes } => strokes.as_slice(),
            _ => &[],
        })
    }

    /// Takes away what `mask.brushStroke` number `n` placed ([`LiveMark`]): its strokes, and a brush it started for
    /// them ([`MaskComponent::from_stroke`]) that holds nothing else, which goes as if never added
    /// ([`Mask::remove_component`]). Such a brush only ever holds strokes placed after it was started, so one left
    /// empty held only `n`'s. Everything else stays as it is, whoever changed it.
    pub fn take_back_live(&mut self, n: u64) {
        for k in (0..self.components.len()).rev() {
            let Some(MaskComponent { shape: MaskShape::Brush { strokes }, from_stroke, .. }) = self.components.get_mut(k) else { continue };
            let had = strokes.len();
            strokes.retain(|st| st.live.0 != Some(n));
            if *from_stroke && strokes.is_empty() && had > 0 {
                self.remove_component(k);
            }
        }
    }

    /// A copy forgets which `mask.brushStroke` placed its strokes ([`LiveMark`]): a later send of that stroke takes
    /// back the original only.
    pub fn forget_live(&mut self) {
        for c in &mut self.components {
            c.forget_live();
        }
    }

    /// A duplicate joins the same group, before any inversion following the original.
    pub fn duplicate_component(&mut self, index: usize) {
        let Some(mut copy) = self.components.get(index).cloned() else { return };
        copy.forget_live();
        self.inverted_prefixes.insert_shape_after(index);
        self.components.insert(index + 1, copy);
    }

    /// The mask without shape `index`, as the model of [`Inversions`] says: the Inverts on its two sides come
    /// together (two that complement cancel, but still came before the next shape). Those that now end the list are
    /// the whole mask's Invert; with no shape left, a whole frame they select is stored as a boundary at 0
    /// ([`Mask::toggle_invert`]): `invert` alone would select nothing.
    pub fn remove_component(&mut self, index: usize) {
        if index >= self.components.len() {
            return;
        }
        self.components.remove(index);
        self.inverted_prefixes.remove_shape(index);
        let len = self.components.len();
        if self.inverted_prefixes.take(len) {
            self.invert = !self.invert;
        }
        if len == 0 && self.invert {
            self.invert = false;
            self.inverted_prefixes.add(0);
        }
    }
}

impl DevelopSettings {
    /// Whether a brush stroke carries a [`LiveMark`]: such a value is this session's own and is never shared
    /// with an equal one (which may carry another mark, or none).
    pub fn has_live_marks(&self) -> bool {
        self.masks.iter().any(|m| m.brush_strokes().any(|st| st.live.0.is_some()))
    }

    /// Calls `f` for every segmentation grid stored in these settings (the `seg` and `detail`
    /// of Object and Prompt mask shapes).
    pub fn visit_seg_masks(&self, f: &mut impl FnMut(&crate::SegMask)) {
        for mask in &self.masks {
            for component in &mask.components {
                visit_shape(&component.shape, f);
            }
        }
    }

    /// [`DevelopSettings::visit_seg_masks`] with mutable access (resolving references into a
    /// snapshot's grid table).
    pub fn visit_seg_masks_mut(&mut self, f: &mut impl FnMut(&mut crate::SegMask)) {
        for mask in &mut self.masks {
            for component in &mut mask.components {
                visit_shape_mut(&mut component.shape, f);
            }
        }
    }
}

fn visit_shape(shape: &MaskShape, f: &mut impl FnMut(&crate::SegMask)) {
    match shape {
        MaskShape::Object { seg, detail, .. } => {
            if let Some(seg) = seg {
                f(seg);
            }
            for d in detail {
                f(d);
            }
        }
        MaskShape::Prompt { seg, detail, .. } => {
            if let Some(seg) = seg {
                f(seg);
            }
            for d in detail {
                f(d);
            }
        }
        _ => {}
    }
}

fn visit_shape_mut(shape: &mut MaskShape, f: &mut impl FnMut(&mut crate::SegMask)) {
    match shape {
        MaskShape::Object { seg, detail, .. } => {
            if let Some(seg) = seg.as_mut() {
                f(seg);
            }
            for d in detail {
                f(d);
            }
        }
        MaskShape::Prompt { seg, detail, .. } => {
            if let Some(seg) = seg.as_mut() {
                f(seg);
            }
            for d in detail {
                f(d);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Heal / remove / red eye

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpotMode {
    #[default]
    Remove,
    Heal,
    Clone,
    /// Content-aware: the spot is rebuilt from patches of its surroundings (no single source).
    Fill,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spot {
    pub mode: SpotMode,
    /// Target: a single point (circle spot) or a brushed path. Normalized coords.
    pub points: Vec<Point>,
    /// Radius as a fraction of the long edge.
    pub size: f64,
    pub feather: f64,
    pub opacity: f64,
    /// Source offset (normalized) from the target; None = auto (content-aware remove).
    pub source_offset: Option<Point>,
}

impl Default for Spot {
    fn default() -> Self {
        Self { mode: SpotMode::Remove, points: Vec::new(), size: 0.02, feather: 50.0, opacity: 100.0, source_offset: None }
    }
}

/// Most red eye / pet eye corrections a photo renders. Every output pixel goes through every eye, so render cost is
/// pixels x eyes; a sidecar, preset or agent with thousands could stall a render for hours (issue #2556).
pub const MAX_RED_EYES: usize = 64;

/// A red eye / pet eye correction: the user's ellipse (centre normalized, radii as fractions of
/// the long edge); the pupil inside it is found automatically.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RedEye {
    pub center: Point,
    pub rx: f64,
    pub ry: f64,
    /// 0..100 (50 = the detected pupil).
    pub pupil_size: f64,
    /// 0..100.
    pub darken: f64,
    pub pet: bool,
    /// Pet eye catchlight: offset of its centre from the pupil centre, in pupil radii.
    #[serde(default)]
    pub catchlight: Option<Point>,
}

impl Default for RedEye {
    fn default() -> Self {
        Self { center: Point::new(0.5, 0.5), rx: 0.02, ry: 0.015, pupil_size: 50.0, darken: 50.0, pet: false, catchlight: None }
    }
}

/// Lens Blur: a shallow depth of field added after the fact (`lightcraft_pipeline::lens_blur`).
/// What stays sharp is the photo's subject, or the selection of the mask [`LensBlur::focus_mask`]
/// names; everything else gets bokeh blur ([`LensBlur::bokeh`]) up to [`LensBlur::amount`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LensBlur {
    pub enabled: bool,
    /// Blur of what is out of focus, 0..100 (100: a disc of 3.5 % of the long edge).
    pub amount: f64,
    /// Reserved for a depth map (not rendered yet).
    pub focal_distance: f64,
    /// Reserved for a depth map (not rendered yet).
    pub focal_range: f64,
    /// How much brighter the out-of-focus highlights turn into bokeh discs, 0..100. Omitted while
    /// 0, so settings without it keep their JSON (and hash).
    #[serde(skip_serializing_if = "is_zero")]
    pub boost: f64,
    /// The id of the mask whose selection stays in focus (any mask, shown or hidden); `None`, or a
    /// mask that no longer exists: the photo's subject.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_mask: Option<u32>,
    /// Brush Refinement, Focus brush: strokes painted in focus (their strength: how far; erase
    /// strokes take it back). Omitted while empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub focus_strokes: Vec<BrushStroke>,
    /// Brush Refinement, Blur brush: strokes painted out of focus, over the focus and the Focus
    /// brush. Omitted while empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blur_strokes: Vec<BrushStroke>,
    /// How gradually the blur grows away from what is in focus, 0..100: 0 a sharp cut at the
    /// focus's edge, higher a longer ramp (a stand-in for depth until there is a depth map).
    /// Omitted at its default, so settings without it keep their JSON (and hash).
    #[serde(skip_serializing_if = "LensBlur::is_default_transition")]
    pub transition: f64,
    /// What stays in focus without a focus mask: the subject estimate, or a fixed shape in the
    /// middle of the framing. Omitted while automatic.
    #[serde(skip_serializing_if = "FocusShape::is_auto")]
    pub shape: FocusShape,
    /// Where a fixed shape sits and how large it is, once moved or resized on the photo; `None`:
    /// the shape's preset, in the middle of the crop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<FocusArea>,
    /// The shape out-of-focus highlights take (Lightroom's Bokeh). Omitted while a circle, so
    /// settings without it keep their JSON (and hash).
    #[serde(skip_serializing_if = "Bokeh::is_circle")]
    pub bokeh: Bokeh,
}

/// The shape of [`LensBlur`]'s out-of-focus highlights, as Lightroom's Bokeh.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Bokeh {
    /// A disc with a bright rim and a softer middle.
    Bubble,
    /// A pentagon, as a lens stopped down with five aperture blades.
    Blades5,
    /// A doughnut, as a mirror lens.
    Ring,
    /// A disc that narrows towards the frame's edges into an almond along them, as a lens
    /// vignetting its own aperture.
    CatEye,
    /// A disc. Also what a shape this build doesn't know reads as (so it is last: serde's
    /// `other`).
    #[default]
    #[serde(other)]
    Circle,
}

impl Bokeh {
    pub const ALL: [Bokeh; 5] = [Bokeh::Circle, Bokeh::Bubble, Bokeh::Blades5, Bokeh::Ring, Bokeh::CatEye];

    /// Whether this is the default (Circle), for skipping it in the JSON.
    fn is_circle(&self) -> bool {
        *self == Bokeh::Circle
    }

    /// The name shown on the shape's button (translated by the UI).
    pub fn label(self) -> &'static str {
        match self {
            Bokeh::Circle => "Circle",
            Bokeh::Bubble => "Bubble",
            Bokeh::Blades5 => "5-Blade",
            Bokeh::Ring => "Ring",
            Bokeh::CatEye => "Cat Eye",
        }
    }
}

/// A fixed focus shape on the photo: an upright ellipse.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FocusArea {
    /// Normalized (uncropped, oriented) photo coordinates, as mask shapes.
    pub center: Point,
    /// Half-width and half-height, in units of the photo's long edge.
    pub rx: f64,
    pub ry: f64,
}

impl FocusArea {
    /// Smallest and largest radius (long-edge units).
    pub const MIN_RADIUS: f64 = 0.02;
    pub const MAX_RADIUS: f64 = 1.0;

    /// Usable values: finite, the radii within range, the centre no farther than a photo's width
    /// outside it. A hostile value falls back to the middle and the default size.
    pub fn sanitized(self) -> FocusArea {
        let r = |v: f64, d: f64| if v.is_finite() { v.clamp(Self::MIN_RADIUS, Self::MAX_RADIUS) } else { d };
        let c = |v: f64| if v.is_finite() { v.clamp(-1.0, 2.0) } else { 0.5 };
        FocusArea { center: Point::new(c(self.center.x), c(self.center.y)), rx: r(self.rx, 0.22), ry: r(self.ry, 0.22) }
    }
}

impl LensBlur {
    /// The fixed focus shape in effect, if any: the moved / resized [`LensBlur::area`], else the
    /// shape's preset centred on `crop_center`. `None` for [`FocusShape::Auto`].
    pub fn focus_area(&self, crop_center: Point) -> Option<FocusArea> {
        let (rx, ry) = self.shape.radii()?;
        Some(self.area.unwrap_or(FocusArea { center: crop_center, rx, ry }).sanitized())
    }
}

/// The focus area [`LensBlur`] uses when no mask says what is in focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusShape {
    /// A circle.
    Round,
    /// An oval lying down (landscape).
    Wide,
    /// An oval standing up (portrait).
    Tall,
    /// The photo's subject, estimated (person mattes, else a saliency heuristic). Also what a
    /// shape this build doesn't know reads as (so it is last: serde's `other`).
    #[default]
    #[serde(other)]
    Auto,
}

impl FocusShape {
    pub const ALL: [FocusShape; 4] = [FocusShape::Auto, FocusShape::Round, FocusShape::Wide, FocusShape::Tall];

    /// Whether this is the default (Auto: no fixed shape), for skipping it in the JSON.
    fn is_auto(&self) -> bool {
        *self == FocusShape::Auto
    }

    /// The fixed shape's half-width and half-height, in units of the photo's long edge; `None`
    /// for [`FocusShape::Auto`].
    pub fn radii(self) -> Option<(f64, f64)> {
        match self {
            FocusShape::Auto => None,
            FocusShape::Round => Some((0.22, 0.22)),
            FocusShape::Wide => Some((0.32, 0.17)),
            FocusShape::Tall => Some((0.17, 0.32)),
        }
    }

    /// The name shown on the shape's button (translated by the UI).
    pub fn label(self) -> &'static str {
        match self {
            FocusShape::Auto => "Auto",
            FocusShape::Round => "Round",
            FocusShape::Wide => "Horizontal",
            FocusShape::Tall => "Vertical",
        }
    }
}

impl LensBlur {
    /// [`LensBlur::transition`]'s default.
    pub const DEFAULT_TRANSITION: f64 = 50.0;

    /// Whether `v` is [`Self::DEFAULT_TRANSITION`], for skipping it in the JSON.
    fn is_default_transition(v: &f64) -> bool {
        *v == Self::DEFAULT_TRANSITION
    }
}

impl Default for LensBlur {
    /// Off, with the default Transition and everything else empty.
    fn default() -> Self {
        Self {
            enabled: false,
            amount: 0.0,
            focal_distance: 0.0,
            focal_range: 0.0,
            boost: 0.0,
            focus_mask: None,
            focus_strokes: Vec::new(),
            blur_strokes: Vec::new(),
            transition: Self::DEFAULT_TRANSITION,
            shape: FocusShape::Auto,
            area: None,
            bokeh: Bokeh::Circle,
        }
    }
}

/// The model identity saved with a photo's denoise settings.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DenoiseModelPin {
    pub id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Enhance {
    pub denoise: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denoise_on: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denoise_model: Option<DenoiseModelPin>,
    pub raw_details: bool,
    pub super_resolution: bool,
}

impl Enhance {
    pub fn denoise_enabled(&self) -> bool {
        self.denoise_on.unwrap_or(self.denoise > 0.0)
    }

    /// Remember the model when denoise is enabled, or when a disabled switch retains a positive amount.
    pub fn needs_denoise_model(&self) -> bool {
        self.denoise_model.is_none() && (self.denoise_enabled() || self.denoise > 0.0)
    }
}

/// HDR editing. When enabled, an HDR render ([`Hdr::peak`]) keeps highlights above SDR white (1.0)
/// up to `2^max_ev`; every SDR render (previews on SDR displays, 8/16-bit exports and a gain map's
/// base image) uses the SDR rendition ([`DevelopSettings::sdr_rendition`]): the same edit with the
/// `sdr_*` offsets applied.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hdr {
    pub enabled: bool,
    /// Headroom limit: stops above SDR white the HDR render may reach.
    pub max_ev: f64,
    /// SDR rendition offsets (−100..100): brightness (±1 EV), then added to the matching sliders.
    pub sdr_brightness: f64,
    pub sdr_contrast: f64,
    pub sdr_highlights: f64,
    pub sdr_shadows: f64,
    pub sdr_whites: f64,
    pub sdr_clarity: f64,
}

impl Default for Hdr {
    fn default() -> Self {
        Self {
            enabled: false,
            max_ev: Hdr::DEFAULT_MAX_EV,
            sdr_brightness: 0.0,
            sdr_contrast: 0.0,
            sdr_highlights: 0.0,
            sdr_shadows: 0.0,
            sdr_whites: 0.0,
            sdr_clarity: 0.0,
        }
    }
}

impl Hdr {
    pub const DEFAULT_MAX_EV: f64 = 3.0;
    pub const MAX_EV_LIMIT: f64 = 5.0;

    /// Whether these are the default HDR settings (HDR off, nothing changed).
    pub fn is_default(&self) -> bool {
        *self == Hdr::default()
    }

    /// Peak linear value of an HDR render relative to SDR white (1.0 when HDR is off). A non-finite headroom
    /// (a damaged file or argument) falls back to the default, so the peak is always finite and at least 1.
    pub fn peak(&self) -> f32 {
        if !self.enabled {
            return 1.0;
        }
        let ev = if self.max_ev.is_finite() { self.max_ev } else { Hdr::DEFAULT_MAX_EV };
        (ev.clamp(0.0, Hdr::MAX_EV_LIMIT) as f32).exp2()
    }
}

impl DevelopSettings {
    /// The settings an SDR render uses: unchanged when HDR is off; otherwise HDR off and the
    /// SDR rendition offsets applied to exposure, contrast, highlights, shadows, whites, clarity.
    pub fn sdr_rendition(&self) -> std::borrow::Cow<'_, DevelopSettings> {
        if !self.hdr.enabled {
            return std::borrow::Cow::Borrowed(self);
        }
        let h = self.hdr;
        let mut s = self.clone();
        s.hdr.enabled = false;
        let add = |v: f64, d: f64| (v + d).clamp(-100.0, 100.0);
        s.light.exposure = (s.light.exposure + h.sdr_brightness / 100.0).clamp(-5.0, 5.0);
        s.light.contrast = add(s.light.contrast, h.sdr_contrast);
        s.light.highlights = add(s.light.highlights, h.sdr_highlights);
        s.light.shadows = add(s.light.shadows, h.sdr_shadows);
        s.light.whites = add(s.light.whites, h.sdr_whites);
        s.effects.clarity = add(s.effects.clarity, h.sdr_clarity);
        std::borrow::Cow::Owned(s)
    }
}
