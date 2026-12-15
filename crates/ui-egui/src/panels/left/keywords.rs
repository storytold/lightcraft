use std::collections::HashMap;

use super::albums::refuse_photos;
use super::dates::browse_all_photos;
use super::rows::{
    MAX_DEPTH, MenuAt, Said, SideEvent, SideRow, SideSpec, entry, host_menu, keep_tree_open_alive, rule, set_tree_open_with, side_list, tree_inside,
    tree_open,
};
use super::{KeywordNode, LightcraftApp, json};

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
/// row's key back to its keyword, and `open_keys` records every parent row's open-state key so
/// cache hits can keep their egui temp entries alive.
fn flatten(
    ui: &egui::Ui,
    nodes: &[KeywordNode],
    depth: usize,
    rows: &mut Vec<SideRow>,
    paths: &mut HashMap<String, String>,
    open_keys: &mut Vec<egui::Id>,
    above: Option<Said>,
) {
    for n in nodes {
        let id = row_id(&n.path);
        let has_children = !n.children.is_empty();
        let key = open_key(&n.path);
        if has_children {
            open_keys.push(key);
        }
        let open = has_children && tree_open(ui, key, false, above);
        let inside = if has_children { tree_inside(ui, key, above) } else { None };
        let tip = keyword_tip(&n.path, has_children);
        let mut row = SideRow::new(id.clone(), "pin", n.name.clone()).count(Some(n.count)).depth(depth).tip(tip);
        if has_children {
            row = row.group(open, format!("keywordToggle:{}", n.path));
        }
        paths.insert(id, n.path.clone());
        rows.push(row);
        if open && depth < MAX_DEPTH {
            flatten(ui, &n.children, depth + 1, rows, paths, open_keys, inside);
        }
    }
}

/// "Keywords": the library's keyword tree with photo counts (`a|b|c` keywords nest). A click
/// filters the grid by the keyword (children included), the triangle opens a level, and the
/// context menu renames, merges or deletes the keyword across the library.
pub(super) fn keyword_rows(app: &mut LightcraftApp, ui: &mut egui::Ui, tree: &std::sync::Arc<Vec<KeywordNode>>) {
    let chosen = app.session.filter.keyword.clone();
    // the flattened rows change only when the tree or an open level changes, not every frame. One
    // slot keyed by the tree pointer, retaining the Arc so a freed tree's address cannot be reused
    // (ABA) and the slot never grows without bound.
    let epoch = super::rows::open_epoch(ui);
    let mkey = egui::Id::NULL.with(("kw-flatten",));
    type Flat =
        (u64, std::sync::Arc<Vec<KeywordNode>>, std::sync::Arc<Vec<SideRow>>, std::sync::Arc<HashMap<String, String>>, std::sync::Arc<Vec<egui::Id>>);
    let (rows, paths) = match ui.data(|d| d.get_temp::<Flat>(mkey)) {
        Some((e, arc, rows, paths, open_keys)) if e == epoch && std::sync::Arc::ptr_eq(&arc, tree) => {
            keep_tree_open_alive(ui, &open_keys);
            (rows, paths)
        }
        _ => {
            let mut rows = Vec::new();
            let mut paths = HashMap::new();
            let mut open_keys = Vec::new();
            flatten(ui, tree, 0, &mut rows, &mut paths, &mut open_keys, None);
            let rows = std::sync::Arc::new(rows);
            let paths = std::sync::Arc::new(paths);
            let open_keys = std::sync::Arc::new(open_keys);
            ui.data_mut(|d| {
                d.insert_temp(mkey, (epoch, std::sync::Arc::clone(tree), std::sync::Arc::clone(&rows), std::sync::Arc::clone(&paths), open_keys))
            });
            (rows, paths)
        }
    };
    let rows: Vec<SideRow> = rows.as_ref().clone();
    // the chosen keyword's row, however its path is cased
    let selected = rows
        .iter()
        .find(|row| paths.get(&row.key).zip(chosen.as_deref()).is_some_and(|(path, k)| k.eq_ignore_ascii_case(path)))
        .map(|row| row.key.clone());
    let spec = SideSpec::new("keywords", crate::i18n::tr("Keywords"), app.ui.show_counts).selected(selected.as_deref());
    let out = side_list(ui, spec, rows);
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
fn keyword_tip(path: &str, has_children: bool) -> String {
    let path = lightcraft_catalog::keywords::one_line(path);
    if has_children { format!("{path} (includes the keywords below it)") } else { path.into_owned() }
}

#[cfg(test)]
mod tests {
    /// A sidebar keyword's hover text is on one line, as its name is painted (CodeRabbit on #2922).
    #[test]
    fn a_keyword_path_with_line_breaks_is_hovered_on_one_line() {
        let path = "Wedding|Bride\r\nGroom\u{2028}Guests\u{2029}Cake";
        for children in [false, true] {
            let tip = super::keyword_tip(path, children);
            assert!(!tip.contains(['\r', '\n', '\u{2028}', '\u{2029}']), "{tip:?}");
        }
    }
}
