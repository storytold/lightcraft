# Highlights and Shadows relative to the photo's own tones (processes V18, V42 and V44)

> **Changes:** [revision history](#revision-history)

From process V42 global Shadows depends on the photo too: see [Shadows (process V42)](#shadows-process-v42). From V44
Highlights follows the same light instead of the tonal range: see [Highlights (process V44)](#highlights-process-v44). The
rest of this page is about V18.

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
   thumbnail, a preview and an export of one photo share it (up to V37 each output still shrinks the photo through a filter
   of its own, see [V42](#what-v42-does)). The proxy goes through the same stages as the render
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

## Shadows (process V42)

Up to V37 global Shadows moves the base layer by a fixed weight of its absolute level, up to 1.7 stops. Lightroom's
Shadows depends on the photo. The same tone moves further the deeper it lies below the photo's light, until the lift
stops growing in the photo's darkest part: a cave wall beside a bright sky gets several times the lift it gets in an
evenly lit photo.

### What V42 does

Tones are in stops from middle grey before the base curve, as Shadows finds them: after Exposure and Dehaze.

1. **What it reads.** The mean of the three linear Rec.2020 channels instead of luminance, through the same base layer.
   On grey the two are equal. Of two colours as light as each other, a blue has the higher mean and is lifted less, a
   green the lower and is lifted more (near the photo's dark end, where the lift falls again, it is the other way
   round). Highlights keeps its base layer of luminance, and Shadows adds the difference between the two to it. The
   difference comes from V18's 384 px render and is read bilinearly (`FrameLight::mean`), which spares a second base
   layer at full size.
2. **The photo's light and its ends** (`FrameLight::of`), measured on a render of the same size of the whole photo,
   without its crop, orientation and perspective: a crop keeps the Shadows curve of its photo, as in Lightroom, and what
   it removes still counts, such as the dark rim of a film scan. `dark` and `top` are its 2nd and 99.5th percentile.
   `light` is the mean of the linear light of all tones more than 0.25 stops below the 99.5th percentile, or `top` in a
   photo so even that there are none. So a blown sky or a white backdrop does not count, however large it is, as long as
   less than 0.5 % of the photo is brighter still. Nothing in this measure is about Shadows, so another slider can
   follow the same light.

   Exposure moves all tones of a raw alike, and the light with them. On a rendered photo (JPEG, PNG, TIFF) it compresses
   the bright ones towards white, and Dehaze moves each tone by an amount of its own. So the small render gets both
   before its light and its ends are measured (`finish::uneven_shift`). Which tones count is settled before both, by the
   99.5th percentile there. Otherwise a sky could start or stop counting during a drag, and the dark parts would jump.
   (As in V18, black 14 stops or more below middle grey does not count, unless all of the photo is black.) The range V18
   takes for Highlights is measured before both too. Both stages move a tone by what they do to its luminance. In a raw
   decoded for a [measured camera look](camera-preview-colour.md#measured-camera-looks-fujifilm-x-t4-film-simulations)
   it is what they do to its mean, because a saturated blue may have no luminance there.

   From V42 on every output shrinks the photo to this size, for Highlights too, through one filter
   (`hs_range::proxy_filter`), the Lanczos-3 of the exports the rule was measured on, whichever sliders are moved. Up to
   V37 each output uses its own, and that of previews is softer. On five raws it puts a preview up to 0.02 stops off its
   export at Highlights −100, and it would do so by up to 0.05 at Shadows +100; with one filter less than 0.01 is left.
   Highlights keeps V18's rule: exports render it as on V37, and previews now match them.
3. **The change** (`ShadowRange`). It sets in at `knee = light − 0.3`, grows by 0.68 stops per stop down to
   `peak = knee − 0.75 × max(knee − dark, 0.2)` and falls as steeply below it, at most to 0. Both corners are rounded
   over about 0.45 stops. A faint rest comes on top, `0.0125 × (top − knee) × max(top − max(tone, knee), 0)`: the same
   for all tones below the knee (0.1 stops where `top` is 2.8 above it, 0.9 at 8.3), fading out above it towards `top`,
   and none from there on. `top` counts as at least 0.2 stops above the knee. In a photo whose tones are spread evenly
   from −8 to 2, Shadows +100 lifts −2 by 0.6 stops, −4 by 1.9, −6 by 3.1 and −8 by 2.2.
4. **After Highlights.** Shadows reads the tone Highlights left, and `knee`, `peak` and `top` follow by 0.3 of what
   Highlights changes at the knee on the whole photo. Highlights itself is as strong as the crop's range makes it, and
   Dehaze measures the haze of the crop: with either of them moved too, a crop can change the tones Shadows reads, and
   so what it adds to them, but not its curve. Either slider changes a tone by less than a stop per stop, but their sum
   could change it by more: in a bright photo with a wide range, Highlights −100 with Shadows +100 would swap middle
   tones. One after the other they cannot. (Right beside a hard edge the smoothed base layer can still turn neighbouring
   tones around, by too little to see and no more than before.)

Positive and negative amounts mirror each other and act linearly.

### Where V42 applies

| Photo | Global Shadows | Darkest tones without an edit | Compared with Lightroom |
|---|---|---|---|
| Raw on an imported camera profile without a tone curve of its own, such as Adobe Standard | V42's rule | V42's base curve | yes: raws of an ILCE-7CR and a DMC-G70, and charts |
| DNG on the default base curve because of its embedded edits ([which ones](default-tone.md#what-v18-does)) | V42's rule | V42's base curve | no |
| Any other raw, for example on the camera look, a measured camera look or an imported profile with a tone curve | V42's rule | as on V37 | no |
| JPEG, PNG, TIFF, HEIC and other rendered photos | V42's rule | as on V37 | no |
| Apple ProRAW on its own profile, which renders in V17's tone chain | as on V37 | as on V37 | no |
| Apple ProRAW on an imported camera profile, which takes it out of that chain | V42's rule | V42's base curve if the profile has no tone curve | no |

Shadows in a mask is as on V37 on all of them: it keeps the fixed weight of the luminance base layer and adds to what
global Shadows does. HDR output follows the same table, but only SDR was compared with Lightroom. Offline smart previews
and the web version leave imported profiles out, so there a photo counts as one without.

### How V42 was fitted

The form comes from Lightroom Classic's renders of 49 grey charts: ramps of several lengths and levels, ramps with an
uneven spread of tones or with a blank bright area beside them, clouds with a photo's spread of tones, edges and
checkerboards, and two ramps that only served to measure the black point. On them one curve holds for the whole picture.
Where it sets in follows the light without the brightest tones, and where it ends follows the darkest ones. That Shadows
reads the mean of the channels showed on the photos, where three free weights came out about the same. Ramps in eight
colours, rendered later, confirm it.

`S_KNEE`, `S_SLOPE`, `S_PEAK`, `S_ROUND` and `S_TAIL` were fitted to 35 of the charts and to 5 photos (Sony ILCE-7CR,
raw) together, at Shadows ±50 and ±100. A staircase and the edges, checkerboards, dots and stripes were left out of the
fit. None of the five numbers is sharp: other values nearby change the error on the photos by less than 0.05. The two
percentiles and the 0.25 stops are round numbers, picked among a few that did as well within 0.1. `S_FOLLOW` comes from
two charts at Highlights −100 with Shadows +100; on the 5 photos anything from 0 to 0.5 does as well.

Lightroom Classic 16.1 (process version 15.4, SDR) rendered the contributor's own raws, and charts that a script of ours
draws as linear DNGs, with one slider value or one pair of them per 16-bit export. LightCraft exported the same files at
the same size, and only the pixels of these exports were compared. Lightroom had the photos on Adobe Standard. LightCraft
had them on profiles of our own that hold no more than the camera's colour matrix. The agent session that measured also
fitted the numbers and wrote the rule down as a formula. A separate one wrote the code from that. As for V18, the photos
and Lightroom's renders are not in the repository.

LightCraft has no exposure offset for the ILCE-7CR yet, so its photos were rendered with +0.35 stops. That number was
measured with our own profile too, on even, near-grey blocks from 1.5 stops below middle grey to half a stop above it.
Neither the profile's colours nor the darkest tones play a part there. It is 0.353 stops on average over 28 photos from
13 days (standard error 0.002), and the same method gives 0 on our own grey charts, which need no offset. The two numbers
of the [base curve](default-tone.md#the-darkest-tones-process-v42) that come from photos were fitted with it:
`TOE_LIGHT`, together with the chart, and `TOE_BLACK`. `TOE_FADE` and `TOE_JOIN` come from the charts alone. (Early on,
the session that measured had also used the installed Adobe Standard profile, for a first comparison, a cross-check and
the first value of the offset in #6542. No number here comes from it.)

### Results

The error of the slider's effect: how far the change from Shadows 0 to the slider's value is from Lightroom's change,
lightness RMS (OkLab × 100), lower is better.

| | Shadows −100: V30 → V42 | Shadows +100: V30 → V42 |
|---|---|---|
| The 5 photos of the fit | 4.4 → 1.2 | 7.4 → 1.5 |
| 12 ramps, and a staircase that is not in the fit | 3.9 → 0.8 | 6.1 → 1.3 |
| 10 ramps with a blank bright area | 3.8 → 1.2 | 6.2 → 1.6 |
| 13 ramps and clouds with an uneven spread of tones | 4.1 → 1.8 | 5.9 → 2.4 |
| 11 edges, checkerboards, dots and stripes, not in the fit | 1.7 → 1.8 | 3.3 → 1.1 |
| Ramps in 8 colours, not in the fit | 1.6 → 0.7 | 3.8 → 1.4 |

On the grey charts, the tones V30 renders black are left out of its numbers. V31 and V37, which came between the two, only
change Blacks and a mask's Moiré and Noise, so V30's numbers hold for them too. All ILCE-7CR photos here and below were
rendered with that camera's offset of +0.35 stops. What Shadows adds in stops does not depend on it.

After the last change to the rule it was measured, once, on 22 raws that took no part in the fit: 12 from the ILCE-7CR
and 10 from the Panasonic DMC-G70. (Later corrections do not change those renders.) Eight of the 12 had never been
looked at. The other 14 had served to compare earlier versions of the rule.

| V30 → V42 | The 5 photos of the fit | 12 others, ILCE-7CR | 10 others, DMC-G70 |
|---|---|---|---|
| Shadows, mean of ±50 and ±100 | 4.25 → 1.03 | 3.97 → 1.17 | 2.75 → 1.72 |
| Shadows +100 | 7.38 → 1.52 | 5.98 → 1.87 | 4.20 → 3.03 |
| Highlights −100 with Shadows +100, the effect of both | 9.20 → 4.70 | 8.65 → 3.94 | 5.00 → 4.43 |

For scale, Lightroom's Shadows moves the 22 photos by 4.39 on average over ±50 and ±100. Not all of them gain: 2 are worse
than under V30 over ±50 and ±100 (both DMC-G70, by up to 0.5), 4 at +100 (by up to 2.2) and 5 with both sliders (all
DMC-G70, by up to 1.3), as is one of the fit (by 0.3). Highlights −100 alone is 4.00 from Lightroom on the 22, so most of
what is left with both sliders is its own.

Later the rule was checked on 12 more photos that had never been scored for Shadows, computed on LightCraft's base layers
instead of rendered. Over ±50 and ±100 it is 1.96 from Lightroom there, which moves them by 6.45: about the same share as
on the 22.

On a ramp from −8 to 2 cropped to its dark half, Shadows +100 is 3.0 from Lightroom, as on the same half of the uncropped
ramp. Measured on the crop alone, it would be 13.

With luminance instead of the channels' mean the error is 1.25 instead of 1.03 on the photos of the fit, and 2.3 instead
of 1.4 on the coloured ramps at +100. A free curve per photo reaches about 0.8, so hardly more than 0.2 is left for any
rule of this kind.

### Limits

- Fitted on one camera's photos and on grey charts. On the second camera's photos it gains less, most of all at +100.
- A very bright photo with a few dark parts: Lightroom lifts those further, by up to 8 (OkLab × 100) on the chart of this
  kind.
- Whether an even bright area counts as light is a yes or no. An even sky does not count until 0.5 % of the photo, such as
  the sun or a cloud, is more than 0.25 stops brighter, and then it does. On either side of that step two almost equal
  photos, or one photo at two white balances, can get lifts 3 stops apart or more. The more tones the sky has, the
  smaller the step.
- Small dark things in front of a large bright area, such as rocks on the horizon, are lifted up to 0.6 stops too far.
- The darkest 1 to 3 % of a photo are lifted 0.5 to 1.3 stops too little: Lightroom's lift falls again at the dark end of
  the charts, as the rule's does, but levels off in photos. These tones stay nearly black in both.
- Lightroom's lift sets in at brighter tones where a few very bright ones dominate the photo, or where many lie near its
  brightest, and it grows more steeply the deeper the shadows lie below the light. The rule has one number for each.
- The darkest tones of a very saturated red, green or blue are lifted 0.2 to 0.4 stops too far.
- Along the edge between two dark saturated colours the lift is off by up to 0.3 stops, over about 12 pixels on either side
  in a 61 MP picture: the difference between the channels' mean and luminance comes from the small render.
- After Highlights −100, Shadows −100 darkens less than alone, in Lightroom more: 3.6 from Lightroom on the photos of the
  fit (5.6 under V30).
- Lanczos-3 draws dark rims around small lamps that the photo does not have. In a picture full of lamps they count as its
  dark end, and Highlights and Shadows act as if its range were wider. On the five raws the dark end lies at most 0.04
  stops lower than with a box average.
- Dark tips a few pixels wide against a bright sky stay dark, which shows at 100 % beside a cliff lifted by several stops:
  the base layer counts them as detail of the sky, for Shadows as for Highlights (process V8).
- The black point Lightroom takes off a picture follows its darkest part, so its Shadows moves it too. V42's
  [base curve](default-tone.md#the-darkest-tones-process-v42) keeps one for all.

## Highlights (process V44)

V18's Highlights follows the frame's tonal range, and it reaches full weight at a fixed tone, 2.8 stops above middle grey.
On a photo without very bright tones it hardly acts: on 19 Sony ILCE-7CR and Panasonic DMC-G70 photos measured by
@noddings, Highlights −100 made a median of 0.26 of Lightroom's change, and on the photos whose brightest tones lie less
than about 1.8 stops above middle grey at most 0.2. Lightroom's Highlights is the mirror image of its Shadows: nothing much
below a start point, then a constant pull per stop up to the photo's bright end. What moves from photo to photo is mostly
the start, which lies lower the further the darks lie below the light, not the strength.

### What V44 does

Tones are in stops from middle grey before the base curve, Exposure and Dehaze included, read as Shadows reads them since V42: the
base layer plus the difference the mean of the three channels makes (`FrameLight::mean`). It reads them before Shadows,
which then reads the tones Highlights left.

1. **Three numbers of the frame** (`FrameLight`), measured on the uncropped photo with the proxy Shadows uses: `low`, the
   0.5th percentile (before Exposure at least −9.5), `mid`, the plain mean of the tones in stops (an average of the
   logarithm, not of the linear light), and `top`, the 99.5th percentile.
2. **Where it starts** (`LightHighlights::of`): `start = min(mid + 0.4, top − 0.2)`, just above the frame's mean tone.
3. **The pull.** From `start` the change grows by `slope = max(0.42, 1 − 2.75 / (top − start))` stops per stop up to `top`,
   so at −100 the bright end lands at most about 2.75 stops above `start`. The further the bright end lies above the start,
   the steeper the pull: above 0.42 from about 4.7 stops on. Above `top` the change falls again, as steeply as it rose (on
   the ramp below, 1.786 at 2 and 1.094 at 4). Both corners are rounded over about 0.45 stops.
4. **The tail.** Below `start` a faint change of `0.06 + 0.21 × (2·mid − low − top)² / max(top − low, 0.1)` stops, at most
   half the way from `low` to `start`, fades out linearly towards `low` (over at least 0.3 stops). It only grows when the
   mean sits close to one of the two ends. The cap at half the way keeps the tones of an extremely flat frame in order.

On an even grey ramp from −8 to 2 stops `low` is −7.95, `mid` −3.00 and `top` 1.95, so `start` is −2.60, the slope 0.42
and the tail 0.06, and Highlights +100 raises −2 by 0.333 stops, 0 by 1.139 and 2 by 1.786. Positive and negative amounts
mirror each other and act linearly. On a frame with 80 % of its tones evenly from −8 to −4 and 20 % from −4 to 3, `low` is
−7.975, `mid` −4.900 and `top` 2.825, so `start` is −4.500, the slope 0.625 and the tail 0.480, and Highlights +100 raises
−7 by 0.144, −5 by 0.461, −3 by 1.427, −1 by 2.659, 1 by 3.887 and 3 by 4.758. At full slider a tone still rises by
`1 − slope` stops per stop, which is `2.75 / (top − start)` on a wide range (less than two fifths from about 6.9 stops on),
so the order of tones is kept. V18's five constants are not used.

Highlights in masks adds to the global amount before the curve, as in V18. Apple ProRAW keeps its own chain, and nothing
is measured for it there.

### How it was fitted

@noddings fitted a first rule, from the frame's light and its 5th and 75th percentiles, to Lightroom Classic's renders of
31 photos (Sony ILCE-7CR and Panasonic DMC-G70) and synthetic grey charts, and scored it once on 12 raws that took no part
in any fit. The rule above replaced it in the same pull request: the same shape with fewer inputs, fitted on 37 photos,
45 grey charts and, with a small weight, 21 altered copies of three of the photos. Where @noddings' measurements come from
is documented with #6877, and holds for this rule too.
That Highlights reads the mean of the three channels, as Shadows does, showed on ramps in eight colours: 0.10 stops of
error left with the mean, 0.22 with luminance. The photos and Lightroom's renders are not in the repository.

### Results

The error of the slider's effect, lightness RMS (OkLab × 100), mean over Highlights −100, −50, +50 and +100, lower is better.
"First rule" is the one this rule replaced before it shipped.

Computed by @noddings outside the app on LightCraft's base layer (V18 computed the same way is within 0.1 of its renders):

| Photos | Lightroom's own change | V18 | First rule | V44 |
|---|---:|---:|---:|---:|
| 17 in no fit (14 ILCE-7CR, 3 DMC-G70) | 4.73 | 4.14 | 1.49 | 1.26 |
| 37 used for the fit | 4.29 | 3.07 | 1.39 | 1.18 |

The 17 had been used to check earlier versions, so the clean tests are the two below.

Rendered by LightCraft against Camera Raw (Adobe Standard, 1,500 px) on 64 Panasonic raws in no fit, V31 against this rule
(then numbered V36) with Shadows as #6877 had it at 1676e9d30, before #6877 refitted its default base curve and measured
the light after Exposure and Dehaze. These have not been rerun on V42's Shadows yet. Each body has its own profile, and each
photo's geometry is matched on its unedited pair first.

| Photos | V31 | First rule | V44 |
|---|---:|---:|---:|
| All 64 | 3.04 | 1.63 | 1.45 |
| 6 DC-S5 | 2.00 | 1.22 | 0.88 |
| 16 DC-S5M2 | 3.16 | 1.62 | 1.48 |
| 14 DC-S5M2X | 3.30 | 1.23 | 1.31 |
| 28 DC-S9 | 3.06 | 1.92 | 1.63 |
| Highlights −100 with Shadows +100, all 64 | 7.10 | 3.30 | 3.23 |
| Shadows, mean of ±50 and ±100, all 64 (#6877 at 1676e9d30) | 3.55 | | 1.80 |

Against the first rule, 41 of the 64 photos get closer and 23 further, by up to 1.3.

On 222 Fujifilm X-T5 and X100VI raws, @lepleuxguillaume-jpg applied the rules to Lightroom for Android's unedited renders
(so LightCraft's base curve plays no part): Highlights −100 is off by 4.00 with V31, 2.17 with the first rule and 1.81
with this rule, which is closer than the first rule on 156 of the photos. There it pulls a little too weakly: the median photo
gets 0.88 of Lightroom's change.

### Limits

- The largest errors stay on photos where Lightroom acts locally: dark objects in front of a bright ground, a cave with a
  bright opening, night shots with lamps. No curve of the tone alone gets those right.
- Only lightness was scored, not colour.
- The light is read from the photo before Highlights; Shadows then reads the tones Highlights left, with the knee following
  as in V42.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-11-11 | minor | Process V18: Highlights relative to the frame's tonal range |
| 2026-12-03 | patch | Renumbered from V9 to V17, on top of V16: main retired 9 |
| 2026-12-03 | patch | Renumbered from V17 to V18, on top of V17: main took 17 for Apple ProRAW (#4196) |
| 2026-12-03 | patch | The range is measured after the camera's local tone map; ProRAW's global Highlights stays in its chain (review on #4100 and #4103) |
| 2026-12-04 | patch | Black below −14 stops stays out of the range, and the span is capped at 8 stops, just past the fit's widest photo: a black border no longer stretches Highlights to 8× (review on #4100) |
| 2026-12-04 | minor | Global Shadows linear again under V18, without V13's easing: on the measured base curve it left Shadows too weak (series 2.739 → 2.369 in tone) |
| 2026-12-27 | minor | Process V44: Highlights from the frame's dark end, mean tone and bright end, on the same tones as Shadows, rule fitted by @noddings (#523, #6917; first claimed as V35, then V36 and V43) |
| 2026-12-27 | minor | Process V42: global Shadows between the frame's light and its dark end, on the mean of the three channels (#523) |
