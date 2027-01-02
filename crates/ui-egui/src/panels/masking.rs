//! The Masking panel: create masks, list them, edit components and local adjustments.

use craft::theme::TypeRole;
use egui::{Rect, Sense, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, LocalAdjustments, MaskShape, Section, Track};
use serde_json::json;

use super::edit::{apply_slider_out, cancel_captured_slider, captured_slider_is_live, end_hidden_drag};
use super::right::header;
use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::state::SliderInteraction;
use crate::theme::Tokens;
use crate::widgets::{HitArea, SliderOut, divider, icon_button, one_line, register, text_button, text_button_quiet};

#[path = "mask_controls.rs"]
pub(in crate::panels) mod controls;
use controls::{Fill, Hit, measuring};
#[path = "mask_layout.rs"]
mod layout;
#[path = "mask_mixer.rs"]
pub(crate) mod mixer;
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::menu::{Menu, MenuItem};

impl LightcraftApp {
    pub(crate) fn mask_preview_photo(&self) -> Option<&lightcraft_catalog::Photo> {
        if self.ui.view != crate::state::ViewMode::Detail || self.ui.right != crate::state::RightPanel::Masking || self.ui.fullscreen {
            return None;
        }
        self.session.catalog.photo(self.session.active()?).filter(|photo| !photo.develop.masks.is_empty()).map(AsRef::as_ref)
    }

    /// A new edit replaces the settings Arc. Stop previewing at once so the user sees the edit,
    /// even if the mask list and the photo id stayed the same.
    pub(crate) fn mask_effects_hidden(&self) -> bool {
        self.ui
            .masks_hidden
            .as_ref()
            .is_some_and(|(id, settings)| self.mask_preview_photo().is_some_and(|p| p.id == *id && std::sync::Arc::ptr_eq(&p.develop, settings)))
    }

    /// Two commands can leave the panel or photo and come back before the next frame.
    pub(crate) fn end_stale_mask_preview(&mut self) {
        if self.ui.masks_hidden.is_some() && !self.mask_effects_hidden() {
            self.ui.masks_hidden = None;
        }
    }
}

const fn spec(id: &'static str, label: &'static str, min: f64, max: f64, step: f64, decimals: u8, track: Track) -> ControlSpec {
    ControlSpec { id, label, section: Section::Light, min, max, default: 0.0, step, decimals, track }
}

/// Local adjustment sliders (key = `LocalAdjustments` field name).
pub const LOCAL: &[ControlSpec] = &[
    spec("temp", "Temp", -100.0, 100.0, 1.0, 0, Track::Temp),
    spec("tint", "Tint", -100.0, 100.0, 1.0, 0, Track::Tint),
    spec("exposure", "Exposure", -4.0, 4.0, 0.01, 2, Track::Centered),
    spec("contrast", "Contrast", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("highlights", "Highlights", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("shadows", "Shadows", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("whites", "Whites", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("blacks", "Blacks", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("texture", "Texture", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("clarity", "Clarity", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("dehaze", "Dehaze", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("hue", "Hue", -100.0, 100.0, 1.0, 0, Track::Rainbow),
    // data: the track shows the saturation the slider gives
    spec("saturation", "Saturation", -100.0, 100.0, 1.0, 0, Track::Gradient { from: "#7a7a7a", to: "#e04a3a" }),
    spec("sharpness", "Sharpness", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("noise", "Noise", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("moire", "Moiré", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("defringe", "Defringe", -100.0, 100.0, 1.0, 0, Track::Centered),
    // only adds grain: 0..100 (Size and Roughness stay the Effects panel's)
    spec("grain", "Grain", 0.0, 100.0, 1.0, 0, Track::Plain),
    // shown in the mask's own Lens Blur block (its own eye, `lens_blur_off`), not in a group
    spec("lens_blur", "Lens Blur", 0.0, 100.0, 1.0, 0, Track::Plain),
];

/// The engine section ([`lightcraft_develop::Mask::SECTIONS`]) of the group a [`LOCAL`] slider sits in (`None`: in no
/// group, as Lens Blur, which has its own block and eye).
#[cfg(test)]
pub(crate) fn local_section(id: &str) -> Option<&'static str> {
    layout::GROUPS.iter().find(|group| group.sliders.contains(&id)).map(|group| group.section)
}

pub fn local_get(a: &LocalAdjustments, key: &str) -> f64 {
    serde_json::to_value(a).ok().and_then(|v| v.get(key).and_then(|x| x.as_f64())).unwrap_or(0.0)
}

/// A component's row text: its name, else a Describe component's prompt in quotes, else the
/// tool's label (a SAM sky selection reads "Sky", and a SAM subject "Subject" or, inverted,
/// "Background", like legacy ones).
pub(crate) fn component_label(c: &lightcraft_develop::MaskComponent) -> String {
    c.name.clone().unwrap_or_else(|| match &c.shape {
        // a Subject / Background selection (Find Subject's people and animals; Background inverted)
        MaskShape::Prompt { text, .. } if text == lightcraft_engine::segment::SUBJECT_PROMPT => {
            menu_label(if c.invert { "Background" } else { "Subject" }).to_string()
        }
        MaskShape::Prompt { text, .. } if text != "sky" => format!("“{text}”"),
        shape => menu_label(kind_label(shape).0).to_string(),
    })
}

/// The icon of a mask or component row. An AI Subject or Background selection is stored as a prompt, so it takes its
/// own kind's icon rather than Describe's.
pub(crate) fn component_icon(c: &lightcraft_develop::MaskComponent) -> Icon {
    match &c.shape {
        MaskShape::Prompt { text, .. } if text == lightcraft_engine::segment::SUBJECT_PROMPT => {
            kind_icon(if c.invert { "background" } else { "subject" })
        }
        shape => kind_label(shape).1,
    }
}

/// The icon of a mask kind, by its `mask.add` kind id: the one table the Create New Mask tiles and
/// the mask list share.
fn kind_icon(kind: &str) -> Icon {
    match kind {
        "brush" => Icon::Brush,
        "linear" => Icon::Linear,
        "radial" => Icon::Radial,
        "colorRange" => Icon::Picker,
        "luminanceRange" => Icon::Luminance,
        "depthRange" => Icon::Depth,
        "subject" => Icon::Subject,
        "sky" => Icon::Sky,
        "background" => Icon::Background,
        "object" => Icon::Object,
        "prompt" => Icon::Describe,
        "people" => Icon::People,
        "landscape" => Icon::Landscape,
        "wholePhoto" => Icon::WholePhoto,
        _ => Icon::Mask,
    }
}

fn kind_label(s: &MaskShape) -> (&'static str, Icon) {
    let (kind, label) = match s {
        MaskShape::Brush { .. } => ("brush", "Brush"),
        MaskShape::Linear { .. } => ("linear", "Linear Gradient"),
        MaskShape::Radial { .. } => ("radial", "Radial Gradient"),
        MaskShape::ColorRange { .. } => ("colorRange", "Color Range"),
        MaskShape::LuminanceRange { .. } => ("luminanceRange", "Luminance Range"),
        MaskShape::DepthRange { .. } => ("depthRange", "Depth Range"),
        MaskShape::Subject => ("subject", "Subject"),
        MaskShape::Sky => ("sky", "Sky"),
        MaskShape::Background => ("background", "Background"),
        MaskShape::Object { .. } => ("object", "Object"),
        MaskShape::Prompt { text, .. } if text == "sky" => ("sky", "Sky"),
        MaskShape::Prompt { .. } => ("prompt", "Describe"),
        MaskShape::People { .. } => ("people", "People"),
        MaskShape::Landscape { .. } => ("landscape", "Landscape"),
        MaskShape::WholePhoto => ("wholePhoto", "Whole Photo"),
    };
    (label, kind_icon(kind))
}

const TILE: f32 = 52.0;
const TILE_GAP: f32 = 6.0;
/// Room left and right of a tile's label.
const TILE_PAD: f32 = 3.0;

/// Columns, tile width and label size of the Create New Mask grid in `width`, `label(size)` being
/// the widest label at a font size: four tiles of up to 52 pt (at least 48), else three, else two —
/// the first that fits the labels at 10.5 pt, or at 9.5 pt before a column is dropped. A tile grows
/// past 52 pt for a long (translated) label. In a panel too narrow even for that, two tiles whose
/// labels are cut short.
fn tile_layout(width: f32, label: impl Fn(f32) -> f32) -> (usize, f32, f32) {
    let room = |n: usize| ((width - (n as f32 - 1.0) * TILE_GAP) / n as f32).floor();
    for n in [4, 3, 2] {
        let w = room(n);
        if n == 4 && w < 48.0 {
            continue;
        }
        for size in [10.5, 9.5] {
            let need = (label(size) + 2.0 * TILE_PAD).ceil();
            if need <= w {
                return (n, w.min(TILE.max(need)), size);
            }
        }
    }
    (2, room(2).max(24.0), 9.5)
}

/// The Masking panel, top to bottom: the header (Masks, the eye, New Mask), the tiles and the Describe field
/// of a new mask, the mask list with the selected mask's parts under it, what edits the selected mask's
/// shape (Add / Subtract / Intersect / Invert, the brush, Refine Edges), the overlay row and the mask's
/// adjustments (Effect, Amount, the groups of sliders, Curve, Point Color, Lens Blur).
pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let d = app.session.develop_of(id).unwrap_or_default();
    let has_masks = !d.masks.is_empty();
    let create_open = app.ui.mask_create_open == Some(id);
    header_row(app, ui, id, has_masks);
    creation_area(app, ui, !has_masks || create_open);
    divider(ui);
    mask_list(app, ui, id, &d.masks);
    let selected = app.session.active_mask.and_then(|mid| d.masks.iter().find(|m| m.id == mid));
    // the Point Color eyedropper samples into the selected mask: with none, it has nothing to do
    if selected.is_none() && app.ui.tool == "maskPointColor" {
        app.ui.tool.clear();
    }
    if let Some(m) = selected {
        divider(ui);
        shape_tools(app, ui, id, m);
    }
    if has_masks {
        layout::overlay_row(app, ui);
    }
    if let Some(m) = selected {
        adjustments(app, ui, id, m);
    }
}

/// "Masks", the eye that previews the photo without its masks, and New Mask (once there are masks: until then the
/// tiles are always open).
fn header_row(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, has_masks: bool) {
    let row = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 46.0));
    header(ui, "Masks");
    let room = Rect::from_min_max(row.min, pos2(row.right() - crate::widgets::PANEL_RIGHT, row.bottom()));
    let mut controls = ui.new_child(egui::UiBuilder::new().max_rect(room).layout(egui::Layout::right_to_left(egui::Align::Center)));
    if has_masks {
        let open = app.ui.mask_create_open == Some(photo);
        let new = text_button(&mut controls, "maskNewToggle", crate::i18n::tr("New Mask"), open);
        if !measuring(&controls) {
            controls.ctx().accesskit_node_builder(new.response.id, |node| node.set_expanded(open));
        }
        if new.clicked() && !measuring(&controls) {
            app.ui.mask_create_open = (!open).then_some(photo);
        }
    }
    let shown = !app.mask_effects_hidden();
    let icon = if shown { Icon::Eye } else { Icon::EyeOff };
    let enabled = app.mask_preview_photo().is_some();
    if icon_button(&mut controls, "maskEffects", icon, vec2(24.0, 24.0), shown, enabled, "Show mask adjustments").clicked()
        && let Err(e) = app.run("view.maskEffects", json!({}))
    {
        app.toast(controls.ctx(), e);
    }
}

/// The tiles (while they are open), the Describe field of a new mask, the segmenter's progress and the model
/// download: those three show whether or not the tiles are open.
fn creation_area(app: &mut LightcraftApp, ui: &mut egui::Ui, tiles: bool) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, 0.0)).show(ui, |ui| {
        if tiles {
            create_tiles(app, ui);
        }
        let status = creation_status(app, ui);
        if tiles || status {
            ui.add_space(gap.item);
        }
    });
}

/// The grid of mask types: a choice makes that mask and closes the grid.
fn create_tiles(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let tiles: [(&str, &str); 11] = [
        ("object", "Object"),
        ("prompt", "Describe"),
        ("subject", "Subject"),
        ("sky", "Sky"),
        ("background", "Background"),
        ("brush", "Brush"),
        ("linear", "Linear"),
        ("radial", "Radial"),
        ("luminanceRange", "Luminance"),
        ("colorRange", "Color"),
        ("wholePhoto", "Whole Photo"),
    ];
    let tiles = if lightcraft_engine::segment::Segmenter::AVAILABLE { &tiles[..] } else { &tiles[2..] };
    // four 52 pt tiles a row when they and their labels fit, else fewer (wider for a long label)
    let widest = |size: f32| {
        let font = t.font(size);
        tiles.iter().map(|(_, l)| ui.painter().layout_no_wrap(crate::i18n::tr(l).to_string(), font.clone(), t.text_dim).size().x).fold(0.0, f32::max)
    };
    let (cols, tile, size) = tile_layout(ui.available_width(), widest);
    egui::Grid::new("mask-tiles").spacing(vec2(TILE_GAP, TILE_GAP)).show(ui, |ui| {
        for (i, (kind, label)) in tiles.iter().enumerate() {
            let (_, r) = ui.allocate_space(vec2(tile, 52.0));
            let resp = Hit::new(&format!("maskNew:{kind}"), crate::i18n::tr(label)).fill(Fill::new(t.inset, t.hover, 4.0)).show_at(ui, r);
            paint(ui.painter(), Rect::from_center_size(r.center() - vec2(0.0, 7.0), vec2(20.0, 20.0)), kind_icon(kind), t.text_label);
            // (cut short only in a panel too narrow for the label: the full name on hover)
            let label = crate::i18n::tr(label);
            let g = one_line(ui.painter(), label, t.font(size), t.text_dim, tile - 2.0 * TILE_PAD);
            let elided = g.elided;
            let at = pos2(r.center().x, r.bottom() - 9.0) - g.size() / 2.0;
            register(ui, format!("maskNewLabel:{kind}"), Rect::from_min_size(at, g.size()));
            ui.painter().galley(at, g, t.text_dim);
            let resp = if elided { resp.on_hover_text(label) } else { resp };
            if resp.clicked() {
                create_mask(app, ui.ctx(), kind, resp.by_key());
                app.ui.mask_create_open = None;
            }
            if i % cols == cols - 1 {
                ui.end_row();
            }
        }
    });
}

/// Says how to use the tool just picked, unless its mask (the active one) is past the photo's limit and the notice
/// for that ([`mask_limit_text`]) is still on screen: that one stays. A notice left from an earlier mask doesn't.
fn tool_hint(app: &mut LightcraftApp, ctx: &egui::Context, hint: &str) {
    let photo = app.session.active();
    let past = photo.zip(app.session.active_mask).is_some_and(|(id, mask)| app.session.masks_past_limit(id).contains(&mask));
    let notice = photo.and_then(|id| app.session.max_masks(id)).map(mask_limit_text);
    let now = app.tick_now();
    let showing =
        past && app.ui.toast.as_ref().is_some_and(|(text, until, _)| now <= *until && notice.as_ref().is_some_and(|n| text.contains(n.as_str())));
    if !showing {
        app.toast(ctx, hint);
    }
}

/// Starts the mask of a tile of [`create_tiles`]; `by_key` says the tile was picked by the keyboard or a screen reader.
fn create_mask(app: &mut LightcraftApp, ctx: &egui::Context, kind: &str, by_key: bool) {
    // a gradient picked before and not drawn is put down: another choice here replaces it, or
    // the next drag on the photo would still draw that gradient
    if crate::panels::detail::gradient_tool(&app.ui.tool).is_some() {
        app.ui.tool.clear();
    }
    match kind {
        "colorRange" => {
            // An empty colour range; click or drag on the photo to sample it.
            let _ = app.run("mask.add", json!({"kind": "colorRange"}));
            app.ui.tool = "colorRange".into();
            aim_color_range(app, 0);
            tool_hint(app, ctx, crate::i18n::tr("Click or drag over the photo to pick colours · ⇧ adds more"));
        }
        "object" => start_object(app, ctx, "new"),
        "prompt" => start_describe(app, "new"),
        "brush" => {
            let _ = app.run("tool.brush", json!({"new": true}));
        }
        // picked with the pointer, a drag on the photo draws it (#2311); by keyboard
        // or a screen reader, it is placed at once and its handles move with the arrows
        "linear" | "radial" if !by_key => {
            let _ = app.run(&format!("tool.{kind}"), json!({"draw": true}));
        }
        "linear" | "radial" => {
            let _ = app.run(&format!("tool.{kind}"), json!({}));
        }
        k => {
            let _ = app.run("mask.add", json!({"kind": k}));
        }
    }
}

/// The Describe field of a new mask, what the segmenter is doing and the model's download. Says whether it showed
/// anything.
fn creation_status(app: &mut LightcraftApp, ui: &mut egui::Ui) -> bool {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    let mut shown = app.ui.describe.as_ref().is_some_and(|(op, _)| op == "new");
    describe_field(app, ui, true);
    let seg = &app.session.segmenter;
    let status = if seg.analyzing() {
        Some("Analyzing the photo for AI masks…")
    } else if seg.busy() {
        Some("Selecting…")
    } else if seg.detail_busy() || app.ui.detail_due.is_some() {
        Some("Refining the mask's detail…")
    } else {
        None
    };
    if let Some(status) = status {
        shown = true;
        ui.add_space(gap.row);
        ui.horizontal_top(|ui| {
            crate::progress::spinner(ui, 14.0);
            ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr(status)).color(t.text_dim)).wrap());
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    // the model download, while its dialog is closed
    let download = seg.download_status();
    if download.running && app.ui.dialog.is_none() {
        shown = true;
        ui.add_space(gap.row);
        ui.horizontal(|ui| {
            // the bar takes what the Details button leaves
            let details = ui.spacing().interact_size.x + 30.0;
            sam_download_bar(ui, download.done, download.total, (ui.available_width() - details).max(96.0));
            if text_button_quiet(ui, "maskSamDetails", crate::i18n::tr("Details"), false).clicked() {
                app.offer_sam_download(None);
            }
        });
    }
    shown
}

/// The indent of the selected mask's parts under its row, where their tree line runs.
const NEST_INDENT: f32 = 12.0;

/// Why the adjustments of a mask past the photo's limit do nothing, `max` being the limit.
pub(crate) fn mask_limit_text(max: usize) -> String {
    crate::i18n::tr_format!(
        "At its size, this photo has room for the adjustments of {max} mask{plural}. Those of masks further down are not applied.",
        max = max,
        plural = crate::i18n::plural_s(max)
    )
}

/// The masks of the photo, the selected one followed by its parts (and their range controls). A mask past the photo's
/// limit is marked, and a line under the list says why.
fn mask_list(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, masks: &[lightcraft_develop::Mask]) {
    let past = app.session.masks_past_limit(photo);
    let why = app.session.max_masks(photo).filter(|_| !past.is_empty()).map(mask_limit_text);
    let pad = craft::ui::runtime::env::Env::of(ui).tokens.space.pad;
    let t = Tokens::get(ui.ctx());
    if masks.is_empty() {
        egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(pad.regular, pad.regular)).show(ui, |ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("No masks yet. Choose a mask type above.")).color(t.text_dim));
        });
        return;
    }
    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(pad.roomy as i8, pad.regular as i8)).show(ui, |ui| {
        let count = masks.len();
        for (index, m) in masks.iter().enumerate() {
            let sel = app.session.active_mask == Some(m.id);
            let not_applied = why.as_deref().filter(|_| past.contains(&m.id));
            mask_row(app, ui, m, (index, count), sel, not_applied);
            if sel {
                nested_parts(app, ui, m);
            }
        }
        if let Some(why) = &why {
            ui.add(egui::Label::new(egui::RichText::new(why).color(t.text_label)).wrap());
        }
    });
}

/// The eye of a mask's row: shows or hides the mask.
fn mask_eye(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &lightcraft_develop::Mask, rect: Rect) {
    let t = Tokens::get(ui.ctx());
    let eye = Hit::new(&format!("maskVisible:{}", m.id), crate::i18n::tr("Show mask")).selected(m.visible).show_at(ui, rect);
    paint(ui.painter(), rect.shrink(3.0), if m.visible { Icon::Eye } else { Icon::EyeOff }, if eye.hovered() { t.text } else { t.text_dim });
    if eye.clicked() {
        let _ = app.run("mask.visible", json!({"id": m.id}));
    }
}

/// One mask of the list. Its name is cut short (with …) before the buttons on its right: the eye while the pointer
/// is on the row or the mask is hidden, and on the selected mask's row the eye, Delete and "…" (the mask's menu,
/// which a right click or Shift+F10 opens too). `not_applied` says why this mask's adjustments are left out: a
/// warning mark after the name, and "adjustments not applied" in the name a screen reader reads.
fn mask_row(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    m: &lightcraft_develop::Mask,
    (index, count): (usize, usize),
    sel: bool,
    not_applied: Option<&str>,
) {
    use craft::ui::contract::Trigger;
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    if let Some((rid, name)) = app.ui.renaming_mask.as_mut().filter(|(rid, _)| *rid == m.id) {
        // inline rename: Enter (or leaving the field) commits, Escape cancels
        let rid = *rid;
        let widget = format!("maskRename:{rid}");
        let r = crate::text_field::TextField::singleline(&widget, name).width(f32::INFINITY).select_on_focus(true).show(ui);
        // a field that just appeared takes the keyboard at once
        if !r.editing && r.ending.is_none() {
            crate::text_field::focus_id(ui.ctx(), r.response.id);
        }
        if r.cancelled() {
            app.ui.renaming_mask = None;
        } else if r.committed() {
            let name = name.trim().to_string();
            app.ui.renaming_mask = None;
            if !name.is_empty() && name != m.name {
                let _ = app.run("mask.rename", json!({"id": rid, "name": name}));
            }
        }
        return;
    }
    let (_, r) = ui.allocate_space(vec2(ui.available_width(), 30.0));
    let plate = if sel { Fill::new(t.tool_active, t.tool_active, 4.0) } else { Fill::new(t.chrome, t.hover.gamma_multiply(0.7), 4.0) };
    let label = if not_applied.is_some() { crate::i18n::tr_format!("{name} (adjustments not applied)", name = m.name) } else { m.name.clone() };
    let resp = Hit::new(&format!("mask:{}", m.id), label).fill(plate).selected(sel).show_at(ui, r);
    let icon = m.components.first().map(component_icon).unwrap_or(Icon::Mask);
    paint(ui.painter(), Rect::from_min_size(r.min + vec2(8.0, 7.0), vec2(16.0, 16.0)), icon, t.text_label);
    // where the name ends: before the buttons
    let mut name_right = r.right() - 32.0;
    let mut more = None;
    if sel {
        let mut buttons =
            ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(4.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
        buttons.spacing_mut().item_spacing.x = gap.tight;
        more = Some(text_button_quiet(&mut buttons, &format!("maskMenu:{}", m.id), "…", false).on_hover_text(crate::i18n::tr("Mask options")));
        if icon_button(&mut buttons, "maskDelete", Icon::Trash, vec2(26.0, 24.0), false, true, "Delete mask").clicked() {
            delete_mask(app, None);
        }
        let (_, eye) = buttons.allocate_space(vec2(22.0, 22.0));
        mask_eye(app, &mut buttons, m, eye);
        name_right = buttons.min_rect().left() - 4.0;
    } else if ui.rect_contains_pointer(r) || !m.visible {
        // show / hide on hover (and always while hidden)
        // (the pointer test, not `hovered`: over the eye, the row itself no longer counts as hovered)
        let eye = Rect::from_center_size(pos2(r.right() - 16.0, r.center().y), vec2(22.0, 22.0));
        mask_eye(app, ui, m, eye);
    }
    if not_applied.is_some() {
        let mark = Rect::from_center_size(pos2(name_right - 8.0, r.center().y), vec2(16.0, 16.0));
        paint(ui.painter(), mark, Icon::Warning, t.text_label);
        name_right = mark.left() - 4.0;
    }
    // a long name is cut short (with …) before the buttons, the full name on hover
    let color = if m.visible { t.text } else { t.text_disabled };
    let g = one_line(ui.painter(), &m.name, Tokens::role(ui, TypeRole::Body), color, (name_right - (r.left() + 32.0)).max(0.0));
    let elided = g.elided;
    let at = pos2(r.left() + 32.0, r.center().y - g.size().y / 2.0);
    register(ui, format!("maskName:{}", m.id), Rect::from_min_size(at, g.size()));
    ui.painter().galley(at, g, color);
    let resp = if elided { resp.on_hover_text(&m.name) } else { resp };
    let resp = if let Some(why) = not_applied { resp.on_hover_text(why) } else { resp };
    // the mask's own row (name, eye, menu) is where its effect is judged, the eye switching it
    // on and off: the pointer on it shows no overlay (a component row under it does)
    if resp.clicked() {
        let _ = app.run("mask.select", json!({"id": m.id}));
    }
    if resp.double_clicked() {
        app.ui.renaming_mask = Some((m.id, m.name.clone()));
    }
    // (the framework's secondary click and Shift+F10, and the "…" of the selected row, which share the one menu;
    // carrying photos opens nothing)
    if !measuring(ui) && !crate::widgets::carrying(ui.ctx()) {
        let mut menu = Menu::context(m.name.clone(), &resp.response).id_salt(("mask-context-menu", m.id));
        if let Some(more) = &more {
            menu = menu.opened_by(&more.response, Trigger::Click);
        }
        menu.show(ui, |ui, _| mask_menu(app, ui, m.id, &m.name, m.visible, index, count));
    }
}

/// The parts of the selected mask, set in under its row with a thin line down their left.
fn nested_parts(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &lightcraft_develop::Mask) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let t = Tokens::get(ui.ctx());
    let margin = egui::Margin { left: (NEST_INDENT + 10.0) as i8, right: 0, top: gap.tight as i8, bottom: gap.tight as i8 };
    let block = egui::Frame::NONE.inner_margin(margin).show(ui, |ui| component_rows(app, ui, m));
    let rect = block.response.rect;
    let x = rect.left() + NEST_INDENT;
    ui.painter().line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0, t.divider));
}

/// A row for each part of mask `m`, each followed by its range controls.
fn component_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &lightcraft_develop::Mask) {
    let t = Tokens::get(ui.ctx());
    for (i, c) in m.components.iter().enumerate() {
        let icon = component_icon(c);
        let label = component_label(c);
        let row = ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            paint(ui.painter(), r, icon, t.text_label);
            let op = match c.op {
                lightcraft_develop::MaskOp::Add => "",
                lightcraft_develop::MaskOp::Subtract => "− ",
                lightcraft_develop::MaskOp::Intersect => {
                    // drawn: Inter has no ∩, only the CJK faces do (issue #1950)
                    let (r, _) = ui.allocate_exact_size(vec2(8.0, 16.0), Sense::hover());
                    intersect_mark(ui.painter(), r, ui.visuals().text_color());
                    ""
                }
            };
            if let Some((_, _, name)) = app.ui.renaming_component.as_mut().filter(|(mid, k, _)| *mid == m.id && *k == i) {
                // inline rename: Enter (or leaving the field) commits, Escape cancels
                let widget = format!("componentRename:{i}");
                let r = crate::text_field::TextField::singleline(&widget, name)
                    .width((ui.available_width() - 30.0).max(1.0))
                    .select_on_focus(true)
                    .show(ui);
                // a field that just appeared takes the keyboard at once
                if !r.editing && r.ending.is_none() {
                    crate::text_field::focus_id(ui.ctx(), r.response.id);
                }
                if r.cancelled() {
                    app.ui.renaming_component = None;
                } else if r.committed() {
                    let name = name.trim().to_string();
                    app.ui.renaming_component = None;
                    if Some(&name) != c.name.as_ref() {
                        let _ = app.run("mask.component", json!({"id": m.id, "component": i, "action": "rename", "name": name}));
                    }
                }
                return;
            }
            // a long name is cut short (with …) before the options button, not past the panel
            // (a SAM Background's label already says it is inverted)
            let named_inverted =
                c.name.is_none() && matches!(&c.shape, MaskShape::Prompt { text, .. } if text == lightcraft_engine::segment::SUBJECT_PROMPT);
            let text = format!("{op}{label}{}", if c.invert && !named_inverted { crate::i18n::tr(" (inverted)") } else { "" });
            let room = (ui.available_width() - crate::widgets::text_button_size(ui, "…") - ui.spacing().item_spacing.x).max(0.0);
            let ink = ui.visuals().text_color();
            let galley = one_line(ui.painter(), &text, egui::TextStyle::Body.resolve(ui.style()), ink, room);
            let (_, name_rect) = ui.allocate_space(galley.size());
            let resp = Hit::new(&format!("component:{i}"), text.clone()).show_at(ui, name_rect);
            ui.painter().galley(name_rect.min, galley, ink);
            if resp.double_clicked() {
                app.ui.renaming_component = Some((m.id, i, label.clone()));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let more = text_button_quiet(ui, &format!("componentMenu{i}"), "…", false).on_hover_text(crate::i18n::tr("Component options"));
                component_row_popup(app, ui, &resp, &more, m.id, i, &label, m.components.len());
            });
        });
        // the pointer on a component's row shows the whole mask's overlay, to see where it is
        if ui.rect_contains_pointer(row.response.rect) {
            app.ui.mask_hover = app.session.active().map(|photo| (photo, m.id));
        }
        range_controls(app, ui, i, &c.shape);
    }
}

/// What shapes the selected mask: Add, Subtract, Intersect and Invert, the Describe field of a part, the brush
/// while it is the tool, and Refine Edges.
fn shape_tools(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, m: &lightcraft_develop::Mask) {
    let stack = craft::ui::runtime::env::Env::of(ui).tokens.space.gap.stack;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(stack, stack)).show(ui, |ui| {
        // one row of four equal icon buttons: the words wrapped into two rows in a narrow German panel
        let gap = stack;
        let size = vec2((ui.available_width() - 3.0 * gap) / 4.0, 30.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            let add = mask_action(ui, "maskAddComp", Icon::MaskAdd, size, false, "Add", true);
            opener_menu(ui, &add, "maskAddComp", "Add", |ui| component_menu(app, ui, "add", "maskAddComp"));
            let sub = mask_action(ui, "maskSubComp", Icon::MaskSubtract, size, false, "Subtract", true);
            opener_menu(ui, &sub, "maskSubComp", "Subtract", |ui| component_menu(app, ui, "subtract", "maskSubComp"));
            let int = mask_action(ui, "maskIntComp", Icon::MaskIntersect, size, false, "Intersect", true);
            opener_menu(ui, &int, "maskIntComp", "Intersect", |ui| component_menu(app, ui, "intersect", "maskIntComp"));
            if craft::ui::contract::clicked(&mask_action(ui, "maskInvert", Icon::Invert, size, m.invert, "Invert", false)) {
                let _ = app.run("mask.invert", json!({}));
            }
        });
        // (a part to add: its Describe… field opens here)
        describe_field(app, ui, false);
    });
    if app.ui.tool == "brush" {
        divider(ui);
        brush_settings(app, ui);
    }
    const REFINE: ControlSpec = spec("refine", "Refine Edges", 0.0, 100.0, 1.0, 0, Track::Plain);
    mask_local_scalar(app, ui, (id, m.id), &REFINE, m.refine);
}

/// One of the mask's action buttons: a filled icon button also known to automation as `button:{id}` (as when it was
/// a text button). `menu` marks a button that opens a menu with a caret in its corner.
fn mask_action(ui: &mut egui::Ui, id: &str, icon: Icon, size: egui::Vec2, active: bool, name: &str, menu: bool) -> egui::Response {
    let response = crate::widgets::icon_button_filled(ui, id, icon, size, active, true, name).response;
    if !measuring(ui) {
        crate::widgets::register_response(format!("button:{id}"), response.rect, &response);
        if menu {
            let at = response.rect.right_bottom() - vec2(5.0, 5.0);
            let tri = vec![pos2(at.x - 6.0, at.y - 4.0), pos2(at.x, at.y - 4.0), pos2(at.x - 3.0, at.y)];
            let dim = Tokens::get(ui.ctx()).text_dim;
            ui.painter().add(egui::Shape::convex_polygon(tri, dim, Stroke::NONE));
        }
    }
    response
}

/// The selected mask's adjustments: Effect, Amount, the groups of sliders, Curve, Color Mixer, Point Color and Lens Blur.
fn adjustments(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId, m: &lightcraft_develop::Mask) {
    divider(ui);
    super::mask_effects::effect_row(app, ui, m);
    let amt = ControlSpec {
        id: "amount",
        label: "Amount",
        section: Section::Light,
        min: 0.0,
        max: 200.0,
        default: 100.0,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
    };
    mask_local_scalar(app, ui, (id, m.id), &amt, m.adjust.amount);
    layout::groups(app, ui, id, m);
    divider(ui);
    lens_blur_block(app, ui, m);
    ui.add_space(craft::theme::Space::S32.px());
}

/// Opens every group of the mask's sliders, as a user does by clicking their headers.
#[cfg(test)]
pub(crate) fn open_all_mask_groups(app: &mut LightcraftApp) {
    app.ui.mask_open_groups = layout::GROUPS.iter().map(|group| group.id.to_string()).collect();
}

/// Whether `id` is one of the foldable groups of a mask's sliders, its Curve, Color Mixer, Point Color or Color Grading (what
/// [`crate::state::UiState::mask_open_groups`] names).
pub(crate) fn is_mask_group(id: &str) -> bool {
    [layout::CURVE_GROUP, mixer::GROUP, layout::POINT_COLOR_GROUP, layout::GRADING_GROUP].contains(&id)
        || layout::GROUPS.iter().any(|group| group.id == id)
}

/// LightCraft's shortcut gate lets a focused develop slider keep only its arrow keys; the framework may put
/// the focus on an arena root rather than the slider's own id, so adopt the root the focus is on.
fn note_focused_slider(ctx: &egui::Context, slider: egui::Id) {
    if let Some(focused) = craft::ui::runtime::focus::focused_rec(ctx)
        && focused.stop.id == slider
        && !focused.stop.text
    {
        crate::widgets::note_slider_focus(ctx, focused.stop.root, focused.stop.id);
    }
}

/// The inset of [`mask_local_scalar`]'s row: its measured width and its frame both come from these.
const MASK_ROW_LEFT: i8 = 24;
const MASK_ROW_RIGHT: i8 = 22;

/// The part of [`mask_local_scalar`]'s field that sets its size (label, range, step, track, value text), built once
/// for the real row and for its measurement, so the two cannot differ in height.
fn mask_local_field(spec: &ControlSpec, current: f64, id: egui::Id) -> craft::ui::form::SliderField<'_> {
    use craft::behavior::{NumberCodec, Reader};
    use craft::ui::contract::{Bind, Props as _};
    use craft::ui::form::SliderField;

    let number_spec = *spec;
    let mut field = SliderField::new(crate::i18n::tr(spec.label).to_owned(), Bind::given(current).reset(spec.default), spec.min..=spec.max)
        .id(id)
        .step(spec.step)
        .fill(false)
        .number_codec(
            NumberCodec::new(Reader::new(), usize::from(spec.decimals)).parse_with(move |text| crate::widgets::typed_value(&number_spec, text)),
        );
    if let Some(face) = mask_local_track::face(spec.track) {
        field = field.track_face(face);
    }
    field
}

/// The height of [`mask_local_scalar`]'s row at `ui`'s width: the same framework field, measured inside the row's
/// inset, without allocating or registering anything. Kept per row while its label and width stay the same, so a
/// sizing pass lays out each label once. With no usable width (zero, infinite) the theme's row height stands in.
fn mask_local_row_height(ui: &egui::Ui, spec: &ControlSpec, current: f64) -> f32 {
    use craft::behavior::Proposal;
    use craft::ui::contract::Show as _;

    let inset = f32::from(MASK_ROW_LEFT) + f32::from(MASK_ROW_RIGHT);
    let width = ui.available_width() - inset;
    let fallback = Tokens::get(ui.ctx()).slider_row_h;
    if !width.is_finite() || width < 1.0 {
        return fallback;
    }
    let label = crate::i18n::tr(spec.label);
    let key = ui.scope_id().with(("mask-local-height", spec.id));
    if let Some((cached_label, cached_width, height)) = ui.data(|data| data.get_temp::<(String, u32, f32)>(key))
        && cached_label == label
        && cached_width == width.to_bits()
    {
        return height;
    }
    let mut field = mask_local_field(spec, current, ui.scope_id().with(("mask-local-measure", spec.id)));
    let height = field.measure_in(ui, Proposal::Width(width)).y;
    let height = if height.is_finite() && height > 0.0 { height } else { fallback };
    ui.data_mut(|data| data.insert_temp(key, (label.to_owned(), width.to_bits(), height)));
    height
}

/// Begin a mask slider's drag through the shared slider adapter: the interaction it begins is the only one
/// the drag updates, commits or cancels, so one another client begins meanwhile is left alone.
fn begin_mask_drag(app: &mut LightcraftApp, spec: &ControlSpec) -> Option<SliderInteraction> {
    let out = SliderOut { drag_started: true, ..Default::default() };
    apply_slider_out(app, spec, out, |_, _| Ok(serde_json::Value::Null)).then(|| app.ui.dragging_interaction.clone()).flatten()
}

/// Commit a mask slider's drag, with `last` as its final value. A drag whose interaction was replaced only
/// lets go of the slider.
fn release_mask_drag(
    app: &mut LightcraftApp,
    spec: &ControlSpec,
    drag: &SliderInteraction,
    last: Option<f64>,
    set: impl FnMut(&mut LightcraftApp, f64) -> Result<serde_json::Value, String>,
) {
    if captured_slider_is_live(app, drag) {
        apply_slider_out(app, spec, SliderOut { value: last, drag_stopped: true, ..Default::default() }, set);
    } else {
        // nothing is live to cancel: this only retires the drag
        cancel_captured_slider(app, drag);
    }
}

/// The mask drag whose row was drawn last, and the pass it was drawn in.
fn shown_drag_key() -> egui::Id {
    egui::Id::unique("mask-drag-shown")
}

/// A row that holds `drag` was drawn this pass (see [`end_hidden_mask_drag`]).
fn mask_drag_shown(app: &LightcraftApp, ctx: &egui::Context, drag: &SliderInteraction) {
    if app.ui.dragging_interaction.as_ref().is_some_and(|active| active.same_drag(drag)) {
        let shown = (drag.clone(), ctx.cumulative_pass_nr());
        ctx.data_mut(|data| data.insert_temp(shown_drag_key(), shown));
    }
}

/// A mask row that is no longer drawn (the panel closed, its group folded, another mask picked) never sees its
/// release: end the drag it began, as a release would. Runs once the window is drawn.
pub(crate) fn end_hidden_mask_drag(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some((drag, pass)) = ctx.data(|data| data.get_temp::<(SliderInteraction, u64)>(shown_drag_key())) else { return };
    if pass == ctx.cumulative_pass_nr() {
        return;
    }
    ctx.data_mut(|data| data.remove::<(SliderInteraction, u64)>(shown_drag_key()));
    if captured_slider_is_live(app, &drag) {
        end_hidden_drag(app, drag.control);
    } else {
        cancel_captured_slider(app, &drag);
    }
}

/// Sliders on the selected mask use this binding.
/// Scalar keys belong to the SDK's real composite row; no app key handler or hover proxy routes them.
pub(super) fn mask_local_scalar(app: &mut LightcraftApp, ui: &mut egui::Ui, target: (PhotoId, u32), spec: &ControlSpec, current: f64) {
    use craft::behavior::EditEvent;
    use craft::ui::contract::{Props as _, Show as _};
    use craft::ui::runtime::env::{WheelScope, with_env};
    use craft::ui::runtime::keys::{ScalarKeyPolicy, ScalarKeyTrigger};

    #[derive(Clone)]
    struct Visit {
        owner: (u64, PhotoId, u32),
        revision: u64,
        epoch: u64,
        pass: u64,
        enabled: bool,
        drag: Option<SliderInteraction>,
    }
    let set = |app: &mut LightcraftApp, value: f64| match spec.id {
        "refine" => app.run("mask.refine", json!({"id": target.1, "value": value})),
        id if spec.section == Section::Grading => app.run("mask.grading.set", json!({"id": target.1, "values": {id: value}})),
        id => app.run("mask.adjust", json!({"id": target.1, "values": {id: value}})),
    };
    let actual = |app: &LightcraftApp| -> Option<f64> {
        let settings = app.session.develop_of(target.0)?;
        let mask = settings.masks.iter().find(|mask| mask.id == target.1)?;
        match spec.id {
            "refine" => Some(mask.refine),
            id if spec.section == Section::Grading => {
                let local = lightcraft_develop::DevelopSettings { grading: mask.grading, ..Default::default() };
                lightcraft_develop::controls::get(&local, id)
            }
            id => Some(local_get(&mask.adjust, id)),
        }
    };
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    // A structural action earlier in this parent may have retired its cloned mask. Never bind it to a replacement.
    if !real || app.session.active() != Some(target.0) || app.session.active_mask != Some(target.1) {
        // the room the real row takes: a measuring pass that saw the panel shorter held its scroll above the end (#5391)
        let height = mask_local_row_height(ui, spec, current);
        ui.allocate_space(vec2(ui.available_width(), height));
        return;
    }
    let owner = (app.session.library_generation(), target.0, target.1);
    let pass = ui.ctx().cumulative_pass_nr();
    let enabled = ui.is_enabled();
    let key = ui.scope_id().with(("mask-local-visit", spec.id));
    let revision = app.session.catalog.revision;
    let mut visit = ui.data(|data| data.get_temp::<Visit>(key)).unwrap_or(Visit { owner, revision, epoch: 0, pass, enabled, drag: None });
    // (a screenshot's offscreen frame draws a copy of the window's memory, without a pointer: the window's drag is not its
    // to end or to move)
    if app.drawing_offscreen {
        visit.drag = None;
    }
    let foreign = visit.owner != owner || visit.revision != revision;
    let retired = visit.pass != pass && visit.pass.checked_add(1) != Some(pass);
    if foreign || retired || visit.enabled != enabled {
        if let Some(drag) = visit.drag.take() {
            // Do not restore an old snapshot across another mask/photo/revision. End that owned interaction;
            // a same-document disable can cancel safely. A missing pass also retires pending SDK proposals.
            if foreign {
                release_mask_drag(app, spec, &drag, None, set);
            } else {
                cancel_captured_slider(app, &drag);
            }
        }
        visit = Visit { owner, revision: app.session.catalog.revision, epoch: visit.epoch.wrapping_add(1), pass, enabled, drag: None };
    }
    let id = ui.scope_id().with(("mask-local", owner, spec.id, visit.epoch));
    let nudge = crate::widgets::nudge_unit(spec);
    let policy = ScalarKeyPolicy::new(nudge).model_step(spec.step).shift_factor(5.0).trigger(ScalarKeyTrigger::HoveredOrFocused);
    let control = mask_local_field(spec, current, id)
        .wheel_step(nudge)
        .key_policy(policy)
        .pointer_model_step(spec.step)
        .pointer_modifiers(craft::ui::value_drag::DragModifiers::new(Some(craft::ui::value_drag::DragModifier::Shift), None))
        .enabled(enabled);
    // (inset like the other rows of the panel, so the label and the value box lie inside it)
    let (out, record) = craft::ui::runtime::inspect::record(ui, id.with("record"), |ui| {
        egui::Frame::NONE
            .inner_margin(egui::Margin { left: MASK_ROW_LEFT, right: MASK_ROW_RIGHT, top: 0, bottom: 0 })
            .show(ui, |ui| with_env(ui, |env| env.wheel = Some(WheelScope::Directional), |ui| control.show(ui)))
            .inner
    });
    // Name the row's real parts from what the framework recorded: the owners of the track, the value and the caption,
    // also for an arena child with no egui response of its own and for a row scrolled out of the panel (which then
    // keeps its place, with the response of the whole row as its hit).
    if let Some(record) = record {
        let focused = craft::ui::runtime::focus::focused_rec(ui.ctx());
        for (index, element) in record.elements.iter().enumerate() {
            let Some(facts) = &element.facts else { continue };
            if element.component == "MenuItem" {
                continue;
            }
            let prefixes: &[&str] = match facts.role.as_str() {
                "Slider" => &["slider"],
                "SpinButton" => &["sliderValue", "sliderField"],
                _ => continue,
            };
            crate::widgets::slider_wheel::consume_claim(ui, [element.id]);
            let rect = record.stop_rect(index).unwrap_or(element.rect);
            let response = ui.ctx().read_response(element.id).unwrap_or_else(|| {
                let mut response = out.response.clone();
                response.id = element.id;
                response.rect = rect;
                response.interact_rect = rect.intersect(ui.clip_rect());
                response
            });
            if prefixes[0] == "slider"
                && let Some(focus) = focused.as_ref().filter(|focus| focus.stop.id == element.id && !focus.stop.text)
            {
                crate::widgets::note_slider_focus(ui.ctx(), focus.stop.root, focus.stop.id);
            }
            for prefix in prefixes {
                crate::widgets::register_response(format!("{prefix}:{}", spec.id), rect, &response);
                crate::widgets::register_response(format!("{prefix}:maskLocal:{}", spec.id), rect, &response);
            }
        }
    }
    crate::widgets::register_geometry(ui.ctx(), format!("sliderRow:maskLocal:{}", spec.id), out.response.rect);
    // The composite's typing proposal is local until Commit. Pointer scrubs and wheel runs remain live.
    let live = ui.input(|input| input.pointer.primary_down() || input.events.iter().any(|event| matches!(event, egui::Event::MouseWheel { .. })));
    if enabled && !app.drawing_offscreen {
        let mut pending: Option<f64> = None;
        for event in &out.events {
            match event {
                EditEvent::Begin { .. } if live => {
                    if let Some(drag) = begin_mask_drag(app, spec) {
                        visit.drag = Some(drag);
                    }
                }
                EditEvent::Update { value, .. } if value.is_finite() => {
                    if visit.drag.as_ref().is_some_and(|drag| captured_slider_is_live(app, drag)) {
                        let _ = set(app, *value);
                    }
                }
                EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } if after.is_finite() => {
                    let Some(drag) = visit.drag.take() else {
                        // Typed commits and a step of the editor can arrive together (the pending text, then its
                        // nudge): they are one edit of this row, so only the last value is set, as one Undo step.
                        pending = Some(*after);
                        continue;
                    };
                    let last = actual(app).is_some_and(|value| (value - *after).abs() > 1e-12).then_some(*after);
                    release_mask_drag(app, spec, &drag, last, set);
                }
                EditEvent::Cancel { .. } => {
                    if let Some(drag) = visit.drag.take() {
                        cancel_captured_slider(app, &drag);
                    }
                }
                _ => {}
            }
        }
        if let Some(after) = pending
            && actual(app).is_some_and(|value| (value - after).abs() > 1e-12)
        {
            let _ = set(app, after);
        }
    }
    if let Some(drag) = &visit.drag {
        mask_drag_shown(app, ui.ctx(), drag);
    }
    visit.revision = app.session.catalog.revision;
    visit.pass = pass;
    ui.data_mut(|data| data.insert_temp(key, visit));
}

/// A display-only SDK track face, using the app's existing WB/gradient palette and SDK contrast cues.
mod mask_local_track {
    use craft::behavior::{Input, Metrics, Sense};
    use craft::theme::Contrast;
    use craft::ui::contract::{Common, Component, Cx, MeasureCx, PaintUi, Role, Styled as _};
    use craft::ui::primitives::PaintShape;
    use craft::ui::style::{ComponentStyle, DataColor, StyleCx, TrackLook};
    use egui::{Color32, CornerRadius, Rect, Response, Vec2, pos2};
    use lightcraft_develop::Track;
    pub(super) fn face(track: Track) -> Option<craft::ui::value_drag::TrackFace<'static>> {
        // data: a track shows the colours its slider produces, the same in every theme
        let stops = match track {
            Track::Temp => vec!["#193961", "#47566a", "#60666d", "#70705b", "#737339", "#75742a"],
            Track::Tint => vec!["#246123", "#2c552c", "#394739", "#4a3d4c", "#6b336b", "#872c87"],
            Track::Rainbow => vec!["#aa0000", "#aaaa00", "#009900", "#00aaaa", "#0044cc", "#aa0077", "#aa0000"],
            Track::Gradient { from, to } => vec![from, to],
            _ => return None,
        };
        Some(craft::ui::value_drag::TrackFace::new(Face { common: Common::new(), stops: stops.into_iter().map(crate::widgets::hex).collect() }))
    }
    #[derive(Clone, Debug, PartialEq, ComponentStyle)]
    pub(super) struct FaceStyle {
        #[style(metrics)]
        metrics: Metrics,
        track: TrackLook,
        high_contrast: bool,
    }
    #[derive(Clone, Component)]
    #[component(unregistered)]
    struct Face {
        #[common]
        common: Common,
        stops: Vec<Color32>,
    }
    impl Component for Face {
        const ROLE: Role = Role::None;
        const INPUT: Input = Input::Display;
        const PARTS: bool = false;
        const STOPS: bool = false;
        const OVERLAYS: bool = false;
        const SHOWS_LABEL: bool = false;
        type Style = FaceStyle;
        type Output = Response;
        fn style(cx: &StyleCx<'_>, _: FaceStyleKey) -> FaceStyle {
            FaceStyle { metrics: Metrics::new(), track: cx.track(), high_contrast: cx.contrast() == Contrast::High }
        }
        fn measure(&mut self, cx: &MeasureCx<'_, Self>) -> Vec2 {
            Vec2::splat(cx.style.track.thickness)
        }
        fn sense(&self) -> Sense {
            Sense::empty()
        }
        fn paint(&mut self, ui: &mut PaintUi<'_>, cx: &Cx<'_, Self>) {
            let track = &cx.style.track;
            let rect = track.groove(cx.rect);
            let draw = ui.draw();
            if cx.style.high_contrast || cx.state().is_disabled() {
                draw.fill(&PaintShape::Rect(rect, CornerRadius::same((track.thickness / 2.0).round() as u8)), cx.resolve(&track.unfilled));
                return;
            }
            let segments = self.stops.len().saturating_sub(1);
            if segments == 0 {
                return;
            }
            for i in 0..48 {
                let a = i as f32 / 48.0;
                let b = (i + 1) as f32 / 48.0;
                let position = if cx.flow.is_rtl() { 1.0 - a } else { a };
                let along = position * segments as f32;
                let index = (along.floor() as usize).min(segments.saturating_sub(1));
                if let (Some(from), Some(to)) = (self.stops.get(index), self.stops.get(index + 1)) {
                    let color = crate::widgets::lerp(*from, *to, along - index as f32);
                    let strip =
                        Rect::from_min_max(pos2(rect.left() + rect.width() * a, rect.top()), pos2(rect.left() + rect.width() * b, rect.bottom()));
                    draw.data_fill(&PaintShape::Rect(strip, CornerRadius::ZERO), DataColor::new(color));
                }
            }
        }
        fn finish(self, cx: Cx<'_, Self>) -> Response {
            cx.response.clone()
        }
    }
}

/// The mask's Lens Blur block (`section:maskLensBlur`): a header that folds it and whose eye
/// switches it off (the values kept), which side of the mask it blurs (`button:maskLensBlurSide-*`),
/// then its Amount, Boost and Transition (`lens_blur*` local adjustments, `mask.adjust`).
fn lens_blur_block(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &lightcraft_develop::Mask) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    let a = &m.adjust;
    let open = !app.ui.section_folded("maskLensBlur");
    let (resp, toggled) = crate::widgets::section_header(ui, "maskLensBlur", "Lens Blur", open, Some(!a.lens_blur_off), false);
    if let Some(on) = toggled {
        // switched on with nothing to blur: a visible amount, as the Edit section's Apply does
        let mut v = json!({"lens_blur_off": !on});
        if on && a.lens_blur <= 0.0 {
            v["lens_blur"] = json!(50.0);
        }
        let _ = app.run("mask.adjust", json!({"values": v}));
    } else if resp.clicked() {
        app.ui.toggle_folded("maskLensBlur");
    }
    if !open {
        return;
    }
    ui.add_enabled_ui(!a.lens_blur_off, |ui| {
        egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(0.0, gap.stack)).show(ui, |ui| {
            let t = Tokens::get(ui.ctx());
            ui.label(egui::RichText::new(crate::i18n::tr("Blur")).color(t.text_dim).font(Tokens::role(ui, TypeRole::Label)));
            let items = [("Selection", "inside"), ("Outside", "outside")];
            let side = if a.lens_blur_outside { 1 } else { 0 };
            if let Some(i) = crate::widgets::segmented(ui, "maskLensBlurSide", &items, Some(side), 2)
                && i != side
            {
                let mut v = json!({"lens_blur_outside": i == 1});
                if a.lens_blur <= 0.0 {
                    v["lens_blur"] = json!(50.0);
                }
                let _ = app.run("mask.adjust", json!({"values": v}));
            }
        });
        for s in LENS_BLUR {
            let v = local_get(a, s.id);
            // a draft or gesture belongs to the photo and mask it began on
            let out = crate::widgets::slider_salted(ui, s, v, true, None, egui::Id::unique((app.session.active(), m.id)));
            apply_slider_out(app, s, out, |app, v| app.run("mask.adjust", json!({"values": {s.id: v}})));
        }
    });
}

/// The sliders of a mask's Lens Blur block (key = `LocalAdjustments` field name).
const LENS_BLUR: &[ControlSpec] = &[
    spec("lens_blur", "Amount", 0.0, 100.0, 1.0, 0, Track::Plain),
    spec("lens_blur_boost", "Boost", 0.0, 100.0, 1.0, 0, Track::Plain),
    spec("lens_blur_transition", "Transition", 0.0, 100.0, 1.0, 0, Track::Plain),
];

/// Translate fixed action labels, but never mutate or translate user-entered mask names.
fn menu_label(source: &str) -> &str {
    crate::i18n::tr(source)
}

/// One row of a framework menu: whether it ran this pass (a click, Enter or Space). A row runs
/// nothing while the menu is only being measured, and the names it publishes are `maskMenu:{key}`.
fn menu_run(ui: &mut egui::Ui, scope: impl std::hash::Hash + std::fmt::Debug, key: &str, label: &str, enabled: bool) -> bool {
    let enabled = enabled && ui.is_enabled();
    let shown = MenuItem::new(menu_label(label).to_owned()).id_salt(("mask-menu", scope, key)).enabled(enabled).show(ui);
    if measuring(ui) {
        return false;
    }
    crate::widgets::register_response(format!("maskMenu:{key}"), shown.response.rect, &shown.response);
    enabled && shown.ran
}

/// The right-click menu of a mask in the Masks list.
fn mask_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, id: u32, name: &str, visible: bool, index: usize, count: usize) {
    use craft::ui::display::Divider;
    let mut run = |ui: &mut egui::Ui, key: &str, label: &str, enabled: bool, cmd: &str, p: serde_json::Value| {
        if menu_run(ui, id, key, label, enabled) {
            let _ = app.run(cmd, p);
        }
    };
    run(ui, "duplicate", "Duplicate Mask", true, "mask.duplicate", json!({"id": id}));
    run(ui, "duplicateInvert", "Duplicate and Invert Mask", true, "mask.duplicate", json!({"id": id, "invert": true}));
    run(ui, "invert", "Invert Mask", true, "mask.invert", json!({"id": id}));
    run(ui, "visible", if visible { "Hide Mask" } else { "Show Mask" }, true, "mask.visible", json!({"id": id}));
    Divider::horizontal().show(ui);
    run(ui, "moveUp", "Move Up", index > 0, "mask.move", json!({"id": id, "delta": -1}));
    run(ui, "moveDown", "Move Down", index + 1 < count, "mask.move", json!({"id": id, "delta": 1}));
    Divider::horizontal().show(ui);
    if menu_run(ui, id, "rename", "Rename…", true) {
        app.ui.renaming_mask = Some((id, name.to_string()));
    }
    if menu_run(ui, id, "delete", "Delete Mask", true) {
        delete_mask(app, Some(id));
    }
    // (the same edit path as Delete Mask: one Undo step brings every mask back)
    if menu_run(ui, id, "deleteAll", "Delete All Masks", true) {
        delete_all_masks(app);
    }
}

/// Overlay colours offered as swatches (the colour of the selected one is used for the tint).
pub const OVERLAY_COLORS: [[u8; 3]; 5] = [[230, 30, 40], [40, 200, 70], [40, 110, 240], [250, 210, 30], [255, 255, 255]];
/// The names of [`OVERLAY_COLORS`], in the same order (View ▸ Mask Overlay lists them).
pub const OVERLAY_COLOR_NAMES: [&str; 5] = ["Red", "Green", "Blue", "Yellow", "White"];

/// How the selected mask is shown: overlay mode, colour, opacity, pins.
fn overlay_options(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use craft::ui::choice::{Checkbox, Swatch};
    use craft::ui::contract::{Bind, Entry, Props as _, Show as _};
    use craft::ui::pickers::Select;
    use craft::ui::text::NumberField;
    use craft::ui::value_drag::Slider;
    use lightcraft_pipeline::MaskView;

    let t = Tokens::get(ui.ctx());
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    let view = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr("Overlay")).color(t.text_dim)).selectable(false));
        // Reserve the original dropdown's size and automatic response ID. The SDK owns
        // its list, real focus, proposals and cancellation; only a pick runs the command.
        let g = one_line(ui.painter(), menu_label(view.label()), Tokens::role(ui, TypeRole::Body), t.text_label, f32::INFINITY);
        let (id, rect) = ui.allocate_space(vec2(g.size().x + 44.0, g.size().y.max(20.0)));
        let entries: Vec<_> = MaskView::ALL.into_iter().map(|v| Entry::new(v.name().to_owned(), menu_label(v.label()))).collect();
        let out = Select::new(crate::i18n::tr("Overlay"), Bind::given(view.name().to_owned()), &entries).id(id).enabled(real).show_at(ui, rect);
        if real {
            crate::widgets::register_response("dropdown:maskOverlayMode", out.response.rect, &out.response);
            if ui.is_enabled()
                && let Some(mode) = out.events.committed()
            {
                let _ = app.run("view.maskOverlayMode", json!({"mode": mode}));
            }
        }
    });
    let colored = matches!(view, MaskView::Color | MaskView::ColorOnBw);
    if colored {
        ui.horizontal(|ui| {
            for c in OVERLAY_COLORS {
                let name = format!("maskOverlayColor:{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
                let label = format!("{} #{:02x}{:02x}{:02x}", crate::i18n::tr("Overlay color"), c[0], c[1], c[2]);
                let clicked = {
                    let (id, rect) = ui.allocate_space(vec2(18.0, 18.0));
                    // Palette bytes are encoded sRGB, not linear-light colour values.
                    let color = craft::theme::Srgba::rgb(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
                    let out = Swatch::new(label, color).id(id).selected(app.ui.mask_overlay_color == c).enabled(real).show_at(ui, rect);
                    if real {
                        crate::widgets::register_response(name, out.response.rect, &out.response);
                    }
                    out.clicked
                };
                if real && ui.is_enabled() && clicked {
                    let _ = app.run("view.maskOverlayColor", json!({"color": c}));
                }
            }
            custom_swatch(app, ui, real);
        });
    }
    let spec = ControlSpec {
        id: "ui.maskOverlayOpacity",
        label: "Opacity",
        section: Section::Light,
        min: 0.0,
        max: 100.0,
        default: 50.0,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
    };
    let enabled = colored && app.ui.mask_overlay;
    // Keep the original row geometry and each interactive response ID. Separate SDK
    // slider/number controls retain the existing track and exact-entry locators.
    let w = ui.available_width();
    let (row, _) = ui.allocate_exact_size(vec2(w, t.slider_row_h), Sense::hover());
    let pins_id = ui.next_auto_id();
    let label_rect = Rect::from_min_size(pos2(row.left(), row.top() + 4.0), vec2(w, 18.0));
    let track_rect = Rect::from_min_max(pos2(row.left(), row.top() + 22.0), pos2(row.right(), row.top() + 40.0));
    let value_rect = Rect::from_min_max(pos2(label_rect.right() - 64.0, label_rect.top()), label_rect.max);
    // the reset hit area is the caption: the value field over the end of the row keeps its own presses
    let label_hit = Rect::from_min_max(label_rect.min, pos2(value_rect.left(), label_rect.bottom()));
    let id = ui.scope_id().with(spec.id);
    let mut value = app.ui.mask_overlay_opacity as f64;
    let label = Hit::new("maskOverlayOpacityLabel", crate::i18n::tr_format!("Reset {name}", name = crate::i18n::tr("Opacity")))
        .id(id.with("label"))
        .enabled(real && enabled)
        .show_at(ui, label_hit);
    let label = if enabled && real {
        label.on_hover_text(crate::i18n::tr_format!("{name} — double-click to reset it", name = crate::i18n::tr("Opacity")))
    } else {
        label
    };
    ui.painter().text(
        label_rect.left_center(),
        egui::Align2::LEFT_CENTER,
        crate::i18n::tr("Opacity"),
        Tokens::role(ui, TypeRole::Body),
        if enabled { t.text_label } else { t.text_disabled },
    );
    let out = Slider::new(Bind::bound(&mut value).reset(spec.default), spec.min..=spec.max)
        .id(id)
        .label(crate::i18n::tr("Opacity"))
        .step(spec.step)
        .enabled(real && enabled)
        .show_at(ui, track_rect);
    note_focused_slider(ui.ctx(), out.response.id);
    let field = NumberField::new(
        crate::i18n::tr_format!("{name} value", name = crate::i18n::tr("Opacity")),
        Bind::given(Some(value)).reset(Some(spec.default)),
    )
    .id(id.with("value"))
    .range(spec.min..=spec.max)
    .step(spec.step)
    // A display suffix alone does not teach NumberField to parse percent text.
    // Percent has factor 1 here: both bare 63 and 63% keep the host's 0..100 units.
    .unit_kind(craft::ui::runtime::env::UnitKind::Percent)
    .unit("%")
    .snap_typed(true)
    .fixed_decimals(0)
    .commit_decimals(0)
    .enabled(real && enabled)
    .show_at(ui, value_rect);
    if real {
        crate::widgets::slider_wheel::consume_claim(ui, [out.response.id, field.response.id]);
        crate::widgets::register_response("sliderLabel:ui.maskOverlayOpacity", label.rect, &label);
        crate::widgets::register_response("slider:ui.maskOverlayOpacity", out.response.rect, &out.response);
        crate::widgets::register_response("sliderValue:ui.maskOverlayOpacity", field.response.rect, &field.response);
        crate::widgets::register_response("sliderField:ui.maskOverlayOpacity", field.response.rect, &field.response);
        if enabled && ui.is_enabled() {
            if label.double_clicked() {
                value = spec.default;
            } else if let Some(Some(next)) = field.events.committed() {
                // The original exact-entry field applies only on Return/blur, unlike
                // the live track. A proposal is not a committed per-view edit.
                value = *next;
            }
            // Opacity has always been a per-view value, not a develop command or
            // history entry. Local binding isolates speculative slider passes.
            if value.is_finite() {
                app.ui.mask_overlay_opacity = value as f32;
            }
        }
    }
    // every visible mask at once, as Ctrl+Shift+O does
    let all = app.ui.mask_overlay_all;
    let all_mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let all_base = crate::i18n::tr("Show all overlays");
    let all_tip = match crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "view.maskOverlayAll") {
        Some(sc) => format!("{all_base} ({})", crate::menubar::shortcut_text(sc, all_mac)),
        None => all_base.to_string(),
    };
    let all_changed = {
        let out = Checkbox::new(Bind::given(all)).id_salt("mask-overlay-all").label(all_base.to_owned()).enabled(real).show(ui);
        if real {
            crate::widgets::register_response("button:maskOverlayAll", out.response.rect, &out.response);
        }
        out.response.clone().on_hover_text(all_tip);
        out.events.committed().is_some()
    };
    if real && ui.is_enabled() && all_changed {
        app.ui.mask_overlay_all = !all;
    }
    let mut pins = app.ui.mask_pins;
    let changed = {
        let out = Checkbox::new(Bind::given(pins)).id(pins_id).label(crate::i18n::tr("Show Pins")).enabled(real).show(ui);
        if real {
            crate::widgets::register_response("check:maskPins", out.response.rect, &out.response);
        }
        if let Some(next) = out.events.committed() {
            pins = *next;
            true
        } else {
            false
        }
    };
    if real && ui.is_enabled() && changed {
        let _ = app.run("view.maskPins", json!({"show": pins}));
    }
    if app.ui.mask_pins {
        // The existing shared tool overlay preference remains owned by the crop/tool lane.
        super::right::tool_overlay_options(app, ui);
    }
}

/// The swatch after the presets: the user's own overlay colour, with the editor that picks it. Until one
/// is picked it is a plus that only opens the editor.
fn custom_swatch(app: &mut LightcraftApp, ui: &mut egui::Ui, real: bool) {
    use crate::dialogs::settings::controls as editor;
    use craft::ui::choice::Swatch;

    let t = Tokens::get(ui.ctx());
    let owner = editor::owner("maskOverlayColor");
    // one id with and without a colour, so the open editor and the focus survive the first pick
    let id = ui.scope_id().with("maskOverlayColorCustom");
    let (_, rect) = ui.allocate_space(vec2(18.0, 18.0));
    let custom = app.ui.overlay_custom_color();
    let mut words = crate::i18n::tr("Custom overlay color").to_owned();
    let (response, clicked) = if let Some(c) = custom {
        words = format!("{words} #{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
        let [r, g, b] = editor::draft(ui, owner).unwrap_or(c);
        let color = craft::theme::Srgba::rgb(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
        let out = Swatch::new(words.clone(), color).id(id).selected(app.ui.mask_overlay_color == c).enabled(real).show_at(ui, rect);
        (out.response.clone().on_hover_text(words.clone()), out.clicked)
    } else {
        let out = HitArea::new(words.clone(), id).enabled(real).show_at(ui, rect);
        // while the editor's slider is dragged on the first pick, the face follows the draft colour
        let draft = editor::draft(ui, owner);
        // data: the colour being picked
        let face = draft.map_or(if out.hovered() { t.hover } else { t.button }, |[r, g, b]| egui::Color32::from_rgb(r, g, b));
        ui.painter().rect_filled(rect, 4.0, face);
        ui.painter().rect_stroke(rect, 4.0, Stroke::new(1.0, t.swatch_border), egui::StrokeKind::Inside);
        if draft.is_none() {
            paint(ui.painter(), rect.shrink(2.0), Icon::Plus, if ui.is_enabled() { t.text_label } else { t.text_disabled });
        }
        out.face_under_ring();
        let clicked = out.clicked();
        (out.on_hover_text(words.clone()).response, clicked)
    };
    if !real {
        return;
    }
    crate::widgets::register_response("maskOverlayColor:custom", rect, &response);
    let clicked = clicked && ui.is_enabled();
    if clicked && let Some(c) = custom {
        let _ = app.run("view.maskOverlayColor", json!({"color": c}));
    }
    let value = custom.unwrap_or(app.ui.mask_overlay_color);
    if let Some(rgb) = editor::colour_editor(ui, owner, "maskOverlayCustom", words, value, &response, clicked) {
        let _ = app.run("view.maskOverlayColor", json!({"color": rgb}));
    }
}

#[cfg(test)]
#[path = "mask_overlay_options_flow_tests.rs"]
mod mask_overlay_options_flow_tests;

/// Controls for a range component: the selected range (two handles over a dark → light bar),
/// Smoothness, and Show Luminance Map; colour ranges get Refine.
fn range_controls(app: &mut LightcraftApp, ui: &mut egui::Ui, comp: usize, shape: &MaskShape) {
    // Keep this adapter local: other panels and the custom two-handle input have their own owners.
    fn scalar(
        app: &mut LightcraftApp,
        ui: &mut egui::Ui,
        comp: usize,
        spec: &ControlSpec,
        value: f64,
        mut set: impl FnMut(&mut LightcraftApp, f64) -> Result<serde_json::Value, String>,
    ) {
        use craft::behavior::{EditEvent, NumberCodec, Reader};
        use craft::ui::contract::{Bind, Props as _, Show as _};
        use craft::ui::{text::NumberField, value_drag::Slider};

        #[derive(Clone)]
        struct Visit {
            owner: (u64, Option<PhotoId>, Option<u32>),
            revision: u64,
            epoch: u64,
            pass: u64,
            drag: Option<SliderInteraction>,
        }
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        let owner = (app.session.library_generation(), app.session.active(), app.session.active_mask);
        let key = ui.scope_id().with(("mask-range-visit", comp, spec.id));
        let revision = app.session.catalog.revision;
        let pass = ui.ctx().cumulative_pass_nr();
        let mut visit = ui.data(|d| d.get_temp::<Visit>(key)).unwrap_or(Visit { owner, revision, epoch: 0, pass, drag: None });
        // (the window's drag is not a screenshot's offscreen frame's to end or to move)
        if app.drawing_offscreen {
            visit.drag = None;
        }
        // (a row that was not drawn for a while: its drag was ended then, and what is typed next is no release of it)
        let retired = visit.pass != pass && visit.pass.checked_add(1) != Some(pass);
        if visit.owner != owner || visit.revision != revision || retired {
            // A foreign document/structural edit gives the slot a fresh SDK identity. Do not
            // cancel an old engine snapshot over a later edit; finish it without replaying input.
            if real && let Some(drag) = visit.drag.take() {
                release_mask_drag(app, spec, &drag, None, &mut set);
            }
            visit = Visit { owner, revision: app.session.catalog.revision, epoch: visit.epoch.wrapping_add(1), pass, drag: None };
        }
        let t = Tokens::get(ui.ctx());
        let width = ui.available_width();
        let (row, _) = ui.allocate_exact_size(vec2(width, t.slider_row_h), Sense::hover());
        let label_rect = Rect::from_min_size(pos2(row.left() + 24.0, row.top() + 4.0), vec2(width - 46.0, 18.0));
        let track_rect = Rect::from_min_max(pos2(row.left() + 24.0, row.top() + 22.0), pos2(row.right() - 22.0, row.top() + 40.0));
        let value_rect = Rect::from_min_max(pos2(label_rect.right() - 64.0, label_rect.top()), label_rect.max);
        // the reset hit area is the caption: the value field over the end of the row keeps its own presses
        let label_hit = Rect::from_min_max(label_rect.min, pos2(value_rect.left(), label_rect.bottom()));
        let id = ui.scope_id().with(("mask-range", owner, comp, spec.id, visit.epoch));
        let enabled = real && ui.is_enabled();
        let caption = crate::i18n::tr(spec.label);
        let label = Hit::new(&format!("maskRangeLabel:{comp}:{}", spec.id), crate::i18n::tr_format!("Reset {name}", name = caption))
            .id(id.with("label"))
            .enabled(enabled)
            .show_at(ui, label_hit);
        let label = label.on_hover_text(crate::i18n::tr_format!("{name} — double-click to reset it", name = caption));
        ui.painter().text(
            label_rect.left_center(),
            egui::Align2::LEFT_CENTER,
            caption,
            Tokens::role(ui, TypeRole::Body),
            if enabled { t.text_label } else { t.text_disabled },
        );
        let track = Slider::new(Bind::given(value).reset(spec.default), spec.min..=spec.max)
            .id(id)
            .label(caption)
            .step(spec.step)
            .enabled(enabled)
            .show_at(ui, track_rect);
        note_focused_slider(ui.ctx(), track.response.id);
        let number_spec = *spec;
        let field = NumberField::new(crate::i18n::tr_format!("{name} value", name = caption), Bind::given(Some(value)).reset(Some(spec.default)))
            .id(id.with("value"))
            .range(spec.min..=spec.max)
            .step(spec.step)
            .codec(
                NumberCodec::new(Reader::new(), usize::from(spec.decimals)).parse_with(move |text| crate::widgets::typed_value(&number_spec, text)),
            )
            .snap_typed(true)
            .fixed_decimals(usize::from(spec.decimals))
            .commit_decimals(usize::from(spec.decimals))
            .enabled(enabled)
            .show_at(ui, value_rect);
        if !real {
            return;
        }
        crate::widgets::slider_wheel::consume_claim(ui, [track.response.id, field.response.id]);
        for (prefix, response) in
            [("slider", &track.response), ("sliderValue", &field.response), ("sliderField", &field.response), ("sliderLabel", &label)]
        {
            // Keep legacy aliases and additionally disambiguate repeated component controls.
            crate::widgets::register_response(format!("{prefix}:{}", spec.id), response.rect, response);
            crate::widgets::register_response(format!("{prefix}:maskRange:{comp}:{}", spec.id), response.rect, response);
        }
        fn apply<T>(
            app: &mut LightcraftApp,
            spec: &ControlSpec,
            event: &EditEvent<T>,
            drag: &mut Option<SliderInteraction>,
            live_begin: bool,
            number: impl Fn(&T) -> Option<f64>,
            set: &mut impl FnMut(&mut LightcraftApp, f64) -> Result<serde_json::Value, String>,
        ) {
            match event {
                EditEvent::Begin { .. } if live_begin => {
                    if let Some(begun) = begin_mask_drag(app, spec) {
                        *drag = Some(begun);
                    }
                }
                EditEvent::Update { value, .. } if drag.as_ref().is_some_and(|drag| captured_slider_is_live(app, drag)) => {
                    if let Some(value) = number(value).filter(|value| value.is_finite()) {
                        let _ = set(app, value);
                    }
                }
                EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } => {
                    let after = number(after).filter(|value| value.is_finite());
                    match (drag.take(), after) {
                        (Some(drag), Some(value)) => release_mask_drag(app, spec, &drag, Some(value), set),
                        // Clearing an optional field is not a numeric zero. A live edit
                        // with no final value restores its snapshot; a draft does nothing.
                        (Some(drag), None) => cancel_captured_slider(app, &drag),
                        (None, Some(value)) => {
                            let _ = set(app, value);
                        }
                        (None, None) => {}
                    }
                }
                EditEvent::Cancel { .. } => {
                    if let Some(drag) = drag.take() {
                        cancel_captured_slider(app, &drag);
                    }
                }
                _ => {}
            }
        }
        if enabled && !app.drawing_offscreen {
            for event in &track.events {
                apply(app, spec, event, &mut visit.drag, true, |value| Some(*value), &mut set);
            }
            // Typing drafts stay local until commit, as in the original native field.
            // A pointer scrub or wheel run does begin a live engine interaction and keeps one Undo step.
            let live_number = ui.input(|i| i.pointer.primary_down() || i.events.iter().any(|event| matches!(event, egui::Event::MouseWheel { .. })));
            for event in &field.events {
                apply(app, spec, event, &mut visit.drag, live_number, |value| *value, &mut set);
            }
            if label.double_clicked() {
                let _ = set(app, spec.default);
                if let Some(drag) = visit.drag.take() {
                    release_mask_drag(app, spec, &drag, None, &mut set);
                }
            }
        } else if let Some(drag) = visit.drag.take() {
            cancel_captured_slider(app, &drag);
        }
        if let Some(drag) = &visit.drag {
            mask_drag_shown(app, ui.ctx(), drag);
        }
        visit.revision = app.session.catalog.revision;
        visit.pass = pass;
        ui.data_mut(|d| d.insert_temp(key, visit));
    }
    let t = Tokens::get(ui.ctx());
    let update = |app: &mut LightcraftApp, shape: MaskShape| {
        let _ = app.run("mask.update", json!({"component": comp, "shape": shape}));
    };
    match shape {
        MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
            ui.label(egui::RichText::new(crate::i18n::tr("Select Luminance Range")).color(t.text_dim).font(Tokens::role(ui, TypeRole::Label)));
            let (lo, hi) = (*lo, *hi);
            let w = ui.available_width().min(240.0);
            let (_, rect) = ui.allocate_space(vec2(w, 18.0));
            // another photo's or mask's handles are another widget: a held drag does not carry over to them
            let owner = (app.session.library_generation(), app.session.active(), app.session.active_mask);
            let resp = Hit::new(&format!("lumRange:{comp}"), crate::i18n::tr("Select Luminance Range"))
                .id(ui.scope_id().with(("lumRange", owner, comp)))
                .drag(true)
                .show_at(ui, rect);
            let p = ui.painter();
            // dark → light ramp, the selected span outlined
            let n = 24;
            for k in 0..n {
                let a = k as f32 / n as f32;
                let r = Rect::from_min_max(
                    pos2(rect.left() + a * w, rect.top() + 4.0),
                    pos2(rect.left() + (a + 1.0 / n as f32) * w + 0.5, rect.bottom() - 4.0),
                );
                let g = (a * 255.0) as u8;
                // data: the luminance the range selects
                p.rect_filled(r, 0.0, egui::Color32::from_gray(g));
            }
            let x = |v: f64| rect.left() + v.clamp(0.0, 1.0) as f32 * w;
            p.rect_stroke(
                Rect::from_min_max(pos2(x(lo), rect.top() + 2.0), pos2(x(hi), rect.bottom() - 2.0)),
                2.0,
                Stroke::new(1.5, t.accent),
                egui::StrokeKind::Middle,
            );
            for v in [lo, hi] {
                p.circle_filled(pos2(x(v), rect.center().y), 5.0, t.photo_mark);
                p.circle_stroke(pos2(x(v), rect.center().y), 5.0, Stroke::new(1.0, t.photo_shade));
            }
            // Choose at the press position, then keep that handle for the entire drag. Testing
            // proximity on every frame can move the opposite endpoint after a fast/crossing drag.
            let handle_id = resp.id.with("luminance-handle");
            let drag_key = handle_id.with("drag");
            // the two handles share one drag, bound to the interaction it began like the sliders'
            let range = ControlSpec {
                id: "lumRange",
                label: "Luminance Range",
                section: Section::Light,
                min: 0.0,
                max: 1.0,
                default: 0.0,
                step: 0.01,
                decimals: 2,
                track: Track::Plain,
            };
            let nearer_low = |px: f32| (px - x(lo)).abs() <= (px - x(hi)).abs();
            if resp.drag_started() {
                if let Some(origin) = ui.input(|i| i.pointer.press_origin()) {
                    ui.data_mut(|d| d.insert_temp(handle_id, nearer_low(origin.x)));
                }
                match begin_mask_drag(app, &range) {
                    Some(drag) => {
                        ui.data_mut(|d| d.insert_temp(drag_key, drag));
                    }
                    None => ui.data_mut(|d| d.remove::<SliderInteraction>(drag_key)),
                }
            }
            // (a drag's position is the framework's: egui drops its own drag when another button comes up)
            let replaced =
                resp.dragged() && ui.data(|d| d.get_temp::<SliderInteraction>(drag_key)).is_some_and(|drag| !captured_slider_is_live(app, &drag));
            if (resp.dragged() || resp.clicked())
                && !replaced
                && let Some(pos) = if resp.dragged() { resp.drag_pos() } else { resp.interact_pointer_pos() }
            {
                let v = (((pos.x - rect.left()) / w) as f64).clamp(0.0, 1.0);
                let low =
                    if resp.dragged() { ui.data(|d| d.get_temp::<bool>(handle_id)).unwrap_or_else(|| nearer_low(pos.x)) } else { nearer_low(pos.x) };
                let (nlo, nhi) = if low { (v.min((hi - 0.01).max(0.0)), hi) } else { (lo, v.max((lo + 0.01).min(1.0))) };
                update(app, MaskShape::LuminanceRange { lo: nlo, hi: nhi, lo_feather: *lo_feather, hi_feather: *hi_feather });
            }
            if resp.drag_ended()
                && let Some(drag) = ui.data(|d| d.get_temp::<SliderInteraction>(drag_key))
            {
                ui.data_mut(|d| {
                    d.remove::<bool>(handle_id);
                    d.remove::<SliderInteraction>(drag_key);
                });
                release_mask_drag(app, &range, &drag, None, |_, _| Ok(serde_json::Value::Null));
            }
            if let Some(drag) = ui.data(|d| d.get_temp::<SliderInteraction>(drag_key)) {
                mask_drag_shown(app, ui.ctx(), &drag);
            }
            // Smoothness: both falloffs at once
            let smooth = ControlSpec {
                id: "smoothness",
                label: "Smoothness",
                section: Section::Light,
                min: 0.0,
                max: 100.0,
                default: 20.0,
                step: 1.0,
                decimals: 0,
                track: Track::Plain,
            };
            let cur = ((lo_feather + hi_feather) / 2.0 / 0.5 * 100.0).clamp(0.0, 100.0);
            scalar(app, ui, comp, &smooth, cur, |app, v| {
                let f = v / 100.0 * 0.5;
                app.run("mask.update", json!({"component": comp, "shape": MaskShape::LuminanceRange { lo, hi, lo_feather: f, hi_feather: f }}))
            });
            let mut map = app.ui.mask_overlay && app.ui.mask_overlay_mode == "colorOnBw";
            let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
            let changed = {
                use craft::ui::contract::{Bind, Props as _, Show as _};
                let out = craft::ui::choice::Checkbox::new(Bind::given(map))
                    .id_salt(("luminance-map", app.session.library_generation(), app.session.active(), app.session.active_mask, comp))
                    .label(crate::i18n::tr("Show Luminance Map"))
                    .enabled(real)
                    .show(ui);
                if real {
                    crate::widgets::register_response(format!("check:lumMap{comp}"), out.response.rect, &out.response);
                }
                if let Some(next) = out.events.committed() {
                    map = *next;
                    true
                } else {
                    false
                }
            };
            if real && ui.is_enabled() && changed {
                // the luminance map: the photo in black & white with the selected range tinted
                if map {
                    app.ui.luminance_map_restore = Some((app.ui.mask_overlay, app.ui.mask_overlay_mode.clone()));
                    app.ui.mask_overlay = true;
                    app.ui.mask_overlay_mode = "colorOnBw".into();
                } else {
                    let (on, mode) = app.ui.luminance_map_restore.take().unwrap_or((false, "color".into()));
                    app.ui.mask_overlay = on;
                    app.ui.mask_overlay_mode = if mode == "colorOnBw" { "color".into() } else { mode };
                }
            }
        }
        MaskShape::Object { edge, .. } | MaskShape::Prompt { edge, .. } => {
            // Edge: how crisp the selection's border is (−100 hard … 0 as computed … 100 soft)
            let spec = ControlSpec {
                id: "edge",
                label: "Edge",
                section: Section::Light,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                track: Track::Centered,
            };
            let base = shape.clone();
            scalar(app, ui, comp, &spec, *edge, |app, v| {
                let mut s = base.clone();
                if let MaskShape::Object { edge, .. } | MaskShape::Prompt { edge, .. } = &mut s {
                    *edge = v.clamp(-100.0, 100.0);
                }
                app.run("mask.update", json!({"component": comp, "shape": s}))
            });
            ui.label(
                egui::RichText::new(crate::i18n::tr("− harder border · + softer border")).color(t.text_dim).font(Tokens::role(ui, TypeRole::Caption)),
            );
        }
        MaskShape::ColorRange { samples, refine } => {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(crate::i18n::tr_format!("{} sample{}", samples.len(), if samples.len() == 1 { "" } else { "s" }))
                        .color(t.text_dim)
                        .font(Tokens::role(ui, TypeRole::Label)),
                );
                // (each Color Range of the mask has its own button: only the one being sampled shows as on)
                let picking = app.ui.tool == "colorRange" && color_range_component(app) == Some(comp);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let id = format!("colorPick{comp}");
                    let hint = crate::i18n::tr("Click or drag over the photo to pick colours; ⇧ adds more (up to 64)");
                    // the button's name is "Pick"; the hover text says how to pick
                    let pick = crate::widgets::icon_button_filled(ui, &id, Icon::Picker, vec2(36.0, 26.0), picking, true, "Pick").on_hover_text(hint);
                    if !measuring(ui) {
                        crate::widgets::register_response(format!("button:{id}"), pick.response.rect, &pick.response);
                        // what a screen reader adds to the name
                        ui.ctx().accesskit_node_builder(pick.response.id, |node| {
                            node.set_description(hint.to_owned());
                        });
                    }
                    if pick.clicked() {
                        app.ui.tool = if picking { String::new() } else { "colorRange".into() };
                        aim_color_range(app, comp);
                    }
                });
            });
            let spec = ControlSpec {
                id: "refine",
                label: "Refine",
                section: Section::Color,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                track: Track::Plain,
            };
            let samples = samples.clone();
            scalar(app, ui, comp, &spec, *refine, |app, v| {
                app.run("mask.update", json!({"component": comp, "shape": MaskShape::ColorRange { samples: samples.clone(), refine: v }}))
            });
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "mask_range_controls_flow_tests.rs"]
mod mask_range_controls_flow_tests;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ComponentMenuTarget {
    library: u64,
    photo: Option<PhotoId>,
    revision: u64,
    mask: u32,
    component: usize,
}

impl ComponentMenuTarget {
    fn current(app: &LightcraftApp, mask: u32, component: usize) -> Self {
        Self { library: app.session.library_generation(), photo: app.session.active(), revision: app.session.catalog.revision, mask, component }
    }
    fn live(self, app: &LightcraftApp) -> bool {
        self == Self::current(app, self.mask, self.component)
            && app.session.active_mask == Some(self.mask)
            && self
                .photo
                .and_then(|id| app.session.develop_of(id))
                .is_some_and(|d| d.masks.iter().any(|m| m.id == self.mask && m.components.get(self.component).is_some()))
    }
    fn key(self) -> (u64, Option<PhotoId>, u64, u32, usize) {
        (self.library, self.photo, self.revision, self.mask, self.component)
    }
}

enum ComponentRowAction {
    Command(serde_json::Value),
    Rename,
}

#[allow(clippy::too_many_arguments)]
fn component_row_popup(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    row: &egui::Response,
    more: &egui::Response,
    mask: u32,
    k: usize,
    label: &str,
    count: usize,
) {
    use craft::ui::contract::{Props as _, ShowContainer as _, Trigger};
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return;
    }
    let target = ComponentMenuTarget::current(app, mask, k);
    if row.secondary_clicked() && crate::widgets::carrying(ui.ctx()) {
        return;
    }
    let owner_key = ui.scope_id().with(("mask-component-captured-owner", row.id, more.id));
    let mut captured = ui.data(|d| d.get_temp::<ComponentMenuTarget>(owner_key)).unwrap_or(target);
    let interactive = captured == target && captured.live(app);
    let mut pending = None;
    let mut targets = Vec::new();
    let mut body_layer = None;
    // Keep SDK-owned opener state: an explicit false open binding bypasses opener triggers.
    // This id belongs to the opener slot, not the target currently occupying that row.
    let shown = craft::ui::menu::Menu::context(crate::i18n::tr("Component options"), row)
        .opened_by(more, Trigger::Click)
        .id_salt(("mask-component-menu", row.id, more.id))
        .show(ui, |ui, menu| {
            if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
                body_layer = Some(ui.layer_id());
            }
            ui.add_enabled_ui(interactive, |ui| {
                pending = component_row_menu(app, ui, captured, label, count, &mut targets);
            });
            if pending.is_some() {
                menu.request_close();
            }
        });
    let opening = craft::ui::runtime::overlay::opening(ui.ctx(), shown.output.response.id);
    let active = body_layer.and_then(|layer| egui::AreaState::load(ui.ctx(), layer.id)).is_some_and(|state| state.interactable);
    if opening && body_layer.is_some() {
        // Only the SDK's genuine open transition establishes a new document owner.
        captured = target;
        ui.data_mut(|d| d.insert_temp(owner_key, captured));
    } else if !interactive && active {
        craft::ui::runtime::overlay::request_close(ui.ctx(), shown.output.response.id, craft::ui::runtime::overlay::CloseReason::Requested);
    }
    #[cfg(test)]
    {
        let receipt = format!(
            "pass={} context_clicked={} options_pressed={} options_clicked={} body={body_layer:?} sdk_id={:?} opening={opening} active={active} interactive={interactive} captured={:?} target={:?}",
            ui.ctx().cumulative_pass_nr(),
            row.secondary_clicked(),
            more.is_pointer_button_down_on(),
            more.clicked(),
            shown.output.response.id,
            captured.key(),
            target.key()
        );
        ui.data_mut(|d| d.insert_temp(egui::Id::unique(("mask-component-opener-diagnostic", mask, k)), receipt));
    }

    // A closing/fading body may still paint. Only CURRENT interactable real layers publish
    // automation or app effects; query after the menu has updated its AreaState.
    for (name, response) in targets {
        if interactive && egui::AreaState::load(ui.ctx(), response.layer_id.id).is_some_and(|state| state.interactable) {
            crate::widgets::register_response(name, response.rect, &response);
        }
    }
    if let Some((action, layer)) = pending
        && ui.is_enabled()
        && interactive
        && !opening
        && captured.live(app)
        && egui::AreaState::load(ui.ctx(), layer.id).is_some_and(|state| state.interactable)
    {
        match action {
            ComponentRowAction::Command(p) => {
                let _ = app.run("mask.component", p);
            }
            ComponentRowAction::Rename => {
                app.ui.renaming_component = Some((mask, k, label.to_owned()));
            }
        }
    }
}

fn component_action(ui: &mut egui::Ui, target: ComponentMenuTarget, key: &str, text: &str, targets: &mut Vec<(String, egui::Response)>) -> bool {
    let (mask, k) = (target.mask, target.component);
    use craft::ui::contract::{Props as _, Show as _};
    let out = craft::ui::menu::MenuItem::new(menu_label(text).to_owned())
        .id_salt(("mask-component-action", target.key(), key))
        .enabled(ui.is_enabled())
        .show(ui);
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return false;
    }
    let ran = ui.is_enabled() && out.ran;
    targets.push((format!("maskComponent:{mask}:{k}:{key}"), out.response));
    ran
}

/// The right-click / "…" action body. The host owns lifetime, target identity and dispatch.
fn component_row_menu(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    target: ComponentMenuTarget,
    label: &str,
    count: usize,
    targets: &mut Vec<(String, egui::Response)>,
) -> Option<(ComponentRowAction, egui::LayerId)> {
    use craft::ui::display::Divider;
    let (mask, k) = (target.mask, target.component);
    let mut action = None;
    for (key, text) in
        [("invert", crate::i18n::tr("Invert").to_owned()), ("duplicate", crate::i18n::tr_format!("Duplicate \"{label}\"", label = label))]
    {
        if component_action(ui, target, key, &text, targets) {
            action = Some((ComponentRowAction::Command(json!({"id":mask,"component":k,"action":key})), ui.layer_id()));
        }
    }
    if k > 0 {
        let head = Menu::submenu_row_enabled(ui, crate::i18n::tr("Mode"), ui.is_enabled(), |ui, _| {
            for (op, text) in [("add", "Add"), ("subtract", "Subtract"), ("intersect", "Intersect")] {
                if component_action(ui, target, op, text, targets) {
                    action = Some((ComponentRowAction::Command(json!({"id":mask,"component":k,"action":"op","op":op})), ui.layer_id()));
                }
            }
        });
        if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
            targets.push((format!("maskComponent:{mask}:{k}:mode"), head.response));
        }
    }
    // Keep the existing component-creation menus and their model/download policy unchanged.
    for (label, op) in [("Intersect with", "intersect"), ("Subtract", "subtract")] {
        Menu::submenu_row_enabled(ui, crate::i18n::tr(label), ui.is_enabled(), |ui, _| {
            component_menu(app, ui, op, ("mask-component-row", op, target.key()))
        });
    }
    Divider::horizontal().show(ui);
    if component_action(ui, target, "rename", crate::i18n::tr("Rename…"), targets) {
        action = Some((ComponentRowAction::Rename, ui.layer_id()));
    }
    let del = if count == 1 {
        crate::i18n::tr_format!("Delete \"{label}\" (and the mask)", label = label)
    } else {
        crate::i18n::tr_format!("Delete \"{label}\"", label = label)
    };
    if component_action(ui, target, "delete", &del, targets) {
        action = Some((ComponentRowAction::Command(json!({"id":mask,"component":k,"action":"delete"})), ui.layer_id()));
    }
    action
}

/// Whether the SAM 3 model is missing in a build that could use it: then the download is
/// offered (with `then` to start afterwards) instead of starting an AI mask.
fn needs_model(app: &mut LightcraftApp, kind: &str, op: &str) -> bool {
    let seg = &app.session.segmenter;
    let missing = lightcraft_engine::segment::Segmenter::AVAILABLE && seg.remote_endpoint().is_none() && seg.dir.is_some() && !seg.installed();
    if missing {
        app.offer_sam_download(Some((kind, op)));
    }
    missing
}

/// Start an Object selection (SAM 3 clicks): a new mask, or a component of the selected one
/// combined by `op`; the photo is analyzed meanwhile (in the background).
pub(crate) fn start_object(app: &mut LightcraftApp, ctx: &egui::Context, op: &str) {
    if needs_model(app, "object", op) {
        return;
    }
    let r = if op == "new" {
        app.run_typed("mask.add", json!({"kind": "object"}))
    } else {
        app.run_typed("mask.addComponent", json!({"op": op, "kind": "object"}))
    };
    match r {
        Ok(_) => {
            app.ui.tool = "object".into();
            tool_hint(app, ctx, crate::i18n::tr("Click the object to select it · ⌥-click leaves a part out"));
        }
        Err(e) => app.ai_error(ctx, e, Some(("object", op))),
    }
}

/// Start an AI mask of `kind` (object|prompt) combined by `op` (new|add|subtract|intersect),
/// after the model was installed.
pub(crate) fn begin_ai(app: &mut LightcraftApp, kind: &str, op: &str) -> Result<serde_json::Value, String> {
    match kind {
        "object" => {
            let r = if op == "new" {
                app.run("mask.add", json!({"kind": "object"}))
            } else {
                app.run("mask.addComponent", json!({"op": op, "kind": "object"}))
            }?;
            app.ui.tool = "object".into();
            Ok(r)
        }
        _ => {
            app.ui.describe = Some((op.to_string(), String::new()));
            Ok(serde_json::Value::Null)
        }
    }
}

/// Open the Describe field (a new mask, or a component combined by `op`).
pub(crate) fn start_describe(app: &mut LightcraftApp, op: &str) {
    if needs_model(app, "prompt", op) {
        return;
    }
    app.ui.describe = Some((op.to_string(), String::new()));
}

/// The SAM model's download, `width` wide. The label is a percentage once the size is known and
/// just the model's name before, so the bar keeps its height and its accessible name.
pub(crate) fn sam_download_bar(ui: &mut egui::Ui, done: u64, total: u64, width: f32) -> egui::Response {
    let fraction = crate::progress::fraction_of(done, total);
    let label = match fraction {
        Some(f) => format!("SAM 3: {} %", crate::progress::percent(f)),
        None => "SAM 3".to_string(),
    };
    crate::progress::Progress::new(fraction).label(label).width(width).widget("maskSamProgress").show(ui)
}

/// Whether the segmenter has work (loading, analyzing, a request, a detail pass running or waiting
/// to start): nothing new starts then.
fn segmenter_working(analyzing: bool, busy: bool, detail_busy: bool, detail_due: bool) -> bool {
    analyzing || busy || detail_busy || detail_due
}

/// Enter in the Describe field is the Select button: it starts nothing while the segmenter works.
fn enter_submits(working: bool, lost_focus: bool, enter_pressed: bool) -> bool {
    !working && lost_focus && enter_pressed
}

/// The Describe field: type what to select ("sky", "the red car") and press Return.
fn describe_field(app: &mut LightcraftApp, ui: &mut egui::Ui, new_mask: bool) {
    use craft::ui::buttons::Button;
    let Some((op, mut text)) = app.ui.describe.clone() else { return };
    // a new mask's field sits under the tiles; one that combines, under the selected mask
    if (op == "new") != new_mask {
        return;
    }
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    ui.add_space(gap.item);
    let prompt = match op.as_str() {
        "subtract" => "Describe what to leave out",
        "intersect" => "Describe what to keep",
        _ => "Describe what to select",
    };
    ui.label(crate::i18n::tr(prompt));
    let mut submit = false;
    let mut cancelled = false;
    // the (translated) Select button is placed first, at the right; the field takes what is left
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let seg = &app.session.segmenter;
        let working = segmenter_working(seg.analyzing(), seg.busy(), seg.detail_busy(), app.ui.detail_due.is_some());
        let go = Button::new(crate::i18n::tr("Select").to_owned())
            .id(egui::Id::unique("button:maskDescribeGo"))
            .size(craft::theme::ControlSize::Sm)
            .loading(working)
            .show(ui);
        if !measuring(ui) {
            crate::widgets::register_response("button:maskDescribeGo", go.response.rect, &go.response);
            if ui.is_enabled() && go.clicked() {
                submit = true;
            }
        }
        let r = crate::text_field::TextField::singleline("maskDescribe", &mut text)
            .hint(crate::i18n::tr("e.g. sky · the red car · car, road"))
            .width(ui.available_width())
            .show(ui);
        if !r.editing && r.ending.is_none() && text.is_empty() {
            crate::text_field::focus_id(ui.ctx(), r.response.id);
        }
        // Enter is the Select button: nothing starts while the segmenter is working
        if enter_submits(working, r.ending.is_some(), r.ending == Some(crate::text_field::Ending::Return)) {
            submit = true;
        }
        cancelled = r.cancelled();
    });
    if cancelled || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.ui.describe = None;
        return;
    }
    app.ui.describe = Some((op.clone(), text.clone()));
    if submit && !text.trim().is_empty() {
        let r = if op == "new" {
            app.run_typed("mask.add", json!({"kind": "prompt", "text": text}))
        } else {
            app.run_typed("mask.addComponent", json!({"op": op, "kind": "prompt", "text": text}))
        };
        match r {
            // the mask appears when the model has found it (a detail pass follows)
            Ok(_) => app.ui.describe = None,
            Err(e) => app.ai_error(ui.ctx(), e, Some(("prompt", op.as_str()))),
        }
    }
}

/// The menu a button opens: the framework's, opened by the button's own activation (the pointer, a long
/// press and the keyboard alike) and closed by Escape, a click away or a pick. `key` tells this opener's
/// menu from the others'. Nothing is drawn while only measuring.
fn opener_menu(
    ui: &mut egui::Ui,
    opener: &egui::Response,
    key: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    mut body: impl FnMut(&mut egui::Ui),
) {
    use craft::ui::contract::{Bind, Trigger};
    if measuring(ui) {
        return;
    }
    // The open state lives here, a pass at a time: a menu whose opener stops drawing closes.
    let pass = ui.ctx().cumulative_pass_nr();
    let open_id = opener.id.with("mask-opener-menu-open");
    let mut open = ui
        .data(|d| d.get_temp::<(u64, bool)>(open_id))
        .filter(|(last, _)| *last == pass || last.saturating_add(1) == pass)
        .is_some_and(|(_, open)| open);
    // Escape closes it while the keyboard is still on the button, outside the menu: a long press opens it there, and
    // the button has no use for the Escape the runtime hands it.
    let opener_id = opener.id;
    // The button's own activation (pointer, long release, keyboard) toggles it; Manual, as the presets menu does, so
    // the menu's pointer trigger does not toggle it a second time.
    if craft::ui::contract::clicked(opener) {
        open = !open;
    }
    let layer_id = open_id.with("layer");
    let menu_layer = ui.data(|d| d.get_temp::<egui::LayerId>(layer_id));
    Menu::new(crate::i18n::tr(label).to_owned())
        .id_salt(("mask-opener-menu", key))
        .opened_by(opener, Trigger::Manual)
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| {
            // the rows' layer, so a later Escape on a row is known to be this menu's
            if !measuring(ui) {
                ui.data_mut(|d| d.insert_temp(layer_id, ui.layer_id()));
            }
            body(ui)
        });
    // after the menu, which takes the Escape it handles itself: one left untaken closes it (next pass)
    if open && crate::shortcuts::opener_menu_escape(ui.ctx(), opener_id, menu_layer) {
        open = false;
    }
    ui.data_mut(|d| {
        if open {
            d.insert_temp(open_id, (pass, true));
        } else {
            d.remove::<(u64, bool)>(open_id);
        }
    });
}

/// The choices of a component menu: Object, Describe… and the shapes. `scope` tells this menu's
/// rows from those of the other menus with the same `op`.
fn component_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, op: &str, scope: impl std::hash::Hash + std::fmt::Debug + Copy) {
    // (whether the row ran, and whether a primary pointer click ran it)
    let run = |ui: &mut egui::Ui, kind: &str, label: &str| -> (bool, bool) {
        let enabled = ui.is_enabled();
        let shown = MenuItem::new(label.to_owned()).id_salt(("mask-comp", scope, op, kind)).enabled(enabled).show(ui);
        if measuring(ui) {
            return (false, false);
        }
        // (a menu fading out after it closed publishes nothing)
        if crate::widgets::on_live_layer(&shown.response) {
            crate::widgets::register_response(format!("maskComp:{op}:{kind}"), shown.response.rect, &shown.response);
        }
        (enabled && shown.ran, crate::widgets::pointer_clicked(&shown.response))
    };
    let item = |ui: &mut egui::Ui, kind: &str, label: &str| run(ui, kind, label).0;
    if lightcraft_engine::segment::Segmenter::AVAILABLE && item(ui, "object", crate::i18n::tr("Object")) {
        start_object(app, ui.ctx(), op);
    }
    if lightcraft_engine::segment::Segmenter::AVAILABLE && item(ui, "prompt", crate::i18n::tr("Describe…")) {
        start_describe(app, op);
    }
    for (kind, label) in [
        ("brush", "Brush"),
        ("linear", "Linear Gradient"),
        ("radial", "Radial Gradient"),
        ("sky", "Sky"),
        ("subject", "Subject"),
        ("luminanceRange", "Luminance Range"),
        ("wholePhoto", "Whole Photo"),
    ] {
        let (ran, by_pointer) = run(ui, kind, menu_label(label));
        if ran {
            if kind == "brush" {
                let _ = app.run("tool.brush", json!({"op": op}));
            } else if matches!(kind, "linear" | "radial") && by_pointer {
                // drawn by dragging on the photo, as from Create New Mask
                let _ = app.run(&format!("tool.{kind}"), json!({"op": op, "draw": true}));
            } else {
                // placed at once (from the keyboard): a gradient tool picked before is put down,
                // or the next drag on the photo would draw another component
                if crate::panels::detail::gradient_tool(&app.ui.tool).is_some() {
                    app.ui.tool.clear();
                }
                let _ = app.run("mask.addComponent", json!({"op": op, "kind": kind}));
            }
        }
    }
}

/// The brush's Add / Erase, Auto Mask, Pen Pressure and its Size, Feather, Flow and Density sliders.
fn brush_settings(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use craft::ui::contract::{Bind, Props as _, Show as _};

    fn check(ui: &mut egui::Ui, owner: (u64, Option<PhotoId>, Option<u32>), name: &str, label: &str, hint: &str, value: &mut bool) {
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        let next = {
            let out = craft::ui::choice::Checkbox::new(Bind::given(*value))
                .id_salt(("mask-brush", owner, name))
                .label(crate::i18n::tr(label).to_owned())
                .enabled(real)
                .show(ui);
            if real {
                crate::widgets::register_response(format!("check:{name}"), out.response.rect, &out.response);
            }
            out.response.clone().on_hover_text(crate::i18n::tr(hint));
            out.events.committed().copied()
        };
        if real
            && ui.is_enabled()
            && let Some(next) = next
        {
            *value = next;
        }
    }

    // View preferences have no engine gesture or Undo. Keep exact typing commit-only,
    // while actual slider/value scrubs update live and Cancel restores their prior value.
    fn scalar(app: &LightcraftApp, ui: &mut egui::Ui, spec: &ControlSpec, current: f64) -> Option<f64> {
        use craft::behavior::{EditEvent, NumberCodec, Reader};
        use craft::ui::{text::NumberField, value_drag::Slider};

        #[derive(Clone, Copy)]
        struct Visit {
            owner: (u64, Option<PhotoId>, Option<u32>),
            revision: u64,
            epoch: u64,
            pass: u64,
            enabled: bool,
            number_start: Option<f64>,
        }
        let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
        let owner = (app.session.library_generation(), app.session.active(), app.session.active_mask);
        let revision = app.session.catalog.revision;
        let pass = ui.ctx().cumulative_pass_nr();
        let enabled = real && ui.is_enabled();
        let key = ui.scope_id().with(("mask-brush-visit", spec.id));
        let mut visit = ui.data(|data| data.get_temp::<Visit>(key)).unwrap_or(Visit { owner, revision, epoch: 0, pass, enabled, number_start: None });
        let adjacent = visit.pass == pass || visit.pass.checked_add(1) == Some(pass);
        if visit.owner != owner || visit.revision != revision || visit.enabled != enabled || !adjacent {
            // A different target, hidden visit or disabled scope must not revive a pending draft.
            visit = Visit { owner, revision, epoch: visit.epoch.wrapping_add(1), pass, enabled, number_start: None };
        }
        visit.pass = pass;
        let t = Tokens::get(ui.ctx());
        let width = ui.available_width();
        let (row, _) = ui.allocate_exact_size(vec2(width, t.slider_row_h), Sense::hover());
        let label_rect = Rect::from_min_size(pos2(row.left() + 24.0, row.top() + 4.0), vec2(width - 46.0, 18.0));
        let track_rect = Rect::from_min_max(pos2(row.left() + 24.0, row.top() + 22.0), pos2(row.right() - 22.0, row.top() + 40.0));
        let value_rect = Rect::from_min_max(pos2(label_rect.right() - 64.0, label_rect.top()), label_rect.max);
        // the reset hit area is the caption: the value field over the end of the row keeps its own presses
        let label_hit = Rect::from_min_max(label_rect.min, pos2(value_rect.left(), label_rect.bottom()));
        let id = ui.scope_id().with(("mask-brush", owner, spec.id, visit.epoch));
        let caption = crate::i18n::tr(spec.label);
        let label = Hit::new(&format!("maskBrushLabel:{}", spec.id), crate::i18n::tr_format!("Reset {name}", name = caption))
            .id(id.with("label"))
            .enabled(enabled)
            .show_at(ui, label_hit);
        let label = label.on_hover_text(crate::i18n::tr_format!("{name} — double-click to reset it", name = caption));
        ui.painter().text(
            label_rect.left_center(),
            egui::Align2::LEFT_CENTER,
            caption,
            Tokens::role(ui, TypeRole::Body),
            if enabled { t.text_label } else { t.text_disabled },
        );
        let mut value = current;
        let track = Slider::new(Bind::bound(&mut value).reset(spec.default), spec.min..=spec.max)
            .id(id)
            .label(caption)
            .step(spec.step)
            .enabled(enabled)
            .show_at(ui, track_rect);
        note_focused_slider(ui.ctx(), track.response.id);
        let number_spec = *spec;
        let field = NumberField::new(crate::i18n::tr_format!("{name} value", name = caption), Bind::given(Some(current)).reset(Some(spec.default)))
            .id(id.with("value"))
            .range(spec.min..=spec.max)
            .step(spec.step)
            .codec(
                NumberCodec::new(Reader::new(), usize::from(spec.decimals)).parse_with(move |text| crate::widgets::typed_value(&number_spec, text)),
            )
            .snap_typed(true)
            .fixed_decimals(usize::from(spec.decimals))
            .commit_decimals(usize::from(spec.decimals))
            .enabled(enabled)
            .show_at(ui, value_rect);
        if !real {
            return None;
        }
        crate::widgets::slider_wheel::consume_claim(ui, [track.response.id, field.response.id]);
        for (prefix, response) in
            [("slider", &track.response), ("sliderValue", &field.response), ("sliderField", &field.response), ("sliderLabel", &label)]
        {
            crate::widgets::register_response(format!("{prefix}:{}", spec.id), response.rect, response);
        }
        if enabled {
            let live_number =
                ui.input(|input| input.pointer.primary_down() || input.events.iter().any(|event| matches!(event, egui::Event::MouseWheel { .. })));
            for event in &field.events {
                match event {
                    EditEvent::Begin { .. } => visit.number_start = live_number.then_some(current),
                    EditEvent::Update { value: Some(next), .. } if visit.number_start.is_some() => value = *next,
                    EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } => {
                        if let Some(next) = after {
                            value = *next;
                        } else if let Some(before) = visit.number_start {
                            // An absent numeric value is not zero and does not clear a brush preference.
                            value = before;
                        }
                        visit.number_start = None;
                    }
                    EditEvent::Cancel { .. } => {
                        if let Some(before) = visit.number_start.take() {
                            value = before;
                        }
                    }
                    _ => {}
                }
            }
            if label.double_clicked() {
                value = spec.default;
                visit.number_start = None;
            }
        } else {
            visit.number_start = None;
        }
        ui.data_mut(|data| data.insert_temp(key, visit));
        (enabled && value.is_finite() && value != current).then_some(value.clamp(spec.min, spec.max))
    }

    let owner = (app.session.library_generation(), app.session.active(), app.session.active_mask);
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(gap.stack, 0.0)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Brush")).font(Tokens::role(ui, TypeRole::BodyStrong)));
            if text_button(ui, "brushAdd", crate::i18n::tr("Add"), !app.ui.brush_erase).clicked() {
                app.ui.brush_erase = false;
            }
            if text_button(ui, "brushErase", crate::i18n::tr("Erase"), app.ui.brush_erase).clicked() {
                app.ui.brush_erase = true;
            }
        });
        check(ui, owner, "brushAutoMask", "Auto Mask", "Paint only areas like the one under the brush", &mut app.ui.brush_auto_mask);
        check(ui, owner, "brushPressure", "Pen Pressure", "A pen's pressure sets the size and flow of the brush", &mut app.ui.brush_pressure);
    });
    // (double-click resets a slider to `default`: Density to full, the others to their minimum)
    for (id, label, min, max, default, get) in [
        ("ui.brushSize", "Size", 1.0, 100.0, 1.0, (app.ui.brush_size * 400.0) as f64),
        ("ui.brushFeather", "Feather", 0.0, 100.0, 0.0, app.ui.brush_feather as f64),
        ("ui.brushFlow", "Flow", 1.0, 100.0, 1.0, app.ui.brush_flow as f64),
        ("ui.brushDensity", "Density", 1.0, 100.0, 100.0, app.ui.brush_density as f64),
    ] {
        let s = ControlSpec { id, label, section: Section::Light, min, max, default, step: 1.0, decimals: 0, track: Track::Plain };
        if let Some(v) = scalar(app, ui, &s, get) {
            match id {
                "ui.brushSize" => app.ui.brush_size = (v / 400.0) as f32,
                "ui.brushFeather" => app.ui.brush_feather = v as f32,
                "ui.brushDensity" => app.ui.brush_density = v as f32,
                _ => app.ui.brush_flow = v as f32,
            }
        }
    }
}

/// Deletes mask `id` of the active photo (`None`: the active mask). A deleted mask's id is free for the next new
/// one, so whether O hid its overlay goes with it.
pub(crate) fn delete_mask(app: &mut LightcraftApp, id: Option<u32>) {
    let (photo, target) = (app.session.active(), id.or(app.session.active_mask));
    let params = id.map_or_else(|| json!({}), |id| json!({"id": id}));
    if app.run("mask.delete", params).is_ok()
        && let (Some(photo), Some(target)) = (photo, target)
    {
        app.ui.mask_overlay_hidden.retain(|k| *k != (photo, target));
    }
}

/// Deletes every mask of the active photo in one undo step. Clears the per-mask visibility set by
/// the `O` keyboard shortcut (Mask Overlay) so reused IDs get the default overlay visibility.
pub(crate) fn delete_all_masks(app: &mut LightcraftApp) {
    let photo = app.session.active();
    if app.run("mask.deleteAll", json!({})).is_ok()
        && let Some(photo) = photo
    {
        app.ui.mask_overlay_hidden.retain(|(p, _)| *p != photo);
    }
}

/// Forgets that O hid the overlay of a mask that no longer exists (undone, stepped back in the history, replaced by
/// pasted settings): its id goes to the next new mask, which must not start hidden.
pub(crate) fn forget_missing_overlays(app: &mut LightcraftApp) {
    let session = &app.session;
    app.ui.mask_overlay_hidden.retain(|(photo, id)| session.develop_of(*photo).is_some_and(|d| d.masks.iter().any(|m| m.id == *id)));
}

/// The Color Range that the "colorRange" eyedropper was armed for.
#[derive(Clone, Debug)]
pub struct ColorRangeTarget {
    /// [`lightcraft_engine::Session::library_generation`]: photos and masks have the same ids in another library.
    library: u64,
    photo: PhotoId,
    mask: u32,
    component: usize,
    /// Its mask was the selected one after the last command: only then does losing the component put the eyedropper down.
    selected: bool,
    /// The photo's edits, in which it is that component: an edit is told by its difference from them.
    develop: std::sync::Arc<lightcraft_develop::DevelopSettings>,
}

/// The components of mask `id` (none: it is not there).
fn components_of(develop: &lightcraft_develop::DevelopSettings, id: u32) -> &[lightcraft_develop::MaskComponent] {
    develop.masks.iter().find(|m| m.id == id).map_or(&[], |m| &m.components)
}

/// The armed eyedropper samples into `component` of the selected mask.
fn aim_color_range(app: &mut LightcraftApp, component: usize) {
    let library = app.session.library_generation();
    app.ui.color_range_target = app.session.active().zip(app.session.active_mask).and_then(|(photo, mask)| {
        let develop = app.session.develop_of(photo)?;
        Some(ColorRangeTarget { library, photo, mask, component, selected: true, develop })
    });
}

/// The component of the selected mask that the armed Color Range eyedropper samples into: the one whose Pick button
/// armed it while that is still there, else the mask's first Color Range, as `mask.sampleColor` picks it.
pub(crate) fn color_range_component(app: &LightcraftApp) -> Option<usize> {
    let (photo, mask) = (app.session.active()?, app.session.active_mask?);
    let develop = app.session.develop_of(photo)?;
    let components = components_of(&develop, mask);
    let is_range = |k: &usize| components.get(*k).is_some_and(|c| matches!(c.shape, MaskShape::ColorRange { .. }));
    let here = (app.session.library_generation(), photo, mask);
    let armed = app.ui.color_range_target.as_ref().filter(|t| (t.library, t.photo, t.mask) == here).map(|t| t.component);
    armed.filter(is_range).or_else(|| (0..components.len()).find(is_range))
}

/// After command `id` ran with `params` (`applied`: it did its work, saved or not): the Color Range eyedropper's target
/// stays on its component when others come or go, whatever changed them (also an undo), and is dropped when that is gone
/// or no longer a Color Range, also while another panel has put the tool away. The armed eyedropper is then put down if
/// the lost component's mask was the selected one, and it moves to a Color Range just added.
pub(crate) fn color_range_target_after(app: &mut LightcraftApp, id: &str, params: &serde_json::Value, applied: bool) {
    let armed = app.ui.tool == "colorRange";
    if !armed && app.ui.color_range_target.is_none() {
        return;
    }
    let selected = params.get("id").and_then(serde_json::Value::as_u64).is_none_or(|m| app.session.active_mask.map(u64::from) == Some(m));
    let range = params.get("kind").and_then(serde_json::Value::as_str) == Some("colorRange");
    if armed && applied && id == "mask.addComponent" && range && selected {
        let added = app.session.active().zip(app.session.active_mask).and_then(|(photo, mask)| {
            let develop = app.session.develop_of(photo)?;
            components_of(&develop, mask).len().checked_sub(1)
        });
        if let Some(added) = added {
            aim_color_range(app, added);
        }
        return;
    }
    let library = app.session.library_generation();
    let Some(mut target) = app.ui.color_range_target.take().filter(|t| t.library == library) else { return };
    let now = app.session.develop_of(target.photo).unwrap_or_default();
    let edited = if id == "mask.component" { params.get("component").and_then(serde_json::Value::as_u64) } else { None };
    let edited = edited.and_then(|k| usize::try_from(k).ok());
    let (old, new) = (components_of(&target.develop, target.mask), components_of(&now, target.mask));
    // (an added component goes after the others, also when it is the same as the target)
    let edited = if id == "mask.addComponent" && new.len() > old.len() { Some(old.len()) } else { edited };
    let is_range = |k: &usize| new.get(*k).is_some_and(|c| matches!(c.shape, MaskShape::ColorRange { .. }));
    // pasted or restored edits can bring another mask with this id: only a range that is the same, with none more like it
    // than there were (and no other at all when components came or went), is the one the eyedropper was armed for
    let same = |components: &[lightcraft_develop::MaskComponent]| components.iter().filter(|c| old.get(target.component) == Some(*c)).count();
    let told_apart = same(old) == same(new) && (old.len() == new.len() || same(new) == 1);
    // (an edit changes one component; an undo can also bring back one that the background has taken away since)
    let one_edited = old.len() != new.len() || old.iter().zip(new).filter(|(a, b)| a != b).count() <= 1;
    // (a cancelled interaction knows where its components came from: the one it started with, when the target is one; a
    // cancel that was refused has nothing to say, and the target survives it, however many components it restores)
    let started_as = (applied && id == "develop.cancelInteraction")
        .then(|| app.session.cancelled_component_slot(target.photo, target.mask, target.component))
        .flatten();
    let in_place = (one_edited || started_as.is_some()) && edits_masks_in_place(app, id, target.photo, started_as.is_some());
    let still_it = |k: &usize| is_range(k) && (in_place || (told_apart && old.get(target.component) == new.get(*k)));
    let here = app.session.active() == Some(target.photo) && app.session.active_mask == Some(target.mask);
    match started_as.or_else(|| moved_to(old, new, target.component, edited)).filter(still_it) {
        Some(component) => {
            (target.component, target.selected, target.develop) = (component, here, now);
            app.ui.color_range_target = Some(target);
        }
        // (a command that takes the selected mask away selects another: what was selected before it counts too; a
        // target of a mask that was not selected takes nothing from the eyedropper in use on another)
        None if armed && (target.selected || here) => app.ui.tool.clear(),
        None => {}
    }
}

/// Command `id`, or the step it took back or did again, changes the masks of `photo` that are there. Any other (a paste, a History
/// step, a preset, or no `id`: what the background finished) can put others in their place under the same ids. A step
/// says what made it ([`lightcraft_engine::UndoEntry::edits_masks_in_place`]), not its label: `develop.merge` takes any.
/// A cancelled interaction (`id` "develop.cancelInteraction") changes them in place when the target is one of the
/// components its mask started with (`target_survived`).
fn edits_masks_in_place(app: &LightcraftApp, id: &str, photo: PhotoId, target_survived: bool) -> bool {
    let step = match id {
        "edit.undo" => app.session.redo.last(),
        "edit.redo" => app.session.undo.last(),
        "develop.cancelInteraction" => return target_survived,
        _ => return id.starts_with("mask."),
    };
    step.is_some_and(|s| s.edits_masks_in_place(photo))
}

/// Where the component at `at` of `old` is in `new` (`None`: gone, or it could be, or it could be either of two that are
/// the same). `edited`: the one that `mask.component` duplicated or deleted, which tells it among components that are the
/// same.
fn moved_to<T: PartialEq>(old: &[T], new: &[T], at: usize, edited: Option<usize>) -> Option<usize> {
    use std::cmp::Ordering::{Equal, Less};
    if old.len() == new.len() {
        return Some(at);
    }
    if let Some(edited) = edited {
        return match (new.len() > old.len(), edited.cmp(&at)) {
            (true, Less) => Some(at + 1),
            (false, Less) => at.checked_sub(1),
            (false, Equal) => None,
            _ => Some(at),
        };
    }
    // what is left can be the others alone
    let mut others = old.iter().enumerate().filter(|(k, _)| *k != at);
    if new.iter().all(|n| others.any(|(_, o)| o == n)) {
        return None;
    }
    let same_before = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let same_after = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| a == b).count();
    let from_end = old.len().saturating_sub(at);
    let from_start = (at < same_before).then_some(at);
    let from_end = if from_end <= same_after { new.len().checked_sub(from_end) } else { None };
    match (from_start, from_end) {
        (Some(a), Some(b)) => (a == b).then_some(a),
        (a, b) => a.or(b),
    }
}

/// The ∩ in front of an intersecting mask component: two legs joined by a half circle, as tall as
/// a lowercase letter.
fn intersect_mark(painter: &egui::Painter, rect: Rect, color: egui::Color32) {
    let (c, r) = (rect.center(), 3.0);
    let mut points = vec![pos2(c.x - r, c.y + 4.0)];
    points.extend((0..=8).map(|i| {
        let a = std::f32::consts::PI * (1.0 + i as f32 / 8.0);
        pos2(c.x + r * a.cos(), c.y - 0.5 + r * a.sin())
    }));
    points.push(pos2(c.x + r, c.y + 4.0));
    painter.add(egui::Shape::line(points, Stroke::new(1.2, color)));
}

#[cfg(test)]
#[path = "mask_brush_settings_flow_tests.rs"]
mod mask_brush_settings_flow_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_detail_pass_counts_as_the_segmenter_working() {
        assert!(segmenter_working(false, false, true, false));
        assert!(segmenter_working(true, false, false, false));
        assert!(segmenter_working(false, true, false, false));
        assert!(!segmenter_working(false, false, false, false));
    }

    #[test]
    fn a_pending_detail_pass_counts_as_the_segmenter_working() {
        // a new prompt finishing before it starts would replace its target, and that mask never refines
        assert!(segmenter_working(false, false, false, true));
    }

    #[test]
    fn enter_in_the_describe_field_starts_nothing_while_the_segmenter_works() {
        assert!(enter_submits(false, true, true));
        assert!(!enter_submits(true, true, true));
        assert!(!enter_submits(false, false, true));
        assert!(!enter_submits(false, true, false));
    }

    /// The grid keeps four 52 pt tiles when the labels fit, and gives a long (translated) label
    /// room by dropping a column rather than drawing it past its tile.
    #[test]
    fn tile_labels_get_the_room_they_need() {
        let short = |size: f32| size * 4.0; // "Luminance"-ish: 42 pt at 10.5
        let long = |size: f32| size * 5.6; // "Background"/"Hintergrund": 59 pt at 10.5, 53 at 9.5
        assert_eq!(tile_layout(224.0, short), (4, 51.0, 10.5));
        // too wide for four at either size: three tiles, wider than 52 so the label fits
        let (n, w, size) = tile_layout(224.0, long);
        assert_eq!((n, size), (3, 10.5));
        assert!(w >= long(10.5) + 2.0 * TILE_PAD && w <= (224.0 - 2.0 * TILE_GAP) / 3.0, "{w}");
        // a smaller label keeps a column: 9.5 pt fits where 10.5 doesn't
        let mid = |size: f32| size * 4.6; // 48.3 at 10.5, 43.7 at 9.5
        assert_eq!(tile_layout(224.0, mid), (4, 51.0, 9.5));
        // a wide panel: tiles stay 52 pt (or as wide as the label)
        assert_eq!(tile_layout(474.0, short).0, 4);
        assert_eq!(tile_layout(474.0, short).1, TILE);
        // far too narrow for any label: two tiles (labels cut short), never a negative width
        let (n, w, _) = tile_layout(60.0, long);
        assert_eq!(n, 2);
        assert!(w >= 24.0);
        assert_eq!(tile_layout(f32::NAN, long).0, 2);
    }

    #[test]
    fn cancelling_interaction_releases_pick_when_mask_was_replaced() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.run("mask.add", json!({"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]]})).unwrap();
        let original_mask = app.session.active_mask.unwrap();

        // An in-place edit cancelled inside an interaction keeps Pick armed.
        app.run("develop.beginInteraction", json!({"label": "Color Range"})).unwrap();
        app.run("mask.update", json!({"shape": {"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]], "refine": 70.0}})).unwrap();
        app.ui.tool = "colorRange".into();
        aim_color_range(&mut app, 0);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert!(app.session.last_cancel_replaced_masks.is_empty());
        assert_eq!(app.ui.tool, "colorRange");
        assert!(app.ui.color_range_target.is_some());

        // Deleting and re-adding a mask under the same id releases Pick on cancel (#7165).
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.delete", json!({})).unwrap();
        app.run("mask.add", json!({"kind": "colorRange", "samples": [[0.8, 0.8, 0.8]]})).unwrap();
        assert_eq!(app.session.active_mask, Some(original_mask));
        app.ui.tool = "colorRange".into();
        aim_color_range(&mut app, 0);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert!(app.session.last_cancel_replaced_masks.contains(&original_mask));
        assert!(app.ui.tool.is_empty(), "Pick must be released when cancel restores a different range");
        assert!(app.ui.color_range_target.is_none());

        // A committed edit inside the interaction moves the cancellation baseline past earlier replacements.
        let photo_id = app.session.active().unwrap();
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.delete", json!({})).unwrap();
        app.run("mask.add", json!({"kind": "colorRange", "samples": [[0.8, 0.8, 0.8]]})).unwrap();
        app.run("develop.set", json!({"ids": [photo_id.0], "control": "light.exposure", "value": 0.25})).unwrap();
        app.run("mask.update", json!({"shape": {"kind": "colorRange", "samples": [[0.8, 0.8, 0.8]], "refine": 70.0}})).unwrap();
        app.ui.tool = "colorRange".into();
        aim_color_range(&mut app, 0);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert!(app.session.last_cancel_replaced_masks.is_empty());
        assert_eq!(app.ui.tool, "colorRange");
        assert!(app.ui.color_range_target.is_some());

        // Deleting a different mask by id leaves Pick armed for the untouched selected range.
        app.run("mask.add", json!({"kind": "colorRange", "samples": [[0.4, 0.4, 0.4]]})).unwrap();
        let other_mask = app.session.active_mask.unwrap();
        assert_ne!(other_mask, original_mask);
        app.run("mask.select", json!({"id": original_mask})).unwrap();
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.delete", json!({"id": other_mask})).unwrap();
        app.run("mask.update", json!({"shape": {"kind": "colorRange", "samples": [[0.8, 0.8, 0.8]], "refine": 60.0}})).unwrap();
        app.ui.tool = "colorRange".into();
        aim_color_range(&mut app, 0);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert!(app.session.last_cancel_replaced_masks.contains(&other_mask));
        assert!(!app.session.last_cancel_replaced_masks.contains(&original_mask));
        assert_eq!(app.ui.tool, "colorRange");
        assert!(app.ui.color_range_target.is_some());

        // A component added and removed again leaves the range that was there: refining it keeps Pick armed on cancel.
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.addComponent", json!({"kind": "radial", "op": "add"})).unwrap();
        app.run("mask.component", json!({"component": 1, "action": "delete"})).unwrap();
        app.run("mask.update", json!({"shape": {"kind": "colorRange", "samples": [[0.8, 0.8, 0.8]], "refine": 40.0}})).unwrap();
        app.ui.tool = "colorRange".into();
        aim_color_range(&mut app, 0);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert!(!app.session.last_cancel_replaced_masks.contains(&original_mask));
        assert_eq!(app.session.cancelled_component_slot(photo_id, original_mask, 0), Some(0));
        assert_eq!(app.ui.tool, "colorRange");
        assert!(app.ui.color_range_target.is_some());

        // The same when the added component is a copy of the range, and the copy is the one that goes.
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.component", json!({"component": 0, "action": "duplicate"})).unwrap();
        app.run("mask.component", json!({"component": 1, "action": "delete"})).unwrap();
        app.run("mask.update", json!({"shape": {"kind": "colorRange", "samples": [[0.8, 0.8, 0.8]], "refine": 30.0}})).unwrap();
        app.ui.tool = "colorRange".into();
        aim_color_range(&mut app, 0);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert_eq!(app.ui.tool, "colorRange");
        assert!(app.ui.color_range_target.is_some());

        // A range that is armed on a component added during the interaction is put down on cancel.
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.addComponent", json!({"kind": "colorRange", "op": "add", "samples": [[0.1, 0.1, 0.1]]})).unwrap();
        app.ui.tool = "colorRange".into();
        aim_color_range(&mut app, 1);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert_eq!(app.session.cancelled_component_slot(photo_id, original_mask, 1), None);
        assert!(app.ui.tool.is_empty());
        assert!(app.ui.color_range_target.is_none());

        // A settings merge that gives the mask another range under the same id and as many components replaces it too.
        let before = app.session.develop_of(photo_id).unwrap();
        let mut merged = serde_json::to_value(&*before).unwrap()["masks"].clone();
        merged[0]["components"][0]["shape"]["samples"] = json!([[0.9, 0.1, 0.1]]);
        app.run("develop.beginInteraction", json!({"label": "Apply Settings JSON"})).unwrap();
        app.run("develop.merge", json!({"settings": {"masks": merged}})).unwrap();
        assert_eq!(app.session.develop_of(photo_id).unwrap().masks.len(), before.masks.len());
        app.ui.tool = "colorRange".into();
        aim_color_range(&mut app, 0);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert!(app.session.last_cancel_replaced_masks.contains(&original_mask));
        assert!(app.ui.tool.is_empty(), "Pick must be released when a merge replaced the range");
        assert!(app.ui.color_range_target.is_none());
    }

    /// A mask of three Color Ranges that differ (`refine` 10, 20 and 30), on the active photo.
    fn add_three_ranges(app: &mut LightcraftApp) -> u32 {
        app.run("mask.add", json!({"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]]})).unwrap();
        let mask = app.session.active_mask.unwrap();
        for (k, refine) in [10.0, 20.0, 30.0].into_iter().enumerate() {
            if k > 0 {
                app.run("mask.addComponent", json!({"kind": "colorRange", "op": "add", "samples": [[0.2, 0.2, 0.2]]})).unwrap();
            }
            app.run("mask.update", json!({"component": k, "shape": {"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]], "refine": refine}})).unwrap();
        }
        mask
    }

    fn arm_on(app: &mut LightcraftApp, component: usize) {
        app.ui.tool = "colorRange".into();
        aim_color_range(app, component);
    }

    #[test]
    fn cancelling_interaction_on_another_photo_leaves_the_target_where_it_is() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        let (b, mask_b) = (app.session.active().unwrap(), add_three_ranges(&mut app));
        arm_on(&mut app, 0);
        app.ui.tool.clear();
        app.run("library.next", json!({})).unwrap();
        let a = app.session.active().unwrap();
        assert_ne!(a, b);
        app.run("mask.add", json!({"kind": "radial"})).unwrap();
        app.run("mask.addComponent", json!({"kind": "colorRange", "op": "add", "samples": [[0.5, 0.5, 0.5]]})).unwrap();
        assert_eq!(app.session.active_mask, Some(mask_b));
        app.ui.tool = "colorRange".into();

        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.component", json!({"component": 0, "action": "delete"})).unwrap();
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert_eq!(app.session.cancelled_component_slot(a, mask_b, 0), Some(1));
        assert_eq!(app.session.cancelled_component_slot(b, mask_b, 0), Some(0));
        let target = app.ui.color_range_target.as_ref().unwrap();
        assert_eq!((target.photo, target.component), (b, 0));
        assert_eq!(app.ui.tool, "colorRange");
    }

    #[test]
    fn cancelling_interaction_tells_a_copy_from_the_ranges_beside_it() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        let mask = add_three_ranges(&mut app);
        for k in 0..3 {
            app.run("mask.update", json!({"component": k, "shape": {"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]], "refine": 10.0}})).unwrap();
        }
        // three ranges that are the same: the copy that goes in the middle is not the last one
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.component", json!({"component": 0, "action": "duplicate"})).unwrap();
        app.run("mask.update", json!({"component": 1, "shape": {"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]], "refine": 70.0}})).unwrap();
        arm_on(&mut app, 1);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        let photo = app.session.active().unwrap();
        assert_eq!(app.session.cancelled_component_slot(photo, mask, 1), None);
        assert!(app.ui.tool.is_empty(), "Pick must be released: the copy it was armed on is gone");

        // and the first of the same ranges, when it is the one that is deleted, is not taken for the last
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.update", json!({"component": 0, "shape": {"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]], "refine": 70.0}})).unwrap();
        app.run("mask.component", json!({"component": 0, "action": "delete"})).unwrap();
        arm_on(&mut app, 1);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert_eq!(app.session.cancelled_component_slot(photo, mask, 1), Some(2));
        assert_eq!(app.session.cancelled_component_slot(photo, mask, 0), Some(1));
    }

    #[test]
    fn an_undo_step_during_an_interaction_starts_the_component_slots_over() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        app.run("mask.add", json!({"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]]})).unwrap();
        let mask = app.session.active_mask.unwrap();
        app.run("mask.addComponent", json!({"kind": "colorRange", "op": "add", "samples": [[0.8, 0.8, 0.8]]})).unwrap();
        let photo = app.session.active().unwrap();
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        app.run("mask.component", json!({"component": 0, "action": "delete"})).unwrap();
        // (`edit.undo` ends the interaction first; the session's own step does not)
        app.session.undo_step().unwrap();
        app.session.cancel_interaction().unwrap();
        assert_eq!(components_of(&app.session.develop_of(photo).unwrap(), mask).len(), 1);
        assert_eq!(app.session.cancelled_component_slot(photo, mask, 0), Some(0));
    }

    #[test]
    fn duplicating_a_component_past_any_index_is_refused() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        add_three_ranges(&mut app);
        let refused = app.run("mask.component", json!({"component": usize::MAX, "action": "duplicate"})).unwrap_err();
        assert!(refused.to_string().contains("no such component"), "{refused}");
    }

    #[test]
    fn a_refused_cancel_leaves_the_target_and_a_cancel_of_two_edits_keeps_it() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), crate::Services::default());
        let mask = add_three_ranges(&mut app);
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        let serial = app.session.interaction_serial().unwrap();
        app.run("mask.component", json!({"component": 0, "action": "delete"})).unwrap();
        arm_on(&mut app, 0);
        app.run("develop.cancelInteraction", json!({"interaction": serial})).unwrap();
        assert_eq!(app.ui.color_range_target.as_ref().map(|t| t.component), Some(1));
        // (the interaction has ended: the same cancel is refused, and the slots are those of the one that ended)
        assert!(app.run("develop.cancelInteraction", json!({"interaction": serial})).is_err());
        assert_eq!(app.ui.color_range_target.as_ref().map(|t| t.component), Some(1));
        assert_eq!(app.ui.tool, "colorRange");

        // refining the armed range and another one: cancelling restores both, and the range is still the one armed
        app.run("develop.beginInteraction", json!({"label": "Edit Mask"})).unwrap();
        for k in [1, 2] {
            app.run("mask.update", json!({"component": k, "shape": {"kind": "colorRange", "samples": [[0.2, 0.2, 0.2]], "refine": 70.0}})).unwrap();
        }
        arm_on(&mut app, 1);
        app.run("develop.cancelInteraction", json!({})).unwrap();
        assert!(app.session.active_mask == Some(mask));
        assert_eq!(app.ui.color_range_target.as_ref().map(|t| t.component), Some(1));
        assert_eq!(app.ui.tool, "colorRange");
    }
}

#[cfg(test)]
#[path = "mask_component_actions_flow_tests.rs"]
mod mask_component_actions_flow_tests;

#[cfg(test)]
#[path = "mask_delete_all_flow_tests.rs"]
mod mask_delete_all_flow_tests;

#[cfg(test)]
#[path = "mask_local_consumer_flow_tests.rs"]
mod mask_local_consumer_flow_tests;
