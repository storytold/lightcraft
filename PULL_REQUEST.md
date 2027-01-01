# PR: LR-VID-PLAY: MP4/MOV video import and cataloguing with duration and container badges

Fixes #

Part of M14 (Video support).

## Problem

Lightroom catalogs regularly contain mixed libraries of photographs and video clips captured by cameras or smartphones. Previously in LightCraft:
- `.mp4`, `.mov`, and `.m4v` files were ignored by folder discovery and the import review (`MediaKind::Video` existed in the catalog schema but was unused).
- There was no video container sniffer or metadata parser to extract duration or dimensions.
- If a video entry was manually placed in the catalog, the engine would attempt to spawn image decode/render jobs, failing and tagging the file as damaged or broken.

## Change

Implements pure-Rust video container probing, import, and clean UI presentation:

1. **Pure-Rust ISO-BMFF / QuickTime metadata parser (`crates/meta/src/video.rs`)**:
   - Parses `ftyp`, `moov`, `mvhd`, `tkhd`, `mdhd`, `mvex`, `mehd` boxes safely without external libraries.
   - Extracts duration in seconds (supporting both 32-bit and 64-bit integer timescales, plus fragmented movie headers), display dimensions (handling 90°/180°/270° matrix transformations), creation datetime, and camera metadata.
   - Reads metadata from every place the format allows (`moov`, `trak`, `mdia`, `udta`, `meta`, `XMP_`/XMP `uuid`), prefers a named capture time over the `mvhd` mux time, and understands `©xyz`, mdta location keys and `loci`.
   - Strictly bounded and hardened: hostile or truncated inputs return graceful fallbacks and never panic.

2. **Engine ingestion & job management (`crates/engine`)**:
   - `import.rs`: adds `.mp4`, `.mov`, `.m4v` to import discovery; populates `ProbeInfo` and `ImportCandidate` with video duration and dimensions.
   - Full support for Add in place, Copy, and Move import modes (including date-based subfolder routing `Originals/YYYY/YYYY-MM-DD/` from creation time).
   - Duplicate detection by path and probe hash works identically for video clips.
   - Smart Collections / filtering properly evaluate `kind: video` and `duration` criteria.
   - `media.rs`: suppresses pipeline render, thumbnail, and quick-view jobs for `MediaKind::Video`. Unplayable clips do not consume render worker resources or log false render errors.

3. **UI & Badges (`crates/ui-egui`)**:
   - **Grid & Filmstrip**: Video cells show container format pills (`MP4`, `MOV`), a duration badge (`MM:SS` or `H:MM:SS`), and a clean dark tile with video icon instead of a broken image mark.
   - **Loupe View**: Displays a clean `videoCard` explaining that playback and trim will follow in future updates.
   - **Info Panel**: Displays formatted video duration alongside dimensions and file metadata.

4. **Parity & Documentation**:
   - Updated `docs/parity-checklist.md`: row `LR-VID-PLAY` promoted from ⬜ to 🟡.
   - Updated `docs/gaps.md` (gap 18 updated), `docs/target-app-parity.md`, `ROADMAP.md`, and `docs/file-format-parity.md`.

**Not in this PR:**
- Video playback / decoding (`LR-VID-PLAY` remains 🟡).
- Video trim / subclip creation (`LR-VID-TRIM`).
- Video frame export / adjustments / presets.

## How it was checked

- [x] Rebased cleanly on latest `origin/main` (`2987aeef`), 15 commits, no conflicts left.
- [x] Security review follow-up: Remove Location now reads the same QuickTime boxes as the catalog, treats cleared `©xyz`/`loci`/mdta atoms as no location, and refuses an XMP property inventory that the flattened-key budget cut short — in video Originals (buffered and streaming) and image Originals — instead of reading the omission as absence.
- [x] `cargo fmt --all -- --check` passes cleanly.
- [x] `cargo clippy --workspace --all-targets -- -D warnings` passes without warnings.
- [x] `cargo xtask layers` passes (33 crates, no layering violations).
- [x] `cargo xtask assets` passes (all 42 assets attributed).
- [x] `cargo xtask parity` passes (1538 references verified, summary refreshed).
- [x] Unit and integration test suites:
  - `cargo test -p lightcraft-meta`: 170 unit tests + 4 integration tests pass (including `video::tests::*` and the key-budget tests).
  - `cargo test -p lightcraft-engine --lib tests::export`: 62 tests pass (including the buffered/streaming Original video gate, the cleared-atom case and the truncated-inventory case).
  - `cargo test -p lightcraft-engine --lib tests_import`: 81 tests pass (including `video_files_import_with_duration_and_kind`, `video_duplicate_detection_by_path_and_content`, `video_files_support_copy_and_date_organization`, `video_smart_collections_and_rule_matching`, `a_catalogued_video_asks_the_renderer_for_nothing`).
  - `cargo test -p lightcraft-ui-egui --lib tests_video`: 6 tests pass (covering grid badges, loupe video card, format duration formatting, `video_card_never_panics_on_small_pane`, and Videos filter).
- [x] Ran the app and tested manual import of real MOV/MP4 clips: dark tile, duration badge, loupe card, and Info panel verified.

## Merging

- **Overlap:** None found.
- **Existing edits and libraries:** Unchanged. Existing photos and catalogs are unaffected.
- **Shared numbers taken:** None.
- **Where it came from:** Clean-room implementation following the ISO/IEC 14496-12 (ISO base media file format) and Apple QuickTime File Format public specifications.
- **New dependencies, `unsafe`, build scripts, network access:** None. Pure Rust standard library parsing with `#![forbid(unsafe_code)]`.

## Checklist

- [x] No new panic path in non-test code: `#![forbid(unsafe_code)]`, no `unwrap`/`expect`/`panic!`, bounded indexing and saturating arithmetic.
- [x] New text on screen goes through `tr()` and has its key in `crates/ui-egui/locales/*.json`.
- [x] The feature's row in `docs/parity-checklist.md` (`LR-VID-PLAY` 🟡) and `docs/gaps.md` (gap 18) are updated.
- [x] Every new asset/icon is accounted for; no font or media files added.
- [x] Ready to merge.
