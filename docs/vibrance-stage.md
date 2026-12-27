# Vibrance on a raw (process V41)

> **Changes:** [revision history](#revision-history)

From process V41 Vibrance on a raw acts on the scene's light, right before the tone curve, by a rule measured against
Lightroom Classic (issue [#521](https://github.com/storytold/lightcraft/issues/521)). V1 to V37 keep the earlier
Vibrance, which scales OkLCh chroma after the tone map. Saturation is unchanged. The code is
`crates/pipeline/src/vibrance_stage.rs` and the GPU kernel's `vibrance_stage` in `crates/gpu/src/wgsl/finish.wgsl`.

## What was wrong

The earlier Vibrance is one formula for both directions. Above 0 it lifts muted colours far less than Lightroom does.
Below 0 it leaves too much colour in all but the most muted ones, and it doesn't darken them.

## Input

Linear ProPhoto RGB after Exposure, Dehaze, the local tone (Highlights, Shadows, Clarity, Texture) and Calibration, and
before the tone curve. On the fitted default curve ([default-tone.md](default-tone.md)) 1 is the curve's white. That
curve applies the camera's exposure offset inside itself, so the stage multiplies the light by 2^offset, applies the
rule and divides by it again. Channels below 0 are set to 0 first. A grey pixel stays as it is.

With `M` and `m` the largest and smallest channel and `S = 1 − m / M`, both directions give a new saturation `S'` and a
new largest channel `M'`, and every channel `c` becomes `M' · (1 − S' · (M − c) / (M − m))`, which keeps the HSV hue.

## Above 0

`v` is the slider over 100, `H` the HSV hue in degrees.

```
fade  = 1 − (1 − min(M / 0.075, 1))²
skin  = 1 up to 30°, falling to 0 at 45°, 0 up to 285°, rising to 1 at 360°
share = 1 − skin · (1 − S²) · (1 − 0.52 · v)
K     = 0.85 · v · fade · share · max(1 − m, 0)

S' = S / (1 − K · (1 − S))
M' = M · (1 + 0.75 · K · S · (1 − S) · max(1 − 0.75 · M, 0))
```

Muted colours gain most, skin hues least, and near black little changes.

## Below 0

`a` is minus the slider over 100.

```
q = a · (1 + 0.22 · (1 − a))
d = a · (1 − 0.14 · (1 − a))

S' = S · (1 − q · (1 − 0.38 · S − 0.28 · S²))
M' = M · 2^(−2.9 · d · S · (1 − 0.9 · S) · (1 − 0.95 · min(M, 1)) · M² / (M² + 0.02²))
```

At −100 muted colours turn nearly grey and strong ones keep a part. Colours get darker, most in the middle tones. Skin is
not protected in this direction.

## Which photos take it

| Photo | Vibrance from V41 |
|---|---|
| Raw on the default base curve | this stage, as measured |
| Raw on an imported profile's own curve, on its camera curve, or on the generic curve | this stage, on the light before that curve; not measured |
| Apple ProRAW on its tone chain ([process V17](process-versions.md)) | as in V37 |
| Black & white | as in V37: it changes how strongly the mix acts |
| Raw with a measured camera look | as in V37: the look replaces the tone curve |
| JPEG, PNG, TIFF and other rendered images | as in V37 |

HDR renders of a raw take the stage too. Its input is the light before the curve, so an HDR render and its SDR
rendition start from the same colours. Light above 1 was not measured.

## Where the numbers come from

- **Above 0:** lepleuxguillaume-jpg measured Lightroom on their own photos and colour charts, fitted the rule and
  published it with worked examples in issue #521.
- **Below 0:** noddings measured Lightroom Classic 16.1 with the Adobe Standard profile and every other slider at 0, on
  their own colour chart (600 patches, a DNG) and ten of their own Sony ILCE-7CR photos, at −50 and −100, and fitted the
  rule to it.

The measurements stay outside the repository. The code was written from the two descriptions, without access to
Lightroom. The worked examples of both halves are a test (`the_rule_gives_its_worked_examples`).

Mean CIEDE2000 against Lightroom. The rule's numbers were calculated outside the app, from Lightroom's unedited render
taken back through the default curve; V37's are LightCraft renders.

| Photos | −100 | −50 | +50 | +100 |
|---|---:|---:|---:|---:|
| 11 low-contrast photos, V37 | 2.66 | 1.36 | 1.21 | 4.15 |
| The same photos, the rule | 0.25 | 0.13 | 0.17 | 0.49 |
| Photos the rule was not fitted to (17 below 0, 27 above) | 0.35 | 0.19 | 0.17 | 0.52 |

Six of the eleven photos were among the ten used for the fit below 0. All photos are from a Sony ILCE-7CR or a Panasonic
DMC-G70.

## Limits

- Below 0 only −50 and −100 were measured. `q` and `d` are the simplest curves through 0 and both, and they sit in one
  place (`VibranceStage::at`).
- LightCraft applies Contrast, Whites and Blacks after the tone curve, so they run after Vibrance. In Lightroom Whites
  and Blacks run before it. This matters only at large amounts of both.
- Not measured: Vibrance together with other sliders below 0, Apple ProRAW, black & white, rendered images and HDR.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-27 | minor | Process V41: Vibrance on a raw before the tone curve (#521) |
