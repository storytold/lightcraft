//! Color Grading wheel commands: copy one wheel's hue, saturation and luminance, paste them onto
//! another, and reset one wheel or all four.

use lightcraft_develop::{ColorGrading, Wheel};
use serde_json::{Value, json};

use super::develop::edit_if_changed;
use super::{CommandSpec, bad, cmd, has_active, str_param};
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

/// A drag open on the active photo would turn a paste or reset into one of its previews, with no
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
    edit_if_changed(s, C, &format!("Paste {title} Wheel"), false, false, |d| {
        *wheel_mut(&mut d.grading, name).ok_or_else(|| unknown(C, name))?.0 = copied;
        Ok(())
    })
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
    edit_if_changed(s, C, &format!("Reset {title} Wheel"), false, false, |d| {
        *wheel_mut(&mut d.grading, name).ok_or_else(|| unknown(C, name))?.0 = Wheel::default();
        Ok(())
    })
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
