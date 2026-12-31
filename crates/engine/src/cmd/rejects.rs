//! Rejected photos set aside on disk: into a `Rejects` folder beside them, and back.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lightcraft_catalog::{Catalog, Flag, Photo, PhotoId, Source, file_name_index_key, photo_folder_index_key};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd};
use crate::rename::{Folders, RealFs, RenamePlan, relative_link};
use crate::{Result, Session};

/// The folder's name on disk, in every language: moving back finds it by this name.
const FOLDER: &str = "Rejects";

fn is_rejects(dir: &Path) -> bool {
    dir.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.eq_ignore_ascii_case(FOLDER))
}

/// Refuse a `Rejects` folder that is a link. Other shoots can have a link to the same folder, where photos and sidecars of
/// one name would meet, and what is in it isn't from beside the link.
fn not_a_link(rejects: &Path) -> std::result::Result<(), String> {
    if rejects.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("{} is a link to another folder", rejects.display()));
    }
    Ok(())
}

/// Whether a photo of the library has its file at `path`, there or missing, without regard to case or to the links that
/// lead there. Only a folder named like the one of `path` is looked up on disk: the library can have files of this name in
/// many folders, some on a drive that takes long to answer.
fn in_catalog(catalog: &Catalog, folders: &mut Folders, path: &Path) -> bool {
    let key = |path: &Path| photo_folder_index_key(&path.to_string_lossy());
    let folder_name = |path: &Path| Some(path.parent()?.file_name()?.to_string_lossy().to_lowercase());
    let (folder, place) = (key(path), key(&folders.place(path)));
    file_name_index_key(&path.to_string_lossy()).is_some_and(|name| {
        let named = catalog.photos_named_any_case(&name);
        named
            .into_iter()
            .filter_map(|id| file(&catalog.photo(id)?.source))
            .map(Path::new)
            .any(|other| key(other) == folder || (folder_name(other) == folder_name(path) && key(&folders.place(other)) == place))
    })
}

/// The files that move and the photos that stay, with why.
#[derive(Default)]
struct Moves {
    plans: Vec<RenamePlan>,
    asked: HashSet<PhotoId>,
    /// The photos asked for, each once, with its name and its file or why it has none to move.
    photos: Vec<(PhotoId, String, std::result::Result<String, &'static str>)>,
    /// The files looked at (virtual copies share one), with why one stays.
    files: HashMap<String, Option<String>>,
    /// The new places given out, without regard to case or to the links that lead there.
    taken: HashSet<String>,
    folders: Folders,
}

impl Moves {
    /// Plan `photo`'s file into the folder that `into` gives for the one it is in. `None` from `into`: the file is
    /// where it belongs already, which is no reason to mention the photo.
    fn add(&mut self, catalog: &Catalog, photo: &Photo, into: impl Fn(&Path) -> std::result::Result<Option<PathBuf>, String>) {
        if !self.asked.insert(photo.id) {
            return;
        }
        let path = match &photo.source {
            _ if photo.local => Err("not in the library (Local): add it first"),
            _ if photo.deleted => Err("in Recently Deleted"),
            Source::File { path } => Ok(path),
            Source::Demo { .. } => Err("no file on disk"),
        };
        self.photos.push((photo.id, photo.file_name.clone(), path.cloned()));
        if let Ok(path) = path
            && !self.files.contains_key(path)
        {
            let why = self.plan(catalog, photo, path, into).err();
            self.files.insert(path.clone(), why);
        }
    }

    fn plan(
        &mut self,
        catalog: &Catalog,
        photo: &Photo,
        path: &str,
        into: impl Fn(&Path) -> std::result::Result<Option<PathBuf>, String>,
    ) -> std::result::Result<(), String> {
        let from = Path::new(path);
        let (Some(dir), Some(name)) = (from.parent(), from.file_name()) else { return Err("no file on disk".into()) };
        let Some(into) = into(dir)? else { return Ok(()) };
        if !from.is_file() {
            return Err("missing or offline".into());
        }
        if relative_link(from) {
            return Err("it is a link that would lead nowhere from another folder".into());
        }
        let to = into.join(name);
        // (a link that leads nowhere is a name taken too)
        if to.symlink_metadata().is_ok() || !self.taken.insert(self.folders.place(&to).to_string_lossy().to_lowercase()) {
            return Err(format!("{} already has a file of that name", into.display()));
        }
        // (two photos of one file would be one when it moves next)
        if in_catalog(catalog, &mut self.folders, &to) {
            return Err(format!("another photo in the library is {}, which is missing or offline", to.display()));
        }
        self.plans.push(RenamePlan {
            id: photo.id.0,
            from: photo.file_name.clone(),
            to: photo.file_name.clone(),
            from_path: Some(path.to_owned()),
            to_path: Some(to.to_string_lossy().into_owned()),
        });
        Ok(())
    }

    /// Leave out the files that can't move with their sidecars, so that they don't keep the others.
    fn leave_refused(&mut self, s: &Session) {
        for (from, why) in s.refused_file_plans(&RealFs, &self.plans) {
            self.leave(&from, why);
        }
    }

    fn leave(&mut self, from: &str, why: String) {
        self.plans.retain(|plan| plan.from_path.as_deref() != Some(from));
        self.files.insert(from.to_owned(), Some(why));
    }

    /// Move the files, as one undo step.
    fn run(self, s: &mut Session, label: &dyn Fn(usize) -> String) -> Result<Value> {
        let moved = self.plans.len();
        if moved > 0 {
            let _task = s.activity.start("move", &format!("Moving {moved} photo{}", if moved == 1 { "" } else { "s" }), crate::activity::Cancel::No);
            s.apply_file_plans(&RealFs, &self.plans, label)?;
        }
        let stayed: Vec<Value> = self
            .photos
            .iter()
            .filter_map(|(id, name, file)| {
                let why = match file {
                    Ok(path) => self.files.get(path)?.as_deref()?,
                    Err(why) => why,
                };
                Some(json!({"id": id.0, "name": name, "reason": why}))
            })
            .collect();
        Ok(json!({"moved": moved, "stayed": stayed}))
    }
}

/// `photo.moveRejects`: the rejected photos among `ids` or `id` (default: those shown) into the `Rejects` folder beside each.
fn move_rejects(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.moveRejects";
    s.refuse_while_trashing(C)?;
    let named = ["ids", "id"].iter().any(|key| p.get(key).is_some_and(|target| !target.is_null()));
    let ids: Vec<PhotoId> = if named { s.targets(p)? } else { s.visible().to_vec() };
    // a file stays while a virtual copy of it, or the photo it is a copy of, is not rejected
    let wanted: HashSet<&str> =
        s.catalog.photos().filter(|photo| photo.in_library() && photo.flag != Flag::Reject).filter_map(|photo| file(&photo.source)).collect();
    let mut moves = Moves::default();
    for id in ids {
        let photo = s.catalog.photo(id).ok_or_else(|| bad(C, format!("no photo {}", id.0)))?;
        if photo.flag != Flag::Reject {
            continue;
        }
        moves.add(&s.catalog, photo, |dir| {
            if is_rejects(dir) {
                Ok(None)
            } else if file(&photo.source).is_some_and(|path| wanted.contains(path)) {
                Err("another photo of the same file is not rejected".into())
            } else {
                let into = dir.join(FOLDER);
                not_a_link(&into)?;
                Ok(Some(into))
            }
        });
    }
    moves.leave_refused(s);
    let mut made = Vec::new();
    for plan in moves.plans.clone() {
        let (Some(from), Some(dir)) = (plan.from_path.as_deref(), plan.to_path.as_deref().and_then(|to| Path::new(to).parent())) else { continue };
        if !dir.is_dir() {
            if let Err(e) = std::fs::create_dir(dir) {
                moves.leave(from, format!("could not create {}: {e}", dir.display()));
                continue;
            }
            made.push(dir.to_path_buf());
        }
    }
    let done = moves.run(s, &|n| format!("Move {n} Reject{} to “{FOLDER}”", if n == 1 { "" } else { "s" }));
    if done.is_err() {
        // (only an empty folder can be removed this way: one that a file did reach stays)
        for dir in made {
            let _ = std::fs::remove_dir(dir);
        }
    }
    done
}

/// `photo.returnRejects`: the photos of `ids` (default: the selection) that are in a `Rejects` folder, back beside it.
fn return_rejects(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.returnRejects";
    s.refuse_while_trashing(C)?;
    let mut moves = Moves::default();
    for id in s.targets(p)? {
        let photo = s.catalog.photo(id).ok_or_else(|| bad(C, format!("no photo {}", id.0)))?;
        moves.add(&s.catalog, photo, |dir| {
            if !is_rejects(dir) {
                return Ok(None);
            }
            not_a_link(dir)?;
            Ok(dir.parent().map(Path::to_path_buf))
        });
    }
    moves.leave_refused(s);
    moves.run(s, &|n| format!("Move {n} Photo{} Back from “{FOLDER}”", if n == 1 { "" } else { "s" }))
}

fn file(source: &Source) -> Option<&str> {
    match source {
        Source::File { path } => Some(path),
        Source::Demo { .. } => None,
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.moveRejects",
            "Move Rejects to a Folder",
            ["Photo", "Set Flag"],
            None,
            "{ids?, id?} — move the files of the rejected photos (default: of the photos shown; named ones that aren't rejected are ignored) with their XMP sidecars into a `Rejects` folder inside the folder each is in, made when needed, and relink them. Never overwrites. A photo stays, with the reason, when it is missing or offline, when `Rejects` has a file of its name, when an XMP sidecar there is in the way of its own or would be taken for it, when its own can't move along, when another photo of the library belongs at the new place, when it is a link with a relative target, when `Rejects` is itself a link, when a virtual copy of it isn't rejected, or when it isn't in the library. One undo step → {moved: files, stayed: [{id, name, reason}]}",
            always,
            move_rejects
        ),
        cmd!(
            "photo.returnRejects",
            "Move Back from Rejects Folder",
            ["Photo", "Set Flag"],
            None,
            "{ids?, id?} — move the files of the photos (default: the selection) that are in a `Rejects` folder, whatever their flag is now, with their XMP sidecars back into the folder that holds it, and relink them. Never overwrites; photos elsewhere are ignored; what can't move stays, with the reason, also when that `Rejects` folder is a link. One undo step → {moved: files, stayed: [{id, name, reason}]}",
            always,
            return_rejects
        ),
    ]
}
