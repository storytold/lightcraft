use craft::ui::contract::{Props as _, ShowContainer as _, Trigger};
use craft::ui::menu::Menu;
use craft::ui::style::TypeRole;

use super::albums::top_level_drop_target;
use super::rows::{
    AlbumDrag, MenuAt, ROW_HEIGHT, SectionDrag, SideEvent, SideRow, SideSpec, entry, heading_gutter, heading_height, host_menu, measuring, rule,
    side_list, tree_label_lead,
};
use super::{Icon, LightcraftApp, Rect, SidebarSection, Tokens, icon_button, json, pos2, register, vec2};

/// Space above a section's header.
pub(super) const SECTION_GAP: f32 = 10.0;

/// Height of a section's header.
pub(super) const SECTION_HEADER: f32 = 34.0;

/// One sidebar section: the gap above it, its header, and (while it is open) the rows `body`
/// draws. Every section goes through here, so they all fold, space and announce themselves alike.
/// `rows`: how many rows the section lists at its top level (a folded header says so).
pub(super) fn section(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    section: SidebarSection,
    rows: usize,
    body: impl FnOnce(&mut LightcraftApp, &mut egui::Ui),
) -> PlacedSection {
    ui.add_space(SECTION_GAP);
    let (_, header) = ui.allocate_space(vec2(ui.available_width(), SECTION_HEADER));
    // a hairline in the gap above tells the sections apart
    let t = Tokens::get(ui.ctx());
    let edge = visible_right(ui).min(header.right());
    let y = header.top() - SECTION_GAP / 2.0;
    ui.painter().hline(header.left() + 18.0..=(edge - 18.0).max(header.left() + 18.0), y, egui::Stroke::new(1.0, t.divider));
    let show = egui::Id::unique("left-show-section");
    if let Some((asked, frame)) = ui.data(|d| d.get_temp::<(SidebarSection, u64)>(show))
        && asked == section
    {
        ui.data_mut(|d| d.remove::<(SidebarSection, u64)>(show));
        // asked for by the frame before (a request the section was not drawn for is forgotten),
        // and up or down only: the sidebar stays where it was scrolled sideways
        if ui.ctx().cumulative_frame_nr().saturating_sub(frame) <= 2 {
            let view_top: f32 = ui.data(|d| d.get_temp(egui::Id::unique("left-view-top"))).unwrap_or(header.top());
            let delta = vec2(0.0, view_top - header.top());
            ui.scroll_with_delta_animation(delta, egui::style::ScrollAnimation::none());
        }
    }
    let open = section_header(app, ui, section, header, rows, false).open;
    if open {
        let rows_from = ui.cursor().top();
        body(app, ui);
        if ui.cursor().top() <= rows_from {
            empty_hint(app, ui, section);
        }
    }
    PlacedSection { section, top: header.top(), bottom: ui.cursor().top(), open, rows }
}

/// Where what the panel shows of the sidebar's content ends (screen x): the content is wider
/// than the panel while the sidebar scrolls sideways.
pub(super) fn visible_right(ui: &egui::Ui) -> f32 {
    visible_right_of(ui.ctx())
}

/// [`visible_right`] for a caller that has the context and not the `Ui` (a row's item closure, which
/// runs inside the list that owns the `Ui`).
pub(super) fn visible_right_of(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp(egui::Id::unique("left-visible-right"))).unwrap_or(f32::MAX)
}

/// Draw sidebar rows outside the sidebar (the Map view's albums) with their own list's visible
/// right edge `right`, then put the sidebar's back for its own rows.
pub(crate) fn with_visible_right<R>(ui: &mut egui::Ui, right: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let key = egui::Id::unique("left-visible-right");
    let sidebar = ui.data(|d| d.get_temp::<f32>(key));
    ui.data_mut(|d| d.insert_temp(key, right));
    let out = add(ui);
    ui.data_mut(|d| {
        if let Some(edge) = sidebar {
            d.insert_temp(key, edge);
        } else {
            d.remove::<f32>(key);
        }
    });
    out
}

/// The header of the open section whose own header has scrolled out of sight stays at the top of
/// the sidebar (widget `sidebarSectionPinned:<id>`), so it is always clear which section the rows
/// belong to, and the section can be folded, moved or hidden from anywhere in a long list. The
/// next section's header pushes it out as it arrives. `view_top`: where the visible part starts.
pub(super) fn pinned_header(app: &mut LightcraftApp, ui: &mut egui::Ui, placed: &[PlacedSection], view_top: f32) {
    let pinned = placed.iter().find(|p| p.open && p.top < view_top && p.bottom > view_top);
    let rect = pinned.map(|p| {
        let top = view_top.min(p.bottom - SECTION_HEADER);
        Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=top + SECTION_HEADER)
    });
    // rows ask where it is (next frame: they are laid out before it)
    ui.data_mut(|d| d.insert_temp(egui::Id::unique("left-pinned-rect"), rect));
    let (Some(p), Some(r)) = (pinned, rect) else { return };
    let t = Tokens::get(ui.ctx());
    let view = ui.clip_rect();
    // over the rows scrolling beneath it
    ui.painter().rect_filled(Rect::from_x_y_ranges(view.x_range(), r.y_range()), 0.0, t.chrome);
    ui.painter().hline(view.x_range(), r.bottom(), egui::Stroke::new(1.0, t.divider));
    if section_header(app, ui, p.section, r, p.rows, true).toggled {
        // folded from here: its own header comes into view, not whatever was below the section
        // (next frame, when the section is laid out folded: see `section`)
        let frame = ui.ctx().cumulative_frame_nr();
        ui.data_mut(|d| d.insert_temp(egui::Id::unique("left-show-section"), (p.section, frame)));
        ui.ctx().request_repaint();
    }
}

/// What an open section with nothing to list says in place of its rows (widget
/// `sidebarEmpty:<id>`), so the section stays where it is instead of disappearing. An empty
/// Folders also offers the ways to fill it ([`IMPORT_WAYS`]), as rows.
fn empty_hint(app: &mut LightcraftApp, ui: &mut egui::Ui, section: SidebarSection) {
    let t = Tokens::get(ui.ctx());
    let (_, r) = ui.allocate_space(vec2(ui.available_width(), ROW_HEIGHT));
    register(ui, format!("sidebarEmpty:{}", section.id()), r);
    let text = crate::i18n::tr(section.empty_hint());
    let galley = ui.painter().layout_no_wrap(text.to_string(), Tokens::role(ui, TypeRole::Body), t.text_dim);
    ui.painter().galley(pos2(r.left() + tree_label_lead(ui.ctx()), r.center().y - galley.size().y / 2.0), galley, t.text_dim);
    if section == SidebarSection::Folders {
        folders_import_rows(app, ui);
    }
}

/// Where a section was laid out this frame (screen y): from its header's top to the end of its rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlacedSection {
    pub section: SidebarSection,
    pub top: f32,
    pub bottom: f32,
    /// Not folded: its rows (or its note that there are none) are drawn.
    pub open: bool,
    /// How many rows it lists at its top level.
    pub rows: usize,
}

/// What a section's header says happened to it this frame.
struct HeaderOutcome {
    open: bool,
    /// A click folded or unfolded the section.
    toggled: bool,
}

/// Where a section dragged to `y` would go among the sections drawn: above the first one whose
/// middle is below `y` (`Some`), or after them all (`None`).
pub(crate) fn section_drop_before(placed: &[PlacedSection], y: f32) -> Option<SidebarSection> {
    placed.iter().find(|p| y < (p.top + p.bottom) / 2.0).map(|p| p.section)
}

/// The drags of sections and albums are the framework's drag sessions (so Escape and a lost press end
/// them): the app's own `dragging_section` and `dragging_album` follow the session, which the drop
/// targets, the auto-scroll and the tests read. Called first thing, before the lists are drawn.
pub(crate) fn adopt_drags(app: &mut LightcraftApp, ui: &egui::Ui) {
    if app.drawing_offscreen {
        return;
    }
    let ctx = ui.ctx();
    let down = ui.input(|i| i.pointer.primary_down());
    let (section, album) = (craft::ui::runtime::drag::active::<SectionDrag>(ctx), craft::ui::runtime::drag::active::<AlbumDrag>(ctx));
    let (section_flag, album_flag) = (egui::Id::unique("left-section-from-session"), egui::Id::unique("left-album-from-session"));
    let adopted = |flag: egui::Id| ui.data(|d| d.get_temp::<bool>(flag)).unwrap_or(false);
    match (section, app.ui.dragging_section) {
        (Some(p), None) if down => {
            app.ui.dragging_section = Some(p.section);
            // picked up by the pinned header, the drag starts inside the top edge (see `drag_auto_scroll`)
            ui.data_mut(|d| {
                d.insert_temp(egui::Id::unique("left-section-drag-from-pinned"), p.pinned);
                d.insert_temp(section_flag, true);
            });
        }
        (None, Some(_)) if adopted(section_flag) => {
            app.ui.dragging_section = None;
            ui.data_mut(|d| d.insert_temp(section_flag, false));
        }
        (None, None) => ui.data_mut(|d| {
            d.insert_temp(section_flag, false);
        }),
        _ => {}
    }
    match (album, app.ui.dragging_album) {
        (Some(p), None) if down => {
            app.ui.dragging_album = Some(p.0);
            ui.data_mut(|d| d.insert_temp(album_flag, true));
        }
        (None, Some(_)) if adopted(album_flag) => {
            app.ui.dragging_album = None;
            ui.data_mut(|d| d.insert_temp(album_flag, false));
        }
        (None, None) => ui.data_mut(|d| {
            d.insert_temp(album_flag, false);
        }),
        _ => {}
    }
}

/// While a section is dragged by its header: a line shows where it would go, releasing over the
/// sidebar moves it there (`view.sidebarMoveSection`), releasing elsewhere or Esc leaves it.
pub(super) fn section_drag(app: &mut LightcraftApp, ui: &mut egui::Ui, placed: &[PlacedSection]) {
    let Some(dragged) = app.ui.dragging_section else { return };
    let (released, pos) = ui.input(|i| (i.pointer.primary_released(), i.pointer.latest_pos()));
    let view = ui.clip_rect();
    let Some(pos) = pos.filter(|p| view.contains(*p)) else {
        if released {
            app.ui.dragging_section = None;
        }
        return;
    };
    let before = section_drop_before(placed, pos.y);
    if released {
        app.ui.dragging_section = None;
        let before = before.map_or(serde_json::Value::Null, |b| json!(b.id()));
        if let Err(e) = app.run("view.sidebarMoveSection", json!({"section": dragged.id(), "before": before})) {
            app.toast(ui.ctx(), e);
        }
        return;
    }
    // the line: in the gap above the section it would go before, or below the last one
    let y = match before {
        Some(b) => placed.iter().find(|p| p.section == b).map(|p| p.top - SECTION_GAP / 2.0),
        None => placed.last().map(|p| p.bottom + SECTION_GAP / 2.0),
    };
    if let Some(y) = y {
        let t = Tokens::get(ui.ctx());
        let line = Rect::from_min_max(pos2(view.left() + 8.0, y - 1.0), pos2(visible_right(ui).min(view.right()) - 8.0, y + 1.0));
        ui.painter().rect_filled(line, 1.0, t.accent);
        register(ui, "sidebarSectionDrop", line);
    }
}

/// A drag that ended anywhere (also outside the sidebar, or with the sidebar closed) is over. The
/// dragged section's name follows the pointer as the framework's drag ghost.
pub fn section_drag_feedback(app: &mut LightcraftApp, ctx: &egui::Context) {
    if app.ui.dragging_section.is_none() {
        return;
    }
    if !ctx.input(|i| i.pointer.primary_down()) || !app.ui.left_panel {
        app.ui.dragging_section = None;
        return;
    }
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
}

/// A section's header in `r`: a framework list row with a disclosure triangle in the gutter (where
/// tree rows have theirs), then the bold title; a click folds or unfolds the section (kept in the
/// UI state, so it survives restarts), and what the section adds to its header (its button, see
/// `header_button`) sits at the visible edge. A folded section says how many rows it holds (`rows`,
/// with Window ▸ Show Photo Counts). `pinned`: this is the copy kept at the top of the sidebar (see
/// `pinned_header`). Dragged by its header, a section moves among the others.
fn section_header(app: &mut LightcraftApp, ui: &mut egui::Ui, section: SidebarSection, r: Rect, rows: usize, pinned: bool) -> HeaderOutcome {
    let id = section.id();
    let title = crate::i18n::tr(section.title());
    let widget = if pinned { "sidebarSectionPinned" } else { "sidebarSection" };
    let button = header_button(app, section);
    // the list takes the header but for the room the button keeps at the visible edge
    let edge = r.right().min(visible_right(ui));
    let room = if button.is_some() { header_button_rect(ui, r).width() } else { 0.0 };
    // (its row is shorter than the header: centred, so the title and the button share a line)
    let height = heading_height(ui).min(r.height());
    let start = pos2(r.left() + heading_gutter(ui), r.center().y - height / 2.0);
    let list = Rect::from_min_max(start, pos2((edge - room).max(start.x + 40.0), start.y + height));
    let open = !app.ui.sidebar.is_collapsed(section);
    // (an album being dragged puts "Top Level" in the Albums header)
    let room_for_count = !(section == SidebarSection::Albums && app.ui.dragging_album.is_some());
    let note = (!open && rows > 0 && app.ui.show_counts && room_for_count).then(|| rows.to_string());
    let mut row = SideRow::new(format!("section:{id}"), "folder", title)
        .no_icon()
        .strong()
        // Compact Title is the SDK’s closest semibold size to the old 13.5 pt section label.
        .role(TypeRole::Title)
        .note(note)
        .group(open, format!("{widget}Chevron:{id}"))
        .unregistered();
    // (what the name leaves open, as Local's is the disk and not the library)
    if let Some(hint) = section.header_hint() {
        row = row.tip(crate::i18n::tr(hint));
    }
    let salt = format!("section-{widget}-{id}");
    let mut header = ui.new_child(egui::UiBuilder::new().max_rect(list));
    let out =
        side_list(&mut header, SideSpec::new(&salt, crate::i18n::tr("Sidebar section"), false).keep_focus().section_drag(section, pinned), vec![row]);
    let live = !measuring(ui) && ui.is_enabled();
    if live {
        if out.response.as_ref().is_some_and(egui::Response::has_focus) {
            super::set_focused_folder(ui.ctx(), super::FocusedFolder::Header(section));
        }
        register(ui, format!("{widget}:{id}"), r);
        if let Some(count) = out.shown.first().and_then(|row| row.count) {
            register(ui, format!("{widget}Count:{id}"), count);
        }
    }
    // the triangle or the row folds or unfolds it, once
    let mut toggled = false;
    let mut request = None;
    for event in &out.events {
        match event {
            SideEvent::Open { .. } | SideEvent::Activate(_) => toggled = true,
            SideEvent::Menu { key, at } => request = Some((key.clone(), MenuAt::Point(*at))),
        }
    }
    if toggled {
        app.ui.sidebar.toggle_collapsed(section);
    }
    host_menu(ui, &salt, crate::i18n::tr(section.title()), out.response.as_ref(), request, |ui, _| sections_menu(app, ui, Some(section)));
    let open = !app.ui.sidebar.is_collapsed(section);
    if section == SidebarSection::Albums {
        top_level_drop_target(app, ui, r);
    }
    if let Some(button) = button {
        show_header_button(app, ui, section, r, &button, pinned);
    }
    HeaderOutcome { open, toggled }
}

/// Side of a header's button.
const HEADER_BUTTON: f32 = 26.0;

/// A button at the end of a section's header (see [`header_button`]).
struct HeaderButton {
    /// Its widget is `icon:<id>`.
    id: &'static str,
    icon: Icon,
    /// What it does, in English: its tooltip and spoken name.
    tooltip: &'static str,
    action: HeaderAction,
}

/// What a header's button does when clicked.
enum HeaderAction {
    /// Does it at once (usually: opens a dialog).
    Run(fn(&mut LightcraftApp, &egui::Context)),
    /// Opens a menu with these items.
    Menu(fn(&mut LightcraftApp, &mut egui::Ui)),
}

/// The button a section has at the end of its header, if it has one. This is the one place that
/// says so: the header (its own and the pinned copy) draws the button at the visible edge, keeps
/// its clicks from folding the section and leaves it room beside a folded section's count.
fn header_button(app: &LightcraftApp, section: SidebarSection) -> Option<HeaderButton> {
    match section {
        SidebarSection::Albums => {
            Some(HeaderButton { id: "albumNew", icon: Icon::Plus, tooltip: "Create Album", action: HeaderAction::Menu(new_album_menu) })
        }
        SidebarSection::Keywords => {
            Some(HeaderButton { id: "keywordNew", icon: Icon::Plus, tooltip: "Create Keyword Tag", action: HeaderAction::Run(new_keyword) })
        }
        // (a host with no dialog to pick with can't import from here: no + either)
        SidebarSection::Folders => (import_ways(app).next().is_some()).then_some(HeaderButton {
            id: "foldersImport",
            icon: Icon::Plus,
            tooltip: "Import",
            action: HeaderAction::Menu(import_menu),
        }),
        SidebarSection::Local | SidebarSection::ByDate => None,
    }
}

/// The end of `header` kept for its button: at the visible edge, also when the sidebar is
/// scrolled sideways.
fn header_button_rect(ui: &egui::Ui, header: Rect) -> Rect {
    let right = visible_right(ui).min(header.right());
    Rect::from_min_max(pos2(right - 50.0, header.top()), pos2(right, header.bottom()))
}

/// Draw `button` at the end of `section`'s `header` and act on it.
fn show_header_button(app: &mut LightcraftApp, ui: &mut egui::Ui, section: SidebarSection, header: Rect, button: &HeaderButton, pinned: bool) {
    let mut hdr =
        ui.new_child(egui::UiBuilder::new().max_rect(header_button_rect(ui, header)).layout(egui::Layout::right_to_left(egui::Align::Center)));
    let resp = icon_button(&mut hdr, button.id, button.icon, vec2(HEADER_BUTTON, HEADER_BUTTON), false, true, button.tooltip);
    // A folder shortcut refuses here as on the header. (The button shares its egui focus with the
    // rest of the dock, so its response's `has_focus` can't tell.)
    if !measuring(ui) && ui.is_enabled() && craft::ui::runtime::focus::is_focused(ui.ctx(), resp.id) {
        super::set_focused_folder(ui.ctx(), super::FocusedFolder::Header(section));
    }
    match button.action {
        HeaderAction::Run(run) => {
            if resp.clicked() {
                run(app, ui.ctx());
            }
        }
        HeaderAction::Menu(items) => {
            Menu::new(crate::i18n::tr(button.tooltip).to_owned())
                .id_salt(("left-header-menu", button.id, pinned))
                .opened_by(&resp.response, Trigger::Click)
                .show(&mut hdr, |ui, _| items(app, ui));
        }
    }
}

/// Keywords' +: Create Keyword Tag, for a keyword at the usual place for new ones (not inside
/// whatever is picked in the Keyword List, which may not even be on screen).
/// Made from here, the keyword is shown here: Keywords opens down to it (`reveal_keyword`).
fn new_keyword(app: &mut LightcraftApp, _ctx: &egui::Context) {
    let mut dialog = crate::panels::keyword_list::create_dialog_inside(app, None);
    if let crate::state::Dialog::KeywordTag { reveal, .. } = &mut dialog {
        *reveal = true;
    }
    app.ui.dialog = Some(dialog);
}

/// The menu of a section's header (`on`) and of the My Photos title (`None`): hide this section,
/// show or hide any section, and go back to the usual arrangement. Its items are widgets
/// `sidebarMenu:hide`, `sidebarMenu:section:<id>` and `sidebarMenu:reset`.
pub(super) fn sections_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, on: Option<SidebarSection>) {
    let mut run = None;
    if let Some(section) = on {
        if entry("sidebar", crate::i18n::tr("Hide This Section")).widget("sidebarMenu:hide").show(ui) {
            run = Some(("view.sidebarSection", json!({"section": section.id(), "show": false})));
        }
        for (up, label, widget) in [(true, "Move Up", "sidebarMenu:moveUp"), (false, "Move Down", "sidebarMenu:moveDown")] {
            if entry("sidebar", crate::i18n::tr(label)).enabled(app.ui.sidebar.can_move(section, up)).widget(widget).show(ui) {
                run = Some(("view.sidebarMoveSection", json!({"section": section.id(), "direction": if up { "up" } else { "down" }})));
            }
        }
        rule(ui);
    }
    for s in app.ui.sidebar.sections().iter().filter(|s| s.id.available()) {
        let shown =
            entry("sidebar-section", crate::i18n::tr(s.id.title())).checked(!s.hidden).widget(format!("sidebarMenu:section:{}", s.id.id())).show(ui);
        if shown {
            run = Some(("view.sidebarSection", json!({"section": s.id.id(), "show": s.hidden})));
        }
    }
    rule(ui);
    if entry("sidebar", crate::i18n::tr("Reset Sidebar Sections")).enabled(!app.ui.sidebar.is_default()).widget("sidebarMenu:reset").show(ui) {
        run = Some(("view.sidebarReset", json!({})));
    }
    if let Some((command, params)) = run
        && let Err(e) = app.run(command, params)
    {
        app.toast(ui.ctx(), e);
    }
}

/// The menu of Albums' +: Create Album, Smart Album, Folder…
fn new_album_menu(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if entry("new-album", crate::i18n::tr("Create Album…")).show(ui) {
        app.ui.dialog = Some(crate::state::Dialog::NewAlbum { name: String::new(), folder: false, parent: None, include_selected: true, ids: None });
    }
    if entry("new-album", crate::i18n::tr("Create Smart Album…")).show(ui) {
        let dialog = crate::state::Dialog::smart_rules(
            None,
            String::new(),
            lightcraft_catalog::RuleSet { rules: vec![crate::panels::rules_editor::new_rule()], ..Default::default() },
            None,
        );
        app.ui.dialog = Some(dialog.asked_in(app.session.library_generation()));
    }
    if entry("new-album", crate::i18n::tr("Create Smart Album from Filter…")).show(ui) {
        app.ui.dialog = Some(crate::state::Dialog::NewSmartAlbum { name: String::new(), parent: None });
    }
    if entry("new-album", crate::i18n::tr("Create Folder…")).show(ui) {
        app.ui.dialog = Some(crate::state::Dialog::NewAlbum { name: String::new(), folder: true, parent: None, include_selected: false, ids: None });
    }
    // only once the albums were put in an order by hand
    if app.session.catalog.album_children_are_ordered(None) {
        rule(ui);
        if entry("new-album", crate::i18n::tr("Sort Albums A–Z")).tip(crate::i18n::tr("Go back to listing them by name")).show(ui) {
            let _ = app.run("album.sort", json!({}));
        }
    }
}

/// One way into the library from the Folders section: a command File ▸ Import offers, as a row of
/// the empty section and as an item of the header's + menu.
struct ImportWay {
    command: &'static str,
    /// In English (translated where it is shown).
    label: &'static str,
    /// The empty section's row: widget `source:<row>`.
    row: &'static str,
    /// The + menu's item: its widget.
    item: &'static str,
}

/// Import Photos…, and where the host has a folder picker (not the web build) Import from Folder….
const IMPORT_WAYS: [ImportWay; 2] = [
    ImportWay { command: "file.addPhotos", label: "Import Photos…", row: "folders:import", item: "button:foldersImportPhotos" },
    ImportWay { command: "file.addFolder", label: "Import from Folder…", row: "folders:importFolder", item: "button:foldersImportFolder" },
];

/// The ways in this build offers right now: a command that can't run is not offered. That is the menu's
/// own rule, and for Import Photos… (which the menu always enables, and which does nothing on a host with
/// no dialog to pick files with) a file picker of either kind. Decided up front, so the caller is free to
/// use `app` as it draws them.
fn import_ways(app: &LightcraftApp) -> impl Iterator<Item = &'static ImportWay> + use<> {
    let can_pick_files = app.services.pick_files.is_some() || app.services.picker.is_some();
    let offered = IMPORT_WAYS.each_ref().map(|w| crate::menus::ui_enabled(app, w.command) && (w.command != "file.addPhotos" || can_pick_files));
    IMPORT_WAYS.iter().zip(offered).filter_map(|(way, offered)| offered.then_some(way))
}

/// Run one of [`IMPORT_WAYS`] as its menu item does (it asks for the photos or the folder); a refusal is a toast.
fn run_import(app: &mut LightcraftApp, ctx: &egui::Context, way: &ImportWay) {
    if let Err(e) = app.run(way.command, json!({})) {
        app.toast(ctx, e);
    }
}

/// What an empty Folders offers below its "No imported folders yet": a row for each of [`IMPORT_WAYS`].
fn folders_import_rows(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let ways: Vec<&'static ImportWay> = import_ways(app).collect();
    if ways.is_empty() {
        return;
    }
    let rows = ways.iter().map(|way| SideRow::new(way.row, "plus", crate::i18n::tr(way.label))).collect();
    let out = side_list(ui, SideSpec::new("folders-import", crate::i18n::tr("Import"), false), rows);
    for event in &out.events {
        if let SideEvent::Activate(key) = event
            && let Some(way) = ways.iter().find(|way| way.row == key)
        {
            run_import(app, ui.ctx(), way);
        }
    }
}

/// The menu of Folders' +: Import Photos…, Import from Folder….
fn import_menu(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    for way in import_ways(app) {
        if entry("folders-import", crate::i18n::tr(way.label)).widget(way.item).show(ui) {
            run_import(app, ui.ctx(), way);
        }
    }
}

/// The My Photos title and, under it, the name of the open library (so nobody edits in the wrong
/// one, issue #902): a row of the framework's list. Its menu offers the sections' menu too: where
/// hidden sections come back from.
pub(super) fn sidebar_title(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let (_, hr) = ui.allocate_space(vec2(ui.available_width(), TITLE_HEIGHT));
    let library = crate::panels::settings::open_library_name(app);
    let mut row = SideRow::new("sidebarTitle", "folder", crate::i18n::tr("My Photos"))
        .no_icon()
        .strong()
        .role(TypeRole::Title)
        .unregistered()
        .detail(library.clone());
    if library.is_some()
        && let Some(l) = app.session.library.as_ref()
    {
        row = row.tip(l.dir.display().to_string());
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(hr).layout(egui::Layout::top_down(egui::Align::Min)));
    let out = side_list(&mut child, SideSpec::new("sidebar-title", crate::i18n::tr("My Photos"), false).flat().keep_focus(), vec![row]);
    if !measuring(ui) && ui.is_enabled() {
        if out.focused_key.is_some() {
            // The title is no branch: a folder shortcut refuses instead of acting on the selected folder.
            super::set_focused_folder(ui.ctx(), super::FocusedFolder::Leaf);
        }
        if let Some(response) = &out.response {
            crate::widgets::register_response("sidebarTitle", hr, response);
        } else {
            register(ui, "sidebarTitle", hr);
        }
        if library.is_some() {
            register(ui, "label:libraryName", hr);
        }
    }
    let request = out.events.iter().find_map(|event| match event {
        SideEvent::Menu { key, at } => Some((key.clone(), MenuAt::Point(*at))),
        _ => None,
    });
    host_menu(ui, "sidebar-title", crate::i18n::tr("My Photos"), out.response.as_ref(), request, |ui, _| sections_menu(app, ui, None));
}

/// Height of the My Photos title.
const TITLE_HEIGHT: f32 = 44.0;

/// How many library photos have no file (Local browse records are not checked; see
/// `Photo::library_file`). Checking stats every file, which on a network share takes
/// seconds, so it runs on a worker thread: the count shown is the last finished one, refreshed
/// at most every 5 s, and at once (after the running check) when the catalog changed. The first
/// count and a recount after a catalog change are pending sidebar work
/// ([`super::fs_cached_running`]): the Missing Photos row they add or take away moves every row
/// below it. The timed refresh is not: it rarely changes the count, and on a share where counting
/// takes seconds, a headless run's fast simulated clock would start the next one before settling.
/// A catalog change during a timed refresh is pending from the frame it is seen, although its
/// recount starts only when the refresh ends.
///
/// A count lists the files on the UI thread and checks them later on its thread, so a photo
/// that moved, was relinked or left the library in between is found gone at its old place. Such
/// a count is still shown, so the row keeps up while edits keep coming, but only with the files
/// it found gone that are still the library's ([`still_listed`]): a move doesn't bring up a
/// Missing Photos row that its recount then takes away, moving every row below it twice. Whether
/// any of them is on a temporary KDE mount is read from those same files, set with the count.
pub(super) fn missing_count(app: &mut LightcraftApp, ui: &mut egui::Ui) -> (usize, bool) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::AcqRel, Ordering::Relaxed};
    #[derive(Clone, Default)]
    struct Job {
        /// The count shown: set on this thread from what a count found.
        n: std::sync::Arc<AtomicUsize>,
        /// Whether a file counted in `n` is on a temporary KDE mount: set with `n`, from the same files.
        kde_mount: std::sync::Arc<AtomicBool>,
        /// What the last count found gone, and the catalog revision it listed the files at;
        /// taken by the next frame.
        found: std::sync::Arc<std::sync::Mutex<Option<(u64, Vec<String>)>>>,
        running: std::sync::Arc<AtomicBool>,
        at: f64,
        rev: u64,
        /// A catalog change arrived while a count was running: its recount is pending work
        /// already, held until the recount stores its result.
        owed: bool,
    }
    let id = egui::Id::unique("missing-count");
    let now = ui.input(|i| i.time);
    let rev = app.session.catalog.revision;
    let mut job: Job = ui.data(|d| d.get_temp(id)).unwrap_or(Job { rev: u64::MAX, at: f64::MIN, ..Default::default() });
    if let Some((listed_at, gone)) = job.found.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        let counted: Vec<&str> = if listed_at == rev {
            gone.iter().map(String::as_str).collect()
        } else {
            still_listed(&gone, &lightcraft_engine::cmd::missing::candidates(&app.session.catalog))
        };
        job.kde_mount.store(counted.iter().any(|p| is_kde_session_mount(p)), Relaxed);
        job.n.store(counted.len(), Relaxed);
    }
    let running = job.running.load(Relaxed);
    if running && job.rev != rev && !job.owed {
        // the recount waits for the running count (a timed refresh, not waited for), but settling
        // must wait for it from now on
        super::local::fs_running_counter(ui.ctx()).fetch_add(1, AcqRel);
        job.owed = true;
        ui.data_mut(|d| d.insert_temp(id, job.clone()));
    }
    let fresh = now - job.at < 5.0 && job.rev == rev;
    if !fresh && !running {
        // the same scope as the Missing Photos view: library photos only, never Local browse records
        let paths = lightcraft_engine::cmd::missing::candidates(&app.session.catalog);
        let pending = (job.rev != rev).then(|| super::local::fs_running_counter(ui.ctx()));
        if let Some(p) = &pending
            && !job.owed
        {
            p.fetch_add(1, AcqRel);
        }
        // the recount takes over the entry held while it waited
        job.owed = false;
        job.running.store(true, Relaxed);
        job.at = now;
        job.rev = rev;
        #[cfg(test)]
        let test_delay = app.missing_count_test_delay;
        let (found, running, ctx, done) = (job.found.clone(), job.running.clone(), ui.ctx().clone(), pending.clone());
        let work = move || {
            #[cfg(test)]
            if let Some(d) = test_delay {
                std::thread::sleep(d);
            }
            let gone: Vec<String> =
                if cfg!(target_arch = "wasm32") { Vec::new() } else { paths.into_iter().filter(|p| !std::path::Path::new(p).exists()).collect() };
            *found.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((rev, gone));
            running.store(false, Relaxed);
            // after the result is stored: a frame that sees the pending count drop also sees the row
            if let Some(d) = done {
                d.fetch_sub(1, AcqRel);
            }
            ctx.request_repaint();
        };
        #[cfg(not(target_arch = "wasm32"))]
        if std::thread::Builder::new().name("lc-missing-count".into()).spawn(work).is_err() {
            // no thread to spare: keep the last count and try again after the next 5 s
            job.running.store(false, Relaxed);
            if let Some(p) = &pending {
                p.fetch_sub(1, AcqRel);
            }
        }
        #[cfg(target_arch = "wasm32")]
        work();
        ui.data_mut(|d| d.insert_temp(id, job.clone()));
    }
    (job.n.load(Relaxed), job.kde_mount.load(Relaxed))
}

fn is_kde_session_mount(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/run/user/") else { return false };
    let mut parts = rest.split('/');
    let uid = parts.next().unwrap_or_default();
    !uid.is_empty()
        && uid.bytes().all(|b| b.is_ascii_digit())
        && parts.next().and_then(|part| part.strip_prefix("kio-fuse-")).is_some_and(|suffix| !suffix.is_empty())
}

#[test]
fn kde_session_mount_matches_only_the_runtime_mount_component() {
    assert!(is_kde_session_mount("/run/user/1000/kio-fuse-ABC123/smb/nas/photo.jpg"));
    for ordinary in ["/mnt/nas/kio-fuse-ABC123/photo.jpg", "/run/user/1000/gvfs/photo.jpg", "/run/user/test/kio-fuse-ABC123/photo.jpg"] {
        assert!(!is_kde_session_mount(ordinary));
    }
}

/// The files a count found `gone` that are still among the library's files (`listed`, as
/// [`lightcraft_engine::cmd::missing::candidates`] lists them now): one for each photo that still
/// has it.
fn still_listed<'a>(gone: &'a [String], listed: &[String]) -> Vec<&'a str> {
    let listed: std::collections::HashSet<&str> = listed.iter().map(String::as_str).collect();
    gone.iter().map(String::as_str).filter(|p| listed.contains(p)).collect()
}
