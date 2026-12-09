//! Upgrading photos catalogued by their older content hash to SHA-256 (issue #5232): `library.upgradeContentHashes` and the per-frame
//! `contentHashes.pump` that keeps the background job going. The job itself is `crate::content_hashes`.

use serde_json::Value;

use super::{CommandSpec, cmd};
use crate::{Result, Session};

#[cfg(not(target_arch = "wasm32"))]
fn run(s: &mut Session, p: &Value) -> Result<Value> {
    crate::content_hashes::run(s, p)
}

#[cfg(target_arch = "wasm32")]
fn run(_: &mut Session, _: &Value) -> Result<Value> {
    Err(super::bad("library.upgradeContentHashes", "upgrading content hashes needs the photos' files on disk"))
}

#[cfg(not(target_arch = "wasm32"))]
fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    crate::content_hashes::pump(s, p)
}

#[cfg(target_arch = "wasm32")]
fn pump(_: &mut Session, _: &Value) -> Result<Value> {
    Ok(serde_json::json!({"active": false}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "library.upgradeContentHashes",
            "Upgrade Content Hashes",
            ["File"],
            None,
            "{wait?: false, ids?: [photo]} → {upgraded, alreadyDone, skipped: [{id, reason: missing | offline | notLocal | changed | unreadable}], remaining, running, cancelled} — make photos catalogued by their older content hash known by the SHA-256 of their file (`sha256` in `photo.inspect`), now rather than as the background job gets to them; all of the library's, or `ids`. Each file is read once (a photo and its virtual copies share it); when it is the content on record, the photo gets its SHA-256, its Smart Preview, cached thumbnails, AI Denoise picture and AI Defringe correction are renamed (none is made again), and its older hash is dropped. A photo whose file is gone (`missing`), on a disk that isn't connected (`offline`), kept online only by a cloud client (`notLocal`), unreadable, or no longer the content on record (`changed`: Reload from Disk takes it) stays as it is. `remaining`: photos still on the older hash (`onOlderContentHash` in `library.info`). Runs on a background job with a row in the activity stack, which can be stopped and goes on next time from the photos left; `wait: true` returns when it is done (scripts), else the counts are of what was so before. No undo step and no sidecar write",
            super::always,
            run
        ),
        cmd!(
            query "contentHashes.pump",
            "Upgrade Content Hashes in the Background",
            [],
            None,
            "{pace?: pause | light | normal} → {active, running?: {done, total, upgraded}, last?} — cheap to call every frame (the app does): takes in what the background upgrade (`library.upgradeContentHashes`) has read and commits it in batches; reads nothing while paused, and one file at a time with a rest between files when light. Starts the job by itself once per library opening when photos are left on the older content hash",
            super::always,
            pump
        ),
    ]
}
