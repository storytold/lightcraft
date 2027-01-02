# Vibrance on a raw (process V41)

> **Changes:** [revision history](#revision-history)

From process V41 Vibrance on a raw acts on the scene's light, right before the tone curve, by a rule measured against
Lightroom Classic (issue [#521](https://github.com/storytold/lightcraft/issues/521)). V1 to V37 keep the earlier
Vibrance, which scales OkLCh chroma after the tone map. From process V56 a raw with a measured camera look takes the rule
too, on [the look's finished colour](#with-a-measured-camera-look-process-v56). Saturation is unchanged. The code is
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

## With a measured camera look (process V56)

A measured camera look is the whole rendering from scene to display, so it has no tone curve for the stage to come
before. V41 to V53 keep the earlier Vibrance on such a photo. From V56 the same rule acts on the colour the look
finishes with, read as if the default base curve had rendered it:

1. Take the look's colour in linear ProPhoto RGB, with channels below 0 counted as 0. `M` and `m` are its largest and
   smallest channel.
2. Undo the default base curve (at exposure offset 0) on `M` and `m`. The middle channel keeps its place between them.
   A value from 0.9995 of display white up, where the curve's last point is, counts as the curve's white. Brighter light
   only brings the curve closer to display white, so a channel up there could stand for any amount of light.
3. Apply the rule above to that light.
4. Put the curve back. The largest and the smallest channel each move by the difference the rule makes through the curve,
   and the middle one keeps its place between them.

A grey pixel stays as it is, and Vibrance at 0 changes nothing. On a look that renders exactly as the default curve does,
the result is the one Vibrance gives without a look, for light up to the curve's white. A colour with a channel brighter
than that can differ, because without a look the rule still sees how bright the light was. Over random colours with a
channel in that last stretch the largest difference was about five 8-bit levels, at −50 and −100, and most were far
smaller.

The change is stronger than the earlier Vibrance's at both ends of the slider, and it reaches brightness, which the earlier
one leaves nearly alone. At +100 blue skies get darker, and at −100 most colours do. On the X-T4's PROVIA, Velvia and
ETERNA a photo at −100 therefore usually moves more from V53 to V56 than one at +50.

This comes before the look's Amount and before Contrast, Whites and Blacks. The starting side of the Amount takes V41's
stage before its own tone curve, so an Amount of 0 is the photo without the look. Looks render on the CPU, so the GPU
kernel doesn't have this step.

## Which photos take it

| Photo | Vibrance from V41 |
|---|---|
| Raw on the default base curve | this stage, as measured |
| Raw on its camera curve, on an imported profile's own curve, or on the generic curve | this stage, on the light before that curve; compared on two photos with a camera curve only |
| Apple ProRAW on its tone chain ([process V17](process-versions.md)) | as in V37 |
| Black & white | as in V37: it changes how strongly the mix acts |
| Raw with a measured camera look selected that fits its camera, at any Amount | from V56 the same rule [on the look's finished colour](#with-a-measured-camera-look-process-v56); V41 to V53 as in V37 |
| JPEG, PNG, TIFF and other rendered images | as in V37 |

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

**With a measured camera look.** Nothing new is fitted: V56 uses V41's rule, its constants and the default base curve. One
LightCraft contributor measured Lightroom's Vibrance on their own Fujifilm X-T4 raws and wrote it down as a behaviour
specification. Two versions were written from that specification, apart from the measuring, as
[clean-room.md](https://github.com/storytold/craft-contrib/blob/main/standards/clean-room.md) asks: one on the scene's
light before the look and one on the look's finished colour. The second follows the specification more closely with the
X-T4's PROVIA, Velvia and ETERNA, so it is the one kept. The specification has no camera look in it. V56 assumes that the
slider should change a photo with a look as it changes one without.

## Limits

- LightCraft applies Contrast, Whites and Blacks after the tone curve, so they run after Vibrance. In Lightroom Whites
  and Blacks run before it. This matters only at large amounts of both.
- Auto Settings and the built-in presets keep their Vibrance amounts, which were chosen with the earlier Vibrance.
- On a camera curve only two photos were compared, on an imported profile's own curve and on the generic curve none.
- With a camera look, three of the X-T4's looks were compared. The other looks, other cameras' looks, an Amount below 100
  and HDR were not.
- Not measured: Vibrance together with other sliders below 0, Apple ProRAW, black & white, rendered images and HDR.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-30 | minor | Process V56: a raw with a measured camera look takes the rule on the look's finished colour (#521) |
| 2026-12-27 | minor | Process V41: Vibrance on a raw before the tone curve (#521) |
