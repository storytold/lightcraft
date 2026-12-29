# Long-running tasks and the activity stack

Everything that takes a while runs off the UI thread and shows up in **one** place: the activity stack in the
top-left corner under the top bar (issue #345). Each task has a row with its name, a progress bar (a sweep while
the amount of work isn't known), the count and what it's working on, and ✕ if it can stop. Quitting asks first while
a task that can stop is running. Agents see the same list through `activity.list` / `activity.cancel`, and
`ui.inspect` reports it as `activity`.

On macOS a running job the person started also keeps the Mac awake: `Activity::wake_reason` names the oldest such job
(housekeeping that starts by itself doesn't count: the thumbnail-cache tidy, the GPU check, the focus-point reading,
the face scan, the checks of recent libraries and of raw files and the lens-profile lookup; nor does an Auto Import,
the background preparation of photos or the lens database fetched at start, which keep their `kind` and mark their
row automatic; neither does a job that was asked to stop), the UI tells
the host when that changes (`Services::keep_awake`), and the app holds an `NSProcessInfo` activity (user initiated,
idle system sleep disabled) with that reason until the last job ends, is cancelled or the app quits.
If the host can't take the hold (its helper thread doesn't start), the UI asks again while the job runs, no more than
twice a second; an earlier hold stays meanwhile.
`pmset -g assertions` lists it. A new `kind` that is background housekeeping rather than something the person asked for
goes in `holds_awake` in `activity.rs`; work of a `kind` the person also starts calls `TaskGuard::set_automatic` on the
row when it starts by itself.

The registry is `lightcraft_engine::activity` (`crates/engine/src/activity.rs`, `Session::activity`). The stack is
`crates/ui-egui/src/panels/activity.rs`. Every job that can last more than a moment uses it; **don't add a progress
window, panel or progress toast of your own**. A dialog may still show progress inline (the Synchronize Folder
dialog counts files while it scans), and a toast at the end saying what happened is fine. A view saying its pixels
aren't final isn't progress either: the loupe's "Rendering…" pill (`loupe:rendering`) marks a stand-in or an
out-of-date render on the photo itself, and the render behind it holds no row (a slider drag replaces it many times a
second).

## Adding a task

```rust
use lightcraft_engine::activity::{Cancel, Unit};

// when the job starts, with the cancel flag the worker already checks between files
let guard = app.session.activity.start("export", "Exporting", Cancel::Flag(cancel.clone()));
guard.progress(0, total as u64);

// every frame (or from the worker, through `guard.handle()`)
guard.progress(done as u64, total as u64);
guard.detail(&file_name);
```

- **Keep the guard for exactly as long as the job runs.** Put it in the struct the UI polls (`ExportTask`, `ScanTask`,
  `SyncRun`…), or move it into the worker thread. Dropping it removes the row, also when the worker panics, so a
  dead job never leaves a stuck bar. A worker that only reports progress takes a `TaskHandle` (`guard.handle()`,
  `Clone + Send`).
- **`kind`** is a stable camelCase id that agents filter by (`export`, `import`, `scan`, `sync`, `previews`,
  `download`, `faces`, `cache`, `focus`, `saveMetadata`, `readMetadata`…). **`label`** is a short English name in sentence case ("Building previews"). The stack shows it
  through `tr`, so add the English name only: its translations are added in storytold/craft-i18n.
- **Progress:** `progress(done, total)`. A `total` of 0 means the amount of work isn't known yet, and the bar sweeps.
  `set_unit(Unit::Bytes)` makes the count read "12 of 340 MB"; `Unit::Percent` reads "40 %". The default `Unit::Count`
  reads "3 of 25".
- **Detail:** what the job is on (a file name, a model's name). Detail set by engine code is a name, never a sentence.
  UI code may set translated text.
- **Cancel:**
  - `Cancel::Flag(Arc<AtomicBool>)` adopts the flag the job already checks. The row's ✕, `activity.cancel` and the
    job's own Cancel then all set the same atomic.
  - `Cancel::Yes`: the job polls `guard.is_cancelled()` itself.
  - `Cancel::No`: the job can't stop; it gets no ✕ and doesn't make Quit ask.
  - `set_cancellable(false)` for a phase that has to finish once started (a Lightroom import adding its photos).
- **Quiet periodic work** shows no row: the auto-import folder listing runs every few seconds through
  `tasks::spawn(.., None, ..)`.

## Waiting in line

Jobs that must not run side by side share a lane (`activity::Lane`; for now only the preview builds: Build Previews and
the background Build / Discard Smart Previews). A call that sets `queue: true` while its lane is busy does not fail:
`Activity::enqueue` keeps what it was asked (`Request`: the command and its parameters, with the photos written out)
and `Session::start_waiting` runs it, under the id it had in line, once the lane is free. The engine calls it after
every command and the app every frame. `activity.list` shows a waiting task after the running ones (`waiting`,
`place`, `lane`); the activity stack in the app draws only running tasks. `activity.cancel` takes a waiting task out
of the line, `activity.cancel {all: true}` empties it, and opening another library drops it: the photos it names
belong to the old one. At most `MAX_WAITING` (100) tasks wait. Without `queue` a call is refused while its lane is
busy, as before. A waiting task whose start fails (there is no smart previews folder any more, say) is logged and the next in line goes on.

Image exports wait their turn their own way (`crates/ui-egui/src/export_task.rs`, issue #2965), not in a lane. An
export prepares its photos when it is asked for and keeps them while it waits, so it exports them as they were then,
and it keeps waiting when another library is opened (it still protects the originals of the library it was asked in).
A lane keeps only the request and plans the work when it starts, and drops it on a library switch. A waiting export is
an ordinary row (`kind: "export"`, label "Waiting to export", `waiting: false`) that the activity stack draws with its
✕; `export.queued` in `ui.inspect` counts them. At most `MAX_WAITING` exports wait; one more is refused. Print to PDF
and contact sheets are refused while an export runs or waits.

## Examples in the code

| Job | Where | Shows how to |
|---|---|---|
| Export, contact sheet | `crates/ui-egui/src/export_task.rs` | adopt the job's flag; update the row each frame |
| Build Previews | `crates/engine/src/cmd/previews.rs` | move the guard into the worker thread |
| Slideshow export | `crates/engine/src/cmd/slideshow.rs`, `crates/engine/src/slideshow_export.rs` | an engine command that owns its worker and row; progress from the worker through a `TaskHandle`; results read back by command |
| Folder metadata save / read | `crates/engine/src/cmd/folder_metadata.rs` | a job that needs the session, so a per-frame pump (`folder.metadataPump`) does a few photos at a time (a read's look at a photo's files, which is the packet, the file's orientation and, for a sidecar crop or saved Upright, a probe of the original, runs on one worker) and the row's flag stops it |
| Model downloads | `crates/engine/src/face_download.rs` | report progress through a `TaskHandle` in shared state |
| Lightroom catalog import | `crates/ui-egui/src/lightroom_import.rs` | stop being cancellable for a phase that must finish |
| Face scan, AI Denoise | `crates/engine/src/cmd/face_recognize.rs`, `crates/engine/src/denoise.rs` | a continuous job with no ✕, kept in session state |
| Find Missing Photos (also on Other Drives) | `crates/ui-egui/src/tasks.rs` | a generic background task with a row (`kind: Some(..)`) |
| Show in File Manager, Open Log Folder, a sidebar folder's Show in File Manager (Linux) | `crates/ui-egui/src/menus/files.rs` | a generic background task (`tasks::spawn`, kind `revealFiles`, `Cancel::No`) around a blocking D-Bus call and opener; the row ends when the reveal helper returns (D-Bus answered, or the opener exited or outlived a short grace); only failures the helper reports in that time are toasted, and so is a fallback that opened one folder while other photos are elsewhere |
| Checking a picked denoise model | `crates/ui-egui/src/panels/denoise.rs`, `Session::denoise_inspect_job` | a generic background task (`tasks::spawn`, kind `modelCheck`, `Cancel::No`) whose result opens a dialog only where the user still waits for it, and is toasted anywhere else |
| Reload from Disk | `crates/ui-egui/src/reload.rs`, `crates/engine/src/cmd/reload.rs` | a command split into plan / probe / apply so the app reads the files on a worker thread (`tasks::spawn_tracked`: progress and `Cancel::Flag`); the result is committed through `Session::execute_fn` (undo step, save, XMP auto-write), and dropped for a family and file a later-started reload has already updated (a superseded read still fills missing metadata on selected photos whose recorded content hash matches the bytes it read); `wait: true` runs it in place |
| Read Metadata from File (the selection) | `crates/ui-egui/src/metadata_read.rs`, `crates/engine/src/cmd/xmp.rs` | a command split into plan / read / apply (`xmp::read_plan`, `xmp::read_files`, `xmp::read_apply`): the app reads each photo's packet (a raw without a sidecar is read whole) and probes its original on a worker thread (`tasks::spawn_tracked`: kind `readMetadata`, progress per photo and `Cancel::Flag`; the photos not reached are listed in `failed`); the result is merged through `Session::execute_fn` (one undo step, saved, the sidecars just read not written back), and a photo that was edited, updated or whose file changed meanwhile is left as it is and listed in `failed`; `wait: true`, the CLI and MCP without a window run the engine's command in place |
| Find Similar Photos | `crates/ui-egui/src/find_similar.rs`, `crates/engine/src/cmd/similar.rs` | a command split into plan / measure / apply, whose reads are kept when it is stopped; a control request is answered when it ends (`Outcome::Later`) |
| Looking up lens profiles | `crates/ui-egui/src/lens_db.rs`, `crates/engine/src/cmd/lens_refresh.rs` | One `lensLookup` row counts files across batches. Cancellation stops new reads. Each completed batch enters the catalog journal without an undo step. |
| Reading focus points | `crates/engine/src/focus_scan.rs` | a worker paced by the UI's per-frame pump (`focus.pump {pace}`); `Cancel::Flag`; commits in batches without undo steps |
| Pasted AI masks | `crates/engine/src/segment/paste.rs` | one session-held guard per click (`kind: "segment"`), FIFO waiting rows, selection-count progress and independent cancellation; commit each paste atomically only after every result succeeds and destination settings remain unchanged |
| Auto Settings | `crates/ui-egui/src/auto_settings.rs`, `crates/engine/src/cmd/develop.rs` | a command split into prepare / run / apply: the app reads each target's thumbnail source and runs `auto_tone` on a worker (`tasks::spawn_tracked`: progress per photo, `Cancel::Flag`; a cancel applies nothing); the result is refused when the library, the commit count or a target's settings changed meanwhile (an undo or a live edit changes settings without a commit), else committed as one "Auto" `Op::Batch` through `Session::execute_fn` (undo step, save, XMP auto-write); a photo that can't be read is left out and counted in the toast; CLI, MCP and scripts run the engine's inline command |
| Paste, Paste from Previous and Sync that measure a pasted conversion | `crates/ui-egui/src/negative_task.rs`, `crates/engine/src/cmd/paste.rs` | split as below (`PastePlan`, `PasteRun`; kind `pasteNegatives`) when the paste brings a conversion without its measurement onto photos that have none; a paste that measures nothing runs in place. Each target on Auto white balance that may need a new Auto (measured, or its conversion changed) has it read on the worker from the source `Session::auto_wb_reads` chooses at the plan, the one choice `Session::refresh_auto_wb` and every commit make (a thumbnail-level source in memory, else one fitted from a larger one in memory, else the file); the commit takes those numbers, or the failure of a read that did not load (the photo keeps its white balance), for the targets that need a new Auto and reads no file, also when AI masks of the paste are computed before it; the AI-mask paste then refuses to write if the camera profiles changed since the plan and the plan had a raw to read (`FrameRead::profiled`, decided by what was asked, whether the read loaded or not), as the paste's own `Unchanged` check does. The paste is journaled when it is written (`Session::execute_call`), where its undo step is, as `PasteRun::call`: the asked call with its photos (`ids`) and its source photo (`from`) named and `wait: true`, without its `interaction` serial (checked first), so a replay writes it in place, at that place, onto the same photos (in a session that computes AI masks in the background, a paste with AI masks is pending again and is written when they are ready); the write is refused when that call, planned again then, would paste other settings (Copy again, or the copied groups of the source edited meanwhile). A paste whose AI masks are then computed in the background is journaled, as that call, when those masks commit (`Session::paste_commit`), not when the command returns. One stopped, cancelled or refused, or whose worker died, is not journaled; one applied but not yet saved is. A second paste or sync is refused while one measures, with a toast |
| Convert Negative of several photos, Measure Selection as a Roll | `crates/ui-egui/src/negative_task.rs`, `crates/engine/src/cmd/negative.rs` | a command split into plan / run / apply (`ConvertPlan`, `RollPlan`): the app snapshots each frame's read and settings, reads and measures the scans on a worker (`tasks::spawn_tracked`: kinds `convertNegatives` and `measureRoll`, progress per frame, `Cancel::Flag` checked between frames; a stop writes nothing); `apply` refuses when the library changed, an undo or a redo was made (`Session::rewinds`), the camera profiles changed and the plan had a raw to read (loaded or not), or a frame's settings or file changed meanwhile (edits of other photos let it through; a frame read from a decode made with other camera profiles is not measured), else commits one undo step through `Session::execute_fn`; `wait: true` and the CLI and scripts without a window run the command in place (an MCP call to an open window gets the pending answer: it adds no `wait`) |
| Find Film Defects | `crates/ui-egui/src/film_defects.rs`, `crates/engine/src/cmd/film_defects.rs` | a command split into plan / run / apply: the app reads and searches the scan on a worker (`tasks::spawn_tracked`: kind `filmDefects`, progress per tile, `Cancel::Flag`; a stop adds nothing); the result is refused when the library, the photo's settings, file, lens profile or camera profile changed meanwhile, else added as one undo step through `Session::execute_fn`; `wait: true`, `add: false`, and the CLI and scripts without a window run the command in place |

## Testing

Assert the row (`session.activity.list()`: kind, label, total, `cancellable`), that `activity.cancel(id)` stops the
job, and that the row is gone once the job ends. `crates/ui-egui/src/tests/activity.rs` has the helpers, and the
job-specific tests show the pattern (`tests_sync.rs`, `export_task.rs`, `tests_denoise.rs`…). A row only appears
on screen once its task is 0.5 s old, so tests that click its ✕ wait for `activity:cancel:<id>` first.
