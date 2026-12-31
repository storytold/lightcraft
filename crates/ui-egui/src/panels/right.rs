//! The right-hand panel next to the tool strip: Edit, Crop, Remove, Masking, Red Eye, Info,
//! Keywords, Versions, Activity, Bursts.

use craft::theme::TypeRole;
use egui::{Align2, Rect, Sense, pos2, vec2};
use lightcraft_catalog::PhotoId;
use serde_json::json;

use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::{divider, register, slider, text_button, text_button_quiet};

mod crop;
mod history;
mod info;
mod keywords;

#[cfg(test)]
pub(crate) use crop::aspect_label;
use crop::{crop, red_eye, remove};
pub(crate) use crop::{tool_overlay_options, upright_note};
#[cfg(test)]
use history::{HistoryRow, history_row, short_time};
use history::{activity, versions};
use info::info;
#[cfg(test)]
pub(crate) use info::mixed_meta;
pub(crate) use info::{InfoData, human_size};
pub(crate) use keywords::forget_stale_enter_keywords;
use keywords::keywords;

/// The right column's scroll area for `panel`: one per panel, the same with or without a selected photo (the
/// Keywords panel shows its list either way).
fn scroll_salt(panel: RightPanel) -> (&'static str, RightPanel) {
    ("right-scroll", panel)
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let panel_rect = ui.max_rect();
    let frame = egui::Frame::NONE.fill(t.chrome).stroke(egui::Stroke::new(1.0, t.divider));
    frame.show(ui, |ui| {
        // the bursts are the view's, not a photo's: they are there without a selection
        if app.ui.right == RightPanel::Bursts {
            super::bursts::show(app, ui);
            return;
        }
        // (taken on every pass the panel is drawn; one from earlier than the pass before is forgotten)
        // (a sizing or measuring run in the pass leaves it for the real draw, which would else find it gone)
        let held = if ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx()) { None } else { held_offset(ui.ctx()) };
        let Some(id) = app.session.active() else {
            // the Keyword List is the library's, not a photo's: it is there without a selection
            if app.ui.right == RightPanel::Keywords {
                // (without a selection there is no Add keyword box for Add Keywords to put the cursor in)
                app.ui.focus_keywords = None;
                egui::ScrollArea::vertical().id_salt(scroll_salt(RightPanel::Keywords)).auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if fold_header(app, ui, "keywording", "Keywords") {
                        padded(ui, |ui| {
                            ui.label(egui::RichText::new(crate::i18n::tr("Select photos to give them keywords.")).color(t.text_dim));
                        });
                    }
                    super::keyword_list::show(app, ui);
                });
                return;
            }
            if app.ui.right == RightPanel::Info && !super::empty_library::shown(&app.session) {
                header(ui, "Info");
                let any_gps = info::info_data(app, None).any_gps;
                padded(ui, |ui| super::locations::controls(app, ui, any_gps));
                return;
            }
            let r = ui.max_rect();
            // the panel's frame goes round the whole panel, as it does round a photo's tools: with nothing allocated it
            // drew its border round an empty rect, a stray dot under the tab
            ui.allocate_rect(r, egui::Sense::hover());
            // every tab (Edit, Info, Versions…) says it: nothing to show until photos come in
            if super::empty_library::shown(&app.session) {
                super::empty_message(ui, r, "No photos yet", "Import photos to get started");
            } else {
                super::empty_message(ui, r, "No photo selected", "Select a photo to edit");
            }
            return;
        };
        // A clip has no frame to develop: show the reason instead of live controls whose changes
        // the engine would refuse (playback and frame edits come in a later update).
        let develop_panel = matches!(
            app.ui.right,
            RightPanel::Edit | RightPanel::Profiles | RightPanel::Crop | RightPanel::Remove | RightPanel::Masking | RightPanel::RedEye
        );
        if develop_panel && app.session.catalog.photo(id).is_some_and(|p| p.is_video()) {
            let r = ui.max_rect();
            super::empty_message(ui, r, "A video has no frame to develop", "Playback and frame edits come in a later update");
            return;
        }
        // the Edit panel's histogram stays above its sliders as they scroll (#2679)
        let top = ui.cursor().top();
        if app.ui.right == RightPanel::Edit && app.ui.histogram {
            ui.spacing_mut().item_spacing.y = 0.0;
            super::edit::histogram(app, ui, id);
        }
        // under it, also above the scrolling sliders: the values of the pixel under the pointer
        // (Window ▸ Pixel Values) and the scope chosen in Window ▸ Vectorscope
        if app.ui.right == RightPanel::Edit {
            ui.spacing_mut().item_spacing.y = 0.0;
            super::scopes::request_frame(app, ui, id);
            if app.ui.pixel_values {
                super::pixel_values::show(app, ui, id);
            }
            super::scopes::show(app, ui, id);
            // a scope's dock panel dropped on the histogram or what is under it comes back
            super::scopes::take_panels(app, ui, Rect::from_x_y_ranges(panel_rect.x_range(), top..=ui.cursor().top()));
        }
        // each panel keeps its own scroll position: Edit is where it was after Masking or Crop
        let mut area = egui::ScrollArea::vertical().id_salt(scroll_salt(app.ui.right)).auto_shrink([false, false]);
        if let Some(offset) = held {
            area = area.vertical_scroll_offset(offset);
        }
        // (where the pass starts: by its end egui may have pulled a shrunken panel's offset back)
        let area_id = ui.data(|d| d.get_temp::<egui::Id>(egui::Id::unique(AREA)));
        let ended = ui.data(|d| d.get_temp::<f32>(egui::Id::unique(ENDED)));
        let start = held.or(ended).or_else(|| area_id.and_then(|a| egui::scroll_area::State::load(ui.ctx(), a)).map(|s| s.clamped_offset().y));
        // (only a real pass says where it started: a sizing or measuring run in the next pass would write the offset
        // the last pass ended at, which egui has already pulled back as the content shrank, and the hold would count that
        // change twice)
        if !(ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())) {
            ui.data_mut(|d| match start {
                Some(o) => {
                    d.insert_temp(egui::Id::unique(OFFSET), o);
                }
                None => d.remove::<f32>(egui::Id::unique(OFFSET)),
            });
        }
        let scrolled = area.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            match app.ui.right {
                RightPanel::Edit => super::edit::show(app, ui, id),
                RightPanel::Profiles => super::profiles::show(app, ui, id),
                RightPanel::Crop => crop(app, ui, id),
                RightPanel::Remove => remove(app, ui, id),
                RightPanel::Masking => super::masking::show(app, ui, id),
                RightPanel::RedEye => red_eye(app, ui, id),
                RightPanel::Negative => super::negative::show(app, ui, id),
                RightPanel::Info => info(app, ui, id),
                RightPanel::Keywords => keywords(app, ui, id),
                RightPanel::Versions => versions(app, ui, id),
                RightPanel::Activity => activity(app, ui, id),
                RightPanel::Bursts | RightPanel::None => {}
            }
            // Tab and focus requests keep the focused control in view
            super::scroll_focus::reveal_focus(ui, egui::Id::unique("right-scroll-focus"));
        });
        ui.data_mut(|d| d.insert_temp(egui::Id::unique(AREA), scrolled.id));
        // (the offset this real pass ended at: the next pass holds from it, not from the state a sizing or
        // measuring run in between may already have pulled back as the content shrank)
        if !(ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())) {
            ui.data_mut(|d| d.insert_temp(egui::Id::unique(ENDED), scrolled.state.clamped_offset().y));
        }
    });
}

/// The panel's scroll area, its offset as the last pass started, and how far
/// [`hold_list_in_place`] asks it to move.
const AREA: &str = "right-scroll-id";
const OFFSET: &str = "right-scroll-offset";
const HOLD: &str = "right-scroll-hold";
const ENDED: &str = "right-scroll-ended";

/// Where [`hold_list_in_place`] holds the panel: its offset as the pass before started, moved by as much as
/// the Keywords box grew. Set on the scroll area as it starts, so the pass drawn again shows the list
/// in place (a scroll asked for during a pass only lands a frame later).
fn held_offset(ctx: &egui::Context) -> Option<f32> {
    let (grew, asked) = ctx.data_mut(|d| d.remove_temp::<(f32, u64)>(egui::Id::unique(HOLD)))?;
    if asked.checked_add(1) != Some(ctx.cumulative_pass_nr()) {
        return None;
    }
    let offset = ctx.data(|d| d.get_temp::<f32>(egui::Id::unique(OFFSET)))?;
    Some((offset + grew).max(0.0)).filter(|o| o.is_finite())
}

pub fn header(ui: &mut egui::Ui, title: &str) {
    header_rect(ui, title);
}

/// [`header`], answering with the room the title row takes, for a panel that puts a control on the same line.
fn header_rect(ui: &mut egui::Ui, title: &str) -> Rect {
    let t = Tokens::get(ui.ctx());
    let title = crate::i18n::tr(title);
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
    ui.painter().text(
        pos2(r.left() + 24.0, r.center().y + 2.0),
        Align2::LEFT_CENTER,
        title,
        Tokens::role(ui, craft::theme::TypeRole::Heading),
        t.text,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, title));
    // Keep the label's bounds, and expose the title as a heading with a single spoken name.
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_level(2);
        node.clear_value();
        node.set_label(title);
    });
    r
}

/// A panel title that folds its section shut and open again (`section:{id}`; kept in
/// [`crate::state::UiState::folded_sections`]). Says whether the section is open.
pub fn fold_header(app: &mut LightcraftApp, ui: &mut egui::Ui, id: &str, title: &str) -> bool {
    let (_, r) = ui.allocate_space(vec2(ui.available_width(), 46.0));
    let title = crate::i18n::tr(title);
    let resp = crate::panels::detail::host::target(ui, ("fold-header", id), r, crate::panels::detail::host::Target::new(title));
    fold_title(app, ui, id, r, &resp, title)
}

/// [`fold_header`] for a title whose room is already taken (`r`, answering as `resp`).
pub fn fold_title(app: &mut LightcraftApp, ui: &egui::Ui, id: &str, r: Rect, resp: &egui::Response, title: &str) -> bool {
    let t = Tokens::get(ui.ctx());
    let open = !app.ui.section_folded(id);
    crate::widgets::announce_disclosure(resp, true, open, title);
    register(ui, format!("section:{id}"), r);
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(r, 0.0, t.chrome.gamma_multiply(1.06));
    }
    if resp.has_focus() {
        p.rect_stroke(r.shrink(2.0), 4.0, egui::Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    }
    p.text(pos2(r.left() + 24.0, r.center().y + 2.0), Align2::LEFT_CENTER, title, Tokens::role(ui, craft::theme::TypeRole::Heading), t.text);
    let chevron = Rect::from_center_size(pos2(r.right() - 30.0, r.center().y + 2.0), vec2(14.0, 14.0));
    paint(p, chevron, if open { Icon::ChevronDown } else { Icon::ChevronRight }, t.icon);
    if craft::ui::contract::clicked(resp) {
        app.ui.toggle_folded(id);
    }
    open
}

pub fn label_row(ui: &mut egui::Ui, label: &str, value: &str) {
    let t = Tokens::get(ui.ctx());
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 24.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr(label), Tokens::role(ui, TypeRole::Body), t.text_dim);
    ui.painter().text(pos2(r.left() + 110.0, r.center().y), Align2::LEFT_CENTER, value, Tokens::role(ui, TypeRole::Body), t.text_label);
}

fn padded(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let gap = craft::ui::runtime::env::Env::of(ui).tokens.space.gap;
    egui::Frame::NONE.inner_margin(crate::widgets::panel_margin(gap.stack, gap.stack)).show(ui, add);
}

#[cfg(test)]
mod tests;
