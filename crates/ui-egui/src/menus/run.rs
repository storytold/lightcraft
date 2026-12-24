use std::sync::atomic::AtomicBool;

use super::files::{edit_in, open_log_folder, open_original_in, show_in_finder, show_in_folders};
use super::ui_commands::{UI_COMMANDS, language_from_command};
use super::{BeforeAfter, Dialog, LightcraftApp, PickRequest, Picked, RightPanel, Value, ViewMode, Zoom, json, thumb_size_view};

/// A picker tool armed from the Edit panel that outlives panel switches (it ends with a pick on the
/// photo, the White Balance Selector only while Close after a pick is on): closing or switching a panel
/// must not end it.
fn picker_alive(tool: &str) -> bool {
    matches!(tool, "wbPicker" | "mixerPicker")
}

/// Whether the workspace is locked: its panels cannot be closed.
fn workspace_locked(app: &LightcraftApp) -> bool {
    app.ui.docking.as_ref().is_some_and(|workspace| workspace.locked)
}

/// What a command that would close a panel answers in a locked workspace.
fn locked_close_error() -> String {
    crate::i18n::tr("Unlock the workspace to close panels").into()
}

fn panel(app: &mut LightcraftApp, ctx: &egui::Context, p: RightPanel, name: &str) -> Result<Value, String> {
    // toggled off: back to exactly what the right column showed before (in the same frame: no flash, no jump),
    // closed when it was closed (note 21)
    let exposed = crate::docking::exposed(app, crate::docking::Panel::Tools);
    if app.ui.refuses_panel_toggle(p, exposed) {
        return Err(locked_close_error());
    }
    let tool_before = app.ui.tool.clone();
    let on = app.ui.toggle_panel(p, exposed);
    // toggled off: the panel put back brings its own tool back (Masking's Brush, Remove's Heal or Clone)
    let tool_restored = !on && app.ui.tool != tool_before;
    if !on {
        app.toast(ctx, crate::i18n::tr_format!("{name} Off", name = crate::i18n::tr(name)));
    } else {
        app.toast(ctx, crate::i18n::tr_format!("{name} On", name = crate::i18n::tr(name)));
        if p.is_edit_tool() && !matches!(app.ui.view, ViewMode::Detail) {
            app.ui.view = ViewMode::Detail;
        }
    }
    if !tool_restored && p != RightPanel::Masking && !picker_alive(&app.ui.tool) {
        app.ui.tool.clear();
    }
    app.ui.note_right();
    app.end_drag();
    Ok(Value::Null)
}

/// What a command that needs a file (or folder) dialog says on a host that has none, such as the
/// browser build (#3655), instead of doing nothing; a dialog that was cancelled stays quiet.
const NO_FILE_DIALOG: &str = "no file dialog on this platform; supply path";

/// Ask for a folder for command `id` (its answer arrives as `key`): the folder chosen now, `None`
/// when the dialog answers later or was cancelled, and an error naming `key` on a host with no
/// folder dialog.
fn ask_folder(app: &mut LightcraftApp, id: &str, p: &Value, key: &'static str, title: &str) -> Result<Option<String>, String> {
    // a folder dialog that opened and was cancelled answers an empty list: quiet, even after the background one failed
    match crate::pick::ask(app, id, p, key, PickRequest::folder(crate::i18n::tr(title)), |s| {
        s.pick_folder.as_mut().map(|f| f().into_iter().collect())
    }) {
        Picked::Now(v) => Ok(v.into_iter().next()),
        Picked::Failed(e) => Err(format!("the folder dialog couldn't open: {e}")),
        Picked::Unavailable => Err(format!("no folder dialog on this platform; supply {key}")),
        Picked::Later => Ok(None),
    }
}

/// `view.colorMixer`: the Color Mixer's tab, Adjust mode, HSL group and Color-mode band, each
/// optional; the Edit panel opens on it. Returns the layout now shown.
fn color_mixer_layout(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    use crate::panels::edit::{MIXER_ADJUST, MIXER_GROUPS, MIXER_TABS};
    let choose = |key: &str, items: &[(&str, &str)]| -> Result<Option<String>, String> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(v)) if items.iter().any(|(_, k)| k == v) => Ok(Some(v.clone())),
            Some(other) => {
                let keys: Vec<&str> = items.iter().map(|(_, k)| *k).collect();
                Err(format!("view.colorMixer: `{key}` must be one of {}, not {other}", keys.join(", ")))
            }
        }
    };
    let bands: Vec<(&str, &str)> = lightcraft_develop::MIXER_BANDS.iter().map(|b| (*b, *b)).collect();
    let (tab, adjust, group, band) =
        (choose("tab", &MIXER_TABS)?, choose("adjust", &MIXER_ADJUST)?, choose("group", &MIXER_GROUPS)?, choose("band", &bands)?);
    if let Some(v) = tab {
        app.ui.mixer_tab = v;
    }
    if let Some(v) = adjust {
        app.ui.mixer_adjust = v;
    }
    if let Some(v) = group {
        app.ui.mixer_group = v;
    }
    if let Some(v) = band {
        app.ui.mixer_mode = v;
    }
    // coming from another panel puts its tool down (Masking's colour picker would keep taking the photo's clicks),
    // as the panel switch does; the White Balance picker, the Channel Mixer's eyedropper and the mixer's own tools stay
    let mixer_tool = matches!(app.ui.tool.as_str(), "pointColor" | "tat:hue" | "tat:sat" | "tat:lum");
    if app.ui.right != RightPanel::Edit && !picker_alive(&app.ui.tool) && !mixer_tool {
        app.ui.tool.clear();
    }
    crate::panels::edit::drop_hidden_mixer_tool(app);
    // (a drag in Remove or Masking is finished first, so later edits aren't previews of it)
    app.end_drag();
    app.ui.right = RightPanel::Edit;
    app.ui.view = ViewMode::Detail;
    // (full-screen preview and a slideshow show only the photo: the mixer would not appear)
    if app.ui.slideshow.is_some() {
        crate::panels::slideshow::end(app);
    }
    app.ui.fullscreen = false;
    if !app.ui.section_open("color") {
        app.ui.toggle_section("color");
    }
    // (Solo Mode closes the Light section that holds the Curve: its targeted adjustment would go on adjusting a
    // curve no longer shown)
    if app.ui.single_panel && app.ui.tool == "tat:curve" {
        app.ui.tool.clear();
    }
    if !app.ui.flyout_open("mixer") {
        app.ui.toggle_flyout("mixer");
    }
    // (a B&W photo shows its B&W mix, never the Point Color tab; the choice is kept for colour photos)
    let bw = app.session.active().and_then(|id| app.session.develop_of(id)).is_some_and(|d| crate::is_bw(&d));
    let tab = if bw { "mixer" } else { app.ui.mixer_tab.as_str() };
    // (the band the panel shows: a value from before the bands, such as "hue", shows the first)
    let band = lightcraft_develop::MIXER_BANDS.iter().copied().find(|b| *b == app.ui.mixer_mode).unwrap_or("red");
    Ok(json!({"tab": tab, "adjust": app.ui.mixer_adjust, "group": app.ui.mixer_group, "band": band}))
}

/// With the Remove panel open, choose the Remove brush unless one already is, so painting works
/// straight away; another tool still on (the White Balance eyedropper) gives way. Mode ▸ None is
/// for choosing in the panel itself.
fn remove_brush(app: &mut LightcraftApp) {
    if app.ui.right == RightPanel::Remove && crate::panels::detail::spot_brush(&app.ui.tool).is_none() {
        app.ui.tool = "remove".into();
    }
}

/// `[` / `]` (size ×`k`) and ⇧`[` / ⇧`]` (feather +`df`) for the brush in use: the Remove tool's
/// (and its selected spot's) or the Masking brush's.
pub(crate) fn adjust_brush(app: &mut LightcraftApp, k: f32, df: f32) -> Value {
    let v = resize_brush(app, k, df);
    if app.ui.right == RightPanel::Remove && app.session.active_spot.is_some() {
        let mut p = json!({});
        if k != 1.0 {
            p["size"] = json!(app.ui.remove_size);
        }
        if df != 0.0 {
            p["feather"] = json!(app.ui.remove_feather);
        }
        let _ = app.run("spot.update", p);
    }
    v
}

/// The brush in use alone, size ×`k` and feather +`df`, for the next stroke: no spot changes.
pub(crate) fn resize_brush(app: &mut LightcraftApp, k: f32, df: f32) -> Value {
    if app.ui.right == RightPanel::Remove {
        app.ui.remove_size = (app.ui.remove_size * k).clamp(0.001, 0.25);
        app.ui.remove_feather = (app.ui.remove_feather + df).clamp(0.0, 100.0);
        json!({"size": app.ui.remove_size, "feather": app.ui.remove_feather})
    } else {
        app.ui.brush_size = (app.ui.brush_size * k).clamp(crate::state::BRUSH_SIZE.0, crate::state::BRUSH_SIZE.1);
        app.ui.brush_feather = (app.ui.brush_feather + df).clamp(0.0, 100.0);
        json!({"size": app.ui.brush_size, "feather": app.ui.brush_feather})
    }
}

/// The `parent` folder id of a `dialog.new*` command (none: the top level).
fn parent_param(p: &Value) -> Option<u64> {
    p.get("parent").and_then(Value::as_u64)
}

/// `file.addPhotos` / `file.addFolder` / `file.addFromDevice` `{album?}`: the review of the scan
/// just started opens with that album chosen (an album's context menu ▸ Import ▸ …). An error
/// means another scan is running.
fn import_into_album(app: &mut LightcraftApp, p: &Value, r: Result<Value, String>) -> Result<Value, String> {
    if r.is_ok()
        && let Some(t) = &mut app.scan
    {
        t.album = p.get("album").and_then(Value::as_u64);
    }
    r
}

/// An sRGB colour from `"#rrggbb"` or `[r, g, b]` (0..255).
pub fn parse_rgb(v: &Value) -> Option<[u8; 3]> {
    if let Some(s) = v.as_str() {
        let h = s.strip_prefix('#').unwrap_or(s);
        if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let c = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
        return Some([c(0)?, c(2)?, c(4)?]);
    }
    let a = v.as_array()?;
    let c = |i: usize| a.get(i)?.as_f64().map(|x| x.clamp(0.0, 255.0).round() as u8);
    Some([c(0)?, c(1)?, c(2)?])
}

/// The left-sidebar section a `view.sidebar*` command names (`section`), which this build must have.
fn sidebar_section_param(command: &str, p: &Value) -> Result<crate::sidebar::SidebarSection, String> {
    use crate::sidebar::SidebarSection;
    let Some(name) = p.get("section").and_then(Value::as_str) else {
        return Err(format!("{command}: `section` is needed ({})", SidebarSection::ids()));
    };
    let section = SidebarSection::from_id(name).ok_or_else(|| format!("{command}: unknown section `{name}` ({})", SidebarSection::ids()))?;
    if !section.available() {
        return Err(format!("{command}: there is no `{name}` section here"));
    }
    Ok(section)
}

/// An optional true / false parameter: absent or null is `None`, anything else is refused.
fn bool_param(command: &str, p: &Value, key: &str) -> Result<Option<bool>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(other) => Err(format!("{command}: `{key}` must be true or false, not {other}")),
    }
}

fn histogram_command(app: &mut LightcraftApp, command: &str, p: &Value) -> Result<Value, String> {
    use crate::state::HistogramMode;
    let mode = match p.get("mode").filter(|v| !v.is_null()) {
        Some(value) => Some(serde_json::from_value::<HistogramMode>(value.clone()).map_err(|_| format!("{command}: mode must be rgb or lab"))?),
        None => None,
    };
    let mut channels = app.ui.lab_channels;
    let mut setting = command == "view.setHistogram" || mode.is_some();
    for (field, key) in channels.iter_mut().zip(["l", "a", "b"]) {
        if let Some(on) = bool_param(command, p, key)? {
            *field = on;
            setting = true;
        }
    }
    if !channels.contains(&true) {
        return Err(format!("{command}: keep at least one Lab channel visible"));
    }
    let visibility = bool_param(command, p, "show")?;
    let toggle = !setting && visibility.is_none();
    let show = visibility.unwrap_or(if toggle { !app.ui.histogram } else { app.ui.histogram });
    let mode = mode.unwrap_or(app.ui.histogram_mode);
    crate::panels::histogram::prepare_change(app, show, mode)?;
    app.ui.histogram = show;
    app.ui.histogram_mode = mode;
    app.ui.lab_channels = channels;
    if toggle {
        return Ok(Value::Null);
    }
    Ok(json!({"show":show,"mode":mode,"l":channels[0],"a":channels[1],"b":channels[2]}))
}

/// `selectArea: true` requires a visible scope or one this command will show.
fn scope_selectable(app: &LightcraftApp, command: &str, p: &Value, scope: crate::state::Scope, show: bool) -> Result<(), String> {
    if p.get("selectArea") != Some(&Value::Bool(true)) {
        return Ok(());
    }
    if app.ui.fullscreen {
        return Err(format!("{command}: `selectArea` is not available in full screen"));
    }
    let edit = app.ui.right == crate::state::RightPanel::Edit && crate::docking::drawn_exposed(app, crate::docking::Panel::Tools);
    // a dock panel that draws after this command: turning a scope on opens its panel in front
    let exposed = crate::panels::scopes::docked_exposed(app);
    let in_dock = crate::state::Scope::ALL.iter().any(|&s| {
        crate::panels::scopes::placed(app, s)
            && if s == scope { show && (exposed.contains(&s) || !app.ui.docked_scope_shown(s)) } else { exposed.contains(&s) }
    });
    let in_strip = edit
        && crate::state::Scope::ALL.iter().any(|&s| !crate::panels::scopes::placed(app, s) && if s == scope { show } else { app.ui.scopes.is_on(s) });
    if !in_dock && !in_strip {
        // a scope that is on (or stays on) in a dock panel that sits behind another tab, so it has nowhere to show the controls
        if crate::state::Scope::ALL.iter().any(|&s| (s != scope || show) && app.ui.docked_scope_shown(s)) {
            return Err(format!(
                "{command}: the scope's panel is not showing, so `selectArea` has nowhere to go; bring it to the front with `view.scopeFront` first"
            ));
        }
        if !edit {
            return Err(format!("{command}: `selectArea` needs the Edit panel open"));
        }
        return Err(format!("{command}: `selectArea` needs a scope that is on"));
    }
    Ok(())
}

/// Refuse to turn off a scope whose dock panel a locked workspace keeps.
fn scope_closable(app: &LightcraftApp, scope: crate::state::Scope, show: bool) -> Result<(), String> {
    if !show && workspace_locked(app) && app.ui.docked_scope_shown(scope) {
        return Err(locked_close_error());
    }
    Ok(())
}

/// Validate the whole change before replacing the current region or switching a scope on.
fn scope_region_param(app: &LightcraftApp, command: &str, p: &Value) -> Result<Option<crate::state::ScopeRegion>, String> {
    let selecting = bool_param(command, p, "selectArea")?;
    if p.get("area").is_none() && selecting.is_none() {
        return Ok(None);
    }
    let photo = app.session.active();
    let mut region = app.ui.scope_region.for_session(&app.session);
    region.library = app.session.library_generation();
    region.photo = photo;
    if let Some(value) = p.get("area") {
        region.area = lightcraft_engine::scope::ScopeArea::parse(value).map_err(|why| format!("{command}: {why}"))?;
        // an area given now is of the frame as it is now
        if let Some(settings) = photo.and_then(|id| app.session.develop_of(id)) {
            region.frame = crate::state::ScopeRegion::frame_key(&settings);
        }
    }
    if let Some(select) = selecting {
        region.selecting = select;
    }
    if photo.is_none() && (region.area.is_some() || region.selecting) {
        return Err(format!("{command}: select a photo first"));
    }
    Ok(Some(region))
}

/// An optional `space` parameter, the colour space the scopes measure in: absent or null is `None`, one of
/// `srgb`, `displayP3`, `adobeRgb` or `rec2020` is that space, anything else is refused.
fn scope_space_param(command: &str, p: &Value) -> Result<Option<lightcraft_engine::pipeline::OutputSpace>, String> {
    match p.get("space") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .and_then(lightcraft_engine::pipeline::OutputSpace::parse)
            .filter(|s| crate::state::SCOPE_SPACES.contains(s))
            .map(Some)
            .ok_or_else(|| format!("{command}: `space` must be srgb, displayP3, adobeRgb or rec2020")),
    }
}

/// `view.vectorscope {show?, skinTones?, rings?, targets?, zoom?: 1 | 2 | 4, color?, extents?, brightness?: low | normal | high,
/// orientation?: "standard" | "redRight", space?: "srgb" | "displayP3" | "adobeRgb" | "rec2020",
/// area?: [left, top, right, bottom] | null, selectArea?: bool}`:
/// turns the vectorscope on or off under the histogram (on, it comes to the front) and sets how it draws. With no
/// params it toggles; a setting alone leaves it on or off as it is. A bad value changes nothing. `space` is the
/// colour space the scopes measure in (the waveform and the pixel readout too: one setting shared by all). `area`
/// (fractions 0 to 1 of the cropped photo, increasing; null for the whole photo) limits both scopes to a rectangle
/// of the active photo, and `selectArea` opens or closes the controls that edit it. The result says `show` (on),
/// `front` (in front), `space`, `area` (null for the whole photo) and `selectArea`.
fn vectorscope_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    const COMMAND: &str = "view.vectorscope";
    let mut set = app.ui.vectorscope;
    let mut changed = false;
    if let Some(orientation) = p.get("orientation").filter(|v| !v.is_null()) {
        set.orientation =
            serde_json::from_value(orientation.clone()).map_err(|_| format!("{COMMAND}: `orientation` must be standard or redRight"))?;
        changed = true;
    }
    for (key, field) in [
        ("skinTones", &mut set.skin_tones),
        ("rings", &mut set.rings),
        ("targets", &mut set.targets),
        ("color", &mut set.color),
        ("extents", &mut set.extents),
    ] {
        if let Some(on) = bool_param(COMMAND, p, key)? {
            *field = on;
            changed = true;
        }
    }
    if let Some(z) = p.get("zoom").filter(|v| !v.is_null()) {
        set.zoom = z
            .as_u64()
            .and_then(|z| u8::try_from(z).ok())
            .filter(|z| crate::state::VectorscopeSettings::ZOOMS.contains(z))
            .ok_or_else(|| format!("{COMMAND}: `zoom` must be 1, 2 or 4"))?;
        changed = true;
    }
    if let Some(b) = p.get("brightness").filter(|v| !v.is_null()) {
        set.brightness = serde_json::from_value(b.clone()).map_err(|_| format!("{COMMAND}: `brightness` must be low, normal or high"))?;
        changed = true;
    }
    let space = scope_space_param(COMMAND, p)?;
    let region = scope_region_param(app, COMMAND, p)?;
    changed |= space.is_some() || region.is_some();
    let show = scope_shown_after(app, COMMAND, p, crate::state::Scope::Vectorscope, changed)?;
    scope_closable(app, crate::state::Scope::Vectorscope, show)?;
    scope_selectable(app, COMMAND, p, crate::state::Scope::Vectorscope, show)?;
    scope_set(app, crate::state::Scope::Vectorscope, show)?;
    app.ui.scope_region = region.unwrap_or(app.ui.scope_region);
    app.ui.vectorscope = set;
    app.ui.scope_space = space.unwrap_or(app.ui.scope_space);
    Ok(scope_result(app, crate::state::Scope::Vectorscope, set))
}

/// `view.waveform {show?, channels?: "luma" | "rgb" | "red" | "green" | "blue", color?, graticule?, clipping?, gain?: 0.25 | 0.5 | 1 | 2 | 4, space?: "srgb" | "displayP3" | "adobeRgb" | "rec2020", area?: [left, top, right, bottom] | null, selectArea?: bool}`: shows or hides the waveform
/// under the histogram and sets how it draws, as `view.vectorscope` does: with no params it toggles, a setting alone
/// leaves it on or off as it is, and a bad value changes nothing. `space` is the one colour space all the scopes
/// measure in, and `area` and `selectArea` are the one rectangle both scopes share, as for `view.vectorscope`. It
/// and the vectorscope can be on together.
fn waveform_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    const COMMAND: &str = "view.waveform";
    let mut set = app.ui.waveform;
    let mut changed = false;
    for (key, field) in [("color", &mut set.color), ("graticule", &mut set.graticule), ("clipping", &mut set.clipping)] {
        if let Some(on) = bool_param(COMMAND, p, key)? {
            *field = on;
            changed = true;
        }
    }
    if let Some(c) = p.get("channels").filter(|v| !v.is_null()) {
        set.channels = serde_json::from_value(c.clone()).map_err(|_| format!("{COMMAND}: `channels` must be luma, rgb, red, green or blue"))?;
        changed = true;
    }
    if let Some(g) = p.get("gain").filter(|v| !v.is_null()) {
        set.gain = g
            .as_f64()
            .map(|g| g as f32)
            .filter(|g| crate::state::WaveformSettings::GAINS.contains(g))
            .ok_or_else(|| format!("{COMMAND}: `gain` must be 0.25, 0.5, 1, 2 or 4"))?;
        changed = true;
    }
    let space = scope_space_param(COMMAND, p)?;
    let region = scope_region_param(app, COMMAND, p)?;
    changed |= space.is_some() || region.is_some();
    let show = scope_shown_after(app, COMMAND, p, crate::state::Scope::Waveform, changed)?;
    scope_closable(app, crate::state::Scope::Waveform, show)?;
    scope_selectable(app, COMMAND, p, crate::state::Scope::Waveform, show)?;
    scope_set(app, crate::state::Scope::Waveform, show)?;
    app.ui.scope_region = region.unwrap_or(app.ui.scope_region);
    app.ui.waveform = set;
    app.ui.scope_space = space.unwrap_or(app.ui.scope_space);
    Ok(scope_result(app, crate::state::Scope::Waveform, set))
}

/// Whether the scope `scope` is on after a `view.*` command of it: `show` when given, else (no params) toggled,
/// or as it is when a setting was `changed`.
fn scope_shown_after(app: &LightcraftApp, command: &str, p: &Value, scope: crate::state::Scope, changed: bool) -> Result<bool, String> {
    let on = app.ui.scopes.is_on(scope);
    Ok(bool_param(command, p, "show")?.unwrap_or(if changed { on } else { !on }))
}

/// Turn `scope` on or off. Under the histogram it comes to the front, unless it already was on and `show` only
/// repeats that; with a dock place, its panel opens there or closes.
fn scope_set(app: &mut LightcraftApp, scope: crate::state::Scope, show: bool) -> Result<(), String> {
    let on = app.ui.scopes.is_on(scope);
    if crate::panels::scopes::placed(app, scope) {
        if show != on {
            return crate::docking::set_scope_shown(app, scope, show);
        }
        return Ok(());
    }
    match (show, on) {
        (true, false) => app.ui.scopes.show(scope),
        (false, true) => app.ui.scopes.hide(scope),
        _ => {}
    }
    Ok(())
}

/// A scope command's result: its settings, whether it is on (`show`), where it is (`place`), whether it is in front
/// (`front`: the tab under the histogram, or showing in its dock panel), the
/// colour space the scopes measure in (`space`), and the shared rectangle (`area`, null for the whole photo) and
/// whether its controls are open (`selectArea`).
fn scope_result(app: &LightcraftApp, scope: crate::state::Scope, set: impl serde::Serialize) -> Value {
    let mut out = serde_json::to_value(set).unwrap_or_default();
    if let Some(o) = out.as_object_mut() {
        o.insert("show".into(), json!(app.ui.scopes.is_on(scope)));
        o.insert("front".into(), json!(scope_in_front(app, scope)));
        o.insert("place".into(), json!(crate::docking::scope_place(app, scope).name()));
        o.insert("space".into(), json!(app.ui.scope_space.id()));
        let region = app.ui.scope_region.for_session(&app.session);
        o.insert("area".into(), json!(region.area));
        o.insert("selectArea".into(), json!(region.selecting));
    }
    out
}

/// Whether `scope` is the tab in front under the histogram, or showing in its dock panel.
fn scope_in_front(app: &LightcraftApp, scope: crate::state::Scope) -> bool {
    if crate::panels::scopes::placed(app, scope) {
        crate::panels::scopes::docked_exposed(app).contains(&scope)
    } else {
        crate::panels::scopes::strip_front(app) == Some(scope)
    }
}

/// `view.scopePlace {scope: "vectorscope" | "waveform", place: "histogram" | "column" | "below" | "floating" |
/// "docked", rect?: [x, y, width, height], to?: dock target}`: move a scope under the histogram or to a dock panel (a
/// column of its own, under the photo view, floating, at `rect` when given, or docked at `to`, which only that place
/// takes and needs; `{"At": {"anchor": "tools", "placement": {"Group": {"below": true}}}}`), turning it on. Bad
/// parameters and a locked workspace are errors and change nothing.
fn scope_place_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    use crate::docking::ScopePlace;
    use craft::behavior::dock::Target;
    const COMMAND: &str = "view.scopePlace";
    let scope = p
        .get("scope")
        .and_then(|s| serde_json::from_value::<crate::state::Scope>(s.clone()).ok())
        .ok_or_else(|| format!("{COMMAND}: `scope` must be vectorscope or waveform"))?;
    let place = p
        .get("place")
        .and_then(Value::as_str)
        .and_then(ScopePlace::parse)
        .ok_or_else(|| format!("{COMMAND}: `place` must be histogram, column, below, floating or docked"))?;
    let rect = match p.get("rect") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let rect = serde_json::from_value::<[f32; 4]>(value.clone())
                .ok()
                .filter(|r| r.iter().all(|v| v.is_finite()) && r[2] > 0.0 && r[3] > 0.0)
                .ok_or_else(|| format!("{COMMAND}: `rect` must be [x, y, width, height] with a positive size"))?;
            if place != ScopePlace::Floating {
                return Err(format!("{COMMAND}: `rect` only goes with the floating place"));
            }
            Some(rect)
        }
    };
    let to = match p.get("to") {
        None | Some(Value::Null) => None,
        // floating has a place and a rect of its own
        Some(value) => Some(
            serde_json::from_value::<Target<crate::docking::Panel>>(value.clone())
                .ok()
                .filter(|to| !matches!(to, Target::Float { .. }))
                .ok_or_else(|| format!("{COMMAND}: `to` must be a dock target other than a floating window"))?,
        ),
    };
    if to.is_some() != (place == ScopePlace::Docked) {
        return Err(format!("{COMMAND}: `to` goes with the docked place, which needs it"));
    }
    crate::docking::place_scope(app, scope, place, rect, to)?;
    Ok(json!({
        "scope": scope,
        "place": crate::docking::scope_place(app, scope).name(),
        "on": app.ui.scopes.is_on(scope),
        "front": scope_in_front(app, scope),
    }))
}

/// `view.scopeFront {scope: "vectorscope" | "waveform"}`: bring a scope that is on to the front of the tabs under the
/// histogram, or show its dock panel. A scope that is off, or one that is unknown, is an error and changes nothing. Returns the scope in front
/// and the ones that are on, in order.
fn scope_front_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    const COMMAND: &str = "view.scopeFront";
    let scope = p
        .get("scope")
        .and_then(|s| serde_json::from_value::<crate::state::Scope>(s.clone()).ok())
        .ok_or_else(|| format!("{COMMAND}: `scope` must be vectorscope or waveform"))?;
    let docked = crate::panels::scopes::placed(app, scope);
    let on = if docked { app.ui.scopes.is_on(scope) } else { app.ui.scopes.bring_to_front(scope) };
    if !on {
        return Err(format!("{COMMAND}: the {} is not on; turn it on first", crate::i18n::tr(crate::panels::scopes::label_of(scope))));
    }
    if docked {
        crate::docking::reveal_scope(app, scope)?;
    }
    Ok(json!({"front": scope, "on": app.ui.scopes.on()}))
}

/// What Shift+H says it switched to (the pins themselves may be off screen).
fn tool_overlay_toast(mode: crate::state::ToolOverlay) -> String {
    use crate::state::ToolOverlay;
    crate::i18n::tr(match mode {
        ToolOverlay::Auto => "Tool Overlay: Auto",
        ToolOverlay::Always => "Tool Overlay: Always",
        ToolOverlay::Selected => "Tool Overlay: Selected",
        ToolOverlay::Never => "Tool Overlay: Never",
    })
    .to_string()
}

fn appearance_json(app: &LightcraftApp) -> Value {
    let s = &app.ui.settings;
    json!({"mode": s.appearance_mode, "darkTheme": s.dark_theme, "lightTheme": s.light_theme})
}

/// `view.appearance {mode?}`: set Appearance Mode, or step to the next one (Auto, Light, Dark).
/// The theme follows on the next frame ([`LightcraftApp::sync_theme`]).
fn appearance_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    use crate::state::AppearanceMode;
    let mode = match p.get("mode") {
        None | Some(Value::Null) => app.ui.settings.appearance_mode.next(),
        Some(v) => match v.as_str() {
            Some("auto") => AppearanceMode::Auto,
            Some("light") => AppearanceMode::Light,
            Some("dark") => AppearanceMode::Dark,
            _ => return Err(format!("view.appearance: unknown mode {v} (auto|light|dark)")),
        },
    };
    app.ui.settings.appearance_mode = mode;
    Ok(appearance_json(app))
}

/// `view.theme {theme}`: pick a theme; the mode becomes its family's (Dark or Light).
fn theme_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let ids = crate::theme::ThemeKind::ALL.map(|k| k.id()).join("|");
    let Some(id) = p.get("theme").and_then(Value::as_str) else {
        return Err(format!("view.theme: `theme` is required ({ids})"));
    };
    let Some(kind) = crate::theme::ThemeKind::ALL.into_iter().find(|k| k.id() == id) else {
        return Err(format!("view.theme: unknown theme `{id}` ({ids})"));
    };
    app.ui.settings.select_theme(kind);
    Ok(appearance_json(app))
}

/// View ▸ Appearance ▸ Loupe Background: `{color?}` sets the colour behind the photo, `{}` reads it; an unknown
/// colour is refused and changes nothing.
fn loupe_background_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    use crate::state::LoupeBackground;
    if let Some(color) = p.get("color") {
        let ids = LoupeBackground::ALL.map(LoupeBackground::id).join("|");
        let Some(id) = color.as_str() else {
            return Err(format!("view.loupeBackground: `color` must be a string ({ids})"));
        };
        let Some(bg) = LoupeBackground::ALL.into_iter().find(|b| b.id() == id) else {
            return Err(format!("view.loupeBackground: unknown colour `{id}` ({ids})"));
        };
        app.ui.settings.loupe_background = bg;
    }
    Ok(json!({"color": app.ui.settings.loupe_background.id()}))
}

/// Handle UI commands; `None` means "not a UI command — send it to the engine".
pub fn run_ui_command(app: &mut LightcraftApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if matches!(id, "ui.dock" | "ui.dock.reset") {
        return Some(crate::docking::command(app, id == "ui.dock.reset", p));
    }
    // the engine's command blocks while the camera is read: never on the UI thread
    if id == "library.fetchCamera" {
        return Some(Err("library.fetchCamera would block the app: use file.addFromDevice {camera}, which reads in the background".into()));
    }
    if matches!(id, "library.inspectLightroom" | "library.importLightroom") {
        // the app's own context: a fresh one's repaints reach no window and its clock starts at zero
        let ctx = app.tasks.repaint.clone().unwrap_or_default();
        return Some(crate::lightroom_import::command(app, id, p, &ctx));
    }
    if id == "develop.auto" {
        return Some(crate::auto_settings::command(app, p, false));
    }
    if id == "develop.autoFix" {
        return Some(crate::auto_settings::command(app, p, true));
    }
    if id == "spot.findFilmDefects" {
        // the scan is read at its full size and searched in the background
        return crate::film_defects::command(app, p);
    }
    if matches!(id, "develop.negative" | "develop.negativeRoll")
        && let Some(r) = crate::negative_task::command(app, id, p)
    {
        // the frames are read in the background
        return Some(r);
    }
    if id == "photo.reload" {
        // the files are read in the background (a raw's decode takes a second or more)
        return crate::reload::command(app, p);
    }
    if id == "photo.readMetadataFromFile" {
        // the packets are read and the originals probed in the background (a raw is read whole)
        return crate::metadata_read::command(app, p);
    }
    if id == "library.findSimilar" {
        // the photos are read in the background (the first search reads the whole library)
        return Some(crate::find_similar::command(app, p));
    }
    // the rating and color-label keys are commands of their own: they run what the Photo menu's rows run
    if let Some((command, mut params)) = crate::shortcuts::culling_command(id) {
        // the caller's own keys (`ids`) go along; the rating or color the command stands for stays its own
        if let (Some(own), Some(given)) = (params.as_object_mut(), p.as_object()) {
            for (key, value) in given {
                own.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        return Some(crate::menubar::run_item(app, command, params));
    }
    if let Some(language) = language_from_command(id) {
        app.ui.language = language;
        app.ui.follow_system_language = false;
        // Immediately, not on the next frame: the reply and anything else run this frame
        // (menus rebuilt from it, toasts) are already in the new language.
        crate::i18n::set_language(app.ui.language);
        return Some(Ok(json!(app.ui.language)));
    }
    // the app's own context: a toast's time comes from its clock (a fresh context's clock is at 0,
    // and a toast set by it was long over by the app's clock: it never showed)
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    if matches!(
        id,
        "develop.focusNextControl"
            | "develop.focusPreviousControl"
            | "develop.nudgeFocused"
            | "develop.decreaseFocused"
            | "develop.increaseFocusedLarge"
            | "develop.decreaseFocusedLarge"
    ) {
        return Some(crate::panels::edit::slider_command(app, &ctx, id, p));
    }
    if matches!(id, "folder.expandAll" | "folder.collapseAll") {
        return Some(crate::panels::left::folder_branch_command(app, &ctx, id == "folder.expandAll", p));
    }
    const PARTS: [fn(&mut LightcraftApp, &egui::Context, &str, &Value) -> Option<Result<Value, String>>; 12] = [
        ui_commands_1,
        ui_commands_2,
        ui_commands_3,
        ui_commands_4,
        ui_commands_5,
        ui_commands_6,
        ui_commands_7,
        ui_commands_8,
        ui_commands_9,
        ui_commands_10,
        ui_commands_11,
        ui_commands_12,
    ];
    PARTS.iter().find_map(|part| part(app, &ctx, id, p))
}

/// Part 1 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_1(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "view.photoGrid" => {
            app.ui.view = ViewMode::PhotoGrid;
            Ok(Value::Null)
        }
        "view.squareGrid" => {
            app.ui.view = ViewMode::SquareGrid;
            Ok(Value::Null)
        }
        "view.gridInfo" => {
            // {info?: filename | exposure | date | none} (cycles when omitted)
            let next = match p.get("info").and_then(Value::as_str) {
                Some(i @ ("filename" | "exposure" | "date" | "none")) => i.to_string(),
                Some(other) => return Some(Err(format!("view.gridInfo: unknown `{other}` (filename|exposure|date|none)"))),
                None => match app.ui.grid_caption() {
                    "none" => "filename".into(),
                    "filename" => "exposure".into(),
                    "exposure" => "date".into(),
                    _ => "none".into(),
                },
            };
            // None is the captions' own switch (Settings ▸ Display); Photo Grid already shows none
            if next == "none" {
                app.ui.show_filenames = false;
                return Some(Ok(json!({"info": next})));
            }
            app.ui.grid_info = next;
            app.ui.show_filenames = true;
            // the caption is drawn on Square Grid cells only: from Photo Grid, show it there
            if app.ui.view == ViewMode::PhotoGrid {
                app.ui.view = ViewMode::SquareGrid;
            }
            Ok(json!({"info": app.ui.grid_info}))
        }
        "tool.keywordPainter" => {
            // {keyword?}: paint that keyword onto photos in the grid by clicking them; no keyword stops
            let keyword = p.get("keyword").and_then(Value::as_str).map(str::trim).filter(|k| !k.is_empty()).map(str::to_string);
            // a new keyword ending in `*` is refused before painting starts, so no click fails unseen
            if let Some(Err(e)) = keyword.as_deref().map(|k| app.session.catalog.check_keyword_name(k)) {
                let e = format!("tool.keywordPainter: {e}");
                app.toast_error(ctx, e.clone());
                return Some(Err(e));
            }
            app.ui.keyword_painter = keyword;
            if app.ui.keyword_painter.is_some() && !app.ui.view.is_grid() {
                app.ui.view = app.ui.grid();
            }
            if let Some(k) = app.ui.keyword_painter.clone() {
                app.ui.keyword_painter_text = k.clone();
                app.toast(ctx, crate::i18n::tr_format!("Painting “{k}”: click photos to add or remove it · Esc stops", k = k));
            }
            Ok(json!({"keyword": app.ui.keyword_painter}))
        }
        "tool.enablePainting" => {
            let k = app.ui.keyword_painter_text.trim().to_string();
            if app.ui.keyword_painter.is_some() {
                app.ui.keyword_painter = None;
                Ok(json!({"keyword": null}))
            } else {
                // the full-screen preview covers both the grid and the Keywords panel
                if app.ui.fullscreen {
                    crate::panels::slideshow::end(app);
                }
                if k.is_empty() {
                    app.ui.right = RightPanel::Keywords;
                    if !picker_alive(&app.ui.tool) {
                        app.ui.tool.clear();
                    }
                    app.end_drag();
                    if app.ui.section_folded("keywording") {
                        app.ui.toggle_folded("keywording");
                    }
                    app.toast(ctx, crate::i18n::tr("Type a keyword to paint in the Keywords panel"));
                    Ok(json!({"keyword": null}))
                } else {
                    run_ui_command(app, "tool.keywordPainter", &json!({"keyword": k})).unwrap_or(Ok(Value::Null))
                }
            }
        }
        "view.secondWindow" => bool_param(id, p, "show").and_then(|show| crate::panels::second::configure(app, p, show)),
        // {by?: "photos" | "name"}: how the Named People cards are sorted; without `by` it switches between the two
        "people.sort" => {
            let by = match p.get("by") {
                None | Some(Value::Null) => Ok(match app.ui.people_sort {
                    crate::state::PeopleSort::Photos => crate::state::PeopleSort::Name,
                    crate::state::PeopleSort::Name => crate::state::PeopleSort::Photos,
                }),
                Some(v) => {
                    v.as_str().and_then(crate::state::PeopleSort::parse).ok_or_else(|| format!("{id}: `by` must be \"photos\" or \"name\", not {v}"))
                }
            };
            by.map(|by| {
                app.ui.people_sort = by;
                json!({"by": by.as_str()})
            })
        }
        "view.photoCounts" => {
            app.ui.show_counts = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.show_counts);
            Ok(json!({"show": app.ui.show_counts}))
        }
        "view.sidebarSection" => {
            // {section, show?, collapsed?}: show or hide a section of the left sidebar, fold or
            // unfold it; with neither, a shown section is hidden and a hidden one shown
            let args = sidebar_section_param(id, p).and_then(|s| Ok((s, bool_param(id, p, "show")?, bool_param(id, p, "collapsed")?)));
            let (section, show, collapsed) = match args {
                Ok(args) => args,
                Err(e) => return Some(Err(e)),
            };
            let layout = &mut app.ui.sidebar;
            match (show, collapsed) {
                (None, None) => layout.set_hidden(section, !layout.is_hidden(section)),
                _ => {
                    if let Some(show) = show {
                        layout.set_hidden(section, !show);
                    }
                    if let Some(collapsed) = collapsed {
                        layout.set_collapsed(section, collapsed);
                    }
                }
            }
            Ok(json!({"section": section.id(), "show": !layout.is_hidden(section), "collapsed": layout.is_collapsed(section)}))
        }
        "view.sidebarMoveSection" => {
            // {section, direction: up | down} one place among the shown sections, or
            // {section, before: <section> | null} just above another section (null: last)
            let section = match sidebar_section_param(id, p) {
                Ok(s) => s,
                Err(e) => return Some(Err(e)),
            };
            let layout = &mut app.ui.sidebar;
            let moved = match (p.get("direction"), p.get("before")) {
                (Some(d), None) => match d.as_str() {
                    Some("up") => layout.move_by(section, true),
                    Some("down") => layout.move_by(section, false),
                    _ => return Some(Err(format!("{id}: `direction` must be \"up\" or \"down\", not {d}"))),
                },
                (None, Some(Value::Null)) => layout.move_before(section, None),
                (None, Some(b)) => {
                    let before = b.as_str().and_then(crate::sidebar::SidebarSection::from_id);
                    let Some(before) = before else {
                        return Some(Err(format!("{id}: `before` must be a section ({}) or null, not {b}", crate::sidebar::SidebarSection::ids())));
                    };
                    layout.move_before(section, Some(before))
                }
                _ => return Some(Err(format!("{id}: give either `direction` (up|down) or `before` (a section, or null for last)"))),
            };
            let order: Vec<&str> = layout.sections().iter().map(|s| s.id.id()).collect();
            Ok(json!({"section": section.id(), "moved": moved, "order": order}))
        }
        "view.sidebarReset" => {
            // every section shown and open, in the usual order
            app.ui.sidebar = Default::default();
            Ok(json!({"sidebar": app.ui.sidebar}))
        }
        "view.appearance" => appearance_command(app, p),
        "view.theme" => theme_command(app, p),
        "view.loupeBackground" => loupe_background_command(app, p),
        "library.selectOnlyActive" => {
            let Some(active) = app.session.active() else { return Some(Err("no active photo".into())) };
            app.run("library.select", json!({"ids": [active.0], "active": active.0}))
        }
        "view.gridToggle" => {
            // between the grids; from any other view, back to the grid last on show
            app.ui.view = match app.ui.view {
                ViewMode::PhotoGrid => ViewMode::SquareGrid,
                ViewMode::SquareGrid => ViewMode::PhotoGrid,
                _ => app.ui.grid(),
            };
            Ok(Value::Null)
        }
        _ => return None,
    };
    Some(r)
}

/// Part 2 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_2(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "view.detail" => {
            app.ui.view = ViewMode::Detail;
            Ok(Value::Null)
        }
        "view.compare" => crate::panels::compare::enter_compare(app),
        "view.focusPoint" => {
            // {on?}; no params toggles. The camera's focus point (Sony, from the file) over the photo.
            app.ui.settings.focus_point = p.get("on").and_then(Value::as_bool).unwrap_or(!app.ui.settings.focus_point);
            Ok(json!({"on": app.ui.settings.focus_point}))
        }
        "view.zoomToFocus" => {
            // {on?}; no params toggles. Toggle Zoom (Z) centres on the focus point when there is one.
            app.ui.settings.zoom_to_focus = p.get("on").and_then(Value::as_bool).unwrap_or(!app.ui.settings.zoom_to_focus);
            Ok(json!({"on": app.ui.settings.zoom_to_focus}))
        }
        "view.reduceMotion" => {
            // {on?} sets it; {follow: true} goes back to the system's Reduce Motion; no params toggles
            // what is in effect. Zoom and spinner animations stop; fades stay.
            let (follow, on) = match (bool_param(id, p, "follow"), bool_param(id, p, "on")) {
                (Ok(follow), Ok(on)) => (follow, on),
                (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
            };
            // (where the host has no system setting to read, or its reader has not answered, following
            // would turn off a choice made for nothing, and report a system that is not there)
            if follow == Some(true) && !app.system_reduce_motion_available() {
                return Some(Err("view.reduceMotion: this system has no Reduce Motion setting to follow".into()));
            }
            app.ui.settings.reduce_motion = if follow == Some(true) { None } else { Some(on.unwrap_or(!app.reduce_motion())) };
            Ok(json!({"on": app.reduce_motion(), "followsSystem": app.ui.settings.reduce_motion.is_none()}))
        }
        "view.appLogo" => {
            // {mode?} ("full_color" | "astronomical_red" | "transparent"; legacy "hidden" maps to
            // "transparent") or legacy {on?: bool}; no params cycles through modes. Cross-platform.
            use crate::state::TitleBarLogoMode;
            let next = if let Some(raw_mode) = p.get("mode").filter(|v| !v.is_null()) {
                let Some(s) = raw_mode.as_str() else {
                    return Some(Err("view.appLogo: mode must be full_color, astronomical_red, or transparent".into()));
                };
                let Some(parsed) = TitleBarLogoMode::parse(s) else {
                    return Some(Err(format!("view.appLogo: unknown mode {s:?} (expected full_color, astronomical_red, or transparent)")));
                };
                parsed
            } else if p.get("on").is_some_and(|v| !v.is_null()) {
                let on = match bool_param(id, p, "on") {
                    Ok(Some(on)) => on,
                    Ok(None) => return Some(Err("view.appLogo: on must be a boolean".into())),
                    Err(e) => return Some(Err(e)),
                };
                if on { TitleBarLogoMode::FullColor } else { TitleBarLogoMode::Transparent }
            } else {
                app.ui.settings.title_bar_logo_mode.next()
            };
            app.ui.settings.title_bar_logo_mode = next;
            Ok(json!({"mode": next.id()}))
        }
        "view.faceBoxes" => {
            app.ui.face_boxes = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.face_boxes);
            Ok(json!({"show": app.ui.face_boxes}))
        }
        "view.people" => {
            // Everyone in the photos the view shows; the page just left stays one click away (the chip next to the title)
            if let Some(name) = app.ui.person_page.take() {
                app.ui.last_person = Some(name);
            }
            app.ui.person_from = None;
            app.ui.view = ViewMode::People;
            // and the source they come from (null: the whole library)
            let people = app.caches.people_sorted(&app.session, app.ui.people_sort).len();
            let source = app.session.people_follow_source().then(|| crate::i18n::source_title(&app.session));
            Ok(json!({"people": people, "source": source}))
        }
        "view.map" | "panel.map" => {
            app.ui.view = ViewMode::Map;
            Ok(json!({"view": "map"}))
        }
        "view.toggleMapFilter" | "map.filterBar" => {
            app.ui.map.show_filter_bar = !app.ui.map.show_filter_bar;
            Ok(json!({"show": app.ui.map.show_filter_bar}))
        }
        // Lock Markers (map.toggleLock / map.lock: older names); {on?}, without it toggles
        "map.lockMarkers"
        | "map.toggleLock"
        | "map.lock"
        | "map.locationFilter"
        | "map.showPins"
        | "map.showLocations"
        | "map.navigatorWidth"
        | "map.showAlbums"
        | "map.hoverCard"
        | "map.toolbar"
        | "map.settings"
        | "map.location.show"
        | "map.location.select"
        | "map.location.new"
        | "map.loadTrackLog"
        // the session's command, then the map's part (fit a new track, drop a load it replaced)
        | "map.trackLog"
        | "map.trackLog.autoTag"
        | "map.trackLog.setOffset"
        | "map.trackLog.fit"
        | "map.fit"
        | "map.setView"
        | "map.zoomIn"
        | "map.zoomOut"
        | "map.find"
        | "map.style1"
        | "map.style2"
        | "map.style3"
        | "map.style4"
        | "map.style5"
        | "map.style6" => crate::panels::map::command(app, id, p).unwrap_or_else(|| Err(format!("unknown map command {id}"))),
        "map.navigator" => {
            app.ui.map.navigator_open = !app.ui.map.navigator_open;
            Ok(json!({"open": app.ui.map.navigator_open}))
        }
        "map.legend" => {
            app.ui.map.legend_open = !app.ui.map.legend_open;
            Ok(json!({"open": app.ui.map.legend_open}))
        }
        // the view, the pins drawn last frame (with how many of their photos are selected), a drop
        "map.state" => Ok(crate::panels::map::state(app)),
        "photo.showInMap" => {
            let target_id = p.get("id").and_then(Value::as_u64).map(lightcraft_catalog::PhotoId).or(app.session.selection.active);
            if let Some(id) = target_id {
                let _ = app.run("library.select", json!({"ids": [id.0]}));
                app.ui.view = ViewMode::Map;
                if let Some(ph) = app.session.catalog.photo(id) {
                    if let Some(pos) = lightcraft_engine::map::from_gps(ph.meta.gps) {
                        app.ui.map.center_lat = pos.lat.clamp(-lightcraft_engine::map::MAX_LATITUDE, lightcraft_engine::map::MAX_LATITUDE);
                        app.ui.map.center_lon = pos.lon;
                        app.ui.map.zoom = 15.0;
                        app.ui.map.active_pin_photo = Some(id);
                        // the view is set: the first showing doesn't fit every photo over it
                        app.ui.map.fitted = true;
                    } else {
                        // no pin to show: don't leave the previous photo's pin active
                        app.ui.map.active_pin_photo = None;
                        app.toast(ctx, crate::i18n::tr("Photo has no GPS coordinates"));
                    }
                }
            } else {
                app.ui.view = ViewMode::Map;
            }
            Ok(json!({"view": "map"}))
        }
        // {id?} (default: the active photo): its position, kept for Paste Coordinates and copied as "lat, lon"
        "map.copyCoordinates" => {
            let photo = match p.get("id") {
                None | Some(Value::Null) => app.session.selection.active,
                Some(v) => match v.as_u64() {
                    Some(id) => Some(lightcraft_catalog::PhotoId(id)),
                    None => return Some(Err(format!("map.copyCoordinates: `id` is a photo id, not {v}"))),
                },
            };
            let pos = photo.and_then(|id| app.session.catalog.photo(id)).and_then(|ph| lightcraft_catalog::rules::valid_gps(ph.meta.gps));
            match pos {
                Some((lat, lon)) => {
                    app.ui.map.copied_gps = Some((lat, lon));
                    ctx.copy_text(format!("{lat:.6}, {lon:.6}"));
                    Ok(json!({"lat": lat, "lon": lon}))
                }
                None => Err("map.copyCoordinates: the photo has no GPS position".into()),
            }
        }
        // {ids?} (default: the selection; with Lock Markers on, only its photos without a position, as
        // from the map's menu): the copied position, one undo step (photo.setGps)
        "map.pasteCoordinates" => match app.ui.map.copied_gps {
            Some((lat, lon)) => {
                let mut q = json!({"lat": lat, "lon": lon});
                // `"ids": null` is the same as no ids: the selection
                let given = p.get("ids").filter(|v| !v.is_null());
                let ids = match given {
                    Some(ids) => Some(ids.clone()),
                    None => crate::panels::map::gps_targets(app, app.ui.map.locked).map(|t| json!(t)),
                };
                if given.is_none() && ids.as_ref().and_then(Value::as_array).is_some_and(Vec::is_empty) {
                    Err(crate::i18n::tr("Every selected photo already has a position, and Lock Markers leaves those alone").to_string())
                } else {
                    if let Some(ids) = ids {
                        q["ids"] = ids;
                    }
                    app.run("photo.setGps", q)
                }
            }
            None => Err("map.pasteCoordinates: copy a photo's coordinates first (Copy Coordinates)".into()),
        },
        "view.person" => {
            // {name}: one person's page in the People view: their faces, and the faces that look like them
            let Some(name) = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) else {
                return Some(Err("view.person: missing `name`".into()));
            };
            app.ui.view = ViewMode::People;
            app.ui.person_from = None;
            app.ui.person_page = Some(name.to_string());
            Ok(json!({"person": name}))
        }
        "view.survey" => {
            app.ui.view = ViewMode::Survey;
            Ok(json!({"photos": crate::panels::compare::survey_photos(app).len()}))
        }
        "view.reference" => {
            // the reference: the one set before, else the active photo (the next one becomes active)
            let vis = app.session.visible_cloned();
            let live = |id: u64| crate::panels::compare::live(app, lightcraft_catalog::PhotoId(id));
            let active = app.session.active().map(|a| a.0);
            let reference = app.ui.reference.filter(|r| live(*r)).or_else(|| active.filter(|a| live(*a)));
            let Some(r) = reference else {
                if let Some(Err(e)) = active.map(|a| crate::panels::compare::refuse_hidden(app, lightcraft_catalog::PhotoId(a))) {
                    return Some(Err(e));
                }
                return Some(Err(match active {
                    Some(a) => format!("photo {a} is in Recently Deleted: restore it to use it as the reference"),
                    None => "select a photo to use as the reference".into(),
                }));
            };
            app.ui.reference = Some(r);
            if app.session.active().is_none_or(|a| a.0 == r)
                && let Some(i) = vis.iter().position(|x| x.0 == r)
                && let Some(next) = vis.get(i + 1).or(i.checked_sub(1).and_then(|j| vis.get(j)))
            {
                let _ = app.session.execute("library.select", &json!({"ids": [next.0]}));
            }
            app.ui.view = ViewMode::Reference;
            Ok(json!({"reference": r, "active": app.session.active().map(|a| a.0)}))
        }
        "photo.setReference" => {
            // only an absent (or null) `id` means the active photo; any other non-id is refused
            let id = match p.get("id").filter(|v| !v.is_null()) {
                Some(v) => match v.as_u64() {
                    Some(id) => Some(id),
                    None => return Some(Err(format!("photo.setReference: `id` must be a photo id, not {v}"))),
                },
                None => app.session.active().map(|a| a.0),
            };
            let Some(id) = id else { return Some(Err("select a photo to use as the reference".into())) };
            match app.session.catalog.photo(lightcraft_catalog::PhotoId(id)) {
                None => return Some(Err(format!("no photo {id}"))),
                Some(p) if p.deleted => return Some(Err(format!("photo {id} is in Recently Deleted: restore it to use it as the reference"))),
                Some(_) => {}
            }
            crate::panels::compare::refuse_hidden(app, lightcraft_catalog::PhotoId(id)).map(|()| {
                app.ui.reference = Some(id);
                json!({"reference": id})
            })
        }
        "compare.swap" => crate::panels::compare::swap(app),
        "compare.topBottom" => bool_param(id, p, "on").map(|on| {
            let on = on.unwrap_or(!app.ui.compare_top_bottom);
            if app.ui.compare_top_bottom != on {
                app.ui.compare_top_bottom = on;
                app.toast(ctx, crate::i18n::tr(if on { "Compare Top and Bottom" } else { "Compare Side by Side" }));
            }
            json!({"on": on})
        }),
        "compare.set" => {
            let Some(id) = p.get("id").and_then(Value::as_u64) else { return Some(Err("compare.set needs `id`".into())) };
            bool_param("compare.set", p, "keepSelection").and_then(|keep| {
                crate::panels::compare::set_photo(app, lightcraft_catalog::PhotoId(id), p.get("side").and_then(Value::as_str), keep.unwrap_or(false))
            })
        }
        "compare.makeSelect" => crate::panels::compare::make_select(app),
        "view.autoAdvance" => {
            app.ui.auto_advance = !app.ui.auto_advance;
            app.toast(ctx, crate::i18n::tr(if app.ui.auto_advance { "Auto Advance On" } else { "Auto Advance Off" }));
            Ok(json!({"autoAdvance": app.ui.auto_advance}))
        }
        "view.back" => view_back_command(app, ctx),
        "view.slideshow" => {
            // the photos in view, full screen, with the playback settings (see panels::slideshow)
            let now = app.tick_now();
            let r = crate::panels::slideshow::start(app, p, now);
            if r.is_ok() {
                app.toast(ctx, crate::i18n::tr("Slideshow · Space pauses · Esc ends"));
            }
            r
        }
        "slideshow.togglePause" | "slideshow.next" | "slideshow.previous" | "slideshow.end" => {
            let now = app.tick_now();
            crate::panels::slideshow::command(app, id, now)
        }
        _ => return None,
    };
    Some(r)
}

/// Part 3 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_3(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "view.slideshowOptions" => {
            app.ui.dialog = Some(Dialog::Settings { tab: "slideshow".into() });
            Ok(Value::Null)
        }
        "view.fullScreenPreview" => {
            if app.ui.fullscreen {
                // Through `slideshow::end`: it also releases the held slide textures. Clearing the
                // two fields directly left every rendered slide in the renderer.
                crate::panels::slideshow::end(app);
            } else {
                app.ui.fullscreen = true;
                app.ui.zoom = Zoom::Fit;
                app.ui.tool.clear();
                app.end_drag();
            }
            Ok(json!({"fullscreen": app.ui.fullscreen}))
        }
        "view.lightsOut" => {
            // {mode?: on | dim | off} (cycles when omitted)
            match p.get("mode").and_then(Value::as_str) {
                Some(m) => serde_json::from_value(json!(m)).map_err(|_| format!("unknown lights-out mode: {m} (on|dim|off)")),
                None => Ok(app.ui.lights_out.next()),
            }
            .map(|mode| {
                app.ui.lights_out = mode;
                json!({"lightsOut": mode})
            })
        }
        "view.enterFullScreen" => {
            // applied by the host's frame logic (it knows the window's current state)
            let on = p.get("on").and_then(Value::as_bool);
            app.ui.window_fullscreen = Some(on.unwrap_or(!app.window_is_fullscreen));
            Ok(json!({"windowFullscreen": app.ui.window_fullscreen}))
        }
        "view.infoOverlay" => {
            app.ui.info_overlay = match p.get("mode").and_then(Value::as_str) {
                Some(m) => match serde_json::from_value(json!(m)) {
                    Ok(v) => v,
                    Err(_) => return Some(Err(format!("unknown info overlay `{m}` (off|basic|exposure)"))),
                },
                None => app.ui.info_overlay.next(),
            };
            let label = match app.ui.info_overlay {
                crate::state::InfoOverlay::Off => "Info Overlay Off",
                crate::state::InfoOverlay::Basic => "Info Overlay: File",
                crate::state::InfoOverlay::Exposure => "Info Overlay: Exposure",
            };
            app.toast(ctx, crate::i18n::tr(label));
            Ok(json!({"infoOverlay": app.ui.info_overlay}))
        }
        "view.viewOptions" => view_view_options_command(app, p),
        "view.chooseLayoutImage" => {
            let path = match p.get("path").and_then(Value::as_str) {
                Some(path) => path.trim().to_string(),
                None => {
                    let req = PickRequest::file(crate::i18n::tr("Choose Layout Image…"), "PNG", &["png"]);
                    match crate::pick::ask(app, id, p, "path", req, |s| s.pick_files.as_mut().map(|f| f())) {
                        Picked::Now(paths) => match paths.first() {
                            Some(path) => path.trim().to_string(),
                            None => return Some(Ok(Value::Null)),
                        },
                        Picked::Later => return Some(Ok(Value::Null)),
                        Picked::Unavailable | Picked::Failed(_) => return Some(Err("no file dialog on this platform; supply path".into())),
                    }
                }
            };
            if path.is_empty() {
                return Some(Err("view.chooseLayoutImage: path is empty".into()));
            }
            let li = &mut app.ui.layout_image;
            li.path = path;
            li.show = true;
            li.revision = li.revision.wrapping_add(1);
            app.toast(ctx, crate::i18n::tr("Layout Image On"));
            Ok(json!({"layoutImage": app.ui.layout_image}))
        }
        "view.layoutImage" => {
            let show = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.layout_image.show);
            // nothing chosen yet: showing it chooses one first
            if show && app.ui.layout_image.path.trim().is_empty() {
                return run_ui_command(app, "view.chooseLayoutImage", &json!({}));
            }
            app.ui.layout_image.show = show;
            app.toast(ctx, crate::i18n::tr(if show { "Layout Image On" } else { "Layout Image Off" }));
            Ok(json!({"layoutImage": app.ui.layout_image}))
        }
        "view.layoutImageOpacity" | "view.layoutImageMatte" => {
            let key = if id == "view.layoutImageOpacity" { "opacity" } else { "matte" };
            let Some(v) = p.get(key).and_then(Value::as_f64).filter(|v| v.is_finite()) else {
                return Some(Err(format!("{id}: {key} (0..1) is required")));
            };
            let v = v.clamp(0.0, 1.0) as f32;
            if key == "opacity" {
                app.ui.layout_image.opacity = v;
            } else {
                app.ui.layout_image.matte = v;
            }
            Ok(json!({"layoutImage": app.ui.layout_image}))
        }
        "view.navigator" => {
            app.ui.navigator = !app.ui.navigator;
            Ok(json!({"navigator": app.ui.navigator}))
        }
        _ => return None,
    };
    Some(r)
}

/// Part 4 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_4(app: &mut LightcraftApp, _ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "app.settings" => {
            let tab = p.get("tab").and_then(Value::as_str).unwrap_or("general");
            if !crate::panels::settings::TABS.iter().any(|(id, _)| *id == tab) {
                let tabs: Vec<&str> = crate::panels::settings::TABS.iter().map(|(id, _)| *id).collect();
                return Some(Err(format!("unknown settings tab `{tab}` ({})", tabs.join("|"))));
            }
            app.ui.dialog = Some(Dialog::Settings { tab: tab.into() });
            Ok(Value::Null)
        }
        "app.openLibrary" => crate::panels::settings::open_library(app, p),
        "app.newLibrary" => crate::panels::settings::new_library(app, p),
        "app.recentLibraries" => crate::panels::settings::recent_libraries(app, p),
        "app.clearRecentLibraries" => crate::panels::settings::recent_libraries(app, &json!({"clear": true})),
        "app.displayProfile" => crate::panels::settings::display_profile(app, p),
        "file.backupLibrary" | "file.restoreLibrary" => {
            let action = if id == "file.backupLibrary" { app.services.backup_library.as_mut() } else { app.services.restore_library.as_mut() };
            match action {
                Some(f) => f(&mut app.session),
                None => Err("not available here: on the desktop the library is a folder; back it up with your other files".into()),
            }
        }
        "view.filmstrip" => {
            app.ui.filmstrip = !app.ui.filmstrip;
            Ok(Value::Null)
        }
        "view.frameRate" => {
            // {show?: bool} (toggles when omitted)
            app.ui.frame_rate = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.frame_rate);
            Ok(json!({"show": app.ui.frame_rate}))
        }
        "view.leftPanel" => {
            if app.ui.left_panel && workspace_locked(app) {
                return Some(Err(locked_close_error()));
            }
            app.ui.left_panel = !app.ui.left_panel;
            Ok(Value::Null)
        }
        "view.rightPanel" => {
            // Classic's F8: hide the right panel, and bring back the same one next time (Edit when
            // none was hidden). Hiding a tool ends it, as closing its panel does.
            if app.ui.right != RightPanel::None && crate::docking::exposed(app, crate::docking::Panel::Tools) {
                if workspace_locked(app) {
                    return Some(Err(locked_close_error()));
                }
                hide_right_panel(app);
            } else if app.ui.right == RightPanel::None {
                show_right_panel(app, true);
            }
            // A right panel that is open but not showing (minimized, or behind another tab)
            // keeps its mode; reveal_command brings it to the front.
            Ok(json!({"open": app.ui.right != RightPanel::None}))
        }
        "view.allPanels" => {
            // Classic's Shift+Tab: hide the side panels, the Presets column and the filmstrip,
            // remembering what was shown; again, bring back exactly that. With nothing shown and
            // nothing remembered it shows the usual panels. {hide?: bool} forces the direction.
            if !(p.is_object() || p.is_null()) {
                return Some(Err(format!("view.allPanels: parameters must be an object such as {{\"hide\": true}}, not {p}")));
            }
            let forced = match p.get("hide") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(other) => return Some(Err(format!("view.allPanels: `hide` must be true or false, not {other}"))),
            };
            let u = &app.ui;
            let hide = forced.unwrap_or(!(u.all_panels_hidden() || u.no_panel_shown() && u.hidden_panels.is_none()));
            if hide {
                // a locked workspace keeps its panels: nothing is hidden, not even the filmstrip
                let docked = crate::state::Scope::ALL.map(|scope| app.ui.docked_scope_shown(scope));
                if workspace_locked(app) && (app.ui.left_panel || app.ui.presets || app.ui.right != RightPanel::None || docked.contains(&true)) {
                    return Some(Err(locked_close_error()));
                }
                if !app.ui.no_panel_shown() {
                    for (scope, shown) in crate::state::Scope::ALL.into_iter().zip(docked) {
                        if shown && let Err(error) = scope_set(app, scope, false) {
                            return Some(Err(error));
                        }
                    }
                    let [vectorscope, waveform] = docked;
                    let u = &mut app.ui;
                    u.hidden_panels = Some(crate::state::HiddenPanels {
                        left_panel: u.left_panel,
                        right: u.right,
                        presets: u.presets,
                        filmstrip: u.filmstrip,
                        vectorscope,
                        waveform,
                    });
                    u.left_panel = false;
                    u.presets = false;
                    u.filmstrip = false;
                    if u.right != RightPanel::None {
                        hide_right_panel(app);
                    }
                }
            } else {
                match app.ui.hidden_panels.take() {
                    Some(was) if app.ui.no_panel_shown() => {
                        app.ui.left_panel = was.left_panel;
                        app.ui.presets = was.presets;
                        app.ui.filmstrip = was.filmstrip;
                        if was.right != RightPanel::None {
                            show_right_panel(app, false);
                        }
                        for (scope, shown) in crate::state::Scope::ALL.into_iter().zip([was.vectorscope, was.waveform]) {
                            if shown && let Err(error) = scope_set(app, scope, true) {
                                return Some(Err(error));
                            }
                        }
                    }
                    _ => {
                        app.ui.left_panel = true;
                        app.ui.filmstrip = true;
                        if app.ui.right == RightPanel::None {
                            show_right_panel(app, false);
                        }
                    }
                }
            }
            // whether every panel is hidden now (also when they already were, with nothing to bring back)
            Ok(json!({"hidden": app.ui.no_panel_shown()}))
        }
        "view.beforeAfter" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::SideBySide { BeforeAfter::Off } else { BeforeAfter::SideBySide };
            Ok(Value::Null)
        }
        "view.beforeAfterSplit" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::Split { BeforeAfter::Off } else { BeforeAfter::Split };
            Ok(Value::Null)
        }
        "view.beforeAfterTopBottom" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::TopBottom { BeforeAfter::Off } else { BeforeAfter::TopBottom };
            Ok(Value::Null)
        }
        "view.beforeAfterSplitTopBottom" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::SplitTopBottom { BeforeAfter::Off } else { BeforeAfter::SplitTopBottom };
            Ok(Value::Null)
        }
        "view.showOriginal" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::Original { BeforeAfter::Off } else { BeforeAfter::Original };
            Ok(Value::Null)
        }
        "view.zoomFit" => {
            app.set_manual_zoom(Zoom::Fit);
            Ok(Value::Null)
        }
        "view.zoom100" => {
            app.set_manual_zoom(Zoom::Percent(100.0));
            Ok(Value::Null)
        }
        "view.zoomToggle" => {
            // the same ratio a click on the photo zooms to; zooming in centres on the camera's focus
            // point when the photo has one (View ▸ Loupe Overlay ▸ Zoom to Focus Point)
            let zoom_in = app.ui.zoom == Zoom::Fit;
            app.toggle_zoom();
            if zoom_in
                && app.ui.settings.zoom_to_focus
                && let Some(pan) = app.session.active().and_then(|id| crate::panels::detail::focus_pan(app, id))
            {
                app.ui.pan = pan;
                return Some(Ok(json!({"focus": [pan.0, pan.1]})));
            }
            Ok(Value::Null)
        }
        _ => return None,
    };
    Some(r)
}

/// Part 5 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_5(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "view.clickZoom" => {
            use crate::state::ClickZoom;
            if let Some(ratio) = p.get("ratio").filter(|v| !v.is_null()) {
                if ratio.as_str() == Some("lastUsed") {
                    app.ui.click_zoom_last_used = true;
                } else if let Some(pct) = crate::state::CLICK_ZOOMS.into_iter().find(|&pct| ratio.as_f64() == Some(f64::from(pct) / 100.0)) {
                    app.ui.click_zoom = pct;
                    app.ui.click_zoom_last_used = false;
                } else {
                    return Some(Err(format!("view.clickZoom: ratio {ratio} (1, 2, 3, 4, 8 or lastUsed)")));
                }
            }
            Ok(match app.ui.click_zoom_mode() {
                ClickZoom::Fixed(pct) => json!({"ratio": pct / 100}),
                ClickZoom::LastUsed => json!({"ratio": "lastUsed"}),
            })
        }
        "view.zoomIn" | "view.zoomOut" => {
            let steps = [25.0, 50.0, 100.0, 200.0, 400.0, 800.0, crate::state::MAX_ZOOM];
            let cur = match app.ui.zoom {
                Zoom::Percent(p) => p,
                _ => 25.0,
            };
            let next = if id == "view.zoomIn" {
                steps.iter().find(|s| **s > cur).copied().unwrap_or(crate::state::MAX_ZOOM)
            } else {
                steps.iter().rev().find(|s| **s < cur).copied().unwrap_or(0.0)
            };
            app.set_manual_zoom(if next == 0.0 { Zoom::Fit } else { Zoom::Percent(next) });
            Ok(Value::Null)
        }
        "view.thumbSizeUp" | "view.thumbSizeDown" => {
            // the bottom-bar slider's range, one `THUMB_SIZE_STEP` per call; {} → {size}
            if !thumb_size_view(app) {
                return Some(Err(format!("{id}: only in Photo Grid, Square Grid or People")));
            }
            let step = if id == "view.thumbSizeUp" { crate::state::THUMB_SIZE_STEP } else { -crate::state::THUMB_SIZE_STEP };
            app.ui.thumb_size = (app.ui.thumb_size + step).clamp(crate::state::THUMB_SIZE_MIN, crate::state::THUMB_SIZE_MAX);
            Ok(json!({"size": app.ui.thumb_size}))
        }
        "view.importThumbSize" => {
            // {size?: points}; without a size, read the current preference.
            let size = match p.get("size") {
                None => app.ui.import_thumb_size,
                Some(value) => match value.as_f64().map(|n| n as f32).filter(|n| n.is_finite()) {
                    Some(size) => size,
                    None => return Some(Err("view.importThumbSize: size must be a finite number".into())),
                },
            };
            app.ui.import_thumb_size = crate::import::thumb_size(size);
            Ok(json!({"size": app.ui.import_thumb_size}))
        }
        "view.navigate" => {
            // {zoom?: "fit"|"fill"|{percent: number}, pan?: [x, y]} (normalized image centre).
            // Validate the complete request before changing either part of the viewport.
            let zoom = match p.get("zoom") {
                Some(v) => match serde_json::from_value::<Zoom>(v.clone()) {
                    Ok(Zoom::Percent(p)) if !p.is_finite() || p <= 0.0 || p > crate::state::MAX_ZOOM => {
                        return Some(Err(format!("view.navigate: zoom percent must be greater than 0 and at most {}", crate::state::MAX_ZOOM)));
                    }
                    Ok(z) => z,
                    Err(e) => return Some(Err(format!("view.navigate: {e}"))),
                },
                None => app.ui.zoom,
            };
            let pan = match p.get("pan") {
                Some(v) => match serde_json::from_value::<(f32, f32)>(v.clone()) {
                    Ok((x, y)) if x.is_finite() && y.is_finite() && (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => (x, y),
                    _ => return Some(Err("view.navigate: pan must be [x, y] with finite coordinates from 0 to 1".into())),
                },
                None => app.ui.pan,
            };
            if p.get("zoom").is_some() {
                app.set_manual_zoom(zoom);
            }
            app.ui.pan = pan;
            app.ui.zoom_anim = false;
            Ok(json!({"zoom": zoom, "pan": pan}))
        }
        "view.clipping" => {
            // {which?: shadows|highlights}: the warnings of that end alone; else all off when any are shown, or both on
            let shown = app.ui.show_clipping;
            app.ui.show_clipping = match p.get("which") {
                None | Some(Value::Null) => crate::state::ClippingWarnings::Both(!shown.any()),
                Some(which) => match serde_json::from_value(which.clone()) {
                    Ok(end) => shown.toggled(end),
                    Err(_) => return Some(Err(format!("view.clipping: `which` must be shadows or highlights, not {which}"))),
                },
            };
            Ok(json!({"showClipping": app.ui.show_clipping}))
        }
        "view.compositionGrid" => bool_param(id, p, "on").map(|on| {
            let on = on.unwrap_or(!app.ui.composition_grid);
            if on != app.ui.composition_grid {
                app.ui.composition_grid = on;
                app.toast(ctx, crate::i18n::tr(if on { "Composition Grid On" } else { "Composition Grid Off" }));
            }
            json!({"on": on})
        }),
        "view.visualizeHdr" => {
            // {on?}; no params toggles. Shown on photos edited in HDR (see `develop.hdr`).
            app.ui.hdr_visualize = p.get("on").and_then(Value::as_bool).unwrap_or(!app.ui.hdr_visualize);
            Ok(json!({"on": app.ui.hdr_visualize}))
        }
        "view.softProof" => view_soft_proof_command(app, id, p),
        "view.histogram" | "view.setHistogram" => histogram_command(app, id, p),
        "view.pixelValues" => {
            // {show?, format?: rgb | rgbPercent | hsl | hsb | lab}; no params toggles the strip, a
            // format alone leaves it shown or hidden; a bad value changes nothing
            let show = match bool_param("view.pixelValues", p, "show") {
                Ok(show) => show,
                Err(e) => return Some(Err(e)),
            };
            let format = match p.get("format").filter(|v| !v.is_null()).map(|f| serde_json::from_value(f.clone())) {
                None => None,
                Some(Ok(f)) => Some(f),
                Some(Err(_)) => return Some(Err("view.pixelValues: `format` must be one of rgb, rgbPercent, hsl, hsb, lab".to_string())),
            };
            let show = show.unwrap_or(if format.is_none() { !app.ui.pixel_values } else { app.ui.pixel_values });
            if let Some(f) = format {
                app.ui.pixel_format = f;
            }
            app.ui.pixel_values = show;
            Ok(json!({"show": show, "format": app.ui.pixel_format}))
        }
        "view.pixelPins" => crate::pixel_pins::command(app, p),
        "view.vectorscope" => vectorscope_command(app, p),
        "view.waveform" => waveform_command(app, p),
        "view.scopeFront" => scope_front_command(app, p),
        "view.scopePlace" => scope_place_command(app, p),
        "view.maskEffects" => bool_param(id, p, "show").and_then(|show| {
            let photo = app.mask_preview_photo().ok_or("view.maskEffects needs a photo with masks in the Masking panel")?;
            let hidden = app.mask_effects_hidden();
            let show = show.unwrap_or(hidden);
            if show == hidden {
                app.ui.masks_hidden = (!show).then(|| (photo.id, photo.develop.clone()));
                app.toast(ctx, crate::i18n::tr(if show { "Mask adjustments shown" } else { "Mask adjustments hidden for preview" }));
            }
            Ok(json!({"show": show}))
        }),
        "view.maskOverlay" => {
            // O shows or hides what is on screen now: an overlay that showed by itself (a mask
            // without settings yet) is hidden for that mask
            let selected = app.session.active().and_then(|id| app.session.develop_of(id)).and_then(|d| {
                app.session
                    .active_mask
                    .and_then(|mid| d.masks.iter().find(|m| m.id == mid).map(|m| (mid, crate::panels::detail::overlay_shown(app, m))))
            });
            let shown = selected.is_some_and(|s| s.1) || (selected.is_none() && app.ui.mask_overlay);
            let show = p.get("show").and_then(Value::as_bool).unwrap_or(!shown);
            app.ui.mask_overlay = show;
            let photo = app.session.active();
            if let Some(key) = selected.and_then(|s| photo.map(|p| (p, s.0))) {
                // each hidden mask stays hidden until O shows it again (not until another is hidden)
                app.ui.mask_overlay_hidden.retain(|k| *k != key);
                if !show {
                    app.ui.mask_overlay_hidden.push(key);
                }
            }
            Ok(json!({"maskOverlay": show}))
        }
        "view.maskOverlayAll" => {
            app.ui.mask_overlay_all = !app.ui.mask_overlay_all;
            Ok(json!({"maskOverlayAll": app.ui.mask_overlay_all}))
        }
        "view.maskOverlayMode" => {
            use lightcraft_engine::pipeline::MaskView;
            let cur = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
            let next = match p.get("mode").and_then(Value::as_str) {
                Some(m) => match MaskView::parse(m) {
                    Some(v) => v,
                    None => {
                        let names: Vec<&str> = MaskView::ALL.iter().map(|v| v.name()).collect();
                        return Some(Err(format!("view.maskOverlayMode: unknown mode `{m}` ({})", names.join("|"))));
                    }
                },
                None => cur.next(),
            };
            app.ui.mask_overlay_mode = next.name().into();
            app.ui.mask_overlay = true;
            app.toast(ctx, next.label());
            Ok(json!({"mode": next.name()}))
        }
        _ => return None,
    };
    Some(r)
}

/// Part 6 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_6(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "view.maskOverlayColor" => {
            // no params: the next of the panel's swatch colours, the custom one after the presets
            if p.get("color").is_none() && p.get("opacity").is_none() {
                let mut all = crate::panels::masking::OVERLAY_COLORS.to_vec();
                all.extend(app.ui.overlay_custom_color());
                let i = all.iter().position(|c| *c == app.ui.mask_overlay_color).map_or(0, |i| i + 1);
                if let Some(next) = all.get(i).or_else(|| all.first()) {
                    app.ui.set_overlay_color(*next);
                }
            }
            if let Some(c) = p.get("color") {
                match parse_rgb(c) {
                    Some(rgb) => app.ui.set_overlay_color(rgb),
                    None => return Some(Err("view.maskOverlayColor: `color` is \"#rrggbb\" or [r, g, b]".into())),
                }
            }
            if let Some(o) = p.get("opacity").and_then(Value::as_f64) {
                app.ui.mask_overlay_opacity = o.clamp(0.0, 100.0) as f32;
            }
            let [r, g, b] = app.ui.mask_overlay_color;
            Ok(json!({"color": format!("#{r:02x}{g:02x}{b:02x}"), "opacity": app.ui.mask_overlay_opacity}))
        }
        "brush.smaller" | "brush.larger" | "brush.featherLess" | "brush.featherMore" => {
            let (k, df) = match id {
                "brush.smaller" => (1.0 / 1.2, 0.0),
                "brush.larger" => (1.2, 0.0),
                "brush.featherLess" => (1.0, -10.0),
                _ => (1.0, 10.0),
            };
            Ok(adjust_brush(app, k, df))
        }
        "view.maskPins" => {
            app.ui.mask_pins = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.mask_pins);
            Ok(json!({"maskPins": app.ui.mask_pins}))
        }
        "view.infoSelectedPhotos" => {
            // {on?}; no params toggles. On: the Info panel shows what the selected photos share.
            let on = match p.get("on") {
                None | Some(Value::Null) => !app.ui.settings.info_selected_photos,
                Some(Value::Bool(on)) => *on,
                Some(v) => return Some(Err(format!("view.infoSelectedPhotos: `on` must be true or false, not {v}"))),
            };
            app.ui.settings.info_selected_photos = on;
            Ok(json!({"on": on}))
        }
        "view.toolOverlay" => {
            use crate::state::ToolOverlay;
            let mode = match p.get("mode") {
                None | Some(Value::Null) => app.ui.tool_overlay.next(),
                Some(v) => match v.as_str().and_then(ToolOverlay::parse) {
                    Some(m) => m,
                    None => return Some(Err(format!("view.toolOverlay: unknown mode {v} (auto|always|selected|never)"))),
                },
            };
            app.ui.tool_overlay = mode;
            app.toast(ctx, tool_overlay_toast(mode));
            Ok(json!({"mode": mode.name()}))
        }
        "view.visualizeSpots" => {
            // like Lightroom's A: opens the Remove tool with the view on, or toggles it there
            if app.ui.right == RightPanel::Remove {
                app.ui.visualize_spots = !app.ui.visualize_spots;
            } else {
                app.ui.right = RightPanel::Remove;
                app.ui.visualize_spots = true;
                remove_brush(app);
            }
            Ok(Value::Null)
        }
        // A under the Crop panel: the aspect lock (the panel's button runs the same toggle)
        "crop.lockAspect" => app.run("crop.aspect", json!({"aspect": "toggle"})),
        "view.cropOverlay" => {
            use crate::state::CropOverlay::*;
            app.ui.crop_overlay = match app.ui.crop_overlay {
                Thirds => Grid,
                Grid => Golden,
                Golden => Diagonal,
                Diagonal => Triangle,
                Triangle => Spiral,
                Spiral => None,
                None => Thirds,
            };
            Ok(json!({"overlay": app.ui.crop_overlay}))
        }
        "view.cropOverlayOrientation" => {
            app.ui.crop_overlay_orient = (app.ui.crop_overlay_orient + 1) % 4;
            Ok(json!({"orientation": app.ui.crop_overlay_orient}))
        }
        "local.addRoot" => {
            // a folder kept in Local's sidebar (saved with the UI state); nothing on disk changes
            let Some(path) = p.get("path").and_then(Value::as_str) else { return Some(Err("local.addRoot needs a path".into())) };
            let abs = std::path::absolute(path).map(|a| a.to_string_lossy().trim_end_matches(['/', '\\']).to_string()).unwrap_or(path.into());
            let abs = if abs.is_empty() { path.to_string() } else { abs };
            if !std::path::Path::new(&abs).is_dir() {
                return Some(Err(format!("{path}: not a folder")));
            }
            use crate::panels::left::same_folder;
            if !app.ui.local_roots.iter().any(|r| same_folder(r, &abs)) {
                app.ui.local_roots.push(abs.clone());
            }
            app.ui.hidden_locations.retain(|h| !same_folder(h, &abs));
            Ok(json!({"roots": app.ui.local_roots}))
        }
        "local.hide" => match p.get("path").and_then(Value::as_str) {
            Some(path) => {
                if !app.ui.hidden_locations.iter().any(|h| crate::panels::left::same_folder(h, path)) {
                    app.ui.hidden_locations.push(path.to_string());
                }
                Ok(json!({"hidden": app.ui.hidden_locations}))
            }
            None => Err("local.hide needs a path".into()),
        },
        _ => return None,
    };
    Some(r)
}

/// Part 7 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_7(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "local.restoreHidden" => {
            // one path, or (no path) every hidden location
            match p.get("path").and_then(Value::as_str) {
                Some(path) => app.ui.hidden_locations.retain(|h| !crate::panels::left::same_folder(h, path)),
                None => app.ui.hidden_locations.clear(),
            }
            Ok(json!({"hidden": app.ui.hidden_locations}))
        }
        "view.soloSections" => bool_param(id, p, "on").map(|on| {
            app.ui.set_single_panel(on.unwrap_or(!app.ui.single_panel));
            json!({"soloSections": app.ui.single_panel})
        }),
        "view.timeline" => {
            use lightcraft_catalog::GroupBy;
            let by = match p.get("by") {
                None | Some(Value::Null) => None,
                Some(value) => match value.as_str().and_then(GroupBy::parse) {
                    Some(by @ (GroupBy::Year | GroupBy::Month | GroupBy::Day | GroupBy::Auto)) => Some(by),
                    _ => return Some(Err("view.timeline: by must be auto, year, month or day".into())),
                },
            };
            bool_param(id, p, "on").map(|on| {
                let open = on.unwrap_or(by.is_some() || !app.ui.filter_bar || app.ui.timeline.is_none());
                if open {
                    if app.ui.fullscreen {
                        crate::panels::slideshow::end(app);
                    }
                    app.ui.filter_bar = true;
                    app.ui.timeline = Some(by.or(app.ui.timeline).unwrap_or(GroupBy::Auto));
                    if !app.ui.view.is_grid() {
                        app.ui.view = app.ui.grid();
                    }
                } else {
                    app.ui.timeline = None;
                    app.caches.timeline = None;
                }
                json!({"on":open,"by":app.ui.timeline})
            })
        }
        "view.syncMode" => crate::sync::set_mode(app, p),
        "view.filterBar" => {
            app.ui.filter_bar = !app.ui.filter_bar;
            if app.ui.filter_bar && !app.ui.view.is_grid() {
                app.ui.view = app.ui.grid();
            }
            Ok(json!({"filterBar": app.ui.filter_bar}))
        }
        "panel.edit" => panel(app, ctx, RightPanel::Edit, "Edit"),
        "panel.profiles" => {
            // toggles between the profile browser and the Edit panel it belongs to
            app.ui.right = if app.ui.right == RightPanel::Profiles && crate::docking::exposed(app, crate::docking::Panel::Tools) {
                RightPanel::Edit
            } else {
                RightPanel::Profiles
            };
            if !matches!(app.ui.view, ViewMode::Detail) {
                app.ui.view = ViewMode::Detail;
            }
            Ok(json!({"open": app.ui.right == RightPanel::Profiles}))
        }
        "panel.crop" => panel(app, ctx, RightPanel::Crop, "Crop, Rotate, Geometry"),
        "panel.remove" => {
            let shown = panel(app, ctx, RightPanel::Remove, "Remove");
            if shown.is_ok() {
                remove_brush(app);
            }
            shown
        }
        "panel.masking" => panel(app, ctx, RightPanel::Masking, "Masking"),
        "panel.redeye" => panel(app, ctx, RightPanel::RedEye, "Red Eye"),
        "panel.negative" => panel(app, ctx, RightPanel::Negative, "Convert Negative"),
        "photo.convertNegative" => {
            if app.session.active().is_none() {
                return Some(Err("no photo selected".into()));
            }
            // (a targeted-adjustment drag in progress is finished first: its release would never be
            // seen once its tool is put away, and the conversion's edits would join its undo step)
            if matches!(app.gesture, Some(crate::panels::detail::Gesture::Targeted { .. })) {
                app.gesture = None;
            }
            app.end_drag();
            // switched on and shown (its section's eye is on), and measured when it has no
            // measurement yet (a pasted or old conversion)
            let ready = |photo: lightcraft_catalog::PhotoId| {
                app.session.develop_of(photo).is_some_and(|d| d.negative.enabled && d.section_enabled("negative") && d.negative.measured.is_some())
            };
            // (the selection is converted, each frame measured on its own scan: the ones that are ready are left as they are)
            let selected = app.session.selected();
            let todo: Vec<u64> = selected.iter().filter(|photo| !ready(**photo)).map(|photo| photo.0).collect();
            // (a scan that can't be measured is converted without a measurement: the reason goes on to the result)
            let mut not_measured = None;
            // (several photos are read in the background: the reply says so, and the conversion is not done yet)
            let mut pending = None;
            // (the photos named are the ones converted: the selection can leave out the active photo)
            if !todo.is_empty() {
                match app.run("develop.negative", json!({"photos": todo})) {
                    Ok(v) if v.get("pending").and_then(Value::as_bool) == Some(true) => pending = Some(v),
                    Ok(v) => not_measured = v.get("notMeasured").cloned(),
                    Err(e) => return Some(Err(e)),
                }
            }
            app.ui.right = RightPanel::Negative;
            app.ui.view = ViewMode::Detail;
            // (full-screen preview and a slideshow show only the photo: the panel would not appear)
            if app.ui.slideshow.is_some() {
                crate::panels::slideshow::end(app);
            }
            app.ui.fullscreen = false;
            if !app.ui.tool.starts_with("neg") {
                app.ui.tool.clear();
            }
            if let Some(job) = pending {
                // (what is not measured is toasted when the job ends; `activity.list` shows the job)
                let mut out = json!({"converted": false, "pending": true});
                for key in ["photos", "frames"] {
                    if let Some(v) = job.get(key) {
                        out[key] = v.clone();
                    }
                }
                return Some(Ok(out));
            }
            let mut out = json!({"converted": true});
            if let Some(why) = not_measured {
                out["notMeasured"] = why;
            }
            Ok(out)
        }
        "panel.info" => panel(app, ctx, RightPanel::Info, "Info"),
        "panel.keywords" => panel(app, ctx, RightPanel::Keywords, "Keywords"),
        "panel.addKeywords" => {
            // opens Keywording when it is folded shut; the panel stays open when pressed again
            if app.ui.right != RightPanel::Keywords
                && let Err(e) = panel(app, ctx, RightPanel::Keywords, "Keywords")
            {
                return Some(Err(e));
            }
            app.ui.folded_sections.retain(|s| s != "keywording");
            app.ui.focus_keywords = Some(ctx.cumulative_pass_nr());
            Ok(Value::Null)
        }
        "panel.versions" => panel(app, ctx, RightPanel::Versions, "Versions"),
        "panel.editKeywords" => {
            // the Keywords panel with its Keyword List open; the keyword picked there opens in
            // Edit Keyword Tag (with none picked, no dialog opens)
            if app.ui.right != RightPanel::Keywords
                && let Err(e) = panel(app, ctx, RightPanel::Keywords, "Keywords")
            {
                return Some(Err(e));
            }
            app.ui.folded_sections.retain(|s| s != "keywordList");
            if let Some(k) = app.ui.keyword_list_selected.clone().filter(|k| app.session.catalog.has_keyword(k)) {
                app.ui.dialog = Some(crate::panels::keyword_list::edit_dialog(app, &k));
            }
            Ok(Value::Null)
        }
        "panel.activity" => panel(app, ctx, RightPanel::Activity, "History"),
        "panel.bursts" => panel(app, ctx, RightPanel::Bursts, "Bursts"),
        "panel.presets" => {
            let closing = app.ui.presets && crate::docking::exposed(app, crate::docking::Panel::Presets);
            if closing && workspace_locked(app) {
                return Some(Err(locked_close_error()));
            }
            app.ui.presets = !closing;
            if app.ui.presets && app.ui.view != ViewMode::Detail {
                app.ui.view = ViewMode::Detail;
            }
            Ok(Value::Null)
        }
        "tool.done" => {
            // Return commits a tool panel (crop, remove, red eye, masking): back to the panel before it
            use RightPanel::*;
            if app.ui.dialog.is_none() && matches!(app.ui.right, Crop | Remove | RedEye | Masking | Negative) {
                // (nothing to go back to would close the Tools panel, which a locked workspace keeps)
                if app.ui.refuses_panel_toggle(app.ui.right, true) {
                    return Some(Err(locked_close_error()));
                }
                if app.ui.right == Crop {
                    app.apply_crop_preview();
                }
                app.end_drag();
                app.ui.tool.clear();
                // back to the panel shown before the tool (hidden if it was)
                app.ui.right = app.ui.leave_tool();
            }
            Ok(Value::Null)
        }
        "view.colorMixer" => color_mixer_layout(app, p),
        "panel.close" => {
            if (app.ui.right != RightPanel::None || app.ui.presets) && workspace_locked(app) {
                return Some(Err(locked_close_error()));
            }
            crate::panels::negative::put_selector_away(app);
            app.ui.right = RightPanel::None;
            app.ui.presets = false;
            Ok(Value::Null)
        }
        _ => return None,
    };
    Some(r)
}

/// Part 8 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_8(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        s if s.starts_with("section.") => bool_param(s, p, "solo").and_then(|solo| {
            // only the Edit sections listed above: an unknown one would close the real ones
            if !UI_COMMANDS.iter().any(|c| c.0 == s) {
                return Err(format!("{s}: no such Edit section"));
            }
            let sec = &s["section.".len()..];
            crate::panels::negative::put_selector_away(app);
            if app.ui.right != RightPanel::Edit {
                app.ui.right = RightPanel::Edit;
            }
            if solo == Some(true) {
                app.ui.solo_section(sec);
            } else {
                app.ui.toggle_section(sec);
            }
            Ok(Value::Null)
        }),
        "tool.wbOptions" => {
            // {loupe?, size?, autoDismiss?} sets what is given; replies with all three
            let (loupe, close) = match (bool_param(id, p, "loupe"), bool_param(id, p, "autoDismiss")) {
                (Ok(loupe), Ok(close)) => (loupe, close),
                (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
            };
            let size = match p.get("size") {
                None | Some(Value::Null) => None,
                // a whole number, also as a float such as 25.0, as `develop.wbPick` and `develop.wbSample` read it
                Some(v) => match v
                    .as_u64()
                    .or_else(|| v.as_f64().filter(|f| f.is_finite() && *f >= 0.0 && f.fract() == 0.0 && *f <= u32::MAX as f64).map(|f| f as u64))
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| lightcraft_engine::wb_sample::valid_size(*n))
                {
                    Some(n) => Some(n),
                    None => return Some(Err(format!("{id}: `size` must be an odd whole number from 5 to 101, not {v}"))),
                },
            };
            let settings = &mut app.ui.settings;
            settings.wb_loupe = loupe.unwrap_or(settings.wb_loupe);
            settings.wb_sample_size = size.unwrap_or(settings.wb_sample_size());
            settings.wb_close_after_pick = close.unwrap_or(settings.wb_close_after_pick);
            Ok(json!({"loupe": settings.wb_loupe, "size": settings.wb_sample_size, "autoDismiss": settings.wb_close_after_pick}))
        }
        s if s.starts_with("tool.") => {
            let tool = &s["tool.".len()..];
            // a gradient picked for drawing: a bad `draw` or `op` is refused before anything changes (a held stroke
            // included), and so is an `op` without `draw`, which would place a new mask instead of a component
            let gradient = matches!(tool, "linear" | "radial");
            let draw = match bool_param(s, p, "draw") {
                Ok(draw) => gradient && draw == Some(true),
                Err(e) if gradient => return Some(Err(e)),
                Err(_) => false,
            };
            let draw_op = match p.get("op") {
                _ if !gradient => None,
                None | Some(Value::Null) => None,
                Some(_) if !draw => return Some(Err(format!("{s}: `op` needs `draw: true` (mask.addComponent places a component at once)"))),
                Some(Value::String(op)) if matches!(op.as_str(), "add" | "subtract" | "intersect") => Some(op.as_str()),
                Some(other) => return Some(Err(format!("{s}: unknown op {other} (add|subtract|intersect)"))),
            };
            // (and a component with no mask to go into, as `mask.addComponent` refuses it)
            if draw_op.is_some() && app.session.active_mask.is_none() {
                return Some(Err(format!("{s}: no mask selected")));
            }
            // a Brush stroke ends before another tool takes over (its release would go unseen: the next
            // stroke would carry on from it), and before a Brush request that makes a new mask or component
            // (what was painted stays on the mask it was painted on); a live one closes its undo step, so a
            // new mask isn't folded into the "Brush" step
            let creates = p.get("new").and_then(Value::as_bool) == Some(true) || p.get("op").is_some();
            if (tool != "brush" || creates)
                && let Some(crate::panels::detail::Gesture::Brush { live, .. }) = &app.gesture
            {
                let went_live = live.is_some();
                app.gesture = None;
                app.brush_live = None;
                if went_live {
                    let _ = app.run("develop.endInteraction", json!({}));
                }
            }
            match tool {
                "none" => app.ui.tool.clear(),
                "guidedUpright" => {
                    // Crop & Geometry with Guided Upright on, ready to draw guides
                    app.ui.right = RightPanel::Crop;
                    app.ui.view = ViewMode::Detail;
                    let guided = app
                        .session
                        .active()
                        .and_then(|id| app.session.develop_of(id))
                        .is_some_and(|d| d.geometry.upright == lightcraft_develop::Upright::Guided);
                    if !guided && let Err(e) = app.run("geometry.upright", json!({"mode": "guided"})) {
                        return Some(Err(e));
                    }
                    app.ui.tool = "guidedUpright".into();
                }
                "brush" => {
                    // A new mask and Add/Subtract are selection operations, not the brush's
                    // Erase mode. Paint positively into a component with the requested op.
                    let create = if p.get("new").and_then(Value::as_bool) == Some(true) {
                        Some(app.run("mask.add", json!({"kind": "brush"})))
                    } else {
                        p.get("op").map(|op| app.run("mask.addComponent", json!({"kind": "brush", "op": op})))
                    };
                    if let Some(result) = create {
                        if let Err(e) = result {
                            return Some(Err(e));
                        }
                        app.ui.brush_erase = false;
                    }
                    app.ui.right = RightPanel::Masking;
                    app.ui.view = ViewMode::Detail;
                    app.ui.tool = "brush".into();
                }
                // a gradient placed at once, as ever: the result is `mask.add`'s (`activeMask`). No tool is left
                // on (one picked for drawing is put down), so the next Esc isn't spent putting down nothing
                "linear" | "radial" if !draw => {
                    app.ui.right = RightPanel::Masking;
                    app.ui.view = ViewMode::Detail;
                    app.ui.tool.clear();
                    return Some(app.session.execute("mask.add", &json!({"kind": tool})).map_err(|e| e.to_string()));
                }
                "linear" | "radial" => {
                    // {draw: true, op?: add | subtract | intersect}: nothing is made yet; the next drag on the
                    // photo draws a new mask (or, with `op`, a component of the selected one), as in Lightroom
                    // (#2311)
                    // a handle drag still held (automation: the pointer is busy) ends where it is, its own undo
                    // step: the gradient tool takes the photo's drags from now on and never sees its release
                    if matches!(app.gesture, Some(crate::panels::detail::Gesture::MaskHandle { .. })) {
                        app.gesture = None;
                        let _ = app.run("develop.endInteraction", json!({}));
                    }
                    app.ui.right = RightPanel::Masking;
                    app.ui.view = ViewMode::Detail;
                    app.ui.tool = draw_op.map_or_else(|| format!("draw:{tool}"), |op| format!("draw:{tool}:{op}"));
                    ctx.data_mut(|d| d.remove::<egui::Pos2>(crate::panels::detail::gradient_press()));
                    // a press already down (a gradient's key in the middle of a Brush stroke) draws nothing:
                    // the drag that draws starts with a press after the pick (and a wait left from an earlier pick
                    // that was put down before its press ended is forgotten)
                    let wait = crate::panels::detail::gradient_wait_release();
                    if ctx.input(|i| i.pointer.any_down()) {
                        ctx.data_mut(|d| d.insert_temp(wait, true));
                    } else {
                        ctx.data_mut(|d| d.remove::<bool>(wait));
                    }
                    app.toast(ctx, crate::i18n::tr("Drag on the photo to draw the gradient · Esc cancels"));
                }
                "wbPicker" => {
                    app.ui.right = RightPanel::Edit;
                    app.ui.view = ViewMode::Detail;
                    app.ui.tool = "wbPicker".into();
                }
                "mixerPicker" => {
                    app.ui.right = RightPanel::Edit;
                    app.ui.view = ViewMode::Detail;
                    app.ui.tool = "mixerPicker".into();
                }
                "negBase" | "negGray" => {
                    // (only a photo that converts in Advanced has the row: a pick elsewhere would switch its conversion on)
                    if !crate::panels::negative::selectors_available(app) {
                        return Some(Err(format!(
                            "tool.{tool}: the active photo's Convert Negative conversion must be on, shown and in Advanced (photo.convertNegative, then develop.negative with advanced)"
                        )));
                    }
                    // (a targeted-adjustment drag in progress is finished first, as for Convert Negative:
                    // the pick would preview inside it and Done would commit both as one step)
                    if matches!(app.gesture, Some(crate::panels::detail::Gesture::Targeted { .. })) {
                        app.gesture = None;
                    }
                    app.end_drag();
                    app.ui.right = RightPanel::Negative;
                    app.ui.view = ViewMode::Detail;
                    // (full-screen preview and a slideshow show only the photo, as for Convert Negative)
                    if app.ui.slideshow.is_some() {
                        crate::panels::slideshow::end(app);
                    }
                    app.ui.fullscreen = false;
                    app.ui.tool = tool.into();
                }
                other => return Some(Err(format!("unknown tool `{other}`"))),
            }
            Ok(Value::Null)
        }
        "dialog.newFolder" => {
            app.ui.dialog = Some(Dialog::NewAlbum {
                name: p.get("name").and_then(Value::as_str).unwrap_or("").into(),
                folder: true,
                parent: parent_param(p),
                include_selected: false,
                ids: None,
            });
            Ok(Value::Null)
        }
        "dialog.newAlbum" => {
            // {name?, parent?, includeSelected? (true), ids? (instead of the selection)}
            let ids = match p.get("ids") {
                None | Some(Value::Null) => None,
                Some(Value::Array(a)) => match a.iter().map(Value::as_u64).collect::<Option<Vec<u64>>>() {
                    Some(ids) => Some(ids),
                    None => return Some(Err("`ids` must be photo ids (whole numbers)".into())),
                },
                Some(_) => return Some(Err("`ids` must be a list of photo ids".into())),
            };
            app.ui.dialog = Some(Dialog::NewAlbum {
                name: p.get("name").and_then(Value::as_str).unwrap_or("").into(),
                folder: false,
                parent: parent_param(p),
                include_selected: p.get("includeSelected").and_then(Value::as_bool).unwrap_or(true),
                ids,
            });
            Ok(Value::Null)
        }
        "dialog.autoStack" => {
            app.ui.dialog = Some(Dialog::AutoStack { gap: p.get("gap").and_then(Value::as_f64).unwrap_or(60.0) as f32 });
            Ok(Value::Null)
        }
        "dialog.allMetadata" => {
            let r = match app.session.execute("photo.allMetadata", p) {
                Ok(r) => r,
                Err(e) => return Some(Err(e.to_string())),
            };
            let title = app.session.active().and_then(|id| app.session.catalog.photo(id)).map(|p| p.file_name.clone()).unwrap_or_default();
            app.ui.dialog = Some(Dialog::AllMetadata { title, rows: r, search: String::new() });
            Ok(Value::Null)
        }
        "dialog.smartAlbum" => dialog_smart_album_command(app, id, p),
        "dialog.newSmartAlbum" => {
            app.ui.dialog = Some(Dialog::NewSmartAlbum { name: p.get("name").and_then(Value::as_str).unwrap_or("").into(), parent: parent_param(p) });
            Ok(Value::Null)
        }
        _ => return None,
    };
    Some(r)
}

/// Part 9 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_9(app: &mut LightcraftApp, _ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "dialog.captureTime" => {
            // a time that doesn't fully read isn't offered as the starting point (`10:0` would read as midnight)
            let time = app
                .session
                .active()
                .and_then(|id| app.session.catalog.photo(id))
                .map(|p| p.date())
                .filter(|d| lightcraft_catalog::dates::shift_iso(d, 0).is_some())
                .map(|d| d.replace('T', " "))
                .unwrap_or_default();
            let mode = p.get("mode").and_then(Value::as_str).unwrap_or("set").to_string();
            app.ui.dialog = Some(Dialog::CaptureTime {
                mode,
                time: time.get(..19).unwrap_or(&time).to_string(),
                days: 0,
                hours: 0,
                minutes: 0,
                zone: 0.0,
                each: false,
            });
            Ok(Value::Null)
        }
        "dialog.labelNames" => {
            let names =
                lightcraft_catalog::ColorLabel::ALL.iter().map(|l| app.session.catalog.custom_label_name(*l).unwrap_or("").to_string()).collect();
            app.ui.dialog = Some(Dialog::LabelNames { names, save_as: String::new() });
            Ok(Value::Null)
        }
        "dialog.trashFiles" => crate::panels::trash_files::open(app, p),
        "dialog.rename" => {
            let template = p.get("template").and_then(Value::as_str).unwrap_or("{name}").to_string();
            app.ui.dialog = Some(Dialog::Rename { template, start: p.get("start").and_then(Value::as_u64).unwrap_or(1) as u32 });
            Ok(Value::Null)
        }
        "dialog.createPreset" => {
            app.ui.dialog = Some(Dialog::create_preset());
            Ok(Value::Null)
        }
        "dialog.pasteSettings" => {
            let groups =
                app.session.copy_groups.iter().filter_map(|g| serde_json::to_value(g).ok().and_then(|v| v.as_str().map(str::to_string))).collect();
            app.ui.dialog = Some(Dialog::PasteSettings { groups });
            Ok(Value::Null)
        }
        "view.focusSearch" => {
            // the search field lives in the top bar of the library and detail views alike
            app.ui.focus_search = true;
            Ok(Value::Null)
        }
        "dialog.copySettings" => {
            let groups =
                app.session.copy_groups.iter().filter_map(|g| serde_json::to_value(g).ok().and_then(|v| v.as_str().map(str::to_string))).collect();
            app.ui.dialog = Some(Dialog::CopySettings { groups });
            Ok(Value::Null)
        }
        "dialog.slideshowExport" => {
            let format = match p.get("format").and_then(Value::as_str) {
                Some("jpeg") => lightcraft_engine::slideshow_export::Format::Jpeg,
                Some("video") => lightcraft_engine::slideshow_export::Format::Video,
                _ => lightcraft_engine::slideshow_export::Format::Pdf,
            };
            app.ui.dialog = Some(Dialog::SlideshowExport { settings: lightcraft_engine::slideshow_export::ExportSettings::for_format(format) });
            Ok(Value::Null)
        }
        "app.slideshowExport" => crate::slideshow_export::start(app, id, p),
        "dialog.contactSheet" => {
            app.ui.dialog = Some(Dialog::ContactSheet { options: lightcraft_engine::contact_sheet::Options::default() });
            Ok(Value::Null)
        }
        "dialog.print" => {
            app.ui.print = Default::default();
            app.ui.dialog = Some(Dialog::Print);
            Ok(Value::Null)
        }
        "app.print" => {
            if let Some(why) = crate::export_task::export_busy(app) {
                return Some(Err(why.into()));
            }
            let mut params = p.clone();
            if p.get("path").is_none() {
                let req = PickRequest::save("Print to PDF", "PDF", &["pdf"], "Print.pdf");
                let paths = match crate::pick::ask(app, id, p, "path", req, |_| None) {
                    Picked::Now(paths) => paths,
                    Picked::Later => return Some(Ok(Value::Null)),
                    Picked::Unavailable | Picked::Failed(_) => return Some(Err("no save dialog on this platform; supply path".into())),
                };
                let Some(path) = paths.first() else { return Some(Ok(Value::Null)) };
                params["path"] = json!(path);
            }
            crate::export_task::start_print(app, &params)
        }
        "app.contactSheet" => {
            if let Some(why) = crate::export_task::export_busy(app) {
                return Some(Err(why.into()));
            }
            let mut params = p.clone();
            if p.get("path").is_none() {
                let req = PickRequest::save("Contact Sheet PDF", "PDF", &["pdf"], "Contact Sheet.pdf");
                let paths = match crate::pick::ask(app, id, p, "path", req, |_| None) {
                    Picked::Now(paths) => paths,
                    Picked::Later => return Some(Ok(Value::Null)),
                    Picked::Unavailable | Picked::Failed(_) => return Some(Err("no save dialog on this platform; supply path".into())),
                };
                let Some(path) = paths.first() else { return Some(Ok(Value::Null)) };
                params["path"] = json!(path);
            }
            crate::export_task::start_contact_sheet(app, &params)
        }
        _ => return None,
    };
    Some(r)
}

fn previous_export_folder(prev: &Value) -> Option<&str> {
    use lightcraft_engine::export::{DestinationMode, ExportOptions};

    // Only a native export to a specific folder needs the saved path to still exist.
    if cfg!(target_arch = "wasm32") || ExportOptions::from_json(prev).destination_mode != DestinationMode::SpecificFolder {
        return None;
    }
    prev.get("dir").and_then(Value::as_str).map(str::trim).filter(|dir| !dir.is_empty())
}

fn check_export_folder(dir: &str) -> Result<bool, String> {
    export_folder_is_missing(std::fs::metadata(dir).map(|metadata| metadata.is_dir())).map_err(|err| format!("{dir}: {err}"))
}

fn export_folder_is_missing(directory: std::io::Result<bool>) -> std::io::Result<bool> {
    use std::io::ErrorKind;
    match directory {
        Ok(true) => Ok(false),
        Ok(false) => Err(ErrorKind::NotADirectory.into()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(true),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod export_folder_tests {
    use super::export_folder_is_missing;
    use std::io::{Error, ErrorKind};

    #[test]
    fn only_a_missing_export_folder_requires_replacement() {
        assert!(export_folder_is_missing(Err(ErrorKind::NotFound.into())).unwrap());
        assert!(!export_folder_is_missing(Ok(true)).unwrap());
        assert_eq!(export_folder_is_missing(Ok(false)).unwrap_err().kind(), ErrorKind::NotADirectory);

        let err = export_folder_is_missing(Err(Error::new(ErrorKind::PermissionDenied, "permission to inspect the folder was denied"))).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert_eq!(err.to_string(), "permission to inspect the folder was denied");
    }
}

fn open_export_dialog(app: &mut LightcraftApp, prev: &Value, dir: String, photos: Option<(u64, Vec<lightcraft_catalog::PhotoId>)>) {
    // Stored settings: a depth the format lacks (saved before #1952) opens at the format's own.
    let mut opts = lightcraft_engine::export::ExportOptions::from_json(&lightcraft_engine::export::ExportOptions::known_keys_only(prev));
    // The dialog has no rights field, so a previous automation override must stay out of it.
    opts.rights = None;
    // No previous export: 2048 px long edge. A previous full-size export keeps full size.
    let full_size = opts.resize.is_none() && lightcraft_engine::export::ExportOptions::has_size_param(prev);
    let resize = opts.resize.unwrap_or_default();
    let limit_kb = prev.get("limitKb").and_then(Value::as_u64).unwrap_or(0) as u32;
    app.ui.dialog = Some(Dialog::Export { opts, full_size, resize, preset_name: String::new(), limit_kb, dir, photos });
}

/// Part 10 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_10(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "dialog.export" => {
            let prev = app.session.last_export.clone().unwrap_or_default();
            let dir = prev.get("dir").and_then(Value::as_str).map(str::to_string).unwrap_or_else(crate::control::default_export_dir);
            open_export_dialog(app, &prev, dir, None);
            Ok(Value::Null)
        }
        "merge.hdrLast" => crate::merge::start_last(app, "merge.hdr"),
        "merge.hdrBatch" => crate::merge::start_batch(app, p),
        "merge.panoramaLast" => crate::merge::start_last(app, "merge.panorama"),
        "merge.hdrPanoramaLast" => crate::merge::start_last(app, "merge.hdrPanorama"),
        "dialog.mergeHdr" => crate::merge::open(app, "merge.hdr"),
        "dialog.faceModel" => {
            let path = match p.get("path").and_then(Value::as_str) {
                Some(x) => Some(x.to_string()),
                None => app.services.pick_model_file.as_mut().and_then(|f| f().into_iter().next()),
            };
            match path {
                Some(path) => crate::panels::faces::open_dialog(app, &path),
                None => Ok(Value::Null),
            }
        }
        "dialog.mergePanorama" => crate::merge::open(app, "merge.panorama"),
        "dialog.mergeHdrPanorama" => crate::merge::open(app, "merge.hdrPanorama"),
        "app.openSamModelFolder" => crate::panels::dialogs::show_model_folder(app),
        "app.about" => {
            app.ui.dialog = Some(Dialog::About);
            Ok(Value::Null)
        }
        "app.checkForUpdates" => crate::updates_ui::check(app),
        "photo.editInPhotoCraft" => edit_in(app, ctx, p, true),
        "photo.editInExternal" => edit_in(app, ctx, p, false),
        "photo.openOriginalInExternal" => open_original_in(app, ctx, p),
        "dialog.cull" => {
            let (burst_gap, similarity) = app.ui.cull_burst.unwrap_or((10.0, 0.93));
            app.ui.dialog = Some(Dialog::Cull {
                reject_below: 0.0,
                pick_best: true,
                stack_groups: app.ui.cull_stack,
                burst_gap,
                similarity,
                reset_bursts: false,
            });
            Ok(Value::Null)
        }
        "app.whatsNew" => {
            app.ui.dialog = Some(Dialog::WhatsNew);
            Ok(json!({"text": crate::panels::dialogs::WHATS_NEW}))
        }
        "app.systemInfo" => app_system_info_command(app, p),
        "app.reportBug" => crate::bug_report::command(app, p),
        "app.shortcuts" => {
            app.ui.dialog = Some(Dialog::Shortcuts);
            Ok(Value::Null)
        }
        "app.setShortcut" => crate::shortcuts::set_shortcut(app, p),
        "app.resetShortcuts" => {
            app.ui.settings.keymap.clear();
            Ok(Value::Null)
        }
        "library.browse" if !cfg!(target_arch = "wasm32") => {
            if crate::lightroom_import::is_running(app) {
                return Some(Err("finish Lightroom catalog import before browsing folders".into()));
            }
            // listed and read in the background (see `import::browse`)
            let path = p.get("path").and_then(Value::as_str)?;
            crate::import::browse(app, path, p.get("subfolders").and_then(Value::as_bool))
        }
        "file.addPhotos" => {
            if crate::lightroom_import::is_running(app) {
                return Some(Err("finish Lightroom catalog import before adding photos".into()));
            }
            let paths = match p.get("paths").and_then(Value::as_array) {
                Some(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                None => {
                    let req = PickRequest::files(None, crate::i18n::tr("Photos"), lightcraft_engine::import::EXTENSIONS);
                    match crate::pick::ask(app, id, p, "paths", req, |s| s.pick_files.as_mut().map(|f| f())) {
                        Picked::Now(paths) => paths,
                        Picked::Later | Picked::Unavailable | Picked::Failed(_) => return Some(Ok(Value::Null)),
                    }
                }
            };
            if paths.is_empty() {
                return Some(Ok(Value::Null));
            }
            // review first: the import dialog lists what was found
            let r = crate::import::open(app, paths);
            import_into_album(app, p, r)
        }
        "file.importLightroom" => {
            // the browser build can't import a catalog at all, path or not: say that, not "no dialog"
            if cfg!(target_arch = "wasm32") {
                return Some(Err(crate::lightroom_import::UNSUPPORTED_IN_BROWSER.into()));
            }
            // where the catalog goes (#2672): checked before a file dialog opens
            let req = match crate::lightroom_destination::Request::parse(p) {
                Ok(req) => req,
                Err(e) => return Some(Err(e)),
            };
            // `paths` (or several chosen in the dialog): imported one after another into the library the first one
            // goes into, so two catalogs merge into one library
            // (the whole list is checked first: one bad entry refuses the command, it is not skipped)
            let listed = match lightroom_catalog_paths(p) {
                Ok(listed) => listed,
                Err(e) => return Some(Err(e)),
            };
            let paths: Vec<String> = match (listed, p.get("path").and_then(Value::as_str)) {
                (Some(list), _) => list,
                (None, Some(path)) => vec![path.to_string()],
                (None, None) => {
                    let req = PickRequest::files(
                        Some(crate::i18n::tr("Import Lightroom Catalog").into()),
                        crate::i18n::tr("Lightroom Classic Catalog"),
                        &["lrcat", "zip"],
                    );
                    // (the dialog's answer comes back under `paths`: a list; a catalog dialog that opened and
                    // was cancelled answers an empty list, so it stays quiet even after the background one failed)
                    match crate::pick::ask(app, id, p, "paths", req, |s| s.pick_lightroom_catalog.as_mut().map(|f| f().into_iter().collect())) {
                        Picked::Now(v) => v,
                        Picked::Failed(e) => return Some(Err(format!("the file dialog couldn't open: {e}"))),
                        Picked::Unavailable => return Some(Err(NO_FILE_DIALOG.into())),
                        Picked::Later => Vec::new(),
                    }
                }
            };
            match paths.split_first() {
                Some((first, rest)) => crate::lightroom_import::import_batch(app, first, rest, &req),
                None => Ok(Value::Null),
            }
        }
        // the Immich browser (native only — the client crate does not exist in the web build)
        #[cfg(not(target_arch = "wasm32"))]
        "file.importImmich" => crate::immich::open(app, p),
        #[cfg(target_arch = "wasm32")]
        "file.importImmich" => Err("Import from Photo Server is not available in the browser build".into()),
        _ => return None,
    };
    Some(r)
}

/// The preset export dialog's title, after the menu item that opened it: a group's Export Group…
/// names the group as the panel shows it (a stock group's name in the UI language).
fn export_presets_title(app: &LightcraftApp, group: Option<&str>) -> String {
    match group {
        Some(g) => {
            let builtin = app.session.presets.iter().any(|p| p.builtin && p.group == g);
            crate::i18n::tr_format!("Export Group “{name}”", name = crate::i18n::builtin_label(g, builtin))
        }
        None => crate::i18n::tr_ctx(crate::i18n::DEVELOP_PRESETS_CONTEXT, "Export Presets").to_string(),
    }
}

/// The catalogs `file.importLightroom` names in `paths`: `None` when it is absent (or null), else every entry as
/// text. A value that isn't a list, or a list with an entry that isn't text, is an error, so no catalog is dropped
/// without the caller hearing of it.
fn lightroom_catalog_paths(p: &Value) -> Result<Option<Vec<String>>, String> {
    match p.get("paths") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(list)) => list
            .iter()
            .enumerate()
            .map(|(i, v)| v.as_str().map(str::to_string).ok_or_else(|| format!("file.importLightroom: `paths[{i}]` must be a string, not {v}")))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(v) => Err(format!("file.importLightroom: `paths` must be a list of strings, not {v}")),
    }
}

/// Part 11 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_11(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "app.quit" => {
            app.ui.quit = true;
            ctx.request_repaint();
            Ok(Value::Null)
        }
        "dialog.saveMetadataPreset" => {
            // from the active photo's copyright, creator and place
            crate::panels::dialogs::prompt(app, "Save Metadata Preset", "Preset name", "", "metadata.savePreset", json!({}), "name");
            Ok(Value::Null)
        }
        "dialog.keywordShortcut" => {
            let now = app.session.catalog.keyword_shortcut().join(", ");
            crate::panels::dialogs::prompt(app, "Set Keyword Shortcut", "Separated by commas", &now, "keyword.setShortcut", json!({}), "keywords");
            Ok(Value::Null)
        }
        "file.findMissing" => file_find_missing_command(app, id, p),
        "file.findMissingOnOtherDrives" => file_find_missing_on_other_drives_command(app, p),
        "photo.tagFromTracklog" => photo_tag_from_tracklog_command(app, ctx, id, p),
        "photo.locate" => photo_locate_command(app, p),
        "file.addFromDevice" => {
            // a camera that doesn't mount as a disk: fetch its new photos, then review them
            let album = p.get("album").and_then(Value::as_u64);
            if let Some(camera) = p.get("camera").and_then(Value::as_str) {
                let name = p.get("name").and_then(Value::as_str).unwrap_or_default();
                return Some(crate::camera_import::start(app, camera, name, album));
            }
            // a camera / card: review its DCIM folder, copying into the library by default
            let path = match p.get("path").and_then(Value::as_str) {
                Some(x) => x.to_string(),
                None => match lightcraft_engine::devices::devices_now().into_iter().next() {
                    Some(lightcraft_engine::devices::Device { camera: Some(id), name, .. }) => {
                        return Some(crate::camera_import::start(app, &id, &name, album));
                    }
                    Some(d) => d.path,
                    None => return Some(Err("no camera or memory card found".into())),
                },
            };
            let r = crate::import::open(app, vec![path]);
            // only the scan just started (an error means another scan is running)
            if r.is_ok()
                && let Some(t) = &mut app.scan
            {
                t.copy = true;
            }
            import_into_album(app, p, r)
        }
        "file.addFolder" => {
            // a folder (searched recursively) into the import review
            let path = match p.get("path").and_then(Value::as_str) {
                Some(x) => Some(x.to_string()),
                None => match ask_folder(app, id, p, "path", "Import from Folder…") {
                    Ok(path) => path,
                    Err(e) => return Some(Err(e)),
                },
            };
            match path {
                Some(path) => {
                    let r = crate::import::open(app, vec![path]);
                    import_into_album(app, p, r)
                }
                None => Ok(Value::Null),
            }
        }
        "file.importPresets" => file_import_presets_command(app, ctx, id, p),
        "file.importProfiles" => file_import_profiles_command(app, ctx, id, p),
        "file.importKeywords" => file_import_keywords_command(app, ctx, id, p),
        "file.exportKeywords" => file_export_keywords_command(app, ctx, id, p),
        "dialog.saveMaskEffect" => {
            if app.session.active_mask.is_none() {
                return Some(Err("select a mask first".into()));
            }
            crate::panels::mask_effects::open_save(app);
            Ok(Value::Null)
        }
        "dialog.manageMaskEffects" => {
            crate::panels::mask_effects::open_manage(app);
            Ok(Value::Null)
        }
        "file.exportMaskEffects" => file_export_mask_effects_command(app, ctx, id, p),
        "file.exportPresets" => {
            let group = p.get("group").and_then(Value::as_str).map(str::to_string);
            let path = match p.get("path").and_then(Value::as_str) {
                Some(x) => Some(x.to_string()),
                None => {
                    let name = format!("{}.lcpreset", group.as_deref().unwrap_or("LightCraft Presets"));
                    let req = PickRequest::save(
                        export_presets_title(app, group.as_deref()),
                        crate::i18n::tr("LightCraft Preset"),
                        &["lcpreset"],
                        name.clone(),
                    );
                    match crate::pick::ask(app, id, p, "path", req, |s| s.save_preset_file.as_mut().map(|f| f(&name).into_iter().collect())) {
                        Picked::Now(v) => v.into_iter().next(),
                        Picked::Later => return Some(Ok(Value::Null)),
                        Picked::Unavailable | Picked::Failed(_) => return Some(Err("no file dialog on this platform".into())),
                    }
                }
            };
            let Some(path) = path else { return Some(Ok(Value::Null)) };
            let mut params = json!({"path": path});
            if let Some(g) = group {
                params["group"] = json!(g);
            }
            if let Some(ids) = p.get("ids") {
                params["ids"] = ids.clone();
            }
            let r = app.session.execute("preset.export", &params).map_err(|e| e.to_string());
            if let Ok(v) = &r {
                app.toast(ctx, crate::i18n::tr_format!("Exported {} preset{}", v["count"], if v["count"] == 1 { "" } else { "s" }));
            }
            r
        }
        "file.importCurvePresets" => file_import_curve_presets_command(app, ctx, id, p),
        _ => return None,
    };
    Some(r)
}

/// Part 12 of 12 of the UI commands; `None` means the id is not one of this part's.
fn ui_commands_12(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Option<Result<Value, String>> {
    let r: Result<Value, String> = match id {
        "file.exportCurvePresets" => file_export_curve_presets_command(app, ctx, id, p),
        "app.export" => export_and_warn(app, ctx, p),
        "app.copyPhoto" => crate::export_task::copy_photo(app, p),
        "app.showInFinder" => show_in_finder(app, p),
        "app.showInFolders" => show_in_folders(app, ctx, p.get("id").and_then(Value::as_u64).map(lightcraft_catalog::PhotoId)),
        "app.openLogFolder" => open_log_folder(app),
        "app.discord" | "app.website" | "app.github" | "app.artcraft" | "app.help" | "app.feedback" => {
            let url = crate::links::url_of(id).unwrap_or(crate::links::WEBSITE);
            crate::links::open(app, url)
        }
        "app.exportPrevious" => match app.session.last_export.clone() {
            Some(prev) => export_previous(app, ctx, prev),
            None => Err("nothing exported yet — use Export…".into()),
        },
        _ => return None,
    };
    Some(r)
}

fn export_previous(app: &mut LightcraftApp, ctx: &egui::Context, previous: Value) -> Result<Value, String> {
    let params = lightcraft_engine::export::ExportOptions::known_keys_only(&previous);
    let Some(dir) = previous_export_folder(&previous).map(str::to_owned) else { return export_and_warn(app, ctx, &params) };
    let library = app.session.library_generation();
    let photos = crate::control::export_selection(app);
    if photos.is_empty() {
        return Err("no photo selected".into());
    }
    if app.headless_host {
        return finish_export_previous(app, ctx, &previous, params, check_export_folder(&dir)?, Some((library, photos)));
    }

    const TASK: &str = "Checking previous export folder";
    if app.tasks.is_running(TASK) {
        return Err(crate::i18n::tr("The previous export folder is already being checked. Try again when the check finishes.").to_string());
    }
    // a control request waiting for this command is answered when the check is done, with what the export then
    // gave (its files, the Export dialog it opened, or a background export's acceptance, before its files) or the error
    let reply = app.tasks.reply_later.take();
    crate::tasks::spawn(
        app,
        TASK,
        Some("export"),
        move || check_export_folder(&dir),
        move |app, ctx, checked| {
            let r = if app.session.library_generation() != library || app.session.last_export.as_ref() != Some(&previous) {
                Err(crate::i18n::tr(
                    "The export settings or library changed while the previous export folder was being checked. Nothing was exported.",
                )
                .to_string())
            } else {
                checked.and_then(|missing| finish_export_previous(app, ctx, &previous, params, missing, Some((library, photos))))
            };
            // the window says it as before, whoever asked
            if let Err(err) = &r {
                app.toast_error(ctx, err.clone());
            }
            // (a caller that stopped waiting is not told)
            if let Some(reply) = reply {
                let _ = reply.send(r.map_or_else(crate::control::failure, crate::control::success));
            }
        },
    )?;
    Ok(json!({"background": true}))
}

fn finish_export_previous(
    app: &mut LightcraftApp,
    ctx: &egui::Context,
    previous: &Value,
    mut params: Value,
    missing: bool,
    photos: Option<(u64, Vec<lightcraft_catalog::PhotoId>)>,
) -> Result<Value, String> {
    if missing {
        if app.ui.dialog.is_some() {
            return Err(crate::i18n::tr(
                "The previous export folder is no longer available. Close the open dialog and choose Export with Previous again.",
            )
            .to_string());
        }
        open_export_dialog(app, previous, String::new(), photos);
        app.toast_error(ctx, crate::i18n::tr("The previous export folder is no longer available. Choose another folder."));
        return Ok(json!({"dialog": "export"}));
    }
    if let Some((_, photos)) = photos {
        params["ids"] = json!(photos.iter().map(|id| id.0).collect::<Vec<_>>());
    }
    export_and_warn(app, ctx, &params)
}

/// Show warnings from a synchronous export. A background export reports them when it finishes.
fn export_and_warn(app: &mut LightcraftApp, ctx: &egui::Context, p: &Value) -> Result<Value, String> {
    let r = crate::control::export_active(app, p)?;
    let files = r.get("files").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let needs_summary = files.iter().any(|f| f.get("error").is_some()) || crate::export_task::loss_note(files).is_some();
    let summary = needs_summary.then(|| crate::export_task::export_summary(files, None, files.len(), false, None));
    let warning = r.get("warning").and_then(Value::as_str).filter(|_| r.get("background").is_none()).map(|w| crate::i18n::tr(w).to_string());
    let notes: Vec<String> = summary.into_iter().chain(warning).collect();
    if !notes.is_empty() {
        app.toast_for(ctx, notes.join(" · "), 15.0);
    }
    Ok(r)
}

/// The `view.back` command.
fn view_back_command(app: &mut LightcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    if app.ui.dialog.is_some() {
        app.ui.dialog = None;
    } else if app.ui.lights_out != crate::state::LightsOut::On {
        app.ui.lights_out = crate::state::LightsOut::On;
    } else if app.ui.keyword_painter.is_some() {
        app.ui.keyword_painter = None;
    } else if app.ui.fullscreen {
        // Through `slideshow::end`: it also releases the held slide textures. Clearing the
        // two fields directly left every rendered slide in the renderer.
        crate::panels::slideshow::end(app);
    } else if !app.ui.tool.is_empty() {
        app.ui.tool.clear();
    } else if app.ui.right == RightPanel::Crop && app.ui.view == ViewMode::Detail {
        // Esc leaves the crop tool (the crop stays), as C does; the next Esc goes back
        panel(app, ctx, RightPanel::Crop, "Crop, Rotate, Geometry")?;
    } else if app.ui.view == ViewMode::People && app.ui.person_page.is_some() {
        app.ui.person_page = None;
    } else if matches!(app.ui.view, ViewMode::Compare | ViewMode::Survey | ViewMode::Reference) {
        app.ui.view = ViewMode::Detail;
    } else if app.ui.view == ViewMode::Detail {
        // a photo opened from a person's page (or the unnamed faces) goes back there, also after stepping to
        // other photos in the loupe. Otherwise return to the last grid.
        match app.ui.person_from.take() {
            Some((name, _)) => {
                app.ui.view = ViewMode::People;
                app.ui.person_page = name;
            }
            _ => app.ui.view = app.ui.grid(),
        }
    }
    Ok(Value::Null)
}

/// The `view.viewOptions` command.
fn view_view_options_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    // `info1` / `info2` set the lines, `briefly` the Info that Show Briefly When Photo Changes
    // shows and `loupeMessages` Show message when loading or rendering photos, for an agent;
    // without any of them the window opens
    let mut info = app.ui.settings.loupe_info;
    let mut set = false;
    // `loupeMessages` sets Show message when loading or rendering photos
    let messages = match p.get("loupeMessages") {
        None => app.ui.settings.loupe_messages,
        Some(v) => match v.as_bool() {
            Some(on) => {
                set = true;
                on
            }
            None => return Err("`loupeMessages`: true|false".into()),
        },
    };
    for (key, lines) in [("info1", &mut info.info1), ("info2", &mut info.info2)] {
        let Some(v) = p.get(key) else { continue };
        match serde_json::from_value(v.clone()) {
            Ok(v) => *lines = v,
            Err(_) => {
                return Err(format!("`{key}`: three of none|fileName|captureDate|dimensions|exposure|camera|lens|cameraAndLens"));
            }
        }
        set = true;
    }
    if let Some(v) = p.get("briefly") {
        match serde_json::from_value(v.clone()) {
            Ok(v) => info.briefly = v,
            Err(_) => return Err("`briefly`: off|basic|exposure (neither, Info 1 or Info 2)".into()),
        }
        set = true;
    }
    if set {
        app.ui.settings.loupe_info = info;
        app.ui.settings.loupe_messages = messages;
    } else {
        app.ui.dialog = Some(Dialog::ViewOptions);
    }
    Ok(json!({"loupeInfo": app.ui.settings.loupe_info, "loupeMessages": app.ui.settings.loupe_messages}))
}

/// The `view.softProof` command.
fn view_soft_proof_command(app: &mut LightcraftApp, _id: &str, p: &Value) -> Result<Value, String> {
    // {on?, space?, profile?: ICC path | null, intent?: perceptual|relative, paperInk?,
    // destWarning?, displayWarning?}; no params toggles
    let has = |k: &str| p.get(k).is_some();
    // (kept apart until nothing can fail any more: a refused call changes nothing)
    let (mut proof, mut device) = (app.ui.proof, app.ui.proof_profile.clone());
    let (mut intent, mut paper_ink) = (app.ui.proof_intent, app.ui.proof_paper_ink);
    if let Some(s) = p.get("space").and_then(Value::as_str) {
        match lightcraft_engine::pipeline::OutputSpace::parse(s) {
            Some(sp) => {
                proof.space = sp;
                // a standard space replaces a device profile (unless one is given too)
                device = None;
            }
            None => return Err(format!("view.softProof: unknown space {s:?} (srgb|displayP3|adobeRgb|proPhoto|rec2020)")),
        }
    }
    if let Some(i) = p.get("intent") {
        match i.as_str().and_then(lightcraft_engine::proof::ProofIntent::parse) {
            Some(i) => intent = i,
            None => return Err("view.softProof: intent must be perceptual or relative".into()),
        }
    }
    if let Some(b) = p.get("paperInk").and_then(Value::as_bool) {
        paper_ink = b;
    }
    let path = match p.get("profile") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) => None,
        Some(_) => return Err("view.softProof: profile must be an ICC file path or null".into()),
        None => device.as_ref().map(|(f, _)| f.clone()),
    };
    match path {
        // read again only for another profile or other options: its file can be gone by the time proofing is switched off
        Some(path) if has("profile") || (intent, paper_ink) != (app.ui.proof_intent, app.ui.proof_paper_ink) => {
            let pp = lightcraft_engine::proof::load(&path, intent, paper_ink).map_err(|e| format!("view.softProof: {e}"))?;
            proof.profile = pp.id;
            device = Some((path, pp.name));
        }
        Some(_) => {}
        None => {
            proof.profile = 0;
            device = None;
        }
    }
    if let Some(b) = p.get("destWarning").and_then(Value::as_bool) {
        proof.dest_warning = b;
    }
    if let Some(b) = p.get("displayWarning").and_then(Value::as_bool) {
        proof.display_warning = b;
    }
    (app.ui.proof, app.ui.proof_profile) = (proof, device);
    (app.ui.proof_intent, app.ui.proof_paper_ink) = (intent, paper_ink);
    app.ui.soft_proof = match p.get("on").and_then(Value::as_bool) {
        Some(b) => b,
        None if ["space", "destWarning", "displayWarning", "profile", "intent", "paperInk"].iter().any(|k| has(k)) => app.ui.soft_proof,
        None => !app.ui.soft_proof,
    };
    if app.ui.soft_proof && !matches!(app.ui.view, ViewMode::Detail | ViewMode::Reference) {
        app.ui.view = ViewMode::Detail;
    }
    let pr = app.ui.proof;
    let profile = app.ui.proof_profile.as_ref().map(|(f, n)| json!({"path": f, "name": n}));
    Ok(json!({"on": app.ui.soft_proof, "space": pr.space, "profile": profile, "intent": app.ui.proof_intent.name(),
        "paperInk": app.ui.proof_paper_ink, "destWarning": pr.dest_warning, "displayWarning": pr.display_warning}))
}

/// The `dialog.smartAlbum` command.
fn dialog_smart_album_command(app: &mut LightcraftApp, _id: &str, p: &Value) -> Result<Value, String> {
    // {id?}: edit that smart album's rules; without: a new one starting at Rating ≥ 3
    let album = p
        .get("id")
        .and_then(Value::as_u64)
        .and_then(|id| app.session.catalog.album(lightcraft_catalog::AlbumId(id)).filter(|a| a.is_smart()).cloned());
    let library = app.session.library_generation();
    let dialog = match album {
        Some(a) => Dialog::smart_rules_from(
            Some(a.id.0),
            a.name.clone(),
            // older rules read as they always matched (RuleSet::upgrade)
            a.smart
                .as_ref()
                .and_then(|f| f.rule_set.clone())
                .map(|mut r| {
                    r.upgrade();
                    r
                })
                .unwrap_or_default(),
            None,
            Some((library, a)),
        ),
        None => Dialog::smart_rules(
            None,
            p.get("name").and_then(Value::as_str).unwrap_or("").into(),
            lightcraft_catalog::RuleSet { rules: vec![crate::panels::rules_editor::new_rule()], ..Default::default() },
            parent_param(p),
        ),
    };
    app.ui.dialog = Some(dialog.asked_in(library));
    Ok(Value::Null)
}

/// The `app.systemInfo` command.
fn app_system_info_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let rows = crate::bug_report::system_rows(app);
    let r = json!(rows.iter().map(|(k, v)| json!({"label": k, "value": v})).collect::<Vec<_>>());
    if p.get("open").and_then(Value::as_bool).unwrap_or(true) {
        app.ui.dialog = Some(Dialog::SystemInfo { rows });
    }
    Ok(r)
}

/// `file.findMissing {within?}`: the folder the search is limited to, if any.
fn find_missing_within(p: &Value) -> Result<Option<String>, String> {
    match p.get("within") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(path)) if !path.is_empty() => Ok(Some(path.clone())),
        Some(Value::String(_)) => Err("file.findMissing: `within` must not be empty".into()),
        Some(value) => Err(format!("file.findMissing: `within` must be a folder path, not {value}")),
    }
}

/// `file.findMissing {timeout?}`: how long `wait` waits for the search (ten minutes when omitted).
fn find_missing_timeout(p: &Value) -> Result<std::time::Duration, String> {
    let n = match p.get("timeout") {
        None | Some(Value::Null) => return Ok(std::time::Duration::from_secs(600)),
        Some(Value::Number(n)) => n,
        Some(other) => return Err(format!("file.findMissing: `timeout` must be a number of seconds, not {other}")),
    };
    let s = n.as_f64().ok_or("file.findMissing: `timeout` must be a number of seconds")?;
    if !s.is_finite() || s < 0.0 {
        return Err("file.findMissing: `timeout` must be a non-negative number of seconds".into());
    }
    std::time::Duration::try_from_secs_f64(s).map_err(|_| "file.findMissing: `timeout` is too large".to_string())
}

/// The toast for a finished search, and the result it leaves for a caller that waits.
fn find_missing_done(app: &mut LightcraftApp, ctx: &egui::Context, plan: Result<lightcraft_engine::cmd::missing::FindPlan, String>, generation: u64) {
    // a plan is for the library it was made in: another one opened meanwhile has other photos under the same ids
    let plan = plan.and_then(|plan| {
        if app.session.library_generation() == generation {
            Ok(plan)
        } else {
            Err(crate::i18n::tr("Another library was opened while Find Missing Photos searched: nothing was relinked").to_string())
        }
    });
    // relinked under the session as it is now: photos relinked meanwhile and files
    // now in use are skipped
    let r = plan.and_then(|plan| app.run("library.findMissing", plan.to_json()));
    match r {
        Ok(v) => {
            let n = v["found"].as_array().map_or(0, Vec::len);
            let left = v["missing"].as_u64().unwrap_or(0);
            let unsure_list = v["ambiguous"].as_array().map(Vec::as_slice).unwrap_or_default();
            let unsure = unsure_list.len();
            // several look-alikes each (a folder's search), or a file that may be the photo but nothing confirms it
            // (another drive's)
            let look_alikes = unsure_list.iter().all(|a| a["candidates"].as_array().is_some_and(|c| c.len() > 1));
            let unsure = if unsure == 0 {
                String::new()
            } else if look_alikes {
                crate::i18n::tr_format!(" ({unsure} with several look-alike files: use Locate)", unsure = unsure)
            } else {
                crate::i18n::tr_format!(" ({unsure} not confirmed: check with Locate)", unsure = unsure)
            };
            let mut message = crate::i18n::tr_format!(
                "Found {n} missing photo{}; {left} still missing{unsure}",
                if n == 1 { "" } else { "s" },
                left = left,
                n = n,
                unsure = unsure
            );
            if v["incomplete"] == true {
                message = format!("{message}. {}", crate::i18n::tr("Part of the folder couldn't be searched."));
            }
            app.toast(ctx, message);
            app.ui.last_find_missing = Some(v.clone());
            app.ui.last_find_missing_result = Some(Ok(v));
        }
        Err(e) => {
            app.toast(ctx, e.clone());
            app.ui.last_find_missing_result = Some(Err(e));
        }
    }
}

/// `plan`, or why nothing of it may be applied: the interaction the call of `command` named with `params` may have ended
/// while the files were searched (issue #7633).
fn in_its_interaction<T>(app: &mut LightcraftApp, command: &str, params: &Value, plan: Result<T, String>) -> Result<T, String> {
    let plan = plan?;
    app.check_interaction(command, params).map_err(|e| e.message)?;
    Ok(plan)
}

/// `library.findMissing {folder}` from the control channel, searched the way the menu searches: the
/// engine's command would hold the UI thread for minutes on a network share.
pub(crate) fn find_missing_for_control(
    app: &mut LightcraftApp,
    folder: String,
    p: &Value,
    reply: std::sync::mpsc::Sender<Value>,
) -> crate::control::Outcome {
    use crate::control::{Outcome, failure, success};
    const LABEL: &str = "Find Missing Photos";
    if searching_for_missing(app) {
        return Outcome::Done(failure("Find Missing Photos is already searching"));
    }
    let candidates = lightcraft_engine::cmd::missing::find_candidates(&app.session);
    let library = app.session.library_generation();
    #[cfg(test)]
    let test_delay = app.ui.find_missing_test_delay;
    let work = move |cancel: &AtomicBool| {
        #[cfg(test)]
        if let Some(d) = test_delay {
            std::thread::sleep(d);
        }
        lightcraft_engine::cmd::missing::plan_find_missing_until(&candidates, &folder, cancel)
    };
    let answer = reply.clone();
    let params = p.clone();
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, plan| {
        let result = if app.session.library_generation() == library {
            let plan = in_its_interaction(app, "library.findMissing", &params, plan);
            find_missing_done(app, ctx, plan, library);
            app.ui.last_find_missing_result.take().unwrap_or_else(|| Err("Find Missing Photos: no result".into()))
        } else {
            Err("Find Missing Photos: another library was opened before the search ended".into())
        };
        // (a caller that gave up waiting has no one to send to; the relink is done all the same)
        let _ = answer.send(match result {
            Ok(v) => success(v),
            Err(e) => failure(e),
        });
    };
    match crate::tasks::spawn_stoppable(app, LABEL, "findMissing", work, Err(search_stopped()), done) {
        Ok(()) => Outcome::Later,
        Err(e) => Outcome::Done(failure(e)),
    }
}

/// The `photo.locate` command: `{id?, path?}`, the active photo without `id`.
fn photo_locate_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    // the photo whose menu was used may be another than the active one
    let id = match p.get("id") {
        None | Some(Value::Null) => app.session.active().ok_or("no photo selected")?,
        Some(v) => lightcraft_catalog::PhotoId(v.as_u64().ok_or("photo.locate: `id` must be a photo id")?),
    };
    if app.session.catalog.photo(id).is_none() {
        return Err(format!("photo.locate: no photo {}", id.0));
    }
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) => Some(x.to_string()),
        None => {
            // one dialog per command: a request for another photo (or library) would be dropped, and its answer
            // would relink the photo the open dialog is for
            if crate::pick::pending_for_another_photo(app, "photo.locate", id.0) {
                return Err(crate::i18n::tr("The file dialog for another photo is still open: close it first").to_string());
            }
            let req = PickRequest::file(crate::i18n::tr("Locate Missing File…"), crate::i18n::tr("Photos"), lightcraft_engine::import::EXTENSIONS);
            // a dialog answered later relinks the photo it was opened for, whichever is active by then
            let mut asked = p.as_object().cloned().unwrap_or_default();
            asked.insert("id".to_string(), json!(id.0));
            match crate::pick::ask(app, "photo.locate", &Value::Object(asked), "path", req, |s| s.pick_files.as_mut().map(|f| f())) {
                Picked::Now(v) => v.into_iter().next(),
                Picked::Later | Picked::Unavailable | Picked::Failed(_) => None,
            }
        }
    };
    match path {
        Some(path) => app.run("photo.relink", json!({"id": id.0, "path": path})),
        None => Ok(Value::Null),
    }
}

/// The `file.findMissing` command.
fn file_find_missing_command(app: &mut LightcraftApp, id: &str, p: &Value) -> Result<Value, String> {
    let within = find_missing_within(p)?;
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let timeout = find_missing_timeout(p)?;
    let title = if within.is_some() { "Locate Missing Files…" } else { "Find Missing Photos…" };
    let folder = match p.get("folder").and_then(Value::as_str) {
        Some(f) => Some(f.to_string()),
        None => ask_folder(app, id, p, "folder", title)?,
    };
    let Some(folder) = folder else { return Ok(Value::Null) };
    spawn_folder_search(app, folder, within, None)?;
    if !wait {
        return Ok(json!({"background": true}));
    }
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    if !crate::tasks::wait_for(app, &ctx, FIND_IN_FOLDER, timeout) {
        return Err("Find Missing Photos: search timed out (search continues in the background)".into());
    }
    app.ui.last_find_missing_result.take().unwrap_or_else(|| Err("Find Missing Photos: worker terminated unexpectedly".into()))
}

/// Find Missing Photos Here of a folder's menu: `file.findMissing {folder}`,
/// with `gone` as the message when the folder is not on disk.
pub(crate) fn find_missing_here(app: &mut LightcraftApp, folder: &str, gone: &str) -> Result<(), String> {
    spawn_folder_search(app, folder.to_string(), None, Some(gone.to_string()))
}

/// The task label of the search in a folder.
const FIND_IN_FOLDER: &str = "Find Missing Photos";

/// Start the search of `folder` for the missing photos (with `within`, only
/// those whose files were in that folder). All of it that touches the disk
/// (checking the folder and every photo's file, walking the folder) runs on a
/// worker thread, since a network share may take long to answer or never do;
/// the relinking happens back on the UI thread, as one undo step. `gone`
/// replaces the error for a folder that is not on disk.
fn spawn_folder_search(app: &mut LightcraftApp, folder: String, within: Option<String>, gone: Option<String>) -> Result<(), String> {
    if searching_for_missing(app) {
        return Err("Find Missing Photos is already searching".into());
    }
    let mut candidates = lightcraft_engine::cmd::missing::find_candidates(&app.session);
    if let Some(within) = within {
        candidates.retain(|candidate| lightcraft_catalog::query::folder_within(&candidate.path, &within));
    }
    #[cfg(test)]
    let test_delay = app.ui.find_missing_test_delay;
    // translated here: the worker thread doesn't know the UI's language
    let unchecked = crate::i18n::tr("This folder couldn't be checked:").to_string();
    let work = move |cancel: &AtomicBool| {
        #[cfg(test)]
        if let Some(d) = test_delay {
            std::thread::sleep(d);
        }
        let plan = lightcraft_engine::cmd::missing::plan_find_missing_until(&candidates, &folder, cancel);
        // Only a search that failed looks again, to tell a folder that is gone from one that couldn't be
        // checked: a search that has nothing to look for never opens the folder for listing.
        let (Some(gone), Err(failed)) = (gone, &plan) else { return plan };
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return plan;
        }
        use std::io::ErrorKind::{NotADirectory, NotFound};
        match std::fs::read_dir(&folder) {
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Err(gone),
            // such as a share that timed out, or no permission to list the folder: it may well be there
            Err(e) => Err(format!("{unchecked} {e}")),
            Ok(_) => Err(failed.clone()),
        }
    };
    app.ui.last_find_missing = None;
    app.ui.last_find_missing_result = None;
    let generation = app.session.library_generation();
    crate::tasks::spawn_stoppable(app, FIND_IN_FOLDER, "findMissing", work, Err(search_stopped()), move |app, ctx, plan| {
        find_missing_done(app, ctx, plan, generation)
    })
}

/// How a search for missing photos ends that was stopped with its ✕.
fn search_stopped() -> String {
    crate::i18n::tr("The search for missing photos was stopped: nothing was relinked").to_string()
}

/// The task label of the search on other drives.
const FIND_ON_OTHER_DRIVES: &str = "Find Missing Photos on Other Drives";

/// Whether a search for missing photos runs, in a folder or on the other drives: one at a time, as both leave
/// their result in the one place a caller that waits reads (`last_find_missing_result`).
fn searching_for_missing(app: &LightcraftApp) -> bool {
    app.tasks.is_running(FIND_IN_FOLDER) || app.tasks.is_running(FIND_ON_OTHER_DRIVES)
}

/// Start the search on other drives for `command`'s `{hash?, paths?}` on a worker thread (`hash` defaulting to
/// `default_hash`); `done` gets the plan back on the UI thread. Refused while a search for missing photos runs, and
/// for malformed parameters.
fn spawn_drive_search(
    app: &mut LightcraftApp,
    command: &str,
    p: &Value,
    default_hash: bool,
    done: impl FnOnce(&mut LightcraftApp, &egui::Context, Result<lightcraft_engine::cmd::missing::FindPlan, String>) + Send + 'static,
) -> Result<(), String> {
    use lightcraft_engine::cmd::missing;
    let verify_hash = missing::hash_param(p, default_hash).map_err(|e| format!("{command}: {e}"))?;
    let only = missing::only_paths(p).map_err(|e| format!("{command}: {e}"))?;
    if searching_for_missing(app) {
        return Err(crate::i18n::tr("Find Missing Photos is already searching").to_string());
    }
    let candidates = missing::find_candidates(&app.session);
    #[cfg(test)]
    let test_delay = app.ui.find_missing_test_delay;
    let work = move |cancel: &AtomicBool| {
        #[cfg(test)]
        if let Some(d) = test_delay {
            std::thread::sleep(d);
        }
        let roots = missing::drive_roots(cancel);
        Ok(missing::plan_other_drives(&candidates, &roots, verify_hash, only.as_ref(), cancel))
    };
    app.ui.last_find_missing = None;
    app.ui.last_find_missing_result = None;
    crate::tasks::spawn_stoppable(app, FIND_ON_OTHER_DRIVES, "findMissing", work, Err(search_stopped()), done)
}

/// The `file.findMissingOnOtherDrives {hash?, paths?, wait?, timeout?}` command: every missing photo (with `paths`,
/// only those at these paths) looked for at the same path on the other drives (`lightcraft_engine::cmd::missing::plan_other_drives`) on a worker thread, and what is
/// found relinked as one undo step. The full content check follows Settings ▸ Missing photos unless `hash` says.
pub(crate) fn file_find_missing_on_other_drives_command(app: &mut LightcraftApp, p: &Value) -> Result<Value, String> {
    let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
    let timeout = find_missing_timeout(p)?;
    let generation = app.session.library_generation();
    let default_hash = app.ui.settings.missing_other_drives_hash;
    spawn_drive_search(app, "file.findMissingOnOtherDrives", p, default_hash, move |app, ctx, plan| find_missing_done(app, ctx, plan, generation))?;
    if !wait {
        return Ok(json!({"background": true}));
    }
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    if !crate::tasks::wait_for(app, &ctx, FIND_ON_OTHER_DRIVES, timeout) {
        return Err(crate::i18n::tr("Find Missing Photos on Other Drives: search timed out (search continues in the background)").to_string());
    }
    app.ui
        .last_find_missing_result
        .take()
        .unwrap_or_else(|| Err(crate::i18n::tr("Find Missing Photos on Other Drives: worker terminated unexpectedly").to_string()))
}

/// `library.findMissingOnOtherDrives {hash?, paths?}` from the control channel, searched the way the menu searches
/// and answered when it is done: the engine's command would hold the UI thread while it probes every drive and
/// reads the files it finds there.
pub(crate) fn find_missing_on_other_drives_for_control(
    app: &mut LightcraftApp,
    p: &Value,
    reply: std::sync::mpsc::Sender<Value>,
) -> crate::control::Outcome {
    use crate::control::{Outcome, failure, success};
    let library = app.session.library_generation();
    let params = p.clone();
    let done = move |app: &mut LightcraftApp, ctx: &egui::Context, plan| {
        let result = if app.session.library_generation() == library {
            let plan = in_its_interaction(app, "library.findMissingOnOtherDrives", &params, plan);
            find_missing_done(app, ctx, plan, library);
            app.ui
                .last_find_missing_result
                .take()
                .unwrap_or_else(|| Err(crate::i18n::tr("Find Missing Photos on Other Drives: no result").to_string()))
        } else {
            Err(crate::i18n::tr("Another library was opened while Find Missing Photos searched: nothing was relinked").to_string())
        };
        // (a caller that gave up waiting has no one to send to; the relink is done all the same)
        let _ = reply.send(match result {
            Ok(v) => success(v),
            Err(e) => failure(e),
        });
    };
    // (the engine command's default: the whole content is compared)
    match spawn_drive_search(app, "library.findMissingOnOtherDrives", p, true, done) {
        Ok(()) => Outcome::Later,
        Err(e) => Outcome::Done(failure(e)),
    }
}

/// The `photo.tagFromTracklog` command.
fn photo_tag_from_tracklog_command(app: &mut LightcraftApp, _ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    // a GPX file → GPS for the selected photos by capture time (one undo step)
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) => Some(x.to_string()),
        None => {
            let req = PickRequest::file(crate::i18n::tr("Auto-Tag from Tracklog"), crate::i18n::tr("GPS Track Log"), &["gpx"]);
            match crate::pick::ask(app, id, p, "path", req, |s| s.pick_tracklog.as_mut().map(|f| f())) {
                Picked::Now(v) => v.into_iter().next(),
                Picked::Failed(e) => return Err(format!("the file dialog couldn't open: {e}")),
                Picked::Unavailable => return Err(NO_FILE_DIALOG.into()),
                Picked::Later => None,
            }
        }
    };
    let Some(path) = path else { return Ok(Value::Null) };
    let mut params = p.as_object().cloned().unwrap_or_default();
    params.insert("path".into(), json!(path));
    let ask_zone = !params.contains_key("offset");
    let params = Value::Object(params);
    if ask_zone {
        // GPX times are UTC, camera clocks are local: ask for the camera's zone, then come back here
        crate::panels::dialogs::prompt(
            app,
            "Auto-Tag from Tracklog",
            "Camera time zone, e.g. -07:00 (empty: UTC)",
            "",
            "photo.tagFromTracklog",
            params,
            "offset",
        );
        return Ok(Value::Null);
    }
    let r = app.run("photo.autoTagTracklog", params);
    if let Ok(v) = &r {
        let n = v["tagged"].as_u64().unwrap_or(0);
        let sk = &v["skipped"];
        let mut msg = crate::i18n::tr_format!("Tagged {n} photo{} from the tracklog", if n == 1 { "" } else { "s" }, n = n);
        let outside = sk["outside"].as_u64().unwrap_or(0);
        if outside > 0 {
            msg += &crate::i18n::tr_format!("; {outside} outside its time range", outside = outside);
        }
        let kept = sk["hasGps"].as_u64().unwrap_or(0);
        if kept > 0 {
            msg += &crate::i18n::tr_format!("; {kept} already had a location", kept = kept);
        }
        let ctx = app.tasks.repaint.clone().unwrap_or_default();
        app.toast(&ctx, msg);
    }
    r
}

/// The files a command names in `paths`, else the ones picked in a dialog. `Err` is the command's own answer when
/// there is nothing to import (the dialog is still open or was cancelled, or none is available).
fn paths_or_pick(
    app: &mut LightcraftApp,
    id: &str,
    p: &Value,
    request: PickRequest,
    now: impl FnOnce(&mut crate::services::Services) -> Option<Vec<String>>,
) -> Result<Vec<String>, Result<Value, String>> {
    let paths: Vec<String> = match p.get("paths").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        None => match crate::pick::ask(app, id, p, "paths", request, now) {
            Picked::Now(paths) => paths,
            Picked::Later => return Err(Ok(Value::Null)),
            Picked::Unavailable | Picked::Failed(_) => return Err(Err("no file dialog on this platform".into())),
        },
    };
    if paths.is_empty() {
        return Err(Ok(Value::Null));
    }
    Ok(paths)
}

/// What an import of presets and profiles has to say: one toast for both halves (a second toast would replace the first).
#[derive(Default)]
struct ImportNews {
    parts: Vec<String>,
    /// `name: reason` for each file that couldn't be imported
    problems: Vec<String>,
    /// The profile half's `not imported` rows (among `problems`): the preset half reading the same zip or folder
    /// reports them again, and they are said once.
    refused: Vec<String>,
    /// The profiles imported (one row per profile id, both halves': [`merge_profile_rows`]), said once both halves have
    /// run ([`say_profiles`]).
    profile_rows: Vec<Value>,
    /// Where in `parts` what is said of them goes: where the profile half, which runs first, left off.
    profile_at: Option<usize>,
    /// Why what was imported could not be written to disk (it stays in memory, and the next save writes it).
    not_saved: Option<String>,
}

/// Merge the preset half's profile rows (`later`) into those of the import so far (`rows`): one row per profile id. A
/// profile already said is said again only when the later file changed it (`updated`): that version is the one said
/// (its camera, its colour table), as imported when the import so far imported it new. An unchanged duplicate (a zip
/// handed to both halves) is said once. Each id's row is found through a map, not a search of the rows per later row,
/// so a pack of many thousand profiles merges without a pause (#6074).
fn merge_profile_rows(rows: &mut Vec<Value>, later: &[Value]) {
    // each id's first row, as a search from the front would find it
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (i, x) in rows.iter().enumerate() {
        if let Some(id) = x["id"].as_str() {
            index.entry(id.to_string()).or_insert(i);
        }
    }
    for r in later {
        let at = r["id"].as_str().and_then(|id| index.get(id).copied());
        match at.and_then(|i| rows.get_mut(i)) {
            Some(slot) if r["updated"] == true => {
                let mut merged = r.clone();
                if slot["existing"] != true
                    && let Some(o) = merged.as_object_mut()
                {
                    o.remove("existing");
                    o.remove("updated");
                }
                *slot = merged;
            }
            Some(_) => {}
            None => {
                // (a later row with the same id finds this one, as it did when the rows were searched)
                if let Some(id) = r["id"].as_str() {
                    index.entry(id.to_string()).or_insert(rows.len());
                }
                rows.push(r.clone());
            }
        }
    }
}

/// Say what the import did with its profiles ([`ImportNews::profile_rows`]), once.
fn say_profiles(news: &mut ImportNews) {
    let rows = std::mem::take(&mut news.profile_rows);
    let mut said = ImportNews::default();
    profile_news(&rows, &mut said);
    let at = news.profile_at.take().unwrap_or(news.parts.len()).min(news.parts.len());
    news.parts.splice(at..at, said.parts);
}

/// `name: reason` for each row of a `skipped` list (`profile.import`'s, `preset.import`'s `lookProfilesSkipped`) whose
/// file wasn't imported (`[file, "not imported: …"]`; a file another one replaced, `replaced by …`, was).
fn refused_files(skipped: &Value) -> impl Iterator<Item = String> + '_ {
    skipped.as_array().into_iter().flatten().filter_map(|f| {
        let reason = f.get(1).and_then(Value::as_str).filter(|r| r.starts_with("not imported"))?;
        Some(format!("{}: {reason}", f.get(0).and_then(Value::as_str).unwrap_or_default()))
    })
}

/// `name: reason` for one `[name, reason]` of a `failed` list.
fn failed_line(f: &Value) -> String {
    let name = f.get(0).and_then(Value::as_str).unwrap_or_default();
    let reason = f.get(1).and_then(Value::as_str).unwrap_or_default();
    format!("{name}: {reason}")
}

/// `name: reason` for each `[name, reason]` of a `failed` list.
fn failed_files(v: &Value) -> impl Iterator<Item = String> + '_ {
    v["failed"].as_array().into_iter().flatten().map(failed_line)
}

/// What an import says about the profiles it imported (`rows`: `{existing?, updated?, colorTable?, tableError?,
/// curveAssumed?, cameraModel?, unmapped?}` each, see [`profile_row_note`]): how many are new, how many were updated by
/// a new version of their file, how many were there already (the same file again), and for
/// each what of them can't be used — their colour table (and why), the
/// camera they are made for — and the settings they don't carry over. Each clause speaks of its own profiles only.
fn profile_news(rows: &[Value], news: &mut ImportNews) {
    let (old, new): (Vec<&Value>, Vec<&Value>) = rows.iter().partition(|i| i["existing"] == true);
    // a profile imported before that the file changed (a new version) is not "already imported": it is said apart
    let (updated, old): (Vec<&Value>, Vec<&Value>) = old.into_iter().partition(|i| i["updated"] == true);
    if !new.is_empty() {
        let n = new.len();
        let head = crate::i18n::tr_format!("Imported {profiles} profile{} (Profile browser → their groups)", crate::i18n::plural_s(n), profiles = n);
        news.parts.push(head + &profile_notes(&new));
    }
    if !updated.is_empty() {
        let n = updated.len();
        let head = crate::i18n::tr_format!("Updated {updated} profile{} from a new version of its file", crate::i18n::plural_s(n), updated = n);
        news.parts.push(head + &profile_notes(&updated));
    }
    if !old.is_empty() {
        let n = old.len();
        let head = crate::i18n::tr_format!("{already} profile{} already imported", crate::i18n::plural_s(n), already = n);
        news.parts.push(head + &profile_notes(&old));
    }
}

/// What can't be used of `rows` (one category of an import's profiles), as clauses to follow its count: each note
/// once with how many it is about (no count for one profile), then the settings they don't carry over.
fn profile_notes(rows: &[&Value]) -> String {
    let mut out = String::new();
    let mut notes: Vec<(String, usize)> = Vec::new();
    for n in rows.iter().filter_map(|r| profile_row_note(r)) {
        match notes.iter_mut().find(|(x, _)| *x == n) {
            Some((_, c)) => *c += 1,
            None => notes.push((n, 1)),
        }
    }
    for (note, n) in notes {
        if rows.len() == 1 {
            out += &format!(" — {note}");
        } else {
            out += &crate::i18n::tr_format!(" — {n} profile{}: {note}", crate::i18n::plural_s(n), n = n, note = note);
        }
    }
    // settings of theirs that don't carry over
    let mut skipped: Vec<&str> = rows.iter().flat_map(|r| r["unmapped"].as_array().into_iter().flatten()).filter_map(Value::as_str).collect();
    skipped.sort_unstable();
    skipped.dedup();
    if !skipped.is_empty() {
        let names: Vec<&str> = skipped.iter().take(3).copied().collect();
        out += &crate::i18n::tr_format!(" — not carried over: {}{}", names.join(", "), if skipped.len() > 3 { "…" } else { "" });
    }
    out
}

/// What the toast says about one imported profile's row (`{colorTable?, tableError?, curveAssumed?, cameraModel?}`):
/// fixed messages with the reason and the camera as parameters, so each is one translatable message (the row's
/// English `note` is for the control channel, not looked up). `None`: nothing to say.
pub(crate) fn profile_row_note(r: &Value) -> Option<String> {
    let reason = r["tableError"].as_str().map(str::trim).filter(|e| !e.is_empty());
    let mut said: Vec<String> = Vec::new();
    match (r["colorTable"].as_str(), reason) {
        (Some("notSupported"), Some(reason)) => said.push(crate::i18n::tr_format!("its colour table can't be used: {reason}", reason = reason)),
        (Some("notSupported"), None) => said.push(crate::i18n::tr("its colour table can't be used").to_string()),
        (Some("unreadable"), Some(reason)) => said.push(crate::i18n::tr_format!("its colour table can't be read now: {reason}", reason = reason)),
        (Some("unreadable"), None) => said.push(crate::i18n::tr("its colour table can't be read now").to_string()),
        (Some("missing"), _) => said.push(crate::i18n::tr("its colour table is missing from its file").to_string()),
        (Some("supported"), _) if r["curveAssumed"] == true => {
            said.push(crate::i18n::tr("its colour table applies with an assumed tone curve (Rec. 2020's)").to_string());
        }
        _ => {}
    }
    if let Some(camera) = r["cameraModel"].as_str().filter(|c| !c.trim().is_empty()) {
        said.push(crate::i18n::tr_format!("made for the {camera} only: offered for its photos alone", camera = camera));
    }
    (!said.is_empty()).then(|| said.join("; "))
}

/// Import the `.cube` LUTs, profile XMP files and camera profiles (and those inside zips / folders) as profiles; the
/// answer to report back.
fn import_luts(app: &mut LightcraftApp, lut_paths: &[&String], news: &mut ImportNews) -> Value {
    match app.session.execute("profile.import", &json!({"paths": lut_paths})) {
        Ok(v) => {
            // (said once the preset half has run: it may bring a later version of one of them)
            news.profile_at = Some(news.parts.len());
            merge_profile_rows(&mut news.profile_rows, v["imported"].as_array().map_or(&[], Vec::as_slice));
            news.problems.extend(failed_files(&v));
            // a file left out (`not imported`) is not imported: said with the failures, never passed over
            news.refused = refused_files(&v["skipped"]).collect();
            news.problems.extend(news.refused.iter().cloned());
            v
        }
        Err(e) => {
            news.problems.push(e.to_string());
            json!({"error": e.to_string()})
        }
    }
}

/// The settings of imported presets that have no counterpart here (the other editor's profiles, masks…), as a note.
fn not_carried_over(v: &Value) -> String {
    let mut skipped: Vec<&str> = v["imported"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|i| i["unmapped"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    skipped.sort_unstable();
    skipped.dedup();
    if skipped.is_empty() {
        return String::new();
    }
    let names: Vec<&str> = skipped.iter().take(3).copied().collect();
    crate::i18n::tr_format!(" — not carried over: {}{}", names.join(", "), if skipped.len() > 3 { "…" } else { "" })
}

/// The sentence for the presets of an import (none when the other half already says what happened).
fn presets_sentence(v: &Value, profile_news: bool) -> Option<String> {
    let n = v["imported"].as_array().map_or(0, Vec::len);
    let failed = v["failed"].as_array().map_or(0, Vec::len);
    let msg = match (n, failed) {
        // a zip of LUTs (or only local presets): the other half already says what happened
        (0, 0) if profile_news => return None,
        (0, 0) => "No new presets".to_string(),
        (n, 0) => crate::i18n::tr_format!("Imported {n} preset{}", crate::i18n::plural_s(n), n = n),
        (n, f) => crate::i18n::tr_format!(
            "Imported {n} preset{}, {f} file{} not readable",
            crate::i18n::plural_s(n),
            crate::i18n::plural_s(f),
            f = f,
            n = n
        ),
    };
    Some(msg + &not_carried_over(v))
}

/// Import the preset files; adds to what `news` reports, and says what the import did with its profiles (both
/// halves', one row per profile).
fn import_preset_files(app: &mut LightcraftApp, preset_paths: &[&String], news: &mut ImportNews) -> Result<Value, String> {
    if preset_paths.is_empty() {
        say_profiles(news);
        return Ok(json!({"imported": [], "failed": [], "skipped": 0}));
    }
    let r = app.session.execute("preset.import", &json!({"paths": preset_paths})).map_err(|e| e.to_string());
    if let Ok(v) = &r {
        // Lightroom local adjustment presets land in the Masking panel's Effect menu: part of the same toast
        if v["effects"].as_array().is_some_and(|e| !e.is_empty()) {
            news.parts.push(crate::panels::mask_effects::import_toast(v));
            // (with only divider presets among the files there is nothing imported to say it of: the app's own notice does)
            news.not_saved = v["notSaved"].as_str().map(str::to_string);
        }
        // profiles read from XMP among the files (a zip handed to both halves has them reported by the profile half:
        // said once, unless a later file of this half changed one; a profile file imported again on its own is
        // reported as already imported)
        merge_profile_rows(&mut news.profile_rows, v["lookProfiles"].as_array().map_or(&[][..], Vec::as_slice));
        say_profiles(news);
        // its profile files left out, but those the profile half already said (one row each per half)
        for refused in refused_files(&v["lookProfilesSkipped"]) {
            match news.refused.iter().position(|r| *r == refused) {
                Some(i) => {
                    news.refused.swap_remove(i);
                }
                None => news.problems.push(refused),
            }
        }
        let profile_news = !news.parts.is_empty() || !news.problems.is_empty();
        // a zip goes to both halves: one the profile half already listed as a problem is not counted again (#6016)
        let mut shown = v.clone();
        if let Some(failed) = shown["failed"].as_array_mut() {
            // (the profile half names a file by its stem, this half by its path)
            failed.retain(|f| {
                let path = f.get(0).and_then(Value::as_str).map(std::path::Path::new);
                // only a zip is sent to both halves: another file of the same name is another file
                let zip = path.and_then(|p| p.extension()).is_some_and(|e| e.eq_ignore_ascii_case("zip"));
                let stem = path.and_then(|p| p.file_stem()).and_then(|s| s.to_str());
                let reason = f.get(1).and_then(Value::as_str).unwrap_or_default();
                !(zip && stem.is_some_and(|stem| news.problems.contains(&format!("{stem}: {reason}"))))
            });
        }
        news.parts.extend(presets_sentence(&shown, profile_news));
        if v["imported"].as_array().is_some_and(|i| !i.is_empty()) {
            app.ui.presets = true;
        }
    } else {
        say_profiles(news);
    }
    r
}

/// Show what an import did: errors if any file failed, else the parts.
fn toast_import_news(app: &mut LightcraftApp, ctx: &egui::Context, news: &ImportNews) {
    let mut msg = news.parts.join(" · ");
    if news.problems.is_empty() {
        if !msg.is_empty() {
            toast_with_unsaved(app, ctx, msg, news.not_saved.as_deref(), false);
        }
        return;
    }
    let more = if news.problems.len() > 2 { "…" } else { "" };
    let detail = format!("{}{more}", news.problems.iter().take(2).cloned().collect::<Vec<_>>().join("; "));
    if msg.is_empty() {
        msg = crate::i18n::tr_format!("Import failed: {e}", e = detail);
    } else {
        msg += &crate::i18n::tr_format!(" · {} failed: {}", news.problems.len(), detail);
    }
    toast_with_unsaved(app, ctx, msg, news.not_saved.as_deref(), true);
}

/// Show `msg` and, when what it tells of could not be written to disk, why. It is told here: the app's own notice of
/// a failed save would replace this toast. Once the save works, a toast still up keeps `msg`.
fn toast_with_unsaved(app: &mut LightcraftApp, ctx: &egui::Context, msg: String, not_saved: Option<&str>, error: bool) {
    let shown = match not_saved {
        Some(e) => {
            let shown = msg.clone() + &crate::i18n::tr_format!(" · not written to disk yet: {error}", error = e);
            app.ui.unsaved_seen = true;
            app.ui.toast_once_saved = Some((shown.clone(), msg));
            shown
        }
        None => msg,
    };
    if error || not_saved.is_some() {
        app.toast_error(ctx, shown);
    } else {
        app.toast(ctx, shown);
    }
}

/// The `file.importPresets` command. Its dialog is titled after the menu item: File ▸ Import
/// Profiles & Presets…, or a panel's Import Presets… (`{from: "panel"}`).
fn file_import_presets_command(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    let panel = p.get("from").and_then(Value::as_str) == Some("panel");
    let title = crate::i18n::tr(if panel { "Import Presets" } else { "Import Profiles & Presets" });
    let request = PickRequest::files(Some(title.into()), crate::i18n::tr("Presets & Profiles"), crate::pick::PRESET_EXTENSIONS);
    let paths = match paths_or_pick(app, id, p, request, |s| s.pick_preset_files.as_mut().map(|f| f())) {
        Ok(paths) => paths,
        Err(answer) => return answer,
    };
    // .cube LUTs (and those inside zips / folders) become profiles, .dcp files camera profiles
    let lut_paths: Vec<&String> = paths.iter().filter(|p| crate::pick::is_profile_path(p)).collect();
    let mut news = ImportNews::default();
    let profiles = if lut_paths.is_empty() { Value::Null } else { import_luts(app, &lut_paths, &mut news) };
    // (.dcp camera profiles went to profile.import above)
    let preset_paths: Vec<&String> = paths
        .iter()
        .filter(|p| {
            let l = p.to_ascii_lowercase();
            !l.ends_with(".cube") && !l.ends_with(".dcp")
        })
        .collect();
    let r = import_preset_files(app, &preset_paths, &mut news);
    toast_import_news(app, ctx, &news);
    r.map(|mut v| {
        if !lut_paths.is_empty()
            && let Some(o) = v.as_object_mut()
        {
            o.insert("profiles".into(), profiles);
        }
        v
    })
}

/// The `file.importProfiles` command: `.cube` LUTs, `.dcp` camera profiles and `.xmp` look profiles, alone or in folders (a zip is read for its
/// `.cube` LUTs and look profiles). An `.xmp` goes to `profile.import`, which imports a look profile and reports an XMP preset with the way to
/// import it. A file of another kind (a preset) is not imported: it is reported as skipped, with the way to import it.
fn file_import_profiles_command(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    let request = PickRequest::files(Some(crate::i18n::tr("Import Profiles").into()), crate::i18n::tr("Profiles"), crate::pick::PROFILE_EXTENSIONS);
    let paths = match paths_or_pick(app, id, p, request, |s| s.pick_preset_files.as_mut().map(|f| f())) {
        Ok(paths) => paths,
        Err(answer) => return answer,
    };
    let (profile_paths, others): (Vec<&String>, Vec<&String>) =
        paths.iter().partition(|p| crate::pick::is_profile_path(p) || crate::pick::is_xmp_path(p));
    let mut news = ImportNews::default();
    for other in &others {
        let name = std::path::Path::new(other.as_str()).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| other.to_string());
        // only a file Import Presets… takes is sent there; any other is not a preset either
        let why = if crate::pick::is_preset_path(other) {
            crate::i18n::tr("not a profile, use Import Presets…")
        } else {
            crate::i18n::tr("not a profile")
        };
        news.problems.push(format!("{name}: {why}"));
    }
    let profiles = if profile_paths.is_empty() { Value::Null } else { import_luts(app, &profile_paths, &mut news) };
    // (no preset half here to say them after)
    say_profiles(&mut news);
    // a zip or folder is taken as it comes: one without a single profile in it is most likely presets
    let found_nothing = profiles["imported"].as_array().is_some_and(Vec::is_empty) && profiles["failed"].as_array().is_none_or(Vec::is_empty);
    if found_nothing {
        news.problems.push(crate::i18n::tr("No profiles found in what you chose; presets go in with Import Presets…").to_string());
    }
    toast_import_news(app, ctx, &news);
    Ok(json!({"profiles": profiles, "skipped": others.len()}))
}

/// The `file.importKeywords` command.
fn file_import_keywords_command(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    // a keyword list file: Lightroom Classic's, Capture One's, Photo Supreme's (.utf8)
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) => x.to_string(),
        None => {
            let req = PickRequest::file(crate::i18n::tr("Import Keywords"), crate::i18n::tr("Keyword Lists"), &["txt", "utf8"]);
            match crate::pick::ask(app, id, p, "path", req, |s| s.pick_keyword_list.as_mut().map(|f| f())) {
                Picked::Now(v) => match v.into_iter().next() {
                    Some(x) => x,
                    None => return Ok(Value::Null),
                },
                Picked::Later => return Ok(Value::Null),
                Picked::Unavailable | Picked::Failed(_) => return Err("no file dialog on this platform".into()),
            }
        }
    };
    let r = app.session.execute("keyword.import", &json!({"path": path})).map_err(|e| e.to_string());
    match &r {
        Ok(v) => {
            let (added, updated) = (v["added"].as_u64().unwrap_or(0), v["updated"].as_u64().unwrap_or(0));
            let mut msg = crate::i18n::tr_format!("Added {n} keyword{}", if added == 1 { "" } else { "s" }, n = added);
            if updated > 0 {
                msg.push_str(&crate::i18n::tr_format!("; {n} gained synonyms", n = updated));
            }
            app.toast(ctx, msg);
        }
        Err(e) => app.toast(ctx, e.clone()),
    }
    r
}

/// The `file.exportKeywords` command.
fn file_export_keywords_command(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) => x.to_string(),
        None => {
            let name = "Keywords.txt";
            let req = PickRequest::save(crate::i18n::tr("Export Keywords"), crate::i18n::tr("Keyword Lists"), &["txt"], name);
            match crate::pick::ask(app, id, p, "path", req, |s| s.save_keyword_list.as_mut().map(|f| f(name).into_iter().collect())) {
                Picked::Now(v) => match v.into_iter().next() {
                    Some(x) => x,
                    None => return Ok(Value::Null),
                },
                Picked::Later => return Ok(Value::Null),
                Picked::Unavailable | Picked::Failed(_) => return Err("no file dialog on this platform".into()),
            }
        }
    };
    let r = app.session.execute("keyword.export", &json!({"path": path})).map_err(|e| e.to_string());
    if let Err(e) = &r {
        app.toast(ctx, e.clone());
    }
    if let Ok(v) = &r {
        let n = v["keywords"].as_u64().unwrap_or(0);
        let mut msg = crate::i18n::tr_format!("Exported {n} keyword{}", if n == 1 { "" } else { "s" }, n = n);
        // Capture One's importer refuses ; , < > in a list: say which to rename first
        let refuses: Vec<&str> = v["captureOneRefuses"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !refuses.is_empty() {
            msg.push_str(&crate::i18n::tr_format!(
                " — Capture One won't import a list with ; , < or > in a keyword: {names}",
                names = refuses.iter().take(5).copied().collect::<Vec<_>>().join(" · ")
            ));
        }
        // what the format can't hold (a name in brackets, a line break…) isn't in the file
        let left: Vec<&str> = v["unwritable"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !left.is_empty() {
            msg.push_str(&crate::i18n::tr_format!(
                " — left out, as a keyword list can't hold them: {names}",
                // escaped: a line break in a name would break the toast
                names = left.iter().take(5).map(|n| n.escape_debug().to_string()).collect::<Vec<_>>().join(" · ")
            ));
        }
        app.toast(ctx, msg);
    }
    r
}

/// The `file.exportMaskEffects` command.
fn file_export_mask_effects_command(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) => Some(x.to_string()),
        None => {
            let name = format!("{}.lceffect", p.get("group").and_then(Value::as_str).unwrap_or("Effect Presets"));
            let req = PickRequest::save(
                crate::i18n::tr("Export Effect Presets"),
                crate::i18n::tr("LightCraft Effect Presets"),
                &["lceffect"],
                name.clone(),
            );
            match crate::pick::ask(app, id, p, "path", req, |s| s.save_preset_file.as_mut().map(|f| f(&name).into_iter().collect())) {
                Picked::Now(v) => v.into_iter().next(),
                Picked::Later => return Ok(Value::Null),
                Picked::Unavailable | Picked::Failed(_) => return Err("no file dialog on this platform".into()),
            }
        }
    };
    let Some(path) = path else { return Ok(Value::Null) };
    let mut params = json!({"path": path});
    for k in ["names", "group"] {
        if let Some(v) = p.get(k) {
            params[k] = v.clone();
        }
    }
    let r = app.session.execute("mask.exportEffects", &params).map_err(|e| e.to_string());
    match &r {
        Ok(v) => app.toast(ctx, crate::i18n::tr_format!("Exported {} effect preset{}", v["count"], if v["count"] == 1 { "" } else { "s" })),
        Err(e) => app.toast_error(ctx, e.clone()),
    }
    r
}

/// The `file.importCurvePresets` command.
fn file_import_curve_presets_command(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    let request = PickRequest::files(
        Some(crate::i18n::tr("Import Point Curve Presets").into()),
        crate::i18n::tr("Point Curve Presets"),
        crate::pick::CURVE_PRESET_EXTENSIONS,
    );
    let paths = match paths_or_pick(app, id, p, request, |s| s.pick_curve_preset_files.as_mut().map(|f| f())) {
        Ok(paths) => paths,
        Err(answer) => return answer,
    };
    let r = app.session.execute("curve.importPresets", &json!({"paths": paths})).map_err(|e| e.to_string());
    if let Ok(v) = &r {
        app.toast(ctx, curve_import_message(v));
    }
    r
}

/// What an import of point curve presets did.
fn curve_import_message(v: &Value) -> String {
    let n = v["imported"].as_array().map_or(0, Vec::len);
    let failed = v["failed"].as_array().map_or(&[][..], Vec::as_slice);
    let mut msg = crate::i18n::tr_format!("Imported {n} point curve preset{}", crate::i18n::plural_s(n), n = n);
    // an entry with a count is a readable file whose presets did not fit (#5410)
    let over: u64 = failed.iter().filter_map(|f| f.get(2).and_then(Value::as_u64)).sum();
    if over > 0 {
        msg += &crate::i18n::tr_format!(", {over} over the preset limit", over = over);
    }
    let unread = failed.iter().filter(|f| f.get(2).is_none()).count();
    if unread > 0 {
        msg += &crate::i18n::tr_format!(", {failed} file{} not readable", crate::i18n::plural_s(unread), failed = unread);
    }
    msg
}

/// The `file.exportCurvePresets` command.
fn file_export_curve_presets_command(app: &mut LightcraftApp, ctx: &egui::Context, id: &str, p: &Value) -> Result<Value, String> {
    let path = match p.get("path").and_then(Value::as_str) {
        Some(x) => Some(x.to_string()),
        None => {
            let req = PickRequest::save(
                crate::i18n::tr("Export Point Curve Presets"),
                crate::i18n::tr("Point Curve Presets"),
                &["lccurve"],
                "Point Curves.lccurve",
            );
            match crate::pick::ask(app, id, p, "path", req, |s| {
                s.save_curve_preset_file.as_mut().map(|f| f("Point Curves.lccurve").into_iter().collect())
            }) {
                Picked::Now(v) => v.into_iter().next(),
                Picked::Later => return Ok(Value::Null),
                Picked::Unavailable | Picked::Failed(_) => return Err("no file dialog on this platform".into()),
            }
        }
    };
    let Some(path) = path else { return Ok(Value::Null) };
    let mut params = json!({"path": path});
    if let Some(n) = p.get("names") {
        params["names"] = n.clone();
    }
    let r = app.session.execute("curve.exportPresets", &params).map_err(|e| e.to_string());
    if let Ok(v) = &r {
        app.toast(ctx, crate::i18n::tr_format!("Exported {} point curve preset{}", v["count"], if v["count"] == 1 { "" } else { "s" }));
    }
    r
}

/// F8 and Hide All Panels hide the right panel: it is remembered for the next F8, and a tool in
/// use ends, as closing its panel does.
fn hide_right_panel(app: &mut LightcraftApp) {
    app.ui.right_hidden = app.ui.right;
    app.ui.right = RightPanel::None;
    // noted now, not at the frame's end: a command after it in the same frame (a batch of control
    // requests) opens a tool on the hidden column, not on the panel F8 hid
    app.ui.note_right();
    if !picker_alive(&app.ui.tool) {
        app.ui.tool.clear();
    }
    app.end_drag();
}

/// Bring back the right panel F8 (or Hide All Panels) hid; Edit when none was. F8 opens an edit
/// tool in the loupe (`to_detail`); Hide All Panels brings the panels back without changing the view.
fn show_right_panel(app: &mut LightcraftApp, to_detail: bool) {
    let p = match std::mem::take(&mut app.ui.right_hidden) {
        RightPanel::None => RightPanel::Edit,
        p => p,
    };
    app.ui.right = p;
    // (a tool shown again this way still closes to the panel before it; noted now, as for hiding)
    app.ui.right_shown_by_f8 = Some(p);
    app.ui.note_right();
    if to_detail && p.is_edit_tool() && !matches!(app.ui.view, ViewMode::Detail) {
        app.ui.view = ViewMode::Detail;
    }
    remove_brush(app);
}

#[cfg(test)]
#[path = "run_profile_news_tests.rs"]
mod profile_news_tests;
