# Saturation (process V54)

> **Changes:** [revision history](#revision-history)

From process V54 Saturation moves every colour away from its own grey, or towards it, by the slider's percentage in
linear light, as Lightroom does (issue [#521](https://github.com/storytold/lightcraft/issues/521)). V1 to V48 scale
OkLCh chroma. The code is `crates/pipeline/src/saturation_stage.rs` and the GPU kernel's `saturation_stage` in
`crates/gpu/src/wgsl/finish.wgsl`.

## What was wrong

Scaling OkLCh chroma gives every hue the same boost. In linear light the boost depends on the hue, so raising Saturation
gave yellows, greens and teals less colour than Lightroom does, and reds, blues and purples more. It also moved
brightness a little: greens and teals up, reds and purples down. Going down, the two were already close.

## The rule

The input is the finished colour in linear ProPhoto RGB: after the tone curves, the colour mixer, Point Color and any
Vibrance, and before Colour Grading. `v` is the slider over 100.

```
Y  = 0.288 · R + 0.712 · G       the colour's luminance (blue's weight is below 0.0001)
c' = Y + (1 + v) · (c − Y)       for each channel c, and not below 0
```

- Greys stay as they are, and at −100 every colour becomes the grey of its own luminance.
- The luminance stays the same unless a channel stops at 0.
- A channel already below 0 (a colour outside ProPhoto) may stay where it was, so leaving 0 on the slider doesn't jump.
- There is nothing to tune: the only numbers are ProPhoto's own luminance weights.

## Which photos take it

| Photo | Saturation from V54 |
|---|---|
| Any colour photo, raw or not, with any profile or camera look | this rule |
| A mask's Saturation | this rule; its amount adds to the slider's, as before |
| Black & white | as on V48: it changes how strongly the B&W Mix acts |

The colour mixer's, Point Color's and Calibration's own Saturation sliders are different tools and don't change.

## Where it comes from

One LightCraft contributor measured Lightroom's response on their own Fujifilm X-T4 raws and on synthetic colour charts,
and wrote it down as a behaviour specification. This code was written from that specification alone, kept apart from the
measuring as [clean-room.md](https://github.com/storytold/craft-contrib/blob/main/standards/clean-room.md) asks. The rule
has no fitted constants.

## Limits

- It was measured on raws with Adobe's standard rendering. Measured camera looks take the same rule, and one of them, the
  X-T4's PROVIA, has been compared. Rendered images (JPEG, PNG, TIFF), masks and HDR take it without having been compared.
- Auto Settings, the built-in profiles and presets keep their Saturation amounts, which were chosen with the earlier
  Saturation.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-30 | minor | Process V54: Saturation in linear light (#521) |
