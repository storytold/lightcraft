//! What of a photo or an album is synced, field by field.
//!
//! A field is a path and a JSON value. A photo's fields are its rating, flag, label, Recently Deleted
//! state, capture time, each metadata field (`meta/<name>`), each of its keywords (`kw/<keyword>`, present
//! or not) and each leaf of its develop settings (`dev/<JSON pointer>`; a list, such as the masks, is one
//! leaf). An album's are its name, folder, place, cover, smart rules and each photo it holds
//! (`in/<photo>`). Ids in field values and names are this library's own: they are translated to global
//! ids on their way out and back (see [`super::changes`]).
//!
//! What is the computer's own is not a field: where the file is, the History and its cursor, versions,
//! culling scores, Local records, the Quick Collection.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::{Album, AlbumId, Op, Photo, PhotoId};

/// One object's synced fields, by path.
pub type Fields = BTreeMap<String, Value>;

pub const EXISTS: &str = "exists";
pub const META: &str = "meta/";
pub const KEYWORD: &str = "kw/";
pub const DEVELOP: &str = "dev";
pub const IN_ALBUM: &str = "in/";

/// Whether a photo takes part in sync: a library photo, not a record of a browsed (Local) folder.
pub fn synced_photo(p: &Photo) -> bool {
    !p.local
}

/// Whether an album takes part in sync: every album but the Quick Collection (each library has its own).
pub fn synced_album(a: &Album) -> bool {
    !a.quick
}

/// Whether a smart album's rules can be synced: rules that test other albums name them by this
/// library's ids, which mean other albums elsewhere.
pub fn rules_sync(a: &Album) -> bool {
    a.smart.as_ref().is_some_and(|r| r.albums_tested().is_empty())
}

pub fn photo_fields(p: &Photo) -> Fields {
    let mut f = Fields::new();
    f.insert(EXISTS.into(), Value::Bool(true));
    f.insert("rating".into(), Value::from(p.rating));
    f.insert("flag".into(), serde_json::to_value(p.flag).unwrap_or(Value::Null));
    f.insert("label".into(), serde_json::to_value(p.label).unwrap_or(Value::Null));
    f.insert("deleted".into(), Value::Bool(p.deleted));
    f.insert("captured".into(), serde_json::to_value(&p.captured).unwrap_or(Value::Null));
    if let Ok(Value::Object(meta)) = serde_json::to_value(&p.meta) {
        for (k, v) in meta {
            if k != "keywords" {
                f.insert(format!("{META}{k}"), v);
            }
        }
    }
    for k in &p.meta.keywords {
        f.insert(format!("{KEYWORD}{k}"), Value::Bool(true));
    }
    if let Ok(d) = serde_json::to_value(&*p.develop) {
        flatten(DEVELOP, &d, &mut f);
    }
    f
}

pub fn album_fields(a: &Album) -> Fields {
    let mut f = Fields::new();
    f.insert(EXISTS.into(), Value::Bool(true));
    f.insert("name".into(), Value::String(a.name.clone()));
    f.insert("parent".into(), serde_json::to_value(a.parent.map(|p| p.0)).unwrap_or(Value::Null));
    f.insert("order".into(), serde_json::to_value(a.order).unwrap_or(Value::Null));
    f.insert("cover".into(), serde_json::to_value(a.cover.map(|p| p.0)).unwrap_or(Value::Null));
    if rules_sync(a)
        && let Some(rules) = &a.smart
    {
        f.insert("rules".into(), serde_json::to_value(rules).unwrap_or(Value::Null));
    }
    for p in &a.photos {
        f.insert(format!("{IN_ALBUM}{}", p.0), Value::Bool(true));
    }
    f
}

/// The value of field `path` in `fields`, with what an absent field means: an element of a set
/// (`kw/…`, `in/…`) not there is `false`; any other field not there is `None` (a develop or metadata
/// field left out because it holds its default).
pub fn value_of<'a>(fields: &'a Fields, path: &str) -> Option<&'a Value> {
    static NO: Value = Value::Bool(false);
    match fields.get(path) {
        Some(v) => Some(v),
        None if path.starts_with(KEYWORD) || path.starts_with(IN_ALBUM) || path == EXISTS => Some(&NO),
        None => None,
    }
}

/// The fields whose values differ between `a` and `b` (absent and `false` are the same for a set's
/// elements).
pub fn changed(a: &Fields, b: &Fields) -> BTreeSet<String> {
    a.keys().chain(b.keys()).filter(|k| value_of(a, k) != value_of(b, k)).cloned().collect()
}

/// Every leaf of `v` under `prefix`, as JSON pointers (RFC 6901) after it: objects are walked, anything
/// else (a list, a number, an empty object) is a leaf.
pub fn flatten(prefix: &str, v: &Value, out: &mut Fields) {
    match v {
        Value::Object(m) if !m.is_empty() => {
            for (k, x) in m {
                flatten(&format!("{prefix}/{}", escape(k)), x, out);
            }
        }
        _ => {
            out.insert(prefix.to_string(), v.clone());
        }
    }
}

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn unescape(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

/// Set (`Some`) or remove (`None`) the leaf at JSON pointer `pointer` (`/light/exposure`) in `root`,
/// making the objects on the way. A step through something that isn't an object fails.
pub fn set_pointer(root: &mut Value, pointer: &str, value: Option<Value>) -> Result<(), String> {
    let tokens: Vec<String> = pointer.split('/').skip(1).map(unescape).collect();
    let Some((last, path)) = tokens.split_last() else {
        return Err("empty field path".into());
    };
    let mut at = root;
    for t in path {
        let Value::Object(m) = at else { return Err(format!("{pointer}: not an object at {t}")) };
        at = m.entry(t.clone()).or_insert_with(|| Value::Object(Map::new()));
    }
    let Value::Object(m) = at else { return Err(format!("{pointer}: not an object")) };
    match value {
        Some(v) => {
            m.insert(last.clone(), v);
        }
        None => {
            m.remove(last);
        }
    }
    Ok(())
}

/// The photos and albums an op adds, removes or changes: what the sync hook looks at before and after
/// it. Listed kind by kind, so that a new kind of op has to say what it touches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Touched {
    pub photos: BTreeSet<PhotoId>,
    pub albums: BTreeSet<AlbumId>,
}

impl Touched {
    pub fn of(op: &Op) -> Touched {
        let mut t = Touched::default();
        t.add(op);
        t
    }

    pub fn is_empty(&self) -> bool {
        self.photos.is_empty() && self.albums.is_empty()
    }

    fn add(&mut self, op: &Op) {
        match op {
            Op::AddPhoto { photo } => {
                self.photos.insert(photo.id);
            }
            Op::RemovePhoto { id }
            | Op::SetRating { id, .. }
            | Op::SetFlag { id, .. }
            | Op::SetLabel { id, .. }
            | Op::SetDevelop { id, .. }
            | Op::SetMeta { id, .. }
            | Op::SetDeleted { id, .. }
            // (a Local record taken into the library comes into sync, and one sent back leaves it)
            | Op::SetLocal { id, .. }
            | Op::SetCaptured { id, .. } => {
                self.photos.insert(*id);
            }
            Op::AddAlbum { album } => {
                self.albums.insert(album.id);
            }
            Op::RemoveAlbum { id }
            | Op::RenameAlbum { id, .. }
            | Op::MoveAlbum { id, .. }
            | Op::SetAlbumOrder { id, .. }
            | Op::SetAlbumPhotos { id, .. }
            | Op::SetAlbumCover { id, .. }
            | Op::SetAlbumRules { id, .. } => {
                self.albums.insert(*id);
            }
            Op::Batch { ops } => ops.iter().for_each(|op| self.add(op)),
            // this computer's own: where files are, History, versions, culling, what files hold, folder
            // bookkeeping; and what sync leaves for later (stacks, the keyword list, label names)
            Op::SetVersions { .. }
            | Op::SetHistory { .. }
            | Op::PushHistory { .. }
            | Op::SetHistoryCursor { .. }
            | Op::AddStack { .. }
            | Op::RemoveStack { .. }
            | Op::SetStack { .. }
            | Op::SetAnalysis { .. }
            | Op::SetFile { .. }
            | Op::Relink { .. }
            | Op::SetContent { .. }
            | Op::SetEmbeddedLens { .. }
            | Op::SetAsShotWb { .. }
            | Op::SetLabelName { .. }
            | Op::SetBrowsed { .. }
            | Op::SetKeyword { .. }
            | Op::SetFolderRecord { .. } => {}
        }
    }
}

/// A fingerprint of a photo's synced fields as they are: what tells, when changes are exchanged, that a
/// photo changed without the sync hook seeing it (a version of LightCraft without sync edited the
/// library). FNV-1a over the fields' JSON, so it is the same in every build.
pub fn fingerprint(fields: &Fields) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (k, v) in fields {
        for b in k.as_bytes().iter().chain(b"=").chain(v.to_string().as_bytes()).chain(b";") {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Flag, Source};
    use std::sync::Arc;

    fn photo() -> Photo {
        Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-10-01T00:00:00")
    }

    #[test]
    fn develop_settings_rebuild_from_their_leaves() {
        let mut p = photo();
        let mut d = (*p.develop).clone();
        d.light.exposure = 0.7;
        d.light.contrast = -12.0;
        p.develop = Arc::new(d);
        let f = photo_fields(&p);
        let mut rebuilt = Value::Object(Map::new());
        for (k, v) in f.iter().filter(|(k, _)| k.starts_with("dev/")) {
            set_pointer(&mut rebuilt, &k[DEVELOP.len()..], Some(v.clone())).unwrap();
        }
        let back: lightcraft_develop::DevelopSettings = serde_json::from_value(rebuilt).unwrap();
        assert_eq!(back, *p.develop, "the leaves hold the whole settings");
    }

    #[test]
    fn one_slider_is_one_field() {
        let a = photo();
        let mut b = a.clone();
        let mut d = (*b.develop).clone();
        d.light.exposure = 0.5;
        b.develop = Arc::new(d);
        b.flag = Flag::Pick;
        let ch = changed(&photo_fields(&a), &photo_fields(&b));
        assert_eq!(ch.len(), 2, "{ch:?}");
        assert!(ch.contains("flag") && ch.iter().any(|k| k.ends_with("/exposure")), "{ch:?}");
    }

    #[test]
    fn a_keyword_taken_off_is_a_change_of_its_own_field() {
        let mut a = photo();
        a.meta.keywords = vec!["sea".into(), "sky".into()];
        let mut b = a.clone();
        b.meta.keywords = vec!["sky".into()];
        assert_eq!(changed(&photo_fields(&a), &photo_fields(&b)), BTreeSet::from(["kw/sea".to_string()]));
    }

    #[test]
    fn keys_with_slashes_and_tildes_survive_the_pointer() {
        let mut v = Value::Object(Map::new());
        let mut out = Fields::new();
        let src = serde_json::json!({"a/b": {"c~d": 1}});
        flatten("", &src, &mut out);
        for (k, x) in &out {
            set_pointer(&mut v, k, Some(x.clone())).unwrap();
        }
        assert_eq!(v, src);
    }
}
