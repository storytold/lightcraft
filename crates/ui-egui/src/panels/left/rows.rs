use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::sync::{Arc, LazyLock};

use craft::behavior::{ColumnKey, ColumnWidth, DisplayOrder, IconId, ItemSource, PartKey, Selection, SizeHint};
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{
    ActivateOn, Bind, CollectionEvent, CollectionResponse, ColumnAlign, ColumnSpec, ListDrag, Pad, Props as _, SelectMode, Show as _,
    ShowCollection as _, ShowContainer as _, TooltipSpec,
};
use craft::ui::display::Divider;
use craft::ui::layout_components::Stack;
use craft::ui::list::{List, ListRow, ThumbSize, TreeIndent, TreeLeaves};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::{Env, ThemeScope, with_env};
use craft::ui::style::{StyleCx, TypeRole};
use egui::{Pos2, Rect};

use super::{SidebarSection, Tokens, pos2, register, vec2};

/// Temp-data key of the row (its widget id after `source:`, lower-case) the sidebar scrolls to
/// this frame: set before the sections are drawn, cleared after.
pub(super) const SCROLL_TO_ROW: &str = "left-scroll-to-row";

/// Temp-data key of the Folders choice whose rows above were last opened ([`reveal_chosen`]):
/// removed, they open again.
pub(super) const LIBFOLDER_REVEALED: &str = "libfolder-revealed";

/// Keep the Library’s pre-port 29 pt row rhythm, intentionally one point below Comfortable’s
/// default 30 pt slot. The 13 pt body line and 18 pt icon still fit; this also sizes empty hints.
pub(super) const ROW_HEIGHT: f32 = 29.0;

/// The deepest a tree of folders is followed: a catalog or a disk that loops must not run away.
pub(super) const MAX_DEPTH: usize = 64;

/// A list of this many rows or fewer is built whole; a longer one (a library can have thousands of
/// keywords or folders, issue #1011) builds the rows in view and a row below, and stands a filler
/// as tall as the rest in for the others.
const WINDOW_FROM: usize = 80;

/// Rows built below the visible ones.
const WINDOW_MARGIN: usize = 1;

/// What a disclosure triangle is called: "Expand Travel" / "Collapse Travel".
pub(crate) fn disclosure_name(open: bool, name: &str) -> String {
    if open { crate::i18n::tr_format!("Collapse {name}", name = name) } else { crate::i18n::tr_format!("Expand {name}", name = name) }
}

/// What was last said of a tree row (or of all the rows inside one), and when: `at` counts what
/// the user said this session, so what was said last holds.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Said {
    open: bool,
    at: u64,
    origin: egui::Id,
}

impl Said {
    pub(super) fn is_open(self) -> bool {
        self.open
    }

    pub(super) fn at(self) -> u64 {
        self.at
    }

    pub(super) fn origin(self) -> egui::Id {
        self.origin
    }
}

/// The later of two sayings.
fn newest(a: Option<Said>, b: Option<Said>) -> Option<Said> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.at > a.at { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// Where what is said of the rows inside the tree row `key` is kept.
fn inside_key(key: egui::Id) -> egui::Id {
    key.with("inside")
}

/// Changes whenever a branch or a whole subtree is opened or closed.
pub(super) fn tree_generation(ctx: &egui::Context) -> u64 {
    ctx.data(|d| d.get_temp(egui::Id::unique("tree-said"))).unwrap_or_default()
}

/// Say `open` of the tree row `key` (and of the rows inside it, when `with_inside`) from now on.
fn say_at(ctx: &egui::Context, key: egui::Id, open: bool, with_inside: bool) {
    ctx.data_mut(|d| {
        let now = d.get_temp_mut_or_default::<u64>(egui::Id::unique("tree-said"));
        *now += 1;
        let said = Said { open, at: *now, origin: key };
        d.insert_temp(key, said);
        if with_inside {
            d.insert_temp(inside_key(key), said);
            if !open {
                d.insert_temp(key.with("last-inside-close"), said);
            }
        }
    });
}

/// Whether the tree row `key` is open: the last thing said of it this session, or of a row above
/// it (`above`, see [`tree_inside`]), whichever is later, else `default`. A row that is not drawn
/// yet is as it is said when it is.
pub(super) fn tree_open(ui: &egui::Ui, key: egui::Id, default: bool, above: Option<Said>) -> bool {
    tree_open_at(ui.ctx(), key, default, above)
}

/// The same state read without a drawing UI.
pub(super) fn tree_open_at(ctx: &egui::Context, key: egui::Id, default: bool, above: Option<Said>) -> bool {
    newest(ctx.data(|d| d.get_temp(key)), above).map_or(default, |s| s.open)
}

/// What holds for the rows inside the tree row `key`: what was last said of all of them, or of
/// all the rows above `key` (`above`), whichever is later.
pub(super) fn tree_inside(ui: &egui::Ui, key: egui::Id, above: Option<Said>) -> Option<Said> {
    tree_inside_at(ui.ctx(), key, above)
}

/// The same inherited state read without a drawing UI.
pub(super) fn tree_inside_at(ctx: &egui::Context, key: egui::Id, above: Option<Said>) -> Option<Said> {
    newest(ctx.data(|d| d.get_temp(inside_key(key))), above)
}

/// The newest recursive collapse, including one superseded by an expansion.
pub(super) fn tree_inside_close_at(ctx: &egui::Context, key: egui::Id, above: Option<Said>) -> Option<Said> {
    newest(ctx.data(|d| d.get_temp(key.with("last-inside-close"))), above)
}

/// Open or close the tree row `key` from now on.
pub(super) fn set_tree_open(ui: &egui::Ui, key: egui::Id, open: bool) {
    say_at(ui.ctx(), key, open, false);
}

/// Open or close the tree row `key` from now on, and with it every row inside it when `with_inside` (the All-click a
/// disclosure triangle takes with Option (Alt) held): each row inside checks it as it is drawn ([`tree_inside`]).
pub(super) fn set_tree_open_with(ui: &egui::Ui, key: egui::Id, open: bool, with_inside: bool) {
    say_at(ui.ctx(), key, open, with_inside);
}

/// The same tree state change invoked without a drawing `Ui` (e.g. from keyboard shortcuts or automation commands).
pub(super) fn set_tree_open_at(ctx: &egui::Context, key: egui::Id, open: bool, with_inside: bool) {
    say_at(ctx, key, open, with_inside);
}

/// The row (its widget id, lower-case) the sidebar is asked to scroll to this frame
/// ([`SCROLL_TO_ROW`]).
fn scroll_target(ui: &egui::Ui) -> Option<String> {
    ui.data(|d| d.get_temp::<String>(egui::Id::unique(SCROLL_TO_ROW)))
}

/// Whether a layout is being measured or sized rather than shown: nothing is registered, run or
/// opened then.
pub(super) fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

// ------------------------------------------------------------------------------ the list

const NAME: ColumnKey = ColumnKey::new("side-caption");
const COUNT: ColumnKey = ColumnKey::new("side-count");
/// The room between the name and the count, where a colour label's dot sits.
const GAP: ColumnKey = ColumnKey::new("side-gap");

/// Width of [`GAP`] without and with a colour label's dot.
const GAP_PLAIN: f32 = 4.0;
const GAP_MARK: f32 = 16.0;

/// How far one level of a tree steps in while the panel has room: the framework draws a level as
/// wide as its icon slot, and the sidebar plans its width in this step.
pub(crate) const INDENT_STEP: f32 = 16.0;

/// The steps a level is tried at, widest first: the old app's ladder, handed to the framework as
/// the tree's `TreeIndent`.
const STEPS: [f32; 4] = [16.0, 14.0, 12.0, 10.0];

/// The narrowest a level is drawn, whatever the ladder offers: at 8 pt (the old app's floor) a
/// child's 16 pt chevron sits inside its parent's target. A level never steps in by less than this;
/// past it the sidebar scrolls sideways instead.
pub(crate) const MIN_INDENT_STEP: f32 = 12.0;

/// The most a row asks for its name: a longer one is cut with an ellipsis.
const MAX_NAME_NEED: f32 = 140.0;

/// Retain the former column width for small counts; widen it when the live font needs more room.
const MIN_COUNT_WIDTH: f32 = 40.0;

/// What a row keeps for its name when the step is chosen: the deepest row's name is not cut to
/// less than this while a narrower step would still keep it.
const MIN_NAME_ROOM: f32 = 80.0;

/// The room a count keeps at the right of the visible edge it is pinned to.
const COUNT_EDGE_ROOM: f32 = 18.0;

/// The least of its name a row shows before its count gives way (about three letters and an
/// ellipsis), and the room between the name and the count's slot.
const MIN_COUNT_NAME_ROOM: f32 = 36.0;
const NAME_GAP: f32 = 8.0;

/// Only the Library's source lists take this roomier type and quieter selection. Keep the
/// window's theme, section/title rows, and the SDK's high-contrast palette and focus ring.
fn library_row_scope(ctx: &egui::Context) -> ThemeScope {
    use crate::theme::{ThemeKind, current, framework_theme};
    use craft::theme::{ColorToken, Contrast, Size, ThemeDef};

    static THEMES: LazyLock<[Option<Arc<ThemeDef>>; ThemeKind::ALL.len()]> = LazyLock::new(|| {
        ThemeKind::ALL.map(|kind| {
            let mut theme = (*framework_theme(kind)?).clone();
            let t = Tokens::for_kind(kind);
            let pins = if kind.is_dark() { &mut theme.pins.dark } else { &mut theme.pins.light };
            let (selected, selected_hover, ink) = library_selection(kind, &t);
            for (token, color) in
                [(ColorToken::StateSelected, selected), (ColorToken::StateSelectedHover, selected_hover), (ColorToken::TextOnSelected, ink)]
            {
                pins.refs.remove(&token);
                pins.colors.insert(token, color);
            }
            Some(Arc::new(theme))
        })
    });
    let scope = ThemeScope::new().density(Size::Comfortable);
    if StyleCx::with_root(ctx, |cx| cx.contrast() == Contrast::High) {
        return scope;
    }
    let theme = current(ctx).and_then(|kind| ThemeKind::ALL.iter().position(|&k| k == kind)).and_then(|at| THEMES[at].clone());
    match theme {
        Some(theme) => scope.theme(theme),
        None => scope,
    }
}

/// Reuse the app’s light grid selection fill, with a slightly darker selected-hover state.
/// Dark themes use quiet fills that still stand off the panel, and both families keep the SDK’s square shape.
fn library_selection(kind: crate::theme::ThemeKind, t: &Tokens) -> (craft::theme::Rgba, craft::theme::Rgba, craft::theme::Rgba) {
    let (selected, hover) = if kind.is_dark() { (t.cell_selected, t.inset) } else { (t.cell_selected, t.cell_selected.lerp_to_gamma(t.text, 0.06)) };
    (selected.into(), hover.into(), t.text.into())
}

#[cfg(test)]
#[test]
fn quiet_library_selection_text_keeps_contrast() {
    use craft::theme::contrast_ratio;

    for kind in crate::theme::ThemeKind::ALL {
        let t = Tokens::for_kind(kind);
        let (selected, hover, ink) = library_selection(kind, &t);
        for fill in [selected, hover] {
            assert!(contrast_ratio(ink, fill) >= 4.5, "{kind:?}: selected text against row");
        }
    }
}

/// The leading slots the SDK places before the name: pad, disclosure and/or icon + gap.
fn label_lead(style: &StyleCx<'_>, disclosure: bool, icon: bool) -> f32 {
    let control = style.control();
    control.pad_x + if disclosure { control.icon } else { 0.0 } + if icon { control.icon + control.gap } else { 0.0 }
}

/// The leading edge of a top-level icon label in a Library tree (also where its empty hint sits).
pub(super) fn tree_label_lead(ctx: &egui::Context) -> f32 {
    StyleCx::with_root_scoped(ctx, &library_row_scope(ctx), |style| label_lead(style, true, true))
}

/// Align a Compact section disclosure with a Comfortable source-row disclosure, without changing
/// the section’s text role, vertical target, or scoped palette.
pub(super) fn heading_gutter(ui: &egui::Ui) -> f32 {
    let center = |style: &StyleCx<'_>| {
        let c = style.control();
        c.pad_x + 0.5 * c.icon
    };
    let env = Env::of(ui);
    let heading = center(&StyleCx::of_env(ui.ctx(), &env));
    let list = StyleCx::with_root_scoped(ui.ctx(), &library_row_scope(ui.ctx()), center);
    (list - heading).max(0.0)
}

/// How tall the list row of a section's heading is.
pub(super) fn heading_height(ui: &egui::Ui) -> f32 {
    ListRow::row_height(&StyleCx::of_env(ui.ctx(), &Env::of(ui)), ThumbSize::None, false)
}

/// The exact laid-out target, passed to the outer ScrollArea only once its children have drawn.
pub(super) const REVEAL_RECT: &str = "left-reveal-rect";

/// Width of a count column after SDK cell padding. Measure each distinct text in its fixed role,
/// or both body weights for source rows that change weight with selection.
pub(super) fn count_width(style: &StyleCx<'_>, texts: impl IntoIterator<Item = (String, Option<TypeRole>)>) -> f32 {
    let mut seen = std::collections::HashSet::new();
    let ink = texts
        .into_iter()
        .filter(|value| seen.insert(value.clone()))
        .map(|(text, role)| match role {
            Some(role) => style.text_width(role, &text),
            None => style.text_width(TypeRole::Body, &text).max(style.text_width(TypeRole::BodyStrong, &text)),
        })
        .fold(0.0, f32::max);
    (ink.ceil() + 2.0 * style.control().pad_x).max(MIN_COUNT_WIDTH)
}

/// Retain the largest section’s trailing slots for the next layout pass, even when input is blocked.
pub(super) fn note_count_room(ui: &egui::Ui, width: f32) {
    ui.data_mut(|d| {
        let room = d.get_temp_mut_or_insert_with::<f32>(egui::Id::unique("left-count-room"), || 0.0);
        *room = room.max(width);
    });
}

/// How wide the sidebar's content needs to be, from the deepest row of the last frame: the panel's
/// width, or more when the levels leave too little room for the names. One frame behind, which
/// needs no second layout pass. 0 until the first frame has been drawn.
pub(super) fn content_width(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("left-content-width"))).unwrap_or(0.0)
}

/// A row `steps` levels of indent deep (see [`SideRow::steps`]) says how deep the tree goes, for
/// this frame's step and width.
fn note_steps(ui: &egui::Ui, steps: usize) {
    ui.data_mut(|d| {
        let m = d.get_temp_mut_or_insert_with::<usize>(egui::Id::unique("left-deepest-steps"), || 0);
        *m = (*m).max(steps);
    });
}

/// The widest step of [`STEPS`] (at or above [`MIN_INDENT_STEP`]) at which a row `steps` levels of
/// indent deep keeps [`MIN_NAME_ROOM`] for its name and room for its count in a panel `panel_w`
/// wide. In steps rather than continuously, so a row does not slide about at every point the panel
/// is dragged; when even the narrowest does not fit, the sidebar scrolls sideways as before.
pub(crate) fn step_for(panel_w: f32, steps: usize, lead: f32, count_room: f32) -> f32 {
    if steps < 2 {
        return INDENT_STEP;
    }
    let room = panel_w - lead - MIN_NAME_ROOM - count_room;
    // (a rung below the floor is never drawn: the ladder above it is all there is, then the scroll)
    STEPS.into_iter().find(|step| *step >= MIN_INDENT_STEP && steps as f32 * *step <= room).unwrap_or(MIN_INDENT_STEP)
}

/// The step a level is drawn with this frame: [`step_for`]'s choice of the last frame, so every
/// list of one frame indents alike and nothing needs a second layout pass.
pub(crate) fn indent_step(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(egui::Id::unique("left-indent-step"))).unwrap_or(INDENT_STEP)
}

/// How far right a row `steps` levels of indent deep is drawn this frame.
fn indent_x(ctx: &egui::Context, steps: usize) -> f32 {
    steps as f32 * indent_step(ctx)
}

/// Called once a frame after the lists: the step the deepest row leaves room for, and the width it
/// asks for, become next frame's. Returns whether either changed.
pub(super) fn settle_layout(ctx: &egui::Context, panel: f32) -> bool {
    let deepest = ctx.data_mut(|d| d.remove_temp::<usize>(egui::Id::unique("left-deepest-steps"))).unwrap_or(0);
    let lead = tree_label_lead(ctx);
    let count_room = ctx.data_mut(|d| d.remove_temp::<f32>(egui::Id::unique("left-count-room"))).unwrap_or(0.0);
    let step = step_for(panel, deepest, lead, count_room);
    let step_changed = (step - indent_step(ctx)).abs() > 0.01;
    if step_changed {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("left-indent-step"), step));
    }
    let wide = (deepest as f32 * step + lead + MAX_NAME_NEED + count_room).max(panel);
    let width_changed = (wide - content_width(ctx)).abs() > 0.5;
    if width_changed {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("left-content-width"), wide));
    }
    if step_changed || width_changed {
        ctx.request_repaint();
    }
    step_changed || width_changed
}

/// One row of a sidebar list, as the framework's list shows it.
#[derive(Clone, Debug, Hash)]
pub(super) struct SideRow {
    /// The collection's key: unique in its list.
    pub key: String,
    /// What the control channel calls the row: `source:<id>`, `label:<id>`, `count:<id>`...
    /// (several rows can share one, as a folder listed under two places does).
    pub id: String,
    pub label: String,
    /// What a screen reader says when it is not the label (a folder's colour label).
    pub spoken: Option<String>,
    pub icon: Option<&'static str>,
    pub count: Option<usize>,
    pub depth: usize,
    pub group: bool,
    pub open: bool,
    /// The label in the strong weight (a section's title).
    pub strong: bool,
    /// The type role of the label, when it is not the list's own (the My Photos title).
    pub role: Option<TypeRole>,
    /// Text for the count's column that is not a count of photos (a folded section's rows).
    pub note: Option<String>,
    /// A second, smaller line under the label.
    pub detail: Option<String>,
    /// A colour label's dot, before the count.
    pub mark: Option<egui::Color32>,
    /// What resting on the row says.
    pub tip: Option<String>,
    /// The control-channel name of the row's disclosure triangle.
    pub toggle: Option<String>,
    /// List the row under the usual `source:`, `label:`, `count:` names.
    pub register: bool,
    /// A filler this many points tall, standing in for rows that are not built.
    fill: Option<u32>,
}

impl SideRow {
    pub(super) fn new(id: impl Into<String>, icon: &'static str, label: impl Into<String>) -> Self {
        let id = id.into();
        SideRow {
            key: id.clone(),
            id,
            label: lightcraft_catalog::keywords::one_line(&label.into()).into_owned(),
            spoken: None,
            icon: Some(icon),
            count: None,
            depth: 0,
            group: false,
            open: false,
            strong: false,
            role: None,
            note: None,
            detail: None,
            mark: None,
            tip: None,
            toggle: None,
            register: true,
            fill: None,
        }
    }

    pub(super) fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    pub(super) fn spoken(mut self, spoken: impl Into<String>) -> Self {
        self.spoken = Some(spoken.into());
        self
    }

    pub(super) fn no_icon(mut self) -> Self {
        self.icon = None;
        self
    }

    pub(super) fn count(mut self, count: Option<usize>) -> Self {
        self.count = count;
        self
    }

    pub(super) fn depth(mut self, depth: usize) -> Self {
        self.depth = depth;
        self
    }

    /// The row has rows inside it, `open` or not, and a triangle that says so.
    pub(super) fn group(mut self, open: bool, toggle: impl Into<String>) -> Self {
        self.group = true;
        self.open = open;
        self.toggle = Some(toggle.into());
        self
    }

    pub(super) fn strong(mut self) -> Self {
        self.strong = true;
        self
    }

    pub(super) fn role(mut self, role: TypeRole) -> Self {
        self.role = Some(role);
        self
    }

    pub(super) fn note(mut self, note: Option<String>) -> Self {
        self.note = note;
        self
    }

    pub(super) fn detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }

    pub(super) fn mark(mut self, mark: Option<egui::Color32>) -> Self {
        self.mark = mark;
        self
    }

    pub(super) fn tip(mut self, tip: impl Into<String>) -> Self {
        self.tip = Some(tip.into());
        self
    }

    pub(super) fn unregistered(mut self) -> Self {
        self.register = false;
        self
    }

    fn label_role(&self) -> TypeRole {
        if self.strong { self.role.unwrap_or(TypeRole::BodyStrong) } else { TypeRole::Body }
    }

    /// How many levels of indent the framework gives this row: a group steps in by its depth, a
    /// leaf inside a group one more, past its parent's disclosure column (`tree_steps`).
    pub(super) fn steps(&self) -> usize {
        craft::ui::list::tree_steps(self.depth, self.group)
    }
}

/// What a row's count column shows: whether photo counts are on, and whether the list has a count
/// column at all (counts shown, or a row with a note of its own).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counts {
    shown: bool,
    column: bool,
    tree: bool,
}

impl Counts {
    /// The text a row puts in its count column: its note, or its count of photos.
    fn text(self, item: &SideRow) -> Option<String> {
        item.note.clone().or_else(|| item.count.filter(|_| self.shown).map(|n| n.to_string()))
    }
}

/// A row's cells and what it shows in them, with its count pinned at the sidebar's visible right
/// edge as the old sidebar drew it: the counts keep one column at the edge while the content
/// scrolls sideways under it, and the name is cut just before it, so a count never covers a name.
/// A row too deep to hold both keeps its count (and its colour label's dot) wholly past the edge,
/// where a sideways scroll reaches it, rather than being cut in two by the edge. A list that fits
/// the panel needs no pinning: its rows end at the edge, and the count's own column already cuts
/// the name before it.
struct Pinned {
    /// The row's cells, with [`COUNT`] and [`GAP`] moved to where the pin keeps them.
    cells: Vec<(ColumnKey, Rect)>,
    /// The name as drawn: cut with an ellipsis where it does not fit before the count.
    label: String,
    /// Whether the row shows less than the whole name.
    cut: bool,
    /// Where the name starts.
    name_left: f32,
    /// The name as far as it is drawn, from the row's start.
    label_rect: Rect,
    /// The count's text where it sits (only for a row that shows one).
    count: Option<Rect>,
    /// A colour label's dot where it sits.
    dot: Option<Rect>,
}

impl Pinned {
    /// The row `item` in `rect` with the cells `cells` the list laid out for it, and what its
    /// count column shows (`counts`).
    fn of(style: &StyleCx<'_>, rect: Rect, cells: &[(ColumnKey, Rect)], item: &SideRow, counts: Counts) -> Self {
        let ctx = style.frame_ctx();
        let measure = |text: &str| style.text_width(item.label_role(), text);
        // (a leaf in a tree keeps the triangle's slot, which is wider than a narrowed step)
        let disclosure = item.group || counts.tree;
        let indent = if counts.tree { indent_x(ctx, item.depth) } else { 0.0 };
        let lead = label_lead(style, disclosure, item.icon.is_some()) + indent;
        let count_text = counts.text(item);
        let name_at = cells.iter().position(|(column, _)| *column == NAME);
        let count_at = cells.iter().position(|(column, _)| *column == COUNT);
        let gap_at = cells.iter().position(|(column, _)| *column == GAP);
        let Some(name_cell) = name_at.and_then(|at| cells.get(at)).map(|(_, rect)| *rect) else {
            // a list without columns: the row is all label
            return Pinned {
                cells: cells.to_vec(),
                label: item.label.clone(),
                cut: false,
                name_left: rect.left(),
                label_rect: rect,
                count: None,
                dot: None,
            };
        };
        let name_w = measure(&item.label);
        let mark_w = if item.mark.is_some() { GAP_MARK } else { 0.0 };
        let label_left = name_cell.left() + lead;
        let visible = super::sections::visible_right_of(ctx);
        // The count's text starts here: `COUNT_EDGE_ROOM` before the visible edge while the row
        // reaches past it, and right after the name instead when there is no room for both.
        let pinned = (counts.column && rect.right() > visible + 0.5).then(|| {
            let text = count_text.as_deref().map_or(0.0, measure);
            let after_name = label_left + name_w.min(MIN_COUNT_NAME_ROOM) + NAME_GAP + mark_w + text + COUNT_EDGE_ROOM;
            if after_name > visible && (count_text.is_some() || mark_w > 0.0) {
                // The count gives way: wholly past the edge, with the name's least room before it.
                (after_name - COUNT_EDGE_ROOM - text).max(visible + 4.0 + mark_w)
            } else {
                visible - COUNT_EDGE_ROOM - text
            }
        });
        let mut cells = cells.to_vec();
        let mut label = item.label.clone();
        let mut cut = false;
        let mut drawn = name_w;
        if let Some(count_left) = pinned {
            let room = (count_left - mark_w - NAME_GAP - label_left).max(0.0);
            if name_w > room {
                label = crate::widgets::elide_head(&item.label, room, measure);
                cut = true;
            }
            drawn = measure(&label).min(room);
            // (the name's column stays as the list laid it out: its room decides the indent the
            // row draws, and the name is already cut where the count's slot begins)
            // a colour label's dot sits in its slot before the count
            if let Some(at) = gap_at {
                let width = cells[at].1.width();
                cells[at].1 = Rect::from_center_size(pos2(count_left - mark_w / 2.0, rect.center().y), vec2(width, rect.height()));
            }
            // the count's cell is as wide as its text and the room its text keeps at each side
            if let (Some(at), Some(text)) = (count_at, count_text.as_deref()) {
                let width = measure(text);
                let pad = style.control().pad_x;
                let (left, right) = (count_left - pad, count_left + width + pad);
                cells[at].1 = Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom()));
            }
        } else {
            // the list's own cut, made here so that the row knows of it
            let room = (name_cell.right() - style.tokens.space.pad.regular - label_left).max(0.0);
            if name_w > room {
                label = crate::widgets::elide_head(&item.label, room, measure);
                drawn = measure(&label).min(room);
            }
            // (without a count to stop at, a row wider than the panel runs on past its edge)
            cut = name_w > room.min(visible - label_left);
        }
        let count = count_at.and_then(|at| match pinned {
            Some(count_left) => {
                let width = count_text.as_deref().map_or(0.0, measure);
                count_text.as_ref().map(|_| Rect::from_x_y_ranges(count_left..=(count_left + width), rect.y_range()))
            }
            None => Some(cells[at].1),
        });
        let dot = item.mark.map(|_| {
            let x = pinned.map_or_else(
                || gap_at.map_or_else(|| count.map_or(rect.right() - 18.0, |count| count.left() - 6.0), |at| cells[at].1.center().x),
                |count_left| count_left - mark_w / 2.0,
            );
            Rect::from_center_size(pos2(x, rect.center().y), vec2(8.0, 8.0))
        });
        let label_rect = Rect::from_min_size(name_cell.min, vec2((lead + drawn).min(name_cell.width()), name_cell.height()));
        Pinned { cells, label, cut, name_left: label_left, label_rect, count, dot }
    }
}

/// The rows a sidebar list shows, as the framework's item source.
struct SideRows {
    rows: Vec<SideRow>,
    index: HashMap<String, usize>,
    /// The keys of every row the caller passed, when a long list builds only the rows in view.
    all_keys: Option<std::collections::HashSet<String>>,
    stamp: u64,
}

impl SideRows {
    fn new(rows: Vec<SideRow>, all_keys: Option<std::collections::HashSet<String>>) -> Self {
        let index = rows.iter().enumerate().map(|(at, row)| (row.key.clone(), at)).collect();
        let mut hasher = std::hash::DefaultHasher::new();
        rows.hash(&mut hasher);
        SideRows { rows, index, all_keys, stamp: hasher.finish() }
    }

    /// Whether the list has a row `key`, built in this frame or left out of the window.
    fn has_row(&self, key: &str) -> bool {
        self.all_keys.as_ref().map_or_else(|| self.index.contains_key(key), |all| all.contains(key))
    }
}

impl DisplayOrder<String> for SideRows {
    fn len(&self) -> usize {
        self.rows.len()
    }
    fn key(&self, at: usize) -> String {
        self.rows[at].key.clone()
    }
    fn index_of(&self, key: &String) -> Option<usize> {
        self.index.get(key).copied()
    }
    fn depth(&self, at: usize) -> usize {
        self.rows[at].depth
    }
    fn has_children(&self, at: usize) -> bool {
        self.rows[at].group
    }
    fn open(&self, at: usize) -> bool {
        self.rows[at].open
    }
    fn enabled(&self, at: usize) -> bool {
        self.rows[at].fill.is_none()
    }
    fn text(&self, at: usize) -> Option<std::borrow::Cow<'_, str>> {
        Some(std::borrow::Cow::Borrowed(&self.rows[at].label))
    }
    fn revision(&self) -> Option<u64> {
        Some(self.stamp)
    }
}

impl ItemSource<String> for SideRows {
    fn size_hint(&self, at: usize) -> SizeHint {
        match self.rows[at].fill {
            Some(height) => SizeHint::Height(height as f32),
            None if self.rows[at].register && self.rows[at].detail.is_none() => SizeHint::Height(ROW_HEIGHT),
            None => SizeHint::Auto,
        }
    }
}

/// What dragging a section's header carries through the framework's drag session.
#[derive(Clone, Copy, Debug)]
pub(super) struct SectionDrag {
    pub section: SidebarSection,
    /// The drag began on the header pinned at the top of the sidebar.
    pub pinned: bool,
}

/// What dragging an album's (or folder's) row carries: its id.
#[derive(Clone, Copy, Debug)]
pub(super) struct AlbumDrag(pub u64);

/// How a sidebar list is shown.
pub(super) struct SideSpec<'a> {
    /// Keeps the list's id apart from the others.
    pub salt: &'a str,
    /// The list's accessible name.
    pub name: &'a str,
    /// The key of the row to show as the chosen one.
    pub selected: Option<&'a str>,
    pub show_counts: bool,
    /// The rows nest: indented by depth, with triangles for the groups.
    pub tree: bool,
    /// Build every row, whatever is in view (a short list that is never windowed).
    pub build_all: bool,
    /// A press on a row puts the keyboard focus on the list. A header that is dragged or given up
    /// with Escape keeps the focus where it was, so the Escape reaches the sidebar.
    pub focus_on_press: bool,
    /// Dragging the list's row drags this section (and says it began on the pinned header or not).
    pub section_drag: Option<(SidebarSection, bool)>,
    /// Dragging a row drags the album or folder whose id ends its key.
    pub album_drag: bool,
}

impl<'a> SideSpec<'a> {
    pub(super) fn new(salt: &'a str, name: &'a str, show_counts: bool) -> Self {
        SideSpec {
            salt,
            name,
            selected: None,
            show_counts,
            tree: true,
            build_all: false,
            focus_on_press: true,
            section_drag: None,
            album_drag: false,
        }
    }

    pub(super) fn selected(mut self, key: Option<&'a str>) -> Self {
        self.selected = key;
        self
    }

    /// The row drags `section`: the drag is the framework's, so Escape and a lost press end it.
    pub(super) fn section_drag(mut self, section: SidebarSection, pinned: bool) -> Self {
        self.section_drag = Some((section, pinned));
        self
    }

    /// The rows drag albums and folders.
    pub(super) fn album_drag(mut self) -> Self {
        self.album_drag = true;
        self
    }

    /// A press on a row leaves the keyboard focus where it was.
    pub(super) fn keep_focus(mut self) -> Self {
        self.focus_on_press = false;
        self
    }

    pub(super) fn flat(mut self) -> Self {
        self.tree = false;
        self
    }
}

/// A row the list showed: where, and where its parts are.
#[derive(Clone, Debug)]
pub(super) struct SideShown {
    pub key: String,
    pub rect: Rect,
    pub count: Option<Rect>,
}

/// What a sidebar list reports.
pub(super) enum SideEvent {
    /// A click or Enter on a row.
    Activate(String),
    /// A triangle (or a key) opened or closed a group.
    Open { key: String, open: bool },
    /// The row asked for its menu, at the pointer.
    Menu { key: String, at: Pos2 },
}

#[derive(Default)]
pub(super) struct SideOut {
    pub shown: Vec<SideShown>,
    pub events: Vec<SideEvent>,
    /// The list's own response, which a menu hangs from.
    pub response: Option<egui::Response>,
    /// The focused lead row's key when this list holds keyboard focus.
    pub focused_key: Option<String>,
}

impl SideOut {
    /// The rect of the row `key`, if it was built this frame.
    pub(super) fn rect_of(&self, key: &str) -> Option<Rect> {
        self.shown.iter().find(|row| row.key == key).map(|row| row.rect)
    }
}

/// A sidebar list on the framework's collection: its rows, their triangles, the click that chooses
/// one and the request for a row's menu come from the list; the control-channel names of the rows
/// and what they hold are listed from where the list put them.
pub(super) fn side_list(ui: &mut egui::Ui, spec: SideSpec<'_>, rows: Vec<SideRow>) -> SideOut {
    draw_list(ui, spec, Cow::Owned(rows))
}

pub(super) fn cached_list(ui: &mut egui::Ui, spec: SideSpec<'_>, rows: &[SideRow]) -> SideOut {
    draw_list(ui, spec, Cow::Borrowed(rows))
}

fn draw_list(ui: &mut egui::Ui, spec: SideSpec<'_>, rows: Cow<'_, [SideRow]>) -> SideOut {
    if craft::ui::runtime::measure::active(ui.ctx()) && !ui.is_sizing_pass() {
        // A context-only measure supplies a supported non-publishing sizing UI,
        // rather than registering live collection input in the measured pass.
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).sizing_pass().invisible());
        side_list_in(&mut child, spec, rows)
    } else {
        side_list_in(ui, spec, rows)
    }
}

/// The rows to build for a list of `total` that starts at screen `top` with rows `height` tall: the
/// ones in view and a row below, plus `reveal`'s neighbourhood.
fn window(ui: &egui::Ui, total: usize, top: f32, height: f32, reveal: Option<usize>) -> std::ops::Range<usize> {
    let view = ui.clip_rect();
    let first = ((view.top() - top) / height).floor().max(0.0) as usize;
    let last = ((view.bottom() - top) / height).ceil().max(0.0) as usize;
    let mut from = first.min(total);
    let mut to = (last + WINDOW_MARGIN).min(total);
    if let Some(at) = reveal.filter(|at| *at < total) {
        from = from.min(at.saturating_sub(2));
        to = to.max((at + 3).min(total));
    }
    from..to.max(from)
}

/// How tall a list's rows are: the last one it showed, or [`ROW_HEIGHT`] before the first. `salt`
/// tells one list's rows from another's.
pub(super) fn row_height(ui: &egui::Ui, salt: &str) -> f32 {
    ui.data(|d| d.get_temp::<f32>(egui::Id::unique(("side-row-height", salt.to_owned())))).unwrap_or(ROW_HEIGHT).max(1.0)
}

/// Remember how tall the row a list showed first is, for [`row_height`] and for the room a windowed
/// list stands in for the rows it left out.
pub(super) fn note_row_height(ui: &egui::Ui, salt: &str, height: f32) {
    ui.data_mut(|d| d.insert_temp(egui::Id::unique(("side-row-height", salt.to_owned())), height));
}

/// The rows of a list of `total` to build this pass, and the room the rest stand in as plain space
/// above and below them: all of them for a list of [`WINDOW_FROM`] rows or fewer, the ones in view (a
/// row below, and `reveal`'s neighbourhood) for a longer one.
///
/// The rows left out are space above and below the list, not rows of it: a list that measured their
/// whole height would pass the framework's size guard (32,768 points) with a few thousand keywords
/// (issue #1011) or a By Date tree of expanded months, and stop showing — its disclosure triangles
/// with it. The room they take is kept, so the panel still scrolls to them and they are built once
/// they are in view.
pub(super) fn rows_in_view(ui: &egui::Ui, total: usize, height: f32, reveal: Option<usize>) -> (std::ops::Range<usize>, f32, f32) {
    if total <= WINDOW_FROM {
        return (0..total, 0.0, 0.0);
    }
    let built = window(ui, total, ui.cursor().top(), height, reveal);
    (built.clone(), built.start as f32 * height, (total - built.end) as f32 * height)
}

/// The rows a list builds: all of them, or (for a long list) the ones in view with a filler as tall
/// as the rest standing in for the others. The rows left out keep their `source:` names for the
/// control channel, at where they would be.
fn built_rows(ui: &egui::Ui, rows: &[SideRow], salt: &str, want: Option<&String>) -> (Vec<SideRow>, f32, f32) {
    let total = rows.len();
    let height = row_height(ui, salt);
    let top = ui.cursor().top();
    let reveal = want.and_then(|want| rows.iter().position(|row| row.id.to_lowercase() == *want));
    let (built, above, below) = rows_in_view(ui, total, height, reveal);
    let (built, above, below) = if built.is_empty() && total > 0 {
        // Keep the same styled collection and its focus ID when every real row is clipped.
        let lead = ui.data(|d| d.get_temp::<String>(egui::Id::unique(("left-list-lead", salt))));
        let at = lead.and_then(|key| rows.iter().position(|row| row.key == key)).unwrap_or_else(|| built.start.min(total - 1));
        (at..at + 1, at as f32 * height, (total - at - 1) as f32 * height)
    } else {
        (built, above, below)
    };
    let shown: Vec<SideRow> = rows[built.clone()].to_vec();
    let (left, width) = (ui.cursor().left(), ui.available_width());
    for (at, row) in rows.iter().enumerate().filter(|(at, row)| !built.contains(at) && row.register) {
        register(ui, format!("source:{}", row.id), Rect::from_min_size(pos2(left, top + at as f32 * height), vec2(width, height)));
    }
    (shown, above, below)
}

/// The list row of `item`: its icon, label, count and the rest, in the columns `pinned` places
/// (the name already cut where the pin keeps the count).
fn list_row(item: &SideRow, pinned: &Pinned, tree: bool, show_counts: bool) -> ListRow<'static> {
    let mut row = ListRow::new(pinned.label.clone()).cells(&pinned.cells);
    if let Some(icon) = item.icon {
        row = row.icon(IconSpec::svg(IconId::new(icon)));
    }
    if tree {
        row = row.depth(item.depth);
    }
    if item.strong {
        row = row.strong(true).role(item.label_role());
    }
    if let Some(detail) = &item.detail {
        row = row.detail(detail.clone());
    }
    let name = item.spoken.clone().unwrap_or_else(|| item.label.clone());
    row = match item.count {
        Some(n) => row.accessible_name(crate::i18n::tr_format!("{label}, {n} photos", label = name, n = n)),
        None => row.accessible_name(name),
    };
    if item.group {
        row = row.group(item.open);
    }
    if let Some(note) = &item.note {
        row = row.cell(COUNT, note.clone());
    } else if show_counts && let Some(n) = item.count {
        // counts read quieter than the names
        row = row.cell(COUNT, n.to_string()).cell_muted(COUNT);
    }
    row
}

/// The list, on the framework's tree rows, indenting a level by this frame's step (`TreeIndent`); a
/// flat list has no levels and no scope of its own.
fn side_list_in(ui: &mut egui::Ui, spec: SideSpec<'_>, rows: Cow<'_, [SideRow]>) -> SideOut {
    if spec.tree {
        let step = indent_step(ui.ctx());
        with_env(
            ui,
            |env| {
                env.values.set(TreeIndent::new(step));
            },
            move |ui| side_list_rows(ui, spec, rows),
        )
    } else {
        side_list_rows(ui, spec, rows)
    }
}

fn side_list_rows(ui: &mut egui::Ui, spec: SideSpec<'_>, rows: Cow<'_, [SideRow]>) -> SideOut {
    if rows.is_empty() {
        return SideOut::default();
    }
    let SideSpec { salt, build_all, tree, .. } = spec;
    let want = scroll_target(ui);
    let windowed = !build_all && rows.len() > WINDOW_FROM;
    let all_keys = windowed.then(|| rows.iter().map(|row| row.key.clone()).collect());
    let (mut rows, above, below) = if windowed { built_rows(ui, &rows, salt, want.as_ref()) } else { (rows.into_owned(), 0.0, 0.0) };
    // Distinguish the selected source without a new paint or hit owner. Change its text
    // role before constructing SideRows so both the count pin and the real row agree.
    if let Some(selected) = spec.selected
        && let Some(row) = rows.iter_mut().find(|row| row.register && row.key == selected)
    {
        row.strong = true;
    }
    if tree && let Some(deepest) = rows.iter().map(SideRow::steps).max() {
        note_steps(ui, deepest);
    }
    let source = SideRows::new(rows, all_keys);
    // Keep virtual rows outside the framework container. Including their spacers in its
    // measured height can pass the size guard even though the visible rows themselves fit.
    if above > 0.0 {
        ui.add_space(above);
    }
    let draw = |ui: &mut egui::Ui| show_side_list(ui, &spec, &source);
    // Headers and the title do not register source rows and keep their original List style.
    let out = if source.rows.iter().any(|row| row.register) {
        let origin = ui.cursor().min;
        let width = ui.available_width();
        let rows_high = source.rows.len() as f32 * ROW_HEIGHT;
        let out = library_rows(ui, salt, vec2(width, rows_high), draw).unwrap_or_default();
        if !measuring(ui)
            && let Some(at) = want.and_then(|want| source.rows.iter().position(|row| row.id.to_lowercase() == want))
        {
            // Source rows have real fixed slots even when the SDK culls their paint. Use the actual slot
            // if it was published, otherwise the same allocation that places it when scrolled into view.
            let row = out
                .rect_of(&source.rows[at].key)
                .unwrap_or_else(|| Rect::from_min_size(origin + vec2(0.0, at as f32 * ROW_HEIGHT), vec2(width, ROW_HEIGHT)));
            ui.data_mut(|d| d.insert_temp(egui::Id::unique(REVEAL_RECT), Some(row)));
        }
        out
    } else {
        draw(ui)
    };
    if below > 0.0 {
        ui.add_space(below);
    }
    out
}

/// Install the Library density and row palette without creating another input or AX owner.
/// Keep virtual-list spacers outside this container. SDK layers opened from the rows, such as
/// their tooltips and drag ghosts, deliberately keep the row’s scoped style.
pub(super) fn library_rows<R>(ui: &mut egui::Ui, salt: &str, size: egui::Vec2, mut draw: impl FnMut(&mut egui::Ui) -> R) -> Option<R> {
    let scope = library_row_scope(ui.ctx());
    let mut out = None;
    // Closing a scope to its measured child can clip the live list when scrolling exposes rows
    // beyond its last measurement. Reserve the actual built slots while the outer area scrolls.
    let rect = Rect::from_min_size(ui.cursor().min, size);
    Stack::new().id_salt(("sidebar-row-theme", salt)).pad(Pad::None).theme(scope).show_at_taking_room(ui, rect, |ui, _| {
        let shown = draw(ui);
        if !measuring(ui) {
            out = Some(shown);
        }
    });
    out
}

fn show_side_list(ui: &mut egui::Ui, spec: &SideSpec<'_>, source: &SideRows) -> SideOut {
    let SideSpec { salt, name, selected, show_counts, tree, focus_on_press, section_drag, album_drag, .. } = *spec;
    let has_notes = source.rows.iter().any(|row| row.note.is_some());
    let has_marks = source.rows.iter().any(|row| row.mark.is_some());
    let ctx = ui.ctx().clone();
    let env = Env::of(ui);
    let style = StyleCx::of_env(&ctx, &env);
    const DISCLOSURE: PartKey = PartKey::new("disclosure");
    let mut columns = vec![ColumnSpec::new(NAME, "", ColumnWidth::fill(1.0))];
    // (the pin moves both cells row by row: the column's own rect only decides what a row that
    // fits the panel shows, and right-aligned counts keep one end where the pin holds them)
    let counts = Counts { shown: show_counts, column: show_counts || has_notes, tree };
    let gap = if has_marks { GAP_MARK } else { GAP_PLAIN };
    let width = if counts.column {
        let width = count_width(
            &style,
            source.rows.iter().filter_map(|item| counts.text(item).map(|text| (text, (!item.register).then(|| item.label_role())))),
        );
        columns.push(ColumnSpec::new(GAP, "", ColumnWidth::Fixed(gap)));
        columns.push(ColumnSpec::new(COUNT, "", ColumnWidth::Fixed(width)).align(ColumnAlign::End));
        width + gap
    } else {
        0.0
    };
    if source.rows.iter().any(|row| row.register) {
        note_count_room(ui, width);
    }
    // The collection's lead is transient navigation, not the sidebar's choice: only its real
    // Activate event runs the row's command.
    let mut chosen = selected.map(|key| Selection::single(key.to_owned())).unwrap_or_default();
    let mut list = List::<String>::new(name.to_owned())
        .id_salt(("left-list", salt))
        .header(false)
        .natural_height(true)
        .select(SelectMode::Single)
        .activate(ActivateOn::Click)
        .selection(Bind::bound(&mut chosen))
        .columns(columns)
        .focus_on_press(focus_on_press)
        .enabled(ui.is_enabled());
    if tree {
        list = list.tree(true).tree_leaves(TreeLeaves::Aligned);
    }
    if let Some((section, pinned)) = section_drag {
        list = list.drag_payload(move |_drag: &ListDrag<String>| Some(SectionDrag { section, pinned }));
    }
    if album_drag {
        list = list.drag_payload(|drag: &ListDrag<String>| drag.grabbed.rsplit(':').next().and_then(|id| id.parse::<u64>().ok()).map(AlbumDrag));
    }
    let mut drawn_lead: Option<String> = None;
    let out = list.show_items(ui, source, &mut |key, icx| {
        if icx.row.lead {
            drawn_lead = Some(key.clone());
        }
        let item = &source.rows[source.index[key]];
        if item.fill.is_some() {
            return ListRow::spacer();
        }
        let pinned = Pinned::of(&style, icx.rect, icx.cells(), item, counts);
        if item.group {
            // Public ItemCx/CollectionResponse opener API returns the real
            // declared disclosure-part response; no invented hit geometry.
            icx.part_opener(DISCLOSURE);
        }
        if let Some(tip) = item.tip.clone() {
            // (a name cut short is not said here: `full_name` shows it in its place)
            icx.tip(move |ui| {
                ui.label(tip);
            });
        }
        list_row(item, &pinned, tree, show_counts)
    });
    let live = !measuring(ui) && ui.is_enabled() && ui.is_visible() && out.response.enabled();
    if !live {
        return SideOut::default();
    }
    if let Some(first) = out.shown.iter().find(|row| source.rows[source.index[&row.key]].fill.is_none()) {
        note_row_height(ui, salt, first.rect.height());
    }
    let shown = list_shown(ui, &out, source, selected, counts, &style);
    let mut events = list_events(&out, source);
    // the menu opens from a row's triangle too (the list reports a request for the row itself only)
    let secondary = ui.input(|i| if i.pointer.button_clicked(egui::PointerButton::Secondary) { i.pointer.interact_pos() } else { None });
    if let Some(at) = secondary {
        for row in out.shown.iter().filter(|row| row.openers.iter().any(|(_, response)| response.rect.contains(at))) {
            if !events.iter().any(|event| matches!(event, SideEvent::Menu { key, .. } if *key == row.key)) {
                events.push(SideEvent::Menu { key: row.key.clone(), at });
            }
        }
    }
    let lead_id = egui::Id::unique(("left-list-lead", salt));
    let moved_lead = out.events.iter().rev().find_map(|event| match event {
        CollectionEvent::LeadMoved { key, .. } => Some(key.clone()),
        _ => None,
    });
    let retained = ui.data(|d| d.get_temp::<String>(lead_id)).filter(|key| source.has_row(key) && !source.index.contains_key(key));
    // The collection can report a new default lead as its window moves. Keep
    // the last focused row unless the user actually navigated or clicked.
    let current_lead = retained
        .filter(|_| {
            !ui.input(|input| input.pointer.any_pressed())
                && !craft::ui::runtime::keys::pass_events(ui.ctx()).iter().any(|(_, event)| {
                    matches!(event, egui::Event::Key { key: egui::Key::ArrowUp | egui::Key::ArrowDown | egui::Key::PageUp | egui::Key::PageDown | egui::Key::Home | egui::Key::End, pressed: true, modifiers, .. }
                        if !modifiers.command && !modifiers.ctrl && !modifiers.alt)
                })
        })
        .or(moved_lead)
        .or(drawn_lead);
    if let Some(key) = &current_lead {
        ui.data_mut(|d| d.insert_temp(lead_id, key.clone()));
    }
    // a double click on a row (not its triangle) goes to its photos: the
    // list gives up the focus the press gave it, as after a click on a
    // photo, so the arrows move between the photos, not through the list
    let double = ui.input(|i| {
        let pointer = &i.pointer;
        let twice = pointer.button_double_clicked(egui::PointerButton::Primary);
        if twice { pointer.interact_pos() } else { None }
    });
    let on_row = |at: Pos2| {
        out.shown.iter().any(|row| {
            let item = &source.rows[source.index[&row.key]];
            let mut openers = row.openers.iter();
            let on_triangle = openers.any(|(_, r)| r.rect.contains(at));
            row.rect.contains(at) && item.fill.is_none() && !on_triangle
        })
    };
    if focus_on_press && out.response.contains_pointer() && double.is_some_and(on_row) {
        let focused = craft::ui::runtime::focus::focused_rec(ui.ctx());
        if let Some(rec) = focused {
            ui.memory_mut(|memory| memory.surrender_focus(rec.stop.root));
        }
    }
    let focused_key = out
        .response
        .has_focus()
        .then(|| {
            current_lead
                .or_else(|| ui.data(|d| d.get_temp::<String>(lead_id)).filter(|k| source.has_row(k)))
                .or_else(|| chosen.lead.clone())
                .or_else(|| selected.map(str::to_owned))
        })
        .flatten();
    if focused_key.is_none() && out.response.has_focus() && salt != "map-albums" {
        // Focus is in the sidebar but on no row yet (a section header, or a list just entered by Tab):
        // a branch shortcut must refuse rather than fall back to the selected folder. A list that
        // does name a row replaces this with that row.
        let section = match salt {
            "albums" => Some(SidebarSection::Albums),
            "local" => Some(SidebarSection::Local),
            "folders" => Some(SidebarSection::Folders),
            "keywords" => Some(SidebarSection::Keywords),
            _ => None,
        };
        super::set_focused_folder(ui.ctx(), section.map_or(super::FocusedFolder::Leaf, super::FocusedFolder::SectionLeaf));
    }
    full_name(ui, &out, source, selected, keys_at(ui.ctx(), out.response.has_focus(), focused_key.as_deref()), counts, &style);
    SideOut { shown, events, response: Some(out.response.clone()), focused_key }
}

/// Where the keyboard is, seen from one of the sidebar's lists.
#[derive(Clone, Copy)]
enum KeysAt<'a> {
    /// On this row of the list.
    Row(&'a str),
    /// In another of the lists.
    OtherList,
    /// In none of them.
    Elsewhere,
}

/// [`KeysAt`] for a list that has the focus or not (`focused`), with its `row` the arrow keys are on.
fn keys_at<'a>(ctx: &egui::Context, focused: bool, row: Option<&'a str>) -> KeysAt<'a> {
    // the focus, as the last list that had it on a row found it
    let id = egui::Id::unique("left-list-with-keys");
    let focus = ctx.memory(|m| m.focused());
    if let Some(row) = row {
        ctx.data_mut(|d| d.insert_temp(id, focus));
        return KeysAt::Row(row);
    }
    let in_a_list = focus.is_some() && ctx.data(|d| d.get_temp::<Option<egui::Id>>(id)) == Some(focus);
    if in_a_list && !focused { KeysAt::OtherList } else { KeysAt::Elsewhere }
}

/// The whole name of a row that shows it cut short, where the short one is: on the row the pointer
/// is over, or the one the arrow keys are on. It runs past the panel's edge over what is beside it,
/// in the row's own colours, and only paints: the clicks and drags are the row's.
fn full_name<E>(
    ui: &mut egui::Ui,
    out: &CollectionResponse<String, E>,
    source: &SideRows,
    selected: Option<&str>,
    keys: KeysAt<'_>,
    counts: Counts,
    style: &StyleCx<'_>,
) {
    let ctx = ui.ctx().clone();
    if crate::widgets::carrying(&ctx) || ctx.input(|i| i.pointer.is_decidedly_dragging()) {
        return;
    }
    let by_key = moved_by_key(&ctx);
    let keyed = match keys {
        KeysAt::Row(key) if by_key => Some(key),
        // (that list shows the name its arrow keys are on: not a second one here)
        KeysAt::OtherList if by_key => return,
        _ => None,
    };
    let pressed_at = ctx.input(|i| i.pointer.any_down().then(|| i.pointer.interact_pos()).flatten()).filter(|_| out.response.contains_pointer());
    let row = out.shown.iter().find(|row| match keyed {
        Some(key) => row.key == key,
        // (a press takes the hover from the row: its name stays until the button is up)
        None => row.hovered || pressed_at.is_some_and(|at| row.rect.contains(at)),
    });
    let Some(row) = row else { return };
    let item = &source.rows[source.index[&row.key]];
    if item.fill.is_some() || !item.register {
        return;
    }
    let pinned = Pinned::of(style, row.rect, &row.cells, item, counts);
    if !pinned.cut {
        return;
    }
    let t = Tokens::get(&ctx);
    // what the panel shows of the list: its rows scroll under the panel's top and a pinned header
    let mut view = ui.clip_rect();
    if let Some(header) = ctx.data(|d| d.get_temp::<Option<Rect>>(egui::Id::unique("left-pinned-rect"))).flatten()
        && header.x_range().contains(row.rect.center().x)
    {
        view.min.y = view.min.y.max(header.bottom());
    }
    let band = row.rect.intersect(view);
    if !band.is_positive() {
        return;
    }
    let colors = &style.tokens.color;
    let (fill, ink) = if selected == Some(row.key.as_str()) {
        (colors.state.selected_hover, colors.text.on_selected)
    } else {
        (colors.state.hover, colors.text.normal)
    };
    let pad = style.control().pad_x;
    let left = pinned.name_left.max(band.left() + pad);
    let screen = ctx.content_rect();
    let mut job = egui::text::LayoutJob::simple_singleline(item.label.clone(), Tokens::role(ui, item.label_role()), style.color(ink).egui());
    // (a name longer than the window is wide)
    job.wrap = egui::text::TextWrapping::truncate_at_width((screen.right() - left - pad).max(0.0));
    let galley = ui.painter().layout_job(job);
    // (at least to the panel's edge, so that no half of the count is left beside it)
    let right = (left + galley.size().x + pad).max(super::sections::visible_right_of(&ctx).min(row.rect.right()));
    let room = Rect::from_x_y_ranges(left..=right, band.y_range());
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::unique("left-full-name"))).with_clip_rect(room);
    painter.rect_filled(room, 0.0, t.chrome);
    painter.rect_filled(room, 0.0, style.color(fill).egui());
    painter.galley(pos2(left, row.rect.center().y - galley.size().y / 2.0), galley, t.text);
    register(ui, format!("fullName:{}", item.id), room);
}

/// Whether the keyboard was used after the pointer: a list then shows where its arrow keys are, and
/// not what the resting pointer happens to be over.
fn moved_by_key(ctx: &egui::Context) -> bool {
    let id = egui::Id::unique("left-moved-by-key");
    // (the framework takes the keys it handles out of egui's own input)
    let key = craft::ui::runtime::keys::pass_events(ctx).iter().any(|(_, event)| matches!(event, egui::Event::Key { pressed: true, .. }));
    let pointer = ctx.input(|i| i.pointer.is_moving() || i.pointer.any_pressed());
    if key || pointer {
        ctx.data_mut(|d| d.insert_temp(id, key));
    }
    ctx.data(|d| d.get_temp(id)).unwrap_or(false)
}

/// The rows the list showed, listed under the names the control channel knows them by (and the
/// colour label's dot painted); a row the sidebar was asked to scroll to is scrolled to.
fn list_shown<E>(
    ui: &mut egui::Ui,
    out: &CollectionResponse<String, E>,
    source: &SideRows,
    selected: Option<&str>,
    counts: Counts,
    style: &StyleCx<'_>,
) -> Vec<SideShown> {
    let mut shown = Vec::new();
    for row in &out.shown {
        let item = &source.rows[source.index[&row.key]];
        if item.fill.is_some() {
            continue;
        }
        // the row's cells as the item closure placed them: the same pin, from the same numbers
        let pinned = Pinned::of(style, row.rect, &row.cells, item, counts);
        if item.register {
            register_row(ui, item, row.rect, &pinned, selected == Some(item.key.as_str()));
        }
        if let Some(toggle) = &item.toggle {
            for (_, response) in &row.openers {
                crate::widgets::register_response(toggle.clone(), response.rect, response);
            }
        }
        shown.push(SideShown { key: row.key.clone(), rect: row.rect, count: pinned.count });
    }
    shown
}

/// Lists a row under `source:<id>`, `highlight:<id>` (the chosen one), `label:<id>` and
/// `count:<id>`, and paints its colour label's dot.
fn register_row(ui: &egui::Ui, item: &SideRow, rect: Rect, pinned: &Pinned, chosen: bool) {
    let id = &item.id;
    // what is visible of the row: a press on the centre of a row that reaches past the panel's edge
    // (the sidebar scrolls sideways) must land on the panel
    let mut clip = ui.clip_rect();
    clip.max.x = clip.max.x.min(super::sections::visible_right(ui));
    let visible = rect.intersect(clip);
    let visible = if visible.is_positive() { visible } else { rect };
    register(ui, format!("source:{id}"), visible);
    if chosen {
        register(ui, format!("highlight:{id}"), visible);
    }
    // the name as far as it is drawn, and the count where the pin keeps it
    register(ui, format!("label:{id}"), pinned.label_rect);
    if item.count.is_some()
        && let Some(count) = pinned.count
    {
        register(ui, format!("count:{id}"), count);
    }
    if let (Some(color), Some(dot)) = (item.mark, pinned.dot) {
        ui.painter().circle_filled(dot.center(), 4.0, color);
        register(ui, format!("labelMark:{id}"), dot);
    }
}

/// What the list reported that the sidebar acts on: a click, a triangle, a request for a menu.
fn list_events<E>(out: &CollectionResponse<String, E>, source: &SideRows) -> Vec<SideEvent> {
    let known = |key: &String| source.index.get(key).is_some_and(|at| source.rows[*at].fill.is_none());
    let mut events = Vec::new();
    for event in &out.events {
        match event {
            CollectionEvent::Open(change) if known(&change.key) && source.rows[source.index[&change.key]].group => {
                events.push(SideEvent::Open { key: change.key.clone(), open: change.open });
            }
            CollectionEvent::Activate(key) if known(key) => events.push(SideEvent::Activate(key.clone())),
            CollectionEvent::ContextMenu(request) if known(&request.key) => {
                events.push(SideEvent::Menu { key: request.key.clone(), at: request.at });
            }
            _ => {}
        }
    }
    events
}

// ------------------------------------------------------------------------------ menus

/// Where a row's menu hangs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MenuAt {
    Point(Pos2),
    Rect(Rect),
}

/// The menu a sidebar row asked for: remembered from the request until the menu closes, and shown
/// each frame meanwhile with `body` (given the row's key). `slot` tells this list's menu from the
/// other lists'; `response` is the list's.
pub(super) fn host_menu(
    ui: &mut egui::Ui,
    slot: &str,
    name: &str,
    response: Option<&egui::Response>,
    request: Option<(String, MenuAt)>,
    mut body: impl FnMut(&mut egui::Ui, &str),
) {
    if measuring(ui) {
        return;
    }
    let stored = egui::Id::unique(("left-menu-target", slot.to_owned()));
    // (a menu is not opened while photos are being carried over it)
    if let Some(request) = request.filter(|_| ui.is_enabled() && !crate::widgets::carrying(ui.ctx())) {
        ui.data_mut(|d| d.insert_temp(stored, request));
    }
    let Some((key, at)) = ui.data(|d| d.get_temp::<(String, MenuAt)>(stored)) else { return };
    let Some(response) = response else {
        ui.data_mut(|d| d.remove::<(String, MenuAt)>(stored));
        return;
    };
    let anchor = match at {
        MenuAt::Point(point) => Anchor::Point(point),
        MenuAt::Rect(rect) => Anchor::Rect(rect),
    };
    let mut open = true;
    let shown = Menu::context(name.to_owned(), response)
        .id_salt(("left-menu", slot))
        .anchor(anchor)
        .open(Bind::bound(&mut open))
        .show(ui, |ui, _| body(ui, &key));
    if shown.output.closed.is_some() || !open {
        ui.data_mut(|d| d.remove::<(String, MenuAt)>(stored));
    }
}

/// A row of a menu: build it with [`entry`] and the setters, then [`Entry::show`] it. It says
/// whether it was run, which is never while the menu is only being measured.
pub(super) struct Entry<'a> {
    salt: &'a str,
    label: &'a str,
    enabled: bool,
    widget: Option<String>,
    tip: Option<&'a str>,
    disabled_tip: Option<&'a str>,
    checked: Option<bool>,
}

pub(super) fn entry<'a>(salt: &'a str, label: &'a str) -> Entry<'a> {
    Entry { salt, label, enabled: true, widget: None, tip: None, disabled_tip: None, checked: None }
}

impl<'a> Entry<'a> {
    pub(super) fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }

    /// The row is widget `name` for the control channel.
    pub(super) fn widget(mut self, name: impl Into<String>) -> Self {
        self.widget = Some(name.into());
        self
    }

    pub(super) fn tip(mut self, tip: &'a str) -> Self {
        self.tip = Some(tip);
        self
    }

    /// Why the row can't run: its tooltip while it is disabled.
    pub(super) fn disabled_tip(mut self, reason: &'a str) -> Self {
        self.disabled_tip = Some(reason);
        self
    }

    /// The row carries a check mark while `on`.
    pub(super) fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }

    pub(super) fn show(self, ui: &mut egui::Ui) -> bool {
        let live = !measuring(ui);
        let mut item = MenuItem::new(self.label.to_owned()).id_salt(("left-menu-item", self.salt, self.label)).enabled(self.enabled);
        if let Some(on) = self.checked {
            item = item.check(on);
        }
        if let Some(reason) = self.disabled_tip.filter(|_| !self.enabled) {
            let spec = TooltipSpec::new(self.tip.unwrap_or(reason).to_owned()).disabled_text(reason.to_owned());
            item = item.description(reason.to_owned()).tooltip(spec);
        } else if let Some(tip) = self.tip {
            item = item.tooltip(tip.to_owned());
        }
        let shown = item.show(ui);
        if live && let Some(widget) = self.widget {
            crate::widgets::register_response(widget, shown.response.rect, &shown.response);
        }
        live && self.enabled && shown.ran
    }
}

/// A rule between groups of a menu's rows.
pub(super) fn rule(ui: &mut egui::Ui) {
    Divider::horizontal().show(ui);
}

/// A row that opens a submenu with the rows `body` shows (`enabled`: it has some to run); `widget`
/// names it for the control channel.
pub(super) fn submenu(
    ui: &mut egui::Ui,
    label: &str,
    widget: Option<&str>,
    enabled: bool,
    body: impl FnMut(&mut egui::Ui, &mut craft::ui::contract::BodyCx<'_>),
) {
    let head = Menu::submenu_row_enabled(ui, label.to_owned(), enabled, body);
    if !measuring(ui)
        && let Some(widget) = widget
    {
        crate::widgets::register_response(widget.to_owned(), head.response.rect, &head.response);
    }
}
