//! The smart-album rule editor: match all / any / none of a list of rules (field, operator,
//! value), with nested groups. Field and operator lists come from `lightcraft_catalog::rules`.

use craft::ui::contract::{Props as _, ShowContainer as _, Trigger};
use craft::ui::menu::Menu;
use egui::RichText;
use lightcraft_catalog::rules::{FIELD_GROUPS, Kind, Problem, TOP_LEVEL_FIELDS, bool_value, field_kind, field_label, ops_for};
use lightcraft_catalog::{Match, Rule, RuleSet};
use serde_json::{Value, json};

use self::rules_move::MAX_GROUP_DEPTH;
use self::rules_reorder as reorder;

use crate::album_picker::{AlbumEntry, AlbumPicker};
use crate::date_picker::{DatePicker, PickedDate};
use crate::theme::Tokens;

mod controls;

fn register(ui: &egui::Ui, id: impl Into<String>, rect: egui::Rect) {
    if !controls::measuring(ui) {
        crate::widgets::register(ui, id, rect);
    }
}

pub mod rules_move;
pub mod rules_reorder;

/// A sensible starting value for `field` / `op`.
pub fn default_value(field: &str, op: &str) -> Value {
    match (field_kind(field), op) {
        (_, "isEmpty" | "isNotEmpty") => Value::Null,
        (Some(Kind::Date), "inLast" | "notInLast") => json!({"n": 30, "unit": "days"}),
        // this year (the catalog's clock): a date that means something, not an empty one that
        // matches nothing ("is") or every date ("between")
        (Some(Kind::Date), "between") => {
            let year = this_year();
            json!([format!("{year}-01"), format!("{year}-12")])
        }
        (Some(Kind::Date), _) => json!(this_year()),
        (Some(Kind::Number), "between") if field == "shutterSpeed" => json!(["1/1000", "1/125"]),
        (Some(Kind::Number), _) if field == "shutterSpeed" => json!("1/250"),
        (Some(Kind::Number), "between") => json!([0, 0]),
        (Some(Kind::Number), _) => json!(if field == "rating" { 3 } else { 0 }),
        (Some(Kind::Choice(c)), _) => json!(c.first().map_or("", |c| c.0)),
        (Some(Kind::Bool), _) => json!(true),
        // the whole world: a rule that means something, to narrow from
        (Some(Kind::Area), _) => lightcraft_catalog::rules::GpsArea::WORLD.to_value(),
        // a kilometre around 0, 0: a valid circle to move from
        (Some(Kind::Circle), _) => json!({"lat": 0.0, "lon": 0.0, "radius": 1000.0}),
        // picked from the list
        (Some(Kind::Album), _) => Value::Null,
        _ => json!(""),
    }
}

/// The current year, `2026`.
fn this_year() -> String {
    lightcraft_catalog::rules::now().get(..4).unwrap_or("2026").to_string()
}

/// A new rule (Rating ≥ 3).
pub fn new_rule() -> Rule {
    Rule::Field { field: "rating".into(), op: "gte".into(), value: json!(3) }
}

fn match_combo(ui: &mut egui::Ui, salt: &str, m: &mut Match) {
    let label = |m: Match| match m {
        Match::All => "all",
        Match::Any => "any",
        Match::None => "none",
    };
    let options: Vec<_> =
        [Match::All, Match::Any, Match::None].into_iter().map(|m| (label(m).to_owned(), crate::i18n::tr(label(m)).to_owned())).collect();
    if let Some(pick) = controls::select(ui, &format!("ruleMatch:{salt}"), "Match", label(*m), &options, 72.0) {
        *m = match pick.as_str() {
            "any" => Match::Any,
            "none" => Match::None,
            _ => Match::All,
        };
    }
}

fn text_value(ui: &mut egui::Ui, v: &mut Value, width: f32, hint: &str, salt: &str) {
    let mut s = match &*v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let before = s.clone();
    controls::text(ui, &format!("field:{salt}"), &mut s, width, hint);
    if !controls::measuring(ui) && s != before {
        *v = json!(s);
    }
}

fn number_value(ui: &mut egui::Ui, v: &mut Value, field: &str, salt: &str) {
    let n = v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0);
    let (lo, hi, speed) = match field {
        "rating" => (0.0, 5.0, 0.05),
        "iso" => (0.0, 409_600.0, 10.0),
        "aperture" => (0.0, 64.0, 0.05),
        "exposureBias" => (-20.0, 20.0, 0.05),
        "keywordCount" | "personCount" => (0.0, 1000.0, 0.05),
        "longEdge" | "shortEdge" => (0.0, 100_000.0, 10.0),
        _ => (0.0, 100_000.0, 0.5),
    };
    let whole = matches!(field, "rating" | "iso" | "keywordCount" | "personCount" | "longEdge" | "shortEdge");
    // the range limits dragging; a stored value outside it (a rating of 9 from an agent) is shown
    // as it is, marked by the check, not quietly clamped to something that matches
    if let Some(n) =
        controls::number(ui, &format!("field:{salt}"), field_label(field).unwrap_or(field), n, controls::Span { lo, hi, step: speed, whole })
    {
        *v = if whole { json!(n.round() as i64) } else { json!(n) };
    }
}

/// A rule date's calendar ([`DatePicker`]): opens on the date as written (or today), keeps its
/// precision, and writes what is picked as `2026`, `2026-08` or `2026-08-14`. It picks dates, not
/// times: picking a day for "2026-08-14T10:00" leaves "2026-08-14" (a time is typed).
fn date_picker(ui: &mut egui::Ui, v: &mut Value, salt: &str, min: Option<PickedDate>, max: Option<PickedDate>, env: &Env) {
    let mut date = v.as_str().and_then(PickedDate::parse);
    let today = PickedDate::parse(&env.today);
    if DatePicker::new(salt, &mut date).min(min).max(max).today(today).show(ui).changed()
        && let Some(date) = date
    {
        *v = json!(date.iso());
    }
}

/// What the editor shows besides the rules: the problems `RuleSet::check` found in them (each
/// row marks its own) and the albums an Album rule can test.
#[derive(Default)]
pub struct Env {
    pub problems: Vec<Problem>,
    /// Today (`YYYY-MM-DD…`, the session's clock): where a date picker opens when a rule has no date.
    pub today: String,
    /// The albums, smart albums and folders an Album rule picks from, in the sidebar's order
    /// ([`crate::album_picker::entries_from`]); the album being edited and those that would loop
    /// back to it are blocked, with the reason.
    pub albums: Vec<AlbumEntry>,
}

/// An Album rule's value: an album or a smart album, picked from the tree or by typing
/// ([`AlbumPicker`]). The id is read as the catalog reads it (`3`, `"3"`) and written as a number.
fn album_value(ui: &mut egui::Ui, v: &mut Value, salt: &str, env: &Env) {
    let mut chosen = lightcraft_catalog::rules::album_rule_id(v).map(|a| a.0);
    if AlbumPicker::new(salt, &mut chosen, &env.albums).width(200.0).show(ui).changed()
        && let Some(id) = chosen
    {
        *v = json!(id);
    }
}

/// A GPS Area rule's value: south, west, north, east in degrees. A stored edge out of range is
/// shown as it is, not clamped (and saved) on sight, so the rule check can still mark it; a value
/// that isn't an area shows the whole world and is written only when an edge is changed. Ported
/// from PR #819.
fn area_value(ui: &mut egui::Ui, v: &mut Value) {
    let edge = |k: &str, d: f64| v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite()).unwrap_or(d);
    let w = lightcraft_catalog::rules::GpsArea::WORLD;
    let mut e = [edge("south", w.south), edge("west", w.west), edge("north", w.north), edge("east", w.east)];
    let mut changed = false;
    for (i, (name, max)) in [("South", 90.0), ("West", 180.0), ("North", 90.0), ("East", 180.0)].into_iter().enumerate() {
        ui.label(crate::i18n::tr(name));
        if let Some(x) = e.get_mut(i) {
            changed |= ui.add(egui::DragValue::new(x).range(-max..=max).clamp_existing_to_range(false).speed(0.1).max_decimals(6)).changed();
        }
    }
    if changed {
        let [south, west, north, east] = e;
        *v = json!({"south": south, "west": west, "north": north, "east": east});
    }
}

/// A GPS Radius rule's centre (degrees) and radius (metres). (From PR #906.)
fn circle_value(ui: &mut egui::Ui, v: &mut Value) {
    let n = |k: &str, d: f64| v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite()).unwrap_or(d);
    let (mut lat, mut lon, mut radius) = (n("lat", 0.0), n("lon", 0.0), n("radius", 1000.0));
    let mut changed = false;
    ui.label(crate::i18n::tr("Latitude"));
    changed |= ui.add(egui::DragValue::new(&mut lat).range(-90.0..=90.0).clamp_existing_to_range(false).speed(0.01).max_decimals(6)).changed();
    ui.label(crate::i18n::tr("Longitude"));
    changed |= ui.add(egui::DragValue::new(&mut lon).range(-180.0..=180.0).clamp_existing_to_range(false).speed(0.01).max_decimals(6)).changed();
    ui.label(crate::i18n::tr("Radius (m)"));
    let (lo, hi) = (lightcraft_catalog::rules::MIN_RADIUS_M, lightcraft_catalog::rules::MAX_RADIUS_M);
    changed |= ui.add(egui::DragValue::new(&mut radius).range(lo..=hi).clamp_existing_to_range(false).speed(10.0).max_decimals(0)).changed();
    if changed {
        *v = json!({"lat": lat, "lon": lon, "radius": radius});
    }
}

/// The value editor for one rule.
fn value_editor(ui: &mut egui::Ui, field: &str, op: &str, v: &mut Value, salt: &str, env: &Env) {
    match (field_kind(field), op) {
        (_, "isEmpty" | "isNotEmpty") => {}
        (Some(Kind::Album), _) => album_value(ui, v, salt, env),
        (Some(Kind::Area), _) => area_value(ui, v),
        (Some(Kind::Circle), _) => circle_value(ui, v),
        (Some(Kind::Date), "inLast" | "notInLast") => {
            // shown as stored ({n, unit}, or a plain number of days) and only written when changed:
            // drawing never turns "0 days" into 1 or 20,000 into the spinner's 10,000
            let (stored_n, stored_unit) = match &*v {
                // n as the catalog reads it: a number, or one written as text ("7")
                Value::Object(o) => (
                    o.get("n").and_then(|n| n.as_f64().or_else(|| n.as_str().and_then(|t| t.trim().parse().ok()))),
                    o.get("unit").and_then(Value::as_str).unwrap_or("days").to_string(),
                ),
                Value::Number(n) => (n.as_f64(), "days".to_string()),
                _ => (None, "days".to_string()),
            };
            let mut n = stored_n.unwrap_or(30.0);
            let mut unit = stored_unit.to_lowercase();
            let number =
                controls::number(ui, &format!("field:{salt}-n"), "Value", n, controls::Span { lo: 1.0, hi: 10_000.0, step: 1.0, whole: true });
            let options: Vec<_> =
                ["hours", "days", "weeks", "months", "years"].into_iter().map(|u| (u.to_owned(), crate::i18n::tr(u).to_owned())).collect();
            // Catalog input also accepts singular and differently cased units; drawing preserves them.
            let selected = options.iter().find(|o| unit.trim_end_matches('s') == o.0.trim_end_matches('s')).map_or(unit.as_str(), |o| o.0.as_str());
            let picked = controls::select(ui, &format!("ruleUnit:{salt}"), "Unit", selected, &options, 88.0);
            let changed = number.is_some() || picked.is_some();
            if let Some(value) = number {
                n = value;
            }
            if let Some(value) = picked {
                unit = value;
            }
            if changed {
                *v = json!({"n": n.round(), "unit": unit});
            }
        }
        (Some(k), "between") => {
            // a value that isn't a pair is shown as the default pair but kept until one is edited,
            // so the check can mark it
            let mut pair = v.as_array().filter(|a| a.len() == 2).cloned().map_or_else(|| default_value(field, op), Value::Array);
            let before = pair.clone();
            let Some([lo, hi]) = pair.as_array_mut().map(Vec::as_mut_slice) else { return };
            if field == "shutterSpeed" {
                text_value(ui, lo, 60.0, "1/1000", &format!("{salt}-a"));
                ui.label(crate::i18n::tr("and"));
                text_value(ui, hi, 60.0, "1/125", &format!("{salt}-b"));
            } else if k == Kind::Number {
                number_value(ui, lo, field, &format!("{salt}-a"));
                ui.label(crate::i18n::tr("and"));
                number_value(ui, hi, field, &format!("{salt}-b"));
            } else if k == Kind::Date {
                // each date's picker stops at the other one, so the two stay in order
                let (lo_date, hi_date) = (lo.as_str().and_then(PickedDate::parse), hi.as_str().and_then(PickedDate::parse));
                text_value(ui, lo, 86.0, "2026-01-01", &format!("{salt}-a"));
                date_picker(ui, lo, &format!("{salt}-a"), None, hi_date, env);
                ui.label(crate::i18n::tr("and"));
                text_value(ui, hi, 86.0, "2026-12", &format!("{salt}-b"));
                date_picker(ui, hi, &format!("{salt}-b"), lo_date, None, env);
            } else {
                // a field without "between" (the check marks it): its two values, as text
                text_value(ui, lo, 86.0, "", &format!("{salt}-a"));
                ui.label(crate::i18n::tr("and"));
                text_value(ui, hi, 86.0, "", &format!("{salt}-b"));
            }
            if pair != before {
                *v = pair;
            }
        }
        // camera notation: 1/250, 0.5, 2"
        (Some(Kind::Number), _) if field == "shutterSpeed" => text_value(ui, v, 70.0, "1/250", salt),
        (Some(Kind::Number), _) => number_value(ui, v, field, salt),
        (Some(Kind::Choice(c)), _) => {
            let cur = v.as_str().unwrap_or("").to_string();
            let options: Vec<_> = c.iter().map(|(id, _)| (id.to_string(), crate::i18n::choice_text(field, id).to_string())).collect();
            if let Some(picked) = controls::select(ui, &format!("ruleChoice:{salt}"), field_label(field).unwrap_or(field), &cur, &options, 120.0) {
                *v = json!(picked);
            }
        }
        (Some(Kind::Bool), _) => {
            // the catalog's reading of the value ("false" is no); one that is neither yes nor no is
            // shown as written and kept until a choice replaces it, so the dialog reports it
            let cur = bool_value(v);
            let text = cur.map_or_else(|| v.to_string(), |b| crate::i18n::bool_text(b).to_string());
            let options: Vec<_> = [true, false].into_iter().map(|b| (b.to_string(), crate::i18n::bool_text(b).to_string())).collect();
            let current = cur.map_or(text, |b| b.to_string());
            if let Some(picked) = controls::select(ui, &format!("ruleBool:{salt}"), field_label(field).unwrap_or(field), &current, &options, 72.0) {
                *v = json!(picked == "true");
            }
        }
        (Some(Kind::Date), _) => {
            text_value(ui, v, 120.0, "2026-04 or 2026-04-12", salt);
            date_picker(ui, v, salt, None, None, env);
        }
        _ => text_value(ui, v, 140.0, "", salt),
    }
}

/// The field menu of one rule: the top-level fields, then one submenu per field group. Picking a
/// field keeps the operator when the new field has it, else takes the field's first operator.
fn field_menu(ui: &mut egui::Ui, salt: &str, field: &mut String, op: &mut String, value: &mut Value) {
    let label = field_label(field).unwrap_or(field.as_str()).to_string();
    let current = field.clone();
    let face = controls::face(ui, &format!("ruleField:{salt}"), "Field", crate::i18n::tr(&label), 150.0);
    let mut pick = None;
    Menu::new(crate::i18n::tr("Field").to_owned()).id_salt((salt, "field-menu")).values().opened_by(&face, Trigger::Click).show(ui, |ui, _| {
        let mut item = |ui: &mut egui::Ui, id: &'static str| {
            if controls::item(ui, &format!("ruleFieldItem:{id}:{salt}"), crate::i18n::tr(field_label(id).unwrap_or(id)), current == id) {
                pick = Some(id);
            }
        };
        for id in TOP_LEVEL_FIELDS {
            item(ui, id);
        }
        ui.separator();
        for (group, ids) in FIELD_GROUPS {
            let row = Menu::submenu_row(ui, crate::i18n::tr(group).to_owned(), |ui, _| {
                for id in *ids {
                    item(ui, id);
                }
            });
            controls::register(ui, format!("ruleFieldGroup:{group}:{salt}"), &row.response);
        }
    });
    let Some(id) = pick else { return };
    if field == id {
        return;
    }
    *field = id.to_string();
    let ops = ops_for(field_kind(id).unwrap_or(Kind::Text));
    if !ops.iter().any(|o| o.0 == op.as_str()) {
        *op = ops.first().map_or("is", |o| o.0).to_string();
    }
    *value = default_value(field, op);
}

fn action_width(ui: &egui::Ui, label: &str) -> f32 {
    controls::button_width(ui, label, label, 72.0)
}

/// A rule's problem, shown under it in the caution colour (`ruleProblem:<salt>` for tests and
/// agents).
fn problem_note(ui: &mut egui::Ui, problem: Option<&Problem>, salt: &str) {
    let Some(p) = problem else { return };
    let t = Tokens::get(ui.ctx());
    let r = ui.label(RichText::new(format!("⚠ {}", crate::i18n::problem_text(p))).color(t.caution).small());
    register(ui, format!("ruleProblem:{salt}"), r.rect);
}

/// Edit the Smart Rules draft and carry focus to the moved row's next real pass.
pub(crate) fn edit(ui: &mut egui::Ui, rs: &mut RuleSet, env: &Env, refocus: &mut reorder::Refocus) {
    edit_group(ui, rs, "rules", &[], env, refocus);
}

/// `salt` keeps widget IDs apart between groups, and `path` locates each row's problem in `env`.
fn edit_group(ui: &mut egui::Ui, rs: &mut RuleSet, salt: &str, path: &[usize], env: &Env, refocus: &mut reorder::Refocus) {
    let depth = path.len();
    let t = Tokens::get(ui.ctx());
    if depth == 0 {
        reorder::begin(ui.ctx());
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new(crate::i18n::tr("Match")).color(t.text_label));
        match_combo(ui, salt, &mut rs.mode);
        ui.label(RichText::new(crate::i18n::tr("of the following rules:")).color(t.text_label));
    });
    let mut remove = None;
    let mut insert: Option<(usize, Rule)> = None;
    let count = rs.rules.len();
    for (i, rule) in rs.rules.iter_mut().enumerate() {
        let rsalt = format!("{salt}-{i}");
        let here: Vec<usize> = path.iter().copied().chain([i]).collect();
        let problem = env.problems.iter().find(|p| p.path == here);
        match rule {
            Rule::Group { group } => {
                let frame = egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        let mode = group.mode;
                        reorder::grip(
                            ui,
                            &reorder::Row {
                                salt: &rsalt,
                                path: &here,
                                count,
                                group: Some((mode, group.rules.len())),
                                label: &|| reorder::group_heading(mode),
                            },
                            refocus,
                        );
                        if controls::button(ui, &format!("button:ruleRemoveGroup-{rsalt}"), "−", "Remove this group", 24.0) {
                            remove = Some(i);
                        }
                        ui.vertical(|ui| edit_group(ui, group, &rsalt, &here, env, refocus));
                    });
                    problem_note(ui, problem, &rsalt);
                });
                reorder::record(ui.ctx(), &here, frame.response.rect, true);
            }
            Rule::Field { field, op, value } => {
                let (row_left, row_top) = (ui.available_rect_before_wrap(), ui.cursor().top());
                ui.horizontal(|ui| {
                    let label = || reorder::rule_text(field, op, value, &env.albums);
                    reorder::grip(ui, &reorder::Row { salt: &rsalt, path: &here, count, group: None, label: &label }, refocus);
                    field_menu(ui, &rsalt, field, op, value);
                    let kind = field_kind(field).unwrap_or(Kind::Text);
                    let options: Vec<_> = ops_for(kind).iter().map(|(id, label)| (id.to_string(), crate::i18n::tr(label).to_owned())).collect();
                    if let Some(id) = controls::select(ui, &format!("ruleOp:{rsalt}"), "Operator", op, &options, 110.0)
                        && *op != id
                    {
                        let was_special = matches!(op.as_str(), "between" | "inLast" | "notInLast" | "isEmpty" | "isNotEmpty");
                        *op = id;
                        if was_special || matches!(op.as_str(), "between" | "inLast" | "notInLast" | "isEmpty" | "isNotEmpty") {
                            *value = default_value(field, op);
                        }
                    }
                    value_editor(ui, field, op, value, &rsalt, env);
                    // − and + at the end of the row, after the value however long it is: a
                    // right-to-left layout put them over the value when the row had no room left
                    // (#2353), and the dialog widens to the row instead
                    let buttons = controls::button_width(ui, "−", "Remove this rule", 24.0)
                        + controls::button_width(ui, "+", "Add a rule (⌥-click: a group)", 24.0)
                        + ui.spacing().item_spacing.x;
                    ui.add_space((ui.available_width() - buttons).max(0.0));
                    if controls::button(ui, &format!("button:ruleRemove-{rsalt}"), "−", "Remove this rule", 24.0) {
                        remove = Some(i);
                    }
                    if controls::button(ui, &format!("button:ruleAdd-{rsalt}"), "+", "Add a rule (⌥-click: a group)", 24.0) {
                        let group = ui.input(|i| i.modifiers.alt) && depth < 3;
                        insert = Some((
                            i + 1,
                            if group { Rule::Group { group: RuleSet { mode: Match::Any, rules: vec![new_rule()] } } } else { new_rule() },
                        ));
                    }
                });
                problem_note(ui, problem, &rsalt);
                let row = egui::Rect::from_min_max(egui::pos2(row_left.left(), row_top), egui::pos2(row_left.right(), ui.min_rect().bottom()));
                reorder::record(ui.ctx(), &here, row, false);
            }
        }
    }
    if let Some(i) = remove {
        rs.rules.remove(i);
    }
    if let Some((i, r)) = insert {
        rs.rules.insert(i.min(rs.rules.len()), r);
    }
    if rs.rules.is_empty() || depth == 0 {
        ui.horizontal(|ui| {
            let rule_width = action_width(ui, "+ Rule");
            if controls::button(ui, &format!("button:ruleAddEnd-{salt}"), "+ Rule", "+ Rule", rule_width) {
                rs.rules.push(new_rule());
            }
            let group_width = action_width(ui, "+ Group");
            if depth < MAX_GROUP_DEPTH && controls::button(ui, &format!("button:ruleAddGroup-{salt}"), "+ Group", "+ Group", group_width) {
                rs.rules.push(Rule::Group { group: RuleSet { mode: Match::Any, rules: vec![new_rule()] } });
            }
        });
    }
    if depth == 0 {
        reorder::finish(ui, rs, salt, refocus);
    }
}

#[cfg(test)]
mod rules_port155_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::rules::FIELDS;
    use lightcraft_catalog::{Catalog, Photo, PhotoId, Source};

    /// Every field × operator starts with a known operator and a value of the right shape: none for
    /// the empty tests, a pair for "between", one of the choices, a number for number fields (a
    /// real time in camera notation for shutter speed); and evaluating it never panics.
    #[test]
    fn default_values_make_valid_rules() {
        let cat = Catalog::new();
        let p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-10-01T00:00:00");
        for (field, _, kind) in FIELDS {
            for (op, _) in ops_for(*kind) {
                let rs = RuleSet {
                    mode: Match::All,
                    rules: vec![Rule::Field { field: field.to_string(), op: op.to_string(), value: default_value(field, op) }],
                };
                // only a text rule (nothing to look for yet) and Album (no album picked yet) wait for
                // input; every other default is a rule that means something
                let problems = rs.check(&cat);
                let waits = matches!(kind, Kind::Text | Kind::Keywords) || *field == "album";
                assert!(problems.is_empty() || waits && !matches!(*op, "isEmpty" | "isNotEmpty"), "{field} {op}: {problems:?}");
                let _ = rs.matches(&p, &cat);
                let v = default_value(field, op);
                let one = |v: &Value| match kind {
                    Kind::Choice(c) => v.as_str().is_some_and(|s| c.iter().any(|c| c.0 == s)),
                    Kind::Number if *field == "shutterSpeed" => v.as_str().and_then(lightcraft_catalog::parse_shutter_seconds).is_some(),
                    Kind::Number => v.is_number(),
                    Kind::Bool => v.is_boolean(),
                    Kind::Area => lightcraft_catalog::rules::GpsArea::parse(v).is_ok(),
                    Kind::Circle => lightcraft_catalog::rules::GpsCircle::parse(v).is_ok(),
                    Kind::Album => v.is_null(),
                    Kind::Text | Kind::Keywords | Kind::Date => v.is_string(),
                };
                match *op {
                    "isEmpty" | "isNotEmpty" => assert!(v.is_null(), "{field} {op}: {v}"),
                    "between" => assert!(v.as_array().is_some_and(|a| a.len() == 2 && a.iter().all(one)), "{field} {op}: {v}"),
                    "inLast" | "notInLast" => assert!(v["n"].is_number(), "{field} {op}: {v}"),
                    _ => assert!(one(&v), "{field} {op}: {v}"),
                }
            }
        }
        // a new date rule starts at this year, not at "" (and a between doesn't match every date)
        lightcraft_catalog::rules::set_now(Some("2026-10-09T12:00:00".into()));
        assert_eq!(default_value("captureDate", "is"), json!("2026"));
        assert_eq!(default_value("captureDate", "between"), json!(["2026-01", "2026-12"]));
        lightcraft_catalog::rules::set_now(None);
        assert_eq!(default_value("shutterSpeed", "gte"), json!("1/250"));
        assert_eq!(default_value("shutterSpeed", "between"), json!(["1/1000", "1/125"]));
    }

    /// An area whose stored edge is out of range stays as stored when the editor draws it, so
    /// the rule check can still mark it (the editor doesn't fix it up unasked).
    #[test]
    fn an_out_of_range_area_is_not_rewritten_by_drawing_it() {
        let ctx = egui::Context::default();
        let stored = json!({"south": 95.0, "west": -200.0, "north": 10.0, "east": 10.0});
        let mut v = stored.clone();
        for _ in 0..3 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| area_value(ui, &mut v));
            });
            out.textures_delta.clear();
        }
        assert_eq!(v, stored);
        assert_eq!(default_value("gpsArea", "inside"), lightcraft_catalog::rules::GpsArea::WORLD.to_value());
    }
}
