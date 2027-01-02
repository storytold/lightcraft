# The default base curve for profiles without one (process V22)

> **Changes:** [revision history](#revision-history)

> **Starts at process V22** (#7576). This was made as part of V18, but 0.23.0 had shipped V18 and V19 before it was
> merged, so photos on those two keep the rendering of 0.23.0. The exception is a DNG with embedded edits whose preview fit
> is discarded (#6762): 0.23.0 fitted its tone to that preview, edits included, so it can't be kept, and the default curve
> replaces it from V18 on. "V18" below is the name it was measured and written under.

Process V18 gives a raw rendered through a camera profile without a tone curve of its own the base tone Lightroom
gives it, with LightCraft's own curve fitted to measurements of Camera Raw's output. V1 to V17 are unchanged
(`docs/process-versions.md`), and process V58 changes the curve's [darkest tones](#the-darkest-tones-process-v58). The code is `crates/pipeline/src/default_tone.rs`, the curve's fitted knots
`crates/pipeline/src/default_tone_model.rs`, and the GPU kernel's `rgb_tone` in `crates/gpu/src/wgsl/finish.wgsl`.

## What was wrong

A DNG camera profile (`.dcp`) may carry a tone curve (`ProfileToneCurve`). Adobe Standard profiles do not: they leave
the base tone to the raw converter. Lightroom then applies its default base curve. Up to V17 LightCraft keeps the
photo's own tone instead: the file's DNG tone curve, or else the curve fitted to the camera JPEG
(`files::load`, `kept_tone`). Measured against Camera Raw:

- **The base curve is a different one.** Lightroom's default curve lifts the midtones more and rolls off into white
  later than a typical camera JPEG's. On 5 held-out Panasonic Lumix DC-S9 raws with the Adobe Standard profile, the
  unedited V17 render is off by 5.03 in lightness (RMS, OkLab × 100), and brighter by 2.41 on average.
- **It is applied to luminance, not to the channels.** V17 scales all three channels by the curve's change in
  luminance. Lightroom applies the curve to the largest and the smallest channel in linear ProPhoto RGB, and the
  middle channel keeps its relative position between them. On the 327 colour patches of the neutral chart this rule
  predicts Camera Raw's output within 0.26 (OkLab × 100). Scaling by luminance misses by 5.31, and the curve on each
  channel by 0.86.

## What V18 does

For a raw whose profile has no tone curve (`SourceInfo::default_tone`, set by `files::load` when a camera profile
without `ProfileToneCurve` is chosen, or when an eligible DNG's embedded edits skip the preview fit):

1. The base tone map's camera curve is the fitted default curve (`default_tone::curve`): a monotone curve through 12
   fitted knots, evenly spaced in stops from the chart's darkest grey step (0.002) to its white, sampled into 32
   knots of the camera curve, the scene shifted by the camera's exposure offset. Past the last knot it rolls
   off into white in stops, as V5 extends every camera curve (#1632).
2. The tone map applies hue preserving on linear ProPhoto channels (`default_tone::rgb_tone`), not by luminance.
3. Contrast and Blacks keep V4's calibrated operators, and Whites, the curves, the colour mixer and Colour Grading
   follow as before ([curve-stage.md](curve-stage.md), [mixer-stage.md](mixer-stage.md),
   [grading-stage.md](grading-stage.md)).

A DNG can also use this curve without an imported profile (#4197). A preview that a raw converter rendered
may already show the tone or colour edits of the embedded XMP (global sliders, local corrections or a manual
lens vignette), and fitting the starting look to it would count the edits again at import. The fit is skipped
when the XMP carries such edits and a preview in the DNG names the application that made it
(`PreviewApplicationName`). A preview without that name is taken as the camera's own JPEG, which saving settings
into the file leaves as it was: it is fitted, and the edits apply once on top. The preview's settings digest is
not compared, so a converter's preview counts even when the XMP changed after it was rendered. A mask with
a zero Amount does not count (an omitted Amount defaults to 100% and counts), nor does one whose only
set sliders are Sharpness, Noise, Moiré or Defringe (the global detail and defringe settings do not
count either). Nor does what the import leaves out, which
cannot count twice: a creative profile (`crs:Look`) or a local correction without a supported component. A DNG
otherwise eligible for the fit, whose preview the fit would accept, uses the default curve from V18 and
keeps its own colour model. A DNG with no usable preview, with a preview that names no application, or with
only a separate XMP sidecar, is unchanged. The exposure offset below is looked up by make and model for such a DNG too.

**The exposure offset.** The chart is a DNG with a baseline exposure of 0. For a raw of another format (RW2, ARW, NEF
and so on) Camera Raw uses an exposure offset of its own per camera, which the file does not carry and LightCraft
does not know. `default_tone::camera_ev` holds the offsets that came with the curve, and `default_tone::camera_ev_later` the one
added in V49:

| Camera | Offset (stops) | Measured on |
|---|---:|---|
| Panasonic Lumix DC-S9 (RW2) | −0.10 | 5 photos (training set; the 5 held-out photos land 0.00 lighter on average) |
| Panasonic Lumix DC-S5 (RW2) | −0.04 | 6 photos from 6 days; with the offset 0.10 darker than Lightroom on average (0.44 lighter without) |
| Panasonic Lumix DC-S5 II (DC-S5M2, RW2) | −0.03 | 6 photos from 6 days; 0.02 darker (0.32 lighter without) |
| Panasonic Lumix DC-S5 IIX (DC-S5M2X, RW2) | −0.05 | 6 photos from 6 days; 0.06 darker (0.56 lighter without) |
| Sony α7CR (ILCE-7CR, ARW), from V49 | +0.35 | 28 photos from 13 days, near-grey midtones through a matrix-only profile of our own (see below): 0.05 darker than Lightroom on average (5.92 darker without) |

Lightness differences are OkLab × 100. For the Lumix bodies they are the mean over the central three quarters of each
frame, unedited, against Camera Raw's render through the same camera's Adobe Standard profile. Adding a camera takes
about 5 photos: render them unedited through Camera Raw and LightCraft, and pick the offset that leaves the mean
lightness difference at 0 (about 11.8 per stop over that area). A camera can also be measured through a matrix-only
profile, as the α7CR was. Then only even, near-grey midtones count (about 17 per stop), because a bare matrix renders
strong colours a little darker.

The α7CR was compared with Lightroom Classic 16.1 (process version 15.4), which had the photos on Adobe Standard, on
one body with one 28-75 mm F2.8 lens, at ISO 100 to 6400. Lens corrections, sharpening and noise reduction were off in
both programs. Compared were even, near-grey blocks from 1.5 stops below middle grey to half a stop above. The offset is
0.353 stops on average (standard error 0.002). Over the central three quarters of the frame, 17 of the photos are 4.78
darker without the offset and 0.44 darker with it: up to V53 this curve's [darkest tones](#the-darkest-tones-process-v58)
are too dark, and the bare matrix renders strong colours darker.

Other cameras get 0. Without the offset the S9 renders 1.1 lighter in lightness than Lightroom (OkLab × 100) and the
α7CR 4.8 darker, so a camera not measured can be off by about that much, either way.

A new offset changes how photos already edited through such a profile render, so it needs a process of its own. The
loader puts the α7CR's in `SourceInfo::default_tone_later`, apart from those, and `default_tone::for_source` adds it from
V49 on. V18 to V48 render as before. A smart preview is built without the imported profile, so it shows neither this
curve nor the offset; its stored facts have a field for the offset all the same.

## The darkest tones (process V58)

Lightroom takes a black point off every picture, and how much depends on the picture: about half of the light in its own
darkest part, taken off the shadows evenly and fading out from about 5 stops below middle grey upwards. V18's curve was
fitted to a chart whose darkest step is 0.002, so it holds what that chart lost, about 0.0011: the darkest step renders
black and the next ones nearly so. Photos reach far deeper and lose less, about 0.0002 on the photos measured. Under V18's
curve their darkest tones turn black, and Shadows can hardly lift them again.

From V58 the curve reads `0.0009 / (1 + x / 0.06)` more light at scene value `x` than the fitted one
(`default_tone::grey_of_photos`): the difference of the two in the shadows, half of it at 0.06 and hardly any near white.
Below 0.0062, where the chart says little, it runs straight to black, 8.9 stops below middle grey. The fitted knots stay
as they are.

This changes the photos on the default curve, and no others: raws on an imported camera profile without a tone curve of
its own, and the DNGs that [take this curve because of their embedded edits](#what-v18-does). It shows without an edit.
Raws on the camera look or on a profile with a tone curve, Apple ProRAW in its own tone chain and rendered photos such as
JPEGs keep their darkest tones ([the whole table](hs-range.md#where-v58-applies)). Only raws on a profile without a tone
curve were compared with Lightroom.

On 5 unedited photos (Sony ILCE-7CR, on a matrix-only profile of our own and with the offset that V49 gives this camera)
the tones more than 7 stops below middle grey were 6.6 darker than Lightroom's on average, and those from 7 to 5 stops
below 3.2 (OkLab lightness × 100). From V58 both are 0.2 lighter. The error of the whole picture falls from 2.00 to 0.89
(RMS). One black point for all photos did as well on them as one that follows each photo. On 22 photos that took no part
in the fit it falls from 1.13 to 0.67 (12 from the ILCE-7CR, with the same offset) and from 1.11 to 0.75 (10 from the
Panasonic DMC-G70); 8 of them get worse, by up to 0.24.

## How it was measured

(V18's curve. How V58's darkest tones were measured is in [hs-range.md](hs-range.md#how-v58-was-fitted).)

`tools/lr_tone_charts.py base RENDER_DIR OUT_RS` reads Camera Raw's render of the neutral chart of
`tools/lr_tone_charts.py charts` (48 grey steps, geometric from 0.002 to 1, linear DNG, settings neutral), fits the
12 knots to its grey steps (chart value in, linear ProPhoto value out) with LightCraft's own monotone spline, and
writes only the knots, `default_tone_model.rs`. No measurement is committed. The fit ends the curve at exactly 1 at
the chart's white and minimises the error in 8-bit levels of the sRGB-encoded output: 0.29 RMS and 1.08 at most over
the 48 steps. The chart is original test data. It was rendered through Camera Raw to a 16-bit Adobe RGB (1998) TIFF,
and only that output is measured. Nothing of Adobe's is copied or shipped, and no profile's contents are read: the
only fact taken from a profile is whether it has a tone curve.

The offset was fitted on 5 training photos of the DC-S9 and checked on 5 others held out from fitting.

## Results

Held-out Panasonic Lumix DC-S9 photos (RW2, Adobe Standard profile, 24 edits each plus Neutral, 1,500 px, aligned
against Camera Raw's renders), lightness RMS and mean a/b error (OkLab × 100), lower is better. "Before" is LightCraft
before the series (V7); "V18" is the whole series with every stage's fitted model, this curve included.

| Edits | Tone: before → V18 | Colour: before → V18 |
|---|---|---|
| Unedited | 5.03 → 0.70 | 1.00 → 0.27 |
| Highlights | 6.68 → 2.16 | 0.89 → 0.27 |
| Shadows | 5.71 → 3.24 | 1.14 → 0.39 |
| Highlights and Shadows together | 8.66 → 4.03 | 1.01 → 0.43 |
| 19 presets (7 groups, equal weight) | 6.96 → 2.12 | 1.74 → 0.64 |

With the measured grey steps instead of the fitted knots the series gives 0.69 and 0.27 unedited, and 2.418 and
0.556 over all groups against 2.424 and 0.557 with them.

## Limits

- Five cameras' offsets are measured (the Lumix S9, S5, S5 II and S5 IIX, and the Sony α7CR). Other cameras render
  with the chart's curve as it is, which would be 0.3 to 1.2 lighter than Lightroom on the four Lumix bodies and 4.8
  darker on the α7CR.
- The curve is fitted for Camera Raw's process version 2012 (`crs:ProcessVersion` 11.0), one chart, grey steps up to
  the DNG's white. Above white it rolls off as V5's camera curves do, not as measured.
- The α7CR's offset was measured on ARW files, and only raws in the camera's own format get it. A DNG states its exposure
  itself (`BaselineExposure`), and a converter may already have put the camera's offset there; no converted file was
  checked. So an α7CR DNG gets no offset, including one LightCraft wrote (Copy as DNG, DNG export, a merge): through
  a profile without a tone curve it misses the one its ARW gets from V49. LightCraft's own DNGs are no safe exception:
  for a raw without colour matrices they state the brightness of the starting look there. So the
  commands that write a raw as a DNG don't drop the offset silently (merges do):
  - Convert to DNG skips a photo, with the reason, when a look of it or of a virtual copy on the same file has the offset:
    the edit, Before, a saved version or a History step. Redo of a conversion checks again.
  - Copy as DNG keeps the raw, with the reason, when the imported photo or its Before has it.
  - DNG export writes the file and warns (`exposureWarning`).
  A photo converted without such a look and given one later, also by importing a camera profile that was missing, renders
  as other DNGs do.
- Smart previews omit imported camera profiles. A DNG that uses the default curve because of embedded edits
  retains that choice offline. An older preview keeps its previous look until rebuilt from the original.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-11-11 | minor | Process V18: Lightroom's default base curve for a raw whose camera profile has none |
| 2026-11-24 | minor | The base curve is 12 fitted knots instead of the measured grey steps |
| 2026-12-03 | patch | Renumbered from V9 to V17, on top of V16: main retired 9 |
| 2026-12-03 | patch | Renumbered from V17 to V18, on top of V17: main took 17 for Apple ProRAW (#4196) |
| 2026-12-24 | patch | Use the default curve for DNGs whose embedded edits rule out preview fitting (#4197) |
| 2026-12-30 | minor | V49: exposure offset for the Sony α7CR's own raws (ILCE-7CR). V18 to V48 keep theirs |
| 2026-12-31 | patch | Starts at V22 instead of V18, which 0.23.0 had shipped without it (#7576) |
| 2027-01-02 | minor | Process V58: the darkest tones as photos have them, not as the chart does (#523) |
