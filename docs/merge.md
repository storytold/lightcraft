# Photo Merge (HDR, Panorama, HDR Panorama)

`crates/merge` (layer L3, no UI dependencies) implements the algorithms; `crates/engine/src/merge.rs`
plans, runs and finishes merges in the library; the desktop UI shows a dialog with a live preview.
All algorithms are our own implementations from published papers (cited in the module docs).

## Using it

- **App:** select the photos, then *Photo Merge ▸ HDR…* (`Ctrl+H`), *Panorama…* (`Ctrl+M`) or
  *HDR Panorama…* from the photo context menu (or the `dialog.merge*` commands). The dialog previews
  the merge at ≤ 1024 px and re-runs the preview when an option changes (the outdated preview stops at its next photo, and the new one starts once it has, so a slider drag runs one preview at a time); as in Lightroom, a click on the preview
  zooms in on that point (drag to pan, click again to fit), and it stays there while options change. For a panorama
  the preview also works out the size the full merge will be made at: when it won't fit the merge's memory at its full
  size, the dialog says so under the preview ("Not enough memory for the full size, 120 MP: the panorama will be made
  at about 31 MP"), and *Merge* works only once *Merge at the smaller size* is ticked; a panorama that can't be made
  at all says why, and *Merge* stays off. *Merge* waits for a panorama's preview, which works out that size. When it
  can't be worked out (the preview failed, a photo's size is unknown, or the computer's memory can't be read:
  Windows, for now) nothing is said, and the merge runs as it did before: smaller to fit memory if need be, or
  refused at its 40 MP floor, the toast afterwards saying so. *Merge* runs the full merge
  in the background (a row in the activity stack shows its progress, with ✕ to stop it). The result is written next to the first photo as
  `<name>-HDR.dng`, `-Pano.dng` or `-HDR-Pano.dng`, imported and selected. *Photo Merge ▸ HDR for Each Bracket Set*
  merges many brackets in one go with the last HDR options: one HDR per stack among the selected photos, then per
  bracket (photos taken less than a second apart, after the shutter time, at exposures at least ½ EV apart; a burst at
  one exposure is skipped), one after the other in the activity stack. Switching libraries during a preview closes the
  merge dialog and cancels that preview.
  Once you start a final merge or batch, you can switch again after it finishes or cancellation completes.
- **Commands** (CLI, MCP, control channel):
  - `merge.hdr {ids?, align=true, deghost=none|low|medium|high, autoSettings=true, stack=false, preview=false, showOverlay=false, previewPath?}`
  - `merge.panorama {ids?, projection=auto|spherical|cylindrical|perspective, boundaryWarp=0..100, autoCrop=false, fillEdges=false, autoSettings=true, maxMegapixels=512 (also the most: a larger one, or 0 or less, is taken as 512; the output keeps the photos' own resolution up to it), fitMemory=false, forecast?, preview, previewPath?}`.
    A preview (`preview: true`) answers with `forecast`, what the full merge makes: `{megapixels, nativeMegapixels,
    fullMegapixels, limit, photoEdge, fitMemory}` (`limit: "memory"` when memory makes it smaller than the photos' resolution; `fitMemory: true`
    when the merge makes that only with `fitMemory`), `{refused}` when not even 1 MP fits, or `null` when it can't be
    told (a photo's size or the computer's memory unknown). `fitMemory: true` agrees to a panorama made under its
    40 MP floor to fit memory, down to 1 MP; without it such a merge is refused. A merge passed its preview's
    `forecast` is refused when memory no longer allows that size.
  - `merge.hdrPanorama {ids?, bracket=0 (from EXIF), …both sets of options}`
  - `merge.hdrBatch {ids?, align, deghost, autoSettings, stack}` → `{merged: [{id, path, …}], failed: [{photos, error}]}`
- **CLI:** `lightcraft-cli merge hdr|panorama|hdr-panorama|hdr-batch [options] FILES…` (`hdr-batch` finds the brackets
  among the files, e.g. a whole folder; `--fit-memory` is `fitMemory: true`);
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
finest detail. JPEG and other display-referred brackets (integer-coded files no brighter than white; an HDR AVIF,
PQ or HLG, decodes above 1.0 and is not one) carry the camera's tone curve, which the codecs don't undo: when every
frame has an exposure time and they are not all within 0.1 EV of the first, the curve is recovered from the bracket
itself (Debevec & Malik 1997, `response.rs`: thousands of flat sample pixels, their radiances eliminated from the
normal equations, one curve per channel) and undone before anything below, through a 4,096-point table per channel.
The fit runs on the frames box-filtered to at most 1,024 px, the size the dialog's preview runs at, so the preview
and the final merge decide alike. All three channels are scaled at the middle level, which keeps the value the sRGB
curve gives it: the top level carries no data, and scaling each channel by its own gave neutral greys a cast. The
mid-tones keep the brightness the linear assumption gave them; the rest of the range moves with the curve. The
curve is used only when there are at least 1,000 samples, they cover at least a quarter of the 256 levels in each
channel, and it leaves less than half the squared residual the linear assumption does (a ratio below 0.5). Both
residuals are taken with each frame's exposure moved by up to a third of a stop to fit that curve best, so nominal
EXIF values (1/60 s for 1/64 s) don't count against the linear assumption alone. A bracket that fails any of these
tests, or one without exposure times, is taken as linear, as before; the merge's info says which (`responseCurve`)
and why (`linearReason`), and the dialog says so under the preview. An HDR panorama's brackets get one curve fitted
from all of them, or all stay linear, so neighbouring positions don't differ in tone. Exposure ratios are measured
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
- JPEG brackets without EXIF exposure times, and those whose curve can't be recovered (exposures all within 0.1 EV,
  fewer than 1,000 samples, too few distinct levels as in a bracket of flat patches, or a fit that leaves half or
  more of the linear assumption's residual, even when that is better than linear), are taken as linear light once
  the file's transfer function is undone; the recovered curve is one per channel for the whole bracket (for the
  whole set in an HDR panorama). Exposure times are corrected by up to a third of a stop only for the gain test: the
  fit itself takes them as EXIF gives them, so their errors can still bend the curve slightly.
- AI Denoise doesn't run on merged DNGs (they are linear RGB; the denoiser takes Bayer raws), unlike Lightroom's.
- Boundary Warp is a separable stretch, not a content-preserving mesh warp; Fill Edges is diffusion,
  not patch synthesis.
- *Create Stack*: the result goes on top of a collapsed stack of its sources (`Catalog::stack_with_ops`); its
  caption also lists them.
- Memory is planned before a merge decodes anything (`crates/engine/src/merge/plan.rs`), from each photo's size and
  file size in the catalog (when it has none, its file's header; when that can't be read either, the largest known),
  using the available measurements. Three quarters of measured total RAM less the cache budget and three quarters
  of measured available memory can each cap the merge. When both are measured, the smaller bound applies.
  On Linux, available memory includes free and reclaimable memory within the cgroup's limit. On macOS and Windows only the total
  is measured (on Windows, the RAM held to the memory limit of the job object LightCraft runs in), so its share is the
  bound. The remaining quarter leaves headroom for changes in memory use, including cache growth.
  The final merge waits for a running preview to finish and discards its result before sampling available memory
  (issue #6237). The planner checks each phase in the order it runs. Photos are decoded at full size and then resampled
  when smaller frames are needed. Each decode holds the file and about 36 bytes per pixel, or 48 with resampling, beside
  frames already held (12 bytes per pixel each). For raw files, the planner also accounts for sensor samples (8 bytes
  per sample) and for demosaicing the whole active area before cropping (12 bytes per active pixel). If no photo size
  is known, the merge runs unplanned. When neither RAM measurement is available, the planner uses 8 GiB of total RAM
  as sizing guidance. That guess can still make a panorama's photos smaller, as a measured allowance would. A merge it
  would refuse runs anyway: a final merge decodes one photo at a time at full size, a preview with 1024 px frames.
  Cancelling stops further header reads during planning. Just before
  each photo is decoded, the planner reads its header again and checks the estimate with it
  (the catalog doesn't keep a raw's sensor size, and a file can have changed since it was imported): when the plan no
  longer holds the merge stops before decoding it, naming the file (and, when its header differs from the catalog, saying it
  looks changed since import, so its folder needs synchronizing).
- A preview's photos are planned at full size too (every format, a JPEG included, is decoded at full size and then
  resampled to the preview's frame: the JPEG decoder this app uses has no DCT-domain scaling), and decoded several at once: one at a time when several don't fit, and the
  preview is refused when not even that, or the merge of its small frames after it, fits. A preview's panorama is
  made down to 1 MP (or its frames' size, when less), not to the floor of the panorama it previews; its stitch checks
  that floor.
- HDR memory: the planner starts with 12 bytes per decoded pixel for RGB and adds one byte per pixel of each
  aligned non-reference frame for retained validity masks. It then takes the largest working peak. Saturation can
  use two full-size float maps per frame, with reduced ghost maps still held when deghosting is on. Generating ghost
  maps runs on frames with a long edge of at most 2048 px, holding their reduced RGB, weights and maps, predicted
  reference RGB, and up to three extra float maps per non-reference frame during parallel filtering. The output
  holds saturation maps and RGB radiance, plus a full-size float overlay when deghosting is on. The planner keeps
  its earlier conservative allowance for reduced RGB and weights alongside the maps at output. Earlier measurements
  on 67 MP raws found peaks of 3.8 GB for three frames, 4.7 GB for four, and 5.5 GB for five. An HDR keeps its photos'
  resolution. A refusal reports the estimated peak and the applicable memory allowance.
- Panorama output keeps the photos' resolution, up to `maxMegapixels` (default and most 512: a larger one, or 0 or
  less, is taken as 512), a longest edge of 65,000 px, and what fits in the merge's memory: the blend peaks at ~68
  bytes per output pixel, and projecting needs ~36 beside the photos' 12. When the result comes out smaller than the
  photos' resolution, `limit` says why: `"memory"` when what fits in memory is below both the `maxMegapixels` asked
  for and the photos' resolution; otherwise `"asked"` when a `maxMegapixels` below 512 is below the photos'
  resolution (so `maxMegapixels: 20` with 50 MP fitting in memory and 100 MP of photos says `"asked"`); otherwise
  `"size"`, the 512 MP or 65,000 px cap. When `limit` is `"memory"`, `memoryBound` says which figure set the merge's
  memory: `"available"` (three quarters of the memory free when the merge started; closing other apps can raise it) or
  `"total"` (the share of this computer's measured total memory); it is `null` otherwise, also when only the 8 GiB
  estimate held it (nothing measured). The completion message and the result dialog tell the two measured cases apart. It is made no smaller than its floor: 40 MP, or the smaller `maxMegapixels` asked for (a positive `maxMegapixels` below 0.1 is refused:
  the stitch keeps no smaller size limit), or the panorama's own size when that is less (its canvas at the photos'
  resolution, known once the stitch has laid it out from the registered photos), even under 0.1 MP. The memory
  check before projection includes every decoded frame still held. A refusal reports the peak and the applicable
  allowance. It suggests freeing memory when measured availability limits the merge and the measured total RAM
  ceiling can accommodate the peak. It also gives the largest smaller `maxMegapixels` that fits, if any
  (issue #3708; until then the 40 MP floor was kept whatever the memory, and could run out of it).
- Merge with Last Settings and the commands without `fitMemory` keep that floor: a panorama memory can't hold at it is
  refused. (One of photos decoded smaller can still come out under it, below; a preview's forecast says so.)
  `fitMemory: true` lowers the floor to 1 MP, as a preview's, and a merge whose memory can't hold even that is refused.
- A panorama preview's `forecast` says what the full-size merge is expected to make: `megapixels`,
  `nativeMegapixels`, `fullMegapixels` (its size with memory to spare: `nativeMegapixels`, within the longest edge a
  panorama may have and the `maxMegapixels` asked for), `limit` (as in the result, but `"memory"` only when memory
  takes more than 2% off `fullMegapixels`; always `"memory"` with `fitMemory`), `photoEdge` (the long edge
  its photos are decoded at, `null` for full size) and `fitMemory` (the merge makes that only with it), or `refused`
  with the reason when it can't be made at all. It takes the panorama's canvas from the preview's stitch, scaled to
  the photos' pixels, and runs the full merge's own plan and checks against it, at the 40 MP floor and, only when
  that is refused, at 1 MP. So it announces a smaller size, or a refusal, where the merge would make or refuse one.
  It is an estimate: full-size photos may overlap a little differently, and the free memory changes. It is `null`
  when a photo's size or the computer's memory isn't known.
- The dialog's Merge waits for the forecast. When memory makes the panorama smaller, the dialog names the size and
  waits for *Merge at the smaller size* to be ticked. The merge is then held to the size the dialog showed, a full
  size too: memory is measured again when it starts, and when that holds the panorama too far below the size shown,
  the merge is refused, naming the size that would fit now and asking to open the merge again. Too far is more than
  10% for a size the forecast said memory makes smaller (it may so come out under 40 MP), or memory for less than the
  1 MP floor. For any other, which nobody was asked to accept smaller, it is more than 2% under its full size (the
  merge's own, which is larger than the preview's when its photos overlap less, or its shape lets its longest edge hold
  more), or memory for less than the 40 MP floor. Either floor is the panorama's own size when that is less: its canvas scaled back by its photos' pixels,
  which for photos of several sizes can be less than `nativeMegapixels`; when the dialog showed it at full size, up
  to 2% under that still counts. A panorama smaller because its photos overlap more than the preview's did is not refused. A command does the same when it is
  passed the preview's `forecast`; without one it is held only to its floor.
- Before any photo is decoded (only the header of a photo the catalog has no size for is read first) a merge is
  refused only when its decode and merges don't fit; the stitch, which knows the canvas, checks the panorama's floor.
  A panorama whose photos' decode and merges fit at full size is decoded at full size, whatever its floor: smaller
  frames make a smaller canvas, so at full size the stitch decides as it did before merges were planned. (Such a
  panorama isn't made from smaller frames to leave room for a larger one, unless it is held to a preview's size: then
  its photos are decoded as the forecast had them while that still makes the size, also when more memory is free now.) Photos whose decode and merges don't fit
  at full size are decoded smaller, never under 1024 px on the long side (the preview's frames), and while the stitch
  still reaches its floor as the plan estimates it, from the sum of the photos' own pixels (not the smaller frames'),
  which overlap makes larger than the panorama's own size; when that estimate fits at no size, as large as their
  decode and merges fit. The estimate decides how small the frames are made, never a refusal. Frames made smaller for
  it keep at least twice the floor's pixels (a panorama is taken to keep half its frames' pixels, their overlap aside;
  for an HDR panorama, in whichever bracket makes the fewest). Their overlap is known only after the stitch, and a
  panorama of smaller frames is never refused then for coming out under its floor: it is as large as its frames give,
  which is smaller than the same photos at full size would have made by as much as the frames are smaller (the
  stitch still refuses a canvas whose floor doesn't fit in memory beside its frames). They are decoded as large as
  fits and still leaves the panorama as large
  as memory allows (frames above about 1/25 of the memory in pixels leave less room for projecting it): the result
  says `limit: "memory"` (or `"asked"`, when a smaller `maxMegapixels` holds it below what memory allows), and
  `nativeMegapixels` is still the photos' own resolution. On a guessed memory a panorama the stitch would refuse is
  made at its floor, as before merges were planned. An HDR panorama holds all its brackets' photos and aligns every bracket before it
  merges any (each aligned frame keeps which of its pixels are valid until its bracket is merged); it then merges
  them one bracket at a time, each beside the photos not merged yet and the brackets merged before it (with
  deghosting, each keeps its full-size overlay until the last is merged). With the bracket left to EXIF, every size
  it could be is planned for.
- The browser build has no file access for merges yet.
