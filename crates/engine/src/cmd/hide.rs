//! Hiding photos for a while (`photo.hide`, `library.showHidden`): they leave every view until they are shown again,
//! another library is opened or the app restarts. Nothing is written to the library or to sidecars, so it is no undo
//! step either.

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
        cmd!(
            "photo.hide",
            "Hide Until Restart",
            ["Photo"],
            None,
            "{ids?} — takes photos out of every view until `library.showHidden`, another library or a restart; nothing is saved, and it is no undo step. A collapsed stack that is selected goes whole → {hidden: how many are now, count}",
            has_selection,
            |s, p| {
                let named = ["ids", "id"].iter().any(|key| p.get(key).is_some_and(|v| !v.is_null()));
                let ids = if named { s.targets(p)? } else { s.selected_with_stacks() };
                if ids.is_empty() || ids.iter().any(|id| s.catalog.photo(*id).is_none()) {
                    return Err(bad("photo.hide", "no such photo"));
                }
                // (an open slider drag is its own step, on the photo it is on)
                s.end_interaction()?;
                let before = s.visible_cloned();
                s.hidden.extend(ids);
                s.visible_key = None;
                select_after_deletion(s, &before);
                Ok(json!({"hidden": s.hidden.len(), "count": s.visible().len()}))
            }
        ),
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
        self.hidden_here
    }

    /// Whether photo `id` is hidden (`photo.hide`).
    pub fn is_hidden(&self, id: PhotoId) -> bool {
        self.hidden.contains(&id)
    }

    /// Everything that keeps photos out of the view, as chips: the filters, then the hidden photos
    /// ([`FilterChip::hidden`]) as [`Session::visible`] last counted them.
    pub fn view_chips(&self) -> Vec<FilterChip> {
        let hidden = self.hidden_here;
        let mut chips = crate::filter_chips(&self.filter, &self.catalog);
        if hidden > 0 {
            chips.push(FilterChip { label: format!("{hidden} hidden"), clear: json!({"hidden": hidden}) });
        }
        chips
    }

    /// Take the hidden photos out of `visible`, the view's photos, and count them.
    pub(crate) fn leave_out_hidden(&mut self, visible: &mut Vec<PhotoId>) {
        let all = visible.len();
        if !self.hidden.is_empty() {
            visible.retain(|id| !self.hidden.contains(id));
        }
        self.hidden_here = all - visible.len();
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

    /// Hiding is refused for a photo that isn't there, and hides none of the others then.
    #[test]
    fn a_photo_that_is_not_there_hides_nothing() {
        let mut s = session();
        assert!(s.execute("photo.hide", &json!({"ids": [2, 99]})).is_err());
        assert_eq!(shown(&mut s).len(), 5);
    }
}
