# LightCraft MCP server

`lightcraft-cli mcp` exposes LightCraft to AI agents through the
[Model Context Protocol](https://modelcontextprotocol.io): newline-delimited JSON-RPC 2.0 over
stdio (protocol revision `2025-06-18`; `2025-03-26` and `2024-11-05` clients are accepted). The
server lives in `crates/mcp` (`lightcraft-mcp`, layer L5) and is hand-written: no async runtime,
no C dependencies.

It runs in one of these modes:

| Mode | Command | What it drives |
|---|---|---|
| **Open window** | `lightcraft-cli mcp [--when-closed launch\|headless\|error]` | While the open LightCraft window accepts agents (Settings › AI Agents shows whether it does), each tool call goes to it, found by itself: no port, token or flag in the client's configuration. Otherwise a session without a window. See [Agents in the open window](#agents-in-the-open-window). |
| **Headless** | `lightcraft-cli mcp --headless`, or with `--demo`, `--library DIR` or FILES/FOLDERS | An in-process engine `Session`. Develop, render and export without a window. Plain `mcp` is this mode while no window accepts agents. |
| **Connect** | `lightcraft-cli mcp --connect [127.0.0.1:7980]` | A running desktop app started with `lightcraft --control 7980`, through its loopback JSON-lines control channel ([control-protocol.md](control-protocol.md)). Use the same port in both. |

The connect mode, and the open-window mode while it can reach a window, add the UI tools (screenshot, clicks, keys, pointer gestures); a session without a window doesn't list them, with the exceptions below. In the open-window mode that means an established headless session (it stays headless until the MCP server restarts) and a session where agents aren't allowed. The exception: before a route is established, with agents allowed, the UI tools are listed even without an open window when the closed-app choice is `launch` (a UI call opens the app) or `error` (the call's message says to open it); with `headless` and no open window they are not listed.

Options: `--library DIR` opens (or creates) a persistent LightCraft library — the same crash-safe
format the desktop app uses (`LightCraft Library` in the Pictures folder by default there) — so ratings, edits and albums
survive between sessions (with `--demo`, a new library is seeded with the demo photos). A library
is open in one program at a time (`catalog.lock` in the library folder): while the desktop app has
it open, `--library` on the same folder fails with "This library is already open in LightCraft
(process N …)" — use connect mode to work with the running app instead;
`--demo` starts the headless session with the procedurally generated demo library;
`--command-tools` also lists one tool per command (see below; by default only the helper tools are
listed, and `--compact`, which used to ask for that, is still accepted). In connect mode the server starts even when
the app is not running yet and connects on the first call (and reconnects if the app restarts).
With `--command-tools`, an initial `tools/list` while the app is offline contains only helper tools.
The server does not poll while idle. After the app starts, request `tools/list` again to get the full list,
or allow the next `tools/call` or `resources/read` request to trigger the connection check. A successful check after an incomplete list
can send `notifications/tools/list_changed`, telling the client to refresh its list.
A request is sent again (once) only when it never reached the app: it could not be sent, or the app's
idle-close notice came back in its place (the app closed the idle connection without reading it; see
[control-protocol.md](control-protocol.md)). If the connection drops after a request
was sent but before its reply, the tool fails with "the outcome is unknown" and nothing is resent, so a
command such as undo can't run twice: check the app's state before retrying. Replies must be
newline-terminated, at most 64 MiB before the newline (including encoded previews/screenshots),
and carry the request's integer `id`, a boolean `ok`, and either a `result` or a string `error`.
A malformed, incomplete, oversized or mismatched reply also closes the connection and reports
an unknown outcome without resending. An idless `ok: false` with a string `error` is preserved
as a pre-dispatch refusal (for example, too many control connections); the next call reconnects.

Logs go to stderr; stdout carries only protocol messages.

## Agents in the open window

While the desktop app accepts agents in its window (Settings › AI Agents shows whether it does and on which
port), it:

- serves its control channel for agents on `127.0.0.1` (Settings › AI Agents › Control Port; 0, the default,
  picks a free port), with a token kept in its settings folder (`agent-control.token`, readable by its owner only);
- publishes where in `agent-connection.json` beside it, which `lightcraft-cli mcp` reads on every tool call, so
  the app may start, quit or change port while the MCP client stays connected;
- stops the server and removes the file as soon as it stops accepting agents, without a restart. A file a crashed
  launch left behind is removed at the next start.

The CLI signs in with a challenge handshake: the app first proves it holds the token, and the token itself
never crosses the wire, so a program that took the port of an app that quit learns nothing. The window's
requests run through the same control methods as `--control` ([control-protocol.md](control-protocol.md));
replies are capped at 8 MiB on this channel, so ask for screenshots and renders with a `path` or a `maxSize`.
For Named People, call `faces.people` through `command_run` or `cmd_faces_people`. Pass each returned `nextCursor`
as `cursor` with the same `sort` until `nextCursor` is `null`. A card with `name: null` has a separate `nameCursor`
for reading its [full name in chunks](faces.md#the-people-view).

While agents may use LightCraft but it is closed, Settings › AI Agents › *When LightCraft is closed* decides
(`--when-closed` overrides it for one session): open LightCraft and wait for it, work without a window, or an
error that tells the agent to ask you to open it. A session that went headless stays headless, so the library
doesn't change under the agent. Listing the tools never starts the app; only a tool call does.

`lightcraft --control PORT` keeps its own server for the whole run, which connect mode reaches; Settings › AI
Agents then says the launch options manage the connection. LightCraft Nightly and in-memory sessions (`--memory`, `--demo`) take no agents this way, and the web version has no
connection for them.

Settings › AI Agents changes only by your own input: no command writes it, and a change made by control input
(an agent's click or typing) is not saved. The folders there are what the `agent_folders` tool tells the
agent (empty: `Documents/ArtCraft/Agents/LightCraft`). LightCraft doesn't hold an agent to them yet, on any
path, and `agent_folders` says so (`"confined": false`). Their Browse… buttons don't open a folder picker yet;
type the path.

LightCraft writes no MCP client configuration itself: add `lightcraft-cli mcp` to your client as below. To drive
a window that doesn't accept agents, start it with `lightcraft --control 7980` and use connect mode.

## Automation roots

`lightcraft-cli mcp` can keep an agent's file access to the folders you give it, for a server that hosts agents or any
other unattended use:

- `--automation-read-root DIR`: reads stay inside `DIR` (or the write root).
- `--automation-write-root DIR`: writes stay inside `DIR`.

```sh
lightcraft-cli mcp --automation-read-root /srv/inbox --automation-write-root /srv/out --library /srv/library
```

Either flag also accepts `--flag=DIR`. A folder whose name starts with `-` has to use that form (`--automation-read-root=-folder`). The flags are rejected when:

- one of them is given twice (the space form and the `=` form count as the same flag)
- the folder operand is missing
- the folder text is empty (`--automation-read-root=`)
- the next argument starts with `-` and was not passed with `=`
- `--connect` is set as well (a running app is not confined by these flags)
- the folder does not exist, or exists and is not a directory (`cannot open the automation read root` / `cannot open the automation write root`)

The rules:

- **A root grants its own kind only.** Reads are allowed inside either root, writes only inside the write root. With only
  a read root nothing can be written by a command or tool that takes a path; with neither option nothing is confined.
  The roots confine the paths a caller names: the library's own folders and files (smart previews, caches, the catalog and
  its settings) are written by the app wherever the library is, and are not part of what a root grants.
- **A file has one name.** An existing file with any other name is refused, even when the name that was
  checked is inside a root, because another name may lie outside. A name count that cannot be read is refused too.
  A directory is judged only by where it is.
  The library's own profile files are the one exception for writing: replacing or removing one drops that
  name only, so another name of the file keeps its bytes. Reading one with a second name is still refused.
  A network drive that the operator mapped to a letter is a drive to the roots: telling it from a local one needs a system
  call this crate does not make. A path written as a share (`\\host\share`) is judged as written and refused unless a root is
  on that share.
- **A path outside the roots looks the same whether or not it is there.** The error does not say the configured
  folders, and it does not say that an outside folder is missing.
- **Links are followed before a path is judged.** Both the roots and every path are resolved first, so `..`, a link to a
  file or folder outside, and a link that leads nowhere are refused before anything is opened. A file that doesn't exist
  yet is judged by its nearest existing folder. Comparison is by whole path components (`/work2` isn't inside `/work`)
  and exact: a folder that exists counts in its real case, so `C:\WORK` finds `C:\Work` on an ordinary Windows volume, and a
  name that doesn't exist yet has to match. Reserved Windows device names (`CON`, `NUL`, `COM1`, `COM¹`, also cut at a
  period or a colon, as in `NUL:x`) are refused too.
- **A path to another computer is refused before anything is opened.** Opening `\\host\share\x` contacts that host and
  offers it this account's credentials, so on Windows a path is judged as written, not resolved like a drive path:
  `\\host\share`, `\\?\UNC\host\share`, `\\host@SSL\share`, `\\.\` devices, any other `\\?\` name that isn't a drive,
  and `\??\` are all refused. The one exception is a share a root is on (a root may be named by its share).
- **Writing to a link acts on the link.** A write can replace, rename or remove the link itself, so a link's own folder
  has to be inside the write root too, whatever the link points to. A file under a linked folder is judged where it
  really is. A write root that is itself a link is used through paths below it: the link alone isn't writable unless its
  own folder is in the root.
- **Headless only.** `--connect` is refused together with a root: a running app isn't confined by them.
- **Every command is classified.** `Session::execute` checks the paths among a command's parameters before it runs
  (`crates/engine/src/file_access/commands.rs`). A command not in that list is refused, and a test walks the command
  registry so a new command can't land without a line there. `app.export` and the helper tools go through the same check.
- **What a command reaches indirectly is checked where it is opened**: a photo's original and sidecars through the
  library, a watermark or identity plate graphic, a print or proof profile. A catalog or preset can name a file outside
  the roots: it counts as missing and isn't read, and nothing says whether it exists.
- **The check comes before anything else a command looks at.** With roots in force, `photo.convertToDng` on a photo that
  isn't raw and sits in a read-only place answers with an error, not a skip entry. `app.export` is the exception:
  a preset is merged into the parameters first, and those merged parameters are what is checked.

Refused while roots are in force: `export.addToPhotos` and `addToPhotos` on an export (hand files to another application), `library.devices` (lists
the mounted volumes), `library.fetchCamera` (reads from a connected camera), and `library.findMissingOnOtherDrives` (searches other mounted drives).

Not confined, on purpose:

- What the operator chose at startup: the `--library` folder with its catalog, previews, archives and the
  import index of a Lightroom import (a link or a second name in its place is judged like any path).
  A smart preview is written there from a photo the roots can read. A photo the catalog names outside
  the roots counts as missing and is not read, including as the source of a smart preview.
- The app's own folders: settings, user presets and templates, the denoise and face models and the lens and place-name
  data it downloads. No path an agent gives reaches them, but a shared server should give each client its own `HOME`.
- Other programs. A path is checked and then opened, so a process that swaps in a link in between can still win. A file
  with more than one name is refused, because another name may lie outside the roots; a name count that cannot be read
  is refused too. A file with one name is an ordinary file. The roots keep an agent to the files it was given; they
  don't replace an operating-system sandbox.

Where the file-touching commands are checked, besides the check of their parameters:

| Commands | Access | Checked in |
|---|---|---|
| `import`, `library.import`, `library.importPreview`, `library.browse`, `library.findMissing`, `library.autoImport*`, `folder.synchronize`, `folder.scanChanges` | Read (`move` also needs write on the source; `destination` needs write) | `walk.rs`, `files/fs.rs`, `import_move.rs`, `cmd/library/`, `cmd/browse.rs`, `sync.rs` |
| Originals and sidecars, read | Read | `files/fs.rs`, `files/preview.rs`, `sidecar.rs`, `import/job.rs`, `focus_scan.rs`, `cmd/query.rs` |
| `photo.saveMetadataToFile`, `folder.saveMetadata`, automatic sidecars | Write | `sidecar.rs`, `cmd/folder_metadata.rs` |
| `export`, `app.export`, `render_photo` with a `path`, `export.contactSheet`, `print.exportPdf`, `slideshow.export`, every `*.export*` of presets and templates | Write (a render without a `path` stays in memory) | `export/place.rs`, `originals.rs`, `slideshow_export.rs` |
| `folder.create`, `folder.rename`, `folder.move`, `photo.moveToFolder`, `photo.rename`, `photo.trashFiles` | Write on both ends / original | `cmd/browse.rs`, `rename/fs.rs`, `cmd/manage.rs`, `cmd/trash.rs` |
| `photo.duplicate`, `photo.convertToDng`, `photo.editExternal` | Read the source, write the copy | `cmd/convert.rs`, `export/place.rs` |
| `library.smartPreviewsLocation` | Write | `cmd/previews.rs` |
| `photo.relink`, `photo.autoTagTracklog`, `keyword.import`, `curve.importPresets`, `preset.import`, `mask.importEffects`, `profile.import`, `print.template.import`, `slideshow.templates.import`, `denoise.models.install`, `faces.models.install`, `map.search`, `metadata.fillLocations` | Read | `file_access/commands.rs`, and the command's own file where it opens one |
| `library.inspectLightroom`, `library.importLightroom` | Read, the `-wal` file too | `lightroom_catalog.rs` (`read_source` and `read_file`) |
| Watermark and identity plate graphics, print and proof profiles | Read | `export/watermark.rs`, `print_color.rs`, `proof.rs`, `display.rs` |

## Wiring it into a client

Build once: `cargo build --release -p lightcraft-cli` (binary: `target/release/lightcraft-cli`).

### Claude Code

```sh
# headless, with a folder of photos imported at start
claude mcp add lightcraft -- /path/to/lightcraft/target/release/lightcraft-cli mcp ~/Pictures/shoot

# or: the open desktop app, while it accepts agents
claude mcp add lightcraft-app -- /path/to/lightcraft/target/release/lightcraft-cli mcp

# or: a desktop app started with `lightcraft --control 7980`
claude mcp add lightcraft-app -- /path/to/lightcraft/target/release/lightcraft-cli mcp --connect 127.0.0.1:7980
```

Or check a project-scoped `.mcp.json` into your repo:

```json
{
  "mcpServers": {
    "lightcraft": {
      "command": "/path/to/lightcraft/target/release/lightcraft-cli",
      "args": ["mcp"]
    }
  }
}
```

### Codex

The macOS release includes a separate `lightcraft-cli-<version>-macos-universal.zip`;
unpack it alongside the desktop app if you do not want to build from source. Use the CLI
and app from the same release. Verify both downloads against that release's `SHA256SUMS.txt`.

Register the CLI's stdio server with Codex using its **absolute** installed path:

```sh
# Headless: a persistent library whose edits survive MCP restarts.
codex mcp add lightcraft -- "/absolute/path/lightcraft-cli" mcp --library "/absolute/path/library"

# Live desktop: the open window, while it accepts agents.
codex mcp add lightcraft-app -- "/absolute/path/lightcraft-cli" mcp

# Live desktop on a loopback port: start the app first, on the matching port.
"/absolute/path/LightCraft.app/Contents/MacOS/LightCraft" --library "/absolute/path/library" --control 7980
codex mcp add lightcraft-app -- "/absolute/path/lightcraft-cli" mcp --connect 127.0.0.1:7980
```

### Clients that start several connections

Even a single desktop client can start a separate stdio server for each chat or a
background discovery session. Each `mcp --library` process needs exclusive access.
The first can hold the library even when you see no other chat. A second process
returns an initialization error with the lock owner (program, process ID and
computer when available) and exits. If the client shows only a failed handshake,
check its server stderr log or the library's `catalog.lock.owner` for clues.
Close the owning session normally. Do not delete the lock files.

On a failed library open, the CLI writes the diagnostic to stderr and exits
with status 1. For piped stdio it also makes a best-effort JSON-RPC error
reply (code `-32000`) to the first complete `initialize` request with a
string or integer ID, echoing that ID. Notifications, responses, null IDs and
other methods do not get a startup reply. The CLI reads at most 1 MiB in
total and waits up to two seconds for the newline-delimited request and
the reply together. An incomplete request or a stalled pipe can leave the
client with only the stderr diagnostic. These limits apply only to failed
startup, not normal sessions.

For concurrent connections, use the loopback example above. Open the intended
library once in the desktop app with `--control 7980` and replace the headless
registration with `mcp --connect 127.0.0.1:7980` for every connection. The desktop
app owns the library and all clients share its state, including the selection.
Check the active photo before editing.

Choose one mode for a library: a headless server cannot open a library already locked by
the desktop app. The open-window and connect modes edit the window's actual library and find
the app again after it restarts. An external library path keeps the catalog on that drive. Copy/move imports
default to the library's `Originals/` folder; add-mode imports keep the originals at their
existing paths. The library path does not relocate settings, logs or optional models (see
the README's settings/log locations). Make sure an external drive is mounted before
starting either process.

Use `folder.scanChanges` with `{"path":"…","mode":"fast"}` to check names of
known photos. The result counts originals with listed sidecars in `sidecars`.
Fast skips checks for replaced originals and changed sidecar contents. It still
probes new files for duplicates and moves, and verifies uncertain paths when a
directory listing is inconclusive. Use `mode: "full"` (default) to check sizes
and sidecar contents. Pass `scanned: true` to `folder.synchronize` to act on
the reviewed scan. A different explicit mode requires a new scan, and
`readMetadata: true` requires Full.

Folder imports, Local browsing and Synchronize Folder scans skip the library's managed
folders, including `Originals/`, `thumbs/` and links to files inside them. Photo folders
beside the catalog remain browsable. Import still attempts explicitly selected files.

`codex mcp list` confirms registration, not a successful tool call. After adding the server,
restart the client's MCP connections and verify `doc_inspect` or `query_photos` against the
expected library before editing. Configuration options are in the
[Codex MCP documentation](https://developers.openai.com/codex/mcp/).

### From an installed release

The release packages ship `lightcraft-cli` alongside the desktop app, so no build is needed:

| Install | CLI |
|---|---|
| Windows (MSI) | `%LOCALAPPDATA%\Programs\ArtCraft\LightCraft\lightcraft-cli.exe` by default (`C:\Program Files\ArtCraft\LightCraft\lightcraft-cli.exe` for an all-users install, under `Program Files (x86)` instead for the 32-bit build, or wherever you installed it otherwise), not on `PATH` |
| Linux (deb, rpm) | `/usr/bin/lightcraft-cli` |
| macOS | `LightCraft.app/Contents/MacOS/lightcraft-cli` (inside the app), or the separate `lightcraft-cli-<version>-macos-<arch>.zip` release asset |

```sh
# Windows (PowerShell), default install folder
claude mcp add lightcraft -- "$env:LOCALAPPDATA\Programs\ArtCraft\LightCraft\lightcraft-cli.exe" mcp
# Linux, or macOS with the CLI unzipped onto PATH
claude mcp add lightcraft -- lightcraft-cli mcp
```

### Other clients (Claude Desktop, Cursor, …)

Every stdio MCP client takes the same shape: a `command` plus `args`. For example
`claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "lightcraft": {
      "command": "/path/to/lightcraft/target/release/lightcraft-cli",
      "args": ["mcp", "--demo"]
    }
  }
}
```

During development you can also point the client at `cargo run --release -p lightcraft-cli -- mcp`
(with `"cwd"` set to the repository), at the cost of a slower start.

## Shared core tools

These follow the same conventions as [filmcraft #28](https://github.com/storytold/filmcraft/pull/28).
They are listed with or without `--command-tools`; existing documented helpers remain listed too.
The older `list_commands` and `run_command` names remain callable but are not advertised.

| Tool | Arguments | Result |
|---|---|---|
| `command_list` | `filter?`, `enabled_only?` | Command catalog |
| `command_run` | `id`, `params?` | Command result; one with `notSaved` beside what the command did (see below) has `isError: true` |
| `command_batch` | `steps: [{id, params?}]`, `stop_on_error?` | Counts and per-step results; stops on error by default. An Edit In, export (photo files or a contact sheet), Trash report, preset import or mask effect import result with `notSaved`, an export that lists a photo with an `error` in `files`, and an Edit In or Open Original with a text in `failed` (the editor didn't open a file) or photos in `notMade`, keep `ok: true` and their contents, and count as failed (a headless export is always synchronous, `background: true` or not, so it lists them; the desktop app's reply to `background: true` has no `files`, so it is not counted). Set `stop_on_error: false` to go on after one |
| `doc_inspect` | none | Library state and catalog counts |
| `render_preview` | `id?`, `max_side?`, `format?` | Image; neither changes selection nor saves a file |

Each edit in a batch has its own undo step. Connect mode also lists `ui_inspect`,
`ui_screenshot` and `screenshot`. `render_preview` and `ui_screenshot` only return an image, while
`render_photo` and `screenshot` can also save it to `path`. The older names `list_commands`,
`run_command {command, params?}` and `inspect_ui` are no longer listed but stay callable as aliases
of `command_list`, `command_run {id, params?}` and `ui_inspect`, so existing clients and scripts
keep working.
Ports and connect mode are unchanged.

Every listed tool has a title and all four MCP hints. Generated command tools are marked as edits
unless the engine reports `read_only: true` in `engine.commands`. UI-only commands omit the field
and are treated as edits. A read-only command itself makes no edit; internal caches may refresh,
and a call can still advance work already queued by the app, such as retrying an earlier save.
Generated read-only commands are marked read-only, idempotent and non-destructive.
`export`, `render_photo` and `screenshot` have `readOnlyHint: false` and
`destructiveHint: true`: their caller-supplied output paths can replace existing files, even
when a path is optional. The image-only `render_preview` and `ui_screenshot` remain read-only
and non-destructive. These annotations are client hints, not a file-access sandbox.
`export` is not idempotent because the default conflict policy chooses a new filename on repeated calls.
Unknown helper argument keys return JSON-RPC `-32602` naming the key and accepted arguments.
Generated `cmd_*` tools accept any keys: the registry has prose parameter docs, not
machine-readable schemas. Each tool's input schema lists the top-level keys its doc names (with the
doc's words as their description), typed only where that is certain: `boolean` for `bool` params and
`string` for text keys such as `name`, `title` and `path`. Clients send untyped arguments as strings
(`{"id": "11"}`), so the server turns a string that is a JSON number, boolean, null, list or object
back into that value before the command runs, reading that command's doc to tell text from
numbers: a key holds text when it is a known text key or its doc says text or name (`photosAlbum?:
top-level album name`, `watermark?: text | {…}`). Text keeps its text, so an album can be named
`2008`; it is only decoded when the string is a JSON list or object, or `null` where the doc offers
it. Nested params stay free-form. Existing command validation (including strict
export options) is preserved. Escaped tool panics return `isError: true`, and the session keeps
serving; backend panics during resource reads or tool listing return an internal error.
`prefs.setBackgroundPrep` rejects unknown setting names and rejects `settings` when `reset` is true.
Reset requires an open library.
The headless backend owns its session directly, without a session mutex.

`import`, `set_develop`, `command_batch`, `render_photo`, `render_preview` and the screenshot tools
declare an `outputSchema`; each successful result carries a conforming `structuredContent` (the
text block stays for older clients). The image tools return `{id?, width, height, path?}` as
`structuredContent` next to the image. Other tools declare none: their result shape depends on the
command or the backend (`export` answers differently with and without the desktop app).

`lightcraft://document` and `lightcraft://commands` contain JSON matching `doc_inspect` and
`command_list`. Existing resources remain available. Requests declaring MCP 2026-07-28 in
per-request `_meta` receive `resultType: complete` and list/read cache hints; reads are not cached.

## Tools

### Helpers

Start `lightcraft-cli mcp` with **`--allow-trash-files`** only for clients you trust to move originals
and their sidecars to the system Trash. The grant covers `photo.trashFiles`, `dialog.trashFiles`,
`library.emptyRecentlyDeleted` with `files: "trash"`, and `edit.redo` when the next history entry is
a Trash operation. It also permits permanent erasure on disks without a Trash when the command
explicitly requests `noTrash: "delete"`. Ordinary redo and Empty Recently Deleted without file
removal remain available by default. In 0.24.0, `photo.trashFiles` and
`library.emptyRecentlyDeleted` with `files: "trash"` ran over MCP without this option; clients that use
them must now add it. The option covers direct command calls, including batches and
generated tools. For connected sessions, update the desktop app too so its engine checks the redo
entry. A client with desktop input access can still operate the UI.

| Tool | Does |
|---|---|
| `command_list {filter?, enabled_only?}` | Every command: id, label, menu, shortcut, parameter doc, enabled now |
| `command_run {id, params?}` | Run any command by id. `develop.beginInteraction` returns `{interaction: number}`; passing `interaction` in `params` on follow-up commands (`develop.set`, `crop.*`, `develop.endInteraction`, `develop.cancelInteraction`) rejects the call with an error (`interaction <n> was replaced by interaction <m>` or `interaction <n> has ended`) instead of writing into or ending another client's interaction. Omitting `interaction` keeps the unscoped behaviour. |
| `import {paths, album?, mode?, destination?, organize?, missingDate?, rename?, event?}` | Import files/folders (folders are scanned recursively); the first new photo becomes active. `mode: "copy"` copies into `destination` (default: the library's Originals/), `mode: "move"` moves there (each original and its XMP sidecars are removed from the source only after the copy is verified and catalogued; duplicates and failures keep their sources; the result's `moved` / `kept` list what moved and what stayed, and why; undo leaves the moved files at the destination), filed by `organize`: `date` (YYYY/YYYY-MM-DD), `month` (YYYY/YYYY-MM), `yearMonth` (YYYY-MM), `flat` or a folder template such as `{date:%Y}/{date:%Y%m%d}` (→ `2026/20260114`) or `{date:%Y}/{date:%B}` (→ `2026/January`; capture date, else the file date or import date; always inside the destination), and named by the `rename` template (`command_run photo.renameTokens` lists the shared tags). Both import templates accept `{camera_serial_number}`, `{camera_make}`, `{lens_make}` and `{event}`. To combine a camera body serial number, capture time and original trailing digits, use `{camera_serial_number}_{date:%Y%m%d%H%M%S}_{num}`. In a file name, missing metadata leaves a gap; in a folder template, a level with missing metadata is named `unknown`. When using `{event}`, supply `event` for that import, for example `"organize": "{date:%Y}/{event}", "rename": "{event}-{seq:3}", "event": "Spring concert"`. Slashes in the event name cannot make folders, and braces are literal. To keep the text `{event}` in an older template, pass `"event": "{event}"`. An older desktop can still run the import if each event tag matches the value exactly, including case. Without a capture date, `missingDate` can use the file date (`file`, default), a single `Unknown Date` folder (`unknown`) or `0000-00` (`zero`). The choice leaves file names and catalog dates alone and has no effect on a flat destination. Use `command_run library.autoImport` with `copy: true` and the same `organize` and `missingDate` settings for a watched folder. Its template cannot use `{event}`. |
| `query_photos {filter?, sort?, offset?, limit?}` | Photos in the current view (or matching a catalog `Filter`, e.g. `{"rating":3}`). Unknown filter fields return an error with the valid names. Use `{"filter":{"text":"-keyword:Occasion"}}` to find photos without the keyword Occasion or any of its descendants. The same text works in the rules of `album.createSmart`. Use `{"filter":{"missing":"caption"}}` to find blank captions; other choices are `gps`, `keywords`, `title`, `camera`, `lens`, `creator`, `copyright`, `rating`, `flag` and `label`. Use `{"filter":{"jpegOnly":true}}` for JPEG photos. |
| `select_photos {ids, active?, mode?}` | Set the selection / active photo. Every id (and `active`) must be in the library: an unknown id is a tool error (`no such photo 9999`) and the selection and active photo are left as they were |
| `list_controls {section?}` | Every develop slider: id (`light.exposure`…), range, default, current value |
| `get_develop {id?}` | Full develop-settings JSON, with `process`: the rendering process the photo is on ([process-versions.md](process-versions.md)), and `profile.missing: true` when the profile it names can't be rendered with (deleted, or its file missing or damaged): the photo keeps the id and renders without the profile (also in `lightcraft://photo/…` under `develop.profile`) |
| `set_develop {id?, values?, settings?, label?}` | `values`: `{controlId: number}`; `settings`: partial develop JSON deep-merged. Undoable. A `crop.angle` value turns the crop as `crop.straighten` does: kept if it still fits, else shrunk to the largest crop of its aspect inside the photo (`settings` is merged as given, unfitted). White balance: `values` with `wb.temp` / `wb.tint` is Kelvin on raws with colour matrices (DNG, and cameras LightCraft has matrices for) and relative (6500 = as shot) elsewhere; a `settings.wb` with `temp` / `tint` and no `"scale": "kelvin"` is read on the relative scale on every raw, and one that names only `temp` or only `tint` resolves the field it leaves out against the photo, so that field keeps its look; on a photo still on As Shot (or on a named white balance preset, on a raw with matrices) the white it really renders is written out as Custom values first, so the number named takes effect instead of being stored unread (#2910, and its review); `apply_preset` resolves a preset that names one number the same way (see [control-protocol.md](control-protocol.md)) |
| `apply_preset {preset, amount?, ids?}` | Apply a preset (ids from the `presets.list` command) |
| `crop {id?, rect?, angle?, reset?}` | Normalized crop rect `[x0,y0,x1,y1]` and straighten angle; at least one of `rect`, `angle`, `reset: true`. The crop always ends inside the photo: an `angle` alone keeps the crop if it still fits, else shrinks it to the largest of its aspect that does |
| `render_photo {id?, size?, format?, path?}` | Render with current settings → **image content** (PNG, or JPEG with `format: "jpeg"`), long edge `size` (default 1024) |
| `export {path \| dir, id? \| ids?, format?, longEdge? \| shortEdge? \| width?/height? \| megapixels? \| percent?, dontEnlarge?, ppi?, quality?, colorSpace?, bitDepth?, watermark?, …}` | Full-quality render to `.png` / `.jpg` / `.tif` / `.webp` / `.avif` / `.jxl` (`jxlLossless`, `jxlEffort`, `jxlProgressive`); `format: "original"` copies the file + an XMP sidecar with the edits, `format: "dng"` writes raw photos as DNG with the edits embedded. No size param = 3000 px long edge; `longEdge: 0` = full size (cropped, native resolution); `width` + `height` fit either orientation (Lightroom's Dimensions); with `fit: "widthHeight"` they limit the width and the height as the photo stands (Width & Height); `dontEnlarge` defaults to true |
| `agent_folders` | Where to open and save files: `read_folder` and `write_folder` (Settings › AI Agents, else `Documents/ArtCraft/Agents/LightCraft`), and `confined: false` (LightCraft doesn't hold an agent to them yet) |

For rendered exports, `"watermark": {"text": "{title} — {caption}", "photoTags": true}`
draws each photo’s own text. A plain string or an object without `photoTags: true` prints
the text literally, including braces. In the Export dialog, **Insert…** turns on **Use photo tags**.
You can also turn it on when typing tags yourself. Use `{date}` for the
capture date (or import date if missing), `{date:%Y}` for the year, `{filename}` for the
original file name without its extension and `{file}` for the full name. `{creator}` and
`{copyright}` follow any export rights overrides. Missing values are blank and unknown tags
stay literal. Watermarks are visible pixels even with `"metadata": "none"`. With that policy,
include only rights overrides for the creator or copyright tags drawn in the text.
A graphic replaces the text.

An explicit `path` requires exactly one photo. Use `dir` for multiple photos.
The `conflict` policy applies to both `path` and `dir`, including when a preset supplies the policy.
Earlier versions silently replaced an existing file at an explicit `path`. Scripts that depend on
replacement now need `"conflict": "overwrite"`. By default, `unique` keeps the existing file and
tries `name-2.ext`, `name-3.ext` and so on. Read `files[].path` for the actual destination.
With `skip`, a collision returns a `{"skipped": path}` entry. The folder is checked before the
photos are made, so one whose file is already there is not rendered.

`update` exports a set again without touching what needn't be. The library keeps a record of the files its exports wrote
(`exports.jsonl`: the path, a hash of the content, and a hash of what it was made from: the edit, options, metadata,
original file, watermark graphic and LightCraft version). Its first line, `{"lightcraftExports":1,"id":…}`, marks it as
LightCraft's, and `exports-id.json` beside it holds the `id` of this library's own record: back both up together. Another program's file of
that name, another library's record or one without its `exports-id.json` is never used or changed, and the library's
exports are then remembered only while it is open: move that file away to have the record kept. An existing file is

- replaced when an export of this library wrote it for the same photo, it still has that content, and the photo would
  now come out differently;
- left alone when it is up to date, without rendering the photo: `{"skipped": path, "reason": "upToDate"}`;
- kept when it differs from the export or its content or identity can't be verified (`"reason": "changed"`), or no
  export of this library is known to have written it (`"unknown"`). This includes exports from before the record
  existed, exports from another library and every file when the record can't be read or verified as this library's.
  A session without a library on disk remembers its exports only until it ends.

Update also checks the image's recorded XMP sidecar when the new format writes only the image and the sidecar still
belongs to that photo, including when recreating a missing image. If the image is missing, Update can find its record
through the surviving XMP under an alternate spelling that the filesystem identifies as the same sidecar. It checks
that XMP before writing the image. Every conflict policy carries forward a verified sidecar from the same photo when
recreating its image. An image-only overwrite leaves ownership of the XMP with the
photo whose export last wrote it. A file this library exported from another photo counts as taken, so
the name gets a number as with `unique` when the new export would write that file. Alternate spellings refer to the
same export when the filesystem identifies them as the same file.
The result of every export has `counts: {written, upToDate, skipped, failed}`; `skipped` doesn't include the files
that are up to date.

An Original export keeps the image and XMP sidecar together. If Update skips an identical output and finds it
missing at publication, the export is incomplete. A collision on either name,
including a dangling symlink, applies to both. With an explicit `path`, an absent sidecar reserved
for a catalogued original also counts as a collision. Folder exports refuse to create that sidecar.
Overwrite cannot write a protected file. Every policy rejects an explicit `path` naming a folder,
a catalogued original or its sidecar, or an Original export name like `chosen.xmp` that gives the
image and its sidecar the same path.

`get_develop {id}` and `render_photo {id}` use that photo without changing the selection.
`set_develop`, `crop` and `export` with a supplied photo `id` end the current edit interaction,
replace the selection with that one photo and make it active. Without `id`,
`get_develop`, `set_develop` and `crop` use the active photo; `render_photo` also falls back to the first
selected photo, and `export` uses the selection for batch export, as above.

### Open-window and connect modes only

| Tool | Does |
|---|---|
| `screenshot {maxSize?, format?, path?}` | The app window as an image, after pending renders finish |
| `ui_inspect` | View, panel, window/image rects, selection, status |
| `set_ui {state}` | Merge UI state, e.g. `{"view": "detail"}` |
| `list_widgets {filter?}` / `click {widget \| x,y, count?, button?}` | Widgets by automation id; real egui clicks (`button: "right"` right-clicks) |
| `reveal_widget {widget}` | Scrolls a Keyword List row (`keywordRow:<keyword>`, `keywordRowToggle:`, `keywordCheck:`, `keywordShow:`) into view, opening the levels above it; only rows near the view are built and listed |
| `press_key {key, cmd?, shift?, alt?}` / `type_text {text}` | Keyboard input (shortcuts) |
| `clipboard {action, text?}` | Cut, copy or paste in the focused text field (⌘X / ⌘C / ⌘V; refused when none has the focus; cut and copy write the system clipboard); `ui_inspect` → `copied` is what was copied |
| `pointer_gesture {events}` | Gestures in normalized image coordinates (brush strokes, gradients, crop handles) |

In headless mode these return a tool error explaining how to start the app.

### One tool per command

Everything is a command in LightCraft. With `--command-tools`, `tools/list` also contains one tool per
entry of the command registry (engine commands, plus the app's UI commands such as `view.detail` when
connected): the id with `.` replaced by `_` and a `cmd_` prefix — `photo.rate` → `cmd_photo_rate`,
`develop.set` → `cmd_develop_set`, `edit.undo` → `cmd_edit_undo`. Arguments are the command's
JSON params (documented in each tool's description and by `command_list`). Per-command tools are
not advertised by default, but `command_run` still reaches every permitted command. When both flags are
passed, the last one wins; `--compact` turns per-command advertising off again.

Slideshow slides, for example: `cmd_slideshow_layout` reads or changes the slide layout (margins,
zoom to fill, stroke border, cast shadow, backdrop colour, colour wash, background image; saved with
the library) and `cmd_slideshow_preview {id?, width?, height?, path?}` composes one slide with it —
written as a PNG to `path`, or returned as base64 PNG in `png` — so an agent can look at a layout
before playing it. `cmd_slideshow_playback` sets the timing and fades. `cmd_slideshow_overlays` sets the
overlays drawn on every slide (identity plate text or image, rating stars, text overlays with tokens such as
`{caption}` or `{exposure}`, the export watermark); its reply lists `warnings` (an unreadable plate image, tags that
aren't tokens), and `cmd_slideshow_preview` returns each overlay's box. `cmd_slideshow_titles` sets the intro and ending
screens (colour, the identity plate or a line of text, scale, duration), and `cmd_slideshow_preview {title: "intro"}`
renders one. Templates bundle all four: `cmd_slideshow_templates_list` lists the built-in and user templates (and files
it skipped), `cmd_slideshow_templates_apply {id}` replaces the settings with one (the replaced ones stay available as
`{id: "previous"}` for the session), `cmd_slideshow_preview {template: id}` previews one without applying it, and
`cmd_slideshow_templates_save` / `update` / `rename` / `delete` / `import` / `export` manage the user's own (JSON files
in `<settings>/slideshow-templates`).
`cmd_slideshow_export {format: "pdf"|"jpeg"|"video", path, size?, quality?, fps?, container?: "mp4"|"webm",
fullScreen?, name?, ids?, wait?}` writes the slideshow (titles included) as a PDF (a page per slide), a numbered JPEG
sequence in a folder, or an AV1 video (no audio). It runs in the background and returns `{taskId, total, …}`:
`cmd_activity_list` shows its progress, `cmd_activity_cancel {id: taskId}` stops it (nothing is left on disk) and
`cmd_slideshow_exportStatus` gives the result (`pages`, `files`, or `frames` / `samples` / `seconds` for video) or the
error. With `wait: true` the call blocks and replies with the result.

### Find photos with missing metadata

Pass `{"filter":{"missing":"caption"}}` to `query_photos` to find blank captions.
Other choices are `gps`, `keywords`, `title`, `camera`, `lens`, `creator`, `copyright`,
`rating`, `flag` and `label`. You can combine this with other filters.

In Connect mode the app must confirm `missingMetadataApplied: true` on each
`catalog.query` page that uses this filter or a Missing Value rule. If an older app
omits the confirmation, the MCP server returns a tool error and withholds the photo IDs.

### Preview-only raws after an update

A raw LightCraft couldn't decode when it was imported is shown from its embedded preview
(`previewOnly` in `catalog.query`). `previewOnlyDamaged` is true when that reason says the file's raw data is damaged.
The desktop app rechecks such photos in the background when a
library opens in a newer (or older) LightCraft version, so a raw the new decoder handles develops
from its raw data without a manual Reload. Headless sessions don't do this on their own: call
`command_run` with `id: "library.recheckPreviewOnly"` (`params: {all: true}` ignores the version stamps, e.g. to test a decoder
build) → `{checked, updated, cleared}`. Like the app's recheck, it isn't an undo step and keeps
develop settings and history.

When a sample file could help a later version decode such a raw (a variant the decoder doesn't
handle yet; never a file with `previewOnlyDamaged`, nor any other decoder failure that most likely means damage or
a size limit, nor a codec refused for licensing), `catalog.query` also gives
`previewOnlySample: {url, guidance, originalFound}`: where to submit one and what to know first (the site
publishes every file, with its metadata, under CC0). It is `null` otherwise. `originalFound` says whether the
original file is known to be there: `true`, `false` (offline or missing), or `null` when that isn't known. A query
never waits on a file system to find out: with `--connect` it answers from the app's background file checks
(`null` until the first check of the original has finished), and a headless session, which checks no original
during a query, always gives `null` for a file-backed raw. Check that the file exists before submitting it. The
app's notice shows its link only once the original has been found.

## Resources

`resources/list` / `resources/read` serve JSON snapshots:

| URI | Content |
|---|---|
| `lightcraft://library` | Source, filter, sort, selection, undo/redo labels (`library.state`) |
| `lightcraft://photos` | Photos in the current view (`catalog.query`) |
| `lightcraft://photo/active` | Everything about the active photo (`photo.inspect`), including the camera's focus point as `meta.focus` when the file records one ([focus-points.md](focus-points.md); `command_run photo.readFocusPoints {wait: true}` reads it for photos imported before it was read, a few KB per file) |
| `lightcraft://develop/active` | The active photo's develop settings (`develop.get`) |
| `lightcraft://controls` | Every develop control with its current value (`develop.controls`) |

`resources/templates/list` lists two templates that read any photo by id without changing the
selection or the active photo; an unknown or non-numeric id is `-32002`:

| URI template | Content |
|---|---|
| `lightcraft://photo/{id}` | Everything about that photo (`photo.inspect {id}`) |
| `lightcraft://develop/{id}` | That photo's develop settings (`develop.get {id}`) |

Read these resources again to poll current state; they are snapshots, and `initialize` advertises
`resources.subscribe: false`. `lightcraft://photo/active` includes the photo's `id` and `develop`
settings together; `lightcraft://controls` contains slider values for the active photo at that read.
Separate reads can observe different active photos. For controller feedback from GUI edits, use
connect mode; headless mode owns a separate session. See [External controllers](control-protocol.md#external-controllers)
for command mapping, live slider values and polling semantics.

## Example session

```text
→ {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"me","version":"1"}}}
← {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{…},"resources":{…}},"serverInfo":{"name":"lightcraft",…},"instructions":"…"}}
→ {"jsonrpc":"2.0","method":"notifications/initialized"}
→ {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"set_develop","arguments":{"values":{"light.exposure":0.7}}}}
← {"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"{…}"}],"isError":false,"structuredContent":{"ok":true,"controls":[{"id":"light.exposure","value":0.7}]}}}
→ {"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"render_photo","arguments":{"size":768}}}
← {"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"image","data":"iVBORw0…","mimeType":"image/png"},{"type":"text","text":"{\"id\":21,\"width\":512,\"height\":768}"}],"isError":false}}
```

Errors from commands (unknown control, nothing selected, app not reachable) come back as tool
results with `isError: true` so the model can read and correct them; malformed JSON-RPC gets the
standard error codes (-32700 parse, -32600 invalid request, -32601 method not found, -32602
invalid params, -32002 resource not found).

With `--library`, a command whose change can't be written to disk (disk full, …) is an error too:
`saved in memory but not written to disk: <reason>; LightCraft will retry` — the change is applied in the session and
written by the next successful save (see [control-protocol.md](control-protocol.md#when-the-library-cant-be-saved)).
The exceptions are Edit In (`photo.editExternal`), which returns the copies it made with that error as `notSaved` in
the result, `app.export`, the `export` tool and `export.contactSheet`, which return the files they wrote the same way
(see [Export progress and cancellation](#export-progress-and-cancellation)), and `photo.trashFiles` and
`library.emptyRecentlyDeleted`, which return their reports of erased or lost files. Undo and Redo keep their warnings
about lost Trash files alongside `notSaved`. `mask.importEffects` and
`preset.import` return the rows of the mask effects they added. The tool that ran such a command has `isError: true` with that result as its content. `command_batch` counts
such a step as failed (so it stops there by default), as does `lightcraft-cli run`.

Use `command_run` with `photo.labHistogram` to count CIE Lab samples in
a render of the photo with its stored edits. It takes an optional photo `id`,
render `size` and scope `space`. Like `photo.waveform` and `photo.vectorscope`,
it decodes the file when needed without updating the catalog. As in Pixel
Values, Lab uses the sRGB appearance and D65 white. It measures the edit
without the window's soft proofing or hidden color grading wheels, so its
counts differ from the Edit panel's Lab histogram while either is on.
The arrays `l`, `a` and `b` each sum to `total`. L* bins run from 0 to 100.
Subtract 128 from an a* or b* index for its signed value.

## One-shot commands: `lightcraft-cli run`

For agents that prefer a shell over an MCP session: run any chain of commands in one process and read one JSON
line per command (`{"command", "ok", "result" | "error", "ms"}`; non-zero exit status on failure). An Edit In, export, Trash report,
preset import or mask effect import result with `notSaved`, an export that lists a photo with an `error` in `files` (a headless export is always synchronous, `background: true` or not; with `--connect`, the desktop app's reply to `background: true` has no `files`, so it is not counted), and an Edit In or Open Original with a text in `failed` (the editor didn't open a file) or photos in `notMade`, print as `ok: true`, with their
contents, and count as a failure: the run stops there unless `--keep-going`, and exits non-zero. A word without
`=` starts the next command; `key=value` values are JSON when they parse, else strings; a `'{…}'` argument merges a
JSON object into the params. Quote values with brackets or spaces for your shell (`'ids=[3,4]'`; zsh treats `[…]` as a glob).

```sh
# headless: import, edit, export
lightcraft-cli run --import ~/Pictures/a.dng develop.set control=light.exposure value=0.7 \
    develop.auto app.export path=/tmp/a.jpg shortEdge=1080 colorSpace=displayP3
# a persistent library: edits are saved, later invocations see them
lightcraft-cli run --library ~/lc-lib --import ~/Pictures/shoot library.info
lightcraft-cli run --library ~/lc-lib library.select ids=[3] develop.get
# the running app (same commands, plus ui.* methods)
lightcraft-cli run --connect ui.set view=detail ui.screenshot path=/tmp/ui.png
# JSON lines from a file or stdin: {"command": id, "params": {…}} or {"method": "ui.inspect"}
lightcraft-cli run --demo --script steps.jsonl --keep-going
```

## Other CLI subcommands

```sh
lightcraft-cli render in.dng -o out.tif --opt colorSpace=displayP3 --opt bitDepth=16 --opt percent=50
lightcraft-cli render in.dng -o out.jpg --set light.exposure=0.5 --set light.contrast=20 --size 2048
lightcraft-cli render in.jpg -o out.png --settings look.json --preset <presetId>
lightcraft-cli render in.dng -o out.jpg --opt addToPhotos=true --opt photosAlbum=Trip   # macOS: then into Apple Photos
lightcraft-cli commands [--json]   # the command registry
lightcraft-cli controls [--json]   # develop control ids and ranges
lightcraft-cli calibrate --max 300 ~/Pictures/2026   # camera colour profiles (docs/camera-preview-colour.md)
```

## Tests

- `crates/mcp/tests/it/e2e.rs` — M0.9 acceptance: over the stdio framing, set exposure and render;
  checks the decoded PNG gets brighter/darker. Runs headless and through the TCP transport
  (`Remote`) against a stand-in control server; also import → render → JPEG export of a real file.
- `apps/lightcraft-cli/tests/it/cli.rs` — spawns `lightcraft-cli mcp` with real pipes; `render`;
  `commands`.

## Add to Apple Photos (macOS)

`app.export` (MCP `export` tool, `lightcraft-cli run`, the desktop app) takes `addToPhotos: true` and
`photosAlbum` to hand the files it wrote to Apple Photos, into that album (a top-level album of exactly that
name, made when missing). The result's `applePhotos` is the import job: `{job, running, requested, album}`
plus `{imported, ids, warning?}`, `{error}` or `{skipped}` (with `cancelled: true` when the export was cancelled) once Photos is done; the files are written either
way. Headless (this server, `lightcraft-cli`) waits for Photos by default; the desktop app (connect mode)
answers with the running job and `export.photosImports {job}` gives the outcome. `export.addToPhotos {paths,
album?, wait?}` does the same for files already on disk (`wait` defaults to true headless, false in the desktop
app, which refuses `wait: true`; with `wait: false` headless, the server waits for the import before it exits at end of input). One import
runs at a time, and an export adding to Photos reserves it before it writes: another is refused, naming the
job in the way. On other platforms `addToPhotos: true` is refused before anything is written, and
`export.addToPhotos` is disabled with the reason. The first time, macOS asks the user to allow LightCraft (or
the terminal running `lightcraft-cli`) to control Photos. After that, any client can add any file LightCraft can
read to the user's Photos library (and so to iCloud Photos when that is on), not only exported ones: see [Who
can add what](apple-photos.md#how-it-works).

## Export progress and cancellation

A successful photo file write through `app.export`, `export.contactSheet` or Edit In (`photo.editExternal`) records a
boundary for `history.compress` in the catalog, at the edit that was prepared (an edit still in progress on the
photo, `develop.beginInteraction`, is committed first and saved with the export; an export refused while it is prepared
leaves it in progress, unless the refusal only appears after Auto Sync has carried it to another photo of the batch, and
the `export` tool's `id` selects that photo first, which commits an edit in progress unless it is already the only photo
selected). Boundaries are saved with the library and survive a reopen;
an export whose library was closed or switched before it finished records none. Partial batches establish
boundaries for the photos whose files were written; an Original + Settings export whose XMP sidecar could not be
written establishes none for that photo, as the sidecar holds the look. When the boundaries cannot be saved (the
library cannot be written), the files are still written and reported, with the error as `notSaved` beside them in the
result of `app.export` and `export.contactSheet`; the change stays queued and is retried like any other. An export
that leaves no boundary, and no committed edit in progress, unsaved does not report an older unrelated change that is
still unwritten: `library.info` does. With `--connect`, the desktop app answers `app.export {background: true}` before
the files are written: that reply has no `notSaved`, and the finished export's is in `ui.inspect` → `export` → `last`,
beside its `files`. Compression treats older History steps without control IDs as boundaries too. The standalone
`lightcraft-cli render INPUT -o OUTPUT` command has no persistent catalog. Print PDFs, slideshows, clipboard copies,
and calls that return encoded image bytes without publishing a photo export do not mark the catalog's History.

A successful SDR export to PNG, TIFF or WebP from a Smart Preview reports `transparencyWarning` on its entry in
`files` when the original format can carry transparency. Reconnect the original and export again to retain
its transparency.

A DNG export reports `exposureWarning` on its entry in `files` when the photo's settings give the camera's own raw an
exposure offset that a DNG doesn't get (see [the default base curve](default-tone.md#limits)).

Headless direct `export`, `command_run` with `app.export`, and `cmd_app_export`
(listed with `--command-tools`) calls report photo-count progress when `params._meta.progressToken` is a string or number.
Notifications are strictly increasing, at most ten per second plus the final total. The final message counts photos
processed, including photos skipped by Update. No token means no notifications. `ping` is answered during Update’s destination preflight and at photo boundaries. Other
requests wait in order until the export ends. EOF lets a pending export finish and preserves queued requests.

`notifications/cancelled` with `params.requestId` stops the matching export during Update’s destination preflight or
before its next photo, suppressing its response. Unknown/completed request ids are ignored. A photo already
being processed finishes first: completed photos remain, each written with the existing atomic
file writer, and there are no partial files to delete. Unrelated outputs and earlier exports
are untouched. In a headless batch export, a photo that fails while it is exported (a missing
original, for one) is listed as `{photo, file, error}` in `files` and later photos continue
exporting; when every photo fails, the request is an `isError` tool result that names the
first failure. A photo that can't be prepared (a generated demo photo exported as Original, an
export too large for the computer's memory) makes the whole request an `isError` tool result
before anything is written, as in the desktop app. A failed single-photo export is an `isError`
tool result. Transport mutexes recover poisoning.

If a protocol write or flush fails, the CLI reports the output error and shuts down without
waiting for stdin to close. Output failures are observable only when writing. An active direct
headless export stops during Update’s destination preflight or at the next photo boundary. A synchronous command and
normal backend cleanup must finish first. Completed exports and library cleanup retain their usual guarantees.

Library callers serving process stdin use `Server::serve_stdio(stdout())` once per process and
exit after it returns. Its single stdin worker may remain blocked until process exit. The generic
`Server::serve(input, output)` keeps borrowed input scoped: its caller must arrange input EOF or
an input error, even when output fails.

Connect mode and exports inside `command_batch` remain synchronous and do not report MCP
progress or cancellation. Use a direct headless export call for this behavior.
