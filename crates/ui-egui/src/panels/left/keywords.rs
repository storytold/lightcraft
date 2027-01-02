use std::collections::{HashMap, HashSet};

use super::albums::refuse_photos;
use super::dates::browse_all_photos;
use super::rows::{
    MAX_DEPTH, MenuAt, Said, SideEvent, SideRow, SideSpec, entry, host_menu, rule, set_tree_open_with, side_list, tree_inside, tree_open,
};
use super::{KeywordNode, LightcraftApp, SidebarSection, json};

/// The widget id of a keyword's row: `keyword:<path>`.
fn row_id(path: &str) -> String {
    format!("keyword:{path}")
}

/// Whether the keyword `path` is open: what the user last chose this session (leaves have no
/// open state to look up).
fn open_key(path: &str) -> egui::Id {
    egui::Id::unique(("kw-open", path.to_lowercase()))
}

/// The rows of `nodes` and, for the open ones, of the keywords inside them; `paths` maps each
/// row's key back to its keyword, and `branches` tracks which rows actually have children.
fn flatten(
    ui: &egui::Ui,
    nodes: &[KeywordNode],
    depth: usize,
    rows: &mut Vec<SideRow>,
    paths: &mut HashMap<String, String>,
    branches: &mut HashSet<String>,
    above: Option<Said>,
) {
    for n in nodes {
        let id = row_id(&n.path);
        let has_children = !n.children.is_empty();
        let open = has_children && tree_open(ui, open_key(&n.path), false, above);
        let inside = if has_children { tree_inside(ui, open_key(&n.path), above) } else { None };
        let tip = keyword_tip(&n.path, has_children, false);
        let mut row = SideRow::new(id.clone(), "pin", n.name.clone()).count(Some(n.count)).depth(depth).tip(tip);
        if has_children {
            row = row.group(open, format!("keywordToggle:{}", n.path));
            branches.insert(id.clone());
        }
        paths.insert(id, n.path.clone());
        rows.push(row);
        if open && depth < MAX_DEPTH {
            flatten(ui, &n.children, depth + 1, rows, paths, branches, inside);
        }
    }
}

/// "By Keyword": the library's keyword tree with photo counts (`a|b|c` keywords nest). A click
/// shows the photos with the keyword (children included), the triangle opens a level, and the
/// context menu renames, merges or deletes the keyword across the library.
pub(super) fn keyword_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, nodes: &[KeywordNode]) {
    let chosen = app.session.filter.keyword.clone();
    let mut rows = Vec::new();
    let mut paths = HashMap::new();
    let mut branches = HashSet::new();
    flatten(ui, nodes, 0, &mut rows, &mut paths, &mut branches, None);
    // the chosen keyword's row, however its path is cased
    let selected = rows.iter_mut().find_map(|row| {
        let (path, chosen) = paths.get(&row.key).zip(chosen.as_deref())?;
        if !lightcraft_catalog::keywords::same(chosen, path) {
            return None;
        }
        row.tip = Some(keyword_tip(path, row.group, true));
        Some(row.key.clone())
    });
    let spec = SideSpec::new("keywords", crate::i18n::tr(SidebarSection::Keywords.title()), app.ui.show_counts).selected(selected.as_deref());
    let out = side_list(ui, spec, rows);
    if let Some(key) = out.focused_key.as_deref() {
        let target = paths
            .get(key)
            .filter(|_| branches.contains(key))
            .map(|path| super::FocusedFolder::Branch { kind: "keyword", key: path.clone(), open_id: open_key(path) })
            .unwrap_or(super::FocusedFolder::SectionLeaf(super::SidebarSection::Keywords));
        super::set_focused_folder(ui.ctx(), target);
    }
    let mut request = None;
    for event in &out.events {
        match event {
            SideEvent::Open { key, open } => {
                if let Some(path) = paths.get(key) {
                    // Alt-click opens or folds every keyword inside this one, and says so once for all of them
                    let all = ui.input(|i| i.modifiers.alt);
                    set_tree_open_with(ui, open_key(path), *open, all);
                }
            }
            SideEvent::Activate(key) => {
                let Some(path) = paths.get(key) else { continue };
                let sel = selected.as_deref() == Some(key.as_str());
                let v = if sel { serde_json::Value::Null } else { json!(path) };
                browse_all_photos(app, !sel);
                let _ = app.run("library.filter", json!({"keyword": v}));
            }
            SideEvent::Menu { key, at } => request = Some((key.clone(), MenuAt::Point(*at))),
        }
    }
    for row in &out.shown {
        refuse_photos(
            app,
            ui,
            row.rect,
            crate::i18n::tr("Add keywords in the Keyword List"),
            crate::i18n::tr("Give photos a keyword in the Keyword List (Window → Keywords, K): drop them on it there"),
        );
    }
    host_menu(ui, "keywords", crate::i18n::tr("Keyword"), out.response.as_ref(), request, |ui, key| {
        let Some(path) = paths.get(key) else { return };
        keyword_menu(app, ui, path);
    });
}

/// A keyword's context menu: give or take the keyword on the selected photos, and rename, merge or
/// delete it across the library.
fn keyword_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, path: &str) {
    let has_sel = app.session.active().is_some();
    if entry("keyword", crate::i18n::tr("Add to Selected Photos")).enabled(has_sel).show(ui) {
        let _ = app.run("photo.setMeta", json!({"addKeywords": [path]}));
    }
    if entry("keyword", crate::i18n::tr("Remove from Selected Photos")).enabled(has_sel).show(ui) {
        let _ = app.run("photo.setMeta", json!({"removeKeywords": [path]}));
    }
    rule(ui);
    if entry("keyword", crate::i18n::tr("Rename Keyword…")).show(ui) {
        app.ui.dialog = Some(crate::state::Dialog::RenameKeyword { from: path.to_string(), to: path.to_string() });
    }
    if entry("keyword", crate::i18n::tr("Merge into…")).show(ui) {
        app.ui.dialog = Some(crate::state::Dialog::MergeKeywords { from: vec![path.to_string()], into: String::new() });
    }
    if entry("keyword", crate::i18n::tr("Delete Keyword")).show(ui) {
        let _ = app.run("keyword.delete", json!({"keyword": path}));
    }
}

/// A keyword row's hover text, on one line like the row's name (a path holding line breaks must not
/// spill into a tall tooltip).
fn keyword_tip(path: &str, has_children: bool, selected: bool) -> String {
    let path = lightcraft_catalog::keywords::one_line(path).replace('|', " › ");
    if selected {
        crate::i18n::tr_format!("Stop showing only photos with {path}", path = path)
    } else if has_children {
        crate::i18n::tr_format!("Show photos with {path} (includes the keywords below it)", path = path)
    } else {
        crate::i18n::tr_format!("Show photos with {path}", path = path)
    }
}

#[cfg(test)]
mod tests {
    /// A sidebar keyword's hover text is on one line, as its name is painted (CodeRabbit on #2922).
    #[test]
    fn a_keyword_path_with_line_breaks_is_hovered_on_one_line() {
        let path = "Wedding|Bride\r\nGroom\u{2028}Guests\u{2029}Cake";
        for children in [false, true] {
            for selected in [false, true] {
                let tip = super::keyword_tip(path, children, selected);
                assert!(!tip.contains(['\r', '\n', '\u{2028}', '\u{2029}']), "{tip:?}");
            }
        }
    }
}
