# Control protocol

`lightcraft --control 7980` (or `LIGHTCRAFT_CONTROL_PORT=7980`) starts a JSON-lines server on
`127.0.0.1:7980` (loopback only). One request per line, one reply per line, in order:

```text
→ {"id": 1, "method": "engine.execute", "params": {"command": "photo.rate", "params": {"rating": 4}}}
← {"id": 1, "ok": true, "result": null}
← {"id": 2, "ok": false, "error": "unknown command `nope`"}
```

While the window is running, requests are answered on the UI thread between frames (timeout 60 s). A request is given up
if the app has not started it and draws no frame for 5 s. Synthetic pointer input is fed one event
per frame; the same 5 s limit is a delivery stall, restarted whenever the app consumes a batch, so a
many-step drag on a slow frame is not cut off while an app that stops drawing still fails. The reply is then `{"ok": false, "error": "the app drew no frame for 5 s, …"}`,
and the app never runs that request later, so a retry doesn't do it twice. This happens on
Wayland when the window is on a hidden workspace or minimized: the compositor sends no frame
callbacks, so the app's loop is paused. Keep the window on screen while you drive it, or use
headless snapshots or `lightcraft-cli mcp` without `--connect`. A request that has already started
(a long command blocks frames) still gets the full 60 s.

When the window closes on GPU device loss, the control channel and the agent link can answer while
saves or Trash settlement hold up exit. A pending `app.quit` is acknowledged and vetoes automatic
recovery. Other pending requests get a closing error. Requests already abandoned stay abandoned.

Connections close after five minutes without incoming bytes while the server is waiting for
input, including in the middle of an unfinished request line. This allows pauses between
automation commands while releasing abandoned connection slots. An idle read timeout gets one
reply without an `id`, then the connection closes; incomplete input is never dispatched:

```text
← {"ok": false, "error": "control connection idle read timed out; closing the connection", "closed": "idle"}
```

This is a socket read inactivity limit, not a total connection lifetime: a peer that keeps
sending bytes can keep it open. Waiting for an already-dispatched command's reply does not
count as idle reading and retains the request timeout above.

Reconnect before sending another request after an idle close. A request sent just as the
connection expires crosses the notice: the client reads the notice where it expects the reply.
The server reads nothing after its idle timeout, so that request never ran, and `"closed": "idle"`
(only on this notice) says it is safe to send it again, once, on a new connection. Apps from
before the marker send the same notice without it; match its exact `error` text for them. MCP
connect mode does both: it detects closed connections before sending and reconnects, and
resends a request that crossed the idle notice once. Any other lost connection after sending a
request leaves its outcome unknown, and the client must not blindly replay it.

**Only requests are read.** Every line must be a JSON object with a string `method` (`id` and `params` are
optional; blank lines are skipped). Anything else — text that isn't JSON, a JSON array or number, an object without
`method`, invalid UTF-8, or a line longer than 4 MiB — gets one error reply
(`{"ok": false, "error": "… closing the connection"}`) and the server **closes the connection**; nothing sent after
it on that connection runs. This keeps an HTTP request (for example a web page's cross-origin `fetch` to
`127.0.0.1:<port>`) from smuggling a command in its body: its request line is rejected first. Junk never reaches the
UI thread, and at most 16 connections are served at once (further ones get an error line and are closed). Clients
that hit an error reply should reconnect. The `--control` port has no authentication, so only enable it when you need it; the agents' server
above has. The MCP server's connect
mode ([mcp.md](mcp.md)) is a thin layer over this channel. A client can't choose a program for LightCraft to start:
`photo.editInExternal`, `photo.editInPhotoCraft` and `photo.openOriginalInExternal` take an `app` only when it names the
editor set in Settings ▸ External Editing again, or PhotoCraft (by name or by the location set there, and it
then starts the PhotoCraft Settings names); an empty `app` is the same as none, and an `app` that is not a string is refused. Neither `ui.set` nor typing or pasting there
(`ui.text`, `ui.key`, `ui.clipboard`) changes which editors those are. While the user types in one of those two fields,
input that may edit text waits for a frame without the user's typing; `ui.move`, `ui.hoverWidget`, `ui.scroll` and
`ui.zoom` edit nothing and go ahead, unless the client still holds a modifier from an earlier `ui.key` or click; the
`modifiers` given with a `ui.scroll` do not make it wait. A paste of the system clipboard a client
asks for, by `ui.clipboard` or from a field's menu, is taken back if it lands in one of those fields, one host paste for
each request; when the host never answers (an empty clipboard), the user's own next paste there is taken back instead. A
prompt that drops the host's answer still counts it as answered. Implementation:
`crates/ui-egui/src/control.rs` (methods) and `apps/lightcraft/src/control_server.rs` (transport).

## Agents in the open window

Besides `--control`, the app serves the same methods to AI agents while it accepts agents in its window
(Settings › AI Agents shows whether it does). That server is the framework's (`craft_automation::server`, run by
`craft_automation::agents::AgentLink`; LightCraft's side is `crates/ui-egui/src/agents.rs`), not this one:

- it listens on `127.0.0.1` on Settings › AI Agents › Control Port (0: any free port) and publishes the port, its
  process id and the token file in `agent-connection.json` in the settings folder;
- every connection signs in first, with the token in `agent-control.token` (owner-only) or, as `lightcraft-cli mcp`
  does, with the challenge handshake (`auth.challenge`, then `auth {proof}`), in which the token never crosses
  the wire; a connection that doesn't sign in gets nothing run;
- request lines are capped at 1 MiB and reply lines at 8 MiB;
- it stops, and the file goes, when the app stops accepting agents.

Requests then run through the methods below, the same as on `--control`. With `--control` the app runs no
agent server. `ui.inspect` reports the link under `agents`: `port`, `launchFlags`, `error`, `mcpFlag` and
`allowed` (the window accepts agents now). See [mcp.md](mcp.md#agents-in-the-open-window).

## Isolated automation profiles

Set `LIGHTCRAFT_CONFIG_DIR` to a fresh directory to isolate UI preferences, app logs, the emergency
panic log, the GPU initialization marker, camera profiles and default model folders. The nonempty
value is used as the complete settings directory. Unset retains the normal platform paths; an explicit
empty value disables the settings directory, and with it the emergency panic log (panics then go to
standard error only).
Explicit model-directory environment variables still take precedence over their defaults.
Also pass `--library DIR` with a separate scratch library: the configuration override does not change
the default photo-library location. Do not use `--memory` or `LIGHTCRAFT_NO_PREFS` when testing persistence.
Pass `--no-update-check` as well: the startup check for a newer release (a request to GitHub) is skipped, so a
throwaway run makes no network request at start, and a newer release can't open the update prompt, which takes the
keyboard. Help ▸ Check for Updates… (`app.checkForUpdates`) still checks when asked.

A native acceptance run must reject the stderr message `rendering headlessly`: `ui.screenshot`
automatically uses the CPU fallback after two seconds without a presented frame. That fallback is useful
for headless scripts, but cannot establish native-window acceptance. Control input injects egui events;
it does not establish operating-system input delivery or screen-reader acceptance.

On macOS, the native menu owns its keyboard accelerators. `ui.key` injects egui key events and
does not synthesize the Cocoa menu events for those shortcuts. Use `ui.menu.invoke` with the
command ID (for example `edit.undo`, `edit.redo`, `view.filmstrip` or `view.leftPanel`) to test
their command behavior. That API invokes the app command dispatcher directly; it does not traverse
Cocoa menu dispatch. Native menu activation and keyboard accelerator delivery require a separate test.

Before capturing a finished Detail view, poll `ui.inspect` until the expected `loupe.photo` is active,
`loupe.source` is `render` or `cached`, `loupe.pending` is false, and the render queues are empty — or until
`loupe.failed` is set: that photo's render failed, and what is on screen is all there will be.
For the loupe, `cached` is a prior view render keyed by the current photo and develop settings;
`thumb`, `small` and `embedded` are separate fallback sources. A presented frame can otherwise
contain an in-progress rendering placeholder. Require loaded thumbnail textures only when the
filmstrip is visible.

## Methods

| Method | Params | Result |
|---|---|---|
| `engine.execute` (alias `ui.menu.invoke`) | `{command, params?}` | Run any engine or UI command (see `engine.commands`). `develop.beginInteraction` returns `{interaction: number}` (the interaction's serial). Interaction-scoped commands (`develop.set`, `crop.*` drags, `develop.endInteraction`, `develop.cancelInteraction`, and any other command run during an interaction) accept an optional `interaction` integer; when supplied, the engine rejects the request without applying it or ending the live interaction if that serial was replaced (`interaction <n> was replaced by interaction <m>`) or has already ended (`interaction <n> has ended`). Omitting `interaction` keeps the unscoped behaviour. A serial that was never issued is rejected as `unknown interaction <n>`. The check is made by the engine for the commands it runs; the desktop app handles some commands itself (UI commands, and `develop.auto`) without it, so `interaction` has no effect there. |
| `engine.executeWithTrash` | `{command, params}` | Use for `library.emptyRecentlyDeleted` with `files: "trash"` so older desktops reject the request before removing records. |
| `engine.executeWithFileTypes` | `{command, params}` | Same as `engine.execute`, only for `library.importLightroom` / `file.importLightroom` with `fileTypes` or `library.inspectLightroom` with `typesOnly`; an older app refuses the method instead of ignoring the option |
| `engine.executeWithColorArea` | `{command, params}` | Same as `engine.execute`, only for `mask.sampleColor` with `x2` or `y2` (the opposite corner of an area); an older app refuses the method instead of sampling the first corner alone. The CLI and MCP use it automatically for such a call; do not retry a refused one with `engine.execute` |
| `engine.executeWithClippingEnd` | `{command, params}` | Same as `engine.execute`, only for `view.clipping` with `which`; an older app refuses the method instead of switching the warnings of both ends. The CLI and MCP use it automatically for such a call; do not retry a refused one with `engine.execute` |
| `engine.commands` | — | Engine + UI commands: id, label, menu, shortcut, params doc, enabled. Engine entries also include `read_only`. UI-only entries omit it; treat missing as an edit. `read_only: true` means the command itself makes no edit, but a call can still advance queued work, such as retrying an earlier save. Internal caches may refresh. |
| `ui.menu.list` | — | Menu entries (flat: id, label, menu path, shortcut, enabled) |
| `ui.menu.tree` | — | The menu bar as shown (File … Help): items `{id, params?, label, shortcut?, enabled, checked?}`, separators, submenus — the model behind the native macOS menu bar and the in-window menus |
| `ui.inspect` | — | UI state, window, `loupe` (`source`, `pending`, `failed` = why its render failed, else `null`, and `region: {full, window, pending}` when a zoomed view also renders the window on screen at no more than 100 % — `full` is the frame it is cut from, `window` its `[x, y, w, h]` — and `regionBefore` for the Before side of a Before/After view), canvas/image rects, `scroll: {grid, filmstrip}` (scroll offsets in points, `null` until drawn), active photo, selection, perf (`frameMs` = layout, `logicMs` = per-frame logic before it, `updateMs` = both, `maxUpdateMs`, `fps`, render queue …, `gpu` = adapter in use, `gpuReason` = why renders don't use the GPU, `gpuFallback` = latest render redone on the CPU and why, `gpuWindowDevice` / `screenTextures` / `mainOnGpu` = renders run on the window's device / can be drawn from the GPU / the loupe shows one now — see `docs/gpu-pipeline.md`, `loupeSteps` = how the loupe showed each photo it was stepped to, measured on the frames it drew: `{steps: [{photo, anyMs, anySource, fullMs, fullSource, sharpMs, dwellMs}], total, current}` — ms from the step to the first frame with anything of the photo, with a full-size picture (`embedded` camera JPEG, `cached` or `render`), and with LightCraft's own render; `dwellMs` is how long it stayed, the latest 256 steps; `total` counts every step finished since launch, a cursor that keeps rising when old steps leave the list; `thumbsMade` = photos given a grid thumbnail since launch (never lowered when old thumbnails are evicted, unlike `thumbTextures`); `previewCache` = the rendered-preview cache: `memEntries` / `memBytes` in memory, the disk cache's `diskHits`, `diskMisses`, `diskWrites` and `diskBudget` (bytes; all `null` without a library on disk), and `loupeEdge` (longest side in pixels, used to check whether existing previews fit. Automatic builds round new views up in 512 px steps between 2048 and 8192 px)), status, memory (bytes per cache, see `library.memory`; plus stage caches — `budgetBytes`, `trimmed`, `sharedSourceBytes` (the one device copy of a big original), `hazeMapBytes` (the shared CPU cache of whole-frame Dehaze maps) — textures, and `thumbnails`: `count`, `bytes`, `budgetBytes` (the bytes, a quarter of the memory budget, past which the grid's thumbnail textures off screen are dropped; those on screen stay over it) and `failed` (the thumbnail failures remembered so the grid doesn't ask for the file every frame; past 1,024 those of photos off screen are dropped)), `export: {running: {total, done, current} \| null, queued, last}` (`queued` = exports waiting their turn; `last` = the latest export's `{files, cancelled, applePhotos, warning}`, or `{files: [], total, cancelled, error, warning}` for a waiting export that could not start), `notices` (the texts of warnings waiting to be shown, e.g. a damaged settings file, a library that was upgraded, or once per session the drive holding the preview cache running low; `noticeHeading` is the English heading of the one on screen, the first of them, e.g. `Settings file problem`, `Library upgraded`, `Drive almost full`, `Map source unavailable`, `null` when none is on screen (a quit prompt is shown before notices, and a low-disk notice of the library open before is not shown); OK = `button:noticeOk`, and the low-drive notice's `button:noticeSettings` opens Settings ▸ Performance), `quitPrompt` (why quitting was stopped: tasks that would be cut short are running — `button:quitAnyway` cancels them and quits, `button:quitCancel` keeps working — or unsaved changes: `button:quitRetry` / `button:quitAnyway` / `button:quitCancel`), `import: {done, total, imported, cancelled} \| null` (an import runs on a worker thread), `tasks` (other background work: `Find Missing Photos`, `Auto Import`), `activity` (every long-running task in flight, same shape as `activity.list` (including tasks waiting in line, which have no row); the activity stack in the top-left corner shows the running ones, and a row appears once its task is 0.5 s old, ids `activity:row:<id>`, ✕ = `activity:cancel:<id>`, `activity:more` expands past 3 rows), `fileDialogs` (commands waiting on a native file dialog, which runs off the UI thread; they run again with the answer when it closes), `copied` (the text the UI last put on the clipboard, `null` until something is copied) |
| `ui.widgets` | `{filter?}` | On-screen widgets `{id, rect: [x, y, w, h]}` (screen points) |
| `ui.clickWidget` / `ui.dragWidget` / `ui.hoverWidget` | `{id, count?, button?, fx?, fy?, alt?, shift?, cmd?, ctrl?}` (`button: "right"` right-clicks; `count` is capped at 16; the modifiers are held for the click or drag, e.g. `alt: true` on a sidebar triangle opens or folds the row with all the rows inside it; in Local it folds them and opens the one row) / `{id, fx?, fy?, toX?, toY?, dx?, dy?, steps?, alt?, shift?, cmd?, ctrl?}` (steps are capped at 1000) / `{id, fx?, fy?}` | Real egui input on a widget (hover: the pointer rests on it, e.g. for preset/profile previews). `fx`/`fy` are fractions of the registered rect and may lie outside `[0,1]`; the resulting point must still be inside egui's clipped interaction rect, and a non-finite fraction or resolved point is rejected before any input is queued. Geometry comes from the latest completed layout; if the widget moves before the first event or before a press, or its latest clipped rect no longer contains the point, the request fails with an error instead of clicking another widget or retargeting. A target below an ordinary modal dialog may succeed as a no-op or a backdrop click, because egui routes that input to the dialog; a target covered by a non-modal overlay fails. The blocking library-problem/launch-list window is explicit: its dim takes the modal layer, but a background target fails instead of reporting a no-op success, and only that window's own controls (`button:library…`) pass. Its creation frame is shielded and redrawn with empty input like a prompt's, so background text/pointer input cannot act while the new modal areas settle. A quit prompt or settings notice is a real egui modal scope with a foreground backdrop. Only its own buttons (`button:quit…`, `button:noticeOk`) accept a `ui.clickWidget`; background targets fail, and background keystrokes, text/clipboard input, wheel/zoom input and AccessKit actions are dropped before panels see them. The prompt itself takes Tab/Shift+Tab, Enter/Space on the focused button, and Escape/Enter for the safe default Cancel; AccessKit Focus/Click works when targeted at a prompt button. Its first creation frame (including a Tasks→Unsaved or notice→next-notice transition) is shielded and redrawn with empty input, so a press/release in that frame, or a held press from before it, cannot act underneath it; a synthetic drag already in progress is canceled. Once settled, raw `ui.click`/`ui.drag`/`ui.pointer` and backdrop clicks are still delivered to the prompt backdrop as no-ops, and the prompt's own button clicks work normally. The area/layer check cannot see a different widget covering the point in the same layer. A `ui.clickWidget` whose widget disappears before its release also fails, after canceling the pointer press without a click or drag (the same rules apply when a click spans several host frames) |
| `ui.revealWidget` | `{id}` | Scrolls a Keyword List row into view: `keywordRow:<keyword>` or one of its controls (`keywordRowToggle:`, `keywordCheck:`, `keywordShow:`). The levels above the keyword open, and the next frame shows the row, so a following `ui.clickWidget` or `ui.hoverWidget` finds it. Only the rows near the view are built and listed in `ui.widgets`, so a script reveals a far row first. Fails, saying why, for any other widget, when the Keyword List is not shown, for a keyword the library does not have, or for one the list's filter leaves out |
| `ui.move` / `ui.click` / `ui.drag` | `{x, y, count?, button?}` / `{x, y, toX, toY, steps?}` | Raw pointer input, screen points (the same click and step caps apply). In every pointer and scroll gesture a number other than `count` and `steps` must lie between −1,000,000 and 1,000,000, or the request is refused and queues nothing |
| `ui.pointer` | `{events: [{kind: down\|drag\|up, x, y}], alt?, shift?, cmd?}` | Gesture in normalized image coordinates (Detail view) |
| `ui.key` | `{key, action?: press\|down\|up, cmd?, shift?, alt?, ctrl?}` | Key press (default), or the key going `down` and staying held until an `up` (Space held over a `ui.pointer` drag); while a prompt is up only its Tab/Shift+Tab, Enter, Space and Escape are delivered, every other key is dropped |
| `ui.text` | `{text}` | Text input; `text` must be a string (`""` is allowed), else the call fails |
| `ui.clipboard` | `{action: cut\|copy\|paste, text?: string}` | Cut, copy or paste in the focused text field, as the system does for ⌘X / ⌘C / ⌘V; `paste` pastes `text`, or the system clipboard without it. Refused when no text field has the focus (outside one, ⌘C / ⌘V are the commands `develop.copy` / `develop.paste`), and `paste` without `text` is refused in Settings ▸ External Editing's PhotoCraft and Other editor fields: the programs Edit In starts are the user's to choose. If the focus has moved into one of those two fields by the time the host's paste arrives, that paste is taken back there too. In the desktop app cut and copy write the system clipboard. Refused while a prompt or the blocking library window owns input, including a window in its creation frame. A `paste` without `text` queues egui's `RequestPaste` viewport command for the host: egui 0.37 gives that command no completion/correlation id, and egui-winit emits a later `Event::Paste` only for non-empty text (or a `PasteImage` fallback; asynchronous clipboard reads finish later), so the reply confirms the request was queued in egui, not that the host dispatched it or that it was delivered; a barrier created after the request can drop that later event. `paste` with `text` is synthetic and is canceled like other injected input. `ui.inspect` → `copied` is the text the UI last put on the clipboard |
| `ui.scroll` | `{dx, dy, source?, unit?, phase?, cmd?, ctrl?, shift?, alt?}` | Wheel / two-finger scroll at the current pointer; pans over the image, modifier-scroll zooms. `source` is `unknown` (default), `wheel`, `trackpad` or `momentum`; `unit` is `point` (default), `line` or `page`; `phase` is `move` (default), `start`, `end` or `cancel`. Wheel/line events drive the grid/filmstrip one-third wheel step and the loupe's notch zoom; trackpad/momentum phases drive kinetic scrolling and rubber-band boundaries. Invalid values are refused and queue nothing |
| `ui.zoom` | `{factor}` | Pinch zoom at the current pointer (positive scale multiplier; 1 = unchanged). Position it first with `ui.move` or `ui.hoverWidget` |
| `ui.set` | partial UI state, e.g. `{"view": "detail"}` | Resulting UI state. Refused when it would change `settings.externalEditor` or `settings.photocraftPath`, the programs Edit In starts: only the user sets those, in Settings ▸ External Editing. Also refused: a `maskOverlayCustomColor` that is given, is not `null` and is not one of the five preset colours, while it differs from a `maskOverlayColor` that is not a preset either, since the colour in use is then the custom colour (`null` and a preset-valued one are accepted). A `maskOverlayColor` that is not a preset becomes the custom colour, and one given without `maskOverlayCustomColor` keeps the custom colour in use, as `view.maskOverlayColor` does |
| `ui.dialog.confirm` / `ui.dialog.cancel` | — | Close the open dialog (confirm runs its action; Synchronize Folder with no actions returns `{"upToDate": true}` after a Full scan or `{"mode":"fast","namesUnchanged":true,"sidecars":…}` after a Fast scan. Use `engine.execute` with `view.syncMode` and `{"mode":"fast"}` or `{"mode":"full"}` to remember the choice and restart an open scan) |
| `ui.resize` | `{width, height}` | Resize the window |
| `ui.dropFiles` | `{paths: [..], hover?}` | Files dragged from the file manager. `hover: true` makes every following frame report `paths` as hovered over the window (the drop card appears, `ui.widgets` lists `dropOverlay`) until another `ui.dropFiles` replaces them; `{paths: [], hover: true}` ends the hover. Without `hover` the files are dropped: the hover ends and the next frame receives them as dropped files, exactly as an OS drop arrives (photos and folders open the import review, or import at once with Settings ▸ Import ▸ Import dropped files without review). An empty path stands for a file whose path the platform doesn't tell |
| `ui.zoomFactor` | `{factor}` | Set the interface scale (0.5–3; egui's zoom keys are off, Cmd+= / Cmd+- zoom the photo) |
| `ui.screenshot` | `{path?, headless?}` | `{path, width, height}` once the frame (with finished renders) is captured. A `path` that did not exist when the request was admitted is written with create-new semantics and is never replaced if a file (including a newly imported original) appears there while the capture is queued; an existing ordinary file may be refreshed. `headless: true` draws the UI on the CPU (no compositor needed); a windowed capture that gets no frame within 2 s falls back to headless automatically. While the loupe still waits for a render, `ui.widgets {filter: "loupe:rendering"}` lists its "Rendering…" pill; `loupe:renderFailed` is the pill saying a render failed behind a stand-in; Compare and Reference panes have their own (`compare:rendering:<pane>`, `compare:renderFailed:<pane>`) |
| `engine.execute {command: "app.export", params}` | export params (see `docs/mcp.md`), plus `preset`, `dir` / `path`, `ids`, `background`; `destinationMode: "sameAsOriginal"` writes each photo into its original's folder (+ `subfolder`) instead of `dir` | Writes the files and returns `{files, counts}` (`counts`: how many were `written`, are `upToDate`, were `skipped` and `failed`; a file left as it is is `{skipped: path}`, with a `reason` under `conflict: "update"`, see `docs/mcp.md`; `files`: one `{path, width, height, bytes, sidecars}` per file, plus `gpuFallback` — why that render fell back from the GPU to the CPU — when it did; see `docs/gpu-pipeline.md` — and `locationRemoved` — why the location was taken out of that file when the saved locations may be missing entries, so which are private isn't known; see `docs/map.md`), `quality` — the JPEG quality a `limitKb` size limit settled on — on each JPEG written with one, `transparencyWarning` on an SDR PNG, TIFF or WebP written from a Smart Preview when the original could carry transparency, and `warning` when the subfolder's `{album}` comes out empty (no album is shown, or the album's name has nothing usable in a folder name; not for one photo to an exact `path`), saying where the files go instead. `notSaved` — the error — comes beside `files` when the library could not save the History boundaries of the files written (the export still succeeded, and the change stays queued; see `docs/mcp.md`); with `background: true` it is in `ui.inspect` → `export` → `last`. A batch continues after a photo that fails while it is exported (a missing original, for one) and lists it as `{photo, file, error}` in `files`, and a batch where every photo fails is an error; a photo that can't be prepared (a generated demo photo exported as Original, an export too large for the computer's memory) makes the whole request an error before anything is written; a failed single-photo export is an error. With `background: true` (what the Export dialog and menus use) it returns `{background: true, total}` (plus that `warning`) at once and the batch runs on a worker thread and can be cancelled during Update’s destination preflight — poll `ui.inspect` → `export`, whose `last` repeats the `warning` and whose finish toast shows it. There a photo that fails while it is exported (even the only one, or every one) does not make the request fail: `export.last.files` lists each as `{photo, file, error}`. Asked for while another export runs or waits, it waits its turn (a "Waiting to export" row; ✕ drops it) and returns `{background: true, total, queued}` (plus that `warning`), `queued` being the exports now waiting, this one included (`ui.inspect` → `export.queued`); at most 100 wait, and one more is refused. One that can't start when its turn comes says why in `export.last` (`error`) |
| `engine.execute {command: "app.exportPrevious"}` | — | Exports the selection with the last export's settings, as `app.export` with those settings (so `background: true` when they came from the Export dialog). When those settings export to a specific folder and there is a photo to export, the desktop app first checks that folder on a worker thread and answers once the check is done (with no photo it answers with the error at once, a "same as original" destination has no folder to check, and a headless host checks in the same call: none of these waits for a worker, and a foreground export is answered when it has finished): with what `app.export` then returns, with `{dialog: "export"}` when the folder is gone and the Export dialog opened to choose another, or with the error (the folder is not a folder or can't be read, the folder is gone while another dialog is open, so close that dialog and ask again, the export settings or library changed during the check, or what `app.export` itself refuses; the window toasts it too). What `app.export` returns is either its result, `{files}`, when the settings export in the foreground, or, for a background export, only its acceptance: `{background: true, total}` (plus `warning`) without waiting for the files, with `queued` when another export runs or waits, so it waits its turn. That export then reports like any background export: `ui.inspect` → `export` shows it running or queued, and `export.last` describes the most recent export to finish (or a waiting export that could not start), which is not necessarily this one when exports overlap. A check that takes longer than the 60 s reply limit is answered `timeout` although the export may still run afterwards. Asked again while the check runs, it is refused |
| `engine.execute {command: "photo.openOriginalInExternal"}` | `{ids?, app?}` | Hands each photo's original file (the selection's without `ids`, up to 50) to the editor set in Settings ▸ External Editing. The desktop app checks the files on a worker thread and answers when the editor was started: `{opened: [{id, path}], skipped: [{id, reason}], app, failed}`, or the error when nothing could be opened, the check was stopped (`activity.cancel`), or another library was opened or the editor changed in Settings meanwhile (nothing is opened then). A headless host checks in the same call. A check that takes longer than the 60 s reply limit is answered `timeout` although the editor may still start afterwards. Asked again while a check runs, it is refused |
| `engine.execute {command: "activity.list"}` | — | The long-running tasks in flight (imports, exports, preview builds, downloads, the face scan…), oldest first: `{tasks: [{id, kind, label, done, total, unit, detail, cancellable, cancelling, ageMs, waiting, place, lane}]}`, then the tasks waiting in line for one of their lane (`waiting: true`, `place` 1 = next in its lane, `lane: "previews"`, `done` and `total` 0; `queue: true` on `library.buildPreviews` / `library.smartPreviews` puts a build there instead of refusing it); `total` 0 = not known yet; `unit` is `count`, `bytes` or `percent`; `label` is English (the app shows it translated). An image export waiting its turn is not in a lane: it is an ordinary row (`kind: "export"`, label "Waiting to export", `waiting: false`, `done` 0 of its photo count) that the activity stack shows with ✕ (see `docs/background-tasks.md`) |
| `engine.execute {command: "map.tileSource"}` | `{}`, `{id: "osm"\|"opentopomap"\|"esri-streets"\|"esri-topo"\|"offline"}`, `{offline: true\|false}` or `{urlTemplate, attribution, maxZoom?, id?}` | The map's tile source (OpenStreetMap by default; custom `https://` templates with `{z}/{x}/{y}` only; the Esri styles need an ArcGIS API key (`map.setEsriKey`) and are refused without one, see `docs/map.md`), saved with the library preferences → `{id, label, urlTemplate, attribution, maxZoom, userAgent, offline, custom, saved, notice, esriKeySet}`; `saved`/`notice` name a stored source the map can't use (it shows OpenStreetMap) |
| `engine.execute {command: "map.setEsriKey"}` | `{key}` (`""` or null removes it) | The ArcGIS Location Platform API key for the Esri map styles, kept in the config folder (`map-keys.json`), never journaled; shape-checked only (no network call) → `{esriKeySet, notice}`. The key itself is never reported, by this or any command |
| `engine.execute {command: "map.providers"}` | — | The tile sources the map offers now → `[{id, label, maxZoom, attribution, offline, current}]` |
| `engine.execute {command: "map.cacheInfo"}` | — | The on-disk tile cache → `{bytes, tiles, capBytes, dir}` (`dir` null: no disk cache) |
| `engine.execute {command: "map.clearCache"}` | — | Deletes every cached tile (all sources) → `{bytes, tiles, dir}` deleted |
| `engine.execute {command: "map.state"}` | — | The Map view as drawn last frame (app only) → `{lat, lon, zoom, maxZoom, source, offline, attribution, shown, canvas: {x, y, width, height}, filmstrip, pins: [{ids, count, selected, x, y, lat, lon}], clusterCount, clusterMs, withGps, withoutGps, lockMarkers, movingPin: {id, x, y}, hovered, drop: {count, x, y, lat, lon}, miniMap: {photo, lat, lon, zoom, rect, pin, tiles}}` (`miniMap`: the Info panel's map, null when not drawn); `selected` is how many of a pin's photos are selected, `x`/`y` are screen points, at most 500 pins listed. See `docs/map.md` |
| `engine.execute {command: "map.fit"}`, `map.setView`, `map.zoomIn`, `map.zoomOut` | `map.setView {lat?, lon?, zoom?}` | The Map view (UI commands): fit the photos with a position; set the centre (lat −90…90, lon wrapped) and zoom (0…24, shown within the source's own range), anything else refused; one zoom level in / out → the map state |
| `engine.execute {command: "map.search"}`, `map.find` | `{query, limit?}`, `map.find {query}` | The map's search: typed coordinates, else places from the offline place names (name prefix first, then a later word's, most populous first) → typed coordinates: `{coordinates: {lat, lon}, places: []}`; a place name: `{places: [{name, state, country, iso, lat, lon, population}], attribution}`; `map.find` (UI command) centres the map on the first and shows the search pin (`""` removes it) → the map state |
| `engine.execute {command: "map.lockMarkers"}` | `{on?}` | Lock Markers on / off, toggles without `on` (UI command; ⌘K / Ctrl+K in the Map view; `map.toggleLock` and `map.lock` are older names) → `{on}` |
| `engine.execute {command: "map.showPins"}` | `{on?}`; `map.showLocations {on?}`; `map.settings` | Hide Pins (H in the Map view) and the saved locations list (O) on / off, toggling without `on` → `{on}`; `map.settings` opens Settings ▸ Map (UI commands) |
| `engine.execute {command: "map.locationFilter"}` | `{mode?: visible\|tagged\|untagged\|none}` | The Map view's location filter (UI command): narrows the photos in view over the library's filter while the Map view is shown → `{mode, visible, tagged, untagged, all, area, countMs, shown}`. See `docs/map.md` → Location filter |
| `engine.execute {command: "map.locations"}` | `map.location.add {name, lat, lon, radius?, private?}` or `{name, fromSelection: true}`, `map.location.update {id, …}`, `map.location.remove {id}`, `map.location.photos {id, inView?}`, `map.locations.confirm {}` (keep the list after entries were left out: `incomplete`); app: `map.location.show {id}`, `map.location.select {id}`, `map.location.new {name?}` | The library's saved locations (`locations.json`) → `{locations: [{id, name, lat, lon, radius, private, folder, photos, inView}], count, folders: [{id, name, parent, open, photos, inView}], incomplete, countMs}`. Not undo steps. See `docs/map.md` → Saved locations |
| `engine.execute {command: "map.folder.add"}` | `{name, parent?}`; `map.folder.update {id, name?, parent?, open?}`, `map.folder.remove {id}`, `map.folder.photos {id, inView?}`; `map.location.add` / `.update` take `folder` (null: the top level) | Folders of saved locations, nested at most 16 deep: a folder never goes inside itself or a folder it holds; deleting one moves what it holds up to its parent; a folder's counts cover every location inside it, at any depth, each photo once. `map.folder.add` / `.update` → the folder `{id, name, parent, open, photos, inView}`, `map.folder.remove` → `{removed, name, movedTo}`; when `locations.json` can't be written they still succeed with the change made in memory only and add `notSaved`: the error (the write is retried until it lands, and the library won't close before it does). Not undo steps |
| `engine.execute {command: "map.trackLog"}` | `{path?, gpx?, active?, offset?, clear?}`; app: `map.loadTrackLog {path?}` (a worker thread), `map.trackLog.autoTag {offset?}`, `map.trackLog.setOffset {offset?}`, `map.trackLog.fit` | The Map view's track log (session only) → `{loaded, path, name, points, tracks, active, start, end, duration, offset, startLocal, endLocal, generation, …}`; `photo.autoTagTracklog {loaded: true}` tags from it. See `docs/map.md` → Track logs |
| `engine.execute {command: "photo.setGps"}` | `{ids?, lat, lon}` | Sets the photos' position (default: the selection), one undo step "Set GPS Coordinates"; lat −90…90, lon wrapped into −180…180, unknown ids refused → `{updated, lat, lon}`; what a drop on the Map view runs |
| `engine.execute {command: "photo.removeGps"}` | `{ids?}` | Clears the photos' position (default: the selection), one undo step "Remove GPS Coordinates"; unknown ids are refused; `photo.clearGps` is its older name → `{changed, cleared}` |
| `engine.execute {command: "activity.cancel"}` | `{id}` or `{all: true}` | Asks the task (or every cancellable one) to stop at its next file or photo (a waiting task leaves the line and never runs; `all` empties it) → `{cancelled: n}`; an unknown id (it may have just finished) or a task that can't be cancelled is an error |
| `ui.render` | `{id?, size?, path?}` | Render a photo (PNG to `path`), `{width, height}` |
| `engine.execute {command: "slideshow.layout"}` | `{margins?, marginLeft?, …, zoomToFill?, strokeBorder?, castShadow?, backdropColor?, colorWash?, backgroundImage?, …}` (see `engine.commands`) | The slideshow's slide layout (Layout, Options, Backdrop), saved with the library; omitted keys keep their value, `{}` reads it; out-of-range numbers are clamped, a wrong type or unknown key is refused and nothing changes |
| `engine.execute {command: "slideshow.overlays"}` | `{identityPlate?: {enabled?, text?, image?, size?, color?, opacity?, anchor?, offsetX?, offsetY?, relativeTo?, behind?}, ratingStars?: {enabled?, color?, size?, anchor?, …}, texts?: [{text?, size?, color?, opacity?, anchor?, offsetX?, offsetY?, relativeTo?, shadow?, shadowOpacity?, shadowOffset?, shadowRadius?, shadowAngle?}], addText?, removeText?, showWatermark?, watermark?}` (see `engine.commands`) | The overlays drawn on every slide, saved with the library: sizes and offsets are fractions of the slide's shorter side, anchors `topLeft`…`bottomRight` of the `slide` or the `photo`; text overlays expand tokens (`{caption}`, `{exposure}`, `{date}`, the file-naming tokens…; unknown tags show as typed); `watermark` takes the export watermark's keys. Replies with the settings and `warnings` |
| `engine.execute {command: "slideshow.titles"}` | `{intro?: screen, ending?: screen}`, a screen being `{enabled?, color?, content?: "none"\|"identityPlate"\|"text", text?, overrideColor?, textColor?, scale?, duration?: seconds\|null}` | The intro and ending screens, saved with the library: a background colour and, centred, the Overlays identity plate or the screen's own text, in the plate's colour or `textColor` when `overrideColor` is on, `scale` = its height as a fraction of the slide's shorter side; `duration` null = the slide duration. The intro plays once before the first photo, the ending after the last when repeat is off. Replies with the settings and `warnings` |
| `engine.execute {command: "slideshow.preview"}` | `{id?, title?, template?, width?, height?, path?}` | One slide composed with the layout and overlays, as the slideshow plays it (with `template: id`, with that template's settings instead, leaving the library's alone: the Template Browser's hover preview) (with `title: "intro"\|"ending"`, that title screen instead → `{title, enabled, width, height, plate}`): a PNG written to `path`, or returned base64 in `png` without one; `{id, width, height, cell, photo, overlays}` (`cell` and `photo` are `[x0, y0, x1, y1]` in slide pixels; `overlays` lists `{kind, box}` for each drawn overlay). Sides 16–4096; one side given takes the other from the aspect preview |
| `engine.execute {command: "slideshow.templates.list"}` | `{}` | The Template Browser: `{templates: [{id, name, builtin, group, description?, path?}], previous, folder, problems}` — built-ins (`builtin:…`, our own designs) then user templates (`user:<file>`, files in `<settings>/slideshow-templates`, at most 1000); `problems` lists files skipped and why |
| `engine.execute {command: "slideshow.templates.apply"}` | `{id}` or `{name}`; `{id: "previous"}` | Replaces the playback (prepare previews kept), layout, overlays and titles settings with the template's, saved with the library. No undo: the replaced settings become `previous` for the session → `{applied, name, warnings, previous, settings}` (`warnings`: a background photo not in this library, an unreadable plate or watermark image…) |
| `engine.execute {command: "slideshow.templates.save"}` / `update` / `rename` / `delete` | `{name, replace?}` / `{id}` / `{id, name}` / `{id}` | Save the current settings as a user template (`<name>.json`; path separators and reserved characters become `_`, a taken or built-in name is refused unless `replace`), update one with the current settings, rename (its file follows), delete. Built-ins can't change |
| `engine.execute {command: "slideshow.templates.import"}` / `export` | `{path}` / `{id, path}` | Import a template `.json` (at most 256 KB; format, version and every setting checked; a taken name gets " (2)") → `{id, name, renamed, warnings}`; export any template as `.json` |
| `engine.execute {command: "slideshow.export"}` | `{format: "pdf"\|"jpeg"\|"video", path, size?, quality?, fps?, container?: "mp4"\|"webm", fullScreen?, speed?, name?, ids?, wait?}` | The slideshow (the photos in view, or `ids`, as composed slides between the intro and ending screens that are on) as a PDF (one page per slide; `size` = long side 64–8192 px, default 1920), a JPEG sequence (`path` = the folder, files `<name>-001.jpg`…) or AV1 video in MP4 / WebM (`size` = frame height 64–2160 or `"720p"` / `"1080p"`, `fps` 24 / 25 / 30 / 60; fades rendered as frames; no audio; at most 2 hours). Runs in the background → `{taskId, background, slides, seconds, total, width, height, warnings}`; its row is in `activity.list` (`kind: "export"`, label "Exporting slideshow"), `activity.cancel {id: taskId}` stops it and leaves no file (outputs are written as `.part` and renamed when complete). `wait: true` runs it in the call and replies with the result. One at a time |
| `engine.execute {command: "slideshow.exportStatus"}` | — | The last slideshow export: `{taskId, format, path, running, done, total, cancelled, result?, error?}`; `result` has `pages` (PDF), `files` (JPEG) or `frames`, `samples`, `keyFrames`, `seconds`, `fps`, `container`, `codec: "av1"`, `audio: false` (video), and `skipped` / `warnings` for photos that could not be rendered |
| `engine.execute {command: "dialog.slideshowExport"}` / `app.slideshowExport` | `{format?}` / `{format, size?, quality?, fps?, container?, fullScreen?, path?}` | View ▸ Slideshow ▸ Export Slideshow…: opens the dialog; `app.slideshowExport` asks for the path with a save dialog when none is given, then starts `slideshow.export` |
| `app.quit` | — | Close the app |

The White Balance Selector: `develop.wbPick {x, y, size?}` picks at normalized coordinates, `size` being the side
of the sampled square in pixels of a 2560 px source (odd, 5..101, default 25; scaled to smaller sources, never
below 5). The read-only `develop.wbSample {x, y, size?}` replies `{size, rgb}`: the side read in the source's
pixels and the mean R, G, B in percent of those pixels with the current white balance, without exposure or tone.
`tool.wbOptions {loupe?, size?, autoDismiss?}` sets the loupe, the sample size and whether a pick in the app
closes the selector, and replies with all three.

White balance (`develop.set` with `wb.temp` / `wb.tint`, `develop.wb`, `develop.wbPick`) is in Kelvin and tint on
raws with colour matrices — in the file (DNG) or measured for the camera model (`lightcraft_raw::spectral`; issue
#730) — and on raws whose white-balance presets give the scale (`lightcraft_raw::kelvin_presets`), where As Shot
reads the file's as-shot white; rendered files and raws without matrices use a relative scale
whose 6500 K / 0 is the as-shot look (the Edit panel shows it as −100..+100). The stored `wb` of such a Kelvin raw
says `"scale": "kelvin"`; a partial settings JSON given to `develop.merge`, to a preset's `wb`, or to
`lightcraft-cli render --settings` and which sets `temp` / `tint` **without** `scale` keeps the relative meaning it
always had (6500 = as shot) on every raw, so agents that mean Kelvin on a Kelvin raw pass `"scale": "kelvin"` or use
`develop.set` / `develop.wb`. A partial that names only one of `temp` / `tint` is resolved against the photo
(issue #2910): the photo's white balance is first brought onto the partial's scale with the photo's own as-shot
white, so the field the partial does not name keeps the look it had instead of being re-read on the partial's scale,
and the stored result is back on the scale the photo is edited on (`"scale": "kelvin"` on a Kelvin raw). The same
holds for `preset.apply` when the preset names only one of the two numbers; a preset written by the app, or imported
from crs / XMP, names `mode`, `temp`, `tint` and `scale` together and behaves exactly as before. A photo whose white
balance mode answers its own white — `As Shot`, or a named preset on a raw edited in Kelvin — has that white written
out as `Custom` values first, because a number merged into such a mode would otherwise be stored where no render
reads it (the panel would show 5800 while the photo stayed at as shot); a partial that names a `mode` itself stays
authoritative. Partials naming both fields mean the same as before.

The desktop UI command `app.copyPhoto` sends the active edited photo to the clipboard
as 8-bit sRGB pixels without file metadata. Set `longEdge`, `shortEdge`, `width`, `height`,
`megapixels`, `percent` or the `resize` object as for `app.export`. With both width and height,
`fit` can be `dimensions` (either orientation) or `widthHeight` (each edge bound separately).
Omitted or null sizes default to a 2048-pixel long edge. Use `longEdge: 0` for full size.
`dontEnlarge` defaults to true and applies to the default size too. The command also accepts
`sharpen`, `sharpenAmount` and `watermark`. A `rights` object may override only the creator
and copyright that a text watermark shows; other rights fields are rejected.
The image must fit within 8 megapixels and 8192 pixels per side. The reply contains
`status: "pending"`, `id`, `width` and `height`. Read `ui.inspect` → `clipboardPhoto` for
`sent` (handed to the desktop host), `cancelled` or `failed` with `error`. The headless
host uses its own in-memory clipboard. Browser builds and native Wayland sessions refuse this command.

With a photo open in Detail and the Masking panel visible, `view.maskEffects` toggles
its mask adjustments for preview.
Pass `{"show": false}` to see the global edits alone or `{"show": true}` to restore the
individual mask visibility settings. Lens Blur keeps its focus selection even when the mask's
local adjustments are hidden. The command returns `show`. A new edit, changing photos or leaving
Masking ends the preview. Exports always use the saved adjustments.

In Compare, `compare.topBottom` switches between side by side and top and bottom.
Pass `{"on": true}` to place the Select above the Candidate or `{"on": false}` to put it on
the left. Omit `on` to toggle. The result reports `on`. The two photos keep their roles,
active selection, zoom and pan. The layout preference is saved with the UI.

Set `view.vectorscope` to `{"orientation": "redRight"}` to turn the plot so red points
right, or `{"orientation": "standard"}` for the default axes. The setting is remembered.
It moves the density, guides and hover marker together in the selected colour space,
leaving the measurements, magnification and visibility unchanged.

Image navigation is also available directly as the UI command `view.navigate`, with
`{zoom?: "fit" | "fill" | {"percent": number}, pan?: [x, y]}`. Percentage zoom accepts fractional
values greater than 0 and at most 1600; pan is the normalized image centre, with coordinates from 0 to 1.
Pinching keeps the image point under the pointer steady and zooms between Fit and 1600%; two-finger
scrolling pans in both axes and respects the operating system's scrolling direction and momentum.
With a tool active in Detail, hold Space over the photo to drag the view or scroll vertically
to zoom at the pointer. A mostly horizontal trackpad swipe pans. After release, the hand
keeps labelled trackpad momentum even when a wheel turn intervenes. Over the photo,
a reported wheel turn (including a smooth mouse wheel in points) goes straight to
the active brush. A new labelled trackpad swipe pans the photo even with Remove
or the Masking brush open. Its momentum continues to pan.
The tool combines wheel adjustments captured on release in one frame at the last
captured notch's position. Moving the pointer afterwards cannot redirect them.
An ordinary turn before Space-down uses the pointer's position over the photo
at the end of the frame, even if Space stays down. If the frame also contains
a captured turn after Space-up, its position takes precedence for the combined
adjustment. The Navigator is excluded. A turn over a panel cannot transfer to
the photo when the pointer returns in the same frame during a Space hold or
transition. Such a turn is discarded and does not count as navigation for a tap.
If the hand zooms the photo and the wheel also turns over a side panel in the
same input batch, the photo takes priority. The panel turn is discarded because
the two turns would otherwise be added together. The zoom stays anchored at the
photo turn, even if Space is released over the panel. The panel receives wheel
turns normally again in the next batch.
If the active photo changes or the user switches between Remove and Masking
before the tool can apply the adjustment, the adjustment is discarded. Remove also discards a captured
adjustment if another edit has changed the photo's develop settings since the
spot outlines were drawn. This can cost a wheel notch, but prevents editing the
wrong spot after a deletion or crop change. Resizing or feathering a spot with
a captured notch keeps its outline valid for the next notch.
A glide that crosses a side panel and returns to the photo cannot edit the tool
while it is still recognized as the same gesture.

Some backends report only unlabelled moves. To avoid resizing the brush or a Remove spot
during a glide, the hand keeps successive moves up to 150 ms apart in the same unit
(points, lines or pages). A reversal, a change of unit or a longer pause starts fresh input.
Changing modifiers alone does not end a glide. Pressing Shift during inertia could
otherwise change the brush or spot feathering.
An isolated vertical one-line step followed by another one-line step after a separate,
wheel-free release frame counts as two wheel clicks. Without device or phase information
identical events are ambiguous. A quick same-direction input can continue a glide, and an
isolated pair of one-line moves can look like clicks.

These gestures work in Detail (including editing tools and full-screen preview), Compare and Reference
views, and only apply over their image areas. Panning stops at the image edges.

In Detail, `view.clickZoom {"ratio":"lastUsed"}` makes a photo click, Z or Space toggle
between Fit and the most recent manual percentage, including pinch and wheel zoom.
If a gesture reaches Fit, Last Used keeps the percentage remembered before the gesture. With a
wheel, or a trackpad pinch that reports no touches, there are two exceptions: zooming back in
partway sets a new level, and a pause of 0.75 s or more starts a new gesture.
Z goes to that percentage in Compare and Reference too, but zooming there doesn't change it.
The mode is saved. The percentage is shared across photos for the session and defaults to 100%.
Numeric ratios (1, 2, 3, 4 and 8) select a fixed target. An empty request reads the selection.

`view.compositionGrid` toggles the rule-of-thirds guides in single-photo Detail and Survey.
Pass `{"on": true}` or `{"on": false}` to set the switch explicitly. The result reports `on`.
The guides follow the displayed photo and stay off in Crop. They last for the current session
and leave the photo, edit history and exports unchanged.

The camera's focus point ([focus-points.md](focus-points.md)) is `meta.focus` in `photo.inspect`: `{rect: {x0, y0,
x1, y1}, mode?, area?, tracking?}`, normalized to the upright photo (absent when the file records none).
`view.focusPoint {on?}` shows it over the photo (no params toggles; replies `{on}`), and `view.zoomToFocus {on?}`
(on by default) makes `view.zoomToggle` zoom in centred on it, replying `{focus: [x, y]}` (the `pan` it set).
`view.reduceMotion {on?, follow?}` (follows macOS Reduce Motion until set; `{on}` sets it, `{follow: true}` goes back to the system (refused, changing nothing, where the host has no system setting to read, or its reader has not answered yet), no params toggles what is in effect, and `{follow: false}` is the same as no params; replies `{on, followsSystem}`) is Settings ▸ Interface ▸ Reduce motion: the
click-zoom and `view.zoomToggle` land at once, egui's widget easing and every spinner (a busy button's too) stop, scrolling to a photo jumps instead of gliding, a trackpad or touch scroll stops at a panel's edge instead of bouncing, and
every indeterminate progress bar's sweep stands still; fades (toasts, the slideshow) stay.
`photo.readFocusPoints {ids?, wait?}` reads the point for photos imported before it was read, from a few KB of each
file, on a background job (activity kind `focus`); `wait: true` returns the run's counts when done. The app calls
`focus.pump {pace}` every frame to drive it.

With several photos selected, the Info panel's Show Metadata For is `view.infoSelectedPhotos {on?}` (no `on`, or
`on: null`, toggles; any other value that is not true or false is refused; replies `{on}`;
`settings.infoSelectedPhotos`): off (Target Photo) shows the active photo's values and saves edits to it alone, on (Selected Photos, the default)
shows the values the selected photos share, leaves each text field and GPS where they differ empty with a Mixed hint,
and shows Mixed as the Copyright Status when the statuses differ.

Choose an independent view on a second display with `view.secondWindow {view?, mode?, id?, show?}`.
The views are `loupe`, `grid`, `compare` and `survey`. Choosing a view or mode opens the window
unless `show` is false. With no arguments the window toggles. The two windows share the selection,
filters and sort order. In an embedded second window, including headless mode, activate
`secondPhoto:<id>` to select a grid photo or make a compared or surveyed photo active.
A queued tile click is canceled if another library opens before activation, even when it reuses
the photo id. A separate native window handles its own pointer input. Its tiles are absent
from `ui.widgets`. Use `library.select` to change the shared selection.

The second comparison keeps its left and right photos as you switch between them.
When the main window is in Compare, activating a tile puts that photo on screen.
Compare and Survey keep the other photos selected (`compare.set` with `keepSelection: true`).
Grid replaces the selection with the new pair, like the main filmstrip.
Tab and Shift+Tab scroll through the second grid without changing the selection.

A mode by itself selects Loupe. In `normal` it follows the active photo. In `live` a hovered or
focused grid or filmstrip thumbnail takes precedence. In `locked` it holds the current selection's
active photo or the given photo `id` until another mode or reference is chosen. Switching views
keeps the Loupe mode. Changing libraries clears the lock. The command and `ui.inspect.secondWindow`
report `{show, view, mode, id}` with the Loupe target photo or null.

The interface theme is `view.appearance {mode?: "auto" | "light" | "dark"}` (no mode: the next one,
Auto → Light → Dark → Auto, like the top bar's `icon:appearance` button) and `view.theme {theme:
"charcoal" | "midnight" | "silver" | "paper"}`, which picks a theme and fixes the mode to its family.
Both reply `{mode, darkTheme, lightTheme}`; the same values are `settings.appearanceMode`,
`settings.darkTheme` and `settings.lightTheme` in `ui.set`. Auto follows the system (on Linux the
XDG desktop portal, watched for changes rather than polled) and is dark when the system says nothing.
The colour around the photo in the Detail view (View ▸ Appearance ▸ Loupe Background, also on a right-click around
the photo) is `view.loupeBackground {color?: "theme" | "black" | "darkGray" | "mediumGray" |
"lightGray" | "white"}`. Theme (the default) keeps the theme's canvas colour; Medium Gray is L\* 50
(`#777777`), White is `#FFFFFF`. Full Screen Preview uses the same colour (black for Theme). No
`color` reads the value; a value that is not one of these is refused and changes nothing. It replies
`{color}`; the choice is kept with the app settings (`loupeBackground`).
Mask brushing uses the UI command `tool.brush` through `engine.execute`. With `{}` it activates
painting on the current mask. `{"new": true}` creates a separate brush mask; `{"op": "add"}` or
`{"op": "subtract"}` appends a brush component to the selected mask. Creating either starts in
paint mode with the overlay visible. Brush Erase (or Alt while painting) removes strokes' coverage
within that brush component; it is distinct from subtracting the component from the whole mask.
`tool.linear` and `tool.radial` place a gradient at once and reply with `mask.add`'s result (`activeMask`), as
before. With `{"draw": true}` they instead pick the gradient for drawing, as a click on its tile in Create New
Mask does: nothing is made until a drag on the photo draws it (from the press to the release), and `{"draw": true,
"op": "add" | "subtract" | "intersect"}` draws a component of the selected mask (refused when none is selected;
selecting another mask puts it down). A `draw` that is not `true` or `false`, and an `op` without `{"draw": true}`,
are refused. Esc puts the picked gradient down. `mask.add` and `mask.addComponent` with a `kind` of `linear` or
`radial` place one without a drag.

### Retrying a Trash request

Both commands immediately move eligible files. If the result lists IDs in `noTrash`, keep the
accompanying `retryOf` string with that list. After approval, pass both `"noTrash": "delete"` and
the returned `retryOf` string.

- `photo.trashFiles` uses `ids` first, then `id`, then the current selection (or the active photo
  if the selection is empty). This order applies with or without `retryOf`. The report limits
  which targets are allowed. It does not select them. Pass the approved IDs explicitly in `ids`.
- For `library.emptyRecentlyDeleted`, use `engine.executeWithTrash` with `"files": "trash"`.
  With `retryOf`, the command targets only reported photos still in Recently Deleted. Without
  `retryOf`, it targets the entire current bin, including photos added since the report.

A new report for any of the same IDs expires the earlier report. Never drop `retryOf` to bypass
a stale report error. Review the current originals and obtain new approval if the report expires
or `changedOriginals` lists a photo.

File moves happen before the catalog journal is durable. After a timeout or interruption, check
the catalog and the original paths before repeating a request. A new session cannot resume the old
session's restore queue. Use the system Trash to put back missing originals and XMP sidecars while
they are still available. Permanent erasure cannot be undone.

### When the library can't be saved

With a persistent library, every command that changes something is written to the catalog journal (fsynced) before
it replies. If that write fails (disk full, volume gone, permissions), the command replies `ok: false` with
`"saved in memory but not written to disk: <reason>; LightCraft will retry"`. The change itself **is** applied (and
undoable) and stays queued: the next command, and the app's frame loop every couple of seconds, retry the write, so
nothing is lost once the disk is writable again — unless the app quits first. Meanwhile `ui.inspect` → `unsaved`
is `{ops, error}` (else `null`), `library.info` reports `unsavedOps` / `unsavedError`, and the top bar's cloud icon
shows a warning (widget `indicator:unsaved`). The exceptions to `ok: false` are Edit In
(`photo.editExternal`, `photo.editInExternal`, `photo.editInPhotoCraft`): the copies it made are files the caller
must learn of, so it replies `ok: true` with them and the save's error as `notSaved` in the result. So do
`photo.trashFiles` and `library.emptyRecentlyDeleted` when they report erased or lost files. Undo and Redo also keep
their warnings about lost Trash files alongside `notSaved`.
So do `mask.importEffects` and `preset.import` when the mask effects they added could not be written: their rows come back.
So do `app.export` and `export.contactSheet` when the History boundaries of the files they wrote could not be saved.
`lightcraft-cli run`, `lightcraft-cli snapshot` and the MCP `command_batch` tool still count that step as failed.
Queries and commands that change nothing still succeed. A failed
compaction (snapshot) is not a failed command — the log is kept whole — and only shows in `library.info` →
`lastError`.

### When the library can't be opened

If the desktop app can't open its library at launch (another program has it open, an unreadable or newer-format
catalog, a missing drive), the session starts empty and in memory — never with demo photos — and a window asks what
to do: `ui.inspect` → `libraryProblem` is `{path, error, temporarySession, pendingImport}` (else `null`); its buttons
are `button:libraryRetry`, `button:libraryChoose`, `button:libraryTemporary` (Continue Without Saving) and
`button:libraryQuit`. A temporary session shows a banner (`indicator:temporarySession`, `button:libraryReopen`) and
writes nothing. `app.openLibrary` opening a library ends it. `pendingImport` counts the files waiting for a
library: those given on the command line, and photos dropped on the window while it (or the launch list below) is
up (desktop app); they are imported into the library that opens, or into the temporary session. Presets dropped
then are refused with a toast.

### Choosing the library at launch

With Settings ▸ General ▸ At launch set to Ask me (`ui.set {"settings": {"atLaunch": "ask"}}`; `"last"`, the
default, opens the last library), or Alt/Option held during the first 2 s after the window appears, the desktop app
shows a window listing the recent libraries (issue #1290). `--library` and `LIGHTCRAFT_LIBRARY` skip it, and so does
`--memory`; `lightcraft-cli` never shows it. `ui.inspect` → `libraryProblem.chooser` is `{libraries: [{path,
lastOpened, available, checking, reason}], selected, libraryOpen}` (else `null`; `libraryOpen: true` when it was opened
over the last library with Alt). Each library is checked read-only on a worker thread of its own, never on the UI
thread (the folder and its catalog file are looked at, never locked or written, so a library another program has
open shows as available and Open reports who has it in `libraryProblem.error`). `checking: true` until its check
answers (the row says *Checking…*, then that the drive isn't answering after 5 s); `available` is `false` only
once a check found a `reason`, so a row still checking can be opened. The selection starts on the last library and
moves to the first one that can be opened once every check has answered, unless it was moved meanwhile. Each row is the widget `libraryRecent:<index>`; the buttons are `button:libraryOpen`,
`button:libraryOpenAnother` (the folder dialog of `app.openLibrary`), `button:libraryNew` (`app.newLibrary`),
`button:libraryForget` (Remove from List) and `button:libraryQuit`; `ui.key` ArrowUp / ArrowDown move the selection,
Enter opens it and Escape quits (over an open library: closes the window and keeps it). `app.openLibrary {path}`
opening a library ends it. While it shows, the settings are saved as usual (a removal is kept).

`app.recentLibraries` returns `[{path, name, exists, checking, open, lastOpened}]`. `exists` is what the last
background check found (`false`: moved, on a disconnected drive, not a folder or no longer a library; `null`: not
checked yet, or the check couldn't tell, e.g. a folder that can't be listed, an unreadable catalog or a lookup that
failed) and `checking` whether one
is running: the command never looks at a folder itself. A failed open never marks a library missing (another program
may have it). Recent libraries are checked in the
background when the app starts (the first 8) and when the launch window opens; one not found is looked for again every
30 s (a drive plugged back in), the others only when the window comes back to the front (a timer would wake external
drives and shares). File ▸ Open Recent Library greys out only an entry a check found missing (not there, not a folder,
no library in it); an unreadable catalog, a folder that refuses to be listed, a failed open or a lookup that failed
(a share that timed out) doesn't grey it out. `lastOpened`: ISO 8601, `null` when not known; kept in `ui.json` →
`settings.recentLibrariesOpened`. `{remove: path}` forgets one entry (an error if the list
doesn't hold it) and `{clear: true}` (or `app.clearRecentLibraries`) all of them; nothing on disk is touched.

### Open Library on a Lightroom catalog

`app.openLibrary` never makes a LightCraft library inside a Lightroom Classic catalog (issue #891): given the catalog
folder (it holds a `*.lrcat`), one of its `*.lrdata` / `*.lrcat-data` folders or `Backups/`, the `.lrcat` itself or
its `-wal` / `-shm` / `.lock` files, it keeps the library open now and returns `{opened: false, lightroomCatalog:
<the .lrcat found, or null>, path}`; the window shows a dialog whose `button:dialogOk` (Import Lightroom Catalog…, or
`ui.dialog.confirm`) runs `file.importLightroom` with that catalog (no catalog found: it asks for one), which then
asks where the catalog goes when `settings.lightroomImport` is `"ask"` (next section), and `button:dialogCancel` (`ui.dialog.cancel`) does nothing. A folder that is a LightCraft library (`catalog.snap` / `catalog.log`) always
opens as one. With no library open (the library problem window) it is an error instead. The engine refuses the same
places (`EngineError::LightroomCatalog`, so `lightcraft-cli --library` and `mcp --library` too). `library.importLightroom
{status: true}` reports the catalog's `path` after the task ends as well as while it runs.

### Import Lightroom Catalog: where the catalog goes

For one catalog, **Choose File Types…** (`button:lightroomFileTypes`) lists the original count for each
extension. Uncheck a type with `check:lightroomType-psd`, for example. All types start checked,
unless the command gave `fileTypes`: then only those types start checked.
Virtual copies follow their original. The list includes videos and offline originals.
Cancelling the count leaves the current selection in place. If the count fails, retry it or
choose **Use All File Types** or **Keep Selected File Types** (`button:lightroomKeepTypes`)
before confirming the import. The chooser keeps its own count and preserves the previous
command result for clients checking import status.

`library.inspectLightroom {path, typesOnly: true}` returns `fileTypes` (for example `{"arw": 4, "mov": 2}`)
from the catalog without checking the originals. Omit `typesOnly` to also get the `missing` list.
Both import commands accept `fileTypes`, a nonempty array of extensions such as `["arw","mov"]`.
Case and a leading dot are optional. The job skips excluded originals before any original file checks,
reports the number of skipped image records (including copies) as `excludedImages`, and fails if
no original matches. Omit `fileTypes` (or send `null`) to import every supported type. A request that gives `fileTypes` together
with several catalogs (`paths`) is refused with an error asking for one catalog at a time; the filter is never
dropped silently. A `fileTypes` filter with `into: "new"` first has its library name and folder checked (a name or
folder `app.newLibrary` refuses is an error at once), then is checked against the catalog, on a worker (an activity
row you can cancel): the command returns `{running, kind: "inspect", path, checking: "fileTypes"}` at once, and
the new library is made, opened and imported into only when an original matches. A filter that matches
no original, or a catalog that cannot be read, creates nothing and ends with an error in the task's result.
The recovery archive still covers the source catalog, including rows for excluded originals.
The usual archive size and retention limits apply. An unchanged catalog can reuse the same
archive across different selections.

Connected clients should send these options via `engine.executeWithFileTypes`, with the same
`command` and `params` as `engine.execute`. The current CLI does this automatically. An older
desktop rejects the method before reading any originals. Do not retry an unsupported request
with `engine.execute`, since older versions can silently ignore the selection.

`file.importLightroom {path?, into?, name?, location?, fileTypes?}` (File ▸ Import Lightroom Catalog…, issue #2672). With `into`
it acts without asking: `"open"` imports into the library open now (`library.importLightroom`); `"new"` creates the
library `name` (default: the catalog's file name without `.lrcat`, or `Travel 2`… when taken) in the folder
`location` (a full path; default: the open library's parent folder) under `app.newLibrary`'s rules, opens it and
imports there, returning the import's start with `library: {path, name, photos}`. A catalog file that isn't there is
refused before anything is made; so is a new library while an import runs. Without `into`, a library on disk with
`settings.lightroomImport` `"ask"` (the default) opens a window and returns `{asking: true, path, into}` (`into`: the
choice it opens with, `"open"` when the library is empty, else `"new"`). Its widgets:
`radio:lightroomDestination-open`, `radio:lightroomDestination-new`, `field:lightroomLibraryName`,
`field:lightroomLibraryLocation`, `button:lightroomLibraryChoose` (where there is a folder dialog), `check:lightroomDontAsk` (with Merge only; sets
`"alwaysMerge"`), `button:dialogOk` / `ui.dialog.confirm` (which stays open on an error such as a folder that isn't
empty) and `button:dialogCancel`. With `"alwaysMerge"` (`ui.set {"settings": {"lightroomImport": "alwaysMerge"}}`,
or Settings ▸ General `dropdown:settingsLightroomImport`, then `settingsLightroomImport:ask|alwaysMerge`), or in a session in memory, it imports into the open
library without asking.

### Lab histogram

Right-click the Edit panel histogram or focus it and press Shift+F10 to switch
between **RGB Histogram** and **Lab Histogram**. In Lab mode each channel
has its own scale. The checkboxes choose which rows to show. The distribution
uses the edited scope preview as it appears in sRGB, with D65 white, like
Pixel Values. Switch back to RGB for the clipping buttons and status, EXIF strip,
tonal-zone drags and HDR stop scale. J still toggles clipping warnings in Lab.
`view.clipping` turns both clipping warnings on, or all off when any are shown.
With `which` (`"shadows"` or `"highlights"`) it switches those of one end, as its
corner button does; connected clients send that through `engine.executeWithClippingEnd`, so an
older app refuses it instead of switching both ends. It replies with the new `showClipping`, which is `true`,
`false`, `"shadows"` or `"highlights"`, as in `ui.inspect` and `ui.set`.
Hiding the plot or switching to Lab during a tonal-zone drag commits the edit
as one undo step. If saving fails, the command reports the error and keeps the
RGB plot visible. The edit remains in memory.

Use `engine.execute` with `view.setHistogram` and
`{"show":true,"mode":"lab","l":true,"a":false,"b":true}` for L* and b*.
At least one Lab channel must stay selected. The choices persist across
mode changes. Omitted settings stay as they are. An empty object returns
the current settings. Check for `view.setHistogram` in `engine.commands`
before configuring an older window. Use `view.histogram` with no arguments
to toggle visibility. This toggle returns `null`.

### Measuring part of a photo

`photo.vectorscope` and `photo.waveform` accept `area: [left, top, right, bottom]` in fractions of
the edited photo's width and height, measured from its top left after cropping. Both intervals
must increase and stay in the range 0 to 1. For example, `{"area":[0.25,0.25,0.75,0.75]}`
measures the centre quarter of the picture. Counts include pixels touched by the rectangle.
The result echoes the rectangle as `area` when one was given, and its counts (`total`, `peak`, `columns`
and the cells) are of that rectangle only. `at` still takes photo coordinates. A point outside the
rectangle returns `null`.

The same `area` on `view.vectorscope` or `view.waveform` sets the shared rectangle on the active
photo. Omit it to keep the current measurement or use `area: null` for the whole photo.
Changing photos or libraries clears the selection, even between commands queued in the same frame.
Changes that reshape the image, such as a crop or disabling a perspective correction, also clear it.
While a new measurement is pending, the marker follows the area and pixel columns of the displayed plot.
In the Edit panel choose **Select Area…** (`selectArea: true`)
to drag on a single photo or enter the four edges as percentages. **Done** closes the controls
and keeps the measurement live during edits. **Whole Photo** clears it. Pixel Values continues
to read anywhere on the photo.

## Crop suggestions

`crop.suggest` reads the active photo and returns up to three suggestions. It uses the current
crop's shape by default. Pass `{"aspect":[4,3],"maxTrim":0.4}` to request a width-to-height
ratio of 4 to 3 while keeping at least 60% of the original area. The maximum fraction removed
defaults to 0.45 and may range from 0 to 0.8.

Each entry in `suggestions` contains a normalized `rect`, the fraction `kept` and a
`suggestionFor` object with the photo ID and an opaque edit identifier. Pass the entire
entry to `crop.applySuggestion`, the `applyCommand` in the response. An older backend
will reject the command. Do not retry with `crop.set`, which older versions treat as
a manual crop. The optional `initialAspect` pair locks the shape of an untouched crop.

The command refuses a changed session, photo, edit or set of face boxes. Request new
suggestions after reopening the library or reconnecting to a new backend. If imported
settings specify automatic perspective correction without a stored transform, run
`geometry.upright` with that mode before requesting suggestions. Finish any active
edit first. With Auto Sync on, select only one photo
before applying a suggestion. The crop has been checked only for that photo.

The top-level `faces` count refers to face regions already recorded on
the photo, including results of `faces.detect`. Suggestions use the preview and leave edits
and face regions intact. Automatic color-fringe correction can vary with the export
size. Suggestions reserve room for the correction at smaller sizes as well, so some
edge-to-edge crops may be unavailable. An empty list includes a `reason`, for example when the requested
aspect ratio would remove too much of the picture.

On desktop, **Crop Suggestions** in the Crop panel shows the outlines. Click one or focus it
and press Enter to apply it. Drag the handles to refine it or use Undo to return to the
previous crop. The desktop preview runs in the background.

## External controllers

External apps can use this channel to send commands and poll the running desktop app for feedback
(e.g. knob values or LEDs). Start the app with `--control PORT`, then keep a JSON-lines connection to
`127.0.0.1:PORT`. Discover command ids, parameters and current enablement with `engine.commands`;
use control ids and ranges from `develop.controls` rather than translated labels or widget positions.

| Task | Command through `engine.execute` | Result / effect |
|---|---|---|
| Read selection and active photo | `library.state {}` | `selection: {ids, active}`; `active` is `null` when no photo is active. `activePosition` is the active photo's place in the grid and filmstrip, from 1 to `visibleCount`, or `null` when no photo is active or the view doesn't show it |
| Read photo identity and settings together | `photo.inspect {}` | Active photo's `id`, `develop`, rating, flag and history in one reply |
| Read a specific photo without selecting it | `photo.inspect {id}` / `develop.get {id}` | Photo details / full develop JSON; omitting `id` reads the active photo. When the profile a photo names can't be rendered with (deleted, or its file missing or damaged), `develop.get` adds `profile.missing: true` and `photo.inspect` adds `develop.profile.missing: true`: the photo keeps the id and renders without the profile |
| Read global slider metadata and values | `develop.controls {section?}` | Array of `{id, label, section, min, max, default, step, decimals, track, value}` for the active photo |
| Set absolute slider values | `develop.set {values: {"light.exposure": 0.7}}` | Undoable edit of the active photo; also accepts `{control, value}` |
| Move a relative control | `develop.adjust {control: "light.exposure", delta: 0.1}` | Adds to the current value, clamped to the control's range |
| Change photo | `library.select {ids: [photoId]}` / `library.next {}` / `library.previous {}` | Changes the active photo; next/previous follow the current view's order |
| Undo / redo | `edit.undo {}` / `edit.redo {}` | Restore settings; poll again for feedback. A redo of Convert to DNG that must read the DNG again first (always on Windows, elsewhere when the file changed) is answered when the redo is done, with its `{redone}`, or with the error that refused it: the DNG changed, the redo step changed during the check, another library was opened during the check (nothing is redone), or the check failed unexpectedly. A check that takes longer than the 60 s reply limit is answered `timeout` although the redo may still be applied afterwards, so read the state again before repeating it; the window's own Redo answers `{pending: true, checkingDng: true}` and toasts a refusal, another library opened during the check included. The window also toasts a refusal whose control request already stopped waiting |

With Auto Sync enabled, `develop.set` and `develop.adjust` can also change the other selected photos.
Only changed settings propagate; spot removal, red eye and the rendering process stay per photo.
During an interaction, propagation occurs when it ends. Re-read affected photos after the edit.
`develop.autoSync {}` toggles the mode; it is not a state query.

For example, send these requests one at a time and read each reply before sending the next:

```json
{"id":1,"method":"engine.commands"}
{"id":2,"method":"engine.execute","params":{"command":"photo.inspect"}}
{"id":3,"method":"engine.execute","params":{"command":"develop.controls","params":{"section":"light"}}}
{"id":4,"method":"engine.execute","params":{"command":"develop.set","params":{"values":{"light.exposure":0.7}}}}
{"id":5,"method":"engine.execute","params":{"command":"photo.inspect"}}
```

Replies use `{id, ok, result}` or `{id, ok: false, error}`. In the photo snapshot, exposure is
`result.develop.light.exposure`; the controls array's matching `light.exposure` entry has `value`,
`min: -5`, `max: 5` and `step: 0.01`. `wb.temp` is Kelvin on raws with colour matrices and relative
(6500 = as shot) elsewhere, as described above. Re-read values after edits to reflect the stored result.
Local mask adjustments are in the photo snapshot's `develop.masks`; use the mask commands from the
registry (e.g. `mask.adjust`) for those, rather than treating global control values as mask values.
A photo's renders apply the adjustments of only its first `maxMasks` visible masks that have components: fewer
the larger the photo, about 22 at 24 MP and 5 at 100 MP. `photo.inspect` and the mask edits that reply with
`activeMask` return `maxMasks` (`null` while the photo's size is unknown) and `appliedMasks`, the ids of those
masks, in order. The adjustments of a visible mask with components that is missing from `appliedMasks` are left
out of the preview and the export; hide, delete or combine others to make room. Lens Blur can still use such a
mask as its `focus_mask`. Hidden masks and masks without components are not listed either, but take no room.
`appliedMasks` does not say that a selection is ready: an Object mask with no clicks yet is listed and selects
nothing. While `maxMasks` is `null`, `appliedMasks` lists every visible mask with components and says nothing about
the limit: a render still caps by the size of the decoded source, so it can leave out some of them. An export
enlarged past the photo's own size can apply fewer. `maxMasks` is the limit at the photo's own size, which is
the export's: a built-in demo photo is drawn afresh at each size, so a preview of one drawn smaller can apply a mask
that `appliedMasks` omits, though its export does not.

Feedback uses polling: the channel sends replies to requests, with no unsolicited change events.
Compare successive `photo.inspect` snapshots for photo-id or develop-setting changes, including GUI
edits, photo navigation, presets and undo/redo. GUI slider updates are visible while a drag is in
progress; ending a changed interaction commits it as one undo step (unchanged drags add none).
A controller can group `develop.set` / `develop.adjust` updates between
`develop.beginInteraction {label}` and `develop.endInteraction {}`. The GUI and controllers share
one interaction: another `develop.beginInteraction` or `library.select` ends the current one.
The `label` of `develop.beginInteraction` names the History step the interaction ends in, and edits of the active photo
made inside the interaction, `develop.merge` included, take that label instead of their own. A `develop.set` with `ids`
is not grouped: it adds its own undo step with its own label, inside an interaction too. Outside an interaction the `label` of
`develop.merge` names its own step. Both refuse `Import`, because History keeps that name for the step a photo's first
edit adds below it.
Update controller feedback from reads without sending the same values back as new edits.

Each request is a separate snapshot. `photo.inspect` keeps identity and settings together; a
`develop.controls` reply has no photo id, so do not associate it with an earlier cached selection
when the user is changing photos. Refresh the selection and retry those reads after navigation.
With no active photo, `develop.controls` returns default values and `photo.inspect` / `develop.get`
without `id` return an error; check `library.state` before treating defaults as photo feedback.
Photo ids are local to the current library/session. After reconnecting or opening another library,
discard cached photo mappings and re-read state; matching photo ids alone do not identify the library.
For persistent libraries, poll `library.info` for the current `path` as well. Polling observes the state
at each read, not every intermediate change.

The same queries and edits are available through the connected CLI:

```sh
lightcraft-cli run --connect 127.0.0.1:7980 library.state photo.inspect develop.controls section=light
lightcraft-cli run --connect 127.0.0.1:7980 develop.adjust control=light.exposure delta=0.1 photo.inspect
```

For MCP, use `lightcraft-cli mcp --connect 127.0.0.1:7980`: `command_run` reaches the commands above,
`list_controls` / `set_develop` provide slider helpers, and `resources/read` polls
`lightcraft://library`, `lightcraft://photo/active`, `lightcraft://develop/active` and
`lightcraft://controls` ([mcp.md](mcp.md#resources)). Headless CLI/MCP mode owns a separate engine
session; use connect mode for feedback from edits in the desktop app.

In Detail with Edit open, `develop.focusNextControl` and `develop.focusPreviousControl`
move keyboard focus between enabled slider tracks in expanded sections and return the
`control` name. Press `.` or `,` to move, or click a track to start there. Use `=` or `+`
to increase and `-` to decrease. Shift multiplies the step by five. These keys leave
text entry alone. Grid thumbnail sizing and map zoom keep their usual keys.
`develop.nudgeFocused {delta: -2}` queues two steps down on the focused track and returns
the `control` and signed step count `queued`. Omit `delta` for one step up. A step uses
the slider's display scale and stops at its limit. The row applies the edit on the next
draw, so read back the active photo after the frame. Use `develop.adjust` for edits
without an open panel.

The import review's **Thumbnail size** slider is `slider:importThumbSize` in `ui.widgets`.
`engine.execute {command: "view.importThumbSize", params: {size: 240}}` sets its size in points
(80–320, clamped); omitting `size` reads it. Both return `{size}`. Non-numeric or non-finite
values are refused. The preference is `importThumbSize` in the UI state, independent of the
library grid's `thumbSize`; resizing keeps the import checkboxes and duplicate markers.
The shared slider also exposes `sliderValue:importThumbSize` for exact entry and
`sliderLabel:importThumbSize` for double-click reset to 116 pt. Up/Down nudges the selected
slider by 1 pt; Return commits typed values and Escape cancels them. Slider and command
labels, including edit/reset feedback, are localized in every shipped catalog. Previews use bounded physical-pixel buckets through 1024 px. A smaller source is tried once per bucket; scrolling releases offscreen textures, queued work and request identities. A renderable raw uses a render when its camera JPEG cannot cover the tile; preview-only raws, unavailable renders and failed renders retain the available camera JPEG.

## Headless rendering (no window, no GPU)

The egui UI can be rasterized on the CPU (`crates/ui-egui/src/softpaint.rs`, driven by
`crates/ui-egui/src/headless.rs`): same tessellation, gamma-space premultiplied blending and
scissor clipping as egui's GPU backends, so the image matches the window (minus GPU dithering).

- **In the running app:** `{"method": "ui.screenshot", "params": {"path": "a.png", "headless": true}}`.
  The UI is drawn into an offscreen context from the app's logic tick, which keeps running when the
  window is occluded or the display sleeps/locks. Windowed screenshots fall back to this after 2 s.
  With `--control` or the desktop agent link's `AI-MCP` flag, the renderer keeps CPU pixels from
  the first upload so a later capture can show photos that have not changed. In `ui.inspect`,
  `memory.textures.cpuCopyBytes` counts these retained pixels. Opaque thumbnails use three bytes
  per pixel. Transparent thumbnails and other CPU uploads share the original four-byte pixels.
  A capture expands only the thumbnails its meshes use and reads GPU-resident views on demand.
  The counter excludes temporary capture buffers and GPU storage.
  If a GPU-resident view cannot be read back, the request fails with an `incomplete capture` error and
  writes no file.
- **Without any app window:** `lightcraft-cli snapshot` runs a whole app session headlessly.
  Photo development also defaults to the CPU, so the initial frames do not discover a GPU adapter
  or load a graphics driver. `LIGHTCRAFT_GPU=1` does not opt snapshots back into GPU rendering.
  This applies only to the snapshot session: even `--library DIR` leaves the desktop app's saved
  `ui.json` preferences untouched. It answers the same control requests (same handler) from a JSON-lines script:

```text
lightcraft-cli snapshot --demo -o grid.png --size 1600x1000 [--scale 2]
lightcraft-cli snapshot --library DIR --script tour.jsonl -o shot.png
```

Headless screenshot dimensions must be finite and at least one logical point, with a finite,
positive scale. Rounded output must be at least one pixel per edge, at most 16,384 pixels
per edge and 33,554,432 pixels in total (128 MiB of RGBA, the per-image screenshot
budget). `snapshot` and `ui.resize` reject requests outside these limits before layout or
rasterization; supplied resize dimensions must be numbers.
An interface zoom (egui's zoom factor; the keyboard never changes it — ⌘= / ⌘− / ⌘0 zoom the
photo, issue #566) changes text and control sizes while preserving the snapshot viewport's requested
physical pixel dimensions. Later `ui.resize` requests use current egui points; validation
and rasterization both convert them to native viewport points before rounding the output
pixels. A native edge below one point after zooming out is valid if it rounds to at least
one pixel.

  `tour.jsonl` holds one request per line (`#` comments allowed), e.g.
  `{"method": "ui.set", "params": {"view": "detail", "right": "edit", "openSections": ["optics"]}}`
  then `{"method": "ui.screenshot"}`. The Masking panel's groups of sliders open the same way:
  `"maskOpenGroups": ["maskLight", "maskColor", "maskEffectsGroup", "maskDetail"]` (Light alone is open at first;
  `"maskCurve"` opens the mask's Curve and `"maskPointColor"` its Point Color group;
  the tiles of a new mask open with `ui.clickWidget` on `button:maskNewToggle`, and the overlay settings with
  `ui.clickWidget` on `button:maskOverlayOptions`). Replies are printed to stdout. A failed request
  (`"ok": false`) does not stop the script — the remaining lines and the final screenshot still
  run — but the exit status is non-zero when any request failed (an Edit In, export, Trash report, preset import or mask effect
  import result with `notSaved`, an export without `background: true` that lists a photo with an `error` in `files`, and an Edit In or Open
  Original with a text in `failed` or photos in `notMade`, count as failed), as with
  `run --keep-going`, so
  CI and nightly runs can judge a snapshot by its exit status. A `ui.screenshot` without
  `path` writes `-o` (then `OUT-2.png`, `OUT-3.png`, …); `ui.settle {timeoutMs?}` waits until no
  renders are in flight and the background checks of the library's files (the Missing Photos row they add moves
  the rows below it) are done, within `timeoutMs`; `settled` is false when they are not. Each request runs frames until it is answered and its injected input
  (clicks, keys, drags) has played out. Widget ids for `ui.clickWidget` come from `ui.widgets`
  (e.g. `dropdown:upright`, then `upright:auto` from its menu). A 1600×1000 demo snapshot takes ~1–2 s (debug build).

## Capture date timeline

`library.dateHistogram` counts photos in the current view by capture date. Pass `by` as
`year` (the default), `month` or `day`. The result includes `by`, a `counts` object keyed
by ISO date prefixes and an `undated` count. Sorting by name or rating leaves the counts
alone. Missing or invalid capture dates contribute only to `undated`.

In the app, run `view.timeline` with `{"on":true}` to show the chart above the grid.
Opening the chart exits full-screen preview. Changing the filter or switching folders
returns to the first page and cancels any unfinished range, even if the photos stay the same.
The calendar button in the Filter Bar (`filter:timeline`) toggles it. An explicit `by`
selects the same intervals as the query. The default `auto` goes from years to months
to days as you choose bars. A large view shows progress until the count is complete.
Headless snapshots wait for a visible chart to finish counting.

Activate a bar such as `timeline:2024` or `timeline:2024-02` to filter by that date.
Drag across bars for an inclusive range in either direction. With a keyboard, Tab to
the first date, press Shift+Enter, then move to the other end and press Enter.
**All dates** clears just the date constraints. To set the same range directly, run
`library.filter` with `{"date":null,"dateFrom":"2024-02","dateTo":"2024-04"}`.

## Import album picker

In the Import Photos review, `albumPicker:import-album` opens the destination picker.
`albumPickerFolder:<folder-id>:import-album` expands or folds a folder; it never chooses a destination.
`albumPickerItem:<album-id>:import-album` selects a regular album. The picker follows sidebar order,
opens the current choice's ancestors and shows its full path on the closed button. Smart albums
are not import destinations. Type into `albumPickerSearch:import-album` to search folder/album paths;
↑ / ↓ and Enter pick a search result, and Escape closes the picker while keeping the review open.
If the chosen album is deleted while the review is open, the destination returns to None before
confirmation instead of submitting the deleted ID.

`importAlbum:none` clears the destination and any pending new album name. `importAlbum:new` keeps
or initializes that name, edited through `field:importAlbumName`. An emptied name keeps the choice,
and `ui.dialog.confirm` fails until a name is given. Choosing an existing album clears the pending
name. `ui.dialog.confirm` starts the same import into the selected album ID; engine
`library.import` parameters `album` and `albumName` are unchanged.

## Add to Album menus

Photo → Add to Album and the photo context menu share the sidebar's album-folder hierarchy and
custom sibling order. Only ordinary albums are destinations; folders with no ordinary descendant
are omitted. New Album… stays at the top level. User-entered folder and album names are never
translated.

`ui.menu.tree` adds an optional, opaque, nonempty string `id` to user-named submenu
nodes. This is a backward-compatible addition to the unversioned control channel.
Built-in submenus keep their existing shape. See the [menu tree result schema](control-menu-tree.schema.json).
The menu includes album destinations at depth 0 through 64, with top-level entries at depth 0.
Deeper descendants are omitted without hiding other branches.

Use the returned submenu ID as the suffix of `menusub:<id>` to hover the submenu. Treat it
as a whole string, even when it resembles `albumFolder:<number>`. Destination rows have
`menuitem:album.addPhotos|{"id":<id>}` and the existing `button:contextAlbum:<id>` alias on both
surfaces. `button:contextNewAlbum` opens New Album… on either surface.

## Panel docking

Library, Tools, Presets, Vectorscope and Waveform panels can be regrouped, split, floated within the app window, closed, and reopened. Tools keeps the current Edit/Crop/Masking mode; the photo view and filmstrip stay together. The document/session view is protected. Layouts, active tabs, panel visibility, and floating rectangles are saved with the app's existing UI preferences under `docking`. The framework records `version`, `layout`, `hidden` and optional `floated` return locations. LightCraft also preserves the optional `saved` layout and the `locked` flag. A workspace without its own `version` reads as version 1. Preferences that predate the app's separate `dockingVersion` start with the default panel arrangement. These operations do not edit document contents.

In the interface, the double chevrons collapse a column to icons; they do not close its panels.
Right-click a panel's tab and choose **Close** to remove it. The fixed right-hand tool icons
offer **Close panel**, including while Tools is collapsed or behind the Presets tab. Edit,
Crop, Remove, Masking, Red Eye, Versions, History & Activity, Keywords and Info are modes of the
single **Tools** panel, not separate dockable panels. Their context menus all act on that same
panel. Closing Tools leaves Presets open, and closing Presets leaves Tools open.
Click the **Presets** icon to reopen Presets; click **Edit** or the desired tool icon to reopen Tools
in that mode, at its recorded place. The existing panel shortcuts also reopen them. Photo tools
need a selected photo; History & Activity remains available without one. An icon that is disabled
cannot be clicked or right-clicked, so with no photo selected only History & Activity and the
tool that is open offer the menu, and a closed Presets cannot be reopened from its icon (use Shift+P).

With both panels open, right-click an Edit/Crop/other tool icon and choose **Move to group → Presets**
to share one tab group. The Presets icon offers the reverse destination, **Tools**. Dragging a panel
tab onto the middle of the other panel is still supported. These context-menu actions are disabled
when the workspace is locked or the icon's panel is closed; grouping is also disabled when the
other panel is closed. Only layout changes: no preset is applied and no photo or undo entry is changed.
If clicking the current tool would restore a previous tool in the same column, it still does so
while locked. A click that would close the column or Presets leaves the panel open. Open and
activate operations remain available. `panel.close` closes both Tools and Presets together; if a
locked workspace has either panel visible, the command returns an error and preserves both.
To lock an existing arrangement through the control channel, send
`{"method":"ui.set","params":{"docking":{"locked":true}}}`. Set `locked` to `false` to unlock it.

Panel IDs: `library`, `tools`, `presets`, `vectorscope`, `waveform`. The protected center is `canvas`.

A scope is drawn under the histogram until it is moved to a dock panel of its own.
`view.scopePlace {"scope": "vectorscope" | "waveform", "place": "histogram" | "column" | "below" | "floating" | "docked"}`
moves it (turning it on if it was off) and returns `{scope, place, on, front}`. `column` gives it a
column beside the photo (under the other scope if that one is in a column of only scopes), `below` puts it under the
photo view (beside the other scope if that one is there) and `floating` a window inside the app
window; only `floating` also takes `rect: [x, y, width, height]`. `docked` puts it at `to`, which it
needs and no other place takes: a dock target such as
`{"At": {"anchor": "tools", "placement": {"Group": {"below": true}}}}` (any but a floating window).
Bad parameters, and a locked workspace, are errors that change nothing. Closing a scope's panel turns
the scope off and keeps the place, so turning it on again reopens it there; `place: "histogram"` and
`ui.dock.reset` put it back under the histogram. `view.vectorscope` and `view.waveform` report `place`
(`docked` for any other arrangement it was dragged to). `ui.dock` `move` and `float` open a scope that
is not shown first.

In the app, a scope's tab under the histogram can be dragged to a dock spot or a floating window, and its
dock panel dragged back onto the histogram or the tabs; both run `view.scopePlace`. A locked workspace
takes no such drag, and a cancelled one changes nothing.

A scope can be on while another tab covers it. Use `view.scopeFront {"scope": "waveform"}` (or
`"vectorscope"`) to bring it forward before requesting `selectArea`. For a docked scope this also
expands a collapsed column (`ui.dock` `open` and `activate` of a scope do too; for any other panel they leave a collapsed column as it is). A scope visible in an open icon flyout updates as you edit the photo.

`view.pixelPins` pins up to eight points on the active photo and reads the colour at each. It takes one change at a
time: `{"add": [x, y]}`, `{"move": {"point": 1, "at": [x, y]}}`, `{"remove": 1}` or `{"clear": true}`; with no parameters
it only lists. A place is from 0 to 1 across and down the photo as it is shown (cropped and rotated). The answer is
`{photo, format, updating, points: [{point, at, rgb, space, values}], added?}`: `rgb` is encoded in `space`, `values` is
the text Pixel Values shows, and `added` is the new point's number. A point stays on its place in the photo when the
crop, rotation or perspective changes; one that is cropped away has a null `at` and no colour. The colours come from a
render: call again while `updating` is true (`ui.settle` waits for it). If that render fails, `updating` is false and
the points that have a place have no colour. `add` also turns Pixel Values on. The points
aren't part of the edit and are forgotten when the app closes. To read a colour without the window, use
`photo.vectorscope {"at": [x, y]}`.

`ui.dock` accepts `operation` and `panel`. Operations are `open`, `close`, `activate`, `float` (with finite positive `rect: [x, y, width, height]`), or `move` (with `target` and `zone: center|tab|left|right|top|bottom|above|below`; `Center`, `Left`, `Right`, `Top` and `Bottom` also parse, while `tab`, `above` and `below` are lowercase only). Center and tab group with the target; side zones split beside it; above and below put the panel in a new group above or below the target's group. `ui.dock.reset` restores the default arrangement. Invalid moves return an error without changing the layout. Both commands return `{"docking": workspace}`.

Invoke these UI commands through `engine.execute`, for example `{"command":"ui.dock","params":{"operation":"float","panel":"tools","rect":[100,100,320,440]}}`.

Advanced `ui.dock` operations use the same validated transaction as pointer gestures:
`moveFloating` updates `rect`, `resizeSplit` accepts a boolean child `path` and
`size` (`{"Ratio":0.5}`, `{"FixedFirst":280}`, or `{"FixedSecond":280}`),
`setStackOpen` takes `open`, and `resizeStack` takes a point `height` or null.
A center `move` can include `before` (panel ID or null to append) for tab order.
The equivalent `{"action": ...}` form accepts a serialized shared docking action;
this is also the form emitted by the renderer. Protected-canvas and app-specific panel
rules apply equally to both forms.
