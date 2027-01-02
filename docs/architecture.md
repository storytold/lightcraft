# Architecture

> **Last reviewed:** 2026-10-10 · **Target:** Adobe Lightroom Classic 15.5 / Lightroom 9.6 · **Changes:** [revision history](#revision-history)

How LightCraft is built today. The longer design document (`plan/architecture.md`) is local-only
(`plan/` is gitignored); this page is the committed, current summary. Sizes are Rust lines counted
on 2026-10-10 (≈ 202,000 tracked lines in 505 files: 24 library crates, 3 apps and `xtask`).

## Layers

`cargo xtask layers` (part of `cargo xtask ci`, `xtask/src/layers.rs`) enforces that nothing below
L5 depends on egui, eframe, winit or rfd, and that each crate only uses lower layers.

| Layer | Crates (lines) | Role |
|---|---|---|
| L0 | `geom` (1.4k), `color` (0.9k), `raster` (0.8k), `tiff` (2.0k), `fetch` (1.4k), `sysmem` (0.1k), `wincolor` (0.3k), `cameras` (1.6k), `recycle` (0.4k) | Matrices and warps, colour spaces and transfer functions, float image buffers, TIFF/IFD read and write, pinned HTTPS model downloads, and the four crates with `unsafe` FFI: `sysmem` (`malloc_zone_pressure_relief` on macOS; `GlobalMemoryStatusEx`, `QueryInformationJobObject` and the thread's error mode on Windows), `wincolor` (the Win32 calls that read the window's monitor profile and identify an open file), `cameras` (the system calls that read PTP/MTP cameras: Windows Portable Devices, macOS ImageCaptureCore) and `recycle` (moves files to the Windows Recycle Bin). `sysmem` also reads the memory the process may use (cgroup and Windows job limits) |
| L1 | `raw` (22.3k), `codecs` (7.3k), `meta` (4.3k), `develop` (2.5k), `denoise-core` (2.2k), `denoise` (2.7k), `faces` (5.3k), `scenes` (1.0k), `heif` (2.1k, optional) | Raw decoders and demosaic, DNG colour model; standard codecs and encoders; EXIF/XMP/IPTC; the non-destructive edit model and control specs; AI denoise; face detection and recognition; procedural demo photos; HEIC |
| L2 | `pipeline` (9.8k) | The develop pipeline: scene-referred float, resolution independent; the CPU reference (oracle) for everything else |
| L3 | `catalog` (11.0k), `gpu` (5.1k), `preview` (1.3k), `merge` (3.8k), `segment` (2.3k) | Library model and persistence; wgpu compute twin of the pipeline; thumbnail/preview cache and job pool; HDR and panorama merge; SAM 3 segmentation |
| L4 | `engine` (53.2k) | Session, command registry (everything is a command), history, render and export jobs, import, Lightroom catalog and preset import, faces index, view-models |
| L5 | `ui-egui` (46.9k), `mcp` (2.3k) | The Lightroom-style egui interface (swappable); the MCP server |
| L6 | `apps/lightcraft` (2.8k), `apps/lightcraft-cli` (1.5k), `apps/lightcraft-web` (3.4k), `xtask` (3.4k), `testkit` (0.2k, dev-dependency only) | Desktop app (eframe + wgpu, native menus, control server), CLI (render, commands, calibrate, snapshot, MCP), WASM build, tooling; test helpers (skips the CI report lists) |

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

What these runs wait on after the build is bounded (`xtask/src/deadline.rs`, #3060). Stable libtest
has no per-test timeout, so each test binary gets `LIGHTCRAFT_TEST_BINARY_TIMEOUT` minutes (default 90, or
30 under a `ci --shard K/N` that splits the tests; `0` for none): timed from its start when xtask runs it (`test::run_binary`, each binary of the `gpu-software` step, and each binary of a `ci --shard`, built there or prebuilt, whose `--list` run before
it gets the same limit but at most 5 minutes; `shard-map`'s runs have none), and from cargo's `Running` /
`Doc-tests` line for it, and again from its own first `running N tests` line, when `cargo test` runs it (the
full `ci`'s test and HEIF steps; the build before isn't bounded; cargo runs with
`CARGO_TERM_QUIET=false` and `CARGO_TERM_VERBOSE=false`, without `-q` or `-v`, so it prints those lines and
none for the compilers it runs). The output streams through and is
read for libtest's lines, keeping a bounded amount. On timeout the binary and the processes it started
that xtask can find are killed, and no process xtask didn't start. On Linux that is the binary, its process
tree and every process whose `/proc/<pid>/environ` holds the run's exact marker entry
(`LIGHTCRAFT_XTASK_RUN_<pid>_<nonce>_<n>=1`, inherited by all it starts; the nonce is random per xtask
process), which finds those that outlived their parent (one that also cleared its environment isn't
found and may keep running). Each is held by a pidfd and signalled only through it, so a pid reused
meanwhile is never signalled. They are frozen with SIGSTOP, then killed; one whose SIGKILL fails twice
is continued with SIGCONT rather than left stopped, and the report names it. The child stays in
xtask's process group, so Ctrl-C still reaches it. Without pidfds (other Unix, Linux before 5.3 or
with them blocked), or where `/proc` is another PID namespace's and so its pids name other processes, the run is started in a process group led by a guard, a small `/bin/sh` that xtask
talks to over a socket (`xtask/src/deadline/guard.rs`). On timeout, and when xtask itself dies (Ctrl-C
included), the guard kills its own group, so no pid or group id is named that may be another's by
then. A process that moves to another group isn't killed with it, Ctrl-C ends the tests with SIGKILL
there, Ctrl-Z stops xtask but not the tests, and one that reads the terminal is stopped until its time
is up. If the guard can't start or has died, only xtask's
own child is killed (the test binary, or under the full `ci` cargo), or nothing when its pid may no
longer be its own, and the report says so. Windows
uses `taskkill /T`. The run reports `timed out after N min: <binary>`, what
the kill found, the tests still running (libtest's "has been running for over 60 seconds" warnings,
or the test a single-threaded run started) and those that never reported a result (`--list`, itself
bounded in time and size; under `cargo test` only of a binary that is a test cargo built for this run, as a test can print a `Running` line too). Under nextest, xtask sets `NEXTEST_PROFILE=xtask` (unless the caller set
one), and that profile's `slow-timeout` in `.config/nextest.toml` kills a test after 30 minutes
instead, whatever `LIGHTCRAFT_TEST_BINARY_TIMEOUT` says (xtask notes that when it is set); a plain
`cargo nextest run` uses the default profile and keeps nextest's own defaults. The wait for the CI slot gives up after `LIGHTCRAFT_CI_LOCK_WAIT` minutes
(default 240: room for three full runs queued ahead at the 80 minutes GitHub's gate allowed one when it was chosen, #3794; the gate has since been split into shards; `0` for no limit) with an error naming the run that holds it.

`ci` also probes the machine: OS, CPUs, RAM, the GPU adapters of each backend (from the ignored
`gpu_probe` test of `lightcraft-gpu`, run after the workspace tests so it reuses their build, each
test binary it starts bounded by 5 minutes, and skipped once xtask ended a test
binary that ran too long; xtask has no wgpu), the corpus and `CRAFT_FONTS_DIR`. Tests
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
log is not seen. The `gpu-backends` step itself fails only when a run fails; its skips only mark the
backend `skipped` (unlike `gpu-software`, below). This is report schema 2: in schema 1, a hardware `ok` only meant that the tests passed.

When the probe finds only a software adapter, the `gpu-software` step reruns the workspace build's
`lightcraft-gpu` test binaries on it with `LIGHTCRAFT_GPU_ALLOW_SOFTWARE=1`: in a full `ci`, on test
shard 1 (with `--affected`, when `lightcraft-gpu` is affected), and with `--quick` when
`lightcraft-gpu` changed. It fails when a test fails or records a GPU skip outside
`SOFTWARE_ADAPTER_SKIPS` and `SOFTWARE_ADAPTER_SKIP_MODULES` (`xtask/src/ci_report.rs`), and its tests
run with `LIGHTCRAFT_SKIP_LOG_REQUIRED=1`, so a skip that can't be logged fails its test. The report's
`software` entry has the adapter, the result and the unexpected skips, or why there was nothing to run
([gpu-pipeline.md](gpu-pipeline.md)).

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2027-01-02 | minor | Quality gates: the test binaries of the `gpu-software` step have the time limit too |
| 2026-12-29 | minor | Quality gates: without pidfds a timed-out test run is killed with its whole process group, by a guard process that also ends it when xtask dies |
| 2026-12-28 | minor | Quality gates: a `ci --shard`'s run of each test binary's `--list` has a time limit too |
| 2026-12-28 | minor | Quality gates: the `gpu-software` step runs `lightcraft-gpu`'s tests on a software adapter when there is no other |
| 2026-12-26 | minor | Quality gates: a `ci --hardware` run whose tests skipped on the GPU is `skipped`, not `ok` (report schema 2) |
| 2026-11-20 | minor | Quality gates: nextest's 30-minute limit per test is in an `xtask` profile that `ci` and `xtask test` pick, so a plain `cargo nextest run` keeps nextest's defaults |
| 2026-11-20 | minor | Quality gates: the wait for the CI slot (`LIGHTCRAFT_CI_LOCK_WAIT`) defaults to 240 minutes, room for two or three full runs queued on a shared machine |
| 2026-11-03 | minor | Quality gates: a test run's output is forwarded outside the lock its clock is checked under, and not (but for a write under way) after the run ends; only a binary's first `running N tests` line restarts its clock; the slot wait never sleeps past its limit |
| 2026-11-03 | minor | Quality gates: a timed-out test run's processes are signalled through pidfds on Linux (never a reused pid; without pidfds only xtask's own child is killed), and one that can't be killed is continued rather than left stopped |
| 2026-10-26 | minor | Quality gates: each test binary's run (`LIGHTCRAFT_TEST_BINARY_TIMEOUT`) and the wait for the CI slot (`LIGHTCRAFT_CI_LOCK_WAIT`) have a time limit |
| 2026-10-26 | minor | Quality gates: `cargo xtask test` runs the tests with `ci`'s caps and slot, and can keep going past a failing binary |
| 2026-10-23 | minor | Quality gates: one integration-test binary per crate, doctests apart, nextest on request, one WASM check |
| 2026-10-11 | minor | Quality gates: the CI machine probe, visible skips (`testkit`) and `target/ci/report.json` |
| 2026-10-10 | major | Created from the code (crate sizes, layers, data model, rendering, control, gates) |
