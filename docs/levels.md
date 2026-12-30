# Whites and Blacks above 0 on raws (process V51)

> **Changes:** [revision history](#revision-history)

From process V51 global Whites above 0 depends on the photo, and global Blacks above 0 acts on the scene before the base
curve. The code is `crates/pipeline/src/levels.rs`. V1 to V50 render as before.

## The problem

- **Whites** has been one fixed curve since V18 ([curve-stage.md](curve-stage.md)), fitted to grey charts that reach white. On
  such a picture Lightroom's Whites does little. On a photo without bright tones it does a lot: it moves the white point
  towards the photo's own tones. A fixed curve is too weak on dark photos and too strong on bright ones.
- **Blacks** at positive amounts lifts too much. The operator of V4 to V50, since V31 in even steps (#1371,
  [light-v3.md](light-v3.md)), acts after the base curve.

## What V51 does

It covers global sliders on raws, on every kind of base curve ([where](#where-v51-applies)). Below 0 both keep V50's operators:
the curve of Whites matched Lightroom's on the charts already, and Blacks moves in V31's even steps (#1371).

Tones are in stops from middle grey (0.18), read from the mean of the three linear Rec.2020 channels as the base curve sees
them: with the camera's measured exposure offset ([default-tone.md](default-tone.md)), which the default base curve holds
itself (`levels::curve_ev`). A curve without an offset adds none.

### Whites

1. **How far the tones reach** (`FrameTones::reach`). Measured on a 200 px render of the whole photo, without its crop, after
   Exposure and Highlights and without clipping at white. Every output shrinks it through one filter
   (`hs_range::proxy_filter`) from the small picture of the raw that Shadows measures the light on
   (`SourceInfo::metering`, [hs-range.md](hs-range.md)). The decoder develops that from the sensor's samples in the same way
   whether it decodes a thumbnail, a binned preview or a demosaiced export, so they agree also where small lights are clipped.
   How strong Highlights is here comes from the same picture. The tones are held to −9 to 3.5. On the axis of the cube root of
   the light, every place weighs as much as the share of the pixels within 0.002 of it, to the power 0.33. The reach is the
   mean of the points with 80 to 90 % of these weights below them. So it counts which tones are there and hardly how many
   pixels have them: a plain white area acts alike at 2 % of the picture and at half of it, which no percentile does. Neither
   step has a line that a tone could step over, so a small move of Exposure changes the reach little (`levels::reach`).

   The upper bound is the photo's own: where Exposure or Highlights brightens a tone, it moves up with it. A bright sky pushed
   past a fixed bound would fall onto one tone and all but stop to count, and Whites would jump to its strength on a dark photo.
2. **The gain of the white point** (`white_gain`): `g = 1 / max(1 − K·t^1.76, 0.22)²` for `t` = slider / 100, where `K` falls
   with the reach by a cubic from 1.18 at 0.18 to 0.04 at 1.1; a reach outside these two
   counts as the nearer one.

   On a dark, flat photo that gain falls faster than Exposure brightens a tone, so more Exposure would darken it. Lightroom does
   not do that. So on the way from Exposure 0, where the gain is the rule's own, its logarithm changes by at most 0.5 per stop
   above 0 and 0.7 below (`FrameTones::white_gain`). On a raw without the default base curve the limit is 0.35 on both sides:
   the generic curve is flatter, so a tone gains less from a stop. Where Highlights below 0 takes back part of what Exposure
   adds, the limit is smaller in the same proportion, that of the tone moved least.
3. **The curve** (`levels::whites`) on sRGB-encoded linear ProPhoto values, in the place of V18's curve, before the parametric and
   point curves. A value `e` is multiplied by up to `g`, less the darker it is, and a shoulder brings the result back. The
   curve is scaled so that black stays black and white stays white. It acts on each channel alone, not hue-preserving as
   V18's: keeping the middle channel in its place turned blue skies towards magenta.

### Blacks

One curve (`BlacksLift`), used for every photo as a simplification (see [Limits](#limits)): at +100 it adds 1.72 stops at −9 and below,
0.90 at −4, 0.26 near middle grey and nothing from 2.5 up. Other amounts scale it by `t^1.1`. All three channels get the same
gain, right before Vibrance and the base curve, after Highlights, Shadows and Calibration. V31's operator then leaves Blacks out. The steps
above 0 stay nearly even: 22, 47, 73 and 100 % of the full lift at +25, +50, +75 and +100. The gain falls more slowly than the
tone rises, so it never swaps two tones.

CPU and GPU read the same two tables.

### Where V51 applies

| Photo | Global Whites and Blacks above 0 | Compared with Lightroom |
|---|---|---|
| Raw on an imported camera profile without a tone curve of its own, such as Adobe Standard | V51's rules | yes: raws of an ILCE-7CR and a DMC-G70, and charts |
| Any other raw, for example on the camera look, on a measured look such as an X-T4 film look, on an imported profile with a tone curve, or a DNG on the default base curve because of its embedded edits | V51's rules | no |
| Apple ProRAW on an imported camera profile, which takes it out of its own tone chain | V51's rules | no |
| Apple ProRAW on its own profile, which renders in V17's tone chain | as on V50 | no |
| JPEG, PNG, TIFF, HEIC and other rendered photos | as on V50 | no |

Both sliders in a mask, and both below 0, are as on V50 on all of them. HDR output follows the same table, but only SDR was
compared with Lightroom. Offline smart previews and the web version leave imported profiles out, so there a photo counts as one
without.

## How it was fitted

On 32 synthetic charts and 9 raws of one camera, a Sony ILCE-7CR, rendered by Lightroom Classic 16.1 in SDR. Only the pixels
of its exports were compared, with LightCraft's exports of the same files. Lightroom had the photos on Adobe Standard,
LightCraft on profiles of our own that hold no more than the camera's colour matrix. The agent session that measured also
fitted the numbers and wrote the rule down as a formula; a separate one wrote the code from that. The photos and Lightroom's
renders are not in the repository. The rule was then frozen and scored once on 26 other raws, 13 from the same
camera and 13 from a Panasonic DMC-G70, which had no part in the fit.

Two details of Whites changed after that: it acts per channel, and black and white stay in place. Both were decided on the
charts and the 9 raws of the fit. The 26 raws had been looked at by then, so for Whites they are a cross-check of this
version. For Blacks they remain an independent test.

In review the measure of the reach changed as well: it lost its bins, became an average around the 85 % point, and is read from one
small picture for previews and exports (#6879). Nothing was fitted again. The scores of Whites below are of this version.

The error of the slider's effect: how far the change from 0 to the slider's value is from Lightroom's change, lightness RMS
(OkLab × 100), mean over the 26 photos, lower is better. LightCraft rendered both processes, under the numbers they first
claimed, 32 and 33, all photos on our own matrix-only profiles and with an exposure offset of +0.35 stops for the ILCE-7CR
(#6542), which LightCraft does not have yet. That offset was first found with Adobe's own profile of the camera. Measured
again with our own profile it comes out the same, so every score stands as it was taken, and none rests on that file.

| | Lightroom's own change | V50 | V51 | Photos that gain |
|---|---|---|---|---|
| Whites +50 | 4.56 | 2.51 | 0.75 | 21 of 26 |
| Whites +100 | 21.35 | 13.14 | 2.52 | 21 of 26 |
| Blacks +50 | 3.15 | 1.29 | 0.51 | 22 of 26 |
| Blacks +100 | 7.03 | 1.65 | 0.65 | 22 of 26 |

With another slider set too, on five photos of the fit, the distance of the whole picture from Lightroom's, V50 → V51: Whites
+100 at Exposure +1 8.29 → 1.68 and at Exposure −1 19.54 → 2.65 (all five closer in both); Whites +50 with Highlights +50 4.03 → 2.74,
three of five closer and the others worse by up to 1.0.

## Limits

- Whites gets worse on 5 of the 26 photos, by up to 2.0: ones V50's fixed curve happened to fit. The largest error left at +100
  is 6.8; under V50 it was 34.2. Blacks gets worse on 4 at either amount, by up to 0.7.
- Whites acts before the parametric and point curves, and Blacks after Shadows. Neither order was measured for amounts above 0.
- The reach stands in for a measure we do not know. `K` meets the 43 measured cases within 0.04 on average and 0.08 at worst.
- On nearly black pictures (nothing above −2 stops) the shape of Whites +100 no longer fits. The floor of 0.22 is chosen, not
  measured. Where it takes hold the rest of the slider does nothing: from about +80 up in the darkest photos.
- The limits per stop of Exposure are the loosest of a few tried on drawn pictures and on the five photos with Exposure that did
  not visibly darken a tone. Those photos were part of the fit, and no fresh ones were left to check them. 0.35 for the other
  base curves comes from drawn pictures alone. The price is that dark, flat photos stay a little too dark at Exposure below 0:
  the error at Whites +100 and Exposure −1 grew by up to 1.4 on one of the five photos. With Highlights at −100 or +100 as well,
  greys in drawn ramps can still darken by up to 6 levels of 255 as Exposure rises. How Lightroom combines the three sliders was
  not measured.
- The bound of 3.5 was the best of four in the fit, on photos without other edits. A large area that is brighter than that by
  itself counts as one tone until Exposure or Highlights spreads its tones below the bound. Whites can then act much more gently
  from one step to the next.
- The reach can lie in a gap between two groups of tones, such as a dark street and its lamps. It then depends on how many
  different tones the lamps have, and moves faster with Highlights than on other photos, but without a jump.
- The small picture that the tones are read from is binned, also for an export. On one of the five photos with other sliders,
  Whites +100 at Exposure −1 was 1.0 further from Lightroom (before the limit per stop of Exposure) than when it was read from
  the demosaiced photo. It is still much closer than V50.
- An offline smart preview keeps the small picture, except one made before process V50 whose original has not been back since:
  that one is measured on its own pixels. Two kinds of thumbnails only come close to their exports ([hs-range.md](hs-range.md)).
  Whites can differ a little there.
- Dehaze, masks and the other sliders do not enter the reach: it is measured before them. The order with Dehaze was not compared
  with Lightroom. Measured after Dehaze, the reach (then a single point at 85 %) hardly changed on three of four drawn cloudscapes, but
  on the fourth it jumped by up to 0.11 while Dehaze was dragged, across such a gap. (On a photo of
  nearly one tone it would change more.)
- Lightroom's Blacks above 0 follows the photo as well: the brighter its dark end, the more it lifts the dark tones, up to half
  a stop more on pictures without any tone below −4 to −6 stops. V51's single curve leaves that out.
- An HDR render keeps what lies above SDR white as V18 does ([curve-stage.md](curve-stage.md)).

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-30 | patch | Process 51, above main's 48, #6542's 49 and Shadows' 50, with the same rules; claimed as 43 until then |
| 2026-12-29 | patch | More Exposure no longer darkens a tone at Whites above 0: the gain changes by a limited amount per stop (review on #6879) |
| 2026-12-29 | patch | Whites reads the small picture that Shadows does, and how strong Highlights is from it too (review on #6879) |
| 2026-12-28 | patch | The reach is an average without bins, and previews and exports read it from the same small picture (review on #6879) |
| 2026-12-27 | patch | Process 43, above main's 37 and Shadows' 42; first claimed as 33, with the same rules (review on #6877) |
| 2026-12-26 | patch | Where the rules apply, who measured and fitted it, and why Dehaze is left out of the reach (review on #6877) |
| 2026-12-25 | new | Whites and Blacks on raws, claimed as process 33: Whites above 0 follows how far the photo's tones reach, Blacks above 0 lifts the scene (#523) |
