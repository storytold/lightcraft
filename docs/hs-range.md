# Highlights relative to the frame's tonal range (process V22)

> **Changes:** [revision history](#revision-history)

> **Starts at process V22** (#7576). This was made as part of V18, but 0.23.0 had shipped V18 and V19 before it was
> merged, so photos on those two keep the rendering of 0.23.0. "V18" below is the name it was measured and written under.

Process V18 makes Highlights act relative to the photo's own tonal range, as Lightroom's does. V1 to V17 are unchanged
(`docs/process-versions.md`), and Shadows keeps V17's rule except for V13's easing, which V18 drops. The code is `crates/pipeline/src/hs_range.rs`, the range
`local::frame_range`, and the GPU kernel's `hs_range_highlights` in `crates/gpu/src/wgsl/finish.wgsl`.

## What was wrong

Up to V17 Highlights moves the base layer's log luminance by a fixed weight of its absolute level: `1.7 × amount` at
the top, fading out below −1 stop from middle grey. Lightroom's Highlights depends on the photo. Measured on Camera
Raw renders of photos at Highlights −50 and −100, Lightroom's Highlights works relative to the frame's own tonal
range, anchored on its darkest tones:

- **On a photo with a wide tonal range it works harder.** Its pull at the top grows with the span from the frame's
  darkest to its brightest tones.
- **It reaches further down.** On such a photo it also darkens the upper midtones, which V17 leaves alone.

Region size barely matters: the response follows the frame's range, not how much of the frame is bright.

## What V18 does

1. **The frame's range.** The base layer's 2nd and 99th percentile in log₂ luminance (`FrameRange`), plus exposure.
   Values 14 stops or more below middle grey stay out: no sensor records them as tone, so they are a black border or
   a clipped backdrop, and would otherwise stretch the range to about 21 stops.
   It comes from a render of the whole output frame at a fixed 384 px on the long edge, whatever the output's size,
   built like the proxy Dehaze uses for its airlight (`local::frame_range`, `Plan::hs_range`). So a zoomed window, a
   thumbnail, a preview and an export of one photo share it. The proxy goes through the same stages as the render
   before its base layer: the camera's local tone map (`ProfileGainTableMap`) when the Profile option turns it on,
   then the white balance.
2. **Highlights** adds `amount × a × smooth(low, 2.8, base)` to the base layer's log luminance (`FrameRange::highlights`):
   - `span` is the range's width in stops, from 0.1 to 8. The fit's photos spanned 4.2 to 7.5 stops; a wider frame
     gets the strength of an 8-stop one instead of an extrapolation.
   - The strength is `a = 0.7 × (span / 5)^2.4`, at least 0.2 (at most about 2.2, at 8 stops).
   - It reaches down to `low = −1 − 0.8 × max(span − 5, 0)` stops.
3. **Shadows**, local Whites, Blacks, Contrast, Clarity and Texture are V17's, except that global Shadows takes its
   amount linearly again (`finish::tone_slider`). V13 eases it off at large amounts (+100 at 0.43 of the slider),
   fitted to Canon portrait edits on the earlier base tone. V18's measured base curve already darkens those tones,
   and the easing on top of it left Shadows too weak (see Results).

It applies to global Highlights and to Highlights in masks, except global Highlights on Apple ProRAW, which V17's
Lightroom chain applies (`crate::proraw`); Highlights in masks on ProRAW still uses the range. With Highlights at 0 (globally and in every mask) the range
is not measured and Highlights adds nothing.

## How it was fitted

The form comes from an earlier analysis of Camera Raw renders of photos: the response scales with the frame's range
and is anchored on its darkest tones. The five constants were fitted by coordinate descent against Camera Raw renders
of 5 training photos (Panasonic Lumix DC-S9, RW2, Adobe Standard), on Highlights −50 and −100, the Highlights and
Shadows combination and one preset of each group. They were checked on 5 other photos held out from fitting. These
renders are the contributor's own photos and are not in the repository. Unlike the curve, mixer and grading stages,
no synthetic chart is involved: a flat chart has no tonal range for the rule to act on.

A version that also made Shadows relative to the range was measured too. It moved Shadows +100 further from Lightroom
(4.35 to 4.53) and the Highlights and Shadows combination less than Highlights alone did, so Shadows keeps V17's rule.

## Results

Held-out Panasonic Lumix DC-S9 photos (RW2, Adobe Standard profile, 1,500 px, aligned against Camera Raw's renders),
lightness RMS and mean a/b error (OkLab × 100), lower is better. "Before" is process V18 without this change.

| Edits | Tone: before → this | Colour: before → this |
|---|---|---|
| Highlights −50, −100 | 3.30 → 2.17 | 0.37 → 0.27 |
| Highlights −100 with Shadows +100 | 6.59 → 4.03 | 0.62 → 0.42 |
| Shadows +50, +100 | 3.23 → 3.23 | 0.39 → 0.39 |
| 19 presets (7 groups) | 2.61 → 2.14 | 0.73 → 0.69 |
| Unedited | 0.69 → 0.69 | 0.27 → 0.27 |

Three presets get worse: Muted (tone 4.92 → 5.35, colour 0.72 → 0.85), Sunset (tone 2.24 → 2.43) and Cool (colour
1.53 → 1.58, tone better).

On top of `main`'s V13 to V17 (process V18 since 2026-12-03), the whole series scored 2.739 in tone and 0.575 in
colour (all edit groups), with Shadows +50 and +100 at 4.75 and the Highlights and Shadows combination at 5.39.
Without V13's Shadows easing, as V18 now renders: 2.369 and 0.552, Shadows 3.27, the combination 4.02. V13's easing
of negative Texture changes nothing on these photos and stays.

## Limits

- Fitted on one camera's photos (10 in all) with Lightroom's renders as reference; other cameras and scenes are
  unchecked.
- The percentiles come from a 384 px proxy, so a frame whose range is set by a few tiny highlights can read a
  slightly different range than the full image would.
- The formula is a fit, not a measurement of Lightroom's operator: its shape matches on these photos, its constants
  may not hold for very wide or very narrow ranges (the span is capped at 8 stops and the strength floored at 0.2).

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-11-11 | minor | Process V18: Highlights relative to the frame's tonal range |
| 2026-12-03 | patch | Renumbered from V9 to V17, on top of V16: main retired 9 |
| 2026-12-03 | patch | Renumbered from V17 to V18, on top of V17: main took 17 for Apple ProRAW (#4196) |
| 2026-12-03 | patch | The range is measured after the camera's local tone map; ProRAW's global Highlights stays in its chain (review on #4100 and #4103) |
| 2026-12-04 | patch | Black below −14 stops stays out of the range, and the span is capped at 8 stops, just past the fit's widest photo: a black border no longer stretches Highlights to 8× (review on #4100) |
| 2026-12-04 | minor | Global Shadows linear again under V18, without V13's easing: on the measured base curve it left Shadows too weak (series 2.739 → 2.369 in tone) |
| 2026-12-31 | patch | Starts at V22 instead of V18, which 0.23.0 had shipped without it (#7576) |
