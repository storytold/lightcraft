//! Library sync by changes files: `library.exportChanges`, `library.importChanges`, `library.syncInfo`
//! (see [`crate::library_sync`]).

use serde_json::Value;

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::Session;

fn has_library(s: &Session) -> std::result::Result<(), String> {
    if s.library.is_some() { Ok(()) } else { Err("no library is open".into()) }
}

/// The non-empty `path` of a call.
fn path<'a>(p: &'a Value, id: &str) -> crate::Result<&'a str> {
    str_param(p, "path").map(str::trim).filter(|x| !x.is_empty()).ok_or_else(|| bad(id, "give `path`"))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "library.exportChanges",
            "Export Changes",
            [],
            None,
            "{path, for?, sharedOnly?} — write the library's changes to a file another copy of it reads with library.importChanges (by USB key, a shared folder…): every change, or with `for` (a library's replica id or name from library.syncInfo) only what that library hasn't seen. `sharedOnly`: only the albums shared with other computers and their photos (what network sync sends; album.setShared). Turns sync on for the library the first time → {photos, albums, removed, full, leftOut: what can't travel yet, bytes, for, sharedOnly, datedNow: objects changed without sync seeing it, dated now}",
            has_library,
            |s, p| {
                const C: &str = "library.exportChanges";
                let path = path(p, C)?;
                let to = str_param(p, "for").map(str::trim).filter(|x| !x.is_empty());
                let shared_only = p.get("sharedOnly").and_then(Value::as_bool).unwrap_or(false);
                s.export_changes(path, to, shared_only).map_err(|e| bad(C, e.to_string()))
            }
        ),
        cmd!(
            "library.importChanges",
            "Import Changes",
            [],
            None,
            "{path, preview?} — read a changes file written by library.exportChanges in another copy of this library: each field takes the newer of the two values; develop settings that give way stay in the photo's History; a photo removed there leaves this library (never the disk). One undo step. `preview`: only say what it would do → {from, objects, created, updated, removed, unchanged, keptInHistory, skipped, failed, reasons, ahead, restored, complete, behind}",
            has_library,
            |s, p| {
                const C: &str = "library.importChanges";
                let path = path(p, C)?;
                let preview = p.get("preview").and_then(Value::as_bool).unwrap_or(false);
                s.import_changes(path, preview).map_err(|e| bad(C, e.to_string()))
            }
        ),
        cmd!(
            "album.setShared",
            "Share with Other Computers",
            [],
            None,
            "{id, shared} — share an album with your other computers (network sync sends only what is shared: the album, its photos, everything under it for a folder, and the folders above it to hold it), or stop sharing it (it stays as it is on the others; nothing is removed). Nothing is shared until shared here. Turns sync on for the library the first time → {id, shared, changed, throughFolder: still shared because a folder above it is, albums, photos: how many are shared now}",
            has_library,
            |s, p| {
                const C: &str = "album.setShared";
                let id = p.get("id").and_then(Value::as_u64).map(lightcraft_catalog::AlbumId).ok_or_else(|| bad(C, "give the album's `id`"))?;
                let on = p.get("shared").and_then(Value::as_bool).ok_or_else(|| bad(C, "give `shared`: true or false"))?;
                s.set_album_shared(id, on).map_err(|e| bad(C, e.to_string()))
            }
        ),
        cmd!(query "library.sharing", "Shared Albums", [], None, "{} → {albums: [{id, name, folder, own: shared itself (false: a folder above it is)}], sharedAlbums, sharedPhotos}: what network sync sends the other computers", always, |s, _| Ok(s.sharing())),
        cmd!(query "library.syncInfo", "Sync Info", [], None, "{} → {enabled, replica, name, libraries: [{replica, name, last}]}: the libraries whose changes were read here", always, |s, _| Ok(s.sync_info())),
    ]
}
