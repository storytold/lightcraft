# Architecture

> **Last reviewed:** 2026-10-10 · **Target:** Adobe Lightroom Classic 15.5 / Lightroom 9.6 · **Changes:** [revision history](#revision-history)

How LightCraft is built today. The longer design document (`plan/architecture.md`) is local-only
(`plan/` is gitignored); this page is the committed, current summary. Sizes are Rust lines counted
on 2026-12-31, tests included (≈ 812,000 tracked lines in 1,508 files: 30 library crates, `testkit`, 3 apps and
`xtask`).

## Layers

`cargo xtask layers` (part of `cargo xtask ci`, `xtask/src/layers.rs`) enforces that nothing below
L5 depends on egui, eframe, winit or rfd, and that each crate only uses lower layers.

| Layer | Crates (lines) | Role |
|---|---|---|
| L0 | `geom` (2.7k), `color` (1.0k), `raster` (3.4k), `fetch` (3.2k), `immich` (1.6k), `sysmem` (1.3k), `wincolor` (0.5k), `cameras` (1.8k) | Matrices and warps, colour spaces and transfer functions, float image buffers, pinned HTTPS model downloads, the client for a self-hosted Immich photo server, and the three crates with `unsafe` FFI: `sysmem` (`malloc_zone_pressure_relief` on macOS; `GlobalMemoryStatusEx`, `QueryInformationJobObject` and the thread's error mode on Windows), `wincolor` (the Win32 calls that read the window's monitor profile and identify an open file) and `cameras` (the system calls that read PTP/MTP cameras: Windows Portable Devices, macOS ImageCaptureCore). `sysmem` also reads the memory the process may use (cgroup and Windows job limits) |
| L1 | `raw` (15.6k), `codecs` (11.0k), `meta` (3.5k), `develop` (6.5k), `denoise-core` (4.7k), `denoise` (4.9k), `film` (5.7k), `inpaint` (<0.1k), `faces` (6.5k), `geocode` (0.7k), `slideshow` (1.2k), `scenes` (1.3k) | Raw decoders and demosaic, DNG colour model; standard codecs and encoders; EXIF/XMP/IPTC; the non-destructive edit model and control specs; AI denoise; film-negative conversion; content-aware fill for the Remove tool; face detection and recognition; offline place names from GPS positions; slideshow slide layout and drawing; procedural demo photos |
| L2 | `pipeline` (43.0k), `lensdb` (2.1k) | The develop pipeline: scene-referred float, resolution independent; the CPU reference (oracle) for everything else; lens correction profiles from lensfun-format files |
| L3 | `catalog` (38.9k), `gpu` (22.4k), `preview` (3.2k), `merge` (6.8k), `segment` (4.6k) | Library model and persistence; wgpu compute twin of the pipeline; thumbnail/preview cache and job pool; HDR and panorama merge; SAM 3 segmentation |
| L4 | `engine` (270.0k) | Session, command registry (everything is a command), history, render and export jobs, import, Lightroom catalog and preset import, faces index, view-models |
| L5 | `ui-egui` (303.2k), `mcp` (6.9k) | The Lightroom-style egui interface (swappable); the MCP server |
| L6 | `apps/lightcraft` (12.0k), `apps/lightcraft-cli` (3.8k), `apps/lightcraft-web` (8.1k), `xtask` (9.6k), `testkit` (0.2k, dev-dependency only) | Desktop app (eframe + wgpu, native menus, control server), CLI (render, commands, calibrate, snapshot, MCP), WASM build, tooling; test helpers (skips the CI report lists) |

TIFF/IFD read and write and the HEIC decoder (the optional `heif` feature of `codecs`) are the shared `craft-tiff`
and `craft-heif` crates of craft-libs.

## Data model

- **Photo** records in `catalog` hold the original's path, content hash, metadata, ratings, flags,
  labels, keywords, faces and the current `develop::Settings`. Albums, smart albums (rule trees),
  stacks, virtual copies, versions and folder records live alongside.
- **Persistence** (`crates/catalog/src/journal.rs`): an append-only journal of human-readable
  operations plus periodic snapshots, compacted in the background; torn appends and crashes are
  tested (`tests_torn_append.rs`, `tests_journal.rs`). A lock file guards against two writers.
- **Edits** are a `develop::Settings` value (every slider is a control spec with id, range and
  default), normalized to image coordinates so previews and exports match. Process versions
  (`docs/process-versions.md`) keep old edits rendering the same after a retune.
- **Sidecars**: XMP read and write with Adobe `crs:` interop (`docs/xmp-interop.md`); Lightroom
  Classic `.lrcat` import through a pure-Rust SQLite reader (`docs/lightroom-catalog-import.md`).

## Rendering

1. **Decode** (`raw`, `codecs`): raw files to linear camera RGB (black/white levels, opcodes,
   demosaic of the mosaic white balanced as shot and divided back after, highlight handling) and a
   camera-to-XYZ colour model; standard images to linear light through their ICC profile.
2. **Develop** (`pipeline`): white balance, profile, exposure and tone (local Laplacian
   highlights/shadows), curves, HSL / colour mixer, point colour, colour grading, texture, clarity,
   dehaze, detail (sharpening, NR, AI denoise result), optics (lens profile, CA, defringe,
   vignette), geometry (crop, Upright, transforms), masks with local adjustments, heal/clone, grain,
   effects. Stage caching and a source pyramid make slider drags cheap.
3. **GPU** (`gpu`): the same stages in WGSL on Metal / DX12 / Vulkan, checked against the CPU path
   (within 1/255); GPU errors fall back to the CPU (`docs/gpu-pipeline.md`).
4. **Display and export**: display-profile conversion (`docs/display-profiles.md`); export through
   one encoder for app, CLI, MCP and web (`lightcraft_engine::export`).

## Agent control

Every action is an engine command (id, label, menu path, shortcut, params, enabled, run). The UI,
the CLI, the JSON-lines control channel (`docs/control-protocol.md`) and MCP (`docs/mcp.md`) all
dispatch by id, and headless snapshots render the UI without a window.

## Quality gates

`cargo xtask ci`: fmt, clippy `-D warnings` with the never-crash lints, the HEIF build, tests,
`parity` (every id and path cited in [parity-checklist.md](parity-checklist.md) exists), `layers`,
`assets` (every asset attributed, no Adobe formats) and the WASM build. Other workflows build and
test FreeBSD and Windows ARM64, lint packaging, and build releases.

The tests run under `cargo test --workspace --lib --bins --tests`, or `cargo nextest run` with the
same targets when `LIGHTCRAFT_NEXTEST=1` is set and cargo-nextest is installed; doctests run after
them with `cargo test --workspace --doc`. `cargo test` is the default because the demo library's
generated scenes are cached per process, and nextest's process per test regenerates them.
Examples are left out of the test build (clippy `--all-targets` still
checks them). Each crate links its integration tests into one binary, `tests/it/main.rs` with one
module per file (`cargo test -p <crate> --test it <module>::`); a test that changes state for its
whole process (a global allocator, closing the GPU) keeps a binary of its own in `tests/`. The WASM
build is one `cargo check --target wasm32-unknown-unknown --keep-going` over the wasm-safe crates.

`ci`'s resource caps (build jobs by available RAM, at most 4 test threads, line-table debuginfo) and
its one-run-per-machine slot (`xtask/src/ci_lock.rs`) also cover `cargo xtask test [-p PKG]…
[--keep-going] [--doc] [-- ARGS]` (`xtask/src/test.rs`), the way to run the tests alone: subcommands
opt into the caps with `use_ci_caps`. It builds every workspace test target once, as `ci` does, and
runs each test binary, or the `-p` packages' binaries, itself (`test::run_binary`, which `ci --quick`
uses too); `--keep-going` runs every binary and names each that failed instead of stopping at the
first.

`ci` also probes the machine: OS, CPUs, RAM, the GPU adapters of each backend (from the ignored
`gpu_probe` test of `lightcraft-gpu`, run after the workspace tests so it reuses their build; xtask
has no wgpu), the corpus and `CRAFT_FONTS_DIR`. Tests
that need what is missing call `lightcraft_testkit::skip!(need, reason)`, which appends a JSON line to
the file `LIGHTCRAFT_SKIP_LOG` names. The run ends with the machine and the skips by need and reason,
and writes `target/ci/report.json` (commit, dirty flag, machine, capabilities, each step's result and
time, skips) and `target/ci/summary.md` (Markdown for a PR; `--summary-md` prints it). The report holds
no host name, user name or absolute path, and nothing is uploaded. `--hardware` adds a step that runs
the `lightcraft-gpu` tests once per backend with a hardware adapter (`LIGHTCRAFT_GPU_BACKEND`). A
backend's entry is `ok` only when its run passed and recorded no GPU skip beyond those some adapters
always cause (`HARDWARE_SKIPS` in `xtask/src/ci_report.rs`); a run that passed with other GPU skips is
`skipped`, with their count and reasons: tests that skip on the GPU and pass are no GPU coverage. A
backend run's tests write to a skip log of its own (under `target/ci/runs`, which no other run truncates or
removes); one that can't be created or read, or is gone after the run, also makes it `skipped`; a skip the tests couldn't write to the
log is not seen. The `gpu-backends` step itself fails only when a run fails, as skips don't fail other
steps. This is report schema 2: in schema 1, a hardware `ok` only meant that the tests passed.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-31 | minor | Layers: `film`, `geocode`, `immich`, `inpaint`, `lensdb` and `slideshow` added, `tiff` and `heif` moved to craft-libs, sizes counted again |
| 2026-12-26 | minor | Quality gates: a `ci --hardware` run whose tests skipped on the GPU is `skipped`, not `ok` (report schema 2) |
| 2026-10-26 | minor | Quality gates: `cargo xtask test` runs the tests with `ci`'s caps and slot, and can keep going past a failing binary |
| 2026-10-23 | minor | Quality gates: one integration-test binary per crate, doctests apart, nextest on request, one WASM check |
| 2026-10-11 | minor | Quality gates: the CI machine probe, visible skips (`testkit`) and `target/ci/report.json` |
| 2026-10-10 | major | Created from the code (crate sizes, layers, data model, rendering, control, gates) |
