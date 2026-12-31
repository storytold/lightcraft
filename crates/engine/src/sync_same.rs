//! Auto Sync carries the active photo's VALUE to every selected photo, as Lightroom Classic does
//! (test notes 2026-10-24 note 18, the user's rule "same value for all synced values"). Where white
//! balance is a mode rather than a number, the mode travels and each photo applies it to itself:
//! As Shot gives each photo its own camera white, Auto each photo's own white from its pixels, a
//! light preset its numbers.
//!
//! A typed or dragged Temp or Tint is set on each photo's own scale: a raw edited in Kelvin gets
//! the same Kelvin (an old relative-scale value converted first, never read as Kelvin, which turned
//! photos blue: test notes 2026-10-15), and only the slider that moved changes (a Temp move keeps
//! each photo's own tint). A photo on another scale than the active one (a JPEG next to a raw) has
//! no "same" number and moves by as much as the active photo instead.

use std::collections::HashMap;
use std::sync::Arc;

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{DevelopSettings, WbMode};
use lightcraft_pipeline::SourceInfo;

use crate::Session;

/// White balance on this source is edited in Kelvin (a raw with a measured camera scale), not on
/// the relative scale (6500 K / 0 = as shot).
fn kelvin(info: &SourceInfo) -> bool {
    info.raw && !info.relative_wb
}

/// The temperature and tint `mode` stands for on a source with `info` developed with `s` (As Shot and the light
/// presets; `None` for Auto and Custom, which need the pixels or the numbers).
fn wb_of_mode(info: &SourceInfo, s: &DevelopSettings, mode: WbMode) -> Option<(f64, f64)> {
    match mode {
        WbMode::AsShot => Some(info.as_shot(s)),
        m => m.preset().map(|(t, ti)| {
            // presets are Kelvin on raws with that scale, relative to daylight (6500 K = as shot) elsewhere
            if kelvin(info) { (t, ti) } else { (6500.0 * t / 5500.0, ti) }
        }),
    }
}

/// `synced.wb` for a photo (source `oinfo`, settings `own` before the sync) when the active
/// photo's white balance went from `old` to `new` (source `ainfo`). `auto`: the photo's own Auto
/// white balance, when `new` is Auto (`None`: it couldn't be worked out, and the photo keeps its
/// white balance).
pub(crate) fn synced_wb(
    ainfo: &SourceInfo,
    old: &DevelopSettings,
    new: &DevelopSettings,
    oinfo: &SourceInfo,
    own: &DevelopSettings,
    auto: Option<(f64, f64)>,
    synced: &mut DevelopSettings,
) {
    use lightcraft_pipeline::local::{effective_wb, normalize_wb};
    let mut d = own.clone();
    normalize_wb(&mut d, oinfo);
    // A light preset with numbers of its own (`develop.wb {mode, tint}` on a photo on the
    // relative scale, where the stored numbers are what renders): those numbers travel, as a
    // Custom white balance does (review of #3585)
    let overridden = new.wb.mode.preset().is_some()
        && wb_of_mode(ainfo, new, new.wb.mode).is_some_and(|(t, ti)| {
            let (at, ati) = effective_wb(ainfo, new);
            (at - t).abs() > 1e-6 || (ati - ti).abs() > 1e-6
        });
    let mode = if overridden { WbMode::Custom } else { new.wb.mode };
    let resolved = match mode {
        WbMode::Auto => auto,
        WbMode::Custom => None,
        m => wb_of_mode(oinfo, own, m),
    };
    match (mode, resolved) {
        (WbMode::Custom, _) => {
            let (ot, oti) = effective_wb(oinfo, own);
            let (at0, ati0) = effective_wb(ainfo, old);
            let (at, ati) = effective_wb(ainfo, new);
            let same_scale = kelvin(ainfo) == kelvin(oinfo);
            // only what moved: a Temp move leaves each photo's own tint
            let pick = |own: f64, was: f64, now: f64| {
                if (now - was).abs() < 1e-9 {
                    own
                } else if same_scale {
                    now
                } else {
                    own + (now - was)
                }
            };
            d.wb.temp = pick(ot, at0, at);
            d.wb.tint = pick(oti, ati0, ati);
            d.wb.mode = WbMode::Custom;
        }
        (m, Some((t, ti))) => {
            d.wb.temp = t;
            d.wb.tint = ti;
            d.wb.mode = m;
        }
        // Auto couldn't be worked out on this photo (its pixels didn't load): it keeps its own
        (_, None) => {
            synced.wb = own.wb;
            return;
        }
    }
    let (t, ti) = (d.wb.temp, d.wb.tint);
    lightcraft_develop::controls::set(&mut d, "wb.temp", t);
    lightcraft_develop::controls::set(&mut d, "wb.tint", ti);
    synced.wb = d.wb;
}

impl Session {
    /// Each other selected photo's own Auto white balance, worked out on its own pixels, when
    /// Auto Sync is about to carry the active photo's (`id`) switch to Auto (`new`) over. Empty
    /// otherwise. A photo whose pixels don't load is left out (it keeps its white balance) and noted in [`Session::auto_wb_kept`]. (A photo
    /// the sync converts differently has its Auto worked out again when the sync is committed:
    /// [`Session::refresh_auto_wb`].)
    pub(crate) fn own_auto_wb(&mut self, id: PhotoId, new: &DevelopSettings, label: &str) -> HashMap<PhotoId, (f64, f64)> {
        let mut own = HashMap::new();
        let Some(old) = self.develop_of(id) else { return own };
        if !self.auto_sync_applies(id, label) {
            return own;
        }
        let to_auto = new.wb.mode == WbMode::Auto && old.wb != new.wb;
        if !to_auto {
            return own;
        }
        // each photo is read as the sync leaves it (its conversion included), not as it is now
        let delta = Self::auto_sync_delta(&old, new);
        let after = |d: &DevelopSettings| delta.as_ref().map_or_else(|| d.clone(), |delta| lightcraft_develop::apply_partial(d, delta, 1.0));
        // the photos whose Auto is worked out: all of them
        let others: Vec<PhotoId> = self.selection.ids.iter().copied().filter(|x| *x != id).collect();
        // decoded in parallel, a core's worth at a time: a big selection never holds more
        // decoded thumbnails at once than that, whatever the cache keeps
        let batch = rayon::current_num_threads().clamp(1, 16);
        for chunk in others.chunks(batch) {
            // on the positive when that photo converts a negative, with its own settings and the
            // conversion fields the sync changes, and decoded as the sync leaves it (its camera profile too)
            let asked: Vec<(PhotoId, Arc<DevelopSettings>)> =
                chunk.iter().map(|&x| (x, Arc::new(after(&self.develop_of(x).unwrap_or_default())))).collect();
            let with: Vec<(PhotoId, Option<Arc<DevelopSettings>>)> = asked.iter().map(|(x, d)| (*x, Some(d.clone()))).collect();
            for ((x, d), (_, src)) in asked.iter().zip(self.sources_with(&with, crate::media::SourceLevel::Thumb)) {
                match src {
                    // with the facts its own decoder gave
                    Ok((src, info)) => {
                        own.insert(*x, lightcraft_pipeline::auto::auto_wb(&lightcraft_pipeline::negative::positive(&src, d), &info, d));
                    }
                    Err(e) => {
                        log::warn!("Auto Sync: Auto white balance on photo {}: {e}", x.0);
                        self.auto_wb_kept.push(*x);
                    }
                }
            }
        }
        own
    }
}
