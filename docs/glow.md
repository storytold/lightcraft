# Glow

Effects > Glow adds non-destructive light scattering. Raise Glow above zero to enable the
style selector and advanced controls. Double-click a slider to reset it, or reset Effects.

- **Bloom** diffuses extracted highlights into their surroundings.
- **Diffusion** blends a broad scatter from midtones and highlights into the photo. It lowers local
  contrast for a soft-focus look while retaining fine detail and limiting spill into deep shadows.
- **Halation** adds a narrow, warm fringe on the dark side of strong highlight edges. Bright cores
  and weak transitions receive little tint.
- **Motion** trails highlight light in one direction.
- **Streak** trails it in opposite directions along the same axis.

The Glow slider (0–100) controls strength. Range (0–100) broadens the contributing tones from bright
highlights towards midtones. Spread controls the radius relative to the image's long edge.
Halation stays concentrated on bright sources as Range increases. Warmth (−100–100) changes the
scattered light's red/blue balance. Motion and Streak additionally expose Direction
(−180–180°, 0° horizontal, 90° downwards) and Softness (0–100).

The implementation is original Rust code with its own kernels and response curves.

## Rendering and storage

`effects.glow` is saved with develop settings, history, presets, copy/paste, versions and the
LightCraft payload in sidecars. Styles serialize as `bloom`, `diffusion`, `halation`, `motion`,
`streak`. Numeric controls use `effects.glow.amount`, `.range`, `.spread`, `.warmth`, `.direction`,
`.softness` through `develop.set`; use `develop.merge` for the style.

Glow runs after denoise/Lens Blur and before tone mapping on linear Rec.2020 radiance. Highlights
are extracted before Exposure, so Range selects tones of the scene, and an Exposure edit scales the
scattered light with the image. Its cached field is reused unless a Lens Blur mask or focus mask reads
Exposure. Glow preserves HDR headroom and supports every output depth. Amount zero and the Effects eye off bypass the operator. Default Glow settings are omitted
from serialized settings, preserving old settings hashes. Reset/copy uses explicit defaults.
The Glow light key (`glow::key`) covers the Glow settings.

A grid with at most 768 pixels per edge area-averages extracted radiance so small lamps survive
reduction. Fractional box radii approximate Gaussian scattering without slider dead zones.
Bloom, Motion and Streak reduce the incoming scatter on bright, saturated colours using the linear
sRGB peak and channel range. Diffusion limits strong spill into darker pixels and uses the covered
area in the blur to keep frame edges from darkening, including on reduced proxies.
Halation combines a concentrated inner scatter with a softer tail. Its response limits
light from weak and very bright sources, and reduces the contribution on brighter pixels.
A causal exponential filter follows the selected angle for Motion. Streak averages the forward
and reverse filters and uses 90% of their averaged energy. Each directional pass is linear in the
grid size, without repeated point stamps or edge replication. Scattering reads zero radiance
outside the frame.
A peak-aware perceptual highlight knee retains saturated emitters. Glow runs on the CPU only: the GPU renderer performs a readback and
upload when Glow is enabled. Zoom-window renders of frames up to 2.5 MP
render the whole frame and crop it (exact). A window of a larger frame adds the light field of the
whole frame instead: the field is cached by source revision (or the complete pixel content for a
borrowed image), source metadata including mattes, and the upstream stages. Windows at the same scale reuse it
(`pipeline::glow_field`). Its seed is thresholded on the frame's full-resolution radiance, read in 1024 px
tiles through every stage before Glow (white balance, tone, defringe, spot removal, the whole frame's red-eye
corrections, noise reduction with the whole frame's colour-noise model, lens blur). Each tile is processed on a
copy grown by what noise reduction and lens blur read, then only its own pixels are averaged into the equal-area
cells of Glow's grid of at most 768 px per edge, so every pixel counts once and an isolated 1-2 px lamp keeps its halo as in a
whole-frame render. The first window of a large frame therefore reads all of its pixels
once; later windows reuse the cached field. All windows share one field, so tiles never seam; measured against
the same crop of the full render the 8-bit difference is at most 3 levels (bright lamps and a 2 px lamp on a
2.8 MP frame).

Fit previews and resized exports extract highlights at the resolution of the supplied source
before averaging them into the output light grid. Empty canvas outside the warped photo neither emits nor
receives light. When an export preserves transparency, Glow weights the light from each pixel
by its opacity after retouching. Fully transparent pixels contribute no light. Flattened renders
use a separate light field.

Color Range point and area picks normally sample the image after Glow. A mask that controls
Lens Blur samples the image before its blur pass, when that mask is evaluated.

Batches hold at most 4.2 MP of reads in total, including margins and complete spot source patches.
When one read exceeds that budget, a spot source is too far to tile, or Lens Blur emits a pass, the light field comes
from the whole frame at once, reduced to 4.2 MP when it is larger. This fallback can soften
glow from highlights smaller than a reduced pixel.

Limitations: global effect only; no local-mask Glow, no Adobe `crs:Glow*` interoperability, and no
measured equivalence with other products or interactive-performance guarantee. The first window
of a large frame cannot be cancelled while its light field is computed. Large previews may take
longer with directional styles. Existing source files remain untouched.

Tests cover identity/disabled behavior, light spread, halo color and localization, soft-focus
contrast, directional symmetry, Range/Warmth/Direction, cache invalidation, deep export, window
cropping and settings persistence.
