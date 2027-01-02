# Texture (process V57)

> **Changes:** [revision history](#revision-history)

From process V57 the Texture slider reads detail at the size it has in the photo as shot, is gentler, and hardly changes
strong edges. V1 to V53 keep the earlier Texture. The code is `crates/pipeline/src/texture.rs` and the GPU kernels in
`crates/gpu/src/wgsl/texture.wgsl`.

## What was wrong

The earlier Texture compares each place with a blur whose width is 0.18 % of the picture's long edge.

- **It depends on the photo's pixel count.** The same leaf, as many pixels across, gets little Texture in a small photo
  and a lot in a large one.
- **It is too strong.** At +100 it more than doubles the contrast of faint fine detail, noise included. V57 adds
  three quarters.
- **It draws bands beside strong edges.** A roof against the sky differs from the blur by stops for some way on both
  sides, so both change.

## The rule

`L` is the log2 of the scene's luminance after white balance and before Exposure.

```
d      = L of the pixel − L of a neighbour
own    = the sum over the neighbours of G · d / (1 + (d / 1.15)²)
         G: a Gaussian, σ = 13.8 px of the photo as shot, that adds up to 1
t      = the slider / 100, plus each mask's own Texture / 100, held to −1..1
k      = 1.345 · t / (1 + 0.72 · |t|)    raising
         1.015 · t / (1 + 0.522 · |t|)   lowering
gain   = k · own     stops
```

The gain multiplies all three channels, so colours keep their hue and saturation up to the tone curve. It is added to
the other local tone in the same place as the earlier Texture.

- **Edges.** For faint detail `own` is the difference from a blur. A neighbour 1.15 stops away counts for half of its
  difference, and one 4 stops away for less than a tenth. So a strong edge changes what is beside it by a quarter of a
  stop at most, and a clipped black area by next to nothing.
- **The reach.** A render `n` px along the photo's long edge, of a photo shot with `N` px, takes `13.8 · n / N` px. A
  preview, a zoomed view and an export of any size therefore treat a photo's detail alike, as far as it can still be
  seen at that size. A photo opened at a reduced size counts with the size it was shot at (`SourceInfo::native_long`).
- **Local Noise and Defringe** still read the earlier, finer band, and render as on V53.

## How it is worked out

Comparing every pixel with every neighbour would take thousands of steps a pixel. `own` depends on where a pixel is and
on how bright it is, and changes slowly with both. So it is worked out for 80 levels of brightness, a quarter of a stop
apart from 12 stops below middle grey to 7.75 above. For each level the picture is compared with that one brightness,
added up into cells of up to σ / 2 px a side, 64 px at most, and blurred there. A pixel then reads between its two
nearest levels and four nearest cells. The result is within 0.012 stops of the full sum (the test
`the_quick_sum_is_the_sum_over_every_neighbour`). It does not depend on the slider, so it is kept while the slider
moves. A crop a hair wide, shown to fit, would ask for a reach of millions of pixels: it is held to twice the picture's
long side, and to 4096 px. A crop that asks for more, such as one under 14 px wide exported 4096 px wide, therefore gets
a shorter reach than the rule's. The processor works out only the levels a picture has; the graphics card works out all of them.

## Where the numbers come from

The rule and its numbers were tuned against single-slider measurements of Lightroom 10.1 (not Classic) recorded in
a behaviour specification, on one camera's raws. The measurements are not in this repository.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-28 | major | First version |
