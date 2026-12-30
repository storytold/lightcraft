//! Measured camera looks: a camera's own rendering of one of its picture styles (a Fujifilm film simulation),
//! measured by having the camera convert charts of known colour, as a 3D lookup from white-balanced camera RGB to
//! the colour the camera writes. A look replaces the photo's starting tone and colour: it is the whole rendering
//! from scene to display, so a profile matrix and tone curve could not hold it (lightness depends on colour, and
//! some looks tint their greys). Method and measurements: `docs/camera-preview-colour.md`, "Measured camera looks".
//!
//! Looks are registered here by profile id (`look:…`) and found by the finishing stage. A raw only renders one when
//! its decoder recorded how its pixels relate to the camera's colour ([`CameraRgb`] in [`crate::SourceInfo`]): the
//! finishing stage undoes the starting colour, so exposure, white balance and the tonal edits made before the tone
//! map reach the look as they would reach the camera. A photo whose profile is a look is decoded with the starting
//! colour's matrix alone, its channels kept below 0 (a saturated camera colour can lie outside Rec.2020), which undoes
//! exactly; the hue/saturation table a camera profile adds can map two camera colours to one (the bundled X-T4 profile
//! does, in yellow greens), so the table and the clip at 0 are left to this stage ([`deferred`]).
//! A look rendered from a photo decoded with its table (the profile browser's previews, a photo with an AI-denoised
//! picture, and every photo in a build without a separate decode for looks, such as the web build) undoes the table
//! approximately.
//! Looks render on the CPU.
//!
//! [`deferred`]: CameraRgb::deferred

use std::sync::{Arc, OnceLock, RwLock};

use lightcraft_color::{ADOBE_RGB, Mat3, REC2020, luminance_2020};
use lightcraft_develop::DevelopSettings;
use lightcraft_raw::profile::HsvTable;

use crate::hue_sat::HueSat;
use crate::tone::ToneMap;

/// The profile id prefix of measured looks.
pub const PREFIX: &str = "look:";

/// Whether `id` is a measured look's profile id (one that renders does so on the CPU, [`needs_cpu`]).
pub fn is_look_profile(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// The Adobe RGB (1998) encoding exponent (563/256) of the camera output a look predicts.
const ADOBE_GAMMA: f32 = 563.0 / 256.0;

/// One grid axis: `n` nodes evenly from `min` to `max`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Axis {
    pub min: f32,
    pub max: f32,
    pub n: usize,
}

impl Axis {
    /// Finite, increasing, and between 2 and 256 nodes.
    fn valid(&self) -> bool {
        self.min.is_finite() && self.max.is_finite() && self.max > self.min && (2..=256).contains(&self.n)
    }

    /// The lower node and the fraction towards the next one, with `x` clamped to the axis.
    #[inline]
    fn locate(&self, x: f32) -> (usize, f32) {
        let step = (self.max - self.min) / (self.n - 1) as f32;
        let f = if x.is_finite() { (x.clamp(self.min, self.max) - self.min) / step } else { 0.0 };
        let i = (f as usize).min(self.n - 2);
        (i, f - i as f32)
    }
}

/// A measured look: white-balanced camera RGB → CIELAB through the camera's forward matrix → a grid of the camera's
/// Adobe RGB output, interpolated trilinearly.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// The profile id (`look:…`).
    pub id: String,
    /// The camera model as its files report it (Exif `Model`); the look renders only that camera's raws.
    pub model: String,
    pub name: String,
    pub group: String,
    pub description: String,
    /// White-balanced camera RGB → CIE XYZ, rows.
    forward: [[f32; 3]; 3],
    /// The XYZ white CIELAB is taken against.
    white: [f32; 3],
    lightness: Axis,
    ab: Axis,
    /// Adobe RGB (1998) encoded output per node, index `(l · n_ab + a) · n_ab + b`.
    nodes: Vec<[f32; 3]>,
    /// Linear Adobe RGB → linear Rec.2020 (both D65).
    to_working: [[f32; 3]; 3],
}

/// What names and describes a look, for [`Look::new`].
#[derive(Clone, Copy, Debug)]
pub struct LookLabel<'a> {
    /// The profile id (`look:…`).
    pub id: &'a str,
    /// The camera model as its files report it.
    pub model: &'a str,
    pub name: &'a str,
    pub group: &'a str,
    pub description: &'a str,
}

impl Look {
    /// A look from its parts, checked: finite and bounded numbers, an invertible forward matrix, a positive white,
    /// and one output per grid node.
    pub fn new(
        label: LookLabel<'_>,
        forward: [[f64; 3]; 3],
        white: [f64; 3],
        lightness: Axis,
        ab: Axis,
        nodes: Vec<[f32; 3]>,
    ) -> Result<Look, String> {
        let LookLabel { id, model, name, group, description } = label;
        if !is_look_profile(id) || id.len() <= PREFIX.len() {
            return Err(format!("look id `{id}` must start with `{PREFIX}`"));
        }
        if model.trim().is_empty() || name.trim().is_empty() {
            return Err(format!("{id}: no camera model or name"));
        }
        let m = Mat3(forward);
        if !forward.iter().flatten().all(|v| v.is_finite() && v.abs() < 8.0) || m.inverse().is_none() {
            return Err(format!("{id}: the forward matrix is not usable"));
        }
        if !white.iter().all(|v| v.is_finite() && *v > 0.0) {
            return Err(format!("{id}: the white is not usable"));
        }
        if !lightness.valid() || !ab.valid() {
            return Err(format!("{id}: bad grid axes"));
        }
        let want = lightness.n.checked_mul(ab.n).and_then(|v| v.checked_mul(ab.n));
        if want != Some(nodes.len()) {
            return Err(format!("{id}: expected {} grid nodes, found {}", want.unwrap_or(0), nodes.len()));
        }
        if !nodes.iter().flatten().all(|v| v.is_finite()) {
            return Err(format!("{id}: a grid node is not a number"));
        }
        Ok(Look {
            id: id.to_owned(),
            model: model.trim().to_owned(),
            name: name.to_owned(),
            group: group.to_owned(),
            description: description.to_owned(),
            forward: m.to_f32(),
            white: white.map(|v| v as f32),
            lightness,
            ab,
            nodes,
            to_working: ADOBE_RGB.to_space(&REC2020).to_f32(),
        })
    }

    /// Whether the look is for raws of camera `model` (as files report it, without case).
    pub fn fits(&self, model: &str) -> bool {
        self.model.eq_ignore_ascii_case(model.trim())
    }

    /// The look's display colour (linear Rec.2020, white 1) for white-balanced camera RGB `cam`.
    pub fn apply(&self, cam: [f32; 3]) -> [f32; 3] {
        let cam = cam.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        let m = &self.forward;
        let xyz: [f32; 3] = std::array::from_fn(|i| m[i][0] * cam[0] + m[i][1] * cam[1] + m[i][2] * cam[2]);
        let lab = lab(xyz, self.white);
        let enc = self.lookup(lab).map(|v| v.clamp(0.0, 1.0));
        let lin = enc.map(|v| v.powf(ADOBE_GAMMA));
        let t = &self.to_working;
        std::array::from_fn(|i| t[i][0] * lin[0] + t[i][1] * lin[1] + t[i][2] * lin[2])
    }

    /// The grid's Adobe RGB encoded output at CIELAB `lab`, trilinear, the input clamped to the grid.
    fn lookup(&self, lab: [f32; 3]) -> [f32; 3] {
        let (il, tl) = self.lightness.locate(lab[0]);
        let (ia, ta) = self.ab.locate(lab[1]);
        let (ib, tb) = self.ab.locate(lab[2]);
        let n = self.ab.n;
        let node = |l: usize, a: usize, b: usize| self.nodes.get((l * n + a) * n + b).copied().unwrap_or([0.0; 3]);
        let lerp = |p: [f32; 3], q: [f32; 3], t: f32| -> [f32; 3] { std::array::from_fn(|k| p[k] + (q[k] - p[k]) * t) };
        let plane = |l: usize| {
            let lo = lerp(node(l, ia, ib), node(l, ia, ib + 1), tb);
            let hi = lerp(node(l, ia + 1, ib), node(l, ia + 1, ib + 1), tb);
            lerp(lo, hi, ta)
        };
        lerp(plane(il), plane(il + 1), tl)
    }
}

/// CIELAB of `xyz` against `white`.
#[inline]
fn lab(xyz: [f32; 3], white: [f32; 3]) -> [f32; 3] {
    const D: f32 = 6.0 / 29.0;
    let f = |t: f32| if t > D * D * D { t.cbrt() } else { t / (3.0 * D * D) + 4.0 / 29.0 };
    let [fx, fy, fz] = std::array::from_fn(|i| f(xyz[i] / white[i]));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// The registered looks, in registration order.
fn registry() -> &'static RwLock<Vec<Arc<Look>>> {
    static R: OnceLock<RwLock<Vec<Arc<Look>>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Make `look` available to renders under its id (replacing a look of the same id).
pub fn register(look: Look) {
    let mut r = registry().write().unwrap_or_else(|e| e.into_inner());
    r.retain(|l| l.id != look.id);
    r.push(Arc::new(look));
}

/// Forget a look.
pub fn unregister(id: &str) {
    registry().write().unwrap_or_else(|e| e.into_inner()).retain(|l| l.id != id);
}

/// The look registered for profile `id`.
pub fn get(id: &str) -> Option<Arc<Look>> {
    if !is_look_profile(id) {
        return None;
    }
    registry().read().unwrap_or_else(|e| e.into_inner()).iter().find(|l| l.id == id).cloned()
}

/// The looks registered for camera `model`, in registration order.
pub fn for_model(model: &str) -> Vec<Arc<Look>> {
    registry().read().unwrap_or_else(|e| e.into_inner()).iter().filter(|l| l.fits(model)).cloned().collect()
}

/// How a raw's decoded pixels relate to its white-balanced camera RGB, recorded by the decoder for a camera that
/// has measured looks: decoded = `hue_sat`(`matrix` · camera RGB) clipped at 0, or `matrix` · camera RGB when the
/// photo was decoded for a look ([`deferred`](Self::deferred)). Camera RGB here is white-balanced with the as-shot multipliers (green 1) and scaled
/// so 1 is the sensor's full range, as the looks were measured.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CameraRgb {
    /// The camera model as the file reports it.
    pub model: String,
    /// Camera RGB → the decoded linear Rec.2020, before `hue_sat`, rows.
    pub matrix: [[f32; 3]; 3],
    /// The hue/saturation table of the starting colour, applied after `matrix` ([`HueSat`]).
    pub hue_sat: Option<Arc<HsvTable>>,
    /// The photo was decoded for a look: the decode left `hue_sat` out and kept channels below 0. A look undoes
    /// `matrix` alone; the finishing stage applies the table and the clip to a render without one ([`Starting`]).
    pub deferred: bool,
    /// The gain on camera RGB before the look: from the raw's exposure bias against the one the looks were made at when
    /// both are known, else from the dynamic range setting (2 for a DR200 raw, which the camera exposed a stop darker
    /// and brightens back, 1 for DR100).
    pub exposure: f32,
}

/// Fixed-point steps that undo a starting colour's hue/saturation table ([`Inverse::camera_rgb`]).
const INVERSE_STEPS: usize = 8;

/// [`CameraRgb`] ready to undo, per pixel.
pub struct Inverse<'a> {
    /// Decoded linear Rec.2020 (before the table) → camera RGB with the look's exposure.
    from: [[f32; 3]; 3],
    hue_sat: Option<HueSat<'a>>,
}

impl CameraRgb {
    /// Whether the numbers can be used: finite, and a table that holds an entry for each of its divisions (one read back
    /// from a smart preview may not).
    pub fn is_usable(&self) -> bool {
        let table = |t: &HsvTable| {
            let entries = t.hue_divisions.checked_mul(t.sat_divisions).and_then(|n| n.checked_mul(t.val_divisions));
            t.hue_divisions >= 1
                && t.sat_divisions >= 2
                && t.val_divisions >= 1
                && entries == Some(t.data.len())
                && t.data.iter().flatten().all(|v| v.is_finite())
        };
        self.matrix.iter().flatten().all(|v| v.is_finite()) && self.hue_sat.as_deref().is_none_or(table)
    }

    /// `img`, decoded for a look, as the plain decode of the photo has it: the table applied and channels clipped at 0.
    /// Any other picture is left as it is.
    pub fn apply_starting_colour(&self, img: &mut lightcraft_raster::Rgb32f) {
        if let Some(starting) = Starting::new(self, None) {
            img.map_in_place(|p| starting.apply(p));
        }
    }

    /// The per-pixel inverse; `None` when the matrix can't be inverted.
    pub fn inverse(&self) -> Option<Inverse<'_>> {
        let m = Mat3(self.matrix.map(|r| r.map(f64::from)));
        let exposure = f64::from(if self.exposure.is_finite() && self.exposure > 0.0 { self.exposure } else { 1.0 });
        let inv = m.inverse()?;
        if !inv.0.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let hue_sat = match &self.hue_sat {
            Some(t) if !self.deferred => Some(HueSat::new(t)?),
            _ => None,
        };
        Some(Inverse { from: Mat3(inv.0.map(|r| r.map(|v| v * exposure))).to_f32(), hue_sat })
    }
}

impl Inverse<'_> {
    /// Camera RGB (times the look's exposure) of decoded pixel `c`. A table applied at decode only turns hues and
    /// scales saturation, so `y ← y + (c − table(y))` finds a colour it maps to `c` in a few steps; where it maps two
    /// colours to one, that may not be the camera's (an approximation, for previews only).
    #[inline]
    pub fn camera_rgb(&self, c: [f32; 3]) -> [f32; 3] {
        mul(&self.from, self.before_table(c))
    }

    /// The colour a table applied at decode maps to `c`; `c` itself where the decode applied none.
    #[inline]
    fn before_table(&self, c: [f32; 3]) -> [f32; 3] {
        let mut y = c;
        if let Some(h) = &self.hue_sat {
            for _ in 0..INVERSE_STEPS {
                let r = h.apply(y);
                y = std::array::from_fn(|k| y[k] + (c[k] - r[k]));
            }
        }
        y
    }
}

#[inline]
fn mul(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

/// The white balance a render applied to the decoded pixels ([`crate::local::wb_matrix_for`]) and its inverse. The
/// starting colour's table belongs before it, as in a plain decode, but runs after it here.
#[derive(Clone, Copy, Debug)]
pub struct Rebalance {
    apply: [[f32; 3]; 3],
    undo: [[f32; 3]; 3],
}

impl Rebalance {
    /// The white balance `s` gives a source; `None` when it keeps the as-shot white.
    pub fn new(s: &DevelopSettings, info: &crate::SourceInfo) -> Option<Rebalance> {
        let apply = crate::local::wb_matrix_for(info, s)?;
        let undo = Mat3(apply.map(|r| r.map(f64::from))).inverse()?;
        undo.0.iter().flatten().all(|v| v.is_finite()).then(|| Rebalance { apply, undo: undo.to_f32() })
    }

    /// `f` of the colour `c` had before the white balance, balanced again.
    #[inline]
    fn before(this: Option<&Rebalance>, c: [f32; 3], f: impl Fn([f32; 3]) -> [f32; 3]) -> [f32; 3] {
        match this {
            Some(wb) => mul(&wb.apply, f(mul(&wb.undo, c))),
            None => f(c),
        }
    }
}

/// What a decode for a look left out of the starting colour: its hue/saturation table and the clip at 0. A render of
/// such a source without a look applies them, and so does the starting side of a look at an amount other than 100 %.
pub struct Starting<'a> {
    table: Option<HueSat<'a>>,
    wb: Option<Rebalance>,
}

impl<'a> Starting<'a> {
    /// For a source of `camera` whose pixels were white-balanced with `wb`; `None` when its decode left nothing out.
    pub fn new(camera: &'a CameraRgb, wb: Option<Rebalance>) -> Option<Starting<'a>> {
        camera.deferred.then(|| Starting { table: camera.hue_sat.as_deref().and_then(HueSat::new), wb })
    }

    /// [`Self::new`] for the pixels of `info`'s source under the white balance of `s`.
    pub(crate) fn of(s: &DevelopSettings, info: &'a crate::SourceInfo) -> Option<Starting<'a>> {
        Starting::new(info.camera_rgb.as_deref()?, Rebalance::new(s, info))
    }

    /// White-balanced pixel `c` (before exposure) as the plain decode has it at the same white balance.
    #[inline]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let clip = |c: [f32; 3]| c.map(|v| v.max(0.0));
        clip(Rebalance::before(self.wb.as_ref(), c, |c| clip(self.table.as_ref().map_or(c, |t| t.apply(c)))))
    }
}

/// Whether `info`'s pixels were decoded for a look, so their channels can lie below 0. The stages up to the look keep
/// them there: clipping one changes the camera colour the look recovers.
pub fn keeps_negatives(info: &crate::SourceInfo) -> bool {
    info.camera_rgb.as_ref().is_some_and(|c| c.deferred)
}

/// What a decode for a look left out, for the keys of what is made from its pixels (`None`: nothing): they are rendered
/// another way than the same pixels of a plain decode (review on #6877).
pub(crate) fn deferred_id(info: &crate::SourceInfo) -> Option<u64> {
    info.camera_rgb.as_ref().filter(|c| c.deferred).map(crate::local::id_of)
}

/// Whether rendering `s` against `info` needs the CPU: a measured look, or a source decoded for one, whose starting
/// colour only the CPU's finishing stage completes ([`Starting`]). The GPU path is not tried for these.
pub fn needs_cpu(s: &DevelopSettings, info: &crate::SourceInfo) -> bool {
    keeps_negatives(info) || LookParams::new(s, info).is_some()
}

/// A look as the finishing stage renders it for one photo.
pub struct LookParams {
    pub look: Arc<Look>,
    pub camera: Arc<CameraRgb>,
    /// The profile amount (0..2): 0 renders the photo's starting look, 1 the measured look.
    pub amount: f32,
    /// Contrast, Whites and Blacks on the look's display colour, as on a rendered photo; `None` at 0. Contrast and Blacks not
    /// where process V4's calibrated ones follow the rendering ([`crate::light_v3::applies`]), and Whites not from process V18,
    /// whose curve stage follows it too.
    pub tone: Option<ToneMap>,
}

impl LookParams {
    /// The look `s` asks for, when the source can render it: a registered look for the source's camera.
    pub fn new(s: &DevelopSettings, info: &crate::SourceInfo) -> Option<LookParams> {
        let look = get(&s.profile.id)?;
        let camera = info.camera_rgb.clone().filter(|c| info.raw && look.fits(&c.model))?;
        let l = &s.light;
        // from process V4 a camera-look raw's Contrast and Blacks are calibrated operators after the rendering, a look's
        // as much as the starting look's: applied here too, they would act twice
        let (contrast, blacks) = if crate::light_v3::applies(s, info) { (0.0, 0.0) } else { (l.contrast, l.blacks) };
        // from process V51 Blacks above 0 has already lifted the scene the look reads
        let blacks = if crate::levels::blacks_lift_scene(s, info) { 0.0 } else { blacks };
        // from process V18 the curve stage applies Whites after the look, to both sides of the profile amount blend
        let curve_stage = s.process.process() >= lightcraft_develop::Process::V18 && crate::proraw::active(s, info).is_none();
        let whites = if curve_stage { 0.0 } else { l.whites };
        let tone = (contrast != 0.0 || whites != 0.0 || blacks != 0.0).then(|| ToneMap::display(contrast, whites, blacks));
        Some(LookParams { look, camera, amount: (s.profile.amount / 100.0).clamp(0.0, 2.0) as f32, tone })
    }
}

/// [`LookParams`] with its inverse, for one render.
pub struct LookRun<'a> {
    params: &'a LookParams,
    inverse: Inverse<'a>,
    /// The render's exposure gain and white balance: a table applied at decode is undone before both.
    gain: f32,
    wb: Option<Rebalance>,
}

impl<'a> LookRun<'a> {
    /// `params` with the camera colour's inverse built, for a render at exposure gain `gain` and white balance `wb`;
    /// `None` when it can't be inverted (the render keeps its starting look).
    pub fn new(params: &'a LookParams, gain: f32, wb: Option<Rebalance>) -> Option<LookRun<'a>> {
        let gain = if gain.is_finite() && gain > 0.0 { gain } else { 1.0 };
        Some(LookRun { params, inverse: params.camera.inverse()?, gain, wb })
    }

    /// The camera RGB (times the look's exposure) of scene colour `c`. White balance and exposure change the decoded
    /// colour after a plain decode's table, which can depend on brightness, so the table is undone before both.
    #[inline]
    fn camera_rgb(&self, c: [f32; 3]) -> [f32; 3] {
        let g = self.gain;
        let y = if self.inverse.hue_sat.is_some() {
            Rebalance::before(self.wb.as_ref(), c.map(|v| v / g), |c| self.inverse.before_table(c)).map(|v| v * g)
        } else {
            c
        };
        mul(&self.inverse.from, y)
    }

    /// The display colour (linear Rec.2020) of scene colour `c`; `base` renders the photo's starting look for the same
    /// pixel, for an amount other than 100 %.
    #[inline]
    pub fn apply(&self, c: [f32; 3], base: impl FnOnce() -> [f32; 3]) -> [f32; 3] {
        let p = self.params;
        let mut m = p.look.apply(self.camera_rgb(c));
        if let Some(t) = &p.tone {
            let y = luminance_2020(m);
            let o = t.apply(y);
            m = if y > 1e-9 { m.map(|v| v * o / y) } else { [0.0; 3] };
        }
        if p.amount == 1.0 {
            return m;
        }
        let b = base();
        std::array::from_fn(|k| b[k] + (m[k] - b[k]) * p.amount)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// X-T4's D65 forward matrix (white-balanced camera RGB → XYZ D50), as the bundled looks use it.
    const FORWARD: [[f64; 3]; 3] = [[0.675162, 0.317733, -0.028599], [0.248581, 1.05006, -0.298641], [0.04702, -0.219918, 0.998002]];
    const WHITE: [f64; 3] = [0.96422, 1.0, 0.82521];
    const L: Axis = Axis { min: 0.0, max: 100.0, n: 17 };
    const AB: Axis = Axis { min: -168.0, max: 168.0, n: 29 };

    /// A look whose every node holds `f` of the node's CIELAB colour.
    fn look_of(id: &str, f: impl Fn([f32; 3]) -> [f32; 3]) -> Look {
        let mut nodes = Vec::new();
        for l in 0..L.n {
            for a in 0..AB.n {
                for b in 0..AB.n {
                    let at = |axis: Axis, i: usize| axis.min + (axis.max - axis.min) * i as f32 / (axis.n - 1) as f32;
                    nodes.push(f([at(L, l), at(AB, a), at(AB, b)]));
                }
            }
        }
        Look::new(LookLabel { id, model: "X-T4", name: "Test", group: "X-T4 looks", description: "" }, FORWARD, WHITE, L, AB, nodes).unwrap()
    }

    /// CIELAB → Adobe RGB encoded (the camera output a colorimetric look would write).
    fn adobe_of_lab(lab: [f32; 3]) -> [f32; 3] {
        let d = 6.0f32 / 29.0;
        let finv = |t: f32| if t > d { t * t * t } else { 3.0 * d * d * (t - 4.0 / 29.0) };
        let fy = (lab[0] + 16.0) / 116.0;
        let xyz = [finv(fy + lab[1] / 500.0) * WHITE[0] as f32, finv(fy), finv(fy - lab[2] / 200.0) * WHITE[2] as f32];
        // XYZ D50 → linear Adobe RGB D65 (Bradford), encoded
        let to = ADOBE_RGB.from_xyz().mul(&lightcraft_color::bradford(lightcraft_color::D50, lightcraft_color::D65)).to_f32();
        std::array::from_fn(|i| (to[i][0] * xyz[0] + to[i][1] * xyz[1] + to[i][2] * xyz[2]).max(0.0).powf(1.0 / ADOBE_GAMMA))
    }

    /// A look whose nodes hold each node's own colour renders camera colour through its forward matrix.
    #[test]
    fn a_colorimetric_look_renders_camera_colour_through_its_forward_matrix() {
        let look = look_of("look:test/colorimetric", adobe_of_lab);
        // white-balanced camera white is the look's white: D65 white in Rec.2020 is (1, 1, 1)
        let w = look.apply([1.0, 1.0, 1.0]);
        assert!(w.iter().all(|v| (v - 1.0).abs() < 0.01), "{w:?}");
        // a mid colour: the grid's interpolation error stays small
        let to_2020 = REC2020.from_xyz().mul(&lightcraft_color::bradford(lightcraft_color::D50, lightcraft_color::D65)).to_f32();
        for cam in [[0.18f32, 0.18, 0.18], [0.30, 0.18, 0.08], [0.06, 0.12, 0.20]] {
            let xyz: [f32; 3] = std::array::from_fn(|i| (0..3).map(|j| FORWARD[i][j] as f32 * cam[j]).sum());
            let want: [f32; 3] = std::array::from_fn(|i| (0..3).map(|j| to_2020[i][j] * xyz[j]).sum());
            let got = look.apply(cam);
            for k in 0..3 {
                assert!((got[k] - want[k]).abs() < 0.01, "{cam:?}: {got:?} vs {want:?}");
            }
        }
        // negative and non-finite camera values read as black, the output stays finite and in range
        for cam in [[-1.0, 0.0, 0.0], [f32::NAN, 0.2, 0.1], [f32::INFINITY, 1.0, 1.0], [40.0, 40.0, 40.0]] {
            assert!(look.apply(cam).iter().all(|v| v.is_finite() && (-0.01..=1.01).contains(v)), "{cam:?}");
        }
    }

    /// Wrong node counts, non-finite numbers, a bad prefix, model, matrix, white or axis are refused.
    #[test]
    fn damaged_looks_are_refused() {
        let label = |id, model| LookLabel { id, model, name: "T", group: "G", description: "" };
        let ok = |nodes: Vec<[f32; 3]>| Look::new(label("look:t/x", "X-T4"), FORWARD, WHITE, L, AB, nodes);
        let n = L.n * AB.n * AB.n;
        assert!(ok(vec![[0.5; 3]; n]).is_ok());
        assert!(ok(vec![[0.5; 3]; n - 1]).is_err(), "node count");
        let mut nan = vec![[0.5; 3]; n];
        nan[7][1] = f32::NAN;
        assert!(ok(nan).is_err(), "non-finite node");
        let nodes = vec![[0.5; 3]; n];
        assert!(Look::new(label("lut:t/x", "X-T4"), FORWARD, WHITE, L, AB, nodes.clone()).is_err(), "prefix");
        assert!(Look::new(label("look:t/x", ""), FORWARD, WHITE, L, AB, nodes.clone()).is_err(), "model");
        assert!(Look::new(label("look:t/x", "X-T4"), [[0.0; 3]; 3], WHITE, L, AB, nodes.clone()).is_err(), "singular");
        assert!(Look::new(label("look:t/x", "X-T4"), FORWARD, [1.0, 0.0, 1.0], L, AB, nodes.clone()).is_err(), "white");
        let bad = Axis { min: 1.0, max: 1.0, n: 17 };
        assert!(Look::new(label("look:t/x", "X-T4"), FORWARD, WHITE, bad, AB, nodes).is_err(), "axis");
    }

    /// Looks are found by profile id and by camera model, and unregister.
    #[test]
    fn looks_register_by_id_and_camera() {
        register(look_of("look:test/registry", |_| [0.5; 3]));
        assert!(get("look:test/registry").is_some());
        assert!(get("lut:test/registry").is_none());
        assert!(for_model("x-t4 ").iter().any(|l| l.id == "look:test/registry"), "the model matches without case or spaces");
        assert!(for_model("X-T3").iter().all(|l| l.id != "look:test/registry"));
        unregister("look:test/registry");
        assert!(get("look:test/registry").is_none());
    }

    /// A photo decoded for a look (its table deferred) gives back its camera colour exactly; one decoded with the
    /// table gives back a colour the table maps to the same pixel, for previews.
    #[test]
    fn the_inverse_recovers_camera_rgb() {
        let mut seed = 0x51f1_5e7a_9c3d_2b11u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f32 / (1u64 << 53) as f32
        };
        // a smooth table with hue turns of up to ±8° and saturation ×0.9–1.1, the size the X-T4 profile fits
        let mut data = Vec::new();
        for v in 0..5 {
            for h in 0..72 {
                for s in 0..5 {
                    let (hue, k) = (((h * 5) as f32).to_radians(), s as f32 / 4.0);
                    data.push([8.0 * k * (hue + v as f32 * 0.3).sin(), 1.0 + 0.1 * k * (2.0 * hue).cos(), 1.0]);
                }
            }
        }
        let table = HsvTable { hue_divisions: 72, sat_divisions: 5, val_divisions: 5, data, srgb_value: true };
        let matrix = [[1.19, -0.20, 0.0], [-0.08, 1.15, -0.07], [0.01, -0.85, 1.83]];
        let mul = |m: &[[f32; 3]; 3], v: [f32; 3]| -> [f32; 3] { std::array::from_fn(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2]) };
        let hue_sat = HueSat::new(&table).unwrap();
        let deferred = CameraRgb { model: "X-T4".into(), matrix, hue_sat: Some(Arc::new(table.clone())), deferred: true, exposure: 2.0 };
        let applied = CameraRgb { deferred: false, ..deferred.clone() };
        let (exact, approximate) = (deferred.inverse().unwrap(), applied.inverse().unwrap());
        let (mut worst_exact, mut residuals) = (0.0f32, Vec::new());
        for _ in 0..20_000 {
            let cam = [next() * 0.9 + 0.01, next() * 0.9 + 0.01, next() * 0.9 + 0.01];
            let lin = mul(&matrix, cam);
            let top = cam.iter().fold(0.0f32, |m, v| m.max(*v));
            let back = exact.camera_rgb(lin);
            for k in 0..3 {
                worst_exact = worst_exact.max((back[k] / 2.0 - cam[k]).abs() / top);
            }
            let decoded = hue_sat.apply(lin);
            let peak = decoded.iter().fold(0.0f32, |m, v| m.max(*v));
            if lin.iter().chain(&decoded).any(|v| *v < 0.02 * peak) {
                continue; // at the edge of the gamut, where the decode clips a channel at 0
            }
            let again = hue_sat.apply(mul(&matrix, approximate.camera_rgb(decoded).map(|v| v / 2.0)));
            residuals.push((0..3).map(|k| (again[k] - decoded[k]).abs()).fold(0.0f32, f32::max) / peak);
        }
        assert!(worst_exact < 1e-5, "deferred table: worst relative error {worst_exact}");
        residuals.sort_by(f32::total_cmp);
        let at = |q: f64| residuals[((residuals.len() - 1) as f64 * q) as usize];
        assert!(at(0.5) < 1e-4 && at(0.95) < 1e-2, "applied table: residual median {} p95 {}", at(0.5), at(0.95));
        // a singular matrix gives no inverse instead of a broken render
        assert!(CameraRgb { matrix: [[0.0; 3]; 3], ..deferred }.inverse().is_none());
    }

    /// A small decoded picture: greys and colours, linear Rec.2020.
    fn picture() -> lightcraft_raster::Rgb32f {
        lightcraft_raster::Rgb32f::from_fn(24, 16, |x, y| {
            let t = (x as f32 + 0.5) / 24.0;
            match y / 4 {
                0 => [t, t, t],
                1 => [0.6 * t, 0.25 * t, 0.08 * t],
                2 => [0.10 * t, 0.45 * t, 0.12 * t],
                _ => [0.08 * t, 0.15 * t, 0.55 * t],
            }
        })
    }

    /// Default settings with profile `id` at `amount`.
    fn settings(id: &str, amount: f64) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.profile.id = id.into();
        s.profile.amount = amount;
        s
    }

    /// A raw source with `camera` as its camera colour.
    fn raw_info(camera: Option<CameraRgb>) -> crate::SourceInfo {
        crate::SourceInfo { raw: true, camera_rgb: camera.map(Arc::new), ..Default::default() }
    }

    /// Camera colour of `model` decoded through the identity matrix, no table.
    fn camera(model: &str) -> CameraRgb {
        CameraRgb { model: model.into(), matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], hue_sat: None, deferred: false, exposure: 1.0 }
    }

    /// The 8-bit render of `src` at its own size.
    fn rgba(src: &lightcraft_raster::Rgb32f, info: &crate::SourceInfo, s: &DevelopSettings) -> Vec<u8> {
        crate::render(src, info, s, &crate::RenderRequest::fit(src.width, src.height)).image.data.iter().flatten().copied().collect()
    }

    /// A plain decode's table is undone where the decode applied it, before exposure: at +1 EV a look sees twice the
    /// camera colour it sees at 0 EV, even where the table depends on brightness.
    #[test]
    fn exposure_scales_the_camera_colour_a_look_recovers() {
        // a table that turns dark colours one way and bright ones the other (value-major: value, hue, saturation)
        let data = vec![[-20.0, 1.0, 1.0], [-20.0, 1.0, 1.0], [20.0, 1.0, 1.0], [20.0, 1.0, 1.0]];
        let table = HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 2, data, srgb_value: false };
        let decoded = |cam: [f32; 3]| HueSat::new(&table).unwrap().apply(cam);
        let camera = CameraRgb { hue_sat: Some(Arc::new(table.clone())), ..camera("X-T4") };
        let params = LookParams { look: Arc::new(look_of("look:test/exposure", |lab| lab)), camera: Arc::new(camera), amount: 1.0, tone: None };
        let cam = [0.20, 0.12, 0.06];
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 2e-3);
        let at_0 = LookRun::new(&params, 1.0, None).unwrap().camera_rgb(decoded(cam));
        let at_1 = LookRun::new(&params, 2.0, None).unwrap().camera_rgb(decoded(cam).map(|v| v * 2.0));
        assert!(close(at_0, cam), "{at_0:?}");
        assert!(close(at_1, cam.map(|v| v * 2.0)), "{at_1:?}");
    }

    /// From process V4 Contrast and Blacks are calibrated operators that follow the rendering of a raw with a camera
    /// look (`light_v3`): a look leaves them to those operators rather than applying them a second time, and keeps
    /// Whites. Earlier processes, and a raw without a camera tone, apply all three on the look.
    #[test]
    fn from_process_v4_a_look_leaves_contrast_and_blacks_to_the_calibrated_operators() {
        use lightcraft_develop::Process::{V3, V4};
        register(look_of("look:test/v4", |lab| lab));
        let curve = crate::tone::CameraTone::new(std::array::from_fn(|i| {
            let x = (i + 1) as f32 / 33.0;
            [x, x]
        }))
        .unwrap();
        let toned = crate::SourceInfo { camera_tone: Some(curve), ..raw_info(Some(camera("X-T4"))) };
        let untoned = raw_info(Some(camera("X-T4")));
        let with = |process: lightcraft_develop::Process, contrast: f64, whites: f64, blacks: f64| {
            let mut s = settings("look:test/v4", 100.0);
            s.process = process.version();
            (s.light.contrast, s.light.whites, s.light.blacks) = (contrast, whites, blacks);
            s
        };
        let tone = |s: &DevelopSettings, info: &crate::SourceInfo| LookParams::new(s, info).unwrap().tone.is_some();
        assert!(!tone(&with(V4, 60.0, 0.0, -40.0), &toned), "V4: not on the look");
        assert!(crate::light_v3::LightOps::new(&with(V4, 60.0, 0.0, -40.0), &toned).is_some(), "V4: the calibrated operators");
        assert!(tone(&with(V4, 0.0, 30.0, 0.0), &toned), "V4 keeps Whites on the look");
        assert!(tone(&with(V3, 60.0, 0.0, -40.0), &toned), "V3 applies them on the look");
        assert!(tone(&with(V4, 60.0, 0.0, -40.0), &untoned), "no camera tone: no calibrated operators, so on the look");
        let src = picture();
        assert_ne!(rgba(&src, &toned, &with(V4, 60.0, 0.0, 0.0)), rgba(&src, &toned, &with(V4, 0.0, 0.0, 0.0)), "Contrast still acts");
    }

    /// V41's Vibrance comes before the tone curve, which a look replaces: with a look the earlier Vibrance still acts on
    /// the look's display colour, with its Amount at 0, between and in full (#521).
    #[test]
    fn a_look_keeps_the_earlier_vibrance_on_v41() {
        use lightcraft_develop::Process::{V37, V41};
        register(look_of("look:test/vibrance", |_| [0.55, 0.5, 0.42]));
        let (src, info) = (picture(), raw_info(Some(camera("X-T4"))));
        let at = |p: lightcraft_develop::Process, amount: f64, vibrance: f64| {
            let mut s = DevelopSettings { process: p.version(), ..settings("look:test/vibrance", amount) };
            s.color.vibrance = vibrance;
            rgba(&src, &info, &s)
        };
        for amount in [0.0, 50.0, 100.0] {
            assert_eq!(at(V41, amount, 70.0), at(V37, amount, 70.0), "amount {amount}");
            assert_ne!(at(V41, amount, 70.0), at(V41, amount, 0.0), "Vibrance acts at amount {amount}");
        }
        unregister("look:test/vibrance");
    }

    /// A look renders its own colour, only on raws of its camera whose decoder recorded their camera colour; at amount
    /// 0 it is the photo's starting look.
    #[test]
    fn a_look_replaces_the_starting_look_for_its_camera_only() {
        register(look_of("look:test/grey", |_| [0.5; 3]));
        let src = picture();
        let base = rgba(&src, &raw_info(Some(camera("X-T4"))), &settings("lc.color", 100.0));
        let looked = rgba(&src, &raw_info(Some(camera("X-T4"))), &settings("look:test/grey", 100.0));
        // Adobe RGB 0.5 everywhere: the same mid grey in every pixel (within a level of 8-bit dither)
        assert!(looked.chunks(4).all(|p| p[..3].iter().zip(&looked[..3]).all(|(a, b)| a.abs_diff(*b) <= 1)), "one colour");
        assert!((i32::from(looked[0]) - i32::from(looked[2])).abs() <= 1 && (100..=140).contains(&looked[0]), "{:?}", &looked[..4]);
        assert_ne!(looked, base);
        // not this camera, no camera colour, or a rendered (non-raw) source: the starting look
        assert_eq!(rgba(&src, &raw_info(Some(camera("X-T3"))), &settings("look:test/grey", 100.0)), base);
        assert_eq!(rgba(&src, &raw_info(None), &settings("look:test/grey", 100.0)), base);
        let jpeg = crate::SourceInfo { raw: false, ..raw_info(Some(camera("X-T4"))) };
        assert_eq!(rgba(&src, &jpeg, &settings("look:test/grey", 100.0)), rgba(&src, &jpeg, &settings("lc.color", 100.0)));
        // amount 0 is the starting look; 50 % lies between
        assert_eq!(rgba(&src, &raw_info(Some(camera("X-T4"))), &settings("look:test/grey", 0.0)), base);
        let half = rgba(&src, &raw_info(Some(camera("X-T4"))), &settings("look:test/grey", 50.0));
        // (a level for rounding and one for 8-bit dither, which can move the half and the ends apart)
        assert!(half.iter().zip(&base).zip(&looked).all(|((h, b), l)| h.saturating_add(2) >= *b.min(l) && *h <= b.max(l).saturating_add(2)));
        unregister("look:test/grey");
        assert_eq!(rgba(&src, &raw_info(Some(camera("X-T4"))), &settings("look:test/grey", 100.0)), base, "an unknown look renders nothing");
    }

    /// A photo decoded for a look (its table deferred) renders without one as the photo decoded with its table does.
    #[test]
    fn a_deferred_table_is_applied_to_renders_without_a_look() {
        // a table that turns hues one way for dark colours and the other way for bright ones, so it is not
        // scale-invariant and exposure changes what it does
        let data = (0..2 * 4 * 3).map(|i| [if i < 12 { 12.0 } else { -12.0 }, if i < 12 { 1.2 } else { 0.85 }, 1.0]).collect();
        let table = Arc::new(HsvTable { hue_divisions: 4, sat_divisions: 3, val_divisions: 2, data, srgb_value: true });
        let hue_sat = HueSat::new(&table).unwrap();
        let plain = picture();
        let mut with_table = plain.clone();
        for p in &mut with_table.data {
            *p = hue_sat.apply(*p).map(|v| v.max(0.0));
        }
        let decoded = |deferred| raw_info(Some(CameraRgb { hue_sat: Some(table.clone()), deferred, ..camera("X-T4") }));
        let mut s = settings("lc.color", 100.0);
        let want = rgba(&with_table, &decoded(false), &s);
        let got = rgba(&plain, &decoded(true), &s);
        assert!(got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1), "the deferred table renders as the applied one");
        assert_ne!(rgba(&plain, &decoded(false), &s), want, "the table changes the picture");
        // a look at amount 0 is the starting look, at any exposure
        register(look_of("look:test/deferred", |_| [0.5; 3]));
        s.light.exposure = 1.0;
        let starting = rgba(&with_table, &decoded(false), &s);
        let at_zero = rgba(&plain, &decoded(true), &settings_with("look:test/deferred", 0.0, 1.0));
        assert!(at_zero.iter().zip(&starting).all(|(a, b)| a.abs_diff(*b) <= 1), "amount 0 at +1 EV is the starting look");
        unregister("look:test/deferred");
    }

    /// Camera RGB of an X-T4 (its D65 forward matrix) to linear Rec.2020. Saturated camera colours come out with a
    /// channel below 0.
    fn x_t4_matrix() -> [[f32; 3]; 3] {
        REC2020.from_xyz().mul(&lightcraft_color::bradford(lightcraft_color::D50, lightcraft_color::D65)).mul(&Mat3(FORWARD)).to_f32()
    }

    /// A picture in camera RGB: greys and saturated colours of rising brightness.
    fn camera_picture() -> lightcraft_raster::Rgb32f {
        lightcraft_raster::Rgb32f::from_fn(24, 16, |x, y| {
            let t = (x as f32 + 0.5) / 24.0;
            match y / 4 {
                0 => [t, t, t],
                1 => [0.10 * t, 0.35 * t, 0.08 * t],
                2 => [0.55 * t, 0.06 * t, 0.02 * t],
                _ => [0.02 * t, 0.12 * t, 0.60 * t],
            }
        })
    }

    /// `picture` (camera RGB) as an X-T4 raw decoded for a look, and what its decoder records.
    fn decoded_for_a_look(picture: &lightcraft_raster::Rgb32f, hue_sat: Option<Arc<HsvTable>>) -> (lightcraft_raster::Rgb32f, CameraRgb) {
        let m = x_t4_matrix();
        let decoded = picture.map(|c| std::array::from_fn(|i| m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]));
        (decoded, CameraRgb { matrix: m, hue_sat, deferred: true, ..camera("X-T4") })
    }

    /// A look whose output tells every camera colour apart.
    fn telling_look(id: &str) -> Look {
        look_of(id, |lab| [lab[0] / 100.0, (lab[1] + 168.0) / 336.0, (lab[2] + 168.0) / 336.0])
    }

    /// Profile `id` at `amount`, without the sharpening and noise reduction that start on.
    fn bare(id: &str, amount: f64) -> DevelopSettings {
        let mut s = settings(id, amount);
        s.detail.sharpen_amount = 0.0;
        s.detail.nr_luminance = 0.0;
        s.detail.nr_color = 0.0;
        s
    }

    /// `adjust` through a mask that covers the whole picture.
    fn masked(adjust: lightcraft_develop::LocalAdjustments) -> lightcraft_develop::Mask {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
        let shape = MaskShape::LuminanceRange { lo: 0.0, hi: 1.0, lo_feather: 0.1, hi_feather: 0.1 };
        Mask { components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], adjust, ..Default::default() }
    }

    fn worst(a: &[u8], b: &[u8]) -> u8 {
        a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0)
    }

    /// A look sees the camera's colour whatever the starting colour's matrix does to it: a saturated colour outside
    /// Rec.2020 renders as it does from pixels that hold the camera colour itself, at any exposure.
    #[test]
    fn a_look_sees_camera_colours_outside_the_working_space() {
        register(telling_look("look:test/outside"));
        let picture = camera_picture();
        let (decoded, facts) = decoded_for_a_look(&picture, None);
        assert!(decoded.data.iter().any(|p| p.iter().any(|v| *v < -0.05)), "colours outside Rec.2020");
        let mut brighter = bare("look:test/outside", 100.0);
        brighter.light.exposure = 1.0;
        let mut local = bare("look:test/outside", 100.0);
        local.masks.push(masked(lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() }));
        for (what, s) in [("as shot", bare("look:test/outside", 100.0)), ("+1 EV", brighter), ("masked −1 EV", local)] {
            let want = rgba(&picture, &raw_info(Some(camera("X-T4"))), &s);
            let got = rgba(&decoded, &raw_info(Some(facts.clone())), &s);
            assert!(worst(&got, &want) <= 1, "{what}: {} levels apart", worst(&got, &want));
        }
        unregister("look:test/outside");
    }

    /// Edits that leave a flat picture as it is leave a look's rendering of it alone too, for a colour outside
    /// Rec.2020: none of them clips the colour on its way to the look.
    #[test]
    fn edits_before_a_look_keep_colours_outside_the_working_space() {
        use lightcraft_develop::{LocalAdjustments, Process};
        type Edit = fn(&mut DevelopSettings);
        register(telling_look("look:test/kept"));
        let flat = lightcraft_raster::Rgb32f::from_fn(48, 32, |_, _| [0.10, 0.35, 0.08]);
        let (decoded, facts) = decoded_for_a_look(&flat, None);
        let info = raw_info(Some(facts));
        let edits: [(&str, Edit); 6] = [
            ("colour noise reduction", |s| s.detail.nr_color = 50.0),
            ("colour noise reduction, process V3", |s| {
                s.process = Process::V3.version();
                s.detail.nr_color = 50.0;
            }),
            ("luminance noise reduction", |s| s.detail.nr_luminance = 50.0),
            ("dehaze", |s| s.effects.dehaze = 60.0),
            ("moiré", |s| s.masks.push(masked(LocalAdjustments { moire: 80.0, ..Default::default() }))),
            ("a healed spot", |s| {
                let (points, source_offset) = (vec![lightcraft_geom::Point::new(0.5, 0.5)], Some(lightcraft_geom::Point::new(-0.3, 0.0)));
                s.spots.push(lightcraft_develop::Spot {
                    mode: lightcraft_develop::SpotMode::Heal,
                    points,
                    size: 0.1,
                    source_offset,
                    ..Default::default()
                });
            }),
        ];
        for (what, edit) in edits {
            let mut s = bare("look:test/kept", 100.0);
            let mut plain = s.clone();
            edit(&mut s);
            plain.process = s.process;
            let (got, want) = (rgba(&decoded, &info, &s), rgba(&decoded, &info, &plain));
            assert!(worst(&got, &want) <= 1, "{what}: {} levels apart", worst(&got, &want));
        }
        unregister("look:test/kept");
    }

    /// Blue light in a photo decoded for a look may have no luminance in Rec.2020, but it has a mean, which Shadows reads:
    /// Dehaze leaving zero takes nothing of its lift away, and a mask's Exposure moves it as it moves other colours,
    /// whether a look renders the photo, half of one or none. Nor does a strong Dehaze move the photo's light by what little
    /// luminance it gives that blue.
    #[test]
    fn shadows_reads_blue_light_without_luminance() {
        register(look_of("look:test/blue", |lab| [(lab[0] / 15.0 + lab[2].abs() / 60.0).clamp(0.0, 1.0); 3]));
        // a bright sky, dark grey, and blue light of falling brightness, whose luminance crosses 0 from left to right
        let photo = lightcraft_raster::Rgb32f::from_fn(96, 64, |x, y| match y {
            0..24 => [0.4; 3],
            24..44 => [0.002; 3],
            _ => [0.02, 0.12, 0.60].map(|v| 0.25 * ((44.0 - y as f32) / 2.5).exp2() * (v + 0.06 * x as f32 / 96.0)),
        });
        let (decoded, facts) = decoded_for_a_look(&photo, None);
        let info = raw_info(Some(facts));
        let edit = |id: &str, amount: f64, dehaze: f64, shadows: f64| {
            let mut s = bare(id, amount);
            (s.effects.dehaze, s.light.shadows) = (dehaze, shadows);
            s
        };
        for (id, amount) in [("lc.color", 100.0), ("look:test/blue", 50.0), ("look:test/blue", 100.0)] {
            let shot = |dehaze: f64, shadows: f64| rgba(&decoded, &info, &edit(id, amount, dehaze, shadows));
            let lifted = shot(0.0, 100.0);
            assert!(worst(&lifted, &shot(0.0, 0.0)) > 5, "{id} {amount}: Shadows lifts");
            for dehaze in [-1.0, 1.0] {
                let far = worst(&shot(dehaze, 100.0), &lifted);
                assert!(far <= 2, "{id} {amount}, dehaze {dehaze}: {far} levels apart");
            }
            let mut s = edit(id, amount, 0.0, 100.0);
            s.masks.push(masked(lightcraft_develop::LocalAdjustments { exposure: 2.0, ..Default::default() }));
            let blue = |img: &[u8], y: usize| img[(y * 96 + 10) * 4 + 2];
            // (five rows up the photo is two stops brighter)
            let (got, want) = (blue(&rgba(&decoded, &info, &s), 57), blue(&lifted, 52));
            assert!(got.abs_diff(want) <= 4, "{id} {amount}, two stops brighter: {got}, not {want}");
        }
        let light = |dehaze: f64| {
            let s = edit("lc.color", 100.0, dehaze, 100.0);
            let frame = crate::frame_for(&decoded, &info, &s, true);
            {
                let whole = crate::local::Measured { frame: &frame, size: (96, 64), whole: true, straight: false, haze: None };
                crate::local::frame_range((&decoded).into(), &info, &s, whole).unwrap().light.unwrap().light
            }
        };
        assert!((light(100.0) - light(0.0)).abs() < 1.0, "the light: {} and {} stops", light(100.0), light(0.0));
        unregister("look:test/blue");
    }

    /// Whites and Blacks above 0 read that blue light by its mean too (`docs/levels.md`): it moves the photo's reach as a grey
    /// of the same mean does, and Blacks lifts it as the same light made brighter, once, whether it has luminance or not.
    #[test]
    fn whites_and_blacks_read_blue_light_without_luminance() {
        register(look_of("look:test/blue_levels", |lab| [(lab[0] / 15.0 + lab[2].abs() / 60.0).clamp(0.0, 1.0); 3]));
        // blue light of falling brightness, whose luminance crosses 0 from left to right
        let blue = |x: usize| [0.02, 0.12, 0.60].map(|v| v + 0.06 * x as f32 / 96.0);
        let mean = |c: [f32; 3]| c.iter().sum::<f32>() / 3.0;
        let falling = |y: usize| 0.25 * (-(y as f32) / 8.0).exp2();
        let photo = lightcraft_raster::Rgb32f::from_fn(96, 64, |x, y| blue(x).map(|v| falling(y) * v));
        let (decoded, facts) = decoded_for_a_look(&photo, None);
        assert!(decoded.data.iter().any(|c| 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2] < 0.0), "blue without luminance");
        let info = raw_info(Some(facts));
        let edit = |id: &str, amount: f64, whites: f64, blacks: f64| {
            let mut s = bare(id, amount);
            (s.light.whites, s.light.blacks) = (whites, blacks);
            s
        };
        let reach = |src: &lightcraft_raster::Rgb32f| {
            let s = edit("lc.color", 100.0, 100.0, 0.0);
            let frame = crate::frame_for(src, &info, &s, true);
            let range = crate::local::frame_range(
                src.into(),
                &info,
                &s,
                crate::local::Measured { frame: &frame, size: (96, 64), whole: true, straight: false, haze: None },
            )
            .unwrap();
            range.tones.as_ref().unwrap().reach(0.0, 0.0, 0.0).unwrap()
        };
        let grey = decoded.map(|c| [mean(c); 3]);
        assert!((reach(&decoded) - reach(&grey)).abs() < 0.01, "the reach: {} and {}", reach(&decoded), reach(&grey));
        let lift = crate::levels::BlacksLift::new(&edit("lc.color", 100.0, 0.0, 100.0), &info).unwrap();
        // (without a look a render clips the colour before the tones, as for a plain decode)
        let clipped = decoded.map(|c| lift.apply(c.map(|v| v.max(0.0))));
        let signed = decoded.map(|c| lift.apply(c));
        for (id, amount, lifted) in
            [("lc.color", 100.0, &clipped), ("look:test/blue_levels", 0.0, &clipped), ("look:test/blue_levels", 100.0, &signed)]
        {
            let got = rgba(&decoded, &info, &edit(id, amount, 0.0, 100.0));
            let plain = edit(id, amount, 0.0, 0.0);
            assert!(worst(&got, &rgba(&decoded, &info, &plain)) > 5, "{id} {amount}: Blacks lifts");
            let far = worst(&got, &rgba(lifted, &info, &plain));
            assert!(far <= 1, "{id} {amount}: {far} levels apart");
        }
        unregister("look:test/blue_levels");
    }

    /// Whites acts once under a measured look, in the curve stage after it: on a grey it is V51's curve alone, at any profile
    /// amount (review on #6879). The look itself has Whites up to V17 only, whichever way the slider goes.
    #[test]
    fn whites_act_once_under_a_look() {
        use lightcraft_develop::Process::{V17, V18, V50, V51};
        register(look_of("look:test/whites", |lab| [(lab[0] / 100.0).clamp(0.0, 1.0); 3]));
        let info = raw_info(Some(camera("X-T4")));
        let src = lightcraft_raster::Rgb32f::from_fn(96, 64, |x, _| [0.3 * (-(x as f32) / 16.0).exp2(); 3]);
        let edit = |amount: f64, whites: f64| {
            let mut s = bare("look:test/whites", amount);
            s.light.whites = whites;
            s
        };
        for (process, on_look) in [(V17, true), (V18, false), (V50, false), (V51, false)] {
            for whites in [-60.0, 60.0] {
                let s = DevelopSettings { process: process.version(), ..edit(100.0, whites) };
                assert_eq!(LookParams::new(&s, &info).unwrap().tone.is_some(), on_look, "{process:?} at {whites}");
            }
        }
        for amount in [0.0, 50.0, 100.0] {
            let s = edit(amount, 60.0);
            let frame = crate::frame_for(&src, &info, &s, true);
            let of = crate::local::Measured { frame: &frame, size: (96, 64), whole: true, straight: false, haze: None };
            let range = crate::local::frame_range((&src).into(), &info, &s, of).unwrap();
            let reach = range.tones.as_ref().unwrap().reach(0.0, 0.0, 0.0).unwrap();
            let curve = crate::levels::whites(crate::levels::held_gain(60.0, reach, 0.0, true), 4096);
            let (plain, got) = (rgba(&src, &info, &edit(amount, 0.0)), rgba(&src, &info, &s));
            assert!(worst(&plain, &got) > 5, "{amount}: Whites lifts");
            for (p, g) in plain.chunks(4).zip(got.chunks(4)) {
                let want = 255.0 * curve.eval(f32::from(p[1]) / 255.0);
                // (half a level of the plain render, times the curve's slope, and half of this one)
                assert!((f32::from(g[1]) - want).abs() < 3.0, "{amount}: {} became {}, not {want}", p[1], g[1]);
            }
        }
        unregister("look:test/whites");
    }

    /// The starting look of a photo decoded for a look, at amount 0 or with no look, is what the plain decode renders,
    /// under a mask, at another white balance and with global Shadows too, and for colours outside Rec.2020. Shadows reads
    /// the light of the whole photo and the tones around each pixel: blue light with no luminance in Rec.2020 must not move
    /// the light for a grey far from it, nor leave an edge around itself (review on #6877).
    #[test]
    fn the_starting_look_matches_the_plain_decode_under_edits() {
        use lightcraft_develop::{LocalAdjustments, WbMode};
        // dark colours turn one way and bright ones the other, so what the table does depends on the level it sees
        let data = (0..2 * 4 * 3).map(|i| [if i < 12 { 14.0 } else { -14.0 }, if i < 12 { 1.2 } else { 0.8 }, 1.0]).collect();
        let table = Arc::new(HsvTable { hue_divisions: 4, sat_divisions: 3, val_divisions: 2, data, srgb_value: true });
        let hue_sat = HueSat::new(&table).unwrap();
        let decodes = |picture: &lightcraft_raster::Rgb32f| {
            let (decoded, facts) = decoded_for_a_look(picture, Some(table.clone()));
            let plain = decoded.map(|c| hue_sat.apply(c).map(|v| v.max(0.0)));
            (decoded, plain, raw_info(Some(CameraRgb { deferred: false, ..facts.clone() })), raw_info(Some(facts)))
        };
        let small = decodes(&camera_picture());
        // a sky, dark grey and a blue light in it, larger than the small render that the light is measured on
        let night = decodes(&lightcraft_raster::Rgb32f::from_fn(768, 512, |x, y| match (x, y) {
            (_, 0..128) => [0.4; 3],
            (256..448, 256..384) => [0.006, 0.036, 0.18],
            _ => [0.004; 3],
        }));
        assert!(luminance_2020(night.0.data[320 * 768 + 350]) < 0.0, "blue light without luminance");
        register(look_of("look:test/start", |_| [0.5; 3]));
        type Edit = fn(&mut DevelopSettings);
        let edits: [(&str, Edit); 4] = [
            ("masked +1 EV", |s| s.masks.push(masked(LocalAdjustments { exposure: 1.0, ..Default::default() }))),
            ("masked −2 EV and warmer", |s| s.masks.push(masked(LocalAdjustments { exposure: -2.0, temp: 40.0, ..Default::default() }))),
            ("+1 EV and masked −1 EV", |s| {
                s.light.exposure = 1.0;
                s.masks.push(masked(LocalAdjustments { exposure: -1.0, ..Default::default() }));
            }),
            ("another white balance", |s| {
                s.wb.mode = WbMode::Custom;
                s.wb.temp = 4300.0;
                s.wb.tint = 10.0;
            }),
        ];
        let shadows: (&str, Edit) = ("Shadows +100", |s| s.light.shadows = 100.0);
        for ((what, edit), photo) in edits.into_iter().map(|e| (e, &small)).chain([(shadows, &night)]) {
            let (decoded, plain, plain_info, look_info) = photo;
            let (mut start, mut zero) = (bare("lc.color", 100.0), bare("look:test/start", 0.0));
            edit(&mut start);
            edit(&mut zero);
            let want = rgba(plain, plain_info, &start);
            let (none, at_zero) = (rgba(decoded, look_info, &start), rgba(decoded, look_info, &zero));
            assert!(worst(&none, &want) <= 1, "{what}, no look: {} levels apart", worst(&none, &want));
            assert!(worst(&at_zero, &want) <= 1, "{what}, amount 0: {} levels apart", worst(&at_zero, &want));
        }
        // Whites follows the photo's tones after Highlights, so what that makes of the blue light reaches a grey far from it
        // (review on #6879). The blue itself is not compared: Highlights reads it as it did before V51.
        // (as large as the render the tones are read from, so that no edge is mixed before the starting colour is complete)
        let lamps = |x: usize, y: usize| if x >= 140 { [0.03, 0.18, 0.90] } else { [0.004 * (1.0 + y as f32 / 32.0); 3] };
        let (decoded, plain, plain_info, look_info) = &decodes(&lightcraft_raster::Rgb32f::from_fn(200, 128, lamps));
        let edit = |id: &str, amount: f64| {
            let mut s = bare(id, amount);
            (s.light.exposure, s.light.highlights, s.light.whites) = (2.0, -100.0, 100.0);
            s
        };
        let greys = |img: Vec<u8>| [(20, 20), (60, 70), (100, 110)].map(|(x, y): (usize, usize)| img[4 * (y * 200 + x)]);
        let want = greys(rgba(plain, plain_info, &edit("lc.color", 100.0)));
        for (id, amount) in [("lc.color", 100.0), ("look:test/start", 0.0)] {
            let got = greys(rgba(decoded, look_info, &edit(id, amount)));
            assert!(worst(&got, &want) <= 1, "Whites after Highlights, {id}: {got:?}, not {want:?}");
        }
        unregister("look:test/start");
    }

    /// The same pixels can come with another kind of decode. Nothing made of them for the one serves the other: neither the
    /// white-balanced pixels and their planes, nor the photo's range and light, nor its haze map (review on #6877).
    #[test]
    fn the_same_pixels_from_another_decode_are_not_served_from_the_caches() {
        // (a table that turns every colour grey, so that the finished starting colour has another light too)
        let table = Arc::new(HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 0.0, 1.0]; 2], srgb_value: false });
        // dark grey under much blue light, whose luminance crosses 0 from left to right
        let picture = lightcraft_raster::Rgb32f::from_fn(24, 16, |x, y| {
            let t = (x as f32 + 0.5) / 24.0;
            if y < 4 { [0.05 * t; 3] } else { [0.02, 0.12, 0.60].map(|v| 0.5 * v + 0.06 * t) }
        });
        let (decoded, facts) = decoded_for_a_look(&picture, Some(table));
        let src = Arc::new(decoded);
        let kinds = [true, false].map(|deferred| raw_info(Some(CameraRgb { deferred, ..facts.clone() })));
        let req = crate::RenderRequest::fit(src.width, src.height);
        type Edit = fn(&mut DevelopSettings);
        let edits: [(&str, Edit); 4] = [
            ("no edit", |_| ()),
            ("Highlights", |s| s.light.highlights = -100.0),
            ("Shadows", |s| s.light.shadows = 100.0),
            ("Dehaze", |s| s.effects.dehaze = 80.0),
        ];
        let held = edits.map(|(what, edit)| {
            let mut s = bare("lc.color", 100.0);
            edit(&mut s);
            let stages = crate::StageCache::default();
            let shots = [0, 1, 0].map(|k| {
                let warm = crate::render_cached(&src, &kinds[k], &s, &req, &stages).image;
                let fresh = crate::render(&lightcraft_raster::Rgb32f::clone(&src), &kinds[k], &s, &req).image;
                assert!(warm == fresh, "{what}, decode {k}: something of the other was kept");
                warm
            });
            assert!(shots[0] != shots[1], "{what}: the decodes differ");
            stages.bytes()
        });
        assert!(held[2] > held[1], "the plane that only Shadows needs counts as memory: {held:?}");
    }

    /// Default settings with profile `id` at `amount` and exposure `ev`.
    fn settings_with(id: &str, amount: f64, ev: f64) -> DevelopSettings {
        let mut s = settings(id, amount);
        s.light.exposure = ev;
        s
    }

    /// A look and a source decoded for one render on the CPU; other renders, and a look the source can't render, don't
    /// need it.
    #[test]
    fn looks_and_deferred_sources_need_the_cpu() {
        register(look_of("look:test/cpu", |_| [0.5; 3]));
        let table = Arc::new(HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 1.0, 1.0]; 2], srgb_value: false });
        let plain = raw_info(Some(camera("X-T4")));
        let deferred = raw_info(Some(CameraRgb { hue_sat: Some(table), deferred: true, ..camera("X-T4") }));
        assert!(needs_cpu(&settings("look:test/cpu", 100.0), &plain));
        assert!(!needs_cpu(&settings("lc.color", 100.0), &plain));
        assert!(needs_cpu(&settings("lc.color", 100.0), &deferred), "the starting colour the decode left out");
        assert!(!needs_cpu(&settings("look:test/cpu", 100.0), &raw_info(Some(camera("X-T3")))), "another camera's look");
        assert!(!needs_cpu(&settings("look:test/cpu", 100.0), &raw_info(None)));
        unregister("look:test/cpu");
    }
}
