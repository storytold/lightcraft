//! Parameter blocks: the per-pixel stage's [`FinishParams`] packed into the 32-bit words the
//! `finish` kernel reads (`F_*` constants, generated from [`FIELDS`]), plus its auxiliary tables.

use lightcraft_develop::VignetteStyle;
use lightcraft_pipeline::OutputDepth;
use lightcraft_pipeline::colorops::{POINT_WORDS, PointK};
use lightcraft_pipeline::finish::{CURVE_LUT_N, FinishParams, GrainModel, LocalCurve, MASK_TERMS, ROLLOFF_KNEE, srgb_lut};
use lightcraft_pipeline::haze::{self, HazeMap};
use lightcraft_pipeline::mixer_stage::{MaskMixer, MixerStage};

use crate::MAX_MASK_POINTS;
use crate::ctx::{FailKind, fail};

/// Entries per tone-curve table (`lightcraft_pipeline::finish` builds them at this size).
pub const CURVE_N: u32 = CURVE_LUT_N as u32;

/// Set on every deep output word to distinguish a written zero from a missing sample.
pub const DEEP_WRITTEN: u32 = 1 << 31;
pub const DEEP_U16: u32 = 2;

/// Field name and number of 32-bit words.
const FIELDS: &[(&str, usize)] = &[
    ("W", 1),
    ("H", 1),
    ("NMASK", 1),
    ("MASK_OFF", 1),
    ("MASK_MIX_COUNT", 1),
    ("MASK_MIX_OFF", 1),
    // the masks' own Point Color table in `aux` (counts per mask, then the samples), 0 = none
    ("HAS_MPC", 1),
    ("MPC_OFF", 1),
    ("SRGB_OFF", 1),
    ("CURVE_OFF", 1),
    ("CURVES", 1),
    // the masks' local Curves in `aux`: per mask a slot per colour channel (its table, or −1: none), then the tables
    ("LCURVE_OFF", 1),
    ("LCURVES", 1),
    ("STAGE", 1),
    ("STAGE_OFF", 1),
    ("STAGE_REFINE", 1),
    ("MSTAGE", 1),
    ("MSTAGE_OFF", 1),
    ("MGRADE", 1),
    ("MGRADE_OFF", 1),
    ("MASK_GRADE_OFF", 1),
    ("RGB_TONE", 1),
    ("ROLLOFF", 1),
    // process V41's Vibrance before the tone map (0 = off)
    ("VSTAGE", 1),
    ("VSTAGE_GAIN", 1),
    ("VSTAGE_FADE", 1),
    ("VSTAGE_DARKEN", 1),
    ("HS_RANGE", 1),
    ("HS_RANGE_LO", 1),
    ("HS_RANGE_HI", 1),
    ("SH_RANGE", 1),
    ("SH_KNEE", 1),
    ("SH_PEAK", 1),
    ("SH_TOP", 1),
    // `hs_range::FrameLight::mean`: its size and offset in `aux`
    ("SH_MEAN_W", 1),
    ("SH_MEAN_H", 1),
    ("SH_MEAN_OFF", 1),
    ("STAGE_WHITES", 1),
    ("GAIN", 1),
    ("EXPO_KNEE", 1),
    ("BLEND_MASK_COLOURS", 1),
    ("KEEP_SAT", 1),
    ("EV", 1),
    ("AIR", 1),
    ("AIR_PRE", 1),
    ("HL", 1),
    ("SH", 1),
    ("CLAR", 1),
    ("TEX", 1),
    ("DEHAZE", 1),
    ("SHARPEN", 1),
    ("SHARPEN_MASK", 1),
    ("SHARPEN_LIMIT", 1),
    ("SHARPEN_GAIN", 1),
    ("SHARPEN_V3", 1),
    ("SHP_OFF", 1),
    ("HAS_SHP", 1),
    ("HAS_CLAR", 1),
    ("HAS_TEX", 1),
    ("HAS_DARK", 1),
    // Nonzero width selects V30 Dehaze: the dark binding holds the interleaved proxy coefficients.
    ("HAZE_W", 1),
    ("HAZE_H", 1),
    ("HAZE_AIR", 3),
    // Encoded exposed and compressed veil RGB, then its pre-exposure linear luminance.
    ("HAZE_VEIL", 4),
    ("HAZE_COMP_OFF", 1),
    ("HAS_CHROMA", 1),
    ("OPS_IDENTITY", 1),
    ("VIBRANCE", 1),
    ("SATURATION", 1),
    ("MIXER", 1),
    ("MIX_HUE", 8),
    ("MIX_SAT", 8),
    ("MIX_LUM", 8),
    ("NPC", 1),
    ("PC", 8 * POINT_WORDS),
    ("BW", 1),
    ("BW_MIX", 8),
    ("GRADING", 1),
    ("WHEELS", 12),
    ("BLENDING", 1),
    ("BALANCE", 1),
    ("SKIN", 1),
    ("BANDH", 8),
    ("VIG", 1),
    ("VIG_AMOUNT", 1),
    ("VIG_START", 1),
    ("VIG_WIDTH", 1),
    ("VIG_ASPECT_MIX", 1),
    ("VIG_POWER", 1),
    ("VIG_HL", 1),
    ("VIG_STYLE", 1),
    // darken only up to SDR white, keeping the excess (`Vig::keep_headroom`: an HDR render with an SDR-only profile)
    ("VIG_KEEP", 1),
    // the vignette's frame (`FinishParams::vig_aff`): render pixel → frame pixel, and the frame's size
    ("VIG_AFF", 6),
    ("VIG_SIZE", 2),
    // Full-output window offset and size for dithering and Dehaze.
    ("VIG_VIEW", 4),
    ("GRAIN", 1),
    // 0 = value noise (processes V1 to V6: GRAIN_AMT, GRAIN_SC, GRAIN_ROUGH), 1 = crystal layers (V7)
    ("GRAIN_MODEL", 1),
    // crystal grain: amplitude, footprint (tile px per output px), the tori's tables in `aux`
    ("GRAIN_K", 1),
    ("GRAIN_FOOT", 1),
    ("GRAIN_SAT", 2),
    ("GRAIN_AMT", 1),
    ("GRAIN_SC", 1),
    ("GRAIN_ROUGH", 1),
    ("GRAIN_SEED", 1),
    ("GRAIN_AFF", 6),
    // local grain (`FinishParams::grain_local`): the model is at Amount 100 and each pixel scales it by
    // clamp(GRAIN_BASE + the masks' summed grain term, 0, 1)
    ("GRAIN_LOCAL", 1),
    ("GRAIN_BASE", 1),
    ("REFINE_SAT", 1),
    ("CALIB", 1),
    ("CALIB_M", 9),
    ("SHADOW_TINT", 1),
    ("OUT_M", 9),
    ("OUT_Y", 3),
    ("OUT_TRC", 1),
    ("OUT_GAMMA", 1),
    // a LUT profile: its table in `aux` at LUT_OFF (size³ rgb, red fastest), amount and domain
    ("LUT", 1),
    ("LUT_OFF", 1),
    ("LUT_N", 1),
    ("LUT_AMT", 1),
    ("LUT_CLIP", 1),
    ("LUT_EXTEND", 1),
    ("LUT_CONTINUE", 1),
    ("LUT_TRC", 1),
    // where a colour table's grid reaches 0 and SDR white (`color_table::hdr_knees`)
    ("LUT_KNEE0", 1),
    ("LUT_KNEE", 1),
    ("LUT_MIN", 3),
    ("LUT_MAX", 3),
    // a colour table that clips: linear output RGB to its linear RGB and back (`color_table::ClipSpace`)
    ("LUT_INTO", 9),
    ("LUT_BACK", 9),
    // soft proofing (matrix proofs; `ProofParams`): working → proof RGB, its luma, proof → output, warnings
    ("PROOF", 1),
    ("PROOF_M", 9),
    ("PROOF_Y", 3),
    ("PROOF_OUT", 9),
    ("PROOF_DEST_WARN", 1),
    ("PROOF_DISP_WARN", 1),
    // first row of a band dispatch (the kernel runs over rows Y0.., see `render`)
    ("Y0", 1),
    // Frame row corresponding to row zero of the bound storage.
    ("BAND_Y", 1),
    ("GRID_GROUPS", 1),
    ("GRID_DONE", 1),
    // process V4's calibrated Contrast, Blacks (`FinishParams::light`): the number of active
    // operators (0 = none), each one's mode (`light_v3::Mode::code`, or 3: hue preserving,
    // `LightOps::hue_preserving`) and mix weight, and the offset of their tables in `aux` (LIGHT_N
    // entries each, in order)
    ("LIGHT_OPS", 1),
    ("LIGHT_MODE", 2),
    ("LIGHT_W", 2),
    ("LIGHT_OFF", 1),
    // the render's peak over SDR white (`FinishParams::peak`; above 1: an HDR render)
    ("PEAK", 1),
    ("MONOTONE_CHROMA", 1),
    // `finish::ChromaBound`: working → linear sRGB, and the slopes the fit needs
    ("CHROMA_REF_M", 9),
    ("CHROMA_NEED", 2),
    // Apple ProRAW's tone in Lightroom's chain (`FinishParams::proraw`, `proraw::ProRawMap`): on
    // (its table on greys is the tone LUT), then its stages (`proraw::ToneStages`, Whites / Blacks
    // set): on, the stage tables' offsets in `aux` and the Blacks / Whites luminance-gain share
    ("TONE_RGB", 1),
    ("TONE_STAGED", 1),
    ("TONE_PRE_OFF", 1),
    ("TONE_BK", 1),
    ("TONE_BK_OFF", 1),
    ("TONE_KB", 1),
    ("TONE_WH", 1),
    ("TONE_WH_OFF", 1),
    ("TONE_KW", 1),
    ("TONE_POST_OFF", 1),
    // Contrast as its own stage after Highlights / Shadows (`ProRawMap::apply_contrast_rgb`): on,
    // and its table's offset in `aux`
    ("TONE_CON", 1),
    ("TONE_CON_OFF", 1),
    // Highlights / Shadows inside the staged map (`ProRawMap::apply_rgb_hs`): on, the profile curve,
    // its inverse and the neighbourhood (base operator + curve) tables' offsets in `aux`
    ("TONE_HS_IN", 1),
    ("TONE_PROF_OFF", 1),
    ("TONE_PROFINV_OFF", 1),
    ("TONE_CTX_OFF", 1),
    // an HDR render's highlight lift over scene luminance (`ProRawMap::apply_hdr`): on, its offset
    ("TONE_HDR", 1),
    ("TONE_HDR_OFF", 1),
    // Highlights / Shadows after the tone map (`proraw::LrHs`): on, then per slider its amount
    // (relative to the reference), pixel / neighbourhood blend and table
    ("LR_HS", 1),
    ("LR_HL", 1),
    ("LR_HL_ALPHA", 1),
    ("LR_HL_TAB", lightcraft_pipeline::proraw::LR_KNOTS),
    ("LR_SH", 1),
    ("LR_SH_ALPHA", 1),
    ("LR_SH_TAB", lightcraft_pipeline::proraw::LR_KNOTS),
    // 0 = packed RGBA8; deep renders use the exact sRGB curve and three marked words per pixel.
    // 1 = linear float bits, DEEP_U16 = display-encoded U16 samples.
    ("DEEP", 1),
];

/// `(name, index)` of every field (for the WGSL constants).
pub fn finish_fields() -> Vec<(&'static str, usize)> {
    let mut i = 0;
    FIELDS
        .iter()
        .map(|(n, len)| {
            let r = (*n, i);
            i += len;
            r
        })
        .collect()
}

/// Offset of field `name`; `None` (and a debug assertion) for a name not in [`FIELDS`].
pub fn index(name: &str) -> Option<usize> {
    let mut i = 0;
    for (n, len) in FIELDS {
        if *n == name {
            return Some(i);
        }
        i += len;
    }
    debug_assert!(false, "unknown finish field {name}");
    None
}

/// A parameter block being filled by name.
pub struct Block(pub Vec<u32>);

impl Block {
    fn new() -> Block {
        Block(vec![0; FIELDS.iter().map(|f| f.1).sum()])
    }
    fn f(&mut self, name: &str, v: f32) {
        self.u(name, v.to_bits());
    }
    fn u(&mut self, name: &str, v: u32) {
        if let Some(slot) = index(name).and_then(|i| self.0.get_mut(i)) {
            *slot = v;
        }
    }
    fn b(&mut self, name: &str, v: bool) {
        self.u(name, v as u32);
    }
    fn fs(&mut self, name: &str, v: &[f32]) {
        let Some(i) = index(name) else { return };
        for (slot, x) in self.0.iter_mut().skip(i).zip(v) {
            *slot = x.to_bits();
        }
    }
}

/// Which optional planes are bound.
pub struct Present {
    pub clarity: bool,
    pub texture: bool,
    /// The sharpening blur plane (after the texture plane in `tex` when both are present).
    pub sharpen: bool,
    pub dark: bool,
    /// The blurred chromaticity follows the mask planes in the `masks` buffer.
    pub chroma: bool,
}

/// Apple ProRAW's Lightroom chain (process V17): its tables appended to `aux`, and the fields
/// that switch the finish kernel to it and point at them.
fn proraw_fields(p: &mut Block, aux: &mut Vec<f32>, fp: &FinishParams) {
    let mut push = |t: &[f32]| {
        let off = aux.len() as u32;
        aux.extend_from_slice(t);
        off
    };
    let proraw = fp.proraw.as_ref().map(|map| {
        let stages = map
            .stages()
            .map(|s| (push(&s.pre), s.blacks.as_ref().map(|(t, k)| (push(t), *k)), s.whites.as_ref().map(|(t, k)| (push(t), *k)), push(&s.post)));
        let contrast = map.contrast_table().map(&mut push);
        let hs_in = map.stages().filter(|_| map.hs_inside()).map(|s| (push(&s.profile), push(&s.profile_inv), push(&s.context)));
        let hdr = map.hdr().map(|(_, t)| push(t));
        (stages, contrast, hs_in, hdr)
    });
    if let Some((stages, contrast, hs_in, hdr)) = proraw {
        p.b("TONE_RGB", true);
        if let Some((pre, blacks, whites, post)) = stages {
            p.b("TONE_STAGED", true);
            p.u("TONE_PRE_OFF", pre);
            p.u("TONE_POST_OFF", post);
            if let Some((off, k)) = blacks {
                p.b("TONE_BK", true);
                p.u("TONE_BK_OFF", off);
                p.f("TONE_KB", k);
            }
            if let Some((off, k)) = whites {
                p.b("TONE_WH", true);
                p.u("TONE_WH_OFF", off);
                p.f("TONE_KW", k);
            }
        }
        if let Some(off) = contrast {
            p.b("TONE_CON", true);
            p.u("TONE_CON_OFF", off);
        }
        if let Some((prof, inv, ctx)) = hs_in {
            p.b("TONE_HS_IN", true);
            p.u("TONE_PROF_OFF", prof);
            p.u("TONE_PROFINV_OFF", inv);
            p.u("TONE_CTX_OFF", ctx);
        }
        if let Some(off) = hdr {
            p.b("TONE_HDR", true);
            p.u("TONE_HDR_OFF", off);
        }
    }
    if let Some(lr) = &fp.lr_hs {
        p.b("LR_HS", true);
        p.f("LR_HL", lr.hl.1);
        p.f("LR_HL_ALPHA", lr.hl.0.alpha);
        p.fs("LR_HL_TAB", &lr.hl.0.tab);
        p.f("LR_SH", lr.sh.1);
        p.f("LR_SH_ALPHA", lr.sh.0.alpha);
        p.fs("LR_SH_TAB", &lr.sh.0.tab);
    }
}

/// Appends the masks' own Point Color table to `aux` and says whether any mask has a sample. `None` fails the render
/// ([`FailKind::Fatal`]): there are more than [`MAX_MASK_POINTS`] samples.
fn mask_point_table(aux: &mut Vec<f32>, masks: usize, mask_points: &[&[PointK]]) -> Option<bool> {
    let total: usize = mask_points.iter().map(|k| k.len()).sum();
    if total > MAX_MASK_POINTS {
        fail(FailKind::Fatal, format!("{total} mask Point Color samples, at most {MAX_MASK_POINTS}"));
        return None;
    }
    if total > 0 {
        aux.extend((0..masks).map(|m| mask_points.get(m).map_or(0, |k| k.len()) as f32));
        aux.extend(mask_points.iter().take(masks).flat_map(|k| k.iter().flat_map(|k| k.words())));
    }
    Some(total > 0)
}

fn append_measured_mixer(aux: &mut Vec<f32>, mixer: &MixerStage) {
    aux.extend(mixer.chroma.iter().flatten());
    aux.extend_from_slice(&mixer.light);
    aux.extend_from_slice(&mixer.table[..]);
}

/// One record per active mixer (mask index, coefficient offset, measured flag), then coefficients.
fn append_mask_mixers(aux: &mut Vec<f32>, mixers: &[(usize, MaskMixer)]) -> Option<()> {
    let head = aux.len();
    aux.resize(head + 3 * mixers.len(), 0.0);
    for (slot, (index, mixer)) in mixers.iter().enumerate() {
        let record = head + 3 * slot;
        let offset = aux.len();
        if (*index as f32) as usize != *index || (offset as f32) as usize != offset {
            fail(FailKind::Limit, "mask HSL mixer table exceeds its index range".into());
            return None;
        }
        aux[record..record + 3].copy_from_slice(&[*index as f32, offset as f32, matches!(mixer, MaskMixer::Measured(_)) as u8 as f32]);
        match mixer {
            MaskMixer::Legacy(ops) => {
                aux.extend_from_slice(&ops.hue);
                aux.extend_from_slice(&ops.sat);
                aux.extend_from_slice(&ops.lum);
            }
            MaskMixer::Measured(stage) => append_measured_mixer(aux, stage),
        }
    }
    Some(())
}

/// Append the local color tables in shader order, returning Point Color availability and the mixer offset.
fn append_mask_colors(aux: &mut Vec<f32>, masks: usize, points: &[&[PointK]], mixers: &[(usize, MaskMixer)]) -> Option<(bool, usize)> {
    let has_points = mask_point_table(aux, masks, points)?;
    let mixer_offset = aux.len();
    append_mask_mixers(aux, mixers)?;
    Some((has_points, mixer_offset))
}

fn append_grade(aux: &mut Vec<f32>, g: &lightcraft_pipeline::grading_stage::GradingStage) {
    aux.extend_from_slice(&g.lum);
    for w in &g.wheels {
        aux.extend_from_slice(&w.tint);
        aux.extend(w.damping.iter().flatten());
        aux.extend_from_slice(&w.profile);
    }
}

/// One offset per evaluated mask, then each active grade's wheel count and shared grading tables.
fn mask_grade_table(aux: &mut Vec<f32>, fp: &FinishParams, mask_count: usize) -> Option<u32> {
    let mut head = None;
    for i in 0..mask_count {
        let Some(g) = fp.mask_grade(i) else { continue };
        let start = *head.get_or_insert_with(|| {
            let start = aux.len();
            aux.resize(start + mask_count, 0.0);
            start
        });
        let off = aux.len();
        if off > 1 << f32::MANTISSA_DIGITS {
            fail(FailKind::Fatal, "mask grading tables exceed the GPU offset range".into());
            return None;
        }
        aux[start + i] = off as f32;
        aux.push(g.wheels.len() as f32);
        append_grade(aux, g);
    }
    Some(head.map_or(0, |off| off as u32))
}

/// The masks of a render in evaluation order: their local adjustments' terms, IDs for Point Color lookup,
/// and local Curves ([`lightcraft_pipeline::finish::local_curve_luts`]).
#[derive(Clone, Copy)]
pub struct MaskTables<'a> {
    pub terms: &'a [[f32; MASK_TERMS]],
    pub ids: &'a [u32],
    pub curves: &'a [Option<LocalCurve>],
}

/// Appends the masks' local Curves to `aux` and says whether any mask has one: three slots per mask (red, green, blue:
/// the number of the channel's table, or −1 where its curve is linear), then the tables. `None` fails the render
/// ([`FailKind::Fatal`]): a table is not [`CURVE_N`] long, which would shift every offset after it.
fn local_curve_tables(aux: &mut Vec<f32>, masks: usize, curves: &[Option<LocalCurve>]) -> Option<bool> {
    let tables = || curves.iter().take(masks).flatten().flatten().flatten();
    if tables().next().is_none() {
        return Some(false);
    }
    if let Some(l) = tables().find(|l| l.v.len() != CURVE_N as usize) {
        fail(FailKind::Fatal, format!("local curve table has {} entries, expected {CURVE_N}", l.v.len()));
        return None;
    }
    let mut next = 0.0f32;
    for mask in 0..masks {
        let channels = curves.get(mask).and_then(Option::as_ref);
        aux.extend((0..3).map(|c| {
            if channels.is_none_or(|channels| channels[c].is_none()) {
                return -1.0;
            }
            next += 1.0;
            next - 1.0
        }));
    }
    aux.extend(tables().flat_map(|l| l.v.iter().copied()));
    Some(true)
}

fn haze_fields(p: &mut Block, aux: &mut Vec<f32>, fp: &FinishParams, haze: Option<&HazeMap>) {
    if let Some(map) = haze {
        let (w, h) = map.size();
        p.u("HAZE_W", w as u32);
        p.u("HAZE_H", h as u32);
        p.fs("HAZE_AIR", &map.air);
        let ([r, g, b], luminance) = haze::veil_target(map, fp.gain, fp.expo_knee);
        p.fs("HAZE_VEIL", &[r, g, b, luminance]);
        p.u("HAZE_COMP_OFF", aux.len() as u32);
        aux.extend_from_slice(&map.comp);
    }
}

/// Global Shadows relative to the frame (process V58, `hs_range::ShadowRange`), with its small plane appended to `aux`.
fn shadow_fields(p: &mut Block, aux: &mut Vec<f32>, fp: &FinishParams) {
    let Some(r) = fp.shadow_range() else { return };
    p.b("SH_RANGE", true);
    p.f("SH_KNEE", r.knee);
    p.f("SH_PEAK", r.peak);
    p.f("SH_TOP", r.top);
    p.u("SH_MEAN_W", r.mean.width as u32);
    p.u("SH_MEAN_H", r.mean.height as u32);
    p.u("SH_MEAN_OFF", aux.len() as u32);
    aux.extend_from_slice(&r.mean.data);
}

/// The LUT profile's fields of the `finish` parameter block (none without a table), its data at `lut_off` in `aux`.
fn lut_fields(p: &mut Block, fp: &FinishParams, lut_off: usize) {
    let Some((l, amount)) = fp.lut() else { return };
    p.b("LUT", true);
    p.u("LUT_OFF", lut_off as u32);
    p.u("LUT_N", l.size as u32);
    p.f("LUT_AMT", *amount);
    p.b("LUT_CLIP", fp.lut_clips());
    p.b("LUT_EXTEND", fp.lut_extends());
    let (k0, k1) = lightcraft_pipeline::color_table::hdr_knees(l.size, &l.domain_min, &l.domain_max);
    p.u("LUT_KNEE0", k0 as u32);
    p.u("LUT_KNEE", k1 as u32);
    p.fs("LUT_MIN", &l.domain_min);
    p.fs("LUT_MAX", &l.domain_max);
    if let Some(c) = fp.lut_clip_space() {
        p.fs("LUT_INTO", c.into.as_flattened());
        p.fs("LUT_BACK", c.back.as_flattened());
    } else if let Some(x) = fp.lut_extend_space() {
        p.u("LUT_TRC", x.transfer.code());
        p.fs("LUT_INTO", x.space.into.as_flattened());
        p.fs("LUT_BACK", x.space.back.as_flattened());
    } else if let Some(c) = fp.lut_continue_space() {
        p.b("LUT_CONTINUE", true);
        p.fs("LUT_INTO", c.space.into.as_flattened());
        p.fs("LUT_BACK", c.space.back.as_flattened());
    }
}

/// The `finish` kernel's parameter block and auxiliary table (tone LUT | chroma curve | sRGB LUT | curve LUTs |
/// mask terms | mask Point Color | mask HSL mixers | mask grade table | mask local-Curve slots and tables |
/// light operator tables | ProRAW tone tables | LUT profile | haze compensation | Shadows' small plane) for `fp` with
/// `masks`. The crystal
/// grain's tables go after `aux` in the kernel's buffer ([`crate::render`] copies them there).
///
/// A curve or local-Curve table whose length is not [`CURVE_N`] fails the render ([`FailKind::Fatal`]) and returns an
/// empty parameter block with a truncated aux table, which the caller discards (CPU fallback).
pub fn finish_block(
    fp: &FinishParams,
    masks: &MaskTables<'_>,
    present: &Present,
    depth: OutputDepth,
    grid_groups: u32,
    haze: Option<&HazeMap>,
) -> (Vec<u32>, Vec<f32>) {
    let MaskTables { terms: masks, ids: mask_ids, curves: local_curves } = *masks;
    let (tone, chroma): (&[f32], &[f32]) = match &fp.proraw {
        Some(map) => (map.lut(), &[1.0; lightcraft_pipeline::tone::CHROMA_N]),
        None => (fp.tone.lut(), fp.tone.chroma_lut()),
    };
    let mut aux = tone.to_vec();
    aux.extend_from_slice(chroma);
    let srgb_off = aux.len();
    aux.extend_from_slice(&srgb_lut()[..]);
    let curve_off = aux.len();
    let stage_off = curve_off + fp.curves.as_ref().map_or(0, |c| c.len() * CURVE_N as usize);
    // process V18's stage (red, green, blue, then the base table) or the earlier processes' curves
    // (and Whites alone after the base table, when Refine Saturation needs it)
    let tables = fp.curves.iter().flatten().chain(fp.curve_stage.iter().flat_map(|c| c.chan.iter().chain([&c.base]).chain(c.whites.iter())));
    for l in tables {
        if l.v.len() != CURVE_N as usize {
            // a wrong-length curve would shift every later aux offset (CURVE_OFF, MASK_OFF and
            // the mask terms that follow) and make the kernel read the wrong data. `fail()`
            // records the failure on this thread so the render falls back to the CPU; the
            // partial `(p, aux)` returned here is never bound to a pipeline.
            fail(FailKind::Fatal, format!("curve table has {} entries, expected {}", l.v.len(), CURVE_N));
            // `p` is only assembled below the curve loop, so an empty block is as good as any:
            // the caller (render.rs) gates on `failed()` right after this returns and bails to
            // the CPU fallback before indexing `p` or uploading `aux`.
            return (Vec::new(), aux);
        }
        aux.extend_from_slice(&l.v);
    }
    // process V22's mixer stage: its 9 chroma and 3 lightness keys, then its table
    let mstage_off = aux.len();
    if let Some(cs) = &fp.mixer_stage {
        append_measured_mixer(&mut aux, cs);
    }
    // process V22's Colour Grading: the Luminance curve, then per wheel its tint, damping and profile
    let mgrade_off = aux.len();
    let mgrade = fp.ops.measured_grading.as_ref();
    if let Some(g) = mgrade {
        append_grade(&mut aux, g);
    }
    let mask_off = aux.len();
    for m in masks {
        aux.extend_from_slice(m);
    }
    // the masks' own Point Color: one sample count per mask, then every mask's samples in mask order
    let mpc_off = aux.len();
    let mask_points: Vec<_> =
        mask_ids.iter().map(|id| fp.mask_points.iter().find(|(mask, _)| mask == id).map_or(&[][..], |(_, k)| k.as_slice())).collect();
    let Some((has_mpc, mask_mix_off)) = append_mask_colors(&mut aux, masks.len(), &mask_points, &fp.mask_mixers) else {
        return (Vec::new(), aux);
    };
    let Some(mask_grade_off) = mask_grade_table(&mut aux, fp, mask_ids.len()) else {
        return (Vec::new(), aux);
    };
    // the masks' local Curves: three slots per mask (red, green, blue), then the tables they name
    let lcurve_off = aux.len();
    let Some(has_lcurves) = local_curve_tables(&mut aux, masks.len(), local_curves) else {
        return (Vec::new(), aux);
    };
    let light_off = aux.len();
    let light = fp.light.as_ref().map_or(&[][..], |l| &l.ops[..]);
    let light = &light[..light.len().min(2)];
    for op in light {
        aux.extend_from_slice(&op.lut[..]);
    }
    let mut p = Block::new();
    proraw_fields(&mut p, &mut aux, fp);
    let lut_off = aux.len();
    if let Some((l, _)) = fp.lut() {
        aux.extend(l.data.iter().flatten());
    }
    haze_fields(&mut p, &mut aux, fp, haze);
    shadow_fields(&mut p, &mut aux, fp);
    // the crystal grain's tables follow `aux` on the GPU without being part of it: they stay
    // resident between renders ([`crate::Gpu::grain_tables`]) and the render copies them in
    let mut sat_off = [0u32; 2];
    if let Some(GrainModel::Crystal(g)) = &fp.grain {
        let mut off = aux.len();
        for (slot, sat) in sat_off.iter_mut().zip(&g.tile.sats) {
            *slot = off as u32;
            off += sat.len();
        }
    }

    p.u("LIGHT_OPS", light.len() as u32);
    p.u("LIGHT_OFF", light_off as u32);
    if let Some(i) = index("LIGHT_MODE") {
        let hue_preserving = fp.light.as_ref().is_some_and(|l| l.hue_preserving);
        for (k, op) in light.iter().enumerate() {
            if let Some(slot) = p.0.get_mut(i + k) {
                *slot = if hue_preserving { 3 } else { op.mode.code() };
            }
        }
    }
    p.fs("LIGHT_W", &light.iter().map(|op| op.weight).collect::<Vec<f32>>());
    p.f("PEAK", fp.peak);
    p.b("MONOTONE_CHROMA", fp.chroma_bound.is_some());
    if let Some(bound) = &fp.chroma_bound {
        p.fs("CHROMA_REF_M", bound.reference.as_flattened());
        p.fs("CHROMA_NEED", &bound.need);
    }
    p.u(
        "DEEP",
        match depth {
            OutputDepth::U8 => 0,
            OutputDepth::F32Linear | OutputDepth::F32Hdr => 1,
            OutputDepth::U16 => DEEP_U16,
        },
    );
    p.u("GRID_GROUPS", grid_groups);
    p.u("W", fp.w as u32);
    p.u("H", fp.h as u32);
    p.u("NMASK", masks.len() as u32);
    p.u("MASK_OFF", mask_off as u32);
    p.u("MASK_MIX_COUNT", fp.mask_mixers.len() as u32);
    p.u("MASK_MIX_OFF", mask_mix_off as u32);
    p.b("HAS_MPC", has_mpc);
    p.u("MPC_OFF", mpc_off as u32);
    p.u("SRGB_OFF", srgb_off as u32);
    p.u("CURVE_OFF", curve_off as u32);
    p.b("CURVES", fp.curves.is_some());
    p.u("LCURVE_OFF", lcurve_off as u32);
    p.b("LCURVES", has_lcurves);
    p.b("STAGE", fp.curve_stage.is_some());
    p.u("STAGE_OFF", stage_off as u32);
    p.f("STAGE_REFINE", fp.curve_stage.as_ref().map_or(1.0, |c| c.refine));
    p.b("MSTAGE", fp.mixer_stage.is_some());
    p.u("MSTAGE_OFF", mstage_off as u32);
    // 0: off, else 1 + the number of wheels with a tint
    p.u("MGRADE", mgrade.map_or(0, |g| 1 + g.wheels.len() as u32));
    p.u("MGRADE_OFF", mgrade_off as u32);
    p.u("MASK_GRADE_OFF", mask_grade_off);
    p.b("RGB_TONE", fp.rgb_tone);
    p.f("ROLLOFF", if fp.rolloff { ROLLOFF_KNEE } else { 0.0 });
    if let Some(v) = &fp.vibrance {
        p.f("VSTAGE", v.amount);
        p.f("VSTAGE_GAIN", v.gain);
        p.f("VSTAGE_FADE", v.fade);
        p.f("VSTAGE_DARKEN", v.darken);
    }
    p.b("HS_RANGE", fp.hs_range.is_some());
    p.f("HS_RANGE_LO", fp.hs_range.as_ref().map_or(0.0, |r| r.lo));
    p.f("HS_RANGE_HI", fp.hs_range.as_ref().map_or(0.0, |r| r.hi));
    p.b("STAGE_WHITES", fp.curve_stage.as_ref().is_some_and(|c| c.whites.is_some()));
    p.f("REFINE_SAT", fp.refine_sat);
    p.f("GAIN", fp.gain);
    p.f("EXPO_KNEE", fp.expo_knee);
    p.b("BLEND_MASK_COLOURS", fp.blend_mask_colours);
    p.b("KEEP_SAT", fp.keep_saturation);
    p.f("EV", fp.ev);
    p.f("AIR", fp.air);
    p.f("AIR_PRE", fp.air_pre);
    p.f("HL", fp.hl);
    p.f("SH", fp.sh);
    p.f("CLAR", fp.clar);
    p.f("TEX", fp.tex);
    p.f("DEHAZE", fp.dehaze);
    p.f("SHARPEN", fp.sharpen);
    p.f("SHARPEN_MASK", fp.sharpen_mask);
    p.f("SHARPEN_LIMIT", fp.sharpen_limit);
    p.f("SHARPEN_GAIN", fp.sharpen_gain);
    p.b("SHARPEN_V3", fp.pixel_sharpen);
    p.u("SHP_OFF", if present.texture { (fp.w * fp.h) as u32 } else { 0 });
    p.b("HAS_SHP", present.sharpen);
    p.b("HAS_CLAR", present.clarity);
    p.b("HAS_TEX", present.texture);
    p.b("HAS_DARK", present.dark);
    p.b("HAS_CHROMA", present.chroma);

    let ops = &fp.ops;
    p.b("OPS_IDENTITY", ops.is_identity());
    p.f("VIBRANCE", ops.vibrance);
    p.f("SATURATION", ops.saturation);
    p.b("MIXER", ops.mixer);
    p.fs("MIX_HUE", &ops.hue);
    p.fs("MIX_SAT", &ops.sat);
    p.fs("MIX_LUM", &ops.lum);
    p.u("NPC", ops.points.len().min(8) as u32);
    let pc: Vec<f32> = ops.points.iter().take(8).flat_map(|k| k.words()).collect();
    p.fs("PC", &pc);
    p.b("BW", ops.bw.is_some());
    p.fs("BW_MIX", &ops.bw.unwrap_or([0.0; 8]));
    if let Some((wheels, blending, balance)) = &ops.grading {
        p.b("GRADING", true);
        let w: Vec<f32> = wheels.iter().flat_map(|k| [k.a, k.b, k.lum]).collect();
        p.fs("WHEELS", &w);
        p.f("BLENDING", *blending);
        p.f("BALANCE", *balance);
    }
    p.f("SKIN", ops.skin);
    p.fs("BANDH", lightcraft_pipeline::colorops::band_hues());
    p.fs("VIG_VIEW", &fp.view);

    if let Some(v) = &fp.vig {
        p.b("VIG", true);
        p.f("VIG_AMOUNT", v.amount);
        p.f("VIG_START", v.start);
        p.f("VIG_WIDTH", v.width);
        p.f("VIG_ASPECT_MIX", v.aspect_mix);
        p.f("VIG_POWER", v.power);
        p.f("VIG_HL", v.highlights);
        p.b("VIG_KEEP", v.keep_headroom);
        p.fs("VIG_AFF", &fp.vig_aff);
        p.fs("VIG_SIZE", &fp.vig_size);
        p.u(
            "VIG_STYLE",
            match v.style {
                VignetteStyle::HighlightPriority => 1,
                // 2 is the flat paint (process V24 and later); before that Paint renders like Color
                VignetteStyle::PaintOverlay if v.paint_flat => 2,
                VignetteStyle::PaintOverlay => 0,
                VignetteStyle::ColorPriority => 0,
            },
        );
    }
    if let Some(m) = &fp.calib {
        p.b("CALIB", true);
        p.fs("CALIB_M", m.as_flattened());
    }
    p.f("SHADOW_TINT", fp.shadow_tint);
    p.fs("OUT_M", fp.to_out.as_flattened());
    p.fs("OUT_Y", &fp.out_luma);
    let (trc, gamma) = fp.out_trc.code();
    p.u("OUT_TRC", trc);
    p.f("OUT_GAMMA", gamma);
    lut_fields(&mut p, fp, lut_off);
    if let Some(pp) = fp.proof.as_ref().filter(|pp| pp.table.is_none()) {
        p.b("PROOF", true);
        p.fs("PROOF_M", pp.to_proof.as_flattened());
        p.fs("PROOF_Y", &pp.luma);
        p.fs("PROOF_OUT", pp.proof_to_out.as_flattened());
        p.b("PROOF_DEST_WARN", pp.dest_warning);
        p.b("PROOF_DISP_WARN", pp.display_warning);
    }
    if let Some(model) = &fp.grain {
        p.b("GRAIN", true);
        p.b("GRAIN_LOCAL", fp.grain_local);
        p.f("GRAIN_BASE", fp.grain_base);
        match model {
            GrainModel::Value(g) => {
                p.u("GRAIN_MODEL", 0);
                p.f("GRAIN_AMT", g.amt);
                p.f("GRAIN_SC", fp.px_per_long as f32 / g.cell);
                p.f("GRAIN_ROUGH", g.rough);
                p.u("GRAIN_SEED", g.seed);
            }
            GrainModel::Crystal(g) => {
                p.u("GRAIN_MODEL", 1);
                p.f("GRAIN_K", g.k);
                p.f("GRAIN_FOOT", g.foot);
                if let Some(i) = index("GRAIN_SAT") {
                    for (slot, off) in p.0.iter_mut().skip(i).zip(sat_off) {
                        *slot = off;
                    }
                }
            }
        }
        let long = fp.ow.max(fp.oh);
        let [a, b, c, d, e, f] = fp.out_to_norm.0;
        let (kx, ky) = (fp.ow / long, fp.oh / long);
        p.fs("GRAIN_AFF", &[(a * kx) as f32, (b * ky) as f32, (c * kx) as f32, (d * ky) as f32, (e * kx) as f32, (f * ky) as f32]);
    }
    (p.0, aux)
}
