use super::rows::{ROW_HEIGHT, Said, count_width, library_rows, note_count_room, set_tree_open_with, tree_inside, tree_open};
use super::{LibrarySource, LightcraftApp, json};

/// By Date and Keywords count every photo in the library, so choosing a row shows those photos
/// from All Photos, not from whatever album or folder happened to be open, where they could be
/// missing (issue #341). Only when choosing (`on`), not when clearing the row again.
pub(crate) fn browse_all_photos(app: &mut LightcraftApp, on: bool) {
    if on && app.session.source != LibrarySource::All {
        let _ = app.run("library.source", json!({"kind": "all"}));
    }
}

/// The id of the open state of the By Date row `key`.
fn date_open_id(key: &str) -> egui::Id {
    egui::Id::unique(("date-open", key.to_owned()))
}

/// The By Date tree, on the framework's collection lifecycle.
pub(super) fn date_rows(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    if craft::ui::runtime::measure::active(ui.ctx()) && !ui.is_sizing_pass() {
        // A context-only measure supplies a supported non-publishing sizing UI,
        // rather than registering live collection input in the measured pass.
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).sizing_pass().invisible());
        sdk_date_rows(app, &mut child);
    } else {
        sdk_date_rows(app, ui);
    }
}

#[derive(Hash)]
struct DateItem {
    key: String,
    label: String,
    count: usize,
    depth: usize,
    group: bool,
    open: bool,
}
struct DateItems {
    shown: Vec<DateItem>,
    index: std::collections::HashMap<String, usize>,
    /// The keys of every row of the tree, when `shown` is only the window in view.
    all_keys: Option<std::collections::HashSet<String>>,
    stamp: u64,
}
impl craft::behavior::DisplayOrder<String> for DateItems {
    fn len(&self) -> usize {
        self.shown.len()
    }
    fn key(&self, at: usize) -> String {
        self.shown[at].key.clone()
    }
    fn index_of(&self, key: &String) -> Option<usize> {
        self.index.get(key).copied()
    }
    fn depth(&self, at: usize) -> usize {
        self.shown[at].depth
    }
    fn has_children(&self, at: usize) -> bool {
        self.shown[at].group
    }
    fn open(&self, at: usize) -> bool {
        self.shown[at].open
    }
    fn text(&self, at: usize) -> Option<std::borrow::Cow<'_, str>> {
        Some(std::borrow::Cow::Borrowed(&self.shown[at].label))
    }
    fn revision(&self) -> Option<u64> {
        Some(self.stamp)
    }
}
impl craft::behavior::ItemSource<String> for DateItems {
    fn size_hint(&self, _: usize) -> craft::behavior::SizeHint {
        craft::behavior::SizeHint::Height(ROW_HEIGHT)
    }
}
impl DateItems {
    /// The source of `shown`: each row's key at its place, and a revision over the rows as they are
    /// now, so the framework's memory of their heights and labels follows a window that moved.
    fn of(shown: Vec<DateItem>) -> Self {
        use std::hash::{Hash as _, Hasher as _};
        let index = shown.iter().enumerate().map(|(at, row)| (row.key.clone(), at)).collect();
        let mut hasher = std::hash::DefaultHasher::new();
        shown.hash(&mut hasher);
        Self { shown, index, all_keys: None, stamp: hasher.finish() }
    }

    /// The rows `built` of the tree, as the list's own source: it builds only these, the rows left
    /// out standing as the space above and below them (see `rows::rows_in_view`).
    fn windowed(mut self, built: std::ops::Range<usize>) -> Self {
        let all_keys = self.shown.iter().map(|row| row.key.clone()).collect();
        let shown = self.shown.drain(built).collect();
        Self { all_keys: Some(all_keys), ..Self::of(shown) }
    }

    /// Whether the tree has a row `key`, built in this frame or left out of the window.
    fn has_row(&self, key: &str) -> bool {
        self.all_keys.as_ref().map_or_else(|| self.index.contains_key(key), |all| all.contains(key))
    }

    fn from_groups(ui: &egui::Ui, groups: &[lightcraft_catalog::DateGroup]) -> Self {
        let mut shown = Vec::new();
        // `above`: what a row above said of the rows inside it (an Alt-click on its triangle opens or folds them all)
        let item = |key: &str, count: usize, depth: usize, above: Option<Said>| DateItem {
            key: key.into(),
            label: crate::i18n::date_group_label(key, true),
            count,
            depth,
            group: key.len() < 10,
            open: tree_open(ui, date_open_id(key), false, above),
        };
        for group in groups {
            let year = item(&group.year, group.count, 0, None);
            let opened = year.open;
            let year_id = date_open_id(&group.year);
            shown.push(year);
            if !opened {
                continue;
            }
            // a year's months open and fold with it; a month's days have nothing inside them to open
            let in_the_year = tree_inside(ui, year_id, None);
            for (month, count) in &group.months {
                let row = item(month, *count, 1, in_the_year);
                let opened = row.open;
                shown.push(row);
                if opened {
                    for (day, count) in group.days.iter().filter(|(day, _)| day.starts_with(month.as_str())) {
                        shown.push(item(day, *count, 2, None));
                    }
                }
            }
        }
        Self::of(shown)
    }
}

fn sdk_date_rows(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use craft::behavior::{ColumnKey, ColumnWidth, PartKey, Selection};
    use craft::ui::contract::{ActivateOn, Bind, CollectionEvent, ColumnAlign, ColumnSpec, Props as _, SelectMode, ShowCollection as _};
    use craft::ui::list::{List, ListRow};
    use craft::ui::primitives::IconSpec;
    use craft::ui::runtime::env::Env;
    use craft::ui::style::StyleCx;
    const NAME: ColumnKey = ColumnKey::new("by-date-caption");
    const COUNT: ColumnKey = ColumnKey::new("by-date-count");
    // tells this list's row height from the sidebar's other lists
    const SALT: &str = "by-date";
    let groups = app.caches.date_groups(&app.session.catalog);
    let all = DateItems::from_groups(ui, groups.as_ref());
    if all.shown.is_empty() {
        return;
    }
    // Every month of every expanded year can show its days: well over a thousand rows, more than the framework's
    // size guard (32,768 points) has room for, and a list that measured them all would stop showing (see
    // `rows::rows_in_view`). The rows in view are built, the rest stand as the space above and below them.
    let height = super::rows::row_height(ui, SALT);
    let lead_id = egui::Id::unique(("left-list-lead", SALT));
    let total = all.shown.len();
    let (window, above, below) = super::rows::rows_in_view(ui, total, height, None);
    let (built, above, below) = if window.is_empty() {
        // Keep the collection's focus owner alive even when no rows intersect the clip.
        let lead = ui.data(|d| d.get_temp::<String>(lead_id));
        let at = lead.as_ref().and_then(|key| all.index.get(key)).copied().unwrap_or_else(|| window.start.min(total - 1));
        (at..at + 1, at as f32 * height, (total - at - 1) as f32 * height)
    } else {
        (window.clone(), above, below)
    };
    let (left, top) = (ui.cursor().left(), ui.cursor().top());
    // Deeper source trees may widen the shared scroll content. Date rows don't need that width:
    // leave the extra room to the other trees rather than putting the date counts offscreen.
    let width = ui.available_width().min((super::sections::visible_right(ui) - left).max(0.0));
    for (at, row) in all.shown.iter().enumerate().filter(|(at, _)| !window.contains(at)) {
        // Offscreen rows keep their control names, including the one built only to keep focus.
        let place = egui::Rect::from_min_size(egui::pos2(left, top + at as f32 * height), egui::vec2(width, height));
        super::register(ui, format!("source:date:{}", row.key), place);
    }
    let source = all.windowed(built);
    let show_counts = app.ui.show_counts;
    // The collection's lead is transient navigation, not the photo filter. Only
    // its real Activate event executes the original source/filter commands.
    let picked = app.session.filter.date.as_ref();
    if above > 0.0 {
        ui.add_space(above);
    }
    let out = library_rows(ui, SALT, egui::vec2(width, source.shown.len() as f32 * ROW_HEIGHT), |ui| {
        let env = Env::of(ui);
        let style = StyleCx::of_env(ui.ctx(), &env);
        let mut columns = vec![ColumnSpec::new(NAME, "", ColumnWidth::fill(1.0))];
        let width = if show_counts {
            let width = count_width(&style, source.shown.iter().map(|item| (item.count.to_string(), None)));
            columns.push(ColumnSpec::new(COUNT, "", ColumnWidth::Fixed(width)).align(ColumnAlign::End));
            width
        } else {
            0.0
        };
        note_count_room(ui, width);
        let mut selected = picked.cloned().map(Selection::single).unwrap_or_default();
        let mut drawn_lead: Option<String> = None;
        let out = List::<String>::new(crate::i18n::tr("By Date").to_owned())
            .id_salt("by-date-tree")
            .header(false)
            .tree(true)
            .natural_height(true)
            .select(SelectMode::Single)
            .activate(ActivateOn::Click)
            .selection(Bind::bound(&mut selected))
            .columns(columns)
            .enabled(ui.is_enabled())
            .show_items(ui, &source, &mut |key, icx| {
                if icx.row.lead {
                    drawn_lead = Some(key.clone());
                }
                let item = &source.shown[source.index[key]];
                let mut row =
                    ListRow::new(item.label.clone()).depth(item.depth).cells(icx.cells()).icon(IconSpec::svg(craft::behavior::IconId::new("clock")));
                if item.depth == 1 {
                    // the same month of two years is told apart: its triangle reads "Expand March 2025"
                    row = row.accessible_name(format!("{} {}", item.label, &item.key[..4]));
                }
                if item.group {
                    row = row.group(item.open);
                    // Public ItemCx/CollectionResponse opener API returns the real
                    // declared disclosure-part response; no invented hit geometry.
                    icx.part_opener(PartKey::new("disclosure"));
                }
                if picked == Some(key) {
                    row = row.strong(true);
                }
                if show_counts {
                    row = row.cell(COUNT, item.count.to_string()).cell_muted(COUNT);
                }
                row
            });
        (out, drawn_lead)
    });
    if below > 0.0 {
        ui.add_space(below);
    }
    let Some((out, drawn_lead)) = out else { return };
    let live = ui.is_enabled() && ui.is_visible() && !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) && out.response.enabled();
    if !live {
        return;
    }
    let moved_lead = out.events.iter().rev().find_map(|event| match event {
        CollectionEvent::LeadMoved { key, .. } => Some(key.clone()),
        _ => None,
    });
    let current_lead = moved_lead.or(drawn_lead);
    if let Some(key) = &current_lead {
        ui.data_mut(|d| d.insert_temp(lead_id, key.clone()));
    }
    if out.response.has_focus()
        && let Some(key) =
            current_lead.or_else(|| ui.data(|d| d.get_temp::<String>(lead_id)).filter(|k| source.has_row(k))).or_else(|| picked.cloned())
    {
        let target = if key.len() < 10 {
            super::FocusedFolder::Branch { kind: "date", open_id: date_open_id(&key), key }
        } else {
            super::FocusedFolder::SectionLeaf(super::SidebarSection::ByDate)
        };
        super::set_focused_folder(ui.ctx(), target);
    } else if out.response.has_focus() {
        // Focus is in the list but names no row yet: the command must not fall back to the selected folder.
        super::set_focused_folder(ui.ctx(), super::FocusedFolder::SectionLeaf(super::SidebarSection::ByDate));
    }
    // Clipping suppresses interaction and row updates, but does not move keyboard focus.
    if !out.response.rect.intersects(ui.clip_rect()) {
        return;
    }
    if let Some(first) = out.shown.first() {
        super::rows::note_row_height(ui, SALT, first.rect.height());
    }
    for row in &out.shown {
        if !row.rect.intersects(ui.clip_rect()) {
            continue;
        }
        super::register(ui, format!("source:date:{}", row.key), row.rect);
        if app.session.filter.date.as_ref() == Some(&row.key) {
            super::register(ui, format!("highlight:date:{}", row.key), row.rect);
        }
        for (column, rect) in &row.cells {
            if *column == NAME {
                super::register(ui, format!("label:date:{}", row.key), *rect);
            }
            if *column == COUNT && show_counts {
                super::register(ui, format!("count:date:{}", row.key), *rect);
            }
        }
        for (_, response) in &row.openers {
            crate::widgets::register_response(format!("dateToggle:{}", row.key), response.rect, response);
        }
    }
    for event in &out.events {
        match event {
            CollectionEvent::Open(change) if source.index.contains_key(&change.key) && change.key.len() < 10 => {
                // The legacy disclosure changes this exact group, including on
                // Alt-click; it never rewrites the other groups' remembered state.
                // Alt-click opens or folds every row inside a year, and says so once for all of them
                let all = change.key.len() == 4 && ui.input(|i| i.modifiers.alt);
                set_tree_open_with(ui, date_open_id(&change.key), change.open, all);
            }
            CollectionEvent::Activate(key) if source.index.contains_key(key) => {
                let sel = app.session.filter.date.as_deref() == Some(key.as_str());
                let v = if sel { serde_json::Value::Null } else { json!(key) };
                browse_all_photos(app, !sel);
                let _ = app.run("library.filter", json!({"date":v}));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "date_filter_flow_tests.rs"]
mod date_filter_port_tests;
