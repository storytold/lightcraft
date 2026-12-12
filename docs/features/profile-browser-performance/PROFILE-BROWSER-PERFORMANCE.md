# PROFILE-BROWSER-PERFORMANCE

Make the Profile Browser usable with film packs of hundreds of imported `.cube` LUTs.

- Rules: see `AGENTS.md` (Craft standards). Live checks: `TESTING.md`.
- Upstream report this work addresses: `lightcraft-large-lut-profile-performance.md` (root cause corrected in that investigation: cost was per-frame UI work while the panel was open, not per-frame LUT apply).

## Locked decisions

| Decision | Choice |
|---|---|
| Virtualization | Same pattern as the presets browser (`widgets::visible_rows`): only in-view cells are laid out and get `variant_job` |
| Variant budget | `Renderer::want_variants(visible_count)` so the LRU does not thrash past `VARIANT_TEXTURES` |
| Thumbnail long edge | `THUMB_EDGE = 128` (was 256), matching presets |
| Threading | No new pool: `JobPool` already renders off the UI thread; virtualization removes the 220 job-builds per frame |
| Scope | Not in this change: list mode, collapsed-by-default groups, LUT downsample-on-import |

## What shipped

| Path | Behavior |
|---|---|
| `crates/ui-egui/src/panels/profiles.rs` | Virtualized 2-column grid; `want_variants`; `THUMB_EDGE = 128`; no variant job on sizing/measure passes |
| `crates/ui-egui/src/headless/tests.rs` | Large-pack virtualization test |
| `TESTING.md` | Live-verify boxes for this feature |

## Related

- Presets browser virtualization (pattern this follows): `crates/ui-egui/src/panels/presets.rs`
- Variant texture budget: `crates/ui-egui/src/render.rs` (`want_variants`, `VARIANT_TEXTURES`)
- Import/storage of `.cube` LUTs: `crates/engine/src/cmd/lut_profiles.rs` (unchanged; already fixed for re-import dedupe and library move)
