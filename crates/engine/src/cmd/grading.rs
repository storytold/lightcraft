//! Color Grading wheel commands for copying, pasting, resetting, and choosing colors.

use lightcraft_color::perceptual::{lch_to_lab, oklab_to_2020, rgb_to_hsv};
use lightcraft_color::{REC2020, SRGB, transfer::linear_to_srgb};
use lightcraft_develop::{ColorGrading, Wheel};
use lightcraft_pipeline::finish::gamut_map_to;
use serde_json::{Value, json};

use super::develop::edit_if_changed;
use super::{CommandSpec, bad, cmd, f64_req, has_active, str_param};
use crate::hue_rule::{HueRule, LinkedWheel};
use crate::{Result, Session};

/// The wheel `name` of `g`, with its name for the history.
fn wheel_mut<'a>(g: &'a mut ColorGrading, name: &str) -> Option<(&'a mut Wheel, &'static str)> {
    match name {
        "shadows" => Some((&mut g.shadows, "Shadows")),
        "midtones" => Some((&mut g.midtones, "Midtones")),
        "highlights" => Some((&mut g.highlights, "Highlights")),
        "global" => Some((&mut g.global, "Global")),
        _ => None,
    }
}

fn unknown(c: &str, name: &str) -> crate::EngineError {
    bad(c, format!("unknown wheel `{name}` (shadows, midtones, highlights or global)"))
}

/// The required `wheel` of a command: its id and its name for the history.
fn wheel_param<'a>(p: &'a Value, c: &str) -> Result<(&'a str, &'static str)> {
    let name = str_param(p, "wheel").ok_or_else(|| bad(c, "missing `wheel`"))?;
    let title = wheel_mut(&mut ColorGrading::default(), name).map(|(_, title)| title).ok_or_else(|| unknown(c, name))?;
    Ok((name, title))
}

fn copy_wheel(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "grading.copyWheel";
    let (name, _) = wheel_param(p, C)?;
    let id = s.active().ok_or_else(|| bad(C, "no active photo"))?;
    let mut grading = s.develop_of(id).unwrap_or_default().grading;
    let wheel = *wheel_mut(&mut grading, name).ok_or_else(|| unknown(C, name))?.0;
    s.grading_clipboard = Some(wheel);
    Ok(json!({"hue": wheel.hue, "sat": wheel.sat, "lum": wheel.lum}))
}

/// A drag open on the active photo would turn a wheel edit into one of its previews, with no
/// undo step of its own and lost if the drag is cancelled, and a copy would take its uncommitted
/// preview. A drag still open on another photo doesn't matter: an edit to the active photo then
/// commits as its own step.
fn can_edit_wheel(s: &Session) -> std::result::Result<(), String> {
    has_active(s)?;
    if s.interaction.as_ref().is_some_and(|i| Some(i.photo) == s.active()) {
        return Err("finish the current develop interaction first".into());
    }
    Ok(())
}

const NOTHING_COPIED: &str = "nothing copied (grading.copyWheel)";

fn can_paste_wheel(s: &Session) -> std::result::Result<(), String> {
    can_edit_wheel(s)?;
    s.grading_clipboard.map(|_| ()).ok_or_else(|| NOTHING_COPIED.into())
}

fn paste_wheel(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "grading.pasteWheel";
    let (name, title) = wheel_param(p, C)?;
    let copied = s.grading_clipboard.ok_or_else(|| bad(C, NOTHING_COPIED))?;
    edit_wheel(s, C, &format!("Paste {title} Wheel"), name, |wheel| *wheel = copied)
}

/// Set the color of the active photo's wheel `name` in one step. The wheels linked to it turn with it ([`HueRule`]).
fn edit_wheel(s: &mut Session, command: &str, label: &str, name: &str, f: impl FnOnce(&mut Wheel)) -> Result<Value> {
    let rule = s.active().and_then(|id| s.hue_rule(id));
    edit_if_changed(s, command, label, false, false, |d| {
        let before = d.grading;
        f(wheel_mut(&mut d.grading, name).ok_or_else(|| unknown(command, name))?.0);
        if let Some(rule) = rule {
            rule.follow(&before, &mut d.grading, |_| true);
        }
        Ok(())
    })
}

/// Returns the hue and saturation the wheel then has: a linked wheel left without color keeps its hue.
fn apply_wheel_color(s: &mut Session, command: &str, (name, title): (&str, &str), hue: f64, sat: f64) -> Result<Value> {
    edit_wheel(s, command, &format!("{title} Grading Color"), name, |wheel| (wheel.hue, wheel.sat) = (hue, sat))?;
    let mut now = s.active().and_then(|id| s.develop_of(id)).unwrap_or_default().grading;
    let wheel = wheel_mut(&mut now, name).ok_or_else(|| unknown(command, name))?.0;
    Ok(json!({"hue": wheel.hue, "sat": wheel.sat}))
}

fn set_wheel_color(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "grading.setWheelColor";
    let wheel = wheel_param(p, C)?;
    let hue = f64_req(p, "hue", C)?.clamp(0.0, 360.0);
    let sat = f64_req(p, "sat", C)?.clamp(0.0, 100.0);
    apply_wheel_color(s, C, wheel, hue, sat)
}

fn pick_wheel_color(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "grading.pickWheelColor";
    let wheel = wheel_param(p, C)?;
    let (x, y) = (f64_req(p, "x", C)?, f64_req(p, "y", C)?);
    // Older callers can still pass the eye flags. Every wheel is neutral for a sample.
    if let Some(value) = p.get("hidden").filter(|value| !value.is_null()) {
        serde_json::from_value::<[bool; 4]>(value.clone()).map_err(|_| bad(C, "`hidden` must contain four booleans"))?;
    }
    let sample = super::color::grading_sample(s, C, x, y)?;
    // An OkLCh chroma of 0.30 is a vivid sRGB colour and maps to full wheel saturation.
    let sat = (sample[1] / 0.30 * 100.0).round().min(100.0);
    let hue = if sat == 0.0 {
        0.0
    } else {
        // Hue uses the same sRGB convention as the wheel and its swatch. Leave room for highlights above SDR white.
        let working = oklab_to_2020(lch_to_lab(sample)).map(f64::from);
        let linear = REC2020.to_space(&SRGB).apply(working).map(|v| v as f32);
        let peak = linear.into_iter().fold(1.0, f32::max);
        let (rgb, _) = gamut_map_to(linear, SRGB.luma().map(|v| v as f32), peak);
        rgb_to_hsv(rgb.map(|v| linear_to_srgb((v / peak).clamp(0.0, 1.0))))[0].round().rem_euclid(360.0)
    };
    apply_wheel_color(s, C, wheel, f64::from(hue), f64::from(sat))
}

fn reset_wheel(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "grading.resetWheel";
    if !p.is_object() {
        return Err(bad(C, "params must be an object"));
    }
    let all = match p.get("wheel") {
        None | Some(Value::Null) => true,
        Some(v) => v.as_str() == Some("all"),
    };
    if all {
        return edit_if_changed(s, C, "Reset All Wheels", false, false, |d| {
            let g = &mut d.grading;
            (g.shadows, g.midtones, g.highlights, g.global) = Default::default();
            Ok(())
        });
    }
    let (name, title) = wheel_param(p, C)?;
    edit_wheel(s, C, &format!("Reset {title} Wheel"), name, |wheel| *wheel = Wheel::default())
}

/// The rule of the active photo and the hues it links.
fn hue_rule(s: &mut Session, _: &Value) -> Result<Value> {
    let id = s.active().ok_or_else(|| bad("grading.hueRule", "no active photo"))?;
    let g = s.develop_of(id).unwrap_or_default().grading;
    let rule = s.hue_rule(id).map_or("off", HueRule::id);
    Ok(json!({"rule": rule, "shadows": g.shadows.hue, "midtones": g.midtones.hue, "highlights": g.highlights.hue}))
}

fn set_hue_rule(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "grading.setHueRule";
    let id = s.active().ok_or_else(|| bad(C, "no active photo"))?;
    let name = str_param(p, "rule").ok_or_else(|| bad(C, "missing `rule`"))?;
    let kept = match p.get("wheel") {
        None | Some(Value::Null) => None,
        Some(_) => match wheel_param(p, C)?.0 {
            "shadows" => Some(LinkedWheel::Shadows),
            "midtones" => Some(LinkedWheel::Midtones),
            "highlights" => Some(LinkedWheel::Highlights),
            _ => return Err(bad(C, "the Global wheel is not linked (shadows, midtones or highlights)")),
        },
    };
    if name == "off" {
        s.hue_rules.remove(&id);
    } else {
        let Some(&(rule, _)) = HueRule::ALL.iter().find(|(_, rule)| *rule == name) else {
            return Err(bad(C, format!("unknown rule `{name}` (off, same, analogous, complementary, splitComplementary or triad)")));
        };
        // (before the edit: when its save fails the hues have still moved)
        s.hue_rules.insert(id, rule);
        edit_if_changed(s, C, "Link Hues", false, false, |d| {
            let kept = kept.unwrap_or_else(|| LinkedWheel::strongest(&d.grading));
            rule.turn(&mut d.grading, kept);
            Ok(())
        })?;
    }
    hue_rule(s, p)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "grading.copyWheel",
            "Copy Color Wheel",
            [],
            None,
            "{wheel: shadows|midtones|highlights|global} — copy that Color Grading wheel of the active photo → {hue, sat, lum}",
            can_edit_wheel,
            copy_wheel
        ),
        cmd!(
            "grading.pasteWheel",
            "Paste Color Wheel",
            [],
            None,
            "{wheel: shadows|midtones|highlights|global} — the copied wheel's hue, saturation and luminance (grading.copyWheel) onto that wheel",
            can_paste_wheel,
            paste_wheel
        ),
        cmd!(
            "grading.setWheelColor",
            "Set Grading Wheel Color",
            [],
            None,
            "{wheel: shadows|midtones|highlights|global, hue: degrees 0..360, sat: 0..100} — set hue and saturation → {hue, sat}",
            can_edit_wheel,
            set_wheel_color
        ),
        cmd!(
            "grading.pickWheelColor",
            "Pick Grading Wheel Color",
            [],
            None,
            "{wheel: shadows|midtones|highlights|global, x, y: normalized corrected photo coordinates, hidden?: [shadows, midtones, highlights, global] booleans or null} — sample the photo in color at (x, y) with all grading wheels neutral, including any marked in hidden. Set the named wheel’s hue and chroma-based saturation in one undo step when they change and return {hue, sat}",
            can_edit_wheel,
            pick_wheel_color
        ),
        cmd!(
            read "grading.hueRule",
            "Linked Wheel Hues",
            [],
            None,
            "→ {rule: off|same|analogous|complementary|splitComplementary|triad, shadows, midtones, highlights: hues in degrees} — the rule that links the hues of the active photo's Color Grading wheels (grading.setHueRule); off when an edit has moved them off it",
            has_active,
            hue_rule
        ),
        cmd!(
            "grading.setHueRule",
            "Link Wheel Hues",
            [],
            None,
            "{rule: off|same|analogous|complementary|splitComplementary|triad, wheel?: shadows|midtones|highlights} — turn the other wheels to the rule's hues, `wheel` keeping its own (default: the most saturated), and from then on turn them whenever one wheel's hue changes; saturation and luminance stay each wheel's own and Global is not linked. off leaves the hues as they are. An edit that changes the hue of more than one of the three is taken as given. The rule is kept until the library closes → what grading.hueRule returns",
            can_edit_wheel,
            set_hue_rule
        ),
        cmd!(
            "grading.resetWheel",
            "Reset Color Wheel",
            [],
            None,
            "{wheel?: shadows|midtones|highlights|global|all (default all)} — hue, saturation and luminance back to 0; Blending and Balance stay",
            can_edit_wheel,
            reset_wheel
        ),
    ]
}
