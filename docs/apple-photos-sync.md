# Apple Photos sync (macOS)

LightCraft can keep a rendered copy of your photos in the Photos library of this Mac, as they look with their edits.
When you edit a photo again, its copy is replaced, so Photos (and iCloud Photos behind it) follows your library.
[Add to Apple Photos](apple-photos.md) hands exported files over once; the sync remembers which picture in Photos is
which photo's copy.

macOS only: on other platforms the menu items and the Settings section are left out, and the commands refuse. The web
build doesn't include it.

> **Not yet tested end to end against a real Photos library.** The engine and the app are tested against a stand-in
> library; the PhotoKit calls compile and are exercised by the [manual test](#manual-test) below, which has not been
> run yet. Please run it after changing `crates/applephotos` or the packaging.

## Using it

- **Choose the photos.** Select photos and choose **Photo → Apple Photos → Keep a Copy in Apple Photos** (also on the
  right-click menu). Or let a rule choose: **Settings → Integrations → Apple Photos → Photos to copy**: edited photos,
  picked photos, or photos rated at least so many stars.
- **Send them.** **File → Sync with Apple Photos Now** sends every photo that has no copy yet, or whose copy shows an
  earlier state. The first sync asks, through macOS, whether LightCraft may use your Photos library.
- **Let it follow.** With **Settings → Integrations → Apple Photos → Sync automatically** (on unless you untick it),
  the sync runs by itself once a first one has been allowed. See [When it syncs by itself](#when-it-syncs-by-itself).
- **See where a photo stands.** Its thumbnail wears a cloud in the marks row, in the grid and the filmstrip: filled
  when the copy is up to date, an outline with an arrow when a copy is still to be sent (the first, or a newer one),
  an outline with an exclamation mark when the last try failed. Pointing at it says which, and why it failed.
  Settings shows the counts for the whole library.
- **Take a photo out.** **Photo → Apple Photos → Remove the Copy from Apple Photos** deletes the copy, which macOS
  asks you to confirm, and keeps the photo out of the sync: the rule no longer adds it. Keep a Copy brings it back.

### When it syncs by itself

- The photo you have open in a photo view is sent when you leave it: back to the grid, or to another photo. If you
  stay on it, two minutes after its last change.
- A photo edited from the grid (its Edit panel, quick develop, settings pasted to many) is sent five seconds after its
  last edit.
- When LightCraft starts, or the library is opened, whatever is left over is sent, including an edit made just before
  quitting.
- A photo that the rule now picks (a new pick, a rating, a change of rule) counts too. So does a change of format,
  quality or size, which sends every copy again.

Choosing a rule such as **Edited** therefore sends every photo it picks within seconds, when a sync has been allowed
before. An automatic run is silent when it goes well. It never asks for the Photos library and never deletes a copy. A
photo that failed is not tried again until it changes or LightCraft starts again; a run stopped with ✕ is not started again for the photos it
had left; after a run that could not go on, automatic syncs wait for one you start. Quitting does not ask about an
automatic run.

### The copy

Each copy is the photo rendered through the export pipeline with its metadata: JPEG, at the quality and size chosen
in Settings (full size by default), in sRGB. New copies go into the album named in Settings (**LightCraft** by
default; empty for none), which is made when missing. Changing the album later affects new copies only.

A copy is out of date when what its pixels were made from has changed: the photo's develop settings (crop and
rotation included), its original file, or the format, quality or size in Settings. A rating, a keyword or a caption
does not make it so: Photos reads a picture's metadata when the picture is added, not when it is replaced.

Replacing a copy is an edit to the same picture in Photos, the way an editing app saves into Photos: the picture keeps
its place, its albums and its favorite mark. Photos keeps the content the picture was added with as its original, so
**Revert to Original** in Photos shows the first copy.

### What is remembered, and where

`apple-photos.json` beside the library lists each photo's copy (the picture's id in this Mac's Photos library, what it
was rendered from, when it was sent), the photos chosen by hand and the photos taken out. It is not part of the
catalog: the ids mean nothing on another Mac. A library copied to a second Mac brings the record with it, so its
photos read as up to date there although that Mac's Photos has no such pictures: after moving a library, run Sync with
Apple Photos Now on the whole library.

LightCraft decides what is in Photos. A run first asks Photos which copies are still there, and makes again the ones
deleted in Photos. Sync with Apple Photos Now does that even when no photo has changed; an automatic run starts only
when something is to be sent. To stop that, remove the
photo from the sync in LightCraft.
A photo moved to Recently Deleted in LightCraft keeps its copy in Photos; it is neither replaced nor deleted.

Videos, photos only browsed in a folder and photos in Recently Deleted have no copy. A photo whose original is
offline waits, without an error, until its drive is back. A photo that could not be sent is tried again by Sync with
Apple Photos Now, and by the automatic sync once the photo has changed or LightCraft starts again.

**Never twice.** While a picture is being added, a file in `apple-photos-adding/` beside the library claims the photo,
and gets the picture's id when Photos answers. It is deleted once the id is in `apple-photos.json`, so a save that
fails, a stopped run, another library or a quit loses no id. If Photos never answered (or LightCraft ended first), the
photo is marked and not sent again by any sync: look for it in Photos, delete it there if it is, then choose Keep a
Copy. An `apple-photos.json` that can't be read, or comes from a newer LightCraft, is left as it is and the sync stops,
saying why. A record that can't be saved is retried, and no run starts until it is.

The copies go to the System Photo Library, the one iCloud Photos uses, whichever library is open in the Photos app:
PhotoKit reaches no other.

## Agents and scripts

| Command | What it does |
|---|---|
| `applePhotos.keep {ids?, wait?}` | Give the selection (or `ids`) a copy and send it now. |
| `applePhotos.remove {ids?, wait?}` | Delete those photos' copies (macOS asks the user) and keep them out. |
| `applePhotos.sync {ids?, wait?}` | Send what is waiting, of `ids` or of the whole library. |
| `applePhotos.settings {automatic?, add?, minRating?, album?, format?, quality?, longEdge?}` | Read or change the library's settings. |
| `applePhotos.status {id?}` | Counts, the run in progress, the last run, and one photo's state. |
| `applePhotos.pump {open?}` | Called by the app as it runs: takes in what a run has done, hands it more, and starts an automatic run. `open` is the photo on screen for editing. |

A run is a background job with a row of kind `applePhotosSync` in the activity stack
([background-tasks.md](background-tasks.md)); ✕ there, or `activity.cancel`, stops it before its next photo.
`wait: true` returns when the run is over, with `last`: `{total, done, added, updated, removed, failed, cancelled,
stopped?, firstError?, seconds, automatic}`. A run asked for while one goes on follows it.

A program that asks macOS for the Photos library must carry the text macOS shows in its question, and the packaged
app's bundle does. A `lightcraft-cli` or MCP server outside that bundle (the stand-alone zip, a `cargo run` build)
refuses and says so. The `lightcraft-cli` inside `LightCraft.app` is not refused by LightCraft; it has not been tried
against a real Photos library. Through the app's control port every command above works.

## How it works

`crates/applephotos` reaches the Photos library through PhotoKit, the system framework for it: it adds a picture
(`PHAssetCreationRequest`), replaces one it added as a content edit (`PHContentEditingOutput` on the same asset) and
deletes pictures (`PHAssetChangeRequest.deleteAssets`). Photos' scripting interface, which Add to Apple Photos uses,
can only import. The crate is one of the four allowed `unsafe` (Objective-C calls, each block with a `// SAFETY:`
note, behind a safe API); it checks that the program has `NSPhotoLibraryUsageDescription` before it asks macOS for
anything, because macOS ends a program that asks without it.

`crates/engine/src/photos_sync.rs` decides which photos are due, renders each on a worker thread (one at a time,
within the export memory limit) and hands the file to the library through a trait, which tests replace with a
stand-in. The app drives it with `applePhotos.pump`.

**Packaged app.** The release app is signed with the hardened runtime, so it carries the
`com.apple.security.personal-information.photos-library` entitlement (`packaging/macos/entitlements.plist`) and the
`NSPhotoLibraryUsageDescription` text (`packaging/macos/Info.plist.in`). A locally built, ad-hoc signed app is a new
app to macOS after every build, so macOS asks again.

**Who can change what.** Any client of the app's control port can start a sync or remove copies. Adding and replacing
need no confirmation once the user allowed the Photos library; deleting is confirmed by the user in macOS each time.
The sync only ever replaces or deletes pictures it added itself, by the ids it recorded.

## When it doesn't work

| What you see | Why, and what to do |
|---|---|
| "LightCraft isn't allowed to use your Photos library…" | Access was refused, or limited to some pictures. Choose Full Access for LightCraft in System Settings → Privacy & Security → Photos, then sync again. |
| "Apple Photos can only be used from the LightCraft app…" | The sync was started from a `lightcraft-cli`, an MCP server or a `cargo run` build outside the app bundle. Use the packaged app. |
| "the change was not allowed when macOS asked" | Don't Allow was answered when macOS asked to confirm. Nothing changed. |
| A cloud with an exclamation mark on a thumbnail | That photo could not be rendered or sent; point at it for the reason. The next sync tries again. |
| "Photos didn't answer in time" | A question from macOS stayed unanswered for ten minutes, or Photos is busy. Sync again. If a picture was being added, see the next row. |
| "Photos may already have this picture…" | Photos was asked to add it and no answer was recorded. Look for it in Photos, delete it there if it is, then Keep a Copy. |
| "could not read …apple-photos.json" | Restore the file, or move it away: then the copies already in Photos are unknown to LightCraft, and are added again. |

## Manual test

On a Mac whose Photos library may take a few test pictures:

1. Package the app (`packaging/macos/package.sh --arch aarch64`) and open it from the Finder with a library that has
   a few edited photos.
2. Select two photos and choose Photo → Apple Photos → Keep a Copy in Apple Photos. Expected: macOS asks for the
   Photos library; after Allow, the activity stack shows the run, a toast says "Apple Photos: 2 photos added", both thumbnails wear
   a filled cloud, and the album LightCraft in Photos holds both pictures.
3. Edit one of them. Expected: its cloud becomes an outline with an arrow. Choose File → Sync with Apple Photos Now.
   Expected: "Apple Photos: 1 photo updated"; in Photos the same picture shows the edit and is marked as edited.
4. Delete the other picture in Photos, then sync again. Expected: it is added again.
5. Choose Remove the Copy from Apple Photos for one photo. Expected: macOS asks to confirm the deletion; after it, the
   picture is in Photos' Recently Deleted and the thumbnail wears no cloud. Then remove the other photo's copy and
   answer Don't Allow. Expected: nothing changes and a toast says so.
6. Settings → Integrations → Apple Photos: choose Edited, with Sync automatically ticked. Open a photo that has no
   copy, edit it and go back to the grid. Expected: it is sent within a few seconds, and macOS asks nothing. Edit
   again, stay on the photo: it is sent about two minutes after the last change. Edit and quit at once, then start
   LightCraft again: it is sent at start.
7. In System Settings → Privacy & Security → Photos set LightCraft to None and sync. Expected: the run stops with the
   text of the first row above; set it back.

## Limitations

- A copy's metadata in Photos is what the photo had when the copy was first added.
- Copies are JPEG, or HEIC (chosen in the settings) in builds that open HEIC, on macOS 14 or later: before it, Photos
  takes only JPEG for a picture it already has. HEIC copies are smaller. The same
  quality number gives a little less fidelity than in JPEG.
- A library set to HEIC and opened in a build that can't write it, or on an older macOS, keeps the setting and sends nothing, and says so in
  Settings, until another format is chosen.
- A change of format replaces each copy in place: same picture, same albums. Photos keeps the version first added, as it
  does for any edit, so existing copies don't get smaller. To replace a copy outright, remove it and keep it again.
- Replacing a JPEG copy with HEIC has not been checked against a real Photos library. If Photos refuses, the copy stays
  as it was and the photo says it failed.
- One Mac: the record is per library folder and per Photos library. Two Macs syncing the same library into one
  iCloud Photos library each add their own copies.
- Changing the album in Settings does not move the copies already made.
- Quitting the app during a run stops it at the photo in progress; the next sync goes on from there. A picture that
  Photos was adding at that moment is marked (see **Never twice** above) instead of being added again.
- Replacing a copy has not been checked for a question from macOS. Deleting one asks, and only you start that.
