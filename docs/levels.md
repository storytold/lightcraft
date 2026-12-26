# Whites and Blacks above 0 on raws (process V33)

> **Changes:** [revision history](#revision-history)

From process V33 global Whites above 0 depends on the photo, and global Blacks above 0 acts on the scene before the base
curve. The code is `crates/pipeline/src/levels.rs`. V1 to V32 render as before.

## The problem

- **Whites** has been one fixed curve since V18 ([curve-stage.md](curve-stage.md)), fitted to grey charts that reach white. On
  such a picture Lightroom's Whites does little. On a photo without bright tones it does a lot: it moves the white point
  towards the photo's own tones. A fixed curve is too weak on dark photos and too strong on bright ones.
- **Blacks** at positive amounts lifts too much. The operator of V4 to V32, since V31 in even steps (#1371,
  [light-v3.md](light-v3.md)), acts after the base curve.

## What V33 does

It covers global sliders on raws, on every kind of base curve. These keep V32's operators:

- Whites below 0, whose curve matched Lightroom's on the charts already;
- Blacks below 0, which moves in V31's even steps (#1371);
- both sliders in masks, on rendered images (JPEG, PNG, TIFF) and in Apple ProRAW's own tone chain, which were not measured.

An Apple ProRAW file with an imported camera profile leaves that chain and renders like any other raw, so V33 covers it, as
V31's Blacks does.

Tones are in stops from middle grey (0.18), read from the mean of the three linear Rec.2020 channels as the base curve sees
them: with the camera's measured exposure offset ([default-tone.md](default-tone.md)), which the default base curve holds
itself (`levels::curve_ev`). A curve without an offset adds none.

### Whites

1. **How far the tones reach** (`FrameTones::reach`). Measured on the whole photo, without its crop, averaged
   down to 200 px by plain area means whatever filter the output has, so a preview and its export agree, after
   Exposure and Highlights and without clipping at white. The tones are held to −9 to 3.5. A histogram over the cube root of
   the light, in bins of 0.004, weighs each bin by its share of the pixels to the power 0.33. The reach is the point with
   85 % of these weights below it. So it counts which tones are there and hardly how many pixels have them: a plain white
   area acts alike at 2 % of the picture and at half of it, which no percentile does.
2. **The gain of the white point** (`white_gain`): `g = 1 / max(1 − K·t^1.76, 0.22)²` for `t` = slider / 100, where `K` falls
   with the reach by a cubic from 1.18 at 0.18 to 0.04 at 1.1.
3. **The curve** (`levels::whites`) on sRGB-encoded linear ProPhoto values, in the place of V18's curve, before the parametric and
   point curves. A value `e` is multiplied by up to `g`, less the darker it is, and a shoulder brings the result back. The
   curve is scaled so that black stays black and white stays white. It acts on each channel alone, not hue-preserving as
   V18's: keeping the middle channel in its place turned blue skies towards magenta.

### Blacks

One curve (`BlacksLift`), used for every photo as a simplification (see [Limits](#limits)): at +100 it adds 1.72 stops at −9, 0.90 at −4, 0.26 near middle grey and nothing from
2.5 up. Other amounts scale it by `t^1.1`. All three channels get the same gain, right before the base curve, after Highlights,
Shadows and Calibration. V31's operator then leaves Blacks out. The steps above 0 stay nearly even: 22, 47, 73 and
100 % of the full lift at +25, +50, +75 and +100. The gain falls more slowly than the
tone rises, so it never swaps two tones.

CPU and GPU read the same two tables.

## How it was fitted

On 32 synthetic charts and 9 raws of one camera, a Sony ILCE-7CR, rendered by Lightroom Classic 16.1. The photos and
Lightroom's renders are not in the repository. The rule was then frozen and scored once on 26 other raws, 13 from the same
camera and 13 from a Panasonic DMC-G70, which had no part in the fit.

Two details of Whites changed after that: it acts per channel, and black and white stay in place. Both were decided on the
charts and the 9 raws of the fit. The 26 raws had been looked at by then, so for Whites they are a cross-check of this
version. For Blacks they remain an independent test.

The error of the slider's effect: how far the change from 0 to the slider's value is from Lightroom's change, lightness RMS
(OkLab × 100), mean over the 26 photos, lower is better. Both
processes were rendered by LightCraft, with an exposure offset of +0.35 for the ILCE-7CR (#6542).

| | Lightroom's own change | V32 | V33 | Photos that gain |
|---|---|---|---|---|
| Whites +50 | 4.56 | 2.51 | 0.74 | 21 of 26 |
| Whites +100 | 21.35 | 13.14 | 2.47 | 21 of 26 |
| Blacks +50 | 3.15 | 1.29 | 0.51 | 22 of 26 |
| Blacks +100 | 7.03 | 1.65 | 0.65 | 22 of 26 |

## Limits

- Whites gets worse on 5 of the 26 photos, by up to 2.1: ones V32's fixed curve happened to fit. The largest error left at +100
  is 6.9; under V32 it was 34.2. Blacks gets worse on 4 at either amount, by up to 0.7.
- Whites acts before the parametric and point curves, and Blacks after Shadows. Neither order was measured for amounts above 0.
- The reach stands in for a measure we do not know. `K` meets the 43 measured cases within 0.04 on average and 0.08 at worst.
- On nearly black pictures (nothing above −2 stops) the shape of Whites +100 no longer fits. The floor of 0.22 is chosen, not
  measured.
- Dehaze, masks and the other sliders do not enter the reach.
- Lightroom's Blacks above 0 follows the photo as well: the brighter its dark end, the more it lifts the dark tones, up to half
  a stop more on pictures without any tone below −4 to −6 stops. V33's single curve leaves that out.
- An HDR render keeps what lies above SDR white as V18 does ([curve-stage.md](curve-stage.md)).

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-25 | new | Process V33: Whites above 0 follows how far the photo's tones reach, Blacks above 0 lifts the scene (#523) |
