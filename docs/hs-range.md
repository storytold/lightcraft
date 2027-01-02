# Highlights and Shadows relative to the photo's own tones (processes V22 and V58)

> **Changes:** [revision history](#revision-history)

> **Starts at process V22** (#7576). This was made as part of V18, but 0.23.0 had shipped V18 and V19 before it was
> merged, so photos on those two keep the rendering of 0.23.0. "V18" below is the name it was measured and written under.

From process V58 global Shadows depends on the photo too: see [Shadows (process V58)](#shadows-process-v58). The sections
before that one are about Highlights.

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
   thumbnail, a preview and an export of one photo share it, as far as they are developed from the same pixels (and up to
   V53 each shrinks them through a filter of its own, see [V58](#what-v58-does)). The proxy goes through the same stages
   as the render before its base layer: the camera's local tone map (`ProfileGainTableMap`) when the Profile option turns
   it on, then the white balance.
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
Lightroom chain applies (`crate::proraw`); Highlights in masks on ProRAW still uses the range. With Highlights at 0 (globally and in every mask) it adds
nothing, and the range is measured only where V58's Shadows needs it.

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

## Shadows (process V58)

Up to V53 global Shadows moves the base layer by a fixed weight of its absolute level, up to 1.7 stops. Lightroom's
Shadows depends on the photo. The same tone moves further the deeper it lies below the photo's light, until the lift
stops growing in the photo's darkest part: a cave wall beside a bright sky gets several times the lift it gets in an
evenly lit photo.

### What V58 does

Tones are in stops from middle grey before the base curve, as Shadows finds them: after Exposure and Dehaze.

1. **What it reads.** The mean of the three linear Rec.2020 channels instead of luminance, through the same base layer.
   On grey the two are equal. Of two colours as light as each other, a blue has the higher mean and is lifted less, a
   green the lower and is lifted more (near the photo's dark end, where the lift falls again, it is the other way
   round). Highlights keeps its base layer of luminance, and Shadows adds the difference between the two to it. The
   difference comes from V18's 384 px render and is read bilinearly (`FrameLight::mean`), which spares a second base
   layer at full size. The spots, the red-eye corrections and the [Glow](glow.md) of the photo are applied to that render
   first, as they are to the full one (`local::shown_mean`). Otherwise a blue light that a spot has cloned out would leave
   a darker mark at Shadows +100, and the blue halo that Glow adds to a light would be lifted like grey.
2. **The photo's light and its ends** (`FrameLight::of`), measured on a render of the same size of the whole photo,
   without its crop, orientation and perspective: a crop keeps the Shadows curve of its photo, as in Lightroom, and what
   it removes still counts, such as the dark rim of a film scan. So does what a spot removes: retouching a place changes
   nothing in the rest of the photo. The light that Glow adds does not count, nor does it for the range of Highlights.
   `dark` and `top` lie around the photo's 2nd and 99.5th percentile. `light` is the mean of the linear light of all tones
   more than about 0.25 stops below the bright end. So a blown sky or a white backdrop does not count, however large it
   is, as long as less than about 0.5 % of the photo is brighter still. Nothing in this measure is about Shadows, so
   another slider can follow the same light.

   None of these limits is a line that a patch steps over. Each is averaged from half to one and a half times its value
   (`L_SOFT`): `dark` is the mean tone between the 1st and the 3rd percentile, `top` the one between the 99.25th and the
   99.75th, and `light` is averaged, in stops, over all cuts from 0.125 to 0.375 stops below each of the tones that make
   up the bright end. Where a cut leaves less than 2 % of the photo below it, its mean goes over into that of the whole
   photo, which is also the light of a photo too even for any cut. So a patch of sun that gets a little brighter or
   larger moves the light a little and never switches it.

   Exposure moves all tones of a raw alike, and the light with them. On a rendered photo (JPEG, PNG, TIFF) it compresses
   the bright ones towards white, and Dehaze moves each tone by an amount of its own. So the small render gets both
   before its light and its ends are measured (`finish::uneven_shift`). Which tones count is settled before both, by the
   bright end there. Otherwise a sky could start or stop counting during a drag, and the dark parts would jump.
   (As in V18, black about 14 stops below middle grey does not count, unless there is hardly anything else. Here it starts to
   count over two stops instead of at one level.) The range V18
   takes for Highlights is measured before both too. Both stages move a tone by what they do to its luminance.

   A transparent photo reaches the pipeline flattened onto white. Its light and its ends are measured on its own colours,
   each by its alpha, and not on that white. Every output does so, whether it keeps the transparency or not. Where alpha
   is under 1/1024 there is no colour to recover, and the pixel does not count. From there on it counts little by little,
   while its colour goes over from the mean of its surroundings to its own, and in full from four times that alpha, just
   under the least an 8-bit file holds (`geometry::counted`). So a large faint background never comes in all at once.
   Highlights still takes its range, and Dehaze its haze map, from the flattened pixels, as on V53. With one of the two
   set, how transparent a part is can reach Shadows in the rest through them.

   A raw decoded for a [measured camera look](camera-preview-colour.md#measured-camera-looks-fujifilm-x-t4-film-simulations)
   keeps channels below 0 and leaves the hue and saturation table of its starting colour to the finishing stage. Until
   then a saturated blue light may have no luminance. So its light and its ends are measured on the completed starting
   colour (`looks::Starting`), and Shadows reads the base layer of that colour, made at full size for these photos only.
   This holds for any look and both sides of its Amount, so at 0 Shadows reads what it reads in a plain decode. On the
   look's side Dehaze and a mask's Exposure move the tone of a pixel by what they do to its channels' mean. The haze map,
   Highlights and the other sliders that read the tones around a pixel still take the pixels before they are completed, as
   on V53. With Highlights or Dehaze set, that can reach Shadows through them.

   From V58 on every output shrinks the photo to this size, for Highlights too, through one filter
   (`hs_range::proxy_filter`), the Lanczos-3 of the exports the rule was measured on, whichever sliders are moved. Up to
   V53 each output uses its own, and that of previews is softer. On five raws it puts a preview up to 0.02 stops off its
   export at Highlights −100, and it would do so by up to 0.05 at Shadows +100; with one filter less than 0.01 is left.
   Highlights keeps V18's rule: exports render it as on V53, and previews now come closer to them.

   The sources of a raw differ too. Thumbnails, previews and small exports are developed from blocks of its photosites,
   larger exports from each of them. Small clipped lights come out of that differently, and rows and columns at the bottom
   and right edge that fill no block are missing. So every decode of a raw also develops one picture of this size in the
   same way (`SourceInfo::metering`), and from it Shadows takes the photo's light, its two ends, what Dehaze does to them
   and how strong the Highlights before it is. The picture is made from the blocks of a thumbnail, but only those that are
   clipped on average are rebuilt as highlights. In a thumbnail one small light turns its whole block white, which would
   put the light of a night scene up to a stop off that of its export. What fills no such block at the edge, less than
   1/500 of the long edge, counts for the light of no output. Denoised photos are measured on the picture too, because
   noise averages out at this size. Highlights itself, Dehaze itself and the difference between the channels' mean and
   luminance still come from the output's own source, so in a raw full of small lights a preview's Highlights can still
   differ from its export's, as on V53. Rendered photos have no such picture and are measured on their own source
   throughout.

   A smart preview, which stands in for a photo while its file is offline, holds 8-bit pixels flattened onto white: too
   little for the light of a transparent or a very dark photo. So it keeps such a picture too (`smart::encode_metering`):
   that of a raw, or one made from the photo's own colours and alpha. It is stored in stops, and Shadows follows the same
   light as online. At the dark end of a very dark photo the lift can still differ, because the pixels that it lifts have
   only those 8 bits. Smart previews from before are rebuilt for the picture when the library is first opened, those whose
   originals are offline then by Build Smart Previews. Those of JPEGs stay, as such a file holds hardly more than they do.

   Two kinds of thumbnails only come close to their exports, because they are not developed from the same samples in the
   same way: those of a DNG that keeps smaller copies of its raw image (Lightroom's merges) in the grid, and those of a
   mosaic that cannot be binned, which get a simpler demosaic. In synthetic raws full of single clipped photosites
   Shadows +100 lifted them by up to a tenth less. The previews and exports of such files still agree.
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

### Where V58 applies

| Photo | Global Shadows | Darkest tones without an edit | Compared with Lightroom |
|---|---|---|---|
| Raw on an imported camera profile without a tone curve of its own, such as Adobe Standard | V58's rule | V58's base curve | yes: raws of an ILCE-7CR and a DMC-G70, and charts |
| DNG on the default base curve because of its embedded edits ([which ones](default-tone.md#what-v18-does)) | V58's rule | V58's base curve | no |
| Any other raw, for example on the camera look, a measured camera look or an imported profile with a tone curve | V58's rule | as on V53 | no |
| JPEG, PNG, TIFF, HEIC and other rendered photos | V58's rule | as on V53 | no |
| Apple ProRAW on its own profile, which renders in V17's tone chain | as on V53 | as on V53 | no |
| Apple ProRAW on an imported camera profile, which takes it out of that chain | V58's rule | V58's base curve if the profile has no tone curve | no |

Shadows in a mask keeps the fixed weight of the luminance base layer on all of them. Where V58's rule moves global Shadows
too, the mask's reads the tone that one left. On V53 the two add up, and with both at +100 some dark tones come out
lighter than lighter ones. One after the other they keep the order of tones. (What masks add beyond +100, by an Amount
above 100 or on top of each other, can still swap some, as it can alone. So can a mask at +100 where Highlights and Shadows
are both at −100, in a photo with tones more than 4 stops above middle grey.) This was not compared with Lightroom. HDR
output follows the same table, but only SDR was compared with Lightroom. Offline smart previews and the web version leave
imported profiles out, so there a photo counts as one without.

### How V58 was fitted

The form comes from Lightroom Classic's renders of 49 grey charts: ramps of several lengths and levels, ramps with an
uneven spread of tones or with a blank bright area beside them, clouds with a photo's spread of tones, edges and
checkerboards, and two ramps that only served to measure the black point. On them one curve holds for the whole picture.
Where it sets in follows the light without the brightest tones, and where it ends follows the darkest ones. That Shadows
reads the mean of the channels showed on the photos, where three free weights came out about the same. Ramps in eight
colours, rendered later, confirm it.

`S_KNEE`, `S_SLOPE`, `S_PEAK`, `S_ROUND` and `S_TAIL` were fitted to 35 of the charts and to 5 photos (Sony ILCE-7CR,
raw) together, at Shadows ±50 and ±100. A staircase and the edges, checkerboards, dots and stripes were left out of the
fit. None of the five numbers is sharp: other values nearby change the error on the photos by less than 0.05. The two
percentiles and the 0.25 stops are round numbers, picked among a few that did as well within 0.1. That each is averaged
over a range (`L_SOFT`) came later, in review, without a new fit. `S_FOLLOW` comes from two charts at Highlights −100 with
Shadows +100; on the 5 photos anything from 0 to 0.5 does as well.

Lightroom Classic 16.1 (process version 15.4, SDR) rendered the contributor's own raws, and charts that a script of ours
draws as linear DNGs, with one slider value or one pair of them per 16-bit export. LightCraft exported the same files at
the same size, and only the pixels of these exports were compared. Lightroom had the photos on Adobe Standard. LightCraft
had them on profiles of our own that hold no more than the camera's colour matrix. The agent session that measured also
fitted the numbers and wrote the rule down as a formula. A separate one wrote the code from that. As for V18, the photos
and Lightroom's renders are not in the repository.

The photos of the ILCE-7CR were rendered with the exposure offset of +0.35 stops that V49 gives this camera. That number
was [measured](default-tone.md#what-v18-does) with our own profile too, on even, near-grey midtones, where neither the
profile's colours nor the darkest tones play a part. The same method gives 0 on our own grey charts, which need no offset.
The two numbers of the [base curve](default-tone.md#the-darkest-tones-process-v58) that come from photos were fitted with
it: `TOE_LIGHT`, together with the chart, and `TOE_BLACK`. `TOE_FADE` and `TOE_JOIN` come from the charts alone. (Early
on, the session that measured had also used the installed Adobe Standard profile, for a first comparison, a cross-check
and the first value of the offset in #6542. No number here comes from it.)

### Results

The error of the slider's effect: how far the change from Shadows 0 to the slider's value is from Lightroom's change,
lightness RMS (OkLab × 100), lower is better.

| | Shadows −100: V30 → V58 | Shadows +100: V30 → V58 |
|---|---|---|
| The 5 photos of the fit | 4.4 → 1.2 | 7.4 → 1.5 |
| 12 ramps, and a staircase that is not in the fit | 3.9 → 0.8 | 6.1 → 1.3 |
| 10 ramps with a blank bright area | 3.8 → 1.1 | 6.2 → 1.6 |
| 13 ramps and clouds with an uneven spread of tones | 4.1 → 1.8 | 5.9 → 2.4 |
| 11 edges, checkerboards, dots and stripes, not in the fit | 1.7 → 1.7 | 3.3 → 1.1 |
| Ramps in 8 colours, not in the fit | 1.6 → 0.7 | 3.8 → 1.4 |

On the grey charts, the tones V30 renders black are left out of its numbers. Most of the processes that
came between the two change nothing in these renders: V31 and V50 change Blacks, V37 a mask's Moiré and Noise, V41 Vibrance
on a raw, V48 the colours of overlapping masks and V53 converted negatives. V52 changes saturated colours brighter than
white, where Shadows does little. V49 adds the offset of the ILCE-7CR, and with it all photos of that camera here and below
were rendered, those on V30 too. So V30's numbers hold for V53. The offset only shifts the base curve, which comes after
Shadows, so what Shadows adds in stops does not depend on it.

After the last fit the rule was measured, once, on 22 raws that took no part in it: 12 from the ILCE-7CR and 10 from the
Panasonic DMC-G70. Eight of the 12 had never been looked at. The other 14 had served to compare earlier versions of the
rule. When its limits were made gradual in review, without a new fit, all were measured again. That moved no mean on this
page by more than 0.03. Then the light of a raw moved to the picture that all its outputs share. That left the exports of
the charts as they were and moved those of the 5 photos by at most 0.03 on average (at Shadows +100), so nothing was
measured again for it.

| V30 → V58 | The 5 photos of the fit | 12 others, ILCE-7CR | 10 others, DMC-G70 |
|---|---|---|---|
| Shadows, mean of ±50 and ±100 | 4.25 → 1.02 | 3.97 → 1.16 | 2.75 → 1.71 |
| Shadows +100 | 7.38 → 1.51 | 5.98 → 1.87 | 4.20 → 3.01 |
| Highlights −100 with Shadows +100, the effect of both | 9.20 → 4.72 | 8.65 → 3.94 | 5.00 → 4.43 |

For scale, Lightroom's Shadows moves the 22 photos by 4.39 on average over ±50 and ±100. Not all of them gain: 2 are worse
than under V30 over ±50 and ±100 (both DMC-G70, by up to 0.4), 4 at +100 (by up to 2.1) and 5 with both sliders (all
DMC-G70, by up to 1.2), as is one of the fit (by 0.4). Highlights −100 alone is 4.00 from Lightroom on the 22, so most of
what is left with both sliders is its own.

Later the rule was checked on 12 more photos that had never been scored for Shadows, computed on LightCraft's base layers
instead of rendered. Over ±50 and ±100 it is 1.96 from Lightroom there, which moves them by 6.45: about the same share as
on the 22.

On a ramp from −8 to 2 cropped to its dark half, Shadows +100 is 3.0 from Lightroom, as on the same half of the uncropped
ramp. Measured on the crop alone, it would be 13.

With luminance instead of the channels' mean the error is 1.25 instead of 1.03 on the photos of the fit (both before the
limits were made gradual), and 2.3 instead of 1.4 on the coloured ramps at +100. A free curve per photo reaches about 0.8, so hardly more than 0.2 is left for any
rule of this kind.

### Limits

- Fitted on one camera's photos and on grey charts. On the second camera's photos it gains less, most of all at +100.
- A very bright photo with a few dark parts: Lightroom lifts those further, by up to 8 (OkLab × 100) on the chart of this
  kind.
- Whether an even bright area counts as light hangs on a small part of the photo. An even sky does not count until about
  0.5 % of the photo, such as the sun or a cloud, is about 0.25 stops brighter, and then it does. The lift goes over from
  one to the other bit by bit, while that part gets from 0.125 to 0.375 stops brighter than the sky or grows from 0.25 to
  0.75 % of the photo. But it can change by 3 stops or more on the way. The more tones the sky has, the less it changes.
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
- The black point Lightroom takes off a picture follows its darkest part, so its Shadows moves it too. V58's
  [base curve](default-tone.md#the-darkest-tones-process-v58) keeps one for all.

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
| 2027-01-02 | minor | Process V58: global Shadows between the frame's light and its dark end, on the mean of the three channels (#523) |
