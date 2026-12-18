//! Library view state: what the grid shows and what is selected.

use lightcraft_catalog::{AlbumId, Catalog, Filter, PhotoId, SortKey};
use serde::{Deserialize, Serialize};

/// The "My Photos" source in the left panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "camelCase")]
pub enum LibrarySource {
    #[default]
    All,
    /// Imported in the last import session (we treat "recent" as the latest import date).
    RecentlyAdded,
    Album(AlbumId),
    RecentlyDeleted,
    /// Photos with picks.
    Picks,
    /// A folder on disk ([`crate::Session::browse`]): its files, added to the library or not.
    Folder,
    /// Photos whose original file can't be found (`library.missing`).
    Missing,
    /// A folder the library's photos were imported from ([`crate::Session::library_folder`]),
    /// and the folders inside it (`library.folders`).
    LibraryFolder,
}

/// The folder a [`LibrarySource::Folder`] view shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Browse {
    pub path: String,
    pub subfolders: bool,
}

/// How far back Recently Added reaches from the latest import.
pub const RECENT_DAYS: i64 = 30;

impl LibrarySource {
    /// The date the grid's headings (and `library.groups`) go by in this source when the view is sorted by `sort`; `None` = no headings.
    pub fn group_key(&self, sort: SortKey) -> Option<SortKey> {
        match self {
            LibrarySource::RecentlyDeleted => None,
            // always listed by import, whatever the sort
            LibrarySource::RecentlyAdded => Some(SortKey::ImportDate),
            _ => Some(sort),
        }
    }

    pub fn to_filter(&self, f: &Filter, cat: &Catalog) -> Filter {
        let mut f = f.clone();
        match self {
            LibrarySource::All => {}
            // everything imported in the 30 days up to the latest import (by import, newest first)
            LibrarySource::RecentlyAdded => {
                let latest = cat.photos().filter(|p| p.in_library()).map(|p| p.imported.clone()).max().unwrap_or_default();
                let from = lightcraft_catalog::stacks::iso_seconds(&latest)
                    .map(|s| lightcraft_catalog::dates::civil(s - RECENT_DAYS * 86_400))
                    .unwrap_or_else(|| latest.get(..10).unwrap_or("").to_string());
                f.imported_from = Some(from);
            }
            LibrarySource::Album(a) => f.album = Some(*a),
            LibrarySource::RecentlyDeleted => f.deleted = true,
            LibrarySource::Picks => f.flag = Some(lightcraft_catalog::Flag::Pick),
            // the folder itself is filled in by the session (it holds the path)
            LibrarySource::Folder | LibrarySource::Missing | LibrarySource::LibraryFolder => {}
        }
        f
    }

    pub fn label(&self, cat: &Catalog) -> String {
        match self {
            LibrarySource::All => "All Photos".into(),
            LibrarySource::RecentlyAdded => "Recently Added".into(),
            LibrarySource::Album(a) => cat.album(*a).map(|a| a.name.clone()).unwrap_or_else(|| "Album".into()),
            LibrarySource::RecentlyDeleted => "Recently Deleted".into(),
            LibrarySource::Picks => "Picks".into(),
            LibrarySource::Folder => "Folder".into(),
            LibrarySource::LibraryFolder => "Folder".into(),
            LibrarySource::Missing => "Missing Photos".into(),
        }
    }
}

/// Selected photos (ordered) and the active (most-selected) one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub ids: Vec<PhotoId>,
    pub active: Option<PhotoId>,
}

/// How a photo relates to the selection: what every view draws (grid cell, filmstrip cell…).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionState {
    NotSelected,
    /// Selected, but not the photo the loupe and panels act on.
    Selected,
    /// The most-selected photo.
    Active,
}

impl Selection {
    /// What views draw for `id`: active, selected or neither (one answer for grid, filmstrip, …).
    pub fn state_of(&self, id: PhotoId) -> SelectionState {
        if self.active == Some(id) {
            SelectionState::Active
        } else if self.contains(id) {
            SelectionState::Selected
        } else {
            SelectionState::NotSelected
        }
    }
    pub fn single(id: PhotoId) -> Selection {
        Selection { ids: vec![id], active: Some(id) }
    }
    pub fn contains(&self, id: PhotoId) -> bool {
        self.ids.contains(&id)
    }
    pub fn toggle(&mut self, id: PhotoId) {
        if let Some(i) = self.ids.iter().position(|x| *x == id) {
            self.ids.remove(i);
            if self.active == Some(id) {
                self.active = self.ids.last().copied();
            }
        } else {
            self.ids.push(id);
            self.active = Some(id);
        }
    }
    /// Shift-click: select the range between the active photo and `id` in `order`.
    pub fn extend_to(&mut self, id: PhotoId, order: &[PhotoId]) {
        let anchor = self.active.unwrap_or(id);
        let (Some(a), Some(b)) = (order.iter().position(|x| *x == anchor), order.iter().position(|x| *x == id)) else {
            *self = Selection::single(id);
            return;
        };
        let (lo, hi) = (a.min(b), a.max(b));
        let mut selected: std::collections::HashSet<_> = self.ids.iter().copied().collect();
        for x in &order[lo..=hi] {
            if selected.insert(*x) {
                self.ids.push(*x);
            }
        }
        self.active = Some(id);
    }
}

/// One active filter, shown as a removable chip above the grid.
#[derive(Clone, Debug, PartialEq)]
pub struct FilterChip {
    pub label: String,
    /// `library.filter` patch that clears just this filter.
    pub clear: serde_json::Value,
}

/// A chip for each of several people, so one of them can be taken out: its label, and the patch that leaves the others.
/// A folder of people can hold many, and then one chip names the first few and clears them all.
fn people_chips(f: &Filter) -> Vec<(String, serde_json::Value)> {
    if f.people.len() > MOST_PEOPLE_CHIPS {
        return several_people(f).into_iter().collect();
    }
    let chip = |(i, name): (usize, &String)| {
        let others: Vec<&String> = f.people.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, n)| n).collect();
        let before = match (i, f.people_all) {
            (0, _) => "Person:",
            (_, true) => "and",
            (_, false) => "or",
        };
        (format!("{before} {name}"), serde_json::json!({"people": others}))
    };
    f.people.iter().enumerate().map(chip).collect()
}

/// The chips for every constraint in the filter bar / search / sidebar (not the source itself).
pub fn filter_chips(f: &Filter, cat: &Catalog) -> Vec<FilterChip> {
    use lightcraft_catalog::{MediaKind, RatingOp};
    use serde_json::{Value::Null, json};
    let mut v = Vec::new();
    let mut add = |label: String, clear: serde_json::Value| v.push(FilterChip { label, clear });
    if !f.text.trim().is_empty() {
        add(format!("Search: “{}”", f.text.trim()), json!({"text": ""}));
    }
    if f.rating_filters() {
        let op = match f.rating_op {
            RatingOp::AtLeast => "≥",
            RatingOp::Exactly => "=",
            RatingOp::AtMost => "≤",
        };
        // "= 0" and "≤ 0" are the unrated photos; clearing the chip takes the operator back too
        let label = if f.rating == 0 { "Unrated".to_string() } else { format!("Rating {op} {}★", f.rating) };
        add(label, json!({"rating": 0, "ratingOp": "atLeast"}));
    }
    if let Some(shown) = f.flags_shown() {
        let name = |fl: &lightcraft_catalog::Flag| format!("{fl:?}").to_lowercase();
        let or = |fls: &[lightcraft_catalog::Flag]| fls.iter().map(name).collect::<Vec<_>>().join(" or ");
        // empty: `flag` and `flags` exclude each other, so name both constraints
        let names = if shown.is_empty() {
            // parenthesised when plural, so "pick and reject or none" cannot read as "(pick and reject) or none"
            let plural = if f.flags.len() > 1 { format!("({})", or(&f.flags)) } else { or(&f.flags) };
            format!("{} and {plural}", f.flag.as_ref().map(name).unwrap_or_default())
        } else {
            or(&shown)
        };
        add(format!("Flag: {names}"), json!({"flag": Null, "flags": []}));
    }
    if let Some(shown) = f.labels_shown() {
        // the colours, then "No label" when the photos without one pass too
        let or = |ls: &[lightcraft_catalog::ColorLabel], none: bool| {
            ls.iter().map(|l| cat.label_name(*l)).chain(none.then(|| "No label".to_string())).collect::<Vec<_>>().join(" or ")
        };
        // empty and no unlabeled photos: `label` and `labels` exclude each other, so name both constraints
        let names = if shown.is_empty() && !f.unlabeled_shown() {
            // parenthesised when plural, so "Red and Yellow or Green" cannot read as "(Red and Yellow) or Green"
            let plural =
                if f.labels.len() + usize::from(f.unlabeled) > 1 { format!("({})", or(&f.labels, f.unlabeled)) } else { or(&f.labels, f.unlabeled) };
            format!("{} and {plural}", f.label.map(|l| cat.label_name(l)).unwrap_or_default())
        } else {
            or(&shown, f.unlabeled_shown())
        };
        add(format!("Label: {names}"), json!({"label": Null, "labels": [], "unlabeled": false}));
    }
    if let Some(k) = f.kind {
        let n = match k {
            MediaKind::Image => "Photos",
            MediaKind::Raw => "Raw",
            MediaKind::Video => "Videos",
        };
        add(format!("Type: {n}"), json!({"kind": Null}));
    }
    if let Some(m) = &f.merged {
        let n = match m.as_str() {
            "hdr" => "HDR",
            "panorama" => "Panoramas",
            "hdrPanorama" => "HDR panoramas",
            _ => "Merged",
        };
        add(format!("Type: {n}"), json!({"merged": Null}));
    }
    if let Some(e) = f.edited {
        add(if e { "Edited".into() } else { "Unedited".into() }, json!({"edited": Null}));
    }
    if let Some(c) = f.virtual_copy {
        add(if c { "Virtual copies".into() } else { "Originals".into() }, json!({"virtualCopy": Null}));
    }
    if let Some(field) = &f.missing
        && let Some(label) = lightcraft_catalog::rules::choice_label("missing", field)
    {
        add(format!("Missing {label}"), json!({"missing": Null}));
    }
    for (name, key, val) in
        [("Camera", "camera", &f.camera), ("Lens", "lens", &f.lens), ("Keyword", "keyword", &f.keyword), ("Person", "person", &f.person)]
    {
        if let Some(x) = val {
            add(format!("{name}: {x}"), json!({key: Null}));
        }
    }
    people_chips(f).into_iter().for_each(|(label, clear)| add(label, clear));
    if let Some(d) = &f.date {
        add(format!("Date: {}", date_label(d)), json!({"date": Null}));
    }
    if let Some(d) = f.library_folder.as_deref().filter(|d| !d.trim().is_empty()) {
        // the last two names, so two folders called "Pictures" are told apart
        let name = lightcraft_catalog::folders::folder_label(d);
        add(format!("Folder: {name}"), json!({"libraryFolder": Null}));
    }
    if let Some(d) = &f.imported {
        add(format!("Imported: {}", date_label(d)), json!({"imported": Null}));
    }
    match (&f.date_from, &f.date_to) {
        (Some(a), Some(b)) => add(format!("Captured {a} – {b}"), json!({"dateFrom": Null, "dateTo": Null})),
        (Some(a), None) => add(format!("Captured from {a}"), json!({"dateFrom": Null})),
        (None, Some(b)) => add(format!("Captured until {b}"), json!({"dateTo": Null})),
        _ => {}
    }
    if let Some(rs) = f.rule_set.as_ref().filter(|r| !r.rules.is_empty()) {
        add(format!("Rules: {}", rs.describe_with(cat)), json!({"ruleSet": Null}));
    }
    if f.only_none || !f.only.is_empty() {
        let n = if f.only_none { 0 } else { f.only.len() };
        add(format!("Only {n} photos"), json!({"only": [], "onlyNone": false}));
    }
    v
}

/// The chip of a filter by several people, and what clears it.
fn several_people(f: &Filter) -> Option<(String, serde_json::Value)> {
    let names = people_in_short(&f.people, if f.people_all { " and " } else { " or " });
    (!f.people.is_empty()).then(|| (format!("People: {names}"), serde_json::json!({"people": [], "peopleAll": false})))
}

/// The most people a filter shows a chip each for.
const MOST_PEOPLE_CHIPS: usize = 4;

/// `names` joined for a filter chip: the first few, then how many more (a folder of people can hold many).
pub fn people_in_short(names: &[String], joiner: &str) -> String {
    const SHOWN: usize = MOST_PEOPLE_CHIPS;
    let first = names.iter().take(SHOWN).map(String::as_str).collect::<Vec<_>>().join(joiner);
    if names.len() > SHOWN { format!("{first} +{}", names.len() - SHOWN) } else { first }
}

/// `2026-01-16` → "January 16, 2026"; `2026-01` → "January 2026"; anything else as is.
fn date_label(d: &str) -> String {
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let parts: Vec<&str> = d.split('-').collect();
    let month = parts.get(1).and_then(|m| m.parse::<usize>().ok()).filter(|m| (1..=12).contains(m)).map(|m| MONTHS[m - 1]);
    match (parts.as_slice(), month) {
        ([y, _, day], Some(m)) => format!("{m} {}, {y}", day.trim_start_matches('0')),
        ([y, _], Some(m)) => format!("{m} {y}"),
        _ => d.to_string(),
    }
}

#[cfg(test)]
mod selection_state_tests {
    use super::*;
    use lightcraft_catalog::PhotoId;

    #[test]
    fn select_all_marks_the_others_selected_and_one_active() {
        let ids: Vec<PhotoId> = (1..=3).map(PhotoId).collect();
        let s = Selection { ids: ids.clone(), active: Some(ids[0]) };
        assert_eq!(s.state_of(ids[0]), SelectionState::Active);
        assert_eq!(s.state_of(ids[1]), SelectionState::Selected);
        assert_eq!(s.state_of(PhotoId(9)), SelectionState::NotSelected);
    }
}
