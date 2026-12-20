//! The profile browser (the profile menu's "Browse…", or the grid button next to it): every
//! profile as a live thumbnail of the current photo, grouped (Favorites first), with a favourite
//! star, the applied profile's amount, a temporary loupe preview while hovering and apply on click.

use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::DevelopSettings;
use lightcraft_engine::presets::{PROFILES, profile_groups};
use serde_json::json;

use super::presets::cover_uv;
use crate::icons::Icon;
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{divider, icon_button, one_line};
use crate::{HoverPreview, LightcraftApp};

/// Thumbnail columns.
const COLUMNS: usize = 2;
/// Widget id of the search field (registered for tests and the control channel).
const SEARCH: &str = "profileSearch";

/// The browser's search text, kept from one pass of the open panel to the next.
#[derive(Clone, Default)]
struct ProfileSearch {
    query: String,
    /// The last pass in which the field drew, so closing the panel forgets the filter.
    pass: u64,
}

fn search_state_id() -> egui::Id {
    egui::Id::unique("profileBrowserSearch")
}

/// The browser's search state for this pass: kept only across adjacent passes, so closing the
/// panel for a pass forgets the filter; its pass is stamped to the current one.
fn search_state(ui: &egui::Ui) -> ProfileSearch {
    let pass = ui.ctx().cumulative_pass_nr();
    let mut search = ui
        .data(|m| m.get_temp::<ProfileSearch>(search_state_id()))
        .filter(|search| search.pass == pass || search.pass.checked_add(1) == Some(pass))
        .unwrap_or_default();
    search.pass = pass;
    search
}

/// Texture long edge (px) for a `cw` × `th`-point cell at `ppp`, for the photo's **shown** size
/// `w` × `h` (`Photo::shown_size`: orientation and crop applied, as `variant_job` renders), snapped
/// to the engine thumb buckets (`media::source::THUMB_SIZES`) so a window resize does not re-key
/// every variant. Capped at the engine's Thumb max (512).
///
/// `variant_job` fits the photo into `edge`×`edge` with `apply_crop: true`, and `cover_uv` fills
/// the (always landscape) cell, so both cover axes matter: a portrait's texture width is
/// `edge * (w/h)` and must still cover `cw * ppp`, and a landscape's height must cover `th * ppp`.
fn thumb_edge(cw: f32, th: f32, ppp: f32, w: f64, h: f64) -> usize {
    let (w, h) = (w.max(1.0) as f32, h.max(1.0) as f32);
    let need = (cw * ppp * (h / w).max(1.0)).max(th * ppp * (w / h).max(1.0)).ceil().max(16.0);
    lightcraft_engine::media::thumb_bucket(need as usize)
}

/// What keeps a profile cell built while it is out of view (keyboard focus), from one pass to the
/// next — the Keyword List's pattern: a control that isn't built loses its focus.
#[derive(Clone, Default)]
pub(crate) struct Held {
    /// `(tag, profile id)` of the cell whose tile or star had focus last pass.
    focus: Option<(String, String)>,
    /// Kept one extra pass so Tab off the cell still finds it built.
    keep: Option<(String, String)>,
}

impl Held {
    fn key() -> egui::Id {
        egui::Id::unique("profile-browser-held")
    }

    /// Test-only: record keyboard focus on a cell so virtualization must keep it built.
    #[cfg(test)]
    pub(crate) fn hold_for_test(ctx: &egui::Context, tag: &str, p_id: &str) {
        let mut h = Self::get(ctx);
        h.focus = Some((tag.to_string(), p_id.to_string()));
        h.put(ctx);
    }

    fn get(ctx: &egui::Context) -> Held {
        ctx.data(|d| d.get_temp(Self::key())).unwrap_or_default()
    }

    fn put(self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(Self::key(), self));
    }
}

/// The Profile Browser's chrome: back + title, the applied profile and its amount, and the
/// search field. Drawn above the panel's `ScrollArea` (see `right.rs`), so the search stays at
/// the top of the window while a film pack scrolls beneath it.
pub fn chrome(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let d = (*app.session.develop_of(id).unwrap_or_default()).clone();
    // header: back + title
    let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
    let mut back = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(hr.min + vec2(12.0, 9.0), vec2(28.0, 28.0))));
    if icon_button(&mut back, "profilesBack", Icon::ChevronLeft, vec2(28.0, 28.0), false, true, "Back to Edit").clicked() {
        app.ui.right = RightPanel::Edit;
    }
    // import: only profiles (File ▸ Import Profiles & Presets… takes presets too)
    let mut import = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(hr.right() - 40.0, hr.top() + 9.0), vec2(28.0, 28.0))));
    // (off where the host has no file dialog, as the Masking panel's Import Presets… is)
    let can_import = crate::pick::can_pick_profiles(app);
    if icon_button(&mut import, "profilesImport", Icon::Plus, vec2(28.0, 28.0), false, can_import, "Import Profiles…").clicked() {
        let _ = app.run("file.importProfiles", json!({}));
    }
    ui.painter().text(pos2(hr.left() + 46.0, hr.center().y + 2.0), Align2::LEFT_CENTER, crate::i18n::tr("Profiles"), t.semibold(15.0), t.text);
    divider(ui);
    // the applied profile and its amount
    let (cr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    let name = app.session.profile_info(&d.profile.id).map(|(name, _)| name).unwrap_or("Color");
    ui.painter().text(pos2(cr.left() + 24.0, cr.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Profile"), t.font(13.0), t.text_dim);
    // a long name is cut short (with …) at the panel's edge
    let g = one_line(ui.painter(), crate::i18n::profile_label(&d.profile.id, name), t.font(14.0), t.text_label, cr.width() - 84.0 - 24.0);
    ui.painter().galley(pos2(cr.left() + 84.0, cr.center().y - g.size().y / 2.0), g, t.text_label);
    if d.profile.id != "lc.color" {
        super::edit::control(app, ui, &d, "profile.amount", true);
        ui.add_space(6.0);
    }
    divider(ui);
    // search: narrows the groups and cells by name or group (a film pack is hundreds of rows)
    search_field(ui);
}

/// The search field inside the browser chrome.
fn search_field(ui: &mut egui::Ui) {
    let field_id = crate::text_field::id(SEARCH);
    let mut search = search_state(ui);
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    ui.horizontal(|ui| {
        ui.add_space(crate::widgets::PANEL_LEFT);
        let search_width = (ui.available_width() - crate::widgets::PANEL_RIGHT).max(80.0);
        let response = crate::text_field::TextField::singleline(SEARCH, &mut search.query)
            .hint(crate::i18n::tr("Search Profiles"))
            .width(search_width)
            .select_on_focus(true)
            .show(ui);
        if real {
            // Escape clears the filter (issue #5607), not only the in-progress edit: TextField
            // restores the pre-edit string, and a committed query with no edit left reports no
            // ending at all (the Cancel intent stays with the focused stop), so accept both.
            let escaped =
                response.cancelled() || crate::shortcuts::take_focused_cancel(ui.ctx(), |rec| rec.stop.id == field_id || rec.stop.root == field_id);
            if escaped {
                search.query.clear();
                crate::text_field::blur(ui.ctx(), SEARCH);
            }
            ui.data_mut(|m| m.insert_temp(search_state_id(), search.clone()));
        }
    });
    ui.add_space(6.0);
}

/// Context-free case folding: per-character lowercasing avoids the Greek final-sigma context
/// rule, and a final sigma (`ς`) folds to `σ`, so the query and displayed labels compare under
/// the same folding.
fn fold_case(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).map(|c| if c == 'ς' { 'σ' } else { c }).collect()
}

fn query_from(ui: &egui::Ui) -> String {
    fold_case(search_state(ui).query.trim())
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    show_with_thumbnail(app, ui, id, paint_thumbnail);
}

/// The scrolling body: group headers and virtualized cells. The chrome (title, applied
/// profile, search) is drawn above the scroll area — see [`chrome`].
fn show_with_thumbnail(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    id: PhotoId,
    thumbnail: impl Fn(&mut LightcraftApp, &egui::Painter, PhotoId, &DevelopSettings, Rect, usize),
) {
    let d = (*app.session.develop_of(id).unwrap_or_default()).clone();
    let query = query_from(ui);
    // Match what the cells show: built-in names and groups are translated (`profile_label` /
    // `builtin_label`); imported LUT names and folders stay as written on disk.
    let matches = |p_id: &str, name: &str, group: &str| -> bool {
        if query.is_empty() {
            return true;
        }
        let builtin = lightcraft_engine::presets::profile(p_id).is_some();
        let shown_name = crate::i18n::profile_label(p_id, name);
        let shown_group = crate::i18n::builtin_label(group, builtin);
        fold_case(shown_name).contains(&query) || fold_case(shown_group).contains(&query)
    };
    // (title, cell tag, imported LUT folder, profiles)
    let mut sections: Vec<(&str, &str, bool, Vec<(String, String, String)>)> = Vec::new();
    // (the profiles this photo can take: an imported one made for another camera is left out, its favourite kept for
    // a photo from its camera)
    let favs: Vec<(String, String, String)> =
        app.session.offered_shortcuts(&app.session.profile_favorites).into_iter().filter(|(p_id, name, group)| matches(p_id, name, group)).collect();
    if !favs.is_empty() {
        sections.push(("Favorites", "fav", false, favs));
    }
    for g in profile_groups() {
        let list: Vec<(String, String, String)> = PROFILES
            .iter()
            .filter(|p| p.group == g)
            .filter(|p| matches(p.id, p.name, p.group))
            .map(|p| (p.id.to_string(), p.name.to_string(), p.group.to_string()))
            .collect();
        if !list.is_empty() {
            sections.push((g, "", false, list));
        }
    }
    // imported profile groups: LUT folders, then camera profiles (those made for another camera than this photo's left
    // out)
    let imported = app.session.offered_profiles();
    let mut lut_groups: Vec<String> = Vec::new();
    for (_, _, g) in &imported {
        if !lut_groups.contains(g) {
            lut_groups.push(g.clone());
        }
    }
    for g in &lut_groups {
        let profiles: Vec<(String, String, String)> =
            imported.iter().filter(|p| &p.2 == g).filter(|(p_id, name, group)| matches(p_id, name, group)).cloned().collect();
        if !profiles.is_empty() {
            sections.push((g.as_str(), "", true, profiles));
        }
    }
    // Only the cells in view are laid out and given thumbnails: a film pack of a few hundred
    // imported LUTs would otherwise build and hash a variant job for every profile every frame.
    let visible = ui.clip_rect().expand(48.0);
    let ppp = ui.ctx().pixels_per_point();
    let held = Held::get(ui.ctx());
    let mut next_held = Held::default();
    let mut shown = 0usize;
    for (title, tag, imported, list) in sections {
        let (open, header) = profile_group_header_response(ui, title, imported, list.len());
        if imported {
            profile_group_menu(app, ui, &header, title);
        }
        if !open {
            continue;
        }
        let gap = 8.0;
        let cw = ((ui.available_width() - 44.0 - gap * (COLUMNS as f32 - 1.0)) / COLUMNS as f32).max(40.0);
        let th = (cw * 0.75).round();
        // Shown size (oriented + cropped), the geometry `variant_job` renders — raw catalog w/h
        // would pick the wrong bucket for a rotated or cropped photo.
        let (pw, ph) = app.session.catalog.photo(id).map(|p| p.shown_size()).unwrap_or((1.0, 1.0));
        let edge = thumb_edge(cw, th, ppp, pw, ph);
        let row_h = th + 30.0;
        let nrows = list.len().div_ceil(COLUMNS);
        let top = ui.cursor().top();
        let (first, end) = crate::widgets::visible_rows(top, row_h, nrows, visible);
        // A cell out of view is built still while it has keyboard focus (with the rows either side,
        // where Tab and Shift+Tab go next): a control that isn't built loses its focus.
        let mut built: std::collections::BTreeSet<usize> = (first..end).collect();
        for focus in [held.focus.as_ref(), held.keep.as_ref()].into_iter().flatten() {
            if focus.0 == tag
                && let Some(i) = list.iter().position(|(pid, _, _)| pid == &focus.1)
            {
                let row_i = i / COLUMNS;
                built.extend(row_i.saturating_sub(1)..=row_i.saturating_add(1).min(nrows.saturating_sub(1)));
            }
        }
        let mut after = 0usize;
        for &row_i in &built {
            if row_i >= nrows {
                continue;
            }
            if row_i > after {
                ui.allocate_space(vec2(ui.available_width(), (row_i - after) as f32 * row_h));
            }
            let start = row_i * COLUMNS;
            let row = &list[start..list.len().min(start + COLUMNS)];
            let (rr, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());
            for (i, p) in row.iter().enumerate() {
                let cell = Rect::from_min_size(pos2(rr.left() + 22.0 + i as f32 * (cw + gap), rr.top()), vec2(cw, th + 24.0));
                let mut held_next = std::mem::take(&mut next_held);
                cell_ui(app, ui, &d, id, tag, p, cell, th, edge, &thumbnail, &mut held_next);
                next_held = held_next;
                shown += 1;
            }
            after = row_i + 1;
        }
        // the rows left out keep their room, so the panel scrolls as far as before
        if after < nrows {
            ui.allocate_space(vec2(ui.available_width(), (nrows - after) as f32 * row_h));
        }
        ui.add_space(6.0);
    }
    // Keep the last focused cell built until another cell claims keyboard focus: Tab from tile
    // to star (or a scroll that leaves the band) must not drop the stop or its a11y node.
    if next_held.focus.is_none() {
        next_held.focus = held.focus.clone().or_else(|| held.keep.clone());
    }
    next_held.keep = held.focus.clone().or_else(|| held.keep.clone());
    next_held.put(ui.ctx());
    // A screenful of profile tiles must stay in the texture cache; without this the LRU past
    // VARIANT_TEXTURES evicts and re-requests the same cells every frame.
    app.renderer.want_variants(shown);
    ui.add_space(30.0);
    let last_hover_id = egui::Id::unique("last-profile-hover");
    let pointer_in_profiles = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|pos| ui.max_rect().contains(pos));
    if pointer_in_profiles {
        // A profile the browser no longer offers the photo (re-imported for another camera since,
        // deleted) or the search filter hides must not come back in the loupe: the cell that
        // saved the hover is gone, so nothing would clear the entry otherwise.
        if app.hover_preview.is_none()
            && let Some((saved_id, saved_profile_id)) = ui.data(|m| m.get_temp::<(PhotoId, String)>(last_hover_id))
            && saved_id == id
        {
            if let Some((p_name, p_group)) = app.session.profile_info(&saved_profile_id)
                && app.session.profile_fits_photo(&saved_profile_id, id)
                && matches(&saved_profile_id, p_name, p_group)
            {
                let s = with_profile_id(&d, &saved_profile_id);
                app.hover_preview = Some(HoverPreview {
                    label: crate::i18n::tr_format!("Profile: {}", crate::i18n::profile_label(&saved_profile_id, p_name)),
                    settings: s,
                });
            } else {
                ui.data_mut(|m| m.remove::<(PhotoId, String)>(last_hover_id));
            }
        }
    } else {
        ui.data_mut(|m| m.remove::<(PhotoId, String)>(last_hover_id));
    }
}

/// A full-width profile header. State remains view-only and keyed exactly as before.
/// A full-width profile header and its response (for its context menu).
fn profile_group_header_response(ui: &mut egui::Ui, title: &str, imported: bool, count: usize) -> (bool, egui::Response) {
    use craft::ui::contract::{Bind, Props as _, Show as _};

    let open_id = egui::Id::unique(("profile-group", imported, title));
    let open = ui.data(|m| m.get_temp::<bool>(open_id)).unwrap_or(true);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let out = group_header::ProfileGroupHeader::new(ui, Bind::given(open), title, imported, count)
        .id_salt(("profile-group-header", imported, title))
        .show_at(ui, rect);
    // Both layout engines may run this closure speculatively: never publish or persist those runs.
    if !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) {
        let key = if imported { format!("profileGroup:lut:{title}") } else { format!("profileGroup:{title}") };
        crate::widgets::register_response(key, rect, &out.response);
        if let Some(value) = out.value() {
            ui.data_mut(|m| m.insert_temp(open_id, *value));
        }
    }
    // Keep the existing expansion timing: this frame's body follows its starting open state.
    (open, out.response)
}

/// Right-click menu of an imported profile group's header: rename it, or delete it with its profiles.
/// Nothing for the camera profiles' group (not a folder of LUTs) or while only measuring.
pub(crate) fn profile_group_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, header: &egui::Response, title: &str) {
    use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
    use craft::ui::menu::{Menu, MenuItem};
    if title == lightcraft_engine::cmd::dcp_profiles::DCP_GROUP || ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return;
    }
    Menu::context(title.to_owned(), header).id_salt(("profile-group-context-menu", header.id)).show(ui, |ui, _| {
        if MenuItem::new(crate::i18n::tr("Rename Group…")).show(ui).ran {
            crate::panels::dialogs::prompt(
                app,
                "Rename Profile Group",
                "Group name",
                title,
                "profile.renameGroup",
                json!({"group": title, "library": app.session.library_generation()}),
                "name",
            );
        }
        if MenuItem::new(crate::i18n::tr("Delete Group…")).show(ui).ran {
            let ids = app.session.lut_profiles.iter().filter(|x| x.group == title).map(|x| x.id.clone()).collect();
            app.ui.dialog =
                Some(crate::state::Dialog::DeleteProfileGroup { group: title.to_string(), ids, library: app.session.library_generation() });
        }
    });
}

/// The SDK Disclosure centers its glyph in its hit rectangle. A glyph-sized instance would
/// lose the full-row target; a row-sized one would move the arrow over the title. This app
/// leaf keeps the original face while the public SDK pipeline owns the single hit/focus stop,
/// binding, keyboard/AT activation, cancellation and expanded accessibility state.
mod group_header {
    use crate::theme::Tokens;
    use craft::behavior::{Metrics, Sense};
    use craft::ui::contract::{Bind, BindMut, Common, Component, Cx, Edit as _, EditResponse, MeasureCx, PaintUi, Pointer as _, Props as _, Role};
    use craft::ui::style::{ComponentStyle, FocusLook, StyleCx};
    use egui::{Color32, Galley, Stroke, Vec2, pos2, vec2};
    use std::sync::Arc;

    #[derive(Clone, Debug, PartialEq, ComponentStyle)]
    pub(super) struct HeaderStyle {
        #[style(metrics)]
        metrics: Metrics,
        #[style(focus)]
        focus: FocusLook,
    }

    #[derive(Component)]
    pub(super) struct ProfileGroupHeader<'a> {
        #[common]
        common: Common,
        open: Bind<'a, bool>,
        #[style_key]
        focus: Color32,
        label: Arc<Galley>,
        count: Arc<Galley>,
        ink: Color32,
        dim: Color32,
        opacity: f32,
    }

    impl<'a> ProfileGroupHeader<'a> {
        pub(super) fn new(ui: &egui::Ui, open: Bind<'a, bool>, title: &str, imported: bool, count: usize) -> Self {
            let t = Tokens::get(ui.ctx());
            let label = crate::i18n::builtin_label(title, !imported);
            Self {
                common: Common::new(),
                open,
                focus: t.focus,
                label: ui.painter().layout_no_wrap(label.to_string(), t.semibold(13.0), t.text_label),
                count: ui.painter().layout_no_wrap(count.to_string(), t.font(12.0), t.text_dim),
                ink: t.text_label,
                dim: t.text_dim,
                opacity: ui.opacity(),
            }
            .label(label.to_string())
        }
    }

    impl Component for ProfileGroupHeader<'_> {
        const ROLE: Role = Role::BUTTON;
        const PARTS: bool = false;
        const OVERLAYS: bool = false;
        type Style = HeaderStyle;
        type Output = EditResponse<bool>;

        fn style(_: &StyleCx<'_>, key: ProfileGroupHeaderStyleKey) -> HeaderStyle {
            HeaderStyle { metrics: Metrics::new(), focus: FocusLook::new(Stroke::new(2.0, key.focus), -2.0) }
        }
        fn measure(&mut self, _: &MeasureCx<'_, Self>) -> Vec2 {
            vec2(0.0, 32.0)
        }
        fn sense(&self) -> Sense {
            Sense::CLICK | Sense::FOCUS
        }
        fn bind(&mut self) -> Option<BindMut<'_, bool>> {
            Some(self.open.reborrow())
        }
        fn update(&mut self, cx: &mut Cx<'_, Self>) {
            if cx.activation().is_some() {
                cx.set(!cx.value().copied().unwrap_or(true));
            }
        }
        fn access(&self, access: &mut craft::ui::contract::Access, cx: &Cx<'_, Self>) {
            access.expanded(cx.value().copied().unwrap_or(true));
        }
        fn paint(&mut self, ui: &mut PaintUi<'_>, cx: &Cx<'_, Self>) {
            let r = cx.rect;
            let center = pos2(r.left() + 22.0, r.center().y);
            // Same 16pt chevron path and 1.2pt stroke as icons::paint, without a second widget.
            let offsets = if cx.value().copied().unwrap_or(true) {
                [vec2(-4.0, -2.0), vec2(0.0, 2.0), vec2(4.0, -2.0)]
            } else {
                [vec2(-2.0, -4.0), vec2(2.0, 0.0), vec2(-2.0, 4.0)]
            };
            let label_at = pos2(r.left() + 36.0, r.center().y - self.label.size().y / 2.0);
            let count_at = pos2(r.right() - 22.0 - self.count.size().x, r.center().y - self.count.size().y / 2.0);
            let text = |at, galley, color| egui::epaint::TextShape::new(at, galley, color).with_opacity_factor(self.opacity).into();
            ui.reserve_slot(cx.visible).extend(
                &cx.response.ctx,
                vec![
                    egui::Shape::line(offsets.map(|offset| center + offset).to_vec(), Stroke::new(1.2, self.ink.gamma_multiply(self.opacity))),
                    text(label_at, Arc::clone(&self.label), self.ink),
                    text(count_at, Arc::clone(&self.count), self.dim),
                ],
            );
        }
        fn finish(self, cx: Cx<'_, Self>) -> EditResponse<bool> {
            cx.edit_response()
        }
    }
}

#[cfg(test)]
#[path = "profile_group_headers_external155_tests.rs"]
mod profile_group_headers_external155_tests;

/// `d` with profile `profile_id` (at 100 % unless it is the applied one).
fn with_profile_id(d: &DevelopSettings, profile_id: &str) -> DevelopSettings {
    let mut s = d.clone();
    if s.profile.id != profile_id {
        s.profile.id = profile_id.to_string();
        s.profile.amount = 100.0;
    }
    s
}

fn paint_thumbnail(app: &mut LightcraftApp, painter: &egui::Painter, id: PhotoId, s: &DevelopSettings, thumb: Rect, edge: usize) {
    if let Some(job) = app.session.variant_job(id, s, edge)
        && let Some(tex) = app.renderer.variant(job)
    {
        painter.image(tex.id(), thumb, cover_uv(thumb, tex.size), Color32::WHITE);
    }
}

#[allow(clippy::too_many_arguments)]
fn cell_ui(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    d: &DevelopSettings,
    id: PhotoId,
    tag: &str,
    p: &(String, String, String),
    cell: Rect,
    th: f32,
    edge: usize,
    thumbnail: &impl Fn(&mut LightcraftApp, &egui::Painter, PhotoId, &DevelopSettings, Rect, usize),
    held: &mut Held,
) {
    let (p_id, p_name, p_group) = (p.0.as_str(), p.1.as_str(), p.2.as_str());
    let t = Tokens::get(ui.ctx());
    let thumb = Rect::from_min_size(cell.min, vec2(cell.width(), th));
    let star = Rect::from_center_size(pos2(thumb.right() - 13.0, thumb.top() + 13.0), vec2(20.0, 20.0));
    let applied = d.profile.id == p_id;
    let fav = app.session.profile_favorites.iter().any(|f| f == p_id);
    // Reserve the unchanged face below the SDK controls so their keyboard focus rings stay visible.
    let face = craft::ui::primitives::PaintSlot::reserve(ui.painter());
    // what is said of an imported profile (its colour table, and why; the camera it is for): in the tile's accessible
    // description and on hover, with a warning mark in its corner when the profile loses something
    let note = app.session.imported_profile_report(p_id).as_ref().and_then(profile_tile_note);
    let controls = profile_cell_controls(ui, tag, p_id, p_name, cell, star, applied, fav, note.as_ref().map(|n| n.text.as_str()));
    let painted = craft::ui::primitives::PaintSlot::reserve(ui.painter());
    let hovered = controls.tile.hovered() || controls.star.hovered();
    let over_star = controls.star.hovered();
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    if real && (controls.tile.has_focus() || controls.star.has_focus()) {
        held.focus = Some((tag.to_string(), p_id.to_string()));
    }
    let s = with_profile_id(d, p_id);
    let painter = ui.painter();
    painter.rect_filled(thumb, 3.0, t.canvas);
    // A sizing or measuring pass only needs the layout; queueing a variant job would still
    // hash the settings and touch the texture LRU.
    if real {
        thumbnail(app, painter, id, &s, thumb, edge);
    }
    if applied {
        painter.rect_stroke(thumb.expand(1.0), 4.0, Stroke::new(2.0, t.pick), egui::StrokeKind::Outside);
    } else if hovered {
        painter.rect_stroke(thumb, 3.0, Stroke::new(1.0, t.text_dim), egui::StrokeKind::Outside);
    }
    let name_color = if applied { t.text } else { t.text_label };
    // cut short (with …) to the cell, so it never runs into its neighbour; the full name on hover
    let g = one_line(painter, crate::i18n::profile_label(p_id, p_name), t.font(12.0), name_color, cell.width() - 2.0);
    painter.galley(pos2(cell.left() + 2.0, thumb.bottom() + 12.0 - g.size().y / 2.0), g, name_color);
    // favourite star (always shown when set, on hover otherwise)
    if fav || hovered || controls.star_focus_visible {
        painter.circle_filled(star.center(), 10.0, Color32::from_black_alpha(110));
        crate::rating::paint_star(painter, star.shrink(4.0), fav, if fav || over_star { t.star } else { Color32::WHITE });
    }
    if real && hovered && !applied && !over_star {
        app.hover_preview =
            Some(HoverPreview { label: crate::i18n::tr_format!("Profile: {}", crate::i18n::profile_label(p_id, p_name)), settings: s.clone() });
        ui.data_mut(|m| m.insert_temp(egui::Id::unique("last-profile-hover"), (id, p_id.to_string())));
    } else if real && hovered && applied {
        // resting on the applied profile shows it (no preview), not the last other profile hovered
        ui.data_mut(|m| m.remove::<(PhotoId, String)>(egui::Id::unique("last-profile-hover")));
    }
    // Move only this cell's original face, not either SDK focus ring, into its reserved layer slot.
    face.extend(ui.ctx(), painted.take_after(ui.ctx()));
    let mut tooltip = format!(
        "{} ({})",
        crate::i18n::profile_label(p_id, p_name),
        crate::i18n::builtin_label(p_group, lightcraft_engine::presets::profile(p_id).is_some())
    );
    if let Some(note) = &note {
        // a warning mark in the tile's corner (sized like the favourite star's, in the theme's caution colour on its
        // chrome) when the profile loses something; the note under the name on hover either way
        if note.warns {
            let r = star.height() * 0.4;
            let mark = pos2(thumb.left() + star.height() * 0.55, thumb.top() + star.height() * 0.55);
            ui.painter().circle(mark, r, t.chrome, Stroke::new((r * 0.2).max(1.0), t.caution));
            ui.painter().text(mark, egui::Align2::CENTER_CENTER, "!", t.font(r * 1.6), t.caution);
        }
        tooltip.push('\n');
        tooltip.push_str(&note.text);
    }
    let _ = controls.tile.clone().on_hover_text(tooltip.clone());
    let _ = controls.star.clone().on_hover_text(tooltip);
    profile_cell_apply(app, ui, p_id, controls.intent);
    profile_context_menu(app, ui, &controls.tile, p_id, p_name);
}

/// Right-click menu of a profile cell: favourite for every profile; rename and delete only for
/// the user's imported ones (LUT and camera profiles), like the user presets. The built-in
/// profiles stay as they are. Shared by the browser's tiles and the profile dropdown's rows.
pub(crate) fn profile_context_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, tile: &egui::Response, p_id: &str, p_name: &str) {
    use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
    use craft::ui::menu::{Menu, MenuItem};
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) || crate::widgets::carrying(ui.ctx()) {
        return;
    }
    Menu::context(crate::i18n::profile_label(p_id, p_name).to_string(), tile).id_salt(("profile-context-menu", tile.id)).show(ui, |ui, _| {
        // (worked out only while the menu is open: the browser draws one of these per tile, every frame)
        let imported = lightcraft_engine::presets::profile(p_id).is_none();
        let fav = app.session.profile_favorites.iter().any(|f| f == p_id);
        if MenuItem::new(crate::i18n::tr(if fav { "Remove from Favorites" } else { "Add to Favorites" })).show(ui).ran
            && let Err(e) = app.run("profile.favorite", json!({"id": p_id}))
        {
            app.toast_error(ui.ctx(), e);
        }
        if !imported {
            return;
        }
        craft::ui::display::Divider::horizontal().show(ui);
        if MenuItem::new(crate::i18n::tr("Rename…")).show(ui).ran {
            crate::panels::dialogs::prompt(
                app,
                "Rename Profile",
                "Profile name",
                p_name,
                "profile.renameImported",
                json!({"id": p_id, "library": app.session.library_generation()}),
                "name",
            );
        }
        // only imported LUT profiles change group (camera profiles keep theirs)
        if lightcraft_engine::cmd::lut_profiles::is_lut_id(p_id) {
            // the groups of imported LUT profiles other than the profile's own
            let own = app.session.profile_info(p_id).map(|(_, g)| g.to_string()).unwrap_or_default();
            let mut other_groups: Vec<String> = Vec::new();
            for x in &app.session.lut_profiles {
                if x.group != own && !other_groups.contains(&x.group) {
                    other_groups.push(x.group.clone());
                }
            }
            Menu::submenu_row(ui, crate::i18n::tr("Move to Group"), |ui, _| {
                for g in &other_groups {
                    // (a move is refused when the group already has a profile of that name)
                    if MenuItem::new(g.clone()).show(ui).ran
                        && let Err(e) = app.run("profile.moveImported", json!({"id": p_id, "group": g}))
                    {
                        app.toast_error(ui.ctx(), e);
                    }
                }
                if MenuItem::new(crate::i18n::tr("New Group…")).show(ui).ran {
                    crate::panels::dialogs::prompt(
                        app,
                        "Move Profile to New Group",
                        "Group name",
                        "",
                        "profile.moveImported",
                        json!({"id": p_id, "library": app.session.library_generation()}),
                        "group",
                    );
                }
            });
        }
        craft::ui::display::Divider::horizontal().show(ui);
        if MenuItem::new(crate::i18n::tr("Delete Profile")).show(ui).ran {
            match app.run("profile.deleteImported", json!({"id": p_id})) {
                Ok(r) => {
                    if let Some(said) = copies_left(&r) {
                        app.toast_error(ui.ctx(), said);
                    }
                }
                Err(e) => app.toast_error(ui.ctx(), e),
            }
        }
    });
}

/// After Delete Group…: tell the user why it was refused, or which copies stayed behind (nothing when all went).
pub(crate) fn tell_group_deletion(app: &mut LightcraftApp, ctx: &egui::Context, r: Result<serde_json::Value, String>) {
    if let Some(said) = r.map_or_else(Some, |r| copies_left(&r)) {
        app.toast_error(ctx, said);
    }
}

/// What to tell the user when a deleted profile's copy in the library could not be removed (`failed` of the answer of
/// `profile.deleteImported` / `profile.deleteGroup`): the profile is gone, the file stays. `None` when all went.
pub(crate) fn copies_left(r: &serde_json::Value) -> Option<String> {
    let left: Vec<String> = r["failed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| format!("{}: {}", f.get(0).and_then(|v| v.as_str()).unwrap_or_default(), f.get(1).and_then(|v| v.as_str()).unwrap_or_default()))
        .collect();
    if left.is_empty() {
        return None;
    }
    let more = if left.len() > 2 { "…" } else { "" };
    Some(crate::i18n::tr_format!("Deleted, but a copy could not be removed from the library: {}{}", left[..left.len().min(2)].join("; "), more))
}

/// What a profile tile says about an imported profile ([`profile_tile_note`]).
#[derive(Debug, PartialEq)]
struct TileNote {
    /// The note in words (the tile's accessible description and its hover text).
    text: String,
    /// The profile loses something (its colour table can't be used, is missing or can't be read now): the tile shows a
    /// warning mark. A table applied with an assumed curve, or a profile made for one camera, is noted without one.
    warns: bool,
}

/// What a profile tile says about the imported profile `report` describes
/// ([`lightcraft_engine::Session::imported_profile_report`]); `None`: nothing to say.
fn profile_tile_note(report: &serde_json::Value) -> Option<TileNote> {
    let text = crate::menus::profile_row_note(report)?;
    let warns = matches!(report["colorTable"].as_str(), Some("notSupported" | "missing" | "unreadable"));
    Some(TileNote { text, warns })
}

/// The two independent owners for one cell. The later star wins the overlapping pointer
/// region in the SDK sensing arena; it is never a coordinate branch of the tile's activation.
struct ProfileCellControls {
    tile: egui::Response,
    star: egui::Response,
    star_focus_visible: bool,
    intent: ProfileCellIntent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileCellIntent {
    None,
    Favorite,
    Apply,
}

#[allow(clippy::too_many_arguments)]
fn profile_cell_controls(
    ui: &mut egui::Ui,
    tag: &str,
    p_id: &str,
    p_name: &str,
    cell: Rect,
    star: Rect,
    applied: bool,
    fav: bool,
    note: Option<&str>,
) -> ProfileCellControls {
    use craft::ui::contract::{Props as _, Show as _};
    let tile_key = if tag.is_empty() { format!("profileCell:{p_id}") } else { format!("profileCell:{tag}:{p_id}") };
    let star_key = format!("profileStar:{}{}", if tag.is_empty() { "" } else { "fav:" }, p_id);
    let label = crate::i18n::profile_label(p_id, p_name).to_string();
    let tile = cell_action::ProfileCellAction::new(ui)
        .id_salt(("profile-tile", tile_key.as_str()))
        .label(label.clone())
        .description(match note {
            Some(note) => format!("{}; {note}", crate::i18n::tr(if applied { "On" } else { "Off" })),
            None => crate::i18n::tr(if applied { "On" } else { "Off" }).to_string(),
        })
        .selected(applied)
        .show_at(ui, cell);
    let star_out = cell_action::ProfileCellAction::new(ui)
        .id_salt(("profile-star", star_key.as_str()))
        .label(format!("{}: {}", crate::i18n::tr("Favorite"), label))
        .description(crate::i18n::tr(if fav { "On" } else { "Off" }).to_string())
        .selected(fav)
        .show_at(ui, star);
    let real = !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx());
    if real {
        crate::widgets::register_response(tile_key, cell, &tile.response);
        crate::widgets::register_response(star_key, star, &star_out.response);
    }
    // A single command at most, even if an activation source is ever shared by mistake.
    let intent = if !real {
        ProfileCellIntent::None
    } else if craft::ui::contract::clicked(&star_out.response) {
        ProfileCellIntent::Favorite
    } else if !applied && craft::ui::contract::clicked(&tile.response) {
        ProfileCellIntent::Apply
    } else {
        ProfileCellIntent::None
    };
    ProfileCellControls { tile: tile.response, star: star_out.response, star_focus_visible: star_out.focus_visible, intent }
}

/// Shared with in-memory tests: the real command boundary, not a model-mutating focus proxy.
fn profile_cell_apply(app: &mut LightcraftApp, ui: &egui::Ui, p_id: &str, intent: ProfileCellIntent) {
    if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) {
        return;
    }
    match intent {
        ProfileCellIntent::Favorite => {
            let _ = app.run("profile.favorite", json!({"id": p_id}));
        }
        ProfileCellIntent::Apply => {
            let _ = app.run("develop.profile", json!({"id": p_id, "amount": 100}));
            ui.data_mut(|m| m.remove::<(PhotoId, String)>(egui::Id::unique("last-profile-hover")));
        }
        ProfileCellIntent::None => {}
    }
}

/// The tile and star keep their existing host-painted face. Each is a real SDK leaf with
/// its own accessibility node and Tab stop; the pipeline alone owns activation and focus.
mod cell_action {
    use craft::behavior::{Metrics, Sense};
    use craft::ui::contract::{Common, Component, Cx, Focus as _, NoValue, Outcome, PaintUi, Role};
    use craft::ui::style::{ComponentStyle, FocusLook, StyleCx};
    use egui::{Color32, Stroke};
    #[derive(Clone, Debug, PartialEq, ComponentStyle)]
    pub(super) struct ActionStyle {
        #[style(metrics)]
        metrics: Metrics,
        #[style(focus)]
        focus: FocusLook,
    }
    #[derive(Component)]
    pub(super) struct ProfileCellAction {
        #[common]
        common: Common,
        #[style_key]
        focus: Color32,
    }
    impl ProfileCellAction {
        pub(super) fn new(ui: &egui::Ui) -> Self {
            Self { common: Common::new(), focus: crate::theme::Tokens::get(ui.ctx()).focus }
        }
    }
    pub(super) struct ActionOutput {
        pub(super) response: egui::Response,
        pub(super) focus_visible: bool,
    }
    impl Outcome for ActionOutput {
        type Value = NoValue;
        fn response(&self) -> &egui::Response {
            &self.response
        }
    }
    impl Component for ProfileCellAction {
        const ROLE: Role = Role::BUTTON;
        const PARTS: bool = false;
        const OVERLAYS: bool = false;
        type Style = ActionStyle;
        type Output = ActionOutput;
        fn style(_: &StyleCx<'_>, key: ProfileCellActionStyleKey) -> ActionStyle {
            ActionStyle { metrics: Metrics::new(), focus: FocusLook::new(Stroke::new(2.0, key.focus), -2.0) }
        }
        fn sense(&self) -> Sense {
            Sense::CLICK | Sense::FOCUS
        }
        fn paint(&mut self, _: &mut PaintUi<'_>, _: &Cx<'_, Self>) {}
        fn finish(self, cx: Cx<'_, Self>) -> ActionOutput {
            ActionOutput { response: cx.response.clone(), focus_visible: cx.focus_visible() }
        }
    }
}

#[cfg(test)]
#[path = "profile_tile_favorite_tests.rs"]
mod profile_tile_favorite_tests;

#[cfg(test)]
#[path = "profile_tile_note_tests.rs"]
mod profile_tile_note_tests;

#[cfg(test)]
mod thumb_edge_tests {
    use super::thumb_edge;

    /// Snapped to the engine buckets: a resize reuses the same cache key until the next bucket.
    #[test]
    fn thumb_edge_snaps_to_engine_buckets() {
        // Inputs are the photo's shown size (`Photo::shown_size`), not raw catalog w/h.
        // 109 × 82 pt cell; square photo at 1× → 128
        assert_eq!(thumb_edge(109.0, 82.0, 1.0, 1000.0, 1000.0), 128);
        // square at 2× needs ~218 px → 256
        assert_eq!(thumb_edge(109.0, 82.0, 2.0, 1000.0, 1000.0), 256);
        // 3:2 landscape at 2×: height cover needs ~1.125 × 218 → 256
        assert_eq!(thumb_edge(109.0, 82.0, 2.0, 3000.0, 2000.0), 256);
        // 2:3 portrait at 2×: width cover needs 1.5 × 218 = 327 → 384
        // (a 3000×2000 source rotated upright is shown as this)
        assert_eq!(thumb_edge(109.0, 82.0, 2.0, 2000.0, 3000.0), 384);
        // 234 pt cell at 2× landscape: 1.125 × 468 ≈ 527 → 512 (engine Thumb max)
        assert_eq!(thumb_edge(234.0, 176.0, 2.0, 3000.0, 2000.0), 512);
        // never below the first bucket
        assert_eq!(thumb_edge(40.0, 30.0, 1.0, 1000.0, 1000.0), 128);
        // huge ppp still caps at 512
        assert_eq!(thumb_edge(520.0, 390.0, 4.0, 2000.0, 3000.0), 512);
        // a crop that changes the shown aspect: 4:3 landscape still covers the height at 256
        assert_eq!(thumb_edge(109.0, 82.0, 2.0, 2000.0, 1500.0), 256);
        // a tighter portrait crop covers the width at 384, not the source's 256
        assert_eq!(thumb_edge(109.0, 82.0, 2.0, 1500.0, 2000.0), 384);
    }
}
