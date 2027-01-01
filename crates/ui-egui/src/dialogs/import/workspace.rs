//! The full-window import screen: the sources on the left (cards and cameras, then the folders of the computer), the
//! photos of the chosen one in the middle — a grid, or one photo as large as the screen allows ([`loupe`]) — and every
//! option of the import on the right, with how the files are brought in along the top and saved sets of options along
//! the bottom. It edits the same [`ImportDialog`] as the compact review, so both start the same import.

use egui::{Align2, Rect, Stroke, UiBuilder, Vec2, pos2, vec2};
use serde_json::{Value, json};

use super::controls;
use super::{ImportDialog, LightcraftApp, Tokens};
use crate::i18n::tr;
use crate::state::Dialog;
use craft::theme::TypeRole;

pub(super) use grid::forget_folders;

mod grid;
mod loupe;
mod options;
pub(crate) mod settings;
mod source;
#[cfg(test)]
mod tests;

/// The smallest window (points) the screen fits in; a smaller one gets the compact review.
const MIN_WINDOW: Vec2 = vec2(860.0, 560.0);
/// The narrowest body with room for the sources and the options at once; in a narrower one they share a column.
const TWO_COLUMNS: f32 = 1090.0;

const TOP_BAR: f32 = 58.0;
const BOTTOM_BAR: f32 = 36.0;
const SOURCES: f32 = 232.0;
const OPTIONS: f32 = 326.0;
const GAP: f32 = 10.0;
/// Height of the source list shown alone ([`choose_source`]).
const SOURCE_LIST: f32 = 320.0;

/// Whether a window of `screen` has room for the full-window screen.
pub(crate) fn fits(screen: Rect) -> bool {
    screen.width() >= MIN_WINDOW.x && screen.height() >= MIN_WINDOW.y
}

/// The body's size in whole points, so the dialog never grows by a fraction each frame.
pub(crate) fn size(width: f32, height: f32) -> Vec2 {
    vec2(width.floor().max(1.0), height.floor().max(1.0))
}

/// The cards and cameras connected. In tests, the ones the test put in [`TEST_DEVICES`]: a card in the computer running
/// them is not theirs.
pub(super) fn devices() -> Vec<lightcraft_engine::devices::Device> {
    #[cfg(test)]
    {
        TEST_DEVICES.with(|d| d.borrow().clone())
    }
    #[cfg(not(test))]
    {
        lightcraft_engine::devices::devices()
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: the devices [`devices`] lists on this thread.
    pub(super) static TEST_DEVICES: std::cell::RefCell<Vec<lightcraft_engine::devices::Device>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Open the screen: on a connected card (copying from it), else with no source chosen yet.
pub(crate) fn open(app: &mut LightcraftApp, album: Option<u64>) -> Result<Value, String> {
    if app.ui.dialog.is_some() {
        return Err("another dialog is open".into());
    }
    if app.scan.as_ref().is_some_and(|t| !t.browse) || app.review_pending.is_some() {
        return Err("a scan is already running".into());
    }
    let mut d = blank(app);
    d.album = album.filter(|id| offered_album(app, *id));
    d.awaits_card = true;
    show_card(app, &mut d);
    app.ui.dialog = Some(Dialog::Import { opts: Box::new(d) });
    Ok(json!({"open": true}))
}

/// Show the photos of a connected card, while no source has been chosen.
fn show_card(app: &mut LightcraftApp, d: &mut ImportDialog) {
    if !d.awaits_card || app.scan.is_some() {
        return;
    }
    // (a camera that isn't a disk is read only when it is clicked: fetching its photos can take minutes)
    if let Some(card) = devices().into_iter().find(|device| device.camera.is_none())
        && let Err(e) = choose(app, d, vec![card.path])
    {
        log::warn!("import from {}: {e}", card.name);
    }
}

/// Open the screen on `sources`, their scan running in it.
pub(super) fn open_on(app: &mut LightcraftApp, sources: Vec<String>) -> Result<Value, String> {
    let mut d = blank(app);
    choose(app, &mut d, sources)?;
    app.ui.dialog = Some(Dialog::Import { opts: Box::new(d) });
    Ok(json!({"scanning": true}))
}

/// The screen with no source, set as the last import from it was.
fn blank(app: &LightcraftApp) -> ImportDialog {
    let mut d = ImportDialog { full: true, on_deleted: "restore".into(), library: Some(app.session.library_generation()), ..Default::default() };
    if let Some(last) = &app.ui.import_last {
        last.apply(&mut d);
    }
    d
}

/// A review made by a scan that ended while another dialog was open: shown as the preference says.
pub(super) fn offer(app: &LightcraftApp, d: &mut ImportDialog) {
    if !app.ui.import_full {
        return;
    }
    let (copy, moving) = (d.copy, d.move_files);
    if let Some(last) = &app.ui.import_last {
        last.apply(d);
    }
    d.full = true;
    if copy || on_card(&d.sources) {
        d.set_transfer(true, moving);
    }
}

/// The import screen that is open shows a camera's staged photos: `source` is the folder they are in, and they are moved
/// out of it into the library, into `album` when one was asked for.
pub(super) fn show_staged(app: &mut LightcraftApp, source: &str, album: Option<u64>) {
    if let Some(Dialog::Import { opts }) = &mut app.ui.dialog
        && opts.full
    {
        opts.sources = vec![source.to_owned()];
        opts.staged = true;
        opts.set_transfer(true, true);
    }
    if let Some(album) = album {
        choose_album(app, album);
    }
}

/// An import by copying was asked for (`file.addFromDevice`): an import screen that is open is set to it.
pub(crate) fn choose_copy(app: &mut LightcraftApp) {
    if let Some(Dialog::Import { opts }) = &mut app.ui.dialog
        && opts.full
        && !opts.copy
    {
        opts.set_transfer(true, false);
    }
}

/// An import into album `id` was asked for: an import screen that is open takes it, in place of the one chosen in it.
pub(crate) fn choose_album(app: &mut LightcraftApp, id: u64) {
    if !offered_album(app, id) {
        return;
    }
    if let Some(Dialog::Import { opts }) = &mut app.ui.dialog
        && opts.full
    {
        opts.album = Some(id);
        opts.new_album = None;
    }
}

fn offered_album(app: &LightcraftApp, id: u64) -> bool {
    app.session.catalog.album(lightcraft_catalog::AlbumId(id)).is_some_and(|a| !a.folder && !a.is_smart())
}

/// Whether any of `sources` is on a camera or memory card: such photos are copied unless asked otherwise, because the
/// card is emptied sooner or later.
fn on_card(sources: &[String]) -> bool {
    let devices = devices();
    sources.iter().map(std::path::Path::new).any(|p| {
        devices.iter().any(|d| source::on_device(p, d)) || p.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("DCIM"))
    })
}

/// Show `sources` in the screen, keeping its options. A card not shown before switches it to copying.
pub(super) fn choose(app: &mut LightcraftApp, d: &mut ImportDialog, sources: Vec<String>) -> Result<(), String> {
    d.awaits_card = false;
    if d.sources != sources && on_card(&sources) {
        d.set_transfer(true, false);
    }
    super::scan::load(app, d, sources)
}

/// A scan of the screen's own ended: its photos take the place of the ones listed, under the options chosen meanwhile
/// and in the view chosen meanwhile (the compact one, if the person switched to it). What the import was asked for with
/// (an album, copying) was set in the screen when the scan started, so a choice undone since stays undone.
pub(super) fn arrived(app: &mut LightcraftApp, mut found: ImportDialog, listed: lightcraft_engine::import::ListedFolders) {
    let Some(Dialog::Import { opts }) = &app.ui.dialog else { return };
    if !opts.in_library(app) {
        return;
    }
    let old = (**opts).clone();
    settings::ImportSettings::of(&old).apply(&mut found);
    found.full = old.full;
    found.album = old.album.filter(|id| offered_album(app, *id));
    found.new_album = old.new_album;
    found.event = old.event;
    found.recipe_name = old.recipe_name;
    found.filter = old.filter;
    found.sort = old.sort;
    found.sort_desc = old.sort_desc;
    if old.on_deleted != found.on_deleted {
        found.set_on_deleted(&old.on_deleted);
    }
    // a photo that was listed before keeps the mark it had, if it can still be imported
    for i in 0..found.candidates.len() {
        if let Some(on) = found.candidates.get(i).and_then(|c| old.kept_checks.get(&c.path)).copied()
            && found.importable(i)
            && let Some(c) = found.checked.get_mut(i)
        {
            *c = on;
        }
    }
    app.renderer.forget_imports();
    app.review_listed = Some(listed);
    app.ui.dialog = Some(Dialog::Import { opts: Box::new(found) });
}

/// Go back from the large view to the grid; `false` when the grid was showing.
pub(crate) fn leave_loupe(d: &mut ImportDialog) -> bool {
    d.reveal |= d.loupe;
    d.full && std::mem::take(&mut d.loupe)
}

/// The whole screen, `size` points. A measuring run only takes the room: nothing in it is laid out twice.
pub(crate) fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, size: Vec2) {
    let (_, rect) = ui.allocate_space(size);
    if controls::measuring(ui) {
        return;
    }
    show_card(app, d);
    let t = Tokens::get(ui.ctx());
    let order = grid::order(app, ui, d);
    grid::keyboard(app, ui, d, &order);
    let top = Rect::from_min_size(rect.min, vec2(rect.width(), if d.wide && d.loupe { 0.0 } else { TOP_BAR }));
    let bottom = Rect::from_min_max(pos2(rect.left(), rect.bottom() - BOTTOM_BAR), rect.max);
    let middle = Rect::from_min_max(pos2(rect.left(), top.bottom()), pos2(rect.right(), bottom.top()));
    let panels = !(d.wide && d.loupe);
    let narrow = is_narrow(rect);
    let (sources, options) = match (panels, narrow) {
        (false, _) => (0.0, 0.0),
        (true, true) => (OPTIONS, 0.0),
        (true, false) => (SOURCES, OPTIONS),
    };
    let left = Rect::from_min_size(middle.min, vec2(sources, middle.height()));
    let right = Rect::from_min_max(pos2(middle.right() - options, middle.top()), middle.max);
    let centre = Rect::from_min_max(pos2(left.right(), middle.top()), pos2(right.left(), middle.bottom()));
    ui.painter().rect_filled(centre, 0.0, t.grid_bg);
    let line = Stroke::new(1.0, t.divider);
    for y in [top.bottom(), bottom.top()] {
        ui.painter().hline(rect.x_range(), y, line);
    }
    if panels {
        ui.painter().vline(left.right(), middle.y_range(), line);
        if !narrow {
            ui.painter().vline(right.left(), middle.y_range(), line);
        }
    }
    if panels {
        part(ui, "import-ws-top", top.shrink2(vec2(0.0, 4.0)), |ui| top_bar(app, ui, d));
        if narrow {
            shared_column(app, ui, d, left.shrink2(vec2(0.0, 6.0)));
        } else {
            part(ui, "import-ws-sources", left.shrink2(vec2(0.0, 6.0)), |ui| source::panel(app, ui, d));
        }
    }
    part(ui, "import-ws-centre", centre.shrink2(vec2(GAP, 6.0)), |ui| grid::centre(app, ui, d, &order));
    if panels && !narrow {
        part(ui, "import-ws-options", right.shrink2(vec2(0.0, 6.0)), |ui| options::panel(app, ui, d));
    }
    part(ui, "import-ws-bottom", Rect::from_min_max(pos2(bottom.left(), bottom.top() + 6.0), bottom.max), |ui| bottom_bar(app, ui, d));
}

fn is_narrow(rect: Rect) -> bool {
    rect.width() < TWO_COLUMNS
}

/// The sources or the options, one at a time, in a narrow window.
fn shared_column(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, rect: Rect) {
    let shown = egui::Id::unique("import-ws-shows-options");
    // (with no source chosen there is nothing to set options for)
    let options = !d.sources.is_empty() && ui.ctx().data(|m| m.get_temp::<bool>(shown)).unwrap_or(false);
    let tabs = Rect::from_min_size(rect.min + vec2(GAP, 0.0), vec2(rect.width() - 2.0 * GAP, 24.0));
    part(ui, "import-ws-tabs", tabs, |ui| {
        let items = [("Source", "source"), ("Options", "options")];
        if let Some(i) = crate::widgets::segmented_joined(ui, "importColumn", &items, Some(usize::from(options)), tabs.width()) {
            ui.ctx().data_mut(|m| m.insert_temp(shown, i == 1));
        }
    });
    let below = Rect::from_min_max(pos2(rect.left(), tabs.bottom() + 6.0), rect.max);
    if options {
        part(ui, "import-ws-options", below, |ui| options::panel(app, ui, d));
    } else {
        part(ui, "import-ws-sources", below, |ui| source::panel(app, ui, d));
    }
}

/// The sources alone, for a window with no room for the screen: once one is chosen, the compact review shows its photos.
pub(super) fn choose_source(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), SOURCE_LIST));
    if !controls::measuring(ui) {
        part(ui, "import-ws-choose", rect, |ui| source::panel(app, ui, d));
    }
}

/// One area of the screen, laid out in `rect` and clipped to it.
fn part(ui: &mut egui::Ui, id: &str, rect: Rect, add: impl FnOnce(&mut egui::Ui)) {
    let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
    child.set_clip_rect(rect.expand(1.0).intersect(ui.clip_rect()));
    add(&mut child);
}

/// How the files are brought in, as one choice.
#[derive(Clone, Copy, PartialEq)]
enum Transfer {
    Dng,
    Copy,
    Move,
    Add,
}

impl Transfer {
    const ALL: [(Transfer, &'static str, &'static str); 4] = [
        (Transfer::Dng, "Copy as DNG", "copyDng"),
        (Transfer::Copy, "Copy", "copy"),
        (Transfer::Move, "Move", "move"),
        (Transfer::Add, "Add", "add"),
    ];
    fn of(d: &ImportDialog) -> Self {
        match (d.copy, d.move_files, d.dng) {
            (false, ..) => Self::Add,
            (true, true, _) => Self::Move,
            (true, false, true) => Self::Dng,
            (true, false, false) => Self::Copy,
        }
    }
    fn set(self, d: &mut ImportDialog) {
        d.set_transfer(self != Self::Add, self == Self::Move);
        if matches!(self, Self::Dng | Self::Copy) {
            d.dng = self == Self::Dng;
        }
    }
    fn says(self) -> &'static str {
        match self {
            Self::Dng => "Copy the photos to the destination, converting raw files to DNG",
            Self::Copy => "Copy the photos to the destination; the originals stay as they are",
            Self::Move => "Move the photos to the destination; each original is removed once its copy is verified",
            Self::Add => "Add the photos where they are, without copying or moving them",
        }
    }
}

/// From where ▸ how ▸ to where.
fn top_bar(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let t = Tokens::get(ui.ctx());
    let rect = ui.max_rect();
    let caption = Tokens::role(ui, TypeRole::Caption);
    let body = Tokens::role(ui, TypeRole::Body);
    // over the photos: between the two columns, or beside the shared one
    let narrow = is_narrow(rect);
    let (before, after) = if narrow { (OPTIONS, 0.0) } else { (SOURCES, OPTIONS) };
    let room = rect.width() - before - after - 2.0 * GAP;
    let width = 500.0f32.min(room).max(240.0);
    let modes = Rect::from_center_size(pos2((rect.left() + before + rect.right() - after) / 2.0, rect.top() + 14.0), vec2(width, 24.0));
    let items: Vec<(&str, &str)> = Transfer::ALL.iter().map(|(_, label, key)| (*label, *key)).collect();
    let now = Transfer::of(d);
    let can_copy = app.session.library.as_ref().is_some_and(|l| l.on_disk) || app.services.pick_folder.is_some();
    part(ui, "import-ws-mode", modes, |ui| {
        let active = Transfer::ALL.iter().position(|(m, ..)| *m == now);
        if let Some((mode, ..)) = crate::widgets::segmented_joined(ui, "importMode", &items, active, width).and_then(|i| Transfer::ALL.get(i))
            && (can_copy || *mode == Transfer::Add)
        {
            mode.set(d);
        }
    });
    let p = ui.painter();
    let colour = if now == Transfer::Move { t.caution } else { t.text_dim };
    let says = crate::widgets::one_line(p, tr(now.says()), caption.clone(), colour, room);
    p.galley(pos2(modes.center().x - says.size().x / 2.0, modes.bottom() + 5.0), says, colour);
    let place = |x: f32, right: bool, title: &str, value: &str, max: f32| {
        let align = if right { Align2::RIGHT_TOP } else { Align2::LEFT_TOP };
        p.text(pos2(x, rect.top() + 2.0), align, tr(title), caption.clone(), t.text_dim);
        let measure = |s: &str| p.layout_no_wrap(s.to_owned(), body.clone(), t.text).size().x;
        let shown = crate::widgets::elide_head(value, max, measure);
        p.text(pos2(x, rect.top() + 18.0), align, shown, body.clone(), t.text);
    };
    let from = match d.sources.as_slice() {
        [] => tr("Select a source").to_owned(),
        [one] => one.clone(),
        many => crate::i18n::tr_format!("{n} sources", n = many.len()),
    };
    place(rect.left() + GAP, false, "From", &from, (modes.left() - rect.left() - 2.0 * GAP).min(SOURCES + 30.0));
    if narrow {
        return; // (the options say where to)
    }
    let to = if d.copy { options::destination_name(app, d) } else { tr("Your library (the files stay in place)").to_owned() };
    place(rect.right() - OPTIONS + GAP, false, "To", &to, OPTIONS - 2.0 * GAP);
}

/// How much is about to be imported, and the saved sets of options.
fn bottom_bar(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.add_space(GAP);
        let n = d.selected_paths().len();
        let bytes: u64 =
            d.candidates.iter().zip(&d.checked).enumerate().filter(|(i, (_, on))| **on && d.importable(*i)).map(|(_, (c, _))| c.file_size).sum();
        let text = crate::i18n::tr_format!("{sel} of {n} photos · {size}", sel = n, n = d.candidates.len(), size = megabytes(bytes));
        let r = ui.label(egui::RichText::new(text).color(t.text));
        controls::register(ui, "label:importTotals", r.rect);
        if let Some(note) = super::scan_note(d) {
            let r = ui.label(egui::RichText::new(note).color(t.caution).small());
            controls::register(ui, "label:importScanNote", r.rect);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if controls::button(ui, "importCompact", "Compact view", false)
                .on_hover_text(tr("Show the short import review instead, now and from now on"))
                .clicked()
            {
                app.ui.import_full = false;
                d.full = false;
            }
        });
    });
}

/// A size as `12.3 MB`, or `1.23 GB` from a thousand of them.
fn megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb >= 1000.0 { format!("{:.2} GB", mb / 1000.0) } else { format!("{mb:.1} MB") }
}
