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
lit   = 1 − (1 − min(M / 0.075, 1))²
skin  = 1 up to 30°, falling to 0 at 45°, 0 up to 285°, rising to 1 at 360°
share = 1 − skin · (1 − S²) · (1 − 0.52 · v)
K     = 0.85 · v · lit · share · max(1 − m, 0)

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
| Raw on its camera curve, on an imported profile's own curve, or on the generic curve | this stage, on the light before that curve; compared on two photos with a camera curve only |
| Apple ProRAW on its tone chain ([process V17](process-versions.md)) | as in V37 |
| Black & white | as in V37: it changes how strongly the mix acts |
| Raw with a measured camera look selected that fits its camera, at any Amount | as in V37 |
| JPEG, PNG, TIFF and other rendered images | as in V37 |

A measured camera look is the whole rendering from scene to display, so it has no tone curve for the stage to come
before. Its Amount blends it with the photo's starting look, and both sides keep the earlier Vibrance.

HDR renders of a raw take the stage too. Its input is the light before the curve, so an HDR render and its SDR
rendition start from the same colours. Light above 1 was not measured.

## Where the numbers come from

- **Above 0:** lepleuxguillaume-jpg measured Lightroom on their own photos and colour charts, fitted the rule and
  published it with worked examples in issue #521.
- **Below 0:** noddings exported their own raws and a colour chart drawn by their own script (600 patches, a linear DNG)
  from Lightroom Classic 16.1 with the profile Adobe Standard and every other slider at 0. The rule was fitted to the
  chart and ten Sony ILCE-7CR photos at −50 and −100. No Adobe profile was read for it: the rule starts from
  Lightroom's unedited export, taken back through LightCraft's default curve.

The measurements stay outside the repository. The code was written from the two descriptions, without access to
Lightroom. The worked examples of both halves are a test (`the_rule_gives_its_worked_examples`).

Mean CIEDE2000 against Lightroom, calculated outside the app: the formula applied to Lightroom's unedited export, compared
with Lightroom's export at that slider value.

| Photos | −100 | −50 | +50 | +100 |
|---|---:|---:|---:|---:|
| 11 low-contrast photos, V37's formula | 2.31 | 1.20 | 1.06 | 4.05 |
| The same photos, the rule | 0.25 | 0.13 | 0.17 | 0.49 |
| Photos the rule was not fitted to (17 below 0, 27 above) | 0.35 | 0.19 | 0.17 | 0.52 |

The same eleven photos rendered by LightCraft on the default curve, with a matrix-only profile of our own and exposure
matched to Lightroom:

| LightCraft's renders | −100 | −50 | +50 | +100 |
|---|---:|---:|---:|---:|
| Change made by the slider, V37 | 2.66 | 1.36 | 1.20 | 4.15 |
| Change made by the slider, V41 | 1.25 | 0.68 | 0.38 | 1.01 |
| Finished picture, V37 (1.43 with Vibrance at 0) | 3.13 | 2.24 | 2.02 | 4.47 |
| Finished picture, V41 (1.43 with Vibrance at 0) | 0.83 | 1.09 | 1.60 | 1.89 |

What is left on V41 comes from the colours before the slider: that profile doesn't look exactly like the one Lightroom
used.

Six of the eleven photos were among the ten used for the fit below 0. All these photos are from a Sony ILCE-7CR or a
Panasonic DMC-G70. On two photos with a camera curve and no imported profile, the change at −100 and +100 goes the same
way as Lightroom's at 0.9 to 1.4 times its strength.

**An independent check below 0.** lepleuxguillaume-jpg tested the rule with its constants as they are on their own
Lightroom exports, none of which went into it ([#521](https://github.com/storytold/lightcraft/issues/521)). On twelve
photos from a Fujifilm X-T5 and an X100VI the mean CIEDE2000 is 0.55 at −20, 0.59 at −40, 0.57 at −60 and 0.61 at −80,
where V37's formula is at 0.87, 1.31, 1.68 and 2.09. On a colour chart at −25 it is 0.34 against 2.33. Fitting `q` and
`d` freely at each value lowers the error by less than 0.01, so they stay.

## Limits

- LightCraft applies Contrast, Whites and Blacks after the tone curve, so they run after Vibrance. In Lightroom Whites
  and Blacks run before it. This matters only at large amounts of both. From process V51 Blacks above 0 on a raw runs before
  it here too ([levels.md](levels.md)).
- Auto Settings and the built-in presets keep their Vibrance amounts, which were chosen with the earlier Vibrance.
- On a camera curve only two photos were compared, on an imported profile's own curve and on the generic curve none.
- Not measured: Vibrance together with other sliders below 0, Apple ProRAW, black & white, rendered images and HDR.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-27 | minor | Process V41: Vibrance on a raw before the tone curve (#521) |
