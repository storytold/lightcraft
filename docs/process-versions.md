# Process versions

> **Changes:** [revision history](#revision-history)

Every photo's develop settings record the **rendering process** they are interpreted by
(`DevelopSettings::process`, a `ProcessVersion` in `crates/develop/src/settings.rs`). Lightroom calls
this the process version. It lets the look of LightCraft improve (a new default tone curve, issue #146;
stronger Light sliders, issue #196) without changing a single photo someone has already edited.

| Process | What it changes |
|---|---|
| **V1** | LightCraft's rendering from before process versions existed. Frozen. |
| **V2** | Highlights and Shadows keep fine detail (issue #632): their base layer (`local::tone_base`) is the edge-aware filter of a separable median of log luminance (radius 0.15 % of the long edge, at most 24 px, `local::BASE_DETAIL`) instead of log luminance itself, so twigs, lines and texture take their surroundings' shift and keep their contrast; region edges stay sharp. CPU (`local::prepare`) and GPU prepare branch on `local::tone_base_detail` (0 = no median under V1); the base plane is cached per process (`local::BaseKey`). Renders without Highlights or Shadows (global or local) are the same as V1's. Tone map unchanged. |
| **V3** | Pixel-scale sharpening (issue #757): Radius uses the original photo’s pixels, Detail controls halo damping, and downsized sources retain a response-matched sharpening band. V1 and V2 keep texture-band sharpening exactly. The sharpen plane is keyed by radius and process and invalidated after noise-reduction changes. The Highlights/Shadows base and tone map are unchanged from V2. |
| **V4** | V3 plus calibrated global Contrast (per channel) and Blacks (per-channel/luminance mix) on raws with a camera tone curve. Whites behaves exactly as V2, both signs; its calibration is a planned follow-up. Other sources and local adjustments retain V2 operators. See [calibrated Light operators](light-v3.md). |
| **V5** | V4 plus: a raw's tone curve rolls off into white in stops instead of reaching it within about a stop of the sensor's white, so raising Exposure keeps the highlights the sensor recorded (issue #1632). **Camera curve** (the look fitted to the embedded JPEG, or a DNG's `ProfileToneCurve`; `CameraTone`): past its last knot `CameraTone::apply_rolloff` closes the gap to white by `gap / (1 + c·(2^t − 1))` at `t` stops past the knot, with `c` matching the curve's slope there and the gap halving every stop in the end (`tone::ROLLOFF_STOPS`); `ToneMap::camera_rolloff_hdr` builds the table from it. Under V1 to V4 the curve past its last knot (fitted only to camera JPEG tones below 0.85, so 1 to 3 stops below the sensor's white on most photos) closes on white exponentially in linear light: the sensor's white renders at 8-bit 246 to 254 at Exposure 0 and 254 to 255 from Exposure +1. On the 11 CC0 corpus files with a fitted look (8 Sony, 2 Nikon, 1 Fujifilm) it now renders at 239 to 250 at Exposure 0 and 247 to 253 at +1. A DNG curve that reaches white at the sensor's white renders as before. **Generic curve** (raws without a camera curve, `ToneMap::rolloff_hdr`): from half a stop below its white point (`tone::GENERIC_KNEE_STOPS`) the same shoulder takes over, with the extended Reinhard curve's value and slope at the join, where V1 to V4 clip at the white point (scene 1.18 at default settings, ¼ stop above the sensor's white). The sensor's white renders at about 235, 248 and 252 at Exposure 0, +1 and +2 (V1 to V4: 239, 255, 255; the CC0 Canon R8 file and 6 CC0 DNGs without a camera curve). Content past the old clip point, such as a clipped sky, now renders up to 15 codes below white at Exposure 0 and reaches 255 about 5 stops past the sensor's white. Below the last knot or the join, JPEGs and other display-referred sources, and the camera fit itself are unchanged; CPU and GPU share the tone LUT. |
| **V6** | V5 plus: colour noise reduction filters the linear colour differences R−Y and B−Y with the joint method (issue #815, `docs/nr-color-joint.md`): edge-aware weights from a denoised guide shared by both differences, anisotropic diffusion over scales, a brake for isolated colour specks; Y is kept exactly. V1 to V5 keep the blurred chromaticity (`local::denoise`). CPU (`local::denoise`) and GPU (`render::denoise`) branch on `local::joint_colour_nr`. Renders with Color 0 are the same as V2's. |
| **V7** | V6 plus: film grain from crystal layers ([grain.md](grain.md), `crates/pipeline/src/crystal.rs`), after Aurélien Pierre's model: resolution independent (a preview is the export's grain box-downscaled), fading out at black and white, calibrated to Lightroom Classic's strength and width at mid grey. V1 to V6 keep their two-octave value noise exactly (`finish::ValueGrain`; on the GPU `F_GRAIN_MODEL` 0); `finish::GrainModel::new` picks the model per process. Renders without grain don't depend on this. |
| **V8** | V7 plus: Highlights and Shadows take their edge-aware filter of log luminance without its fine detail (`local::detail_free`: each value clamped between its separable median at the V2 radius and the median of a 3× wider neighbourhood) instead of V2's plain median (`local::base_keeps_gaps`), so the gaps in dark lettering on a bright panel are not lifted into bright blocks (issue #3460). CPU (`local::tone_base`) and GPU (`render::tone_base`) branch on it; the base plane is keyed by process. Renders without Highlights or Shadows (global or local) are the same as V7's. |
| **V9** *(none)* | No process has this number: a saved 9 renders as V8, and Update to Current Process moves it to the latest. |
| **V10** | V8 plus: checked Bradford white-balance fallback (`craft_color_transform::cct::wb_matrix`, returning `Mat3::IDENTITY` when a source illuminant's Bradford blue cone response `s[2] <= 0.0`, `craft-libs#587`). V1 to V8 keep the legacy Bradford result for saved edits (`local::wb_matrix_for`). |
| **V11**, **V12** *(none)* | No process has 11 or 12. A photo saved with either renders as V10, and Update to Current Process moves it to the latest. |
| **V13** | V10 plus: global Shadows eases off at large amounts (`finish::tone_slider`): the strength the local tone operator takes is `a / (1 + 1.33·abs(a))` for `a` = slider / 100, so the easing grows with the amount (slope 1 at 0; +10 acts at 0.88 of V6's) and ±100 acts at 0.43 of V6's. Fitted to 56 Lightroom exports of real portrait edits of Canon raws (Shadows +40 to +100), against which V6 rendered the darkest tones about 6 L* too light. Global Highlights stays linear: on the same edits V6 renders the brightest tones about 5 L* too dark, but single-slider exports show Lightroom's response to Highlights alone close to linear and dependent on the frame's content (#3923), which a fixed easing would not follow. Masks keep their linear amounts; Shadows amounts between 0 and +40 had no exports to check. CPU and GPU take the strength from `FinishParams`. Renders with Shadows at 0 are the same as V10's unless Texture is negative or the Global wheel is set. Also from V13: a negative global Texture smooths at 0.67 of V6's strength (`finish::texture_slider`; at −27, V6 left the 1–8 px detail of four full-size Lightroom exports of Canon EOS R6 edits at 0.87–0.94 of theirs, and 0.67 brings it to 0.94–1.02); and the global colour-grading wheel tints at 0.45 of the other wheels at the same saturation (`colorops::global_wheel`; V6 left photos graded Global 10 and 16 about +2 b* warmer than the exports). Positive Texture, the shadows, midtones and highlights wheels and masks are unchanged. |
| **V14** | V13 plus: Heal spots, and Remove spots with their automatic source, are pinned to the photo on the spot's edge (`spots::pinned`, [heal-pinned.md](heal-pinned.md)). The patch is the source times `e^P`, `P` the membrane fill (`lightcraft_inpaint::membrane_fill`) of the log ratio of photo to source, known only on the ring of pixels touching the spot and blurred there over the outside only (1.5 px), so the patch meets its surroundings at the edge, takes nothing from features that don't touch it, and carries the source's texture at its contrast relative to the new light. The source's fine detail (log luminance minus a 1.5 px blur) is scaled to the detail around the spot, by the ratio of medians around the spot (1.05 to 2 radii) and inside the source (0.9 radii), within 0.5 to 2×. Every spot, Clone included, reads its source at whole pixels (read between pixels, bilinear sampling halved the grain). V1 to V13 keep the source plus a Gaussian-weighted average of the difference around the spot (σ 0.6 radii) in linear light. A Heal or Remove spot whose working box holds more than `MAX_SPOT_SPAN² / 2` pixels (about 33.5 million; 8.4 million on the web) is too big for the pinned heal's working memory and gets the V13 averaged correction instead, still reading its source at whole pixels. Fill is unchanged. CPU and GPU branch on `spots::HealMethod`; the GPU renderer reads the image back for the spot stage on V14 photos with spots and keeps the rest of the render on the device. Renders without Heal, Remove or Clone spots are the same as V13's. |
| **V15** | V14 plus: brush Flow is the coverage a stroke adds per brush radius it travels, as in Lightroom Classic (#4045): each dab adds `1 − (1 − flow)^(d / r)` for a dab `d` past the previous one (the first dab counts one radius, so a click paints its flow), `masks::travel_flow`. A point a stroke passes over for a length `L` is then covered by `1 − (1 − flow)^(L / r)` however densely the dabs lie: a straight stroke's centre by 44 % at Flow 25 and 75 % at Flow 50, where Lightroom Classic measures 41 % and 76 % on a grey card. V1 to V14 add the full flow per dab (r/4 apart on a fast drag, closer on a slow one): 90 % at Flow 25 on a fast stroke, more on a slow one. CPU (`masks::brush_dabs_within`), GPU (a flow per dab in the `shape` kernel's brush data) and the live stroke (`brush_live`, the masking and Lens Blur brushes) all branch on `masks::flow_per_radius`. Renders without brush strokes, or with Flow 100 only, are the same as V14's. |
| **V16** | V15 plus: a brush stroke's edge is feathered as one dab's is. Each stroke keeps its Flow build-up (every dab that reaches a pixel adds its flow, `masks::feather_dab`) apart from its edge (the highest falloff of those dabs), and covers their product up to Density (`masks::stroke_coverage`). V1 to V15 accumulate each dab's falloff times its flow, so the soft edges of dabs r/4 apart piled up: at Feather 100 and Flow 100 a straight stroke covered 0.90 halfway out from its centre line, where one dab covers 0.50; V16 covers 0.50. Below Flow 100 the centre now builds up by Flow per radius travelled whatever the Feather (a straight stroke's 44 % at Flow 25), where V15 also weakened a soft brush's centre (25 %). CPU (`masks::rasterize_brush`), GPU (a stroke-record word in the `shape` kernel's brush data) and the live stroke (`brush_live`, the masking and Lens Blur brushes) branch on `masks::stroke_feather`. Auto Mask strokes keep V15's accumulation (their edge follows the photo's edges, not the feather). Renders without brush strokes, or with Feather 0 or Auto Mask brushes only, are the same as V15's; a saved V1 to V15 photo keeps its strokes until Update to Current Process. |
| **V17** | V16 plus: Apple ProRAW (Make `Apple` and a DNG `ProfileToneCurve`) renders its Light sliders through Lightroom Classic's fitted tone chain (`crates/pipeline/src/proraw.rs`, #613): base operator (BaselineExposure + Exposure), Highlights / Shadows on a Gaussian neighbourhood at 6.4 % of the long edge, Whites, Blacks, the 128-knot profile tone curve per channel (hue-preserving in linear ProPhoto), then Contrast adapting to the image's key. HDR keeps the chain through the midtones and lifts highlights past white (`camera_hdr_lift`). V1 to V16 keep the 32-knot camera curve on luminance; non-ProRAW photos and older offline smart previews without the curve render identically to V16. CPU and GPU share the stage tables and Highlights / Shadows curves. |
| **V18** | V17 plus: Whites, the parametric curve and the point curves as Lightroom applies them ([curve-stage.md](curve-stage.md), `crates/pipeline/src/curve_stage.rs`), measured on Camera Raw renders of synthetic grey steps; the point curves keep LightCraft's spline shape, and what was measured is how Lightroom applies them. Whites leaves the tone map (Apple ProRAW keeps Whites in V17's chain, and the stage then applies only the curves) and, with the parametric curve at Lightroom's default splits, comes from LightCraft's model fitted to those measurements (Whites reaches into the midtones; the regions are broad and add; moved splits keep the analytic model of V1 to V17); the master curve acts hue-preserving on sRGB-encoded linear ProPhoto RGB (largest and smallest channel through the curve, the middle one in proportion in linear light), then the red, green and blue curves per channel, between the calibrated Contrast and Blacks and the colour stage. V1 to V17 keep Whites in the tone map (Apple ProRAW from V17: in its own chain) and their per-channel curves on the output. CPU (`finish::finish_with`) and GPU (`finish.wgsl::curve_stage`) share the curve tables built from the model. With Whites, the parametric curve and the point curves neutral the curve stage does not run. The colour mixer, Colour Grading, Highlights, Shadows and the default base curve of the same series came after 0.23.0 had shipped V18: they start at V22. |
| **V19** | V18 plus signed RAW shadows through joint colour noise reduction (#840). White balance keeps negative samples so the filter can average both halves of the noise near black. Spot removal preserves the sign and pinned healing uses a generalized log scaled to the frame’s noise at the level where the signal equals its noise (without a measurement, the unsigned log of V1 to V18, clamped at black), and never goes below the darkest sample of the photo or source in the box. Luminance noise reduction takes its guide from the pixel clamped to black and leaves a pixel whose signed luminance is at or below zero unscaled (on nonnegative pixels it is V18's filter). CPU and GPU clamp after filtering, before lens blur. Without joint RAW colour noise reduction the clamp stays at white balance. |
| **V20**, **V21** *(none)* | No process has 20 or 21. A photo saved with either renders as V19, and Update to Current Process moves it to the latest. |
| **V22** | V19 plus: Exposure on a display-referred source (a JPEG, PNG or TIFF) follows its gain up to 50 % (73 % in sRGB) of white and then compresses what it lifts past white along an extended Reinhard shoulder that puts the source's white on white, instead of clipping it. A pixel already above white (a channel a warm white balance lifted past 1) keeps its excess, grown by the gain as a plain Exposure would, so raising Exposure never darkens a pixel and the order above white is kept; a tiny Exposure renders like none (`finish::expose`, issue #4586). Per pixel on its largest channel, so hue and saturation are kept. The compression comes after Dehaze, which works on the plain gain like its airlight, so Dehaze doesn't turn raising Exposure into darkening (the factor `finish::exposure_scale` is read off the plain-gain pixel before Moiré, Defringe and Dehaze and multiplied in after Dehaze in `finish::adjust_scene_pixel`; `finish::compress_exposed` applies it for the local Exposure). CPU and GPU (`finish.wgsl::exposure_scale`) share the curve. Moiré, Defringe and Dehaze act on the plain gain's pixel as in V19, so the source's white lands on white also with Dehaze on, as long as the airlight is white; with a darker airlight Dehaze lifts white a little above 1, and nothing gets darker. A negative Dehaze adds its haze after the compression instead, towards the airlight compressed the same way: the factor read before it is larger for a darker pixel, and applied after the haze brought two tones close it would swap them. Exposure's local brushes and masks take the same shoulder on their own gain. Every non-raw SDR source takes it (a floating-point TIFF's values past white keep the above-white rule). Raws keep their tone curve's roll-off (V5), darkening stays a plain gain, and HDR renders with headroom (a peak above 1) are unchanged; an HDR render with 0 EV of headroom has SDR range and takes the shoulder. Also from V22, the rest of V18's series, which 0.23.0 did not have (#7576; V18 and V19 rendered with it in 0.24.0): The colour mixer follows LightCraft's model fitted to Camera Raw's measured response on synthetic OkLCh charts ([mixer-stage.md](mixer-stage.md), `crates/pipeline/src/mixer_stage.rs`): per band and slider the hue shift, chroma change and lightness change by input hue, chroma and lightness, applied before Whites and the tone curves; V1 to V19 keep their mixer model (`ColorOps::mixer`): up to V17 after Whites (in the tone map) and before the output curves, on V18 and V19 after the curve stage, which applies Whites and the curves. Colour Grading follows LightCraft's model fitted to Camera Raw's measured response ([grading-stage.md](grading-stage.md), `crates/pipeline/src/grading_stage.rs`): per wheel a tint by hue and saturation, a lightness profile by Blending and Balance, a damping for colours already leaning the tint's way, and Luminance as a lightness change; V1 to V19 keep their grading (`ColorOps::grading`, with V13's Global wheel). A raw whose camera profile has no tone curve of its own (a DCP without `ProfileToneCurve`, such as Adobe Standard) gets a default base curve, LightCraft's model fitted to a synthetic chart measured on Camera Raw, applied hue preserving on linear ProPhoto channels and shifted by the camera's measured exposure offset ([default-tone.md](default-tone.md), `crates/pipeline/src/default_tone.rs`); V1 to V19 keep the photo's own tone (the file's curve or the one fitted to its camera JPEG), scaled by luminance (V18 and V19 take the default curve too for a DNG whose fit was discarded, as its preview shows embedded edits: `SourceInfo::fit_discarded`), and Apple ProRAW keeps V17's chain. Highlights acts relative to the frame's tonal range (the base layer's 2nd to 99th percentile, from a 384 px render of the whole frame): stronger and reaching further down on a wide range ([hs-range.md](hs-range.md), `crates/pipeline/src/hs_range.rs`); global Shadows takes its amount linearly again, without V13's easing (`finish::tone_slider`: on this base curve the easing left Shadows +50 and +100 too weak, 4.75 against 3.27 tone error on held-out photos), and Apple ProRAW keeps its chain's Highlights. |
| **V23** | V22 plus: a raw rendered through an imported camera profile (a `.dcp`) with a tone curve of its own (`ProfileToneCurve`, such as Adobe's Camera Standard profiles) takes that curve hue preserving on linear ProPhoto channels, as Adobe applies it (DNG SDK `RefBaselineRGBTone`): the largest and smallest channel through the curve, the middle one keeping its place between them (`default_tone::rgb_tone`, as V22's default curve; `SourceInfo::camera_tone_rgb`, issue #5147). Under an S-shaped curve this spreads a saturated colour's channels apart, where a luminance curve keeps their ratios: flash-lit red fruit through the Panasonic DC-ZS70's Camera Standard profile rendered about 13 C* duller than Camera Raw on luminance. V1 to V22 keep the curve on luminance. CPU (`finish::luminance_tone`) and GPU (`finish.wgsl::rgb_tone`) share the rule through `FinishParams::rgb_tone`. Raws without an imported profile, DNGs with their own curve, Apple ProRAW and fitted camera looks render as on V22. |
| **V24** | V23 plus: the vignette's Paint style is a flat paint of its own instead of rendering as Color (issue #905, `finish::PAINT_LEVEL`). Darkening blends the corner toward a fixed paint level of 0.08 of white instead of scaling it toward black, so the black point lifts and contrast and saturation fall; lightening blends toward 0.92 and never pulls a pixel down, so anything brighter (HDR included) is left alone. Color and Highlight are unchanged. CPU (`finish::finish_with`) and GPU (`finish.wgsl`, `VIG_STYLE` 2) branch on `Vig::paint_flat`; V1 to V23 render Paint like Color. |
| **V25** *(none)* | No process has this number: a saved 25 renders as V24, and Update to Current Process moves it to the latest. |
| **V26** | V24 plus bounded Bradford white balance at extreme tint (issue #5615). The fallback limits the requested and as-shot whites toward their untinted whites before a cone response approaches zero, avoiding the near-black render and abrupt jump at low Temperature and high positive Tint. CPU and GPU use the same matrix from `local::wb_matrix_for`. Camera-space rebalancing still takes precedence when available. V1 to V24 keep their earlier white-balance matrices. |
| **V27** *(none)* | No process has this number: a saved 27 renders as V26, and Update to Current Process moves it to the latest. |
| **V28** | V26 plus: the camera look's chroma is bounded along each colour ray, so no channel falls as scene brightness rises, after the gamut map into any destination containing sRGB (#3865). Details below. |
| **V29** *(none)* | Reserved by open pull request #5563. A photo saved with 29 renders as V28. |
| **V30** | V28 with a gentler Dehaze slider. Positive values protect shadows near bright edges. Negative values add haze without lifting pure black (#1237). |
| **V31** | V30 plus even global Blacks steps on raws (#1371). Global Blacks on a raw outside the ProRAW chain, with its own camera curve, the fitted default curve (V22) or the generic curve, is one operator after the tone map and Contrast, before the curve stage's Whites (`light_v3::linear_blacks`): V4's fitted Blacks displacements, scaled in proportion to the slider directly in sRGB-encoded ProPhoto instead of through the fitted amount law, so each quarter of travel moves the shadows by about the same step. Negative drops are capped at 0.16 before scaling, with the same drop at the first two knots, so the black point advances by about ten 8-bit levels per quarter. On the generic curve Blacks leaves the tone map (`finish::base_tone`); Contrast stays where it was on every curve. CPU and GPU share the table through `FinishParams::light`. Masked Blacks, rendered images and the ProRAW chain render as on V30. |
| **V37** | V31 plus luminance-weighted local colour smoothing (#2866). Local Moiré and positive local Noise blur each pixel's chromaticity `rgb / Y` weighted by its luminance over the luminance around it (a blur at an eighth of the chromaticity blur's radius, `local::chroma_plane`), so a flat area keeps its average colour: in noisy shadows the darkest pixels, whose `rgb / Y` is mostly noise, no longer tint a mask. On made-up dark patches with shot and read noise the shift at Moiré +100 drops from up to 6.5 to 1.4 ΔE. Across an edge both sides still weigh about alike; for a band as wide as that luminance blur the darker side takes up to about a fifth more of the brighter side's colour and the brighter side less of the darker's. The weighting is on where that luminance blur covers at least a pixel: the chromaticity blur's radius is 0.004 of the whole frame's long edge at the render's scale, so a render keeps V31's plain average (CPU and GPU alike) when the uncropped frame at that scale is under about 1 160 px on its long edge. For an uncropped render that is its own long edge; a crop renders at a larger scale than its size suggests (an 800 px render of a centred crop half the frame's width has a scale of 1 600 px and is weighted). CPU (`local::chroma_plane`) and GPU (`map.wgsl::chroma_weigh_k`, `chroma_weight_k`, `chroma_unweigh_k`) match. Photos without local Moiré or positive local Noise render as on V31. 32 to 36 name no process in this build and render as V31. |
| **V38** to **V40** *(none)* | Claimed by open pull requests. A photo saved with one renders as V37. |
| **V41** | V37 plus Vibrance on a raw by a rule measured against Lightroom (#521, [vibrance-stage.md](vibrance-stage.md), `crates/pipeline/src/vibrance_stage.rs`): a stage on linear ProPhoto RGB right before the tone curve, on every raw tone curve. Above 0 muted colours gain most and skin hues least; below 0 colours lose saturation and get darker in the middle tones. V1 to V37 scale OkLCh chroma after the tone map. Apple ProRAW's tone chain, black & white, a raw with a measured camera look selected that fits its camera, and JPEGs and other rendered images keep that Vibrance. Saturation is unchanged. CPU (`VibranceStage::apply`) and GPU (`finish.wgsl::vibrance_stage`) match. Photos with Vibrance at 0 render as on V37. Open pull requests claim 42 (#6877) and 43 (#6879). |
| **V42** to **V47** *(none)* | Claimed by open pull requests. A photo saved with one renders as V41. |
| **V48** | V41 plus blended mask colours (#4522). CPU and GPU add the OkLab hue shifts, weighted by each mask’s coverage and colour strength, and cap the resulting magnitude at the strongest individual shift at that pixel. This keeps the first colour continuous where a feathered mask starts to overlap it. A single overlay retains its strength at any Amount. V1 to V41 keep using the last colour overlay that reaches the pixel. |
| **V49** | V48 plus the Sony α7CR's exposure offset (+0.35 stops) on the default base curve (#523): an ILCE-7CR raw in the camera's own format, rendered through an imported camera profile without a tone curve, starts about as bright as in Lightroom (`default_tone::camera_ev_later`, [default-tone.md](default-tone.md)). The offset is a separate source fact (`SourceInfo::default_tone_later`), so V18 to V48 never read it. DNGs, other cameras and photos on another base tone render as on V48. |
| **V50** | V49, with global Blacks below 0 on rendered (non-raw) photos (JPEG, TIFF, PNG and the like) moving the black point (#7268). Blacks leaves the display tone map for V4's fitted Blacks operator, applied after it to the largest and smallest ProPhoto channel; the middle one keeps its place between them, so hues hold where a channel reaches black (per channel, dark orange turned red) ([light-v3.md](light-v3.md#rendered-photos-from-v50)). Blacks above 0, Contrast, local Blacks and every raw render as under V49. |
| **V51** *(none)* | A photo saved with this number renders as V50. |
| **V52** | V50 plus saturated highlights that keep their colour (#5368). A colour whose brightest channel passes the display peak (SDR white, or the HDR peak) was desaturated towards its luminance, so bright reds and oranges went salmon. Now a saturated one keeps more of its saturation by giving up some luminance: at first it is simply scaled down to the peak, then the loss levels off. In the tone step (the camera look's chroma included) it keeps its OkLab hue (blues keep V48's hue, as a constant OkLab hue turns violet-blue light azure) and gives up at most 30% of its luminance, less as its tone-mapped luminance goes from 0.7 of the peak to the peak, so very bright lights still go to white. The output and soft-proof maps give up at most 30% and have no fade by luminance, so a bright yellow inside the gamut is not whitened. All of this applies fully from a saturation `(max − min) / max` of 0.9 and not at all up to 0.5 (a camera look's chroma path reads the scene colour's saturation), so pale skies roll off to white as before. `.cube` LUTs follow the output map. Negative channels come in towards luminance as before, and the gamut warnings mark the same colours. Apple ProRAW's tone chain keeps V48's maps. CPU (`finish::fit_peak`, `finish::fit_peak_hue`) and GPU (the same names in `finish.wgsl`) match. |
| **V53** | V52 plus a [converted negative](convert-negative.md) that keeps its range for the Edit panel. (1) Tones above the positive's white leave the conversion as linear values above 1, up to 4 stops, instead of white (`lightcraft_film::Converter::with_headroom`): the tone curve goes on at the slope it has at white, one slope for the three channels, steepening toward half a stop per stop where it ends flatter. Nothing below black is kept. (2) Dynamic Range is worked out from the measurement until one is set (`Analysis::automatic_range`), where it was 3 stops; a density range past what film has (`FILM_DENSITY`) keeps 3. (3) The Standard preset's tone profile is Film, `0.18·(v/0.18)^1.15`, where it was Lab Standard; the film stocks and Monochrome keep theirs. (4) In SDR the tone map no longer clips the photo at white: past 0.88 of white the largest channel rolls off toward it and the other two keep their ratio (`finish::ROLLOFF_KNEE`). An HDR render keeps the tones up to its peak and has no roll-off, and a raw keeps the roll-off of its own tone curve. CPU and GPU share the parameters. Photos without a conversion render like V52. |
| **V54** to **V57** *(none)* | Claimed by open pull requests. A photo saved with one renders as V53. |
| **V58** (the latest) | V53 plus: Dehaze, on the photo and in masks, judges the haze at a pixel by the light around it (#2369). Details below. |

### V58 — Dehaze from the light around a pixel

V30 measures the darkest channel of each small patch against one light colour for the whole frame, and eases the slider in, so the
first half of its travel removes little haze.

V58 (`crates/pipeline/src/haze_around.rs`) compares three levels in linear light: the pixel's own, the darkest light close by, and
the average light of the wider area. A dark spot close by means there is little haze there, however light the pixel is.

- **Raising** subtracts the haze, mostly from every channel alike, and stretches what is left. A pixel never loses more than 1.1
  times its darkest channel, so dark things beside a bright sky keep their detail.
- **Lowering** adds the same haze, in proportion to the pixel's own light: black stays black and the tones stay in order.
- **Edges** end the light close by (a morphological opening, then a guided filter), so a bright sky shows no rim beside a dark branch.
- The light comes from the same whole-frame proxy as V30's map, so a thumbnail, a zoomed window and an export of one photo share it, on
  the CPU and the GPU.
- Everything is relative to the photo's own light, so Dehaze looks the same after a change of Exposure on a raw.
- The stretch goes by the frame's white, or by a pixel's own light where that is brighter, so a small bright area in a dark frame keeps its
  detail. The frame's white is taken from its lit pixels only.

The model of haze, and the darkest light close by as its measure, are those of He, Sun and Tang (CVPR 2009). How the three levels
combine and the constants are LightCraft's own, tuned against single-slider measurements of Lightroom 10.1 (not Classic) recorded
in a behaviour specification. The measurements are not in this repository.

Limits:

- A bright, even area without haze looks like haze, so raising Dehaze darkens skies and plain surfaces more than V30 does: a frame of
  one flat grey loses 0.19 EV at +50, where V30 leaves it alone.
- The constants were tuned on one camera's raws.

Photos saved through V53 keep their Dehaze until you choose **Update to Current Process** or reset the photo. With Dehaze at zero
globally and in every mask, V58 renders like V53.

### V30 — Dehaze

The renderer estimates the colour of the scattered light from the whole frame, excluding the brightest
highlights. A flat or nearly flat bright area stays in the estimate when less than a tenth of the frame
is darker than it. The renderer then looks for the darkest channel in each small patch and uses a guided
filter to keep the estimate aligned with edges. Previews, zoom windows and exports sample this map in
whole-frame coordinates.

Positive Dehaze limits the light it subtracts by the colour of the pixel itself and restores part of the
lost midtone brightness. Negative Dehaze blends toward the estimated light after exposure compression.
The blend depends on the amount of haze and fades to zero in black shadows. Global and masked Dehaze
add together before the slider response is applied.

Photos saved through V28 keep the earlier blur and slider response until you choose **Update to Current
Process** or reset the photo. With Dehaze at zero globally and in every mask, V30 renders like V28.

This combines Andrew Frahn's [slider response and shadow protection](https://github.com/storytold/lightcraft/pull/1283)
with Matthew James Sivak's [guided haze map, colour recovery and measurement tools](https://github.com/storytold/lightcraft/pull/1286).

### V28 — camera chroma along a colour ray

V28 is V26 with a change to the camera look. It keeps V18's tone curve and the eight chroma scales stored with the look, and changes how
the CPU and GPU read those scales, so it also works with an offline smart preview. V1 through V26 keep the original interpolation. The new
reading applies only when a camera chroma correction is present; a curve of all ones takes the original path. Where the tone applies
per channel (V22's fitted default curve, V23's imported profile curve) the original path applies too.

On a fixed scene RGB ray, let `o` be display luminance, `P` the peak and `r = RGB/Y − 1`. The older operator returns `o + r q(o)` with
`q(o) = o k(o)` for the linearly interpolated scale `k`. Where the embedded preview has little highlight data the fit shrinks
independently towards one, so a sudden recovery of saturation can darken a channel below luminance, and a steep loss can darken one above
it (#3865).

**Guarantee:** after the final gamut map into any destination that contains sRGB, no channel falls as scene brightness rises along a ray
(with a nondecreasing tone map, up to floating-point rounding).

The bound is taken against linear sRGB, whatever the destination, so the same colour renders alike in every output space and on every
display. With `s` the ray in linear sRGB, `R = 1/max(−s)` and `F = 1/max(s)`:

- Rising: while the colour is inside sRGB's lower boundary (`k ≤ R`), `q' ≤ R`. Outside it, `k` does not rise.
- Falling: while it is inside sRGB's top (`q/(P−o) ≤ F`), `q' ≥ −F`. Outside it, `q/(P−o)` does not fall.

V28 takes the greatest `q` at or below the fit that satisfies both, then applies V26's highlight roll on the working channels. It adds no
black floor and does not clip to the destination gamut: colours a destination cannot hold reach the gamut map out of range, so soft-proof
warnings still see them. `finish::monotone_chroma` has the per-pixel search; rays whose limits allow the fit's steepest rise and fall
skip it.

Limits:

- A display smaller than sRGB can still show a channel falling.
- Later edits (curves, grading, colour tools) can reorder channels.
- V41's Vibrance comes before the tone map and depends on brightness, so a colour that brightens no longer reaches the
  tone map along a straight ray: with Vibrance above 0 a channel can fall slightly.
- Wide-gamut outputs move further from V26 than their own gamut would require, since the bound follows sRGB.

## The rule

**A change that alters how existing settings render ships as a new process. V1 is frozen.**

- A deliberate change of look (tone model, slider response, default curve, how a stage interprets a
  value) goes into a new process. Photos stay on the process they have until someone runs Update to
  Current Process (or Reset).
- Bug fixes that make output correct where it was broken (a crash, NaN or black output, a decoder
  error, CPU and GPU disagreeing) are not looks and can land in place, as before.
- Changes to how a file is decoded or which camera colour it gets change the source, not how settings
  are interpreted; the process doesn't reach that stage today.

**Sony A7 IV, A7R V and A7C II lossless M/S ARWs** (#4078) now use the white balance the camera applied to the
samples as the starting point for Kelvin edits. The decoder previously reported a white outside the
slider range. This source correction applies to every process. Saved Custom Kelvin targets keep their
temperature and tint, so edits made to compensate for the old colour cast can look different on reopening.

**Neutral display tone map** (JPEG, PNG and other display-referred sources with Contrast, Whites and
Blacks at 0) is the identity up to white: the SDR shoulder no longer pulls 1.0 down to 0.9875 (8-bit
255 to 254, issue #1945). It landed in place as a bug fix, since the tone map promised identity at
neutral settings; edited curves keep the shoulder and their V1 look.

**AI mask edges** (Object and Describe selections stored as a model's grid) follow the photo's edges
when they are enlarged to the output (issue #3272): the plain enlargement spilled 1–2 px onto the
background, which a raised Exposure turned into a bright outline around the subject in previews and
exports. Existing AI masks become 1–2 px tighter at a subject's edges, on every process; their
inside, their outside and edges without contrast in the photo are unchanged. It landed in place as
a bug fix: the outline is output that isn't in the photo nor in the edit, not a look anyone chose.

**A mask whose first component is Intersect** starts from that component, on the CPU and the GPU
(issue #1889). It used to start from nothing, so alone it selected nothing, with a later Add it gave
only what was added, and with the mask's Invert it gave the whole photo. Such masks now include the
first component, on every process. It landed in place as a bug fix: intersecting with nothing is not
a look anyone chose.

**A straight point curve with its ends moved in** along the diagonal, from (0.2, 0.2) to (0.8, 0.8) say,
is applied: tones below its black point are lifted to it and tones above its white point are held at it,
as the curve is drawn. It used to be taken for a linear curve and skipped. Photos with such a curve show
it now, on every process. It landed in place as a bug fix: the edit was there and had no effect.

**Lettering under Highlights and Shadows** (V8) no longer grows blocks of the wrong tone. V2's base
is the edge-aware filter of a separable median alone. Dark lettering on a bright panel (a bus
number, a sign) has strokes and gaps about as wide as the median's radius, so each row and column
window was close to half letter and half panel, and the median picked one tone or the other in
rectangles: it filled the gaps between the letters and their counters with the letters' tone.
Shadows then lifted those patches of panel by over 1 EV, into bright blocks beside the letters. From V8 each
value moves toward that median only as far as the median of a 3× wider neighbourhood agrees
(`local::detail_free`). A twig against a wall has both medians on the wall's side and takes its tone,
as before (#632); the gap between two strokes sits in a wider neighbourhood that is mostly panel, the
two medians disagree, and the gap keeps its own tone. The letters themselves count as fine dark detail
on the panel and keep their contrast, as twigs do. V8 differs from V7 under Highlights or Shadows only in detail
about as fine as the radius, mostly where it is packed closely (lettering, grilles). V2 to V7
are released and keep the blocks (`tests_legacy` locks V1 and V2); Update to Current Process moves a photo past them.

## Adding a process

1. Add a variant to `Process` (`V2`), append it to `Process::ALL` (oldest first), give it its number in
   `Process::version` and make it `Process::LATEST`.
2. The compiler then points at every `match` on `Process`. The base tone map is chosen in one place,
   `lightcraft_pipeline::finish::base_tone` (both the CPU and the GPU renderer take it from there): give
   V2 its own arm and leave V1's alone. A process that changes another stage branches there the same
   way, on `s.process.process()`; if that stage is cached (`Plan::lin_key`, the planes in `local.rs`),
   add the process to its key.
3. Keep `settings_saved_before_process_versions_load_as_v1` (`crates/develop/src/tests_process.rs`)
   passing: settings saved without the field must stay V1, not become the new latest. That is the
   field's `#[serde(default = "ProcessVersion::legacy")]`; the struct-level `Default` gives new
   settings the latest instead.
4. Render a few procedural scenes on both processes and compare, and update `docs/parity-checklist.md`.

## What gets which process

| | Process |
|---|---|
| A newly imported, merged or Lightroom-imported photo | the latest |
| Settings saved without the field (catalogs and their snapshots, versions and history, `lc:settings` in XMP sidecars, browser libraries: everything from before process versions), or with a damaged value | V1 |
| Reset (`develop.reset`) | the latest |
| Reset of a section or a slider | unchanged |
| Update to Current Process (`develop.updateProcess`) | the latest, for photos on an older one; one undo step. The menu item follows the selection; a call with `ids` / `id` acts on those photos whatever is selected |
| Virtual copy, duplicate | the source's |
| Copy / paste / sync / Auto Sync / presets | unchanged (see below) |
| `crs:` edits (XMP from other raw developers, Lightroom catalogs, imported presets) | unchanged; a new photo has the latest |
| Restoring a version or history step | the one it had |

**Copy, paste, sync and presets** never carry the process: it is in no settings group, so the photos
they change keep their own and interpret the pasted values with it. (Lightroom offers the process
version as a separate checkbox when syncing; LightCraft's groups are coarser and keep it out.) Partial
settings JSON that names `process` itself (`develop.merge`, a hand-written preset) sets it.

**Lightroom edits** are re-interpreted by LightCraft's mapper (`crates/engine/src/crs.rs`), which is
written against the current rendering. `crs:ProcessVersion` numbers Adobe's renderer, not ours, and is
ignored; a photo imported with Lightroom edits is on LightCraft's latest process, and an existing
LightCraft photo that receives them keeps its own.

**A number above this build's latest** (a library or sidecar written by a newer LightCraft) loads, is
kept when saved, and renders with the newest process this build has. Update to Current Process never
moves a photo to an older process; Reset does move it to this build's latest.

**A damaged value** (anything but a whole number from 0 to 2^32 - 1; `2.0` counts as 2) reads as V1,
like a missing field, and costs nothing else: the rest of the settings load from the catalog, a
snapshot, the op log or an `lc:settings` sidecar as usual. The damaged value isn't kept: the photo is
saved as V1.

## Storage

The process is saved as `"process": <number>` in the settings JSON, except V1, which is left out.
Settings made before process versions existed are therefore saved exactly as before, and their
preview-cache keys (`DevelopSettings::hash64`) don't change. `develop.get` (MCP `get_develop`) always
states the process.

From process V3 on, persistent thumbnail, view-render and variant keys also include the
resolved rendering process. A future number can keep the same settings hash across builds
while resolving to different operators, so those keys must differ. V1 and V2 omit this
extra field and retain their existing cached renders. No cache-version bump is needed.

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-27 | minor | V58: Dehaze judges the haze at a pixel by the light around it (#2369). V1 to V53 keep theirs; 54 to 57 name no process and render as V53. |
| 2026-12-31 | minor | V18 and V19 render as in 0.23.0, which shipped them, again: the measured colour mixer and Colour Grading, Highlights by the frame's range, linear Shadows and the default base curve start at V22 (#7576). |
| 2026-12-30 | minor | V52: a saturated colour past the display peak keeps its hue and more of its saturation, giving up at most 30% of its luminance in each of the tone step and the output map, so bright reds and oranges no longer go salmon (#5368). V1 to V50 and Apple ProRAW keep desaturating towards luminance. Process 51 renders as V50. |
| 2026-12-30 | minor | V50: Blacks below 0 on rendered photos moves the black point (#7268). V1 to V49 keep their Blacks. |
| 2026-12-30 | minor | V49: the Sony α7CR's exposure offset on the default base curve (#523). V18 to V48 render without it; 42 to 47 name no process and render as V41. |
| 2026-12-29 | minor | V48 blends overlapping mask colours with a cap at the strongest individual shift (#4522). V1 to V41 keep their mask colours. |
| 2026-12-30 | minor | V53: a converted negative keeps its tones above white, has an automatic Dynamic Range, the Film tone profile for Standard and a roll-off into white. V1 to V52 keep their conversion. |
| 2026-12-27 | minor | V41: Vibrance on a raw acts on the light before the tone curve, by a rule measured against Lightroom (#521, [vibrance-stage.md](vibrance-stage.md)). V1 to V37 keep their Vibrance; 38 to 40 name no process and render as V37. |
| 2026-12-26 | minor | V37: local Moiré and positive local Noise weigh each pixel's chromaticity by its luminance, so noisy shadows in a mask keep their colour (#2866). V1 to V31 keep the plain average; 32 to 36 name no process and render as V31. |
| 2026-12-24 | minor | V31: global Blacks on raws moves the shadows in even steps (#1371), first claimed as 27. V1 to V30 keep their Blacks; 27 names no process and renders as V26. |
| 2026-12-24 | minor | V30 revises positive and negative Dehaze (#1237). Process 29 still renders as V28. |
| 2026-12-23 | minor | Document the corrected Sony M/S white balance reference for existing edits (#4078). |
| 2026-12-20 | minor | V28 keeps camera chroma monotone per channel (#3865), first claimed as 20. V1 to V26 keep the earlier interpolation; 20 and 21 render as V19, 25 as V24, 27 (#5439) as V26; 29 is reserved by #5563. |
| 2026-12-20 | minor | V26 bounds Bradford white balance at extreme tint (#5615). V25 renders as V24 in this build. |
| 2026-12-18 | minor | V24: Paint vignette is a flat paint of its own (#905). V1 to V23 render Paint like Color. |
| 2026-12-16 | minor | V23: an imported camera profile's own tone curve applies per channel in linear ProPhoto, as Adobe applies it (#5147); V1 to V22 keep it on luminance |
| 2026-12-15 | minor | V22 (20 and 21 left to open claims): Exposure on JPEG, PNG and TIFF compresses towards white instead of clipping (#4586); V1 to V19 keep theirs |
| 2026-12-11 | minor | V19 filters signed RAW shadow samples before clamping (#2598). V1 to V18 keep the earlier clamp. |
| 2026-12-03 | minor | V18: Whites and the tone curves measured against Lightroom ([curve-stage.md](curve-stage.md)); V1 to V17 keep theirs |
| 2026-12-03 | minor | V18: the colour mixer measured against Lightroom, before Whites and the tone curves ([mixer-stage.md](mixer-stage.md)); V1 to V17 keep theirs |
| 2026-12-03 | minor | V18: Colour Grading measured against Lightroom ([grading-stage.md](grading-stage.md)); V1 to V17 keep theirs |
| 2026-12-03 | minor | V18: Lightroom's default base curve for a raw whose camera profile has none ([default-tone.md](default-tone.md)); V1 to V17 keep the photo's own tone |
| 2026-12-03 | minor | V18: Highlights relative to the frame's tonal range ([hs-range.md](hs-range.md)); V1 to V17 keep theirs |
| 2026-12-03 | minor | V17: fitted Apple ProRAW tone chain (#613, #4196); V1 to V16 and non-ProRAW photos remain unchanged |
| 2026-12-02 | minor | V16: a brush stroke's edge is feathered as one dab's is; V1 to V15 keep the accumulated soft edges |
| 2026-11-24 | minor | V15: brush Flow per brush radius travelled, as in Lightroom Classic; V1 to V14 keep the flow per dab. 12 is no longer claimed |
| 2026-11-08 | minor | V8: the Highlights/Shadows base keeps the gaps in dark lettering (#3460) |
| 2026-11-07 | minor | V7: film grain from crystal layers ([grain.md](grain.md)); V1 to V6 keep their value noise |
| 2026-11-23 | minor | V13 (11 and 12 left to open claims): global Shadows eases off at large amounts, negative Texture and the global grading wheel act less, fitted to Lightroom exports; Highlights stays linear |
| 2026-11-24 | minor | V14: Heal and Remove spots pinned to the photo on the spot's edge in log space, source detail matched to the surroundings, sources read at whole pixels; 9, 11 and 12 name no process (12 claimed by #4047) |
| 2026-11-05 | minor | V5: a raw's tone curve rolls off into white in stops, so raising Exposure keeps recorded highlights (#1632) |
| 2026-10-12 | minor | Calibrated Contrast and Blacks, V2 Whites, resolved-process cache keys and number coordination |
