use super::{AlbumId, LibrarySource, PhotoId, Result, Session, Value, bad};

/// `patch` merged onto `base`, refused when the rule set it sets has problems (`RuleSet::check_for`;
/// `owner` is the smart album the rules are for, so testing an album that leads back to it is a
/// problem too).
pub(super) fn merge_rules(
    base: &lightcraft_catalog::Filter,
    patch: &Value,
    c: &str,
    cat: &lightcraft_catalog::Catalog,
    owner: Option<AlbumId>,
) -> Result<lightcraft_catalog::Filter> {
    let f = crate::cmd::filters::command_filter(c, patch, Some(base))?;
    // only rules this change sets are checked: one that stopped checking since (its album was
    // deleted) doesn't block editing the album's other settings
    let sets_rules = patch.get("ruleSet").is_some_and(|r| !r.is_null());
    let mut problems = f.rule_set.as_ref().filter(|_| sets_rules).map(|r| r.check_for(cat, owner)).unwrap_or_default();
    // and a loop through the album field the change sets
    if patch.get("album").is_some_and(|a| !a.is_null()) {
        problems.extend(cat.album_filter_problem(&f, owner));
    }
    if !problems.is_empty() {
        return Err(bad(c, problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")));
    }
    Ok(f)
}

/// Why a smart album called `name` with `rules` can't be in folder `parent`: its rules lead to
/// that folder or one around it (the view of a folder, saved inside it), so it would be one of
/// the albums it asks about. `None` when it can.
pub(super) fn smart_loop_in(cat: &lightcraft_catalog::Catalog, name: &str, rules: &lightcraft_catalog::Filter, parent: AlbumId) -> Option<String> {
    cat.smart_album_would_loop_in(rules, parent).then(|| {
        let folder = cat.album(parent).map(|f| f.name.as_str()).unwrap_or_default();
        format!("smart album “{name}” would include itself in folder “{folder}”: its rules show that folder or one around it. Put it outside them")
    })
}

/// [`smart_loop_in`] for album or folder `id` on its way into `parent` (`None`: the top level,
/// where nothing loops): the first smart album among what moves that would include itself.
pub(super) fn moved_loop_in(cat: &lightcraft_catalog::Catalog, id: AlbumId, parent: Option<AlbumId>) -> Option<String> {
    let parent = parent?;
    let looping = cat.album(cat.album_move_would_loop(id, parent)?)?;
    smart_loop_in(cat, &looping.name, looping.smart.as_deref()?, parent)
}

/// Whether `path` lies above a disk: some of its `ids` photos are on a disk (not the startup
/// disk) that the folder does not lie in. Such a folder (`/Volumes`, `/mnt`…) is not a folder of
/// one disk but a way to reach several.
pub(crate) fn covers_other_disks(s: &Session, path: &str, ids: &[PhotoId]) -> bool {
    ids.iter()
        .filter_map(|id| s.catalog.photo(*id))
        .filter_map(|p| lightcraft_catalog::folders::volume_of(p))
        .any(|v| v != "/" && !lightcraft_catalog::query::folder_within(path, &v))
}

/// The current view (source + filter) as smart-album rules. Viewing a smart album starts from
/// its rules with the filter bar's settings on top; refused when one search can't ask for both searches.
pub(super) fn view_rules(s: &Session, c: &str) -> Result<lightcraft_catalog::Filter> {
    use lightcraft_catalog::Filter;
    let smart = match s.source {
        LibrarySource::Album(a) => s.catalog.album(a).and_then(|a| a.smart.as_deref().cloned()),
        _ => None,
    };
    let mut rules = match smart {
        Some(base) => {
            // Exactly or at most zero selects only zero. Keep the album's saved rating
            // and represent an impossible intersection explicitly instead of widening the view.
            let no_match =
                s.filter.rating == 0 && s.filter.rating_filters() && base.rating > 0 && base.rating_op != lightcraft_catalog::RatingOp::AtMost;
            // overlay the fields the filter bar changed
            let cur = serde_json::to_value(&s.filter).unwrap_or_default();
            let def = serde_json::to_value(Filter::default()).unwrap_or_default();
            let mut patch = serde_json::Map::new();
            if let (Some(c), Some(d)) = (cur.as_object(), def.as_object()) {
                for (k, v) in c {
                    if no_match && matches!(k.as_str(), "rating" | "ratingOp") {
                        continue;
                    }
                    if d.get(k) != Some(v) {
                        patch.insert(k.clone(), v.clone());
                    }
                }
            }
            // the rating rule is its stars and operator together: "= no stars" (the unrated
            // photos) has the default stars, which alone would leave the album's own with "="
            if !no_match && s.filter.rating_filters() {
                patch.insert("rating".into(), cur["rating"].clone());
                patch.insert("ratingOp".into(), cur["ratingOp"].clone());
            }
            // the view as it is: a rule that no longer checks (its album was deleted) just matches
            // nothing there, and mustn't cost the filter bar's settings
            let album_missing = base.missing.clone();
            let album_kind = base.kind;
            let album_keyword = base.keyword.clone();
            // Lists replace each other in the merge below, so two rule groups are joined after it.
            let bar_rules = if base.rule_set.is_some() { patch.remove("ruleSet").and(s.filter.rule_set.clone()) } else { None };
            // The view shows what matches the album's own search as well as the bar's.
            let Some(search) = lightcraft_catalog::query::join_searches(&[base.text.clone(), s.filter.text.clone()]) else {
                let (own, bar) = (&base.text, &s.filter.text);
                return Err(bad(
                    c,
                    format!("the album's search ({own}) and the filter bar's ({bar}) each have an unclosed quote, so one search can't hold both"),
                ));
            };
            // Both filters are stored state. Either can contain a missing field
            // that a new command in this version wouldn't accept.
            let value = crate::cmd::filters::merged_filter_value(&base, &Value::Object(patch));
            let mut saved: Filter = serde_json::from_value(value).unwrap_or(base);
            if let Some(rules) = saved.rule_set.as_mut() {
                rules.upgrade();
            }
            saved.text = search;
            saved.only_none |= no_match;
            // These fields each hold one value. If the bar chose another, the album's own
            // condition must still match alongside the whole rule group, as it does in the view.
            use lightcraft_catalog::rules::{Match, Rule, RuleSet};
            let mut required = Vec::new();
            if let Some(mut bar) = bar_rules {
                bar.upgrade();
                if bar.rules.is_empty() {
                    saved.only_none |= bar.mode == Match::Any;
                } else if !saved.rule_set.as_ref().is_some_and(|own| holds_group(own, &bar)) {
                    required.push(Rule::Group { group: bar });
                }
            }
            if let Some(own) = album_missing
                && saved.missing.as_deref() != Some(own.as_str())
                && saved.missing.is_some()
            {
                required.push(Rule::Field { field: "missing".into(), op: "is".into(), value: Value::String(own) });
            }
            if let Some(kind) = album_kind
                && saved.kind.is_some_and(|other| other != kind)
            {
                required.push(Rule::Field { field: "kind".into(), op: "is".into(), value: serde_json::json!(kind) });
            }
            // (not as a `keyword:` search, which also finds synonyms)
            if let Some(own) = album_keyword
                && saved.keyword.as_ref().is_some_and(|other| *other != own)
            {
                required.push(Rule::Field { field: "keywords".into(), op: "isUnder".into(), value: Value::String(own) });
            }
            if !required.is_empty() {
                if let Some(existing) = saved.rule_set.take() {
                    if existing.rules.is_empty() {
                        // Empty sets are valid only at the top level. All and None
                        // match everything there, while Any matches nothing.
                        saved.only_none |= existing.mode == Match::Any;
                    } else {
                        required.insert(0, Rule::Group { group: existing });
                    }
                }
                saved.rule_set = Some(RuleSet { mode: Match::All, rules: required });
            }
            saved
        }
        None => {
            let mut f = s.source.to_filter(&s.filter, &s.catalog);
            f.deleted = false;
            if s.source == LibrarySource::LibraryFolder {
                f.library_folder = s.library_folder.clone();
            }
            f
        }
    };
    // a view of a smart album limited to an album that is gone is saved without that limit
    if rules.album.is_some_and(|a| s.catalog.album(a).is_none()) {
        rules.album = None;
    }
    Ok(rules)
}

/// Whether everything `own` matches also matches `group`, because it is that group or requires it.
fn holds_group(own: &lightcraft_catalog::rules::RuleSet, group: &lightcraft_catalog::rules::RuleSet) -> bool {
    use lightcraft_catalog::rules::{Match, Rule};
    own == group || own.mode == Match::All && own.rules.iter().any(|r| matches!(r, Rule::Group { group: g } if holds_group(g, group)))
}

impl Session {
    /// The current view (source + filter) as smart-album rules, or why it can't be saved as them (see `album.createSmart`).
    pub fn view_rules(&self) -> Result<lightcraft_catalog::Filter> {
        view_rules(self, "album.createSmart")
    }
}
