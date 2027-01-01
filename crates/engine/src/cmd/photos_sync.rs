//! Apple Photos sync (macOS): `applePhotos.sync`, `applePhotos.keep`, `applePhotos.remove`, the settings and status
//! queries, and the per-frame `applePhotos.pump` that keeps a run going. The sync itself is `crate::photos_sync`.

use serde_json::Value;

use super::{CommandSpec, cmd};
use crate::{Result, Session};

#[cfg(not(target_arch = "wasm32"))]
mod run {
    pub(super) use crate::photos_sync::{keep, pump, remove, settings, status_cmd as status, sync};
}

#[cfg(target_arch = "wasm32")]
mod run {
    use serde_json::{Value, json};

    use crate::{Result, Session};

    const ONLY_MAC: &str = "Apple Photos is only available on macOS";

    fn refuse(cmd: &str) -> Result<Value> {
        Err(crate::cmd::bad(cmd, ONLY_MAC))
    }
    pub(super) fn sync(_: &mut Session, _: &Value) -> Result<Value> {
        refuse("applePhotos.sync")
    }
    pub(super) fn keep(_: &mut Session, _: &Value) -> Result<Value> {
        refuse("applePhotos.keep")
    }
    pub(super) fn remove(_: &mut Session, _: &Value) -> Result<Value> {
        refuse("applePhotos.remove")
    }
    pub(super) fn settings(_: &mut Session, _: &Value) -> Result<Value> {
        refuse("applePhotos.settings")
    }
    pub(super) fn status(_: &mut Session, _: &Value) -> Result<Value> {
        Ok(json!({"available": false, "active": false}))
    }
    pub(super) fn pump(_: &mut Session, _: &Value) -> Result<Value> {
        Ok(json!({"active": false, "finished": 0, "automatic": false, "watching": false}))
    }
}

fn sync(s: &mut Session, p: &Value) -> Result<Value> {
    run::sync(s, p)
}
fn keep(s: &mut Session, p: &Value) -> Result<Value> {
    run::keep(s, p)
}
fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    run::remove(s, p)
}
fn settings(s: &mut Session, p: &Value) -> Result<Value> {
    run::settings(s, p)
}
fn status(s: &mut Session, p: &Value) -> Result<Value> {
    run::status(s, p)
}
fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    run::pump(s, p)
}

/// Whether this session has a Photos library to sync with (macOS, the desktop app).
fn connected(s: &Session) -> std::result::Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    if s.photos_library.is_some() {
        return Ok(());
    }
    let _ = s;
    Err("Apple Photos is only available in the desktop app on macOS".into())
}

fn connected_with_selection(s: &Session) -> std::result::Result<(), String> {
    connected(s)?;
    super::has_selection(s)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "applePhotos.sync",
            "Sync with Apple Photos Now",
            ["File"],
            None,
            "{ids?, wait?: false} → {queued, running, last?: {total, done, added, updated, removed, failed, cancelled, stopped?, firstError?, seconds, automatic}} — macOS: send every photo that should have a copy in the Mac's Photos library and has none, or one that shows an earlier state of the photo (with `ids`, only those of them). Each is rendered with its edits (`applePhotos.settings`: format, quality, size) and added to Photos, or replaces its copy there. Runs on a background job with a row in the activity stack; the first run asks the user for the Photos library through macOS. A run asked for while one goes on follows it. `wait: true` returns when it is over (scripts)",
            connected,
            sync
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                query "applePhotos.keep",
                "Keep a Copy in Apple Photos",
                ["Photo", "Apple Photos"],
                None,
                "{ids?, wait?: false} → {queued, running, last?} — macOS: give the selected photos (or `ids`) a copy in the Mac's Photos library, whatever the rule in the settings says, and send them now. From then on the copy follows the photo: it is replaced when the photo is edited again. Videos have no copy",
                connected_with_selection,
                keep
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                query "applePhotos.remove",
                "Remove the Copy from Apple Photos",
                ["Photo", "Apple Photos"],
                None,
                "{ids?, wait?: false} → {queued, running, last?} — macOS: delete the copies of the selected photos (or `ids`) from the Mac's Photos library, which macOS asks the user to confirm, and keep those photos out of the sync (the rule in the settings no longer adds them; `applePhotos.keep` brings one back). The photos themselves are not touched. A photo without a copy is only kept out",
                connected_with_selection,
                remove
            )
        },
        cmd!(
            query "applePhotos.settings",
            "Apple Photos Sync Settings",
            [],
            None,
            "{automatic?: bool, add?: chosen | edited | picked | rated, minRating?: 1-5, album?: text, format?: jpg | heic, quality?: 1-100, longEdge?: pixels | null} → {automatic, add, minRating, album, format, quality, longEdge, formats} — this library's Apple Photos sync settings, saved with the library; without params, read them. `automatic`: (on unless turned off) send new and changed photos by itself: a photo being edited once it is left or two minutes after its last change, others a few seconds after their last edit, and at start whatever is left over. It never asks for the Photos library (the first sync is started by hand) and never deletes. `add`: which photos get a copy without being chosen one by one (`chosen`: none). `album`: the Photos album new copies go into, made when missing (empty: none). `longEdge`: the copy's long edge (null: the photo's own size). `format`: `heic` only in builds with HEIC support (`formats` lists what this one has); a saved `heic` is kept in a build without it, and nothing is sent until another format is chosen. A change of format, quality or size makes every copy out of date: each is replaced in place, and Photos also keeps the version first added",
            super::always,
            settings
        ),
        cmd!(
            read "applePhotos.status",
            "Apple Photos Sync Status",
            [],
            None,
            "{id?} → {available, active, running?: {done, total, automatic}, last?, copies, current, outdated, waiting, failed, album?, error?, settings, photo?: {id, status: none | waiting | outdated | current | failed, copy?: {asset, at}, error?}} — how the library stands with the Mac's Photos library: how many photos have a copy that shows them as they are (`current`), an earlier state (`outdated`), none yet (`waiting`) or failed the last time; with `id`, that photo's state. `error`: why the record of the copies can't be read or saved; nothing is sent meanwhile",
            super::always,
            status
        ),
        cmd!(
            query "applePhotos.pump",
            "Sync with Apple Photos in the Background",
            [],
            None,
            "{open?: id} → {active, done?, total?, revision, finished, automatic, watching, last?} — cheap to call every frame (the app does): takes in what the Apple Photos sync has done, hands it its next photos and, when the settings say `automatic`, starts a run for photos that are waiting (`open`: the photo the user has open for editing, which waits until it is left or has settled; `watching`: keep calling while nothing runs). `revision` changes whenever a photo's status may have",
            super::always,
            pump
        ),
    ]
}
