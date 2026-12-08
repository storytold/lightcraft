# Photo Merge (HDR, Panorama, HDR Panorama)

> **Changes:** [revision history](#revision-history)

`crates/merge` (layer L3, no UI dependencies) implements the algorithms; `crates/engine/src/merge.rs`
plans, runs and finishes merges in the library; the desktop UI shows a dialog with a live preview.
All algorithms are our own implementations from published papers (cited in the module docs).

## Using it

- **App:** select the photos, then *Photo Merge ▸ HDR…* (`Ctrl+H`), *Panorama…* (`Ctrl+M`) or
  *HDR Panorama…* from the photo context menu (or the `dialog.merge*` commands). The dialog previews
  the merge at ≤ 1024 px and re-runs the preview when an option changes; as in Lightroom, a click on the preview
  zooms in on that point (drag to pan, click again to fit), and it stays there while options change; *Merge* runs the full merge
  in the background (a row in the activity stack shows its progress, with ✕ to stop it). The result is written next to the first photo as
  `<name>-HDR.dng`, `-Pano.dng` or `-HDR-Pano.dng`, imported and selected. *Photo Merge ▸ HDR for Each Bracket Set*
  merges many brackets in one go with the last HDR options: one HDR per stack among the selected photos, then per
  bracket (photos taken less than a second apart, after the shutter time, at exposures at least ½ EV apart; a burst at
  one exposure is skipped), one after the other in the activity stack.
- **Commands** (CLI, MCP, control channel):
  - `merge.hdr {ids?, align=true, deghost=none|low|medium|high, autoSettings=true, stack=false, preview=false, showOverlay=false, previewPath?}`
  - `merge.panorama {ids?, projection=auto|spherical|cylindrical|perspective, boundaryWarp=0..100, autoCrop=false, fillEdges=false, autoSettings=true, maxMegapixels (default: the photos' own resolution), preview, previewPath?}`
  - `merge.hdrPanorama {ids?, bracket=0 (from EXIF), …both sets of options}`
  - `merge.hdrBatch {ids?, align, deghost, autoSettings, stack}` → `{merged: [{id, path, …}], failed: [{photos, error}]}`
- **CLI:** `lightcraft-cli merge hdr|panorama|hdr-panorama|hdr-batch [options] FILES…` (`hdr-batch` finds the brackets
  among the files, e.g. a whole folder);
  `lightcraft-cli synth-merge hdr|panorama -o DIR` writes synthetic inputs (procedural scene).

## Panorama inclusion diagnostics

Panorama and HDR panorama results include `used` (source photo IDs, in source order),
`omitted` (`{id, path, reason: "notRegistered"}`), and `pairs`. Each pair has `a` and `b`
(source photo ID arrays), `matches`, `inliers` (null if no fit was returned), and `status`:
`insufficientMatches`, `noModel`, `rejected`, `accepted`, or `notShortlisted` (with more
than seven photos, a pair is only verified in full when it is among either photo's six best
candidates or consecutive in input order; `matches` then counts a quick coarse comparison).
HDR panorama expands each stitched bracket to all of its source photos. The result keeps the
first 1,024 pairs in input order. `pairsTruncated` is true when there are more pairs. The
`used` and `omitted` lists cover every source photo. A preview and a full merge can use
different photos because they run at different resolutions.

The preview lists omitted filenames and the included count. The completion message uses
the final merge's count. When the final merge omits photos, a Photo Merge Result dialog lists
the final result's omitted filenames, because they can differ from the preview's: the preview
registers copies at most 1,024 pixels on the long side, and the final merge registers the
full-size photos again. Pair measurements also appear at debug log level, including when
registration fails entirely. An accepted pair can belong to a component that is not used.
`notRegistered` means the photo has no camera in the final registered set. It does not
establish missing overlap, moving water, or parallax as the cause.

Issue [#1765](https://github.com/storytold/lightcraft/issues/1765) and @aterveus's
[logging prototype](https://github.com/aterveus/lightcraft/commit/49054c2b94) prompted these
diagnostics. Their [lower-slope experiment](https://github.com/aterveus/lightcraft/commit/e7ed794c72)
identified a useful test regime. The verification threshold remains `inliers > 8 + 0.3 * matches`:
original procedural correspondence tests recover known homographies with 30 to 36 inliers
among 100 to 140 matches, then reproduce their rejection. A slope of 0.15 also accepts the
tests' coherent wrong panel match and translated-camera parallax. Spatial spread and a
small reprojection error alone do not distinguish all of these cases.

The [waterfall registration report](https://github.com/storytold/lightcraft/issues/1765#issuecomment-7026674014)
found two groups in the original raws. No pair between the groups reached the minimum
inlier count for a model, so changing the verification slope would leave those groups
apart. A separate three-frame moving-texture experiment fails registration, while its
clean control registers all three frames.

## What it does

**HDR** (`hdr.rs`): frames ordered by EXIF exposure (or median luminance); the middle one is the
reference. Auto Align: features on exposure-normalised luminance, RANSAC translation / similarity /
homography (the simplest model that explains ≥ 97 % of the matches). Frames are resampled with Lanczos-3, held to
the range of their 4 × 4 neighbours so edges don't ring (`lightcraft_raster::sample`); bilinear lost a third of the
finest detail. Exposure ratios are measured
(median log ratio of well-exposed pixels between brightness neighbours), EXIF is the fallback.
Radiance is a weighted mean in linear light, weight `k · (1 − smoothstep(0.8·clip, 0.96·clip, max
channel within 1 px))`: a pixel next to clipped photosites was demosaiced from them and reads low in the clipped
channel, so it goes with them (on real ARW brackets the brightest frame's green was 3–5 % low there, and bright
windows took a magenta tinge). The frames are taken in brightness order (ties by content), so the result doesn't
depend on the order they come in. Where the reference is at or near its clip the scene is at least that bright, so a frame that reads far
darker there (an object moved: a star, the moon, a passing light) is left out and the clipped highlight stays (always
on: a moving star otherwise left a black hole). Deghost: a per-pixel consistency test on ≤ 2048 px versions against the
reference radiance (with a noise floor; the reference predicts down to 0.1 % of its clip, so a brighter frame's ghost in
a night sky is caught), dilated and feathered masks; the union is the deghost overlay. Output: 16-bit float DNG.
Lens corrections: frames are merged uncorrected, and the DNG's `OpcodeList3` carries the reference frame's
(`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`: a DNG's own, or a camera's correction a raw reader
converts, e.g. Sony, Panasonic), re-expressed for its default crop (`Opcode::cropped`). So Optics ▸ Enable Lens
Corrections works on the result as on the sources; a vertical bracket keeps its pixels unturned and its
corrections.

**Panorama** (`pano/`): MOPS-style features, pairwise RANSAC homographies with Brown & Lowe's
verification, focal from homographies (or EXIF 35 mm), rotations chained along a maximum spanning
tree, Levenberg–Marquardt bundle adjustment of rotations + focal lengths, straightening.
Projections: spherical, cylindrical, perspective; *Auto* picks perspective for compact fields of
view < 110°, cylindrical when the vertical field is < 90°, else spherical. Exposure: EXIF, then
gain compensation from the overlaps. Seams: each pixel goes to the image with the highest
centre-weighted feather weight; multi-band blending (Laplacian pyramids) in log space. Boundary
Warp: a separable stretch of the smoothed valid-area edges to the canvas edges. Auto Crop: the
largest rectangle of image data (set as the develop crop, so it stays adjustable). Fill Edges:
push–pull diffusion. Output: 16-bit integer DNG (16-bit float for HDR panoramas).

**DNG output** (`output.rs`): LinearRaw, 3 samples; Deflate tiles for float samples, lossless JPEG
tiles for 16-bit integer; values scaled below 1.0 with the scale in `BaselineExposure`; raw sources
keep their DNG colour tags (camera RGB), other sources get `ColorMatrix1`/`ForwardMatrix1` of their
RGB space.

## Measured (synthetic tests, `cargo test -p lightcraft-merge`)

- HDR, 3 brackets ±2 EV with 14-bit noise and handheld shifts: alignment error < 0.3 px, exposure
  error < 0.02 EV, radiance median log error < 0.03 (noise-limited, bias < 0.01), recovered
  highlights < 0.05; moving object: ghost error 0.2–2.0 without deghosting, < 0.06 with High; a star that moves
  across a night sky keeps its clipped core and, with High, leaves no ghost of the brightest frame.
- Real brackets (Sony A7R VI, 67 MP, 2026-10-14): frames agree with the merged radiance within ~1 % from 3 to 90 % of
  their clip in all three channels; measured exposure steps match EXIF within 0.03 EV.
- Panorama, 5 views over 182° with a 1.3× exposure drift: relative rotations < 0.1°, focal < 1 %,
  BA RMS ≈ 0.35 px; median log error vs ground truth < 0.02; no seam steps.

## Limits (known gaps)

- Pair verification can reject genuine overlaps in moving scenes (#1765). Omitted photos are
  reported, but a safer acceptance policy still needs validation on real inputs.

- No lens-distortion model in the panorama bundle adjustment (rectilinear lenses assumed); no
  360° wrap-around; flat (translating-camera) scans are fitted with the rotation model. Panoramas and HDR
  panoramas carry no lens corrections, nor does an HDR whose frames don't share an orientation (they are turned
  before merging).
- No camera response calibration for JPEG brackets (sRGB decoding is taken as linear light).
- AI Denoise doesn't run on merged DNGs (they are linear RGB; the denoiser takes Bayer raws), unlike Lightroom's.
- Boundary Warp is a separable stretch, not a content-preserving mesh warp; Fill Edges is diffusion,
  not patch synthesis.
- *Create Stack*: the result goes on top of a collapsed stack of its sources (`Catalog::stack_with_ops`); its
  caption also lists them.
- Panorama output is limited to `maxMegapixels` (default 40) — blending memory is ~25 bytes/pixel.
- HDR memory: frames still use 32-bit float RGB (12 bytes per pixel). Each decoded frame is validated and its
  excess crop capacity is released before reading the next. Warps write straight into retained f32 storage;
  saturation uses three rows per frame per active merge worker, and inputs/validity maps are freed before the
  full-size ghost overlay. The original Lanczos kernel and arithmetic order are unchanged; a frozen f32 oracle
  checks bit-identical radiance, overlay, DNG output and developer results. Generated brackets, four workers and
  High deghosting: three 67.28 MP frames peak at 3.398 GB live heap (was 5.011 GB); seven 24 MP frames peak at
  2.672 GB (was 3.483 GB). These counts exclude raw decoding, DNG writing and app caches. They are not directly
  comparable to the older real-raw RSS measurements. Half-float storage is deferred because original threshold
  decisions must survive packing and alignment; naive packing changes a generated highlight by over 15%.
  Lazy input requests check cancellation before decoding, and a decode error stops subsequent requests. A failed
  read or decode returns the same text as before: the reader's message, or `<path>: <decode error>`.
  Checked row/tile views and parallel finite scans keep the safety checks while removing a measured CPU regression.
  Release medians on generated 24-MP brackets are 1.072 s for three frames and 1.982 s for five, with unchanged
  paired peak heap; these are merge-core timings, not real-raw or end-to-end timings.
  Measurements, allocation budgets, precision gates and limits: [HDR memory](hdr-memory.md).
- The browser build has no file access for merges yet.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-11-30 | patch | LR-MERGE-HDR: HDR read and decode errors keep the engine's earlier text, with no "could not read a photo" prefix |
| 2026-11-07 | patch | LR-MERGE-HDR: safe row/tile access and parallel finite checks; release timing and heap A/B evidence, byte-identical output |
| 2026-11-05 | patch | LR-MERGE-HDR: cancellation before each lazy input request, unchanged decode errors and engine progress mapping; regressions for two frames and mixed orientations |
| 2026-11-05 | minor | LR-MERGE-HDR: exact row saturation, sequential validated storage and input release before overlay; generated 24 MP and 67.28 MP memory measurements; half-float frames deferred, no parity gap closes |
