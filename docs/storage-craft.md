# Storage Craft

File ▸ Storage Craft… opens photos stored in Storage Craft and sends the edits back as versions.

## How it works

* **Opening** downloads the file to a linked copy in `Storage Craft/files` in the settings folder and records which
  version it came from (`links.json`).
* **Editing** never changes the photo. Edits go to the XMP sidecar beside it. Each sidecar the library writes (Save
  Metadata to File, or the automatic writes in Settings) is uploaded with the photo version it was made for. Automatic
  writes are sent once edits pause for three seconds.
* **Renaming or moving** a linked photo in LightCraft keeps its link and its sidecar's. Its name in Storage Craft stays.
* **A photo that changed later**, for example in PhotoCraft, still opens with its edits, with a note to check that they fit.
* **Conflicts.** If someone else saved first, both versions are kept in Storage Craft, and the window asks which one is
  current. Nothing is overwritten.
* **Offline or signed out.** Saves stay on this computer and are sent after the next connection, or with **Send Now**.
  Saves made while offline, or while an earlier one is still being sent, arrive as one version with the newest contents.
  Quitting during an upload leaves the save for the next connection.
* **A server without versioning.** The client compares the current version before it uploads and again before it finishes,
  and refuses to replace a version it has not seen. Such a server has no atomic check, so a version that finishes between
  the second comparison and the end of the upload is still replaced.

The client is `crates/storage`. All network and file work runs on its own thread (`Worker`); the window only sends
requests, which first note a save in `links.json`, and reads events. LightCraft and PhotoCraft carry the same client: craft-libs is where shared protocols belong,
but an app's craft-libs pin moves on its own schedule. Change both copies together until it moves there.

## Connecting

Connect opens the browser, where the person signs in with their Craft ID and allows the app. The answer returns to a
listener on this computer (OAuth-style code with PKCE). The access token stays in memory, lasts at most an hour, and is
never written to disk or logged. Storage Craft allows one connection per app and person, so connecting LightCraft
on a second computer ends the connection on the first. **Disconnect** forgets the token here; the server has no call for an
app to end it, so it stays valid there until it expires.

An app sees only its own files until the person picks others with **Choose Files from Other Apps…**, which the server
offers when versioning is on.

## Server setup

The server must list the app in `STORAGE_APPS`:

```json
"lightcraft": {"name": "LightCraft", "clientType": "native", "callbackPath": "/storage/callback"}
```

Keeping both versions of a conflict and choosing files from other apps also need a server that has file versioning and
runs with `STORAGE_VERSIONING_ENABLED=true`. Without it, a save that meets a newer version is refused and stays on this
computer.

For development, `STORAGE_CRAFT_ORIGIN` names another server. Plain HTTP is accepted only for `127.0.0.1`.

## Tests

The tests that need a server start one from a storytold/storagecraft checkout where `npm ci` has run, and skip without it:

```sh
STORAGE_CRAFT_REPO="$PWD/../storagecraft" cargo test -p lightcraft-storage
STORAGE_CRAFT_REPO="$PWD/../storagecraft" cargo test -p lightcraft-ui-egui --lib storage_craft
```

## Limits

* The web build and `lightcraft-cli` have no Storage Craft connection.
* Edits that are only in the library are not sent: use Save Metadata to File, or turn on automatic XMP writes.
* The sidecar of a photo chosen from another app is stored with LightCraft's own files. Storage Craft does not record its
  photo version, and another computer does not find it.
* Get Latest Version and Use Theirs read the newer sidecar over the edits in the library, as one step that Undo takes back.
* A conflict offers no Keep Both, because a photo has one sidecar. The version not chosen stays in its history.
* A photo that the library already has from another folder is not added again, and its edits are not sent.
