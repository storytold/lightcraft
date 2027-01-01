//! What deleting imported profiles does to the user presets and photos that use them (issue #6347).
//!
//! `profile.usage` tells which presets and how many photos use a profile or a group's profiles, so the user can be
//! asked first. Deleting then moves them to the default profile, Color: a preset loses the profile (a preset read
//! from XMP also its reference to it, so it doesn't take up a profile imported later), and the photos get a new
//! History step each, at the end of their History, all in one undo step. Older History steps and snapshots keep the
//! deleted profile: going back to one shows it as missing. The settings a default preset gave a photo on import keep it
//! too, but Reset Edits and the other readers take Color in its place ([`Session::import_settings_of`]).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use lightcraft_catalog::{Album, Op, PhotoId, safe_file};
use lightcraft_develop::Profile;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{EngineError, Result, Session};

/// Who uses some imported profiles: user presets (indexes into `Session::presets`) and photos (Recently Deleted and
/// Local ones too, so no photo keeps a profile that is gone).
struct Usage {
    presets: Vec<usize>,
    photos: Vec<PhotoId>,
    /// Of `photos`, those in Recently Deleted.
    recently_deleted: Vec<PhotoId>,
    /// Of `photos`, those an album can hold: neither in Recently Deleted nor Local.
    for_album: Vec<PhotoId>,
}

/// The user presets and photos whose profile is one of `ids`, as they are saved: the preview of a drag in progress doesn't
/// count. Refused while the library has presets that couldn't be read, since one of them may use a profile.
fn usage(s: &Session, ids: &[String]) -> Result<Usage> {
    if s.presets_unread() {
        return Err(EngineError::Other(
            "This library's presets couldn't be read, so LightCraft can't tell whether one of them uses the profile. Open the library again, then delete it"
                .into(),
        ));
    }
    let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let presets = s
        .presets
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.builtin && p.settings.pointer("/profile/id").and_then(Value::as_str).is_some_and(|id| wanted.contains(id)))
        .map(|(i, _)| i)
        .collect();
    let (mut photos, mut recently_deleted, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    // (in id order: the catalogue keeps its photos by id)
    for p in s.catalog.photos().filter(|p| wanted.contains(s.develop_without_preview(p).profile.id.as_str())) {
        photos.push(p.id);
        if p.deleted { recently_deleted.push(p.id) } else { rest.push(p.id) }
    }
    Ok(Usage { presets, photos, recently_deleted, for_album: super::library::album_targets(s, rest).0 })
}

/// What the `profile.usage` answer and those of the delete commands share.
fn usage_json(s: &Session, u: &Usage) -> Value {
    let presets: Vec<Value> =
        u.presets.iter().filter_map(|i| s.presets.get(*i)).map(|p| json!({"id": p.id, "name": p.name, "group": p.group})).collect();
    json!({"presets": presets, "photos": u.photos.len(), "inRecentlyDeleted": u.recently_deleted.len(), "forAlbum": u.for_album.len()})
}

/// A short stand-in for exactly these profiles, presets and photos: `profile.usage` hands it out as `state`, and a
/// delete command given it as `expect` refuses when others use the profiles by then, even if as many, and when the ids
/// name other profiles by then (ids are unique only within a library, and are given again once their profile is gone).
fn state(s: &Session, ids: &[String], u: &Usage) -> String {
    let mut h = DefaultHasher::new();
    s.library.as_ref().map(|l| &l.dir).hash(&mut h);
    for (_, name, file) in entries(s, ids) {
        // (none for one that can't be read, or that no profile is loaded from: not a regular file, or too large)
        (name, file, safe_file::read_regular(Path::new(file), super::lut_profiles::MAX_CUBE_BYTES).ok()).hash(&mut h);
    }
    let presets: Vec<&str> = u.presets.iter().filter_map(|i| s.presets.get(*i)).map(|p| p.id.as_str()).collect();
    (ids, presets, &u.photos, &u.recently_deleted, &u.for_album).hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Id, name and file of the imported profiles `ids`, LUT and camera ones.
fn entries<'a>(s: &'a Session, ids: &'a [String]) -> impl Iterator<Item = (&'a String, &'a String, &'a String)> {
    let luts = s.lut_profiles.iter().map(|x| (&x.id, &x.name, &x.file));
    luts.chain(s.dcp_profiles.iter().map(|x| (&x.id, &x.name, &x.file))).filter(|(id, ..)| ids.contains(id))
}

/// Refuse when the call says what it `expect`s (the `state` the person was asked about) and that isn't so any more.
/// One that can't be read refuses too, rather than turning the check off.
fn expect_holds(s: &Session, p: &Value, c: &str, ids: &[String], u: &Usage) -> Result<()> {
    let Some(expect) = p.get("expect") else { return Ok(()) };
    let expect = expect.as_str().ok_or_else(|| bad(c, "expect must be the `state` of profile.usage"))?;
    if expect == state(s, ids, u) {
        return Ok(());
    }
    Err(EngineError::Changed("The profiles or what uses them changed since you were asked: nothing was deleted".into()))
}

/// The name of a new album for the affected photos (`album`), when one is asked for.
fn album_param(p: &Value, c: &str) -> Result<Option<String>> {
    match p.get("album") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => super::lut_profiles::text_param(p, "album", c).map(Some),
    }
}

/// The undo step's name: what Undo takes back, which is not the deletion (the profiles stay gone).
const LABEL: &str = "Change Profile to “Color”";

/// Delete the imported profiles `ids` and move the user presets and photos that used them to Color: the photos in one
/// undo step, with an album of those it can hold when `p` names one (`album`), and nothing at all when `p` expects
/// another state (`expect`) or one of the profiles can't be deleted.
///
/// Moving the photos after the deletion can't be refused: the batch names photos the catalogue has and an album with a
/// fresh id. The presets move before their references are resolved again, so one read from XMP goes to Color too
/// instead of to no profile.
pub(super) fn delete(s: &mut Session, p: &Value, c: &str, ids: &[String]) -> Result<Value> {
    let album = album_param(p, c)?;
    let used = usage(s, ids)?;
    expect_holds(s, p, c, ids, &used)?;
    // (for the History steps: gone from the lists once they are removed)
    let names: HashMap<String, String> = ids.iter().filter_map(|id| Some((id.clone(), s.profile_info(id)?.0.to_string()))).collect();
    remove_profiles(s, ids)?;
    let moved = s.apart_from_interaction(
        |s| to_color(s, &used, &names, album),
        |preview| {
            if ids.contains(&preview.profile.id) {
                preview.profile = on_color(&preview.profile);
            }
        },
    );
    // (references name LUT profiles only)
    if !ids.iter().all(|id| super::dcp_profiles::is_dcp_id(id)) {
        crate::profile_refs::refresh(s);
    }
    moved
}

/// Take the imported profiles `ids` (LUT or camera) out of the lists, the favourites and the recent list, and delete the
/// library's copies of their files (never a file outside the library, nor one another profile uses). All or nothing: when
/// one copy can't be set aside (in use, no access) or the prefs can't be saved, every profile stays as it was, with its
/// copy, and the error says so. A copy set aside that then can't be removed doesn't bring its profile back: it is noted
/// in the prefs and removed when the library opens.
/// What a crash in between leaves is put right when the library opens ([`tidy_copies`]).
fn remove_profiles(s: &mut Session, ids: &[String]) -> Result<()> {
    let luts = s.lut_profiles.iter().map(|x| (&x.id, &x.file));
    let mut kept: HashSet<PathBuf> =
        luts.chain(s.dcp_profiles.iter().map(|x| (&x.id, &x.file))).filter(|(id, _)| !ids.contains(id)).map(|(_, file)| file.into()).collect();
    let copies: Vec<(String, PathBuf)> = entries(s, ids)
        .filter_map(|(_, name, file)| Some((name.clone(), super::lut_profiles::library_file(s, file)?)))
        // (each once)
        .filter(|(_, copy)| kept.insert(copy.clone()))
        .collect();
    let aside = set_aside(&copies)?;
    let before = (s.lut_profiles.clone(), s.dcp_profiles.clone(), s.deleted_profiles.clone(), s.profile_favorites.clone(), s.profile_recent.clone());
    let going = s.profile_copies_going.clone();
    s.lut_profiles.retain(|x| !ids.contains(&x.id));
    s.dcp_profiles.retain(|x| !ids.contains(&x.id));
    s.deleted_profiles.extend(ids.iter().cloned());
    s.profile_copies_going.extend(aside.iter().filter_map(|(_, now)| Some(now.file_name()?.to_str()?.to_string())));
    s.profile_favorites.retain(|f| !ids.contains(f));
    s.profile_recent.retain(|f| !ids.contains(f));
    if let Err(e) = s.save_prefs_or_undo(|s| {
        (s.lut_profiles, s.dcp_profiles, s.deleted_profiles, s.profile_favorites, s.profile_recent) = before;
        s.profile_copies_going = going;
    }) {
        aside.iter().for_each(|(copy, now)| put_back(now, copy));
        return Err(e);
    }
    // (prefs.json still names the removed ones until it is next written, which does no harm)
    aside.iter().filter(|(_, now)| discard(now)).filter_map(|(_, now)| now.file_name()?.to_str()).for_each(|name| {
        s.profile_copies_going.remove(name);
    });
    for id in ids {
        s.media.imported_profiles.remove(id);
        s.media.camera_profiles.remove(id);
    }
    Ok(())
}

/// Rename the profiles' copies (name, file) out of the way before they are deleted, all or none: one that can't go is
/// found while the others can still get their names back. One that is gone already is passed over. Returns each copy's
/// own name and the one it has now.
fn set_aside(copies: &[(String, PathBuf)]) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut aside = Vec::new();
    for (name, copy) in copies {
        let to = aside_name(copy);
        let renamed = std::fs::symlink_metadata(copy).and_then(|m| {
            // (a folder in the copy's place is not ours to remove)
            if m.is_dir() { Err(std::io::ErrorKind::IsADirectory.into()) } else { std::fs::rename(copy, &to) }
        });
        match renamed {
            Ok(()) => aside.push((copy.clone(), to)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                log::warn!("profiles: {} can't be removed: {e}", copy.display());
                aside.iter().for_each(|(copy, now)| put_back(now, copy));
                return Err(EngineError::Other(format!(
                    "The file of the profile “{name}” couldn't be deleted: {e}. Another app may have it open, or the library's folder may be write-protected"
                )));
            }
        }
    }
    Ok(aside)
}

/// Give the copy set aside as `now` its name back.
fn put_back(now: &Path, copy: &Path) {
    if let Err(e) = std::fs::rename(now, copy) {
        log::error!("profiles: {} can't get its name back: {e}", now.display());
    }
}

/// Remove the copy set aside as `now`; returns whether it is gone. One that stays is tried again when the library opens
/// ([`tidy_copies`]).
fn discard(now: &Path) -> bool {
    match std::fs::remove_file(now) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            log::warn!("profiles: a deleted profile's copy stays behind: {}: {e}", now.display());
            false
        }
        _ => true,
    }
}

/// The end of the names copies get while they are deleted.
const ASIDE: &str = ".deleted";

/// Where the copy `f` goes while it is deleted: beside it, under a short name of its own (its name can be as long as a
/// file system takes, so nothing can be added to it).
fn aside_name(f: &Path) -> PathBuf {
    let hash = lightcraft_denoise_core::hash::sha256_hex(f.file_name().unwrap_or_default().as_encoded_bytes());
    f.with_file_name(format!("{hash:.16}{ASIDE}"))
}

/// Finish the deletions that were cut short in the `Profiles/` folder `dir` of a library being opened, whose imported
/// profiles have `files`: the copy of one still listed gets its name back, and those `going` (saved with the deletion)
/// are removed and leave that list. Any other file there isn't ours to remove, whatever its name.
pub(crate) fn tidy_copies<'a>(dir: &Path, files: impl Iterator<Item = &'a str>, going: &mut BTreeSet<String>) {
    for copy in files.filter_map(|f| super::dcp_profiles::copy_path(dir, f)) {
        let now = aside_name(&copy);
        if std::fs::symlink_metadata(&copy).is_err() && std::fs::symlink_metadata(&now).is_ok() {
            put_back(&now, &copy);
        }
    }
    going.retain(|name| {
        // (only a name `aside_name` makes: the list comes from a file)
        let ours = name.strip_suffix(ASIDE).is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()));
        ours && !discard(&dir.join(name))
    });
}

/// Color in place of the profile `from`, whose local tone choice stays: that is the photo's, not the profile's.
pub(crate) fn on_color(from: &Profile) -> Profile {
    Profile { camera_local_tone: from.camera_local_tone, ..Profile::default() }
}

/// Move what `used` names to Color (see [`delete`]). Returns `usage_json` with the album's id.
fn to_color(s: &mut Session, used: &Usage, names: &HashMap<String, String>, album: Option<String>) -> Result<Value> {
    let mut out = usage_json(s, used);
    // (only when there is one: touching the list makes it due to be saved)
    if !used.presets.is_empty() {
        let presets = &mut *s.presets;
        for i in &used.presets {
            if let Some(p) = presets.get_mut(*i) {
                crate::profile_refs::set_profile(&mut p.settings, &Profile::default());
            }
        }
    }
    let mut ops = Vec::new();
    for id in &used.photos {
        let Some(photo) = s.catalog.photo(*id) else { continue };
        let name = names.get(&photo.develop.profile.id).unwrap_or(&photo.develop.profile.id);
        let step = format!("Profile “{name}” Deleted");
        let mut d = (*photo.develop).clone();
        d.profile = on_color(&d.profile);
        // a photo gone back in its History: the cursor returns to the end first, so the step goes after the later
        // steps instead of replacing them, as an edit the user makes there does (nobody was looking at this photo)
        if photo.history_cursor.is_some() {
            ops.push(Op::SetHistoryCursor { id: *id, cursor: None });
        }
        ops.extend(s.develop_op(*id, d, &step));
    }
    if let Some(name) = album
        && !used.for_album.is_empty()
    {
        let id = s.catalog.alloc_album_id();
        ops.insert(
            0,
            Op::AddAlbum { album: Album { cover: used.for_album.first().copied(), photos: used.for_album.clone(), ..Album::new(id, name) } },
        );
        out["album"] = json!(id.0);
    }
    if !ops.is_empty() {
        s.commit(LABEL, Op::Batch { ops })?;
    }
    Ok(out)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        query "profile.usage",
        "Profile Usage",
        [],
        None,
        "{id: lut:… | dcp:…} | {group} — who uses an imported profile, or any profile of an imported group: what deleting it would move to Color → {ids: the profiles asked about, presets: [{id, name, group}] (user presets), photos: count (all that use them now, Recently Deleted and Local photos too; History steps and snapshots don't count), inRecentlyDeleted: count (of those), forAlbum: count (of those, what an album can hold: not in Recently Deleted, not Local), state: text standing for exactly these (give it to the delete command as `expect`)}",
        always,
        |s, p| {
            const C: &str = "profile.usage";
            let ids = if p.get("group").is_some() {
                super::lut_profiles::existing_group(s, p, C)?
            } else {
                let id = str_param(p, "id").ok_or_else(|| bad(C, "missing id or group"))?;
                if !s.lut_profiles.iter().any(|x| x.id == id) && !s.dcp_profiles.iter().any(|x| x.id == id) {
                    return Err(bad(C, format!("no imported profile `{id}`")));
                }
                vec![id.to_string()]
            };
            let u = usage(s, &ids)?;
            let mut out = usage_json(s, &u);
            out["state"] = json!(state(s, &ids, &u));
            out["ids"] = json!(ids);
            Ok(out)
        }
    )]
}
