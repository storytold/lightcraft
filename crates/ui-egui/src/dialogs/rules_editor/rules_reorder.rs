//! Reordering in the smart-album rule editor ([`super::rules_editor`]): every rule and every group
//! has a grip at the start of its row. Dragging the grip moves the row, with a line showing where it
//! would land; Esc gives the drag up. With the keyboard, Tab reaches the grip and ↑ ↓ move the row
//! one place (out of its group at the group's ends), → moves it into the group next to it and ←
//! out of its group. Where a row sits is a path of positions from the top list (`[1, 0]`: the first
//! rule of the second rule's group); a drop is a path too: the group's path and the position among
//! its rules, counted before the row leaves its old place.
//!
//! The moves themselves are [`super::rules_move`]'s; this module draws and reads the editor's side of
//! them.

use craft::behavior::{Metrics, MoveMods, NavMove, PressPhase, Sense as GripSense};
use craft::theme::TypeRole;
use craft::ui::contract::{Common, Component, Cx, Focus as _, Input, NoValue, Outcome, Pointer as _, Props as _, Role, Show as _};
use craft::ui::runtime::focus::{self, ActivateKeys, FocusRequest, FocusTarget, KeepKeys, KeyUse};
use craft::ui::style::{ComponentStyle, StyleCx};
use egui::{Color32, CursorIcon, Id, Key, Rect, Response, RichText, Stroke, StrokeKind, Ui, pos2, vec2};
use lightcraft_catalog::rules::{Kind, album_rule_id, bool_label, bool_value, choice_label, field_kind, field_label, ops_for};
use lightcraft_catalog::{Match, Rule, RuleSet};
use serde_json::Value;

use crate::album_picker::AlbumEntry;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::register;

use super::rules_move::{Dir, Refusal, Verdict, judge, key_dest, move_node};

/// How wide a grip is; its height is a row's.
const GRIP_W: f32 = 16.0;
/// A group frame's top and bottom strip (its padding and a little more): a pointer there is beside
/// the group, between its siblings, not inside it.
const EDGE: f32 = 8.0;
/// How far past the list's visible part a drag still counts as over it.
const REACH: f32 = 24.0;

// ------------------------------------------------------------------ where a drag would drop

/// Where one row of the editor was drawn this frame.
#[derive(Clone, Debug)]
pub struct RowRec {
    pub path: Vec<usize>,
    pub rect: Rect,
    pub group: bool,
}

/// The rows of the list at `list`, in order.
fn children<'a>(rows: &'a [RowRec], list: &[usize]) -> Vec<&'a RowRec> {
    let mut kids: Vec<&RowRec> = rows.iter().filter(|r| r.path.len() == list.len() + 1 && r.path.starts_with(list)).collect();
    kids.sort_by_key(|r| r.path.last().copied().unwrap_or(0));
    kids
}

/// The place a row dragged to height `y` would drop: in the innermost group the pointer is inside
/// of (not on its top or bottom strip: those are beside it), before the first row whose middle is
/// below the pointer, else after the last.
pub fn slot_at(rows: &[RowRec], y: f32) -> Vec<usize> {
    let mut list: Vec<usize> = Vec::new();
    loop {
        let kids = children(rows, &list);
        if let Some(group) = kids.iter().find(|r| r.group && y > r.rect.top() + EDGE && y < r.rect.bottom() - EDGE) {
            list = group.path.clone();
            continue;
        }
        let at = kids.iter().find(|r| y < r.rect.center().y).and_then(|r| r.path.last().copied()).unwrap_or(kids.len());
        list.push(at);
        return list;
    }
}

/// The line showing a drop at `dest`: where it starts and ends along x, and its height.
fn gap_line(rows: &[RowRec], dest: &[usize]) -> Option<(f32, f32, f32)> {
    let (&at, list) = dest.split_last()?;
    let kids = children(rows, list);
    let first = kids.first()?;
    let before = kids.iter().rev().find(|r| r.path.last().is_some_and(|&i| i < at));
    let after = kids.iter().find(|r| r.path.last().is_some_and(|&i| i >= at));
    let y = match (before, after) {
        (Some(b), Some(a)) => (b.rect.bottom() + a.rect.top()) / 2.0,
        (None, Some(a)) => a.rect.top() - 2.0,
        (Some(b), None) => b.rect.bottom() + 2.0,
        (None, None) => return None,
    };
    Some((first.rect.left(), first.rect.right(), y))
}

// ------------------------------------------------------------------ the editor's side

#[derive(Clone, Default)]
struct Drag {
    from: Vec<usize>,
    /// What the dragged row says in the pill that follows the pointer.
    label: String,
    /// The rules when the drag was first seen: a drag whose rules were replaced (another dialog with other
    /// rules; one with the same rules is told by [`bind`]) or edited meanwhile (typing in a field that kept
    /// focus) is given up, its path would point into other rules; the edit stays.
    base: Option<RuleSet>,
    /// No more rounding is to be expected (no other widget had the focus when the drag started, or
    /// the one frame after the start has passed): the rules must be the ones the drag started with.
    /// Until then `base` may take a field's rounded number.
    settled: bool,
}

/// Whether `a` and `b` are the same rules but for the numbers in their values (what a number field
/// rewrites when it gives its focus up): the same groups and match modes, the same fields and
/// operators, every other value equal.
fn same_but_numbers(a: &RuleSet, b: &RuleSet) -> bool {
    a.mode == b.mode
        && a.rules.len() == b.rules.len()
        && a.rules.iter().zip(&b.rules).all(|pair| match pair {
            (Rule::Group { group: x }, Rule::Group { group: y }) => same_but_numbers(x, y),
            (Rule::Field { field: f, op: o, value: v }, Rule::Field { field: g, op: p, value: w }) => {
                f == g && o == p && (matches!((last_unit(v), last_unit(w)), (Some(x), Some(y)) if x == y) || alike(v, w))
            }
            _ => false,
        })
}

/// The unit of an "in the last" value as its field reads it (`{"n": 7, "unit": "Weeks"}`, or a plain
/// number of days): the field writes `{"n", "unit"}` back in lower case whatever shape it was stored in.
fn last_unit(v: &Value) -> Option<String> {
    match v {
        Value::Object(o) if o.get("n").is_some_and(|n| n.is_number() || n.is_string()) => {
            Some(o.get("unit").and_then(Value::as_str).unwrap_or("days").to_lowercase())
        }
        Value::Number(_) => Some("days".to_string()),
        _ => None,
    }
}

/// Whether two values are equal but for numbers: a number (or a text that reads as one) stands for
/// any number, in a pair (Between) or an object (`{"n": 20, "unit": "days"}`) too.
fn alike(a: &Value, b: &Value) -> bool {
    let number = |v: &Value| v.is_number() || v.as_str().is_some_and(|s| s.trim().parse::<f64>().is_ok());
    match (a, b) {
        _ if number(a) && number(b) => true,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| alike(x, y)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, x)| y.get(k).is_some_and(|y| alike(x, y))),
        _ => a == b,
    }
}

/// What the rows record while they are drawn, for the end of the frame to act on (kept in the
/// context: the rows are drawn by nested calls).
#[derive(Clone, Default)]
struct State {
    rows: Vec<RowRec>,
    drag: Option<Drag>,
    /// An arrow key pressed on the grip of this row.
    key_move: Option<(Vec<usize>, Dir)>,
    /// The smart album dialog ([`crate::state::Dialog::SmartRules`]'s `instance`) the state above belongs to.
    instance: Option<u64>,
}

fn with_state<R>(ctx: &egui::Context, f: impl FnOnce(&mut State) -> R) -> R {
    ctx.data_mut(|d| f(d.get_temp_mut_or_default::<State>(Id::unique("lc-rule-reorder"))))
}

/// The salt of the row at `path` under the editor whose top list has salt `root` (what `edit` makes
/// for each row).
fn row_salt(root: &str, path: &[usize]) -> String {
    path.iter().fold(root.to_string(), |salt, i| format!("{salt}-{i}"))
}

pub(crate) fn grip_id(salt: &str) -> Id {
    Id::unique(("ruleGrip", salt))
}

/// A move's one-shot focus request, kept on the app so it survives an SDK sizing pass or replay.
#[derive(Default)]
pub(crate) struct Refocus {
    instance: Option<u64>,
    grip: Option<Id>,
}

impl Refocus {
    pub(crate) fn bind(&mut self, instance: u64) {
        if self.instance != Some(instance) {
            self.instance = Some(instance);
            self.grip = None;
        }
    }
}

fn real(ui: &Ui) -> bool {
    !ui.is_sizing_pass() && !craft::ui::runtime::measure::active(ui.ctx()) && ui.is_enabled() && ui.is_visible()
}

/// Says which dialog the editor is in: a drag that began in another one is given up.
pub fn bind(ctx: &egui::Context, instance: u64) {
    with_state(ctx, |s| {
        if s.instance != Some(instance) {
            s.drag = None;
            s.instance = Some(instance);
        }
    });
}

/// Starts a frame of the editor (its top list): forgets last frame's rows.
pub fn begin(ctx: &egui::Context) {
    with_state(ctx, |s| {
        s.rows.clear();
        s.key_move = None;
    });
}

/// Says where the row at `path` was drawn.
pub fn record(ctx: &egui::Context, path: &[usize], rect: Rect, group: bool) {
    with_state(ctx, |s| s.rows.push(RowRec { path: path.to_vec(), rect, group }));
}

/// A rule's or group's row, as its grip needs to know it.
pub struct Row<'a> {
    /// The row's salt (its widget ids; `ruleGrip:<salt>` for tests and agents).
    pub salt: &'a str,
    pub path: &'a [usize],
    /// How many rows are in its list.
    pub count: usize,
    /// For a group: how it matches and how many rows it holds.
    pub group: Option<(Match, usize)>,
    /// What the row says (a rule in words, a group's heading), for the pill and the screen reader;
    /// worked out only when needed.
    pub label: &'a dyn Fn() -> String,
}

fn match_word(m: Match) -> &'static str {
    match m {
        Match::All => "all",
        Match::Any => "any",
        Match::None => "none",
    }
}

/// A group's heading in words, as the editor shows it above the group's rules.
pub fn group_heading(m: Match) -> String {
    use crate::i18n::tr;
    format!("{} {} {}", tr("Match"), tr(match_word(m)), tr("of the following rules:"))
}

/// What a screen reader says for the grip of `row`.
pub(crate) fn spoken(row: &Row) -> String {
    let n = row.path.last().map_or(1, |i| i.saturating_add(1));
    match row.group {
        Some((mode, inside)) => {
            crate::i18n::tr_format!(
                "Group {n} of {m}: match {mode}, {count} inside. Move with the arrow keys",
                n = n,
                m = row.count,
                mode = crate::i18n::tr(match_word(mode)),
                count = inside
            )
        }
        None => crate::i18n::tr_format!("Rule {n} of {m}: {what}. Move with the arrow keys", n = n, m = row.count, what = (row.label)()),
    }
}

#[derive(Clone, Debug, PartialEq, ComponentStyle)]
struct GripStyle {
    #[style(metrics)]
    metrics: Metrics,
}

#[derive(Component)]
struct GripStop {
    #[common]
    common: Common,
    direction: Option<Dir>,
}

struct GripOutput {
    response: Response,
    direction: Option<Dir>,
    cancelled: bool,
}

impl Outcome for GripOutput {
    type Value = NoValue;

    fn response(&self) -> &Response {
        &self.response
    }
}

impl Component for GripStop {
    const ROLE: Role = Role::BUTTON;
    const SHOWS_LABEL: bool = false;
    const PARTS: bool = false;
    const OVERLAYS: bool = false;
    const KEYS: KeyUse = KeyUse::of(Input::Pointer).with_moves().with_keep(KeepKeys::BlockArrows).with_activate(ActivateKeys::Neither);
    type Style = GripStyle;
    type Output = GripOutput;

    fn style(_: &StyleCx<'_>, _: GripStopStyleKey) -> GripStyle {
        GripStyle { metrics: Metrics::new() }
    }

    fn sense(&self) -> GripSense {
        GripSense::CLICK | GripSense::DRAG | GripSense::FOCUS
    }

    fn update(&mut self, cx: &mut Cx<'_, Self>) {
        while let Some((movement, mods)) = cx.intents().take_move() {
            if mods == MoveMods::PLAIN {
                self.direction = match movement {
                    NavMove::Up => Some(Dir::Up),
                    NavMove::Down => Some(Dir::Down),
                    NavMove::Back => Some(Dir::Out),
                    NavMove::Forward => Some(Dir::In),
                    _ => continue,
                };
                break;
            }
        }
    }

    fn finish(self, cx: Cx<'_, Self>) -> GripOutput {
        GripOutput { response: cx.response.clone(), direction: self.direction, cancelled: matches!(cx.press().phase, PressPhase::Cancel { .. }) }
    }
}

/// The grip at the start of a row: drag it, or Tab to it and use the arrow keys. While its row is
/// dragged the rest of the row fades (call it first in the row).
pub(super) fn grip(ui: &mut Ui, row: &Row, refocus: &mut Refocus) {
    let ctx = ui.ctx().clone();
    let t = Tokens::get(&ctx);
    let (_, rect) = ui.allocate_space(vec2(GRIP_W, ui.spacing().interact_size.y));
    let id = grip_id(row.salt);
    let real = real(ui);
    let other_focus = ctx.memory(|m| m.focused()).is_some_and(|f| f != id);
    let mut stop = GripStop { common: Common::new(), direction: None }.id(id).label(spoken(row));
    let restore = real && refocus.grip == Some(id);
    if restore {
        stop = stop.request_focus(FocusRequest::Take);
    }
    let GripOutput { response: resp, direction, cancelled } = stop.show_at(ui, rect);
    if real {
        register(ui, format!("ruleGrip:{}", row.salt), rect);
    }
    if restore && resp.has_focus() {
        refocus.grip = None;
        resp.scroll_to_me(None);
    }
    let (dragging_this, dragging) = with_state(&ctx, |s| {
        let owns_drag = s.drag.as_ref().is_some_and(|d| d.from == row.path);
        if real && cancelled && owns_drag {
            s.drag = None;
        }
        (owns_drag && s.drag.is_some(), s.drag.is_some())
    });
    if real && resp.drag_started_by(egui::PointerButton::Primary) {
        let label = (row.label)();
        // Only a widget that had focus before the grip can hand back a rounded number.
        with_state(&ctx, |s| s.drag = Some(Drag { from: row.path.to_vec(), label, base: None, settled: !other_focus }));
        // the dragged row's grip takes the focus, so after the drop it follows the row (a focus left
        // on another row's grip or field would stay at its old place, on whichever row lands there)
        focus::request(&ctx, FocusTarget::Id(id));
    }
    let focused = resp.has_focus();
    if real
        && !dragging
        && let Some(dir) = direction
    {
        with_state(&ctx, |s| s.key_move = Some((row.path.to_vec(), dir)));
    }
    let color = if dragging_this {
        t.accent
    } else if resp.hovered() || focused {
        t.text
    } else {
        t.text_dim
    };
    paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(14.0, 14.0)), Icon::Grip, color);
    if focused {
        ui.painter().rect_stroke(rect, 4.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
    }
    if resp.hovered() && !dragging {
        ctx.set_cursor_icon(CursorIcon::Grab);
        resp.on_hover_text(crate::i18n::tr("Drag to move, or use the arrow keys"));
    }
    if dragging_this {
        ui.multiply_opacity(0.45);
    }
}

/// The end of the editor's frame (its top list, `salt`, being `rs`): does what the grips asked for.
/// A key press moves its row; a drag shows where it would land and moves it on release.
pub(super) fn finish(ui: &mut Ui, rs: &mut RuleSet, salt: &str, refocus: &mut Refocus) {
    if !real(ui) {
        return;
    }
    let ctx = ui.ctx().clone();
    let (rows, key_move, drag) = with_state(&ctx, |s| (std::mem::take(&mut s.rows), s.key_move.take(), s.drag.clone()));
    if let Some((from, dir)) = key_move {
        if let Some(dest) = key_dest(rs, &from, dir)
            && let Some(at) = move_node(rs, &from, &dest)
        {
            // If the destination stop is already registered, the next pass routes a held arrow there immediately.
            // A new stop (moving into or out of a group) still needs the one-shot request when it is drawn.
            let target = grip_id(&row_salt(salt, &at));
            focus::request(&ctx, FocusTarget::Id(target));
            refocus.grip = Some(target);
            ctx.request_repaint();
        }
        return;
    }
    let Some(mut drag) = drag else { return };
    match &drag.base {
        None => {
            drag.base = Some(rs.clone());
            with_state(&ctx, |s| s.drag = Some(drag.clone()));
        }
        // the frame after the drag starts, a number field the grip took the focus from hands back its
        // clamped or rounded text: only that may differ from the rules the drag started with
        Some(base) if !drag.settled && same_but_numbers(base, rs) => {
            drag.base = Some(rs.clone());
            drag.settled = true;
            with_state(&ctx, |s| s.drag = Some(drag.clone()));
        }
        Some(base) if base != rs => {
            with_state(&ctx, |s| s.drag = None);
            return;
        }
        Some(_) => {}
    }
    let end = |ctx: &egui::Context| with_state(ctx, |s| s.drag = None);
    let (released, down, pos, esc) =
        ui.input(|i| (i.pointer.primary_released(), i.pointer.primary_down(), i.pointer.latest_pos(), i.key_pressed(Key::Escape)));
    if esc {
        // this Esc is the drag's, not the dialog's
        crate::widgets::take_escape(&ctx);
        end(&ctx);
        return;
    }
    if !down && !released {
        end(&ctx);
        return;
    }
    let view = ui.clip_rect();
    let Some(pos) = pos else { return };
    // near the top or bottom edge the list scrolls, so rows beyond the visible part can be reached
    if pos.x >= view.left() && pos.x <= view.right() {
        let speed = crate::panels::left::auto_scroll_speed(pos.y, view.top(), view.bottom());
        if speed != 0.0 {
            ui.scroll_with_delta_animation(vec2(0.0, -speed * ui.input(|i| i.stable_dt).min(0.1)), egui::style::ScrollAnimation::none());
            ctx.request_repaint();
        }
    }
    let over = view.expand(REACH).contains(pos).then(|| slot_at(&rows, pos.y));
    let verdict = over.as_ref().map(|dest| judge(rs, &drag.from, dest));
    if released {
        if let (Some(dest), Some(Verdict::Moves)) = (&over, verdict)
            && let Some(at) = move_node(rs, &drag.from, dest)
            && ctx.memory(|m| m.has_focus(grip_id(&row_salt(salt, &drag.from))))
        {
            // the grip that had the focus is drawn at the row's new place next frame: the focus follows it
            refocus.grip = Some(grip_id(&row_salt(salt, &at)));
            ctx.request_repaint();
        }
        end(&ctx);
        return;
    }
    let t = Tokens::get(&ctx);
    let refused = match verdict {
        Some(Verdict::Refused(why)) => Some(why),
        _ => None,
    };
    ctx.set_cursor_icon(if refused.is_some() { CursorIcon::NotAllowed } else { CursorIcon::Grabbing });
    if let (Some(dest), Some(Verdict::Moves | Verdict::Refused(_))) = (&over, verdict)
        && let Some((x0, x1, y)) = gap_line(&rows, dest)
    {
        let color = if refused.is_some() { t.caution } else { t.accent };
        ui.painter().circle_stroke(pos2(x0, y), 3.0, Stroke::new(1.5, color));
        ui.painter().line_segment([pos2(x0 + 3.0, y), pos2(x1.max(x0 + 3.0), y)], Stroke::new(2.0, color));
    }
    let (text, fill, ink, edge) = match refused {
        Some(Refusal::IntoItself) => (crate::i18n::tr("A group can't go inside itself").to_string(), t.chrome, t.caution, t.caution),
        Some(Refusal::TooDeep) => (crate::i18n::tr("Groups can't nest any deeper").to_string(), t.chrome, t.caution, t.caution),
        None => (drag.label.clone(), t.accent, Color32::WHITE, t.accent),
    };
    egui::Area::new(Id::unique("drag-rule")).order(egui::Order::Tooltip).interactable(false).fixed_pos(pos + vec2(14.0, 10.0)).show(&ctx, |ui| {
        // Drag ghost: the same fixed pill shape as every drag ghost, not a layout gap.
        egui::Frame::NONE.fill(fill).stroke(Stroke::new(1.0, edge)).corner_radius(10.0).inner_margin(egui::Margin::symmetric(9, 3)).show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).color(ink).font(Tokens::role(ui, TypeRole::BodyStrong))).wrap_mode(egui::TextWrapMode::Extend),
            );
        });
    });
}

// ------------------------------------------------------------------ a rule in words

/// A number as the editor shows it: `3`, not `3.0`; a fraction as it is (`2.8`).
fn number_text(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 { format!("{n:.0}") } else { n.to_string() }
}

/// A rule value as a person would read it.
fn value_text(field: &str, value: &Value) -> String {
    use crate::i18n::tr;
    match value {
        Value::String(s) => choice_label(field, s).map_or_else(|| s.clone(), |l| tr(l).to_string()),
        Value::Null => String::new(),
        Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), number_text),
        Value::Bool(b) => tr(bool_label(*b)).to_string(),
        Value::Array(a) => a.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_string)).collect::<Vec<_>>().join(" – "),
        // as the editor's "in the last" row shows it: n as the catalog reads it (a number, or text), the unit
        // lowercased and in the editor's words
        Value::Object(o) => {
            let n = o.get("n").and_then(|n| n.as_f64().or_else(|| n.as_str().and_then(|t| t.trim().parse().ok()))).unwrap_or(30.0);
            let unit = o.get("unit").and_then(Value::as_str).unwrap_or("days").to_lowercase();
            format!("{} {}", number_text(n.round()), tr(&unit))
        }
    }
}

/// A field rule in words, in the language of the editor: `Rating ≥ 3`. `albums` names an Album
/// rule's album.
pub fn rule_text(field: &str, op: &str, value: &Value, albums: &[AlbumEntry]) -> String {
    use crate::i18n::tr;
    let kind = field_kind(field);
    let name = field_label(field).map_or_else(|| field.to_string(), |l| tr(l).to_string());
    let op = kind.and_then(|k| ops_for(k).iter().find(|o| o.0 == op)).map_or_else(|| op.to_string(), |o| tr(o.1).to_string());
    let value = match kind {
        Some(Kind::Album) => album_rule_id(value)
            .map(|id| albums.iter().find(|a| a.id == id.0).map_or_else(|| format!("#{}", id.0), |a| a.name.clone()))
            .unwrap_or_default(),
        Some(Kind::Bool) => bool_value(value).map_or_else(|| value.to_string(), |b| tr(bool_label(b)).to_string()),
        _ => value_text(field, value),
    };
    [name, op, value].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What a move leaves for the next frame (the grip to bring into view) belongs to the dialog it was made in: another
    /// dialog drawn next doesn't scroll to it, while the same one still does.
    #[test]
    fn a_pending_refocus_is_given_up_for_another_dialog() {
        let mut refocus = Refocus::default();
        let grip = grip_id("rules-1");
        refocus.bind(1);
        refocus.grip = Some(grip);
        refocus.bind(1);
        assert_eq!(refocus.grip, Some(grip), "the same dialog keeps it");
        refocus.bind(2);
        assert_eq!(refocus.grip, None, "another dialog doesn't");
    }

    fn row(path: &[usize], top: f32, bottom: f32, group: bool) -> RowRec {
        RowRec { path: path.to_vec(), rect: Rect::from_min_max(pos2(0.0, top), pos2(100.0, bottom)), group }
    }

    /// 0: rule (0–20), 1: group (24–100) holding two rules (40–60, 64–90), 2: rule (104–124)
    fn rows() -> Vec<RowRec> {
        vec![
            row(&[0], 0.0, 20.0, false),
            row(&[1, 0], 40.0, 60.0, false),
            row(&[1, 1], 64.0, 90.0, false),
            row(&[1], 24.0, 100.0, true),
            row(&[2], 104.0, 124.0, false),
        ]
    }

    #[test]
    fn a_drag_drops_in_the_list_under_the_pointer() {
        let rows = rows();
        assert_eq!(slot_at(&rows, 5.0), [0], "above the middle of the first rule");
        assert_eq!(slot_at(&rows, 15.0), [1], "below it");
        assert_eq!(slot_at(&rows, 26.0), [1], "the group's top strip is beside the group: before it");
        assert_eq!(slot_at(&rows, 34.0), [1, 0], "its header line is inside it, before its first rule");
        assert_eq!(slot_at(&rows, 55.0), [1, 1], "in its first rule's lower half");
        assert_eq!(slot_at(&rows, 85.0), [1, 2], "in its last rule's lower half");
        assert_eq!(slot_at(&rows, 98.0), [2], "the bottom strip is beside the group: after it");
        assert_eq!(slot_at(&rows, 500.0), [3], "below everything");
        assert_eq!(slot_at(&rows, -50.0), [0], "above everything");
    }

    /// What a number field hands back when it gives up its focus (a clamped or rounded number, in
    /// whatever shape the rule keeps it) is the same rule; anything else is another one.
    #[test]
    fn rules_differing_only_in_numbers_are_alike() {
        let set = |rules: serde_json::Value| -> RuleSet { serde_json::from_value(json!({"rules": rules})).unwrap() };
        let a = set(json!([{"field": "rating", "op": "is", "value": 9}, {"field": "rating", "op": "between", "value": [2, 9]}]));
        let b = set(json!([{"field": "rating", "op": "is", "value": 5}, {"field": "rating", "op": "between", "value": [2.0, 5]}]));
        assert!(same_but_numbers(&a, &b), "numbers, and numbers in a pair");
        let c = set(json!([{"field": "rating", "op": "is", "value": "9"}]));
        assert!(same_but_numbers(&c, &set(json!([{"field": "rating", "op": "is", "value": 5}]))), "a text that reads as a number");
        let last = |n: u64| set(json!([{"field": "captureDate", "op": "inLast", "value": {"n": n, "unit": "days"}}]));
        assert!(same_but_numbers(&last(20_000), &last(10_000)), "a number in an object");
        let unit = set(json!([{"field": "captureDate", "op": "inLast", "value": {"n": 3, "unit": "weeks"}}]));
        assert!(!same_but_numbers(&last(3), &unit), "another unit is another rule");
        let stored = |v: serde_json::Value| set(json!([{"field": "captureDate", "op": "inLast", "value": v}]));
        let written = stored(json!({"n": 10_000.0, "unit": "days"}));
        assert!(same_but_numbers(&stored(json!(20_000)), &written), "a plain number of days is written as {{n, unit}}");
        assert!(same_but_numbers(&stored(json!({"n": 20_000})), &written), "a missing unit is days");
        assert!(same_but_numbers(&stored(json!({"n": "7.4", "unit": "Days"})), &written), "the unit in lower case");
        assert!(!same_but_numbers(&stored(json!(7)), &stored(json!({"n": 7, "unit": "weeks"}))), "days are not weeks");
        let text = |s: &str| set(json!([{"field": "keyword", "op": "is", "value": s}]));
        assert!(!same_but_numbers(&text("a"), &text("b")) && same_but_numbers(&text("a"), &text("a")));
        assert!(!same_but_numbers(&a, &set(json!([{"field": "rating", "op": "is", "value": 9}]))), "another count of rules");
        let op = set(json!([{"field": "rating", "op": "gte", "value": 5}]));
        assert!(!same_but_numbers(&op, &set(json!([{"field": "rating", "op": "lte", "value": 5}]))), "another operator");
    }

    #[test]
    fn the_drop_line_sits_in_the_gap() {
        let rows = rows();
        assert_eq!(gap_line(&rows, &[0]), Some((0.0, 100.0, -2.0)));
        assert_eq!(gap_line(&rows, &[1]), Some((0.0, 100.0, 22.0)), "between the rule and the group");
        assert_eq!(gap_line(&rows, &[1, 1]), Some((0.0, 100.0, 62.0)), "inside the group");
        assert_eq!(gap_line(&rows, &[3]), Some((0.0, 100.0, 126.0)));
        assert_eq!(gap_line(&rows, &[7, 0]), None);
    }

    #[test]
    fn rules_read_in_words() {
        let none: [AlbumEntry; 0] = [];
        assert_eq!(rule_text("rating", "gte", &json!(3), &none), "Rating is ≥ 3");
        assert_eq!(rule_text("edited", "is", &json!(true), &none), "Has Edits is Yes");
        let album = AlbumEntry { id: 7, name: "Trip".into(), parent: None, depth: 0, folder: false, smart: false, blocked: None };
        assert!(rule_text("album", "is", &json!(7), std::slice::from_ref(&album)).ends_with("Trip"));
        assert!(rule_text("album", "is", &json!(9), &[album]).ends_with("#9"));
        assert_eq!(rule_text("nonsense", "x", &Value::Null, &none), "nonsense x");
    }

    #[test]
    fn numbers_and_units_read_as_the_editor_shows_them() {
        let none: [AlbumEntry; 0] = [];
        let text = |f: &str, op: &str, v: Value| rule_text(f, op, &v, &none);
        crate::i18n::set_language(crate::i18n::Locale::En);
        assert_eq!(text("rating", "gte", json!(3.0)), "Rating is ≥ 3");
        assert_eq!(text("aperture", "lte", json!(2.8)), "Aperture is ≤ 2.8");
        for n in [json!(30.0), json!("30"), json!(30)] {
            assert_eq!(text("captureDate", "inLast", json!({"n": n, "unit": "days"})), "Capture Date is in the last 30 days");
        }
        crate::i18n::set_language(crate::i18n::Locale::De);
        let de = text("captureDate", "inLast", json!({"n": 7.0, "unit": "Weeks"}));
        let de_str = text("captureDate", "inLast", json!({"n": "7", "unit": "weeks"}));
        crate::i18n::set_language(crate::i18n::Locale::En);
        assert_eq!(de, de_str);
        assert!(de.ends_with(" 7 Wochen") && !de.contains("7.0") && !de.contains('"'), "{de}");
    }

    #[test]
    fn row_salts_follow_the_editors() {
        assert_eq!(row_salt("rules", &[]), "rules");
        assert_eq!(row_salt("rules", &[2, 1]), "rules-2-1");
    }
}
