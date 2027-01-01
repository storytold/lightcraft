# LightCraft in the browser

`apps/lightcraft-web` runs the same egui UI as the desktop app (`crates/ui-egui`) in the browser,
compiled to WebAssembly and drawn with WebGL2 (eframe's `glow` backend).

## Build and run locally

One-time setup:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <the wasm-bindgen version in Cargo.lock> --locked
```

`cargo xtask web` checks the CLI against `Cargo.lock` and prints the exact install command if
it's missing or a different version.

Build, then serve:

```sh
cargo xtask web            # → <target>/web-site/{index.html, worker.js, lightcraft_web.js, lightcraft_web_bg.wasm}
cargo xtask web --serve    # build, then serve on http://127.0.0.1:8080/ (or `--serve 9000`)
cargo xtask web --dev      # unoptimized build with debug info (faster to compile, slow to run)
```

`<target>` is `target/` unless `CARGO_TARGET_DIR` is set. Any static HTTP server works, as long as
it serves `.wasm` as `application/wasm`. The bundle can't be opened from `file://` (module
workers and OPFS need an HTTP(S) origin; `localhost`/`127.0.0.1` count as secure). If `wasm-opt`
(binaryen) is on `PATH`, the release build also runs it over the module.

The release build uses the `web` Cargo profile (see *Bundle size* below) and writes gzip (`-9`)
and brotli (`-11`) precompressed copies next to each file (`*.gz`, `*.br`, pure Rust, printed
as a size table). `--serve` sends them with `Content-Encoding` when the browser accepts them;
configure a production server the same way (e.g. nginx `gzip_static`/`brotli_static`).

## Video originals (unreleased)

This section describes the development branch, not the released user guide. These instructions
must be checked against a release before moving them into the guide and updating its `verified` tag.

LightCraft cannot yet turn a video into an exported photo. If your selection includes videos,
a photo export skips them and tells you which clips were skipped.

To keep a copy of a video, choose **Original files**. This copies the clip without changing it,
along with a separate XMP file containing its catalogue information.

With **Remove location info** on, LightCraft checks the clip before copying it. If it finds
coordinates or recognized place names (such as city, country or location), or cannot complete
the check, it does not export the clip. It cannot yet
remove location information from videos. Turn the option off only if you intend to share the
unchanged clip, including any location it contains.

### Implementation reference

Desktop, CLI and MCP Original-video exports stream to the destination; browser downloads reuse
stored Blobs. These paths do not buffer the whole clip in Rust memory or impose a clip-size limit.
The CLI's `render` command refuses rendered video output with a nonzero status and no output file;
`--opt format=original` copies the clip instead. Whole-buffer APIs check platform buffer capacity,
physical RAM when known, and allocation failures. `app.memoryBudget` controls cache retention and
scheduling, not whether originals are accepted.

The native and browser metadata scanners share a one-million-top-level-box traversal budget for
fragmented MP4s, while retaining the existing 64 MiB per-box and total metadata caps. QuickTime
and ISO FullBox metadata use the same child-box selection for extraction and location checks.
The same verifier guards buffered APIs, filesystem copies and browser Blobs, including after
storage reload. Empty place-name fields alone do not block export; original bytes remain unchanged
when Remove Location is off.
Failed browser original loads are not requeued every frame: changing selection or explicitly
retrying with `photo.reload` permits another attempt.

## Bundle size

Measured on the full bundle (every codec and raw decoder is in the module), without `wasm-opt`:

| `web` profile                                   | `.wasm` bytes | gzip -9 | brotli -11 | slider job* |
|-------------------------------------------------|--------------:|--------:|-----------:|------------:|
| before: release, thin LTO                       |    15 742 091 | 5 251 664 | 3 473 726 | 3.8 ms |
| fat LTO, 1 CGU, strip, panic=abort, opt 3       |    12 924 849 | 4 779 686 | 3 210 246 | 3.9 ms |
| same, opt-level "s"                             |    13 056 715 | 4 362 536 | 2 959 126 | 6.1 ms |
| same, opt-level "z"                             |    12 648 958 | 4 152 661 | 2 860 173 | 9.0 ms |
| **current:** "s", per-pixel crates at opt 3     |    13 533 126 | 4 583 465 | 3 093 780 | 4.0 ms |

\* median Exposure draft render of the `?bench` loupe in a worker (stage-cached), headless
Chrome. Size-optimizing the pipeline crates costs 50–130 % render time, so `Cargo.toml` keeps
them (pipeline, raster, color, develop, geom, raw, codecs, scenes, preview and the JPEG/PNG
codecs) at opt-level 3 and the rest (egui, eframe, serde, glue) at "s". What goes over the wire
is the brotli column: 3.1 MB, 11 % less than the old build's brotli size and 41 % less than its
gzip size (5.25 MB). `wasm-opt -Oz`, when installed, shrinks it further.

**Fonts.** The browser has no system fonts to fall back on, so CJK text comes from
[craft-fonts](https://github.com/storytold/craft-fonts), the optional `CRAFT_FONTS_DIR` build
input (`CRAFT_FONTS_DIR=../craft-fonts CRAFT_FONTS_REQUIRED=1 cargo xtask web`; release builds
always set both, and without `CRAFT_FONTS_REQUIRED` a face missing from the manifest is only a
warning). On wasm32 `crates/engine/build.rs` embeds BIZ UDPGothic Regular (UI and watermark
fallback), Noto Sans Thai Regular (~214 KiB) and Noto Sans Hebrew Regular (~65 KiB), for Thai and
Hebrew file and folder names in every UI language (a Hebrew name's words stay in logical order,
see [localization-parity](localization-parity.md)), and Noto Sans Georgian Regular for the
Georgian interface. The web bundle also ships Noto Sans CJK SC Regular as `lightcraft_zh_hans.otf`
and loads it before the UI starts. Keeping the 16 MB Chinese face separate leaves the module under
Cloudflare's 25 MiB per-file limit (the older Japanese-only module measured 21.8 MB). Without
`CRAFT_FONTS_DIR`, the web build still works, but Chinese, Japanese, Thai, Georgian and Hebrew
text lack glyphs.

**Fonts the host adds.** A site can list more fonts in `fonts/manifest.txt` next to `index.html`, without
rebuilding the wasm (issue #7503):

```
Vazirmatn | Regular | fonts/Vazirmatn-Regular.ttf | Arab | OFL-1.1 | fonts/OFL.txt | <sha256> | <where it is from>
```

The [hosting notes](../packaging/web/README.md#adding-fonts) describe the file.
`lightcraft_engine::host_fonts` turns it into faces for the UI's font stack, ahead of the served craft-fonts
faces, and `apps/lightcraft-web/src/fonts.rs` fetches it. The request starts with the app and runs while the
library opens. The first frame waits for what is left of it, 1.5 s from the request at most: a face that arrived
before the list was known would keep its script for the session. A face is fetched when text needs its script, with
its sha256 as Subresource Integrity; without a valid sha256 it is fetched unchecked, as it comes from the site that
serves the app itself. Which characters it maps is read when it arrives (`crates/ui-egui/src/host_fonts.rs`), and
the app's own faces draw the rest. A file that isn't a font is refused there. These fonts are for the interface only:
export watermarks and slideshow text use the embedded fonts and have no Arabic shaping (`crates/engine/src/text.rs`),
and LightCraft has no font menus.

## Deploying: headers

`cargo xtask web --serve` sends these on every response. A production server may send them too;
today they are optional:

```
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: require-corp
Cross-Origin-Resource-Policy: same-origin
```

COOP + COEP make the page *cross-origin isolated* (`crossOriginIsolated === true`). That will be
**required** for `SharedArrayBuffer`, i.e. for a future wasm-threads build (`+atomics`, nightly
`build-std`), and gives full-resolution `performance.now()`. The current render workers (below)
don't share memory, so the app runs without them; with COEP on, every subresource must be
same-origin or send CORP/CORS headers (the bundle has no third-party resources). The file names
are the same in every version, so serve them with `Cache-Control: no-cache` (not `immutable`);
`packaging/web/README.md` (shipped as `HOSTING.md`) has the hosting details.

## What works

- **A persistent library.** The library lives in the browser's storage for the page's origin:
  [OPFS](https://developer.mozilla.org/docs/Web/API/File_System_API/Origin_private_file_system)
  when the main thread can write it (`FileSystemFileHandle.createWritable`: Chrome, Edge,
  Firefox, recent Safari), otherwise IndexedDB. Both hold the same layout:
  - `library/catalog.snap`, `library/catalog.log`: the same crash-safe journal as the desktop app
    (`lightcraft-catalog`), plus `presets.json`, `view.json`, `prefs.json` and `ui.json` (panel
    layout). The catalog `Store` is a memory mirror loaded at start-up; every change is flushed in
    the background within a frame or two, each file replaced atomically, in modification order
    (`apps/lightcraft-web/src/files.rs`). View state and UI prefs are saved every second when they
    change (a tab can close without notice).
  - `originals/<content hash>`: the bytes of every imported photo. The catalog refers to them as
    `web/<hash>/<file name>`; the main thread keeps recently used originals in memory (768 MiB eviction budget)
    and loads the rest on demand (the active photo is prefetched).
    Imports read one file at a time. Originals are stored as browser Blobs, avoiding IndexedDB's
    serialized-buffer size ceiling. Videos are hashed in 1 MiB chunks;
    only bounded container metadata enters WASM memory (64 MiB total, skipping movie payloads).
    Original video downloads reuse those Blobs, with no clip-size limit. Remove Location accepts
    verified location-free clips and refuses GPS-bearing or unverifiable metadata without downloading.
    Whole-buffer originals, including images, are not limited by `app.memoryBudget`: it controls
    cache retention and scheduling, not which files may be imported. A single active original may
    exceed the cache target; other originals are evicted instead of rejecting it. Buffer transfers
    use fallible allocation and the cache takes ownership without another full copy.
    WASM's address-space and contiguous-buffer limits still apply, and allocation failures are
    reported explicitly. Destination-backed video exports do not use that byte cache.
    Library backups and restores also process original Blobs in chunks, so large clips remain
    usable there within the existing 4 GB backup limit.
  - `thumbs/<key>.jpg` and `thumbs/index.json` store rendered thumbnails. The cache uses the
    desktop budget. The automatic limit starts at 2 GiB and grows with the photo count and
    preview size. When the cache exceeds the limit, it removes the least recently used entries
    until it reaches 80 % of the limit.

  A new library starts with the procedural demo photos. URL options: `?store=idb` forces
  IndexedDB, `?store=memory` keeps nothing, `?reset` deletes the stored library first (after a
  confirmation: it deletes every imported photo too).

  For a temporary embedded session use `?host=parent&store=memory&workers=0` (the parameters can appear in any order).
  Inline rendering lets the app read imported photos from memory. Default render workers cannot fetch
  those originals without a storage backend. In a memory-only session the app keeps every
  imported original in memory. If a new file would put the originals over 768 MiB, the app
  skips it and keeps the earlier photos available. The notice lists up to three skipped
  filenames and shows an ellipsis after the first 48 characters of longer names. Files with
  identical contents count once. Keep the source files.
  Reloading discards the temporary catalog, edits and settings. The frame takes no library Web Lock.
  Backup and restore are unavailable. A same-origin host receives exports in a `lightcraft:save` message. For a cross-origin parent or a frame with an opaque origin, exports download instead.
  The `lightcraft:dirty` signal tracks pending writes, flushes and save errors. Even a periodic UI
  settings write can turn it on. Without a backend to flush those writes, it can stay on after
  export. A false signal also gives no guarantee that temporary work will survive a reload.
- **Keeping the library safe** (experimental: the library lives only in this browser):
  - The app asks for persistent storage (`navigator.storage.persist()`); when the browser doesn't
    grant it, a notice says the library may be evicted under storage pressure.
  - **File ▸ Back Up Library…** downloads a zip of the library files and every stored original
    (`originals/<hash>/<file name>`, so an unzipped backup is browsable; entries are stored, not
    compressed; at most 4 GB). While a save is failing it refuses to start and says how many
    changes are unsaved and why: the zip copies the stored library files, so it would miss them
    (issue #1508). **File ▸ Restore Library from Backup…** reads such a zip into a
    new library folder (`library-restored-<time>/`; originals already stored are skipped, every
    entry's checksum is verified, and each restored original must match its content hash) and
    only then switches to it (`active-library` names the folder in use) and reloads: the previous
    library stays in storage. Both are web-only (`file.backupLibrary`, `file.restoreLibrary`; the
    desktop library is a folder).
  - A failed save (quota exceeded, storage cleared) is not silent: the catalog then refuses new
    writes, so commands report `saved in memory but not written`, the top bar shows the unsaved
    warning (as on the desktop, see `docs/control-protocol.md`), and saving is retried every
    2 s until it works (`web.stats` → `saveError`).
  - A failed read at start-up is not taken for a missing file: only `NotFoundError` means absent.
    When a stored library file (or the `active-library` pointer) exists but can't be read, the
    library isn't opened and nothing is saved, so the stored copy stays as it was; the window says
    which file failed (issue #1507). A thumbnail index that can't be read keeps the stored
    thumbnails instead of deleting them as unindexed.
  - If only the panel layout in `ui.json` is damaged, the app restores the other UI settings
    and uses the default layout. If the whole file is unusable, it uses default UI settings
    and tries to preserve the original bytes in `ui.json.corrupt-<time>` once the app is running
    and pending catalog repairs have reached storage. The app warns in either case.
    If a session stops before autosave, the next session reuses the newest recovery copy only
    when its contents match `ui.json` byte for byte.
    The recovery copy stays in browser storage. **Back Up Library…** leaves it out of the ZIP,
    so clearing browser storage can erase the only copy.
    UI autosave leaves the original alone for the session unless a recovery copy was verified or saved.
    A missing or empty `ui.json` starts with default settings and no warning.
    If the library fails to open (for example, because the catalog uses a newer format),
    the app can still load readable UI settings but makes no recovery copy and saves no changes.
    In an open library, catalog and view saves can continue even when UI autosave is disabled.
  - A picked or dropped photo whose bytes can't be stored is not added (it would be gone after
    a reload); a notice says why.
  - One tab at a time: the page holds a Web Lock (`navigator.locks`, `lightcraft-library`); a
    second tab or window shows "LightCraft is already open in another tab" instead of loading
    its own copy (two copies would overwrite each other's saves). Browsers without Web Locks, or
    that refuse the lock request, aren't protected: the app starts without the guard.
  - If the stored library can't be opened, a notice says the session is temporary and nothing
    is saved; the stored library is left as it was.
  - A panic (wasm is built with `panic = "abort"`) replaces the page with a message saying the
    stored library is kept and to reload, instead of a frozen canvas.
- **Importing photos with no filesystem.** *File ▸ Import Photos…* (<kbd>⇧⌘I</kbd>) opens the
  browser's file picker. You can also drop files anywhere on the page. The bytes are written to
  storage, then imported and decoded by the same engine code as the desktop app
  (`lightcraft_engine::files::{probe_bytes, load_bytes}`): JPEG/PNG/TIFF/WebP and the supported
  raw formats. "Copy into library" is the same as "Add" here.
- **Rendering in Web Workers.** Renders don't run on the main thread: up to four dedicated
  workers (`hardwareConcurrency − 1`, `?workers=N` to override, `?workers=0` for the old inline
  path) each run a second instance of the same wasm module. `index.html` compiles the module once
  and posts the compiled `WebAssembly.Module` to `worker.js`. A job crosses as JSON (the photo's
  source, develop settings, request); the worker reads the original or the cached thumbnail from
  storage itself, keeps decoded sources and the loupe's stage cache, renders, and transfers the
  RGBA bytes back. Jobs for a photo go back to the worker that decoded it. This needs no wasm
  threads or `SharedArrayBuffer`. If no worker starts, rendering falls back to the main thread.
- **Every develop control** (sliders, curves, mixer, grading, masking, crop…) works as it does
  on the desktop, since it's the same crate.
- **Export downloads the file.** *Export…* (<kbd>⇧⌘E</kbd>) runs the same `app.export` path as
  the desktop app (`lightcraft_engine::export`: JPEG/PNG/TIFF/WebP, sizing, naming). The host's
  `write` service hands each file to the browser as a download instead of writing it to disk.
- **Automation.** `await lightcraft.command("library.info", "{}")` runs any engine or UI command
  by id on the next frame and resolves to the JSON result (`web.stats` reports storage, workers
  and the render queue). The params are a JSON object; empty text and JSON `null` mean `{}`
  (no params: a command that takes photo ids then acts on the selection). Any other text that
  isn't an object rejects the promise and runs nothing, as the control channel and MCP do, so a
  typo can't run a command on the selection. This is how the headless-Chrome checks drive the page.
- **Embedding (`?host=parent`).** A same-origin page framing LightCraft in an `<iframe>` speaks
  to it over `postMessage`, the protocol PdfCraft, GridCraft and DeckCraft share
  (`apps/lightcraft-web/src/host.rs`, issue #2270). LightCraft posts `lightcraft:ready`
  `{version}` once it listens. LightCraft sends `lightcraft:failed` `{error}` if startup fails or it
  refuses a `lightcraft:open`. The page sends `lightcraft:open` `{name, bytes}` to add a photo (as
  one dropped on the window; `name` gives the format) and `lightcraft:cmd` `{id, params}` to run a
  command, answered by `lightcraft:response`
  `{ok, value}` (no request id, as in the sibling bridges: responses come back in the order the
  commands were sent, one per `cmd` that had an id). Everything that would be downloaded (exports and the library backup; the
  preset, keyword and curve file dialogs have no web implementation yet) reaches the page as
  `lightcraft:save` `{name, bytes}` (a transferred `ArrayBuffer`) instead. An Original export's videos arrive the same
  way after its other files, one at a time, and the export command answers once they have (or with why one could not
  be read). `lightcraft:dirty`
  `{dirty}` says, whenever it changes, whether closing now would lose something (a write to
  browser storage still queued or running, or changes storage refused), so the page can ask
  before closing a window with edits. Only the parent window on the page's own origin is heard or
  answered. A page with an opaque origin (`"null"`: a sandboxed iframe, a `data:` page), or a
  parent on another origin, gets no bridge, and exports keep downloading. The library still lives
  in the iframe's browser storage.
- **Embedding in the page's own document (`data-host="page"`).** A page that loads LightCraft into its own
  document, with no iframe, puts `data-host="page"` on the app's canvas. The same messages then travel as
  non-bubbling `CustomEvent`s on the canvas: LightCraft dispatches `lightcraft:ready`, `lightcraft:failed`,
  `lightcraft:dirty`, `lightcraft:save` and `lightcraft:response` with the message's fields as `detail`, and the page
  dispatches `lightcraft:open` and `lightcraft:cmd` on the canvas (`detail` is the fields; the event name is the
  type). Add the listeners before the module starts, because `lightcraft:ready` is sent as soon as the app listens.
  Only the exact value `page` turns it on. When the page asks for both, `?host=parent` wins. In this mode the page
  and LightCraft share one document, so any script on the page can drive the app and receive what it saves: use it
  only on a page you control. A photo handed in is held to the same size limit as in the iframe mode and refused
  before its bytes are copied.
- **Handling a refused photo in either bridge.** After `lightcraft:ready`, LightCraft can also
  send `lightcraft:failed` `{error}` when it refuses a `lightcraft:open`. This happens when the
  file exceeds the library backup size cap, browser storage fails to save it, or adding it would
  exceed the originals budget in a memory-only session. The `error` names the file. Show the
  error and keep the editor open. Earlier photos remain available. The error carries
  no request ID, so concurrent opens can be hard to tell apart.
- **The page title names the open photo**: `<file name> — LightCraft`, with ` •` after the name while
  changes are not yet written to browser storage (`LightcraftApp::page_title`). eframe's web runner
  ignores the window title the desktop app sets, and a host that embeds the page reads this title to
  tell which photo a drop opened and whether it is saved (issue #2397).

## Not yet

- **Exports and auto-adjustments run on the main thread** (they need the original's pixels
  there). Right after a reload, the first such command on a photo whose original isn't in memory
  yet fails with "still loading" and works a moment later.
- **Durability is "a frame later", not fsync-before-return:** a crash or tab kill in the few
  milliseconds between a command and its flush loses that command.
- **Data-safety gaps still open** (issue #107): a panic in a decoder still ends the page (and a
  photo that panics while its thumbnail renders can do so again after a reload; there is no
  `?safe` start that skips rendering yet); removing photos doesn't delete their stored originals
  (`originals/<hash>`; they are kept, and included in backups); restored-over libraries stay in
  storage until the site's data is cleared; backups larger than 4 GB need zip64, which isn't
  written yet.
- **Preset files** (import/export `.json`) aren't wired to browser pickers yet.
- **Control channel / MCP.** These are desktop-only, because they need a TCP socket.
- **AVIF export** is untested in the browser; it's the one encoder that may not be wasm-safe.
- **JPEG XL export** is native only: the shared `craft-jxl` encoder is not available on wasm32; the
  web build reports "not available in this build". JPEG XL import works.

## Measuring

Open `http://127.0.0.1:8080/?bench` to run a scripted measurement. It always runs on the generated demo photos in an unsaved library
(`?bench` implies `?store=memory`), so it never edits the library kept in browser storage:

1. Wait for the grid thumbnails.
2. Open the first photo in Detail.
3. Drag Exposure through 8 steps, exactly as a slider drag does (begin interaction → `develop.set`
   ×8 → end).

The page then logs one console line:

```
lightcraft-bench {"first_frame_ms":…,"thumbs_done_ms":…,"slider_draft_ms":[…],"slider_draft_median_ms":…,"slider_job_ms":[…],"release_full_ms":…}
```

- `slider_draft_ms`: time from the `develop.set` command until the new loupe texture is ready.
- `slider_job_ms`: the pipeline's share of that time.
- `release_full_ms`: the full-quality render after the drag ends.
