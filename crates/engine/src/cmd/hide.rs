//! Hiding photos for a while (`photo.hide`, `library.showHidden`): they leave every view until they are shown again,
//! another library is opened or the app restarts. What is hidden is written neither to the library nor to sidecars, so it
//! is no undo step either. Nor does the photo the selection moves on from get an automatic version, as it does whenever
//! another photo is chosen: it gets that one the next time it is left.

use std::collections::HashSet;

use lightcraft_catalog::PhotoId;
use serde_json::{Value, json};

use super::library::select_after_deletion;
use super::{CommandSpec, always, bad, cmd, has_selection};
use crate::{FilterChip, Session};

/// Whether there is something to show again (the command's `enabled`).
fn any_hidden(s: &Session) -> std::result::Result<(), String> {
    if s.hidden.is_empty() { Err("no photos are hidden".into()) } else { Ok(()) }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.hide",
                "Hide Until Restart",
                ["Photo"],
                None,
                "{ids?} — takes photos out of every view until `library.showHidden`, another library or a restart; what is hidden is not saved, and it is no undo step. A collapsed stack that is selected goes whole → {hidden: how many are now, count}",
                has_selection,
                |s, p| {
                    let named = ["ids", "id"].iter().any(|key| p.get(key).is_some_and(|v| !v.is_null()));
                    let ids = if named { s.targets(p)? } else { s.selected_with_stacks() };
                    if ids.is_empty() || ids.iter().any(|id| s.catalog.photo(*id).is_none()) {
                        return Err(bad("photo.hide", "no such photo"));
                    }
                    // (the view first, then an open slider drag ends, as its own step on the photo it is on)
                    let before = s.visible_shared().1;
                    s.end_interaction()?;
                    let ids: HashSet<PhotoId> = ids.into_iter().collect();
                    s.skip_auto_version = true;
                    s.hidden.extend(&ids);
                    s.visible_key = None;
                    if s.selection.active.is_some_and(|id| ids.contains(&id)) {
                        select_after_deletion(s, &before);
                        if s.active().is_none() {
                            // the drag's preview had taken the photo out of the view already: it has no place to go on from
                            s.keep_active_in_view();
                        }
                    } else {
                        // (the active photo stays, also one that was opened from outside the view)
                        s.selection.ids.retain(|id| !ids.contains(id));
                    }
                    Ok(json!({"hidden": s.hidden.len(), "count": s.visible().len()}))
                }
            )
        },
        cmd!(
            "library.showHidden",
            "Show Hidden Photos",
            ["View"],
            None,
            "{} — brings back what `photo.hide` took out of the views → {shown, count}",
            any_hidden,
            |s, _| {
                let shown = s.hidden.len();
                s.hidden.clear();
                s.visible_key = None;
                Ok(json!({"shown": shown, "count": s.visible().len()}))
            }
        ),
        cmd!(read "library.hidden", "Hidden Photos", [], None, "{} → {ids, inView: how many of them the view would show}", always, |s, _| {
            let in_view = s.hidden_in_view();
            let mut ids: Vec<u64> = s.hidden.iter().map(|id| id.0).collect();
            ids.sort_unstable();
            Ok(json!({"ids": ids, "inView": in_view}))
        }),
    ]
}

impl Session {
    /// How many photos the view would show if they weren't hidden (`photo.hide`).
    pub fn hidden_in_view(&mut self) -> usize {
        self.visible();
        self.left_out()
    }

    /// [`Session::hidden_in_view`] as [`Session::visible`] last worked the view out.
    fn left_out(&self) -> usize {
        if self.narrow.is_some() { self.hidden_narrowed } else { self.hidden_here.len() }
    }

    /// Whether photo `id` is hidden (`photo.hide`).
    pub fn is_hidden(&self, id: PhotoId) -> bool {
        self.hidden.contains(&id)
    }

    /// Everything that keeps photos out of the view, as chips: the filters, then the hidden photos
    /// ([`FilterChip::hidden`]) as [`Session::visible`] last counted them.
    pub fn view_chips(&self) -> Vec<FilterChip> {
        let hidden = self.left_out();
        let mut chips = crate::filter_chips(&self.filter, &self.catalog);
        if hidden > 0 {
            chips.push(FilterChip { label: format!("{hidden} hidden"), clear: json!({"hidden": hidden}) });
        }
        chips
    }

    /// Take the hidden photos out of `visible`, the view's photos, and keep which they were.
    pub(crate) fn leave_out_hidden(&mut self, visible: &mut Vec<PhotoId>) {
        self.hidden_here.clear();
        if !self.hidden.is_empty() {
            self.hidden_here = visible.extract_if(.., |id| self.hidden.contains(id)).collect();
        }
    }
}

impl FilterChip {
    /// How many hidden photos (`photo.hide`) this chip stands for: `library.showHidden` takes it away, not a
    /// `library.filter` patch. `None` for a filter's chip.
    pub fn hidden(&self) -> Option<u64> {
        self.clear.get("hidden").and_then(Value::as_u64)
    }
}

#[cfg(test)]
mod tests {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    use serde_json::json;

    use crate::Session;

    fn session() -> Session {
        let mut s = Session::new();
        for id in 1..=5 {
            let name = format!("{id}.jpg");
            let photo = Photo::new(PhotoId(id), Source::File { path: format!("/hide/{name}") }, &name, "JPEG", 40, 30, "2026-10-23");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
        s
    }

    fn shown(s: &mut Session) -> Vec<u64> {
        s.visible().iter().map(|id| id.0).collect()
    }

    /// Hidden photos leave the view and the next one is selected; a filter, an edit and undo don't bring them back;
    /// the library itself doesn't change.
    #[test]
    fn hidden_photos_stay_out_of_the_view_until_shown() {
        let mut s = session();
        let (revision, steps) = (s.catalog.revision, s.undo.len());
        s.execute("library.select", &json!({"ids": [2, 3], "active": 2})).unwrap();
        s.execute("photo.hide", &json!({})).unwrap();
        assert_eq!(shown(&mut s), [1, 4, 5]);
        assert_eq!(s.active(), Some(PhotoId(4)), "culling goes on with the next photo");
        assert_eq!((s.catalog.revision, s.undo.len()), (revision, steps), "nothing is written");
        s.execute("photo.rate", &json!({"ids": [2, 4], "rating": 5})).unwrap();
        assert_eq!(shown(&mut s), [1, 4, 5], "an edit of a hidden photo doesn't show it");
        s.execute("library.filter", &json!({"rating": 5})).unwrap();
        assert_eq!((shown(&mut s), s.hidden_in_view()), (vec![4], 1), "only what the filter would show counts as hidden here");
        s.execute("library.clearFilter", &json!({})).unwrap();
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!((shown(&mut s), s.hidden_in_view()), (vec![1, 4, 5], 2));
        assert!(!s.view_matches(PhotoId(2)));
        s.execute("library.showHidden", &json!({})).unwrap();
        assert_eq!((shown(&mut s), s.hidden_in_view()), (vec![1, 2, 3, 4, 5], 0));
        assert!(s.view_chips().is_empty());
    }

    /// A collapsed stack is one photo to the person: it goes whole. Of an open one only the chosen photo goes.
    #[test]
    fn a_collapsed_stack_is_hidden_whole() {
        for (collapsed, left) in [(true, vec![1, 5]), (false, vec![1, 3, 4, 5])] {
            let mut s = session();
            s.execute("library.select", &json!({"ids": [2]})).unwrap();
            s.execute("stack.group", &json!({"ids": [2, 3, 4], "top": 2, "collapsed": collapsed})).unwrap();
            s.execute("photo.hide", &json!({})).unwrap();
            assert_eq!(shown(&mut s), left, "collapsed: {collapsed}");
        }
    }

    /// The count follows the Map's narrowing, also when only the narrowing changes.
    #[test]
    fn the_count_is_of_the_narrowed_view() {
        let mut s = session();
        s.execute("photo.rate", &json!({"ids": [1, 2], "rating": 5})).unwrap();
        s.execute("photo.hide", &json!({"ids": [2, 3, 4]})).unwrap();
        let rated = |n: u8| serde_json::from_value(json!({"rules": [{"field": "rating", "op": "is", "value": n}]})).unwrap();
        for (narrow, left, hidden) in [(None, vec![1, 5], 3), (Some(rated(5)), vec![1], 1), (Some(rated(3)), vec![], 0), (None, vec![1, 5], 3)] {
            s.narrow = narrow;
            assert_eq!((shown(&mut s), s.hidden_in_view()), (left, hidden));
            assert_eq!(s.view_chips().iter().find_map(crate::FilterChip::hidden).unwrap_or(0), hidden as u64);
        }
    }

    /// The mask and the spot chosen on the photo that leaves aren't the next photo's: a command for "the active mask"
    /// would change another photo's. They stay while the active photo does.
    #[test]
    fn the_next_photo_does_not_take_over_the_mask_chosen_on_the_one_that_left() {
        for leave in ["photo.hide", "photo.delete"] {
            let mut s = session();
            for id in [3, 2] {
                s.execute("library.select", &json!({"ids": [id]})).unwrap();
                s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
            }
            let chosen = s.active_mask;
            assert!(chosen.is_some());
            s.execute(leave, &json!({"ids": [5]})).unwrap();
            assert_eq!((s.active(), s.active_mask), (Some(PhotoId(2)), chosen), "{leave} of another photo");
            s.execute(leave, &json!({})).unwrap();
            assert_eq!((s.active(), s.active_mask, s.active_spot), (Some(PhotoId(3)), None, None), "{leave}");
        }
    }

    /// A photo opened from outside the filter stays active, with its mask, when another one is hidden, also twice: the
    /// next rating is its own.
    #[test]
    fn hiding_another_photo_keeps_an_active_one_the_filter_leaves_out() {
        let mut s = session();
        s.execute("photo.rate", &json!({"ids": [2, 3], "rating": 5})).unwrap();
        s.execute("library.filter", &json!({"rating": 5})).unwrap();
        s.execute("library.select", &json!({"ids": [1, 3], "active": 1})).unwrap();
        s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
        let mask = s.active_mask;
        assert!(mask.is_some());
        for _ in 0..2 {
            s.execute("photo.hide", &json!({"ids": [3]})).unwrap();
            assert_eq!(shown(&mut s), [2]);
            assert_eq!((s.active(), s.active_mask), (Some(PhotoId(1)), mask));
            assert_eq!(s.selection.ids, [PhotoId(1)], "only the hidden one leaves the selection");
        }
        s.execute("photo.rate", &json!({"rating": 3})).unwrap();
        let rating = |id| s.catalog.photo(PhotoId(id)).unwrap().rating;
        assert_eq!([rating(1), rating(2)], [3, 5]);
    }

    /// Hiding an edited photo writes nothing to its library, not even the automatic version that leaving it makes. That
    /// one comes when the photo is left after it was shown again.
    #[test]
    fn hiding_an_edited_photo_writes_nothing_to_the_library() {
        let dir = crate::tests::TestDir::new("hide-writes-nothing");
        let mut s = Session::new();
        s.open_library(dir.join("library"), false).unwrap();
        let demo = session();
        for photo in demo.catalog.photos() {
            s.catalog.apply(Op::AddPhoto { photo: Box::new((**photo).clone()) }).unwrap();
        }
        s.execute("library.select", &json!({"ids": [2]})).unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();
        let written = |s: &Session| (s.catalog.revision, s.pending_log.len(), s.library.as_ref().unwrap().journal().seq());
        let versions = |s: &Session| s.catalog.photo(PhotoId(2)).unwrap().versions.len();
        let (before, none) = (written(&s), versions(&s));
        s.execute("photo.hide", &json!({})).unwrap();
        assert_ne!(s.active(), Some(PhotoId(2)));
        assert_eq!((written(&s), versions(&s)), (before, none));
        s.execute("library.showHidden", &json!({})).unwrap();
        s.execute("library.select", &json!({"ids": [2]})).unwrap();
        s.execute("library.select", &json!({"ids": [4]})).unwrap();
        assert_eq!(versions(&s), none + 1);
    }

    /// A drag that is under way ends first, as its own step. When its edit already took the photo out of the view, a
    /// photo the view shows is active all the same.
    #[test]
    fn hiding_in_a_drag_that_left_the_view_leaves_a_photo_active() {
        let mut s = session();
        s.execute("library.filter", &json!({"edited": false})).unwrap();
        s.execute("library.select", &json!({"ids": [3]})).unwrap();
        assert_eq!(shown(&mut s), [1, 2, 3, 4, 5]);
        s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.5})).unwrap();
        s.execute("photo.hide", &json!({})).unwrap();
        assert_eq!((shown(&mut s), s.active()), (vec![1, 2, 4, 5], Some(PhotoId(1))));
        s.execute("edit.undo", &json!({})).unwrap();
        assert!(!s.catalog.photo(PhotoId(3)).unwrap().is_edited(), "the drag is a step of its own");
    }

    /// Hiding is refused for a photo that isn't there, and hides none of the others then.
    #[test]
    fn a_photo_that_is_not_there_hides_nothing() {
        let mut s = session();
        assert_eq!(s.active(), None, "named photos need no selection");
        assert!(s.execute("photo.hide", &json!({"ids": [2, 99]})).is_err());
        assert_eq!(shown(&mut s).len(), 5);
        s.execute("photo.hide", &json!({"ids": [2]})).unwrap();
        assert_eq!(shown(&mut s), [1, 3, 4, 5]);
    }
}
