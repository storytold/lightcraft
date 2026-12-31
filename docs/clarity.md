# Clarity (process V46)

> **Changes:** [revision history](#revision-history)

From process V46 Clarity is two operations that share a slider, both measured on the whole, uncropped photo (issue
[#209](https://github.com/storytold/lightcraft/issues/209)). V1 to V41 keep the earlier Clarity, one band of local
contrast from a guided filter. The code is `crates/pipeline/src/clarity.rs`, and `cl_stops` and its helpers in
`crates/gpu/src/wgsl/finish.wgsl`.

## Where it runs

First of all edits to a pixel, before Exposure: one gain in stops for all three channels, so hue and saturation of the
scene's light stay. What the gain is comes from the picture as it renders with every slider at 0, so moving Exposure
or a tone slider doesn't change what Clarity does.

Both directions need the whole photo. Its long edge sets every size, and its tones set the range and the mean. So one
map is measured on a render of the uncropped photo of at most 512 px, and every render reads it in the photo's
coordinates: previews, crops, zoomed windows and exports, on the CPU and the GPU. It takes about 13 MB for a 3:2 photo,
and up to four are kept, each for as long as its picture is the one it was measured on.

The map is measured after Remove, Heal, Clone, Fill, Red Eye and Pet Eye, so what a repair took out doesn't come back
through it. Changing a repair measures it again.

A mask scales the strength at each pixel. Its Clarity adds to the global one, and the sum is held to −100..100.

## Tones

Tones are `e = log2(X / 0.18 + 1/512)`, with `Y` the pixel's rendered luminance, 0 to 1:

| Source | X |
|---|---|
| JPEG, PNG, TIFF | `−ln(1 − Y · (1 − e^−3)) / 3` |
| Raw | `0.1 · Y / (1 − 0.9 · Y)` |

## Below 0

Each pixel is blended in linear light towards a Gaussian blur of the picture (sigma 0.0142 of the long edge). How far
depends on the pixel's own lightness: hardly in black and white, up to about three quarters in the middle tones. With
`a` minus the slider over 100, the share is `a · (1 + 0.32 · (1 − a))`.

## Above 0

Four parts add up in tones, scaled by the slider over 100. `R` is the range from the darkest to the lightest place,
where a place is the mean of a square 1/64 of the long edge.

1. **Detail at every size**: a local Laplacian filter (Paris, Hasinoff and Kautz, SIGGRAPH 2011) with 16 sampled
   reference tones (as in Aubry et al., ACM Transactions on Graphics 2014). Differences that are small against `R` are
   strengthened. The coarser levels also reduce large ones.
2. **A push away from the mean**, below it and above it.
3. **A small lift** of all but the lightest tones, by how widely the photo's tones are spread.
4. **A hold at both ends**, which takes off again what the detail did to the lightest and the darkest places. It is read
   from all places nearly as light or as dark, so two almost equally dark places don't take turns when the photo
   changes a little.

The finest detail is computed at the output's own resolution, from the pixel's own tone.

## Limits

- A hard edge between two flat areas shifts both sides broadly, and a narrow bright line can stay beside the edge. The
  earlier Clarity made a wider halo there and left the flat areas alone.
- Large, evenly white areas turn light grey near +100.
- With a measured camera look selected, the map is measured through the raw's ordinary tone curve, not through the
  look.
- The curve between 0, −50 and −100 is a parabola through the three, and masks scaling a rule that reads the whole
  picture is our own choice.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-31 | minor | The map is measured after repairs (#209) |
| 2026-12-27 | minor | First version: process V46 (#209) |
