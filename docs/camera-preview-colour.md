# Sony ARW, Nikon NEF, Panasonic RW2, Fujifilm RAF, Canon CR3/CR2/CRW, Pentax PEF, Samsung SRW, Olympus ORF, Epson ERF and Minolta MRW starting look

ARW, NEF, RW2, RAF, CR3, CR2, CRW, PEF, SRW, ORF, ERF and MRW decoding supply sensor data and camera white-balance multipliers (CRW only on the D60/10D/300D; on the other CRW bodies the fitted matrix absorbs the white balance), but currently no measured camera colour matrix — with one exception: the Canon EOS D60, whose matrices we measured on a ColorChecker (`crates/raw/src/chart_table.rs`). They give a D60 CRW its colour when its JPEG look cannot be fitted, and its white balance in Kelvin (below); an accepted fit still wins. Treating camera RGB as linear sRGB produces a dark, muted default rendering. The loader now estimates a file-local starting look from that file's embedded camera JPEG, only when a usable camera matrix is absent. All output pixels still come from the RAW sensor data; there is no JPEG replacement or uniform saturation boost.

**Infrared conversions (issue #5533).** For a photo taken with a converted camera, turn on **Infrared camera look** under **Profile**. LightCraft tries the photo’s own embedded JPEG before a shared camera profile. It allows a channel to depend mostly on a different sensor channel and lets neutral colours carry a tint. The numeric and image-quality checks still apply, so the fit can still fail and use the usual fallback. The setting starts off and stays with the photo. Auto Sync leaves it alone. Undo or Reset restores the previous or import look. Rebuild the Smart Preview while the original is online to use the new look offline.

The option is available for sensor RAWs that use the per-photo fit. An imported DCP takes precedence. For automation, use `develop.infrared` with `{"enabled":true}` on the active photo, or supply `{"infrared":true}` in the JSON file passed to `lightcraft-cli render --settings`.

**Convert to DNG** skips a RAW if it or any virtual copy sharing its source uses the infrared look. DNG cannot reproduce this fit. To convert, turn off **Infrared camera look** on each affected photo first. **Copy as DNG** at import copies such a RAW as it is and says so (`notConverted` in the result of `library.import`), and **Photo Merge** refuses to merge one.

## Geometry validation scope

Historical pre-rebase validation on five private Canon PowerShot G7 X Mark II photographs showed that native fixed-mount lookup plus the gated profile/framing correspondence path reproduced the validated local correction. Four full-resolution renders removed the large pink sky regions and substantially reduced skin posterization. Four other RAWs (Sony A7 III, Canon 5D, 6D and 7D) and four JPEGs stayed pixel-identical at 1600 px; without a configured matching profile the tested G7 X II frame stayed unchanged. CPU and Metal differed by at most one 8-bit level on a full-resolution frame. The camera JPEG is a visual reference, not a colorimetric ground truth; private files are not included. Synthetic regression tests are the reproducible coverage in the repository. These observations do not establish all-camera colour correctness.

## Colour and tone are separate

A fixed sensor proxy of at most 96×96 is developed with the file's WB, black/white levels and active crop. The embedded JPEG is decoded with DCT scaling and a 128-million-pixel input limit (61 MP bodies' JPEGs, e.g. the ILCE-7RM6 full frame at 66.5 MP, exceed 64 MP; the codec checks the cap before decoding at full size, about 200 MB transient), converted through the codec's colour management, and reduced to the same size. Aspect ratios must agree within 2%. For colour fitting, near-black, clipped and nonfinite samples are excluded. Learning a colour matrix requires at least 256 paired pixels, 5% coloured samples (linear channel spread >0.05) and a nonsingular input covariance with bounded condition. An existing camera profile supplies the colour model: fitting only tone still requires 256 pairs and 5% non-monochrome samples, but permits channel spread >0.005 so dark or dull scenes can use the known colours. Any tone curve (full, partial or black-and-white look) also needs some contrast: the scene luminance of the brightest 1/32 of the pairs must be at least 1.2× that of the darkest 1/32 (`MIN_TONE_RANGE`); below that, the range check refuses the curve, which leaves only nearly uniform frames. A curve under 1.5× (the limit until issue #631) must also render the frame's bright areas, which the fit and the held-out gates leave out (camera JPEG luminance 0.85 and up), no further from the camera JPEG than the neutral fallback does (in luminance for a black-and-white JPEG): fitted to a narrow range, it extrapolates them. A hazy ILCE-7RM4 burst at 1.46 to 1.49 opened with the neutral fallback, 18 L\* darker than its camera JPEG, while the frame at 1.51 got a look at a held-out RMS of 0.013; with 1.2 they all do. Across 135 public Sony files the lowest range is 4.0, so none of them changes.

Two thirds of the usable pixels train a ridge-regularised 3×3 **chromaticity** correction (luminance-normalised RGB). This avoids trying to encode the camera's nonlinear tone curve in a matrix, which left skin grey in the earlier matrix-only estimate. Coefficients are bounded by 8. A matrix can't follow the camera's hue-dependent rendering, though: on a photo of a lime shirt among grey rocks the best matrix rendered the shirt olive (16° hue error), because the few saturated pixels have little weight against the many dull ones, and a matrix fitted to the shirt alone breaks everything else. So a **hue/saturation table** (5 values × 72 hues × 5 saturations, the DNG `ProfileHueSatMap` layout with an sRGB-encoded value axis, applied in linear ProPhoto RGB after the baseline exposure) is fitted to the residual hue shifts and saturation ratios after the matrix: Gaussian kernels around each node (2.5° hue, 0.15 saturation, 0.12 encoded value), weighted by saturation, shrunk toward identity where the photo has few samples, saturation 0 left as identity so neutrals stay neutral. The value axis matters: on a sunny waterfall scene dark yellows had to turn ~12° toward orange while brighter yellow-greens turned ~9° toward green, and one shift per hue made both worse. The table restores each pixel's luminance (the tone curve owns luminance; without that, saturation boosts darkened colours and the table lost on held-out pixels).

The JPEG's colourfulness also depends on brightness, as a camera's per-channel tone curve makes it: relative to a luminance-only curve, shadows were up to 1.4× more colourful and highlights above 0.85 luminance bleached to 0.1–0.3×, so warm sunlit rock rendered cream instead of white (+4 b* in the brightest fifth of the picture). A **chroma curve** (8 nodes over display luminance, `CameraTone::chroma`) is fitted to that ratio, including the bright pixels the colour and tone fits leave out, and applied in the finish stage right after the tone map (CPU and GPU), scaling chroma toward luminance so luminance is kept. It is kept only when it lowers the held-out error; smart previews carry it in their header, and older headers load without one.

Matrix-only and matrix + table looks are each completed (tone curve, then chroma curve) and compared on the held-out pixels in gamma-encoded display values: in linear values a slightly missed bright rock outweighed a clearly wrong dark shirt. The acceptance gates below still use linear values. Luminance is fitted separately, by quantile matching: knot *i* pairs the median of the *i*-th 1/32 of the sorted scene luminances with the median of the *i*-th 1/32 of the sorted JPEG luminances. A tone curve is monotone, so it maps each scene quantile to the same JPEG quantile; this needs no pixel-exact registration and is increasing by construction. The earlier fit (the JPEG's median per scene-luminance bin, then pooled-adjacent-violators isotonic regression) broke on lens-corrected, sharpened JPEGs of busy scenes: neighbouring bins disagreed by more than the gap between them, pooling turned them into flat steps (13 of 31 segments on a CC0 Z 6II forest shot) that rendered as posterised patches with hard edges, and regression toward the mean flattened both ends of the curve (issue #475, also #211, #454). On the 1,781 files of the CC0 archive that render, 384 of the 1,023 accepted fits had at least one flat segment (1,073 in total, up to 14 of 31); with quantile matching 1,017 of the 1,023 have none. The quantile fit is slightly worse by least squares than the conditional medians (median held-out RMS 0.0331 against 0.0330, worst +0.013), and on 7 files (compacts, bridge cameras, early Micro Four Thirds) the look cleared the acceptance gates only with the old curve. The search therefore runs once with the quantile fit (all pixels, away from edges, with and without the camera profile's colour) and, only when no look passes, once more with the earlier conditional-median fit, kept as `fit_tone_conditional`; the gates are the same, so this order alone takes no file's look away (the pooling limit below can). Those 7 files render exactly as before, and 6 of them still have flat segments (35 in total). The curve preserves black, cannot reverse, and extends beyond observed highlights with a bounded shoulder.

**A fallback curve pooled over a wide range is refused.** The conditional-median fallback is refused when one pooled block covers more than half a stop of scene luminance between its first and last knot (`MAX_POOLED_STOPS`). The ILCE-7M3 routes, the output measurements and the 431-file comparison below are historical: they were measured on the code of #3618, this change's earlier base, and were not rerun after the rebase onto the current look search, so they are not results of the current code. Over a few knots, pooling evens out noise. Over a wide range it means the JPEG's median *falls* as the scene gets brighter: the camera JPEG renders one part of the frame darker than another for the same scene luminance (vignetting, local tone), and no tone curve can follow that. The fallback then wins the gates by learning that difference as a flat curve. Three frames of an ILCE-7M3 burst (FE 55 mm F1.8 at f/1.8, DRO on, a white sheet filling the frame under tungsten light) are the example. Relative to the raw, their JPEG is about 1.4 EV darker at the frame's long edges than in its middle, and the sheet is brightest in the raw just there: the JPEG's median per scene bin fell from 0.41 to 0.30 as the scene rose from 0.21 to 0.41. The quantile look missed the improvement gate (0.74–0.75 against 0.7). The conditional-median look passed it (held-out RMS 0.071–0.078) with knots 12–31 at one level (1.0–1.3 stops) and knots 3–8 at another (0.5–0.6 stops). The render posterised the sheet into a flat grey: 10 green levels in a 500 px patch, 60 % of horizontal neighbours identical. Those frames now get no full look. The generic partial look (the only partial look when this was measured; see "A partial look in the measured colour" above) misses the same gate (0.745), so they start from the ILCE-7M3's spectral matrices: 27 levels and 30 % identical in the same patch, darker and cooler than the camera JPEG (CIEDE2000 to it 5.4 → 8.3), as the frames of that model without a camera JPEG render. On the 431 pinned raw.pixls.us files that take the per-file fit, 3 reach the fallback and 2 accepted it. One changes: the Olympus E-10 sample, whose pooled curve held its toe over 1.8 stops and 1 stop above it at two levels. Its background rendered as flat painted patches; it now gets the neutral fallback (no partial look, no spectral matrices for that body), which is smooth but much less colourful (CIEDE2000 to the camera JPEG 13.9 → 18.7, mean C\* about 23 lower). The other is a G7 X Mark III CR3 with one pooled step of 0.14 stops: it keeps its look, and the other 429 renders are byte-identical.

**Clipped sensor pixels are left out of the fit.** A raw pixel with a channel at the clip level (0.99 of white, as in highlight reconstruction) no longer records the scene's colour: a white overcast sky with the green channel clipped and red and blue still rising comes out magenta or blue through the camera matrix, while the camera JPEG shows it white. As training pairs such pixels pulled the colour matrix toward grey and made the chroma curve remove colour at their display luminance. On the CC0 Z 6II forest sample (raw.pixls.us 4160) 24% of the proxy pixels are clipped; every chroma sample above display luminance 0.36 was one of them, and the curve cut colourfulness there to 13-19% (`[1.10, 0.94, 0.69, 0.19, 0.13, 0.19, 0.89, 1.0]`); the colours of the forest were muted by the matrix as well (spread of a\*/b\* on the proxy 63% of the JPEG's before the curve, 48% after). Over the 940 accepted looks with a chroma curve, 37% of the curve's downward pull came from clipped pixels whose JPEG pixel is near neutral, 53% in the 245 curves with a node below 0.4. The proxies therefore carry a clip mask (any sensor sample a proxy pixel covers, aligned with the CR3 framing), and the look is refitted without those pixels. The search on all pixels still decides whether a photo gets a look and which attempt (tone fit, profile or own colour, all pixels or away from edges) gives it; only that attempt is refitted, and when the refit misses the gates the look on all pixels is kept, so no photo loses its look or switches attempt. A photo without a look gets one when the search without the clipped pixels finds it. Camera-profile pairs (`calibrate`) leave clipped pixels out too. On the 1,781 files of the CC0 archive that render: 1,023 looks before, 1,027 after (none lost, 4 gained); 618 renders change (all with a look), 8 keep their earlier look through the fallback; median CIEDE2000 to the camera JPEG over the changed files 3.24 -> 3.07 (worse by more than 0.5 on 3, better by more than 0.5 on 59); median colourfulness (mean C\* of the render over the camera JPEG's) 0.973 -> 0.982 over the files with a look. The rest of the chroma curve's pull is mostly misregistration (a near-neutral JPEG pixel with a matching colour within one proxy pixel: 21%); a registration-free estimate of the curve (band means of colourfulness by each image's own luminance) brought the median colourfulness ratio to 0.999 but did not lower CIEDE2000, and is not used.

**A baseline exposure stays off a fitted look.** Some formats report one (a Fujifilm RAF's `RawExposureBias`, the camera's dynamic-range exposure reduction, is +0.72 EV on every X-T50 frame tried). A look fitted to the camera JPEG already carries the brightness the camera shows, and the fit's pairs take sensor values only below a fixed ceiling, so a baseline gain on the proxy moved the ceiling down and the brightest unclipped pixels dropped out. On an X-T50 frame with a pale sky, 884 of the 1,517 proxy pixels with a JPEG luminance above 0.6 were left out of the pairs (58 %); the chroma curve kept about 0.2 of the colour at its brightest node where 0.06 matched the camera, and the sky rendered 8 b* too blue. The look fitted to the camera JPEG's colour is now fitted and rendered at unit gain (`starting_colour`). Every tone-only look keeps the file's baseline, in its fit and in its render, as does a photo with no look: a DNG's tone fitted to its own JPEG (`fit_dng_tone`, under the file's colour model), the tone of a black-and-white JPEG (`monochrome_look`) and the near-black tone fallback, both tried only when no colour look was found, and the tone an imported camera profile without a tone curve takes from the fitted look (`files::load`). That profile's render (`DcpProfile::applied_to`) adds the file's baseline, so its tone is fitted with the baseline on (`starting_colour_at_file_gain`); fitted at unit gain it met input 0.72 EV brighter than it was fitted for (0.45 stops mean error against the camera JPEG in the test, 0.01 with the baseline kept). Mean CIEDE2000 to the camera JPEG over 14 colour X-T50 frames 2.78 → 2.48 (the worst, a Velvia frame with that sky, 4.59 → 3.09).

The matrix is applied to scene-linear sensor pixels. The curve is carried in `SourceInfo` and applied in the pipeline finish stage, after exposure/WB/local edits. It is never baked into decoded luminance or clipped to JPEG precision. CPU and GPU use the same tone LUT. Contrast, whites and blacks adjust the starting look through the display-domain controls. JPEG neutral rendering and the existing DNG colour model are unchanged.

One third of the pixels are held out from both fits. The combined model must reduce linear-display squared error by at least 30% and have per-channel RMS error ≤0.10 (0.055 rejected half of the public raw.pixls.us samples tried — ILCE-6400, -6700, -7M4 — whose fits were still 1.5–3× closer to the camera JPEG than the fallback and visibly better). When the fit on all pixels fails these gates, it is tried once more, with the same gates, on the pixels away from edges (where the 3×3 neighbourhood in either proxy spans a luminance ratio above 3). Many camera JPEGs are lens-corrected while the raw is not (Sony "Distortion Comp.: Auto", compacts and kit zooms), and on a detailed scene the misaligned edges alone fail the gate although the colours agree everywhere else (issue #232). Sony's embedded lens tables now correct ILCE-7RM6 renders under Enable Lens Corrections ([Sony ARW lens corrections](sony-ilce7rm6-lens-corrections.md)), and can now also propose that resolved correction when pairing the sensor with the JPEG (subject to the independent geometry gates below). The public ILCE-7RM2 samples (raw.pixls.us, one façade shot in seven compression/correction variants, 24–70 mm at 51 mm) are up to 15 px of 1440 off their JPEG; the six with distortion correction on missed the gate at held-out RMS 0.108–0.115 and opened in the grey neutral fallback, 13 L* too dark (ΔE76 16.6–16.9 against the JPEG after registering its geometry). Away from edges they pass at 0.049–0.052 and land at ΔE 3.7–3.8 with lightness within 0.6 L*, like the variant shot with distortion correction off (0.059 on all pixels, ΔE 3.9). The corpus GX80 kit-zoom sample (up to 63 px of 1440 off) passes too: 0.107 → 0.081, ΔE 19.1 → 7.9. Fits accepted on all pixels are unchanged. These are provisional acceptance gates, not a colour-accuracy certification. Singular, unrelated and aspect-mismatched references retain the documented fallback; poor-fitting ones get the partial look below when it is clearly closer to the camera JPEG, and black-and-white ones only their tone curve (below). Both fits use the same fixed proxy at every decode resolution.

**A fit that loses a colour or turns it into another is refused.** A photo with next to nothing of a colour, such as snow and blue shade with only a few people in it, measures only noise along that axis. The gates above pass anyway, as the photo has almost none of the colour to get wrong. The noise does one of two things. It can shrink the least-squares weight toward 0. The matrix a photo ends up with, after the refit without clipped pixels, must therefore keep at least 0.65 (`MIN_WEAKEST_COLOUR`) of the colourfulness of every hue: the accepted fits of 37 Nikon photos have 1.16 to 2.7, two 0.97 and 0.83, and the bundled profiles 0.97 to 1.34; fits that lost a colour have 0.15 to 0.57. Or it can strengthen the colour in a wrong direction: on a Nikon D5500 photo of people in the snow the fit was blue = -2.5·R - 1.5·G + 4.9·B, which is right on the photo's blues, takes all blue out of skin and pink and showed them yellow (issue #7421). So the matrix may also turn no pale hue by more than 70° (`MAX_HUE_TURN`, in OkLab): that photo's fits have 79° to 95°, 36 of the 37 photos at most 38°, and one, a road under a blue sky, 63°, where the fit is still nearer to the camera's JPEG than what would replace it. After a refusal the attempts that keep every colour are searched, and at last, for a model without a profile, the partial look, in its measured colour or, without one, in a typical camera's (`TYPICAL_COLOUR`, the mean matrix of the 13 bundled profiles). The generic colour was tried there first and left the D5500 photo much paler than the camera's JPEG. A refused photo of a model without a profile always keeps a look: where the unclipped pixels are too few for the partial look, or it misses its gates on them, the partial look on all pixels is used if it is in the measured or typical colour (not in a matrix of the photo's own, which would learn from the clipped pixels), and else the refused look's tone curve, without its chroma curve, in that colour. A model with a profile gets no partial look after a refusal: the photo takes the profile's colour, with the JPEG's tone curve when that fits, else the profile's own. An infrared look and pooled profiles are not held to these limits.

**Lens-corrected camera JPEGs.** Some raws carry the camera's own lens correction (Fujifilm and Panasonic tables, the ILCE-7RM4A, Nikon's NikonNEFInfo) and the camera often applies it to its JPEG. Nikon Z lenses always do, and that JPEG can be zoomed in by up to 9% to fill the frame. The fit used to pair the uncorrected sensor with the corrected JPEG, so near the edges it compared pixels from different parts of the scene. Now the sensor proxy is also warped with the file's correction (`into_lens_geometry`, pixels that land outside the picture are dropped), and the fit uses whichever of the two lines up better with the JPEG, going by the correlation of their high-passed log luminance. Files whose JPEG isn't corrected keep the plain proxy. On the 29 CC0 corpus raws with a warp the alignment goes up by 0.13 on average (Panasonic GX80 0.41 to 0.83, Fujifilm X-T20 0.44 to 0.95). Mean ΔE against the camera JPEG over the 35 corpus raws of those formats goes from 3.73 to 3.61, and on 299 private Z 6II photos with Nikon's correction read it goes from 3.22 to 2.68.

**Resolved profiles and remaining camera framing.** For file-local fitting without a camera matrix or an in-file opcode warp, the resolved lens profile can additionally propose a corrected sensor proxy. Its green-plane map is evaluated through the same `Warp::corrected_to_source` used by the renderer, in the developed default crop; oriented profiles are re-expressed in sensor coordinates first. The existing bounded framing search (scale 0.9–1.1, translation at most two pixels on a fixed 96-pixel proxy) may then align the camera JPEG's remaining crop. At least 192 edges are required. Both training and held-out edge directions must agree by at least 0.90 and improve by at least 0.04 over the **original unwarped** geometry, with at least 80% usable edges in each split. For each proposal candidate, the original and candidate scores use the exact intersection of valid edges with the same reference weights, during both training selection and held-out confirmation. Lens correction alone can pass with identity framing. Weak, unrelated or already aligned previews keep the original route. CR3 also compares the candidate against its accepted framing, as described under [Canon CR3](#canon-cr3). Files with an in-file opcode warp keep their existing route.

This changes calibration correspondences only, including `calibrate`'s pooled pairs and the colour tags used by merge/DNG conversion. It is independent of the user's Optics switch and does not bake geometric correction into the rendered RAW. Sensor and clipping mask follow the same sampling maps; invalid borders cannot train the look. Matrix, hue/saturation, tone fitting and their colour-error acceptance gates are unchanged. A physically plausible lens correction alone is not assumed to match a camera JPEG: geometry must establish the correspondence before it is used. Cached renders and camera looks have new versions so online originals rebuild their calibration. Cameras without a safely resolved geometric profile receive no new guarantee of colour accuracy.

Synthetic regression tests cover lens-only and lens-plus-framing alignment, rejection of unrelated/flat/already-aligned references, all eight EXIF orientations, default cropping at two resolutions, file-local and pooled pairs, DNG colour tags, and clipped-sample/invalid-border masks. These tests establish correspondence behaviour, not camera-specific colour accuracy. A user-supplied database and native metadata that safely resolve a profile are still required for external-profile alignment; unnamed fixed lenses can use a unique exact lowercase camera mount as described in [Lens profiles](lens-profiles.md).

**A partial look when the full look misses the gates.** The neutral fallback (camera RGB taken as sRGB, the default tone map) is far from the camera JPEG. Rendered for every photo on this path in the CC0 archive (1,150 files with a camera JPEG), it is 10.7 L\* too dark (median; about one stop), keeps 0.36 of the camera's colourfulness and has hues 7° off on the coloured pixels (median CIEDE2000 13.6). Its white balance is right: on the pixels the camera renders near-neutral the cast is under 1 a\*/b\* (median, every maker). The "blue" fallback on newer Sony bodies (Δb\* −22 over the whole frame on the ILCE-7RM5 sample) is a warm scene losing its colour, not a cast: its near-neutral pixels are within −1.6 b\*. So before falling back, a partial look is fitted (`fit_partial`): the quantile tone curve (registration-free, the largest part of the error), the chroma curve, and, when the scene has enough colour to learn a matrix (the full look's condition), the photo's own colour matrix at half weight, the other half the identity (`PARTIAL_MATRIX_WEIGHT`). No hue/saturation table. Half weight because, on the held-out proxy pixels of the 23 colourful photos without a look, the full matrix left 2 of them more than 2° further from the camera's hues than the neutral fallback and half weight none (median hue error 9.6° with the generic colour, 5.1° at half weight, 4.2° at full weight; on the 1,080 photos with a look 3.9° and 2.7°). Without a matrix (tone and chroma curve alone, or with one global saturation scale) about a third of all photos ended up more than 2° further from the camera's hues than the fallback, as the added colour makes the generic matrix's hue errors visible. The partial look is tried on all pixels, then away from edges, and used only when it cuts the held-out squared error below 0.7 of the neutral fallback's in linear and in gamma-encoded display values, and when the JPEG's luminance ranks the pixels like the scene's (Spearman ≥ 0.5, `PARTIAL_MIN_RANK_CORRELATION`): a curve matched to the brightness of an unrelated picture also beats the dark fallback pixel for pixel. The accepted full looks have 0.55 or more; three old Coolpix files whose raws decode wrongly have 0.07–0.27 and keep the fallback. There is no limit on the partial look's own error. On the archive (1,783 renders): all 1,087 full looks are byte-identical; of the 55 photos that reach the partial fit, 49 get it (40 on all pixels, 9 away from edges; 13 with the damped matrix, 41 with a chroma curve) and 6 keep the fallback (lens-corrected compacts: RX10, TZ80 1:1, D-LUX 4, G10 16:9, GF2 ×2). On the 49, median CIEDE2000 to the camera JPEG 14.0 → 2.1, ΔL\* −11.5 → +0.6, colourfulness 0.36 → 0.87, hue error 10.1° → 7.1°; every one is closer, by at least 1.3. Most of the others without a look never reach a fit: on 48 files (Nikon D4, Df, D300/D300S, D7000, D5100 and others) the camera JPEG proxy comes out a pixel narrower than the sensor proxy and no pairs are collected (the resize in PR #531 fixes this; with it 46 of them pass the full look's gates, CIEDE2000 17.9 → 2.9).

**A last attempt for nearly uniform scenes.** Both tone fits refuse a frame whose brightest and darkest 1/32 are less than 1.2× apart in scene luminance, so a frame of almost only plain sky got no look and opened dark and grey, unlike its neighbours (issue #7557). When nothing else gives a look, the partial look (and the black-and-white tone curve) is tried once more with a curve matched over the range the photo shows, in 12 knots, and continued outside it along a typical camera curve (Sony's without DRO) placed through the photo's level. At least half of the frame must be bright enough to teach it, so an even patch in a near-black frame doesn't. It has the partial look's gates, the rank check with tied values sharing their rank, and the bright-area check whatever range the curve has. The narrow partial look is not tried for a model with a camera profile, whose colour it would replace. When no look fits such a photo and the profile has no pooled tone curve, the tone-only fit under the profile's colour makes the narrow attempt too, so its tone can change from the default raw curve; the colour stays the profile's. Photos whose own fit was accepted before render the same.

**A partial look in the measured colour.** A model with measured spectral matrices ([below](#spectral-camera-matrices-and-the-order-of-precedence)) and no camera profile takes their colour in its partial look instead of the generic one (`measured_colour`, `fit_partial`'s `measured`), with the tone and chroma curves fitted on top of it and no matrix of the photo's own. When that look misses the partial look's gates, the generic partial look is tried as before, so a measured colour never costs a photo its look. The measured and generic attempts share the preview pairs and the rank check for each edge limit. The measured colour does not go through `fit_matrix`, so its refusal of implausible matrices (`plausible_matrix`, #3992) affects only the generic partial look's damped matrix. The matrices only replaced the neutral fallback before, so a covered model whose full look failed got the generic colour after all: a full look fails on exactly the scenes whose colour the photo can't teach (saturated, narrow-band light, many clipped proxy pixels), and those are where the generic colour is furthest from the camera's. On a Canon EOS R50 night shot of a wall lit by blue LEDs (shared by its owner; 539 of the 6,144 proxy pixels clipped), the full look failed and the partial look with the generic colour rendered the camera's magenta wall blue-violet: against the camera JPEG mean CIEDE2000 7.1, 0.75 of its colourfulness, median hue error 9.9°. In the EOS R10's measured colour (the R50's sensor) the partial look's held-out error falls from 0.103 to 0.091 RMS, and the render is at 4.9, 0.93 and 1.3°; the matrices alone with the default tone curve get the hues right too (1.3°) but render about ¾ stop dark (7.9, 0.81). The local corpus barely reaches this path: of 444 raws with a camera JPEG one changes, a nearly colourless Fujifilm X-E4 frame (CIEDE2000 1.3 → 1.6, colourfulness 0.97 → 0.98). The R50, X-E4 and 444-raw figures were measured at this change's earlier base and were not rerun after the rebase. The ILCE-7M3 sheet frames whose conditional-median curve is refused (above) also reach this path: #3618 reported that with both changes one of the three got the partial look and two still miss the gate (not re-measured). The refused pooled curve cannot return through it, because the partial look uses the quantile fit. Smart previews built before (`LOOK_VERSION` 38) are rebuilt. The bright-pair retry (below) comes after both of these: the measured and the generic colour are each tried before either is tried with the bright pairs.

**A bright-pair retry for the partial look.** The usual tone fit leaves out pixels with camera JPEG luminance of 0.85 and up because the camera can bleach their colour. On an overcast scene with dark branches, those pixels can be most of the frame (#631). After both ordinary partial attempts fail, the retry uses the bright pairs for tone and in its held-out check. It excludes clipped sensor pixels and pixels clipped in the decoded JPEG's own colour space. With unknown JPEG primaries it checks both sRGB and Adobe RGB. The bright holdouts stay out of tone and chroma training. The camera toe still uses the held-out dark pairs to select the curve. The retry checks all highlights and the clipped sensor highlights separately, and allows at most 0.02 more gamma-encoded RMS error in the held-out midtones than the neutral fallback. A frame of uniform bright sky or a scene whose bright sensor samples are all clipped keeps the fallback.

**A tone curve from a black-and-white JPEG.** A raw shot in a monochrome picture style (Canon Monochrome, Sony B/W, Nikon Monochrome) records full colour, but its camera JPEG is grey, so neither the full look nor the partial look has colour to fit. Such a photo started from the spectral matrices or the neutral fallback with the default tone curve: on a Canon EOS RP, about 1.3 EV darker and flatter than the same body's photos shot in colour (issue #577). The grey JPEG still shows the camera's tone curve. When no look was fitted and every pixel of the JPEG proxy but one in a thousand has its channels within 0.002 of each other (`monochrome`; a sepia-toned JPEG has colour and isn't one), the quantile tone curve is fitted alone, luminance against luminance, on top of the colour the photo gets otherwise: the model's camera profile when it has one (in `fit_preview`, like the profile's colour looks), else its spectral matrices or the neutral fallback's (`monochrome_look`). The chroma curve stays neutral. It has the partial look's checks: the JPEG must rank the pixels like the scene (Spearman ≥ 0.5, with tied values sharing their rank, so a flat grey JPEG relates to nothing), and the curve must cut the held-out squared luminance error below 0.7 of the default curve's, in linear and gamma-encoded values, on all pixels or away from edges. Sony's DRO is handled as for colour JPEGs, and white balance stays relative to the as-shot look. The check reads pixels, not the picture style: a colour JPEG of a scene so colourless that every pixel is grey within 0.002 counts too (such a photo gets no look today either). Photos whose JPEG has colour render as before.

On a stage, the camera can render a red LED wall much brighter than a face at the same sensor
luminance. Fitting one tone curve to both can flatten skin tones and turn hair into blotches
(#4898). The per-photo fit also tries a curve that excludes camera JPEG pixels with HSV saturation
above 0.9 in the linear Rec.2020 proxy from both the midtone and shadow training samples.
For example, display sRGB orange (1.0, 0.5, 0.2) has saturation about 0.907 on this scale.
The original curve, including its shadow toe, remains available when the remaining midtones cannot
support a fit. At least 32 less-saturated pixels held out of both fits must show a reduction of at
least half a level in mean absolute brightness error on the 0–255 display scale (gamma 2.2).
If the original curve learned a shadow toe and the filtered curve falls back to midtones alone,
the filtered curve must also match or improve the mean absolute brightness error on less-saturated
dark pixels held out of both fits. Without any such pixels, the original curve keeps its measured toe.
When a photo falls back to a partial look, with or without a camera profile, the engine also fits
chroma for each candidate. If both complete looks pass the usual acceptance checks, the filtered
one must match or reduce the squared error in gamma-encoded RGB on at least 32 less-saturated
midtones held out of both tone and chroma training. Otherwise the original look is kept.
When both are compared, `LIGHTCRAFT_PROFILE=1` reports the number of shared less-saturated RGB
holdouts and their summed squared gamma-encoded RGB display error before and after, not an error
for each saturation group. When only one of the two complete looks passes the checks, that look is
used without this comparison: it is the only one clearly closer to the camera JPEG than the neutral
fallback.
When the full look is fitted, the original curve's complete look is tried instead when the
filtered curve's look fails the final held-out gates, which include the saturated pairs.
Colour fitting keeps its original samples. The selection uses the less-saturated midtones even
when a strongly coloured object is the subject. That object can render darker than in the camera JPEG.
When two distinct tone curves are compared, `LIGHTCRAFT_PROFILE=1` reports the number of
eligible held-out pairs and the mean absolute display error for each saturation group. These
measurements cover unclipped midtone colour pairs, so some saturated areas may have no eligible
pairs.

## Deep shadows and the camera toe

The colour pairs exclude JPEG luminance below 0.015 (about L* 13). Using those same pairs for tone ignored the camera's darkest tones. Below the first knot, `CameraTone::apply` could only interpolate in a straight line to black, lifting shadows (#1307).

Tone fitting now also tries a separate luminance sample set from the same binned proxies. Each sensor channel must be finite and between 0.0001 and 1.5; JPEG channels must be finite and nonnegative, with luminance between 0.0003 and 0.85. The lower JPEG floor is about one 8-bit sRGB code above black. It leaves compression-clipped black samples out of the fit. Luminance does not need the colour fit's per-channel ratios or its JPEG channel floor. The existing clip mask and, on an attempt away from edges, the same edge exclusion still apply.

The wider set needs at least 96 dark samples (JPEG luminance below 0.015), including at least 32 held-out dark samples. Two thirds train the curve, with the existing quantile medians or conditional-median fallback. Extra samples are split separately, so the wider set cannot put original colour holdouts into tone training. The held-out dark samples must have luminance rank correlation of at least 0.5, with ties sharing their rank. When the original curve can be fitted, the candidate must reduce its held-out dark error by at least 1%, measured as squared gamma-encoded luminance error. Sparse, flat, uncorrelated or invalid shadow samples keep the original curve.

If the original curve cannot be fitted, the wider curve can still be accepted after the sample-count and rank checks. In either case, the completed look must pass its existing held-out gates: a full look needs finite errors, linear-display squared error below 70% of the neutral fallback's and per-channel RMS no greater than 0.10. Partial and monochrome tone-only looks need luminance rank correlation of at least 0.5 and finite squared errors below 70% of the fallback's in both linear and gamma-encoded values. The monochrome comparison uses luminance; the full and partial comparisons use colour channels. Colour-pair selection, colour fitting and the original colour training split are unchanged.

A near-black frame can have fewer than 256 colour pairs, so none of those attempts reaches tone fitting (#1587). After all existing looks fail, a tone-only fallback uses the wider signal floors above. At least 90% of the JPEG proxy must be below luminance 0.015. It excludes clipped sensor pixels from training and refuses invalid samples and JPEG highlights at or above 0.85. Every clipped pixel must stay at least as close to its JPEG luminance as the default curve leaves it. At least 256 usable pairs must show luminance rank correlation of 0.5 or more. Two thirds train a quantile curve; the held-out third must reduce squared luminance error by 30% in both linear and gamma-encoded values. This fallback keeps the source's spectral or neutral colour and learns no matrix, hue/saturation table or chroma curve. Earlier accepted looks keep their result.

The extra dark knots move the straight-line extension down toward black without a new serialized curve format or a different CPU/GPU interpolation rule. `LOOK_VERSION` 12 refreshes older fitted smart previews when their originals are online; `RENDER_CACHE_VERSION` 70 redraws cached renders.

No process-version bump is needed under the [rule for changes to source data](process-versions.md#the-rule). The decoded source carries the fitted camera tone in `SourceInfo`; both V1 and V2 use it in `finish::base_tone`. Existing raws edited under V1 or V2 can therefore change when decoded again. Offline smart previews keep their stored pixels and tone until rebuilt from the original. The scan on library opening runs once per look version for each smart previews folder. If an original was offline at that scan, run Build Smart Previews after reconnecting it.

Compared with main `701f78ea` at a 1200-pixel long edge, all 15 public raw.pixls.us files across six makes and the private #1021 file retain their accepted look. The darkest 10% moves closer to the JPEG on all seven public deep-shadow files (at least 10% below L* 13) and #1021. On Sony RX100 V sample 1324, its mean L* changes from 4.79 to 2.13 against the JPEG's 2.14; on a6700 sample 6735, 7.20 to 5.23 against 4.60. On #1021 (numbers only), 9.28 to 3.25 against 3.50; the 10th percentile changes from 11.94 to 5.34 against 5.45, and mean CIEDE2000 at 200 pixels changes from 7.25 to 6.37. Five of eight controls are byte-identical. The largest control changes are on a7 IV sample 6928, which still has 6.8% below L* 13: mean CIEDE2000 improves by 0.048, whole-frame mean L* falls by 0.149, and the 5th percentile falls by 1.56 L*. This is a limited camera-JPEG comparison, not a claim of colour calibration or Lightroom parity.

## Source metadata and white balance

Previously `SourceRef::load()` discarded the decoder's `SourceInfo`, and render jobs used header-only facts (including a hard-coded RAW WB). Decoded pixels and source facts now travel and remain cached together, including across web-worker renders. Smart previews keep the tone curve in their header (the matrix is already in their pixels), so an offline original renders and exports with the same look; proxies built before this fall back to the generic curve until rebuilt. Pixel-statistics/colour-sampling commands use decoded facts too. Render cache version 6 invalidates old thumbnails and loupe renders.

Vendor RGB WB multipliers alone do **not** identify an absolute illuminant without camera calibration. The generic model inferred approximately 6829 K / −127 tint for one Sony sample; changing only temperature retained that spurious tint and caused a pink cast. Raws without colour matrices or covered white-balance presets keep the file's vendor WB at decode and expose **relative** WB controls around the as-shot look. ARW, NEF, RW2 and RAF coverage depends on the camera: measured matrices, stored presets or built-in presets can provide an absolute scale (below). A per-file JPEG fit alone does not provide one. 6500/0 is the internal neutral reference of that relative scale, not a claim about the capture's measured Kelvin temperature. Presets, picker/auto and manual controls use this reference consistently. Switching from As Shot to Custom first resolves both controls; changing one cannot inherit stale catalog tint. Reset restores the current as-shot reference. Old As Shot numbers in a catalog do not mark an otherwise unchanged photo as edited; Custom WB remains an edit.

**Kelvin through the camera's measured matrices (issue #730).** A raw of a camera in `lightcraft_raw::spectral` (52 bodies with spectral matrices: ILCE-7M3, ILCE-7M4, ILCE-7RM3, D850, EOS 5D Mark III…, and the Canon EOS D60, whose matrices we measured on a ColorChecker under tungsten and sun, `chart_table.rs`, `clean-room/crw/10-chart-calibration.md`) edits white balance in Kelvin like a DNG, whichever look it got: the matrices read its as-shot multipliers as a temperature and tint (`spectral::as_shot_white_through`, the DNG `AsShotNeutral` reading with the model's `ColorMatrix1/2`) and the Temp slider runs 2000–50000 K with As Shot at that reading. The matrices do nothing else: the colour look stays the file's JPEG fit (or the profile, or the spectral fallback), and the picture is adapted from the as-shot white to the chosen one with Bradford, as every fitted look is — not re-developed in camera space as a DNG is. That keeps one adaptation model per camera whether or not a photo's fit was accepted, and it is what makes the upgrade exact: white balance written on the relative scale before this (no `scale` in the settings' `wb`, `WbScale::Legacy`) renders as the composition of the two Bradford adaptations, which is again one Bradford adaptation (`lightcraft_pipeline::local::legacy_white`), so existing edits are pixel-identical; they are converted to Custom Kelvin values the first time they are edited (`normalize_wb`). The decision is one function on both sides — `lightcraft_catalog::relative_wb_camera(format, camera)` from the catalog's camera string and `files::WbScaleOf` from the file — and a test keeps them in step. A verified read of the file by Reload or Relink can store the scale it found (`Photo::source_relative_wb`), which then replaces the catalog-camera decision for that photo (`Photo::relative_wb`). A photo imported before this keeps the relative scale's 6500 / 0 as its recorded as-shot white until its file is next decoded for display or reloaded (`Op::SetAsShotWb`, bookkeeping); only the readout waits, not the look. Raws of cameras without measured matrices stay relative, unless their own white-balance presets give the scale (next).

**Kelvin through the camera's white-balance presets.** Sony ARWs store, in the encrypted `SR2SubIFD`, the multipliers of every white-balance preset, five of them at a stated temperature (2500, 3200, 4500, 6000 and 8500 K). For Sony cameras without measured matrices, `lightcraft_raw::kelvin_presets::covers` enables this scale brand-wide except for the DSC-R1 (SR2), whose files lack the presets; Hasselblad Lunar is also covered. The presets take the matrices' place in everything above: the as-shot multipliers are placed on the curve through the five presets (mired linear along it, in log red/green and blue/green), an offset from the curve is the tint, and the decision, the Bradford adaptation, the pixel-identical upgrade and `Op::SetAsShotWb` are the same. The scale is Sony's own: files shot on the Kelvin setting read back what the dial said (ILCA-77M2 3400 K → 3396 K and 5200 K → 5193 K, SLT-A33 4700 K → 4708 K, the public ILCE-3500 sample's 5600 K → 5594 K; with the colour filter one step towards magenta, the SLT-A33's 3400 K reads 3473 K / +11), and the Shade preset reads 7493 K on the public ILCE-7S sample. Off the curve, two constants come from the 14 Sony bodies that have both measured matrices and presets: the tint is the offset scaled by the locus's own spacing (the matrices give 0.90–1.04 of it), and the isotherms lean against the curve's normal (`ISOTHERM_TILT` 0.74, measured 0.59–0.84). On 150 ILCE-7SM2 photos read both ways, the presets' temperature tracks the matrices' to ±4 mired around Sony's 8 % higher scale, and the tint to −9 ± 4. A covered camera whose file has no usable presets or multipliers keeps the Kelvin scale; As Shot falls back to the file's own white (D65 when no white is available). Bodies with measured matrices keep reading through them.

Canon CR2s and CR3s list their presets by name in the maker note's `ColorData` (`0x4001`), each with Canon's colour temperature for it. Supported layouts in craft-raw's `cr2` and `cr3` decoders build the curve from the Daylight, Shade, Cloudy, Tungsten and Flash rows (sorted by temperature; Fluorescent, a green light off the locus, and the Kelvin row, which holds the dial's last setting, are left out). Coverage follows the Canon model list in `kelvin_presets::covers`, including EOS DSLR, EOS M, EOS R and PowerShot bodies whose sampled files consistently stored usable preset layouts; it is not brand-wide. The PowerShot G1 X Mark III was checked on nine photos, one per white-balance setting: the as-shot levels read 4160 / 4580 / 5995 / 5215 / 2816 / 3703 / 7162 / 5368 / 4813 K (Auto, Daylight, Shade, Cloudy, Tungsten, Fluorescent at tint +31, Flash, Underwater, Kelvin 5500) where the camera's own `ColorTempAsShot` says 4306 / 4703 / 6005 / 5272 / 2770 / 3533 / 7100 / 5347 / 4925 K. Those photos were shot with the white-balance shift 8 steps (of 9) towards blue (`WBShiftAB` −8), which is why a Daylight shot reads about 4600 K and not the Daylight preset's 5651 K: the levels the camera applied are bluer than the preset's, and the camera's own number agrees.

Panasonic and Leica RW2-family files (including Leica RWL) provide neutral multipliers for D55 (5500 K) and studio tungsten (3200 K) in tag `0x0027`; Pentax/Ricoh PEFs provide a temperature-keyed preset table in maker-note tag `0x0221`. `kelvin_presets::covers` covers Panasonic, Leica and Pentax brand-wide except the Pentax K-3 Mark III Monochrome. The same Kelvin scale and missing-data fallback apply. Nikon Z5II (`Z5_2`) is covered through its built-in presets in `kelvin_builtin`, which `covers` also checks. Measured matrices take precedence over all these preset sources.

**Kelvin through a Fujifilm body's stored neutral pair (issue #730).** Fujifilm RAFs carry, in tag `0xf00c` of the raw IFD (`WB_GRBLevelsStandard`; tag number from `exiftool -v3` run as a black-box tool on the files), the camera's own neutral multipliers for Illuminant A (2856 K) and D65 (6504 K): `G R B 17 G R B 21`. For the X-Trans III bodies without measured matrices (`lightcraft_raw::kelvin_presets`: X-T20, X-T2, X-Pro2, X-E3, X-H1, X100F) they take the matrices' place for the Kelvin scale only, with the same decision, adaptation, pixel-identical upgrade and `Op::SetAsShotWb` as above. Two whites fix a camera's response only on the line between them, so nothing but the colorimetry of the two lights places a white off it (`KelvinPresets::from_neutral_pair`): in log red/green and blue/green mired is linear along the line, extended past both ends; the isotherms are perpendicular to it; the tint is the Planckian locus's own CIE 1960 spacing per unit length, plus the tint the two lights have (A on the locus, D65 about +9.5). No other camera's data is used, and the colour look stays the file's JPEG fit. Scored (never fitted) against the three bodies in the spectral table that have a spectral response (X-T3, X-T4, GFX 100), on a grid of 3200 to 9000 K and tints of ±20, this plain line reads whites to 6.8 mired rms (21 at worst) and 3.0 tint rms (8 at worst); beyond that grid, to 2500 to 12000 K, 11 mired rms. That is the accepted accuracy of a two-point Kelvin scale: As Shot and any white near the line are right, a strongly green or magenta light is read a few mired and a few tint off. Reading `DSCF2947.raf` (X-T20): 6193 K / +16 (a Lightroom reading of the same file, 6050 K / +22, is a sanity check, not an input).

**The X-T4's reading is corrected from process V55 (issue #1364).** Up to V53 its measured matrices gave its scale as they are. They read a photo shot on the camera's own 6500 K setting 16 mired too warm, so V55 takes 16 mired off every as-shot reading and adds 14 to its tint (`lightcraft_raw::spectral::corrected_as_shot_white`). Whether the step is the same at other Kelvin settings is not known. The tint does not come from the camera: it was tuned against single-slider measurements of Lightroom 10.1 (not Classic) recorded in a behaviour specification; none of the measurements are in this repository. Only the reading is corrected. The matrices keep everything else they do, including the colour a photo falls back to, and As Shot looks the same. The neutral pair an X-T4 raw stores is not used: it reads that setting too cool, by more. Settings on an older process keep the matrices' reading ([process-versions.md](process-versions.md)). The bodies that borrow the X-T4's matrices (X-S10, X-S20) and the other bodies with matrices are unchanged: their files have not been compared.

What the matrices say is not verified against Lightroom's Kelvin. On the ILCE-7M3 a Color Temp. series reads 7–10 % below Sony's dial through them, smoothly and monotonically, with tint near the locus (issue #730); whether the matrices or the dial are off is open (a grey card under an incandescent bulb would tell, since the Illuminant A matrix is exact there by construction). Public samples: ILCE-7M3 AWB 4268 K / +7, ILCE-7M4 AWB 4344 K / +26, GFX100S on its Daylight preset 4659 K / +9 (Fujifilm's nominal daylight is about 5300 K: the same direction and size of gap).

Sony's proprietary `ColorMatrix` is not assumed to be a DNG XYZ-to-camera matrix. No Adobe profile/matrix or GPL decoder/calibration source is used. The product remains pure Rust.

## Validation and scope

Synthetic tests cover colour with a nonlinear camera tone, preserved scene-linear headroom, invalid/singular/unrelated references, monotone black-preserving curves, hostile serialized knots, decode-to-render/cache metadata propagation, old-catalog WB transitions and CPU/GPU tone equivalence. Private photos are never committed or uploaded.

Five local Sony ILCE-6700 ARWs were accepted. Held-out per-channel linear-display RMS values were 0.04244, 0.03349, 0.04552, 0.02871 and 0.03100. All five unedited supplied JPEG exports stayed pixel-identical to the installed pre-change renderer at equal size/quality. Four supplied JPEGs use Display P3 and two have a narrower crop than the RAW, so they are visual references rather than aligned pixel ground truth.

Public CC0 samples (raw.pixls.us; 10 files, ILCE-6000, -6400 ×2, -6700, -7M3, -7M4 ×2, -7RM4, -7SM3, DSC-RX100M3), rendered at 1200 px and compared with each file's embedded JPEG (mean CIE76 ΔE at 200 px): 7 fits accepted, ΔE 17–26 → 3–10 with matching mean lightness. (The RX100M3 was rejected at the time because the decoder read neither its white balance nor its black level and its render was green; since issue #148 its fit is accepted, held-out RMS 0.153 → 0.087.) Rejected and unchanged: an ILCE-7RM4 dusk scene whose fit was worse than the fallback (ΔE 7.6), and a reduced-size lossless ARW (no fit attempted). Saturated hues can still differ (an orange-red hull renders yellow). With the hue/saturation table, 28 local ILCE-7M4 ARWs (one month of photos, one in 24 picked) went from mean ΔE 4.74 to 4.27 against their camera JPEGs (200 px, CIE76); 27 accepted a table, none got worse overall by more than 0.1, and a few saturated regions moved away (12.4 → 15.2 on one). The lime shirt's hue error dropped from 16° to 6–8°. With the value axis, the chroma curve and gamma-domain selection, the same set plus the shirt photo (29 files) went from mean ΔE 4.23 to 3.54 (4.74 before the table), every file closer than before, saturated areas 7.65 → 6.41; all 29 now use a table. A small object stays hard: in a second shot of the lime shirt only 7 of the 6144 proxy pixels show it, so the table can't learn its colour and the shirt still renders yellower than the JPEG.

### Nikon NEF

The same fit, gates and relative WB apply to NEF/NRW (issue #150: NEFs rendered muted and greenish). Public CC0 samples from raw.pixls.us (D750 12/14-bit, D780 12-bit, D850 12/14-bit, D7500 12/14-bit lossless and lossy, Z 50 12-bit) plus five local D7500 shots of an indoor event, rendered at 1200 px and compared with each file's embedded JPEG (mean CIE76 ΔE at 200 px): all 13 decodable files accepted, held-out RMS 0.11–0.24 → 0.01–0.09, ΔE 13–46 → 2.9–7.8 with matching mean lightness. The exception is a mixed-light D7500 scene (faces lit by a purple screen): accepted (RMS 0.156 → 0.057) but only ΔE 12.7 → 12.0, rendered warmer and lighter than the camera JPEG; the linear-display error the gate measures is dominated by the bright screen. Files that still open as the embedded preview (lossy-after-split, uncompressed data labelled compressed) are not fitted.

Measuring this found a decoder bug: 12-bit NEFs store maker note `0x003d` BlackLevel in 14-bit units (D750 600, D780/Z 50 1008, D850/D7500 400, while their darkest samples are 150 / ~252 / 99), so 12-bit files rendered nearly black or with crushed shadows before any fit. The decoder now scales it to the sample depth; the fits for the same D7500 scene at 12 and 14 bits then agree (held-out RMS 0.042–0.049 vs 0.050–0.054; before, the 12-bit fits had to desaturate to compensate).

On one sample, Exposure +1 EV, Saturation +100, Contrast +50, warm/cool WB, tint, highlights and shadows all changed the output. The same matrix and curve were selected for 400-pixel and full-resolution renders. Headless UI checks wait until the loupe reports `source: render` and no jobs remain; the camera JPEG stand-in does not count as verification.

### Panasonic RW2

The same fit, gates and relative WB apply to Panasonic RW2, Leica RWL and the older Panasonic RAW files (all decode as `RawFormat::Rw2`; white balance from tags `0x0024`–`0x0026`). Their embedded JPEG (`JpgFromRaw`, 1920 px wide) always shows the whole active area, while the default crop is the aspect ratio set in the camera (4:3 on the 3:2 sensors, 1:1, 16:9, 2.71 on the S1R II…); when the preview matches the active area rather than the crop, the reference is cropped to the default crop before fitting.

Public CC0 samples from raw.pixls.us (178 files from 118 Panasonic and Leica bodies; the four from 2005–2007 carry no preview), rendered at 1200 px and compared with each file's embedded JPEG (mean CIE76 ΔE at 200 px): 140 of 174 fits accepted, from 93 of the 114 bodies with a preview, median ΔE 5.0 (1.2–21.3) with matching mean lightness (median |ΔL*| 0.4); 124 of them use a hue/saturation table. (Fitted with the matrix and tone curve alone, 137 were accepted at median ΔE 6.1; every one of those is as close or closer with the table and chroma curve, by 0.75 on average.) On the 14 corpus files with a preview the neutral fallback scored ΔE 9.6–27 and rendered up to 16 L* too dark; 13 fits were accepted, ΔE 2.8–8.9, lightness within 2 L*. Of the 34 files left on the neutral fallback, 21 fail the gates, almost all compacts and kit zooms (TZ/ZS, FZ2500, D-Lux, V-Lux, GF2, GX80 with its 12–32 mm): their camera JPEG is distortion-corrected, the pixel pairs no longer line up and the held-out RMS stays above 0.10 (GX80: 0.138 → 0.107); two S1 II shots just miss it (0.103, 0.107). The other 13 never reach the gates, mostly nearly colourless scenes (grey walls, concrete: under 5% coloured pixels) or dark ones (a night sky, a near-black frame). Panasonic's embedded distortion data (tag `0x0119`) corrects the render under Enable Profile Corrections (issue #256). It also aligns the pairs of this fit and of `lightcraft-cli calibrate` when the camera corrected its JPEG (see "Lens-corrected camera JPEGs" above).

### Fujifilm RAF

The same guarded fit and relative WB now cover uncompressed, lossless compressed and lossy compressed RAFs, both X-Trans and Bayer. The shared loader serves desktop, CLI, web, export and smart-preview generation. Render cache version 12 refreshes older neutral-colour renders after an updated app is started; existing preview-only catalog entries still need Photo → Reload from Disk.

Verification used the seven supplied X-H2S/X-T4 files and 17 CC0 compressed RAFs (13 camera bodies, including 14/16-bit GFX). Renders at 1200 pixels were compared with each file's embedded JPEG at 200 pixels, in matching orientation, using mean CIE76 ΔE. Without pooled profiles, twenty fits were accepted and every accepted render improved: mean ΔE 16.70 → 4.13. The 16 accepted public files averaged 18.30 → 4.41; the four supplied X-T4 files averaged 10.30 → 3.02. The most difficult accepted public example, GFX100RF, remains at ΔE 11.54, so this is not a parity claim.

The additional supplied folder contains 748 RAFs. Profiles were fitted separately from 201 usable X-H2S and 545 X-T4 photos (722,133 and 1,951,939 colour pairs); one X-T20 file is insufficient for its own profile, and one reference was unusable. The two aggregate profiles are bundled in desktop, CLI and web builds; no private photographs are shipped. Other Fujifilm models use the same guarded per-file fit without a camera-name allowlist or borrowed matrix.

For validation, every fifth usable photo of each model in sorted path order was withheld. Profiles trained on the remaining 160 X-H2S and 436 X-T4 photos were tested on 41 and 109 withheld photos. Mean CIE76 ΔE against the camera JPEG was 9.86 → 1.70 with per-file fitting → 1.62 with the pooled X-H2S profile, and 13.64 → 2.43 → 2.34 for X-T4. The profiles improved 108 of 150 files; the largest regression against per-file fitting was 0.60 ΔE, with no previously accepted fit rejected. These are withheld files from the same limited scene collection, not independent coverage of all subjects or illuminants.

The three original dark X-H2S wrench files have too little colour variation to learn a matrix, but now use the known profile to fit tone: ΔE 8.74 → 2.25, all accepted. The four original X-T4 files and two public X-T4 files remain accepted with the final bundled profile; they regress slightly against their own per-file fits (six-file mean 4.72 → 4.94), while remaining much closer than the neutral fallback (13.47). The public X-T20 reference fails the gates on all pixels (held-out RMS 0.114) and passes on the second attempt away from edges (0.056, from 0.185 uncorrected), so it is fitted too.

Tests cover real X-Trans/16-bit Bayer fits, profile use on dull scenes, per-file fitting after profile rejection, monochrome rejection, resolution independence, header/decoded relative WB, old-catalog WB transitions and invalid RAF calibration inputs. A full-size 6240×4160 X-T4 JPEG export also succeeded.

These are camera-JPEG look estimates, **not measured spectral calibration or Lightroom parity**. Camera local tone, picture styles, noise reduction and lens warps cannot all be reproduced by a global matrix/curve; same-aspect crops may evade the aspect check. Skin, mixed-light scenes and saturated highlights can still differ from a supplied JPEG. Broader Sony, Nikon, Panasonic and Fujifilm model/lighting coverage, chart-based calibration, absolute WB and other manufacturers remain unverified. Rejected fits and other RAW formats retain their existing behaviour.

### Canon CR3

CR3 uses the same colour gates and relative WB. Its sensor and JPEG proxies are first oriented identically. Canon can crop or radially correct its JPEG. LightCraft first estimates the framing of the unwarped sensor proxy. A fixed 96-pixel proxy measures this remaining framing from luminance-gradient directions: scale is limited to 0.9–1.1 and translation to two proxy pixels. At least 192 edges are required; two thirds train the framing and the remaining third must independently reach direction agreement ≥0.90 with an improvement ≥0.04. At least 80% of each edge set must remain usable. Weak, flat, unrelated or already aligned references keep the sensor framing. This alignment affects training correspondences only; the RAW render still uses the actual sensor pixels.

When the camera matrix is a fallback and the file carries no warp, a resolved lens profile can supply an alternative. On both edge sets it must improve on the original geometry and match or beat the accepted framing. Each comparison uses the same valid edges and weights on both sides. The clipping mask follows the sensor through both sampling passes. An absent or rejected profile keeps the framing result. See [CR3 profile correspondence geometry](cr3-profile-alignment.md).

On the public CC0 EOS R100 / RF-S 18–45 mm sample, the framing-only measurement gave a scale of 0.968. Held-out edge agreement rose from 0.7291 to 0.9194, and the unchanged colour gates accepted the fit (held-out RMS 0.10625 → 0.07704). The corpus test asserts acceptance after decoding the sensor RAW, and synthetic tests cover nonlinear camera tone, known crop/translation and unrelated references. The matrix, tone and hue/saturation table are estimated from the file; no third-party camera matrix or decoder calibration source is copied.

This is a per-file camera-look estimate, **not measured spectral calibration or Lightroom parity**. Camera local tone, picture styles, noise reduction and lens warps cannot all be reproduced by a global matrix/curve; same-aspect crops may evade the aspect check. Skin, mixed-light scenes and saturated highlights can still differ from a supplied JPEG. Broader Sony, Nikon and Canon model/lighting coverage, chart-based calibration, absolute WB and other manufacturers remain unverified. Rejected fits and other RAW formats retain their existing behaviour.

### Sony ILCE-7RM6 (A7R VI)

Full-frame A7R VI files never reached the fit: their 66.5 MP embedded JPEG exceeded the fit's former 64 MP preview cap, so they opened in the neutral fallback. The cap is now 128 MP. On the full-frame corpus file the holdout RMS went from 0.124 to 0.062, and the render's mean RGB from 85/87/77 to 104/117/79 against the camera JPEG's 108/122/82.

On a local set of 54 ARW6 and lossless ARW photos (the maintainer's own shots plus the 12 CC0 RawDB ILCE-7RM6 samples), 46 were fitted and 8 were rejected by the gates; the kinds of scene behind the rejections were not analysed. On 15 withheld photos (every third usable photo in sorted path order), mean CIE76 ΔE against the camera JPEG was 5.7 (render at 1200 px, comparison at 200 px, matching orientation); in a separate sanity check at the same settings, the APS-C corpus file scored 5.1 and two portrait RawDB files 4.6 and 6.0 (orientation-matched). These numbers were measured before the ARW6 companding curve was replaced by its clean-room derivation (`docs/arw6-compression.md`), which decodes highlights about 0.3 % lower; the fit was not re-measured.

A pooled profile was tried and is not bundled. Pooling the 46 photos (158,549 colour pairs) and validating on withheld photos (every third photo, N = 15, trained on the other 31) took mean ΔE from 5.71 with per-file fitting to 6.40 with the profile: 11 of 15 photos regressed, 3 improved and 1 was unchanged, the largest by +4.68, and 2 of the 8 rejected files were newly accepted. Per-file fitting therefore ships for this body. The 42 private photos are one photographer's scenes, 38 of them in the Standard creative style (the 12 RawDB files were not inventoried); revisit when a varied multi-photographer set exists.

## DNG previews with embedded lens corrections

A DNG with its own colour model and no non-identity profile tone curve uses the existing
`camera_preview::fit_dng_tone` path, including its eligibility and acceptance checks. There is
one preview fit. Files with a look table, a gain table map or an unusable preview keep their
existing behaviour.

When the file carries lens opcodes, that fit develops its sensor proxy through those opcodes
before reducing it: its camera preview already contains their distortion and vignetting
corrections. This uses the raw decoder's existing opcode implementation, including chained
warps. The separate proxy vignetting multiplier is skipped in this case. The editable source
still has lens corrections removed, so the pipeline applies them once through Enable Profile
Corrections. Developing this proxy requires a full-resolution demosaic; files without such
opcodes keep their binned proxy.

## Embedded vignetting correction (Fujifilm RAF)

The RAF decoder turns the maker note's vignetting data into a `FixVignetteRadial` correction, and the render applies
it (Enable Profile Corrections). The camera applied the same correction to its JPEG. Every per-file fit
(`fit_preview`, `monochrome_look`, the near-black tone fallback) therefore takes its sensor proxy through
`look_proxies`, which multiplies it by that gain as `fit_dng_tone` already did (`correct_vignetting`). Before
`LOOK_VERSION` 13 the RAF fit saw the uncorrected sensor: the tone curve learned the JPEG's corrected brightness, and
the render added the correction again. A lens-database profile (`LIGHTCRAFT_LENSFUN_DIR`, the downloaded lensfun data)
describes the lens, not what the camera did to its JPEG, so since `LOOK_VERSION` 26 it reaches the fit only in the
share the JPEG shows (`camera_vignetting_amount`): the camera's tone curve is monotone, so the share whose corrected
sensor ranks its pixels' luminance most like the JPEG wins (0 to 100 % in 5 % steps). The ranks are compared within
classes of similar sensor chromaticity (near-neutral and eight hue sectors), weighted by their pixel counts: a camera
that renders some hues brighter than others would otherwise read as vignetting where those hues gather toward the
corners. A CR3 proxy moved to its JPEG's framing gets the gain of the sensor position each pixel shows, including any accepted profile warp. A DNG's tone fit
(`fit_dng_tone`) takes a database profile in the measured share too. The whole correction is kept when nothing can
be measured: proxies of different sizes, fewer than 256 usable pixels (pixels clipped on the sensor or in the camera
JPEG, black and non-finite ones are left out, as are chromaticity classes under 32 pixels), a lens-warped sensor proxy whose source positions are unavailable; shares that rank alike keep the larger one. Within a class the camera's rendering is taken as alike, so two
saturations of one hue that it renders differently, one gathered toward the corners, can still read as vignetting.
With the whole profile, an ILCE-7M3 frame at f/2 with an FE 28mm F2 (lensfun: corners at 16 % of the centre) fitted
0.062 held-out RMS instead of 0.027 and rendered darker and orange. Its camera JPEG, with vignetting correction Auto
in the maker note, is measured as showing none of that correction relative to the raw, like the A7CR JPEGs in
[sony-lens-corrections.md](sony-lens-corrections.md). Of 91 CC0 corpus raws (all 37 ARWs, 19 ORFs, 15 PEFs, 20
NEFs), 10 get a lens database vignetting profile into their fit (7 Sony, 2 Olympus, 1 Nikon). The shares measured
are 0 % on two, 5 % on three (SLT-A33, ILCE-7SM2, DSC-RX1RM3) and 10–45 % on five, and the mean CIEDE2000 of the
central half of the render against the camera JPEG goes from 4.69 to 3.96 (6 better, 3 within 0.05, the SLT-A33 0.12
worse). The whole profile had made 9 of the 10 darker (0.4 to 8.5 L*), with small, scene-dependent colour shifts
(mostly lost chroma). Of the 35 corpus CR3s, 22 get a lens database vignetting profile into their fit; their camera
JPEGs show 0 to 100 % of it (median 45 %), the held-out RMS is lower on 21, and the mean CIEDE2000 goes from 2.86 to
2.62 (13 better, 5 within 0.05, 4 worse by up to 0.22). Their framing is estimated on the uncorrected sensor and came
out the same as on the corrected one for all 22.
`proxies` applies the gain before it moves the sensor into the JPEG's lens geometry, so each pixel gets the gain of the
position it samples, as in the render. The choice between the warped and the plain sensor (`alignment`) leaves out
the pixels the warp finds no sensor for. It used to read them as black, a false edge along the border that made the
warped candidate lose on some wide-angle shots with barrel distortion; neither change moved ΔE00 by more than 0.04 on
the photos below.

On 21 X-S10 photos the render was up to 0.3 EV brighter than the camera JPEG in the midtones (a wide-open blue-hour
shot) and up to 0.6 EV in the darkest 3 % of the pixels (ISO 12800 indoors). On 60 other X-S10 photos, picked at
random from one photographer's library and rendered without their sidecars, mean ΔE00 against the camera JPEG went
from 2.71 to 2.55: 32 improved by more than 0.1, none got worse by more than 0.05. The median luminance error per
quantile is now within ±0.04 EV, except +0.09 EV in the darkest 3 %. That rest comes from fitting on a 96 px proxy:
each proxy pixel averages a shadow's texture before the curve, while the render applies the curve per pixel. A fit
on a 4× finer proxy roughly halves it in a simulation, but the acceptance gates were set at 96 px.

## Camera profiles (pooled per model)

One photo can show too little of a colour for its own fit to learn it: in a second shot of the lime shirt only a few dozen proxy pixels show it, next to a hillside of foliage at the same hue that the camera renders differently, and the shirt stayed yellow (hue 68° against the JPEG's 82°; a 192-pixel proxy only reached 74°). `lightcraft-cli calibrate [--max N] [--out DIR] FOLDERS…` therefore pools the colour pairs of many raws per camera model (every format in the title above, issue #4061) — each against its own embedded JPEG, at a 192-pixel proxy, at most 4000 pairs per photo, files spread evenly over the folders — and fits one matrix (from white-balanced camera RGB, so no single photo's white point is baked in) and one hue/saturation/value table. Models need at least 5 usable photos.

Profiles are JSON files `<model>.json` in `$LIGHTCRAFT_CAMERA_PROFILES`, else `<config>/camera-profiles` (macOS `~/Library/Application Support/LightCraft/camera-profiles`); a local profile replaces a built-in one. Built-in profiles live in `assets/camera-profiles/` (listed in `assets/ATTRIBUTION.md`) and are compiled in, so the app, CLI and web build share them: ILCE-7M4, fitted to 597 photos (2.2 million colour pairs) shot in 2026, mostly with the Standard creative style and DRO Auto; ILCE-7CR, 125 photos, and ILCA-99M2, 144 photos (both below); ILCE-7RM5, 220 photos (Standard creative style); X-H2S, 201 photos; X-T4, 545 photos; NIKON Z 6_2, 296 photos; NIKON Z 8, 261 photos; NIKON D5300, 264 photos; NIKON D780, 255 photos; NIKON D750, 276 photos; NIKON D90, 102 photos (below). They hold aggregate colour statistics only. A photo of a profiled model takes its colour from the profile and fits only its own tone and chroma curves (picture styles vary per shot; with Sony's DRO on, that tone curve is then lowered as described below); the acceptance gates still apply. A rejected profile fit retries the photo's own colour and tone fit; when no look fits at all, the photo keeps the profile's colour (below). Files are read once per process and validated (version, bounded invertible matrix, table shape and finite data); a damaged file is ignored with a warning. The profiles folder's contents are part of the render cache keys, so thumbnails rendered before a profile existed are redone; smart previews built before keep their colour until rebuilt.


### Sony ILCE-7CR

Fitted from 125 usable photos of 131 ILCE-7CR ARWs (one photographer, September 2025 to September 2026, Standard creative style with DRO off, Lv3 or Auto; 127 uncompressed, 2 compressed, 2 lossless compressed), 448,230 colour pairs. Measured as above: rendered at 1200 px with `lightcraft-cli render`, mean CIE76 ΔE against each file's embedded JPEG at 200 px.

Without a profile, 123 of the 131 photos accept their own fit; the other 8 open with the neutral fallback at ΔE 6–26. For validation every fifth photo in sorted name order (26) was withheld and a profile fitted to the other 105 (100 usable). On the withheld photos mean ΔE went from 4.07 with per-file fitting to 3.29 with the profile. Both withheld photos whose own fit is rejected are accepted (ΔE 26.0 → 6.1 on a night scene, 6.2 → 5.5). Withheld photos whose own fit was accepted are about unchanged and move both ways: 12 of 24 improve, mean ΔE 3.06 → 3.08, largest regression 1.8. On that photo (gold tinsel bokeh) the profile turns a blue light blue again where the per-file fit had made it teal, but renders the gold slightly more saturated than the camera. With the final profile all 131 photos are accepted, and the 8 previously rejected ones land at ΔE 1.3–5.7; that comparison is in-sample.

The nine public raw.pixls.us ILCE-7CR files are one scene in every coding the camera writes (uncompressed, lossless compressed L, M and S, compressed, full frame and APS-C crop). They were not used for fitting. All nine accept their own fit at ΔE 1.3–2.1 and stay accepted with the profile, at ΔE 1.5–2.9 (mean 1.59 → 1.99). On this colourful daylight scene the per-file fit is already close. The subsampled M and S codings, which decode with unity white-balance gains, move most (2.0 → 2.8). This is a camera-JPEG look estimate like the others, not measured calibration or Lightroom parity.

### Sony ILCA-99M2

Fitted from 144 usable photos of 150 ILCA-99M2 ARWs (one photographer, seven shooting days, Standard creative style, DRO Auto, ISO 100–1600, compressed ARW, no in-camera distortion correction; Zeiss 24–70 mm F2.8 and 85 mm F1.4, Tamron and Sigma lenses), 501,511 colour pairs; the other six, one dark and nearly colourless indoor series, gave no usable colour pairs. Measured as for the ILCE-7CR.

Without a profile all 150 photos accept their own fit (ΔE 1.8–13.5). For validation every fifth photo in sorted name order (30) was withheld and a profile fitted to the other 120 (115 usable). On the withheld photos mean ΔE went from 5.11 with per-file fitting to 4.87 with the profile; 25 of 30 improve (by up to 0.8), the largest regression is 0.24. With the final profile all 150 photos stay accepted, mean ΔE 4.62 → 4.45 (in-sample). The one public raw.pixls.us ILCA-99M2 file (Standard, DRO Auto; not used for fitting) is accepted with and without the profile, ΔE 5.57 → 5.73. Seven shooting days are a narrow sample of scenes and light; this is a camera-JPEG look estimate like the others, not measured calibration or Lightroom parity.

### Canon EOS R7 and EOS R6 Mark II

With CR3 and CR2 input to `calibrate` (#1073), tried on one photographer's library (CR3, RAW and C-RAW, October 2025 to September 2026) and measured as above, against each file's own full-size embedded JPEG (6960 × 4640 R7, 6000 × 4000 R6 Mark II):

- Held out: 40 photos per body from different shoots, every fifth withheld (8 per body), profiles fitted on the other 32 (30 R7 photos with 107,286 colour pairs, 28 R6 Mark II with 93,200; both with a hue/saturation table). On the withheld photos the profile changes little: R7 mean ΔE 2.52 → 2.57 (median 2.37 → 2.25; 3 better, 3 worse, 2 unchanged; largest regression +0.51 on an almost colourless photo), R6 Mark II 6.12 → 6.09 (median 5.73 → 5.50; 3 better, 4 worse, 1 unchanged; largest regression +0.48, best gain −0.67). Mean ΔL\* 0.00 (R7) and +0.57 (R6 Mark II) either way. Not bundled.
- When this was measured the profile only replaced the colour inside an accepted per-photo fit (`fit_preview`), so a photo whose own fit was rejected rendered the neutral fallback with or without it (since `LOOK_VERSION` 14 it keeps the profile's colour, below): 2 of the 16 withheld photos (one per body), plus one with a black-and-white camera JPEG, rendered identically both ways. Unlike the ILCE-7CR, where the profile rescued every rejected photo, here it cannot.
- Library-wide (`--max 600` over 35,796 CR3s): 410 R7 photos (1.39 million pairs), 119 R6 Mark II (386k) and 38 EOS R100 (129k) gave profiles; 32 photos had no usable camera JPEG or colour (mostly moon, night and other near-colourless scenes) and one did not decode. The R6 Mark II writes its Exif model as "Canon EOS R6m2", the profile's file name too.
- Decoding: 4 of the R6 Mark II C-RAW files tried (3 of 40 sampled, 1 of 119 in the library run) are refused with "unsupported raw variant: Canon CRX adaptive QP value 172" (or 175) and open preview-only.

### Nikon Z 6II

Fitted from 296 usable photos of 299 Z 6II NEFs (one photographer, 2024 to 2026, Standard and Auto picture controls, lossless 14-bit, with the NIKKOR Z 20mm f/1.8 S, Z 24-70mm f/4 S and the AF-S 70-200mm f/2.8G on the FTZ), 1,099,207 colour pairs. The pairs were collected with Nikon's in-file distortion correction read and the sensor proxy following it (see "Lens-corrected camera JPEGs" above), since the camera corrects every JPEG from these lenses. Measured as above: rendered at 1200 px with `lightcraft-cli render`, mean CIE76 ΔE against each file's embedded JPEG at 200 px.

For validation every fifth photo in sorted name order (59) was held back and a profile fitted to the other 240 (237 usable). On the held-back photos mean ΔE went from 2.73 with per-file fitting to 2.54 with the profile (median 2.49 to 2.21), 43 closer and 8 farther, the largest by 0.64. With the final profile across all 299 photos it goes from 2.68 to 2.53, but that's in-sample. The few that get noticeably worse are ISO 25600 night shots (up to +2.5), where the camera JPEG's noise reduction changes the colour a lot and a per-photo fit does better.

The public raw.pixls.us Z 6II file (`nef-nikon-z6ii-lossless.nef`, Vivid picture control with the Z 24-200, not used for fitting) is accepted with the profile and goes from 5.37 to 5.25.

### Nikon Z 8

Fitted from 261 usable photos of 278 Z 8 NEFs (one photographer, 2023 and 2026, almost all Standard picture control, lossless 14-bit, with the NIKKOR Z 24-120mm f/4 S and the AF-S 70-200mm f/2.8G on the FTZ; the High Efficiency files can't be decoded and were skipped), 969,860 colour pairs, collected the same way as the Z 6II's with Nikon's distortion correction read. Holding back every fifth photo (55) and fitting the other four fifths, mean ΔE on the held-back photos went from 2.55 to 2.33 (median 2.31 to 2.16), 39 closer and 10 farther, the largest by 0.46. The public raw.pixls.us Z 8 file (`nef-nikon-z8-lossless.nef`, Z 14-24 f/2.8 S, not used for fitting) is accepted with the profile and stays about the same, 3.22 to 3.27.

### Nikon D5300

Fitted from 264 usable photos of 273 D5300 NEFs (one photographer, 2014 to 2017, mostly Standard picture control with some Portrait and Landscape, lossy 12-bit, nearly all with the AF-S DX 35mm f/1.8G), 964,687 colour pairs. On the 53 held-back photos mean ΔE went from 2.86 to 2.66 (median 2.78 to 2.60), 44 closer and 6 farther, the largest by 0.63. There's no public D5300 sample in the corpus to check it against.

The same was tried for the photographer's D700, D750 and D80 (another photographer's D750 profile, judged on edited photos too, is bundled: see *Nikon D750* below) (about 300 photos each) and it didn't help: on held-back photos the D750 stayed at 3.2 and the D700 and D80 got slightly worse, even fitting only their Standard (or normal saturation) photos. Their per-photo fits are already close and those bodies were shot with a mix of picture controls, so they have no profile.

### Nikon D780

Fitted from 255 usable photos of 300 sampled evenly from 1,093 D780 NEFs (one photographer; the other 45 had no usable camera JPEG or colour), 877,603 colour pairs, with a hue/saturation table and a pooled tone curve. Held out: 40 photos not among the 300, rendered unedited and compared with their camera JPEGs, mean ΔE 2.77 with per-file fitting, 2.67 with the profile's colour and 2.68 with its tone curve too (median 2.59, 2.62, 2.62); an earlier draw of 40 went from 2.49 to 2.38, and its one photo on the neutral fallback (ΔE over 8) got a look. The public raw.pixls.us D780 file (`nef-nikon-d780.nef`, not used for fitting) is accepted with the profile, 3.70 to 3.68. Underexposed by up to 3.7 EV and pushed back up it renders like a properly exposed frame of the same scene: the bracket measurements under *Spectral camera matrices and the order of precedence* below.

### Nikon D750

Fitted from 276 usable photos of 300 sampled evenly from 12,630 D750 NEFs (one photographer; 24 unusable), 961,345 colour pairs, with a hue/saturation table and a pooled tone curve. Against the camera JPEG, unedited, it is about even with per-file fitting: on 40 held-out photos mean ΔE 3.58 per file, 3.55 with the profile's colour, 3.58 with its tone curve (median 2.99, 3.13, 3.13); the public raw.pixls.us D750 file (`nef-nikon-d750.nef`, not used for fitting) goes from 3.08 to 2.53.

That comparison favours the per-file fit by construction (it is fitted to that very JPEG) and never edits the photo. It is bundled for edited photos: a backlit photo exposed for the sky (mostly near-black rock and blue sky, a child in a teal shirt) passes the per-file gates with a badly constrained matrix (blue row −1.20, −0.71, +2.83), which fits the JPEG's few colours as well as the profile's does (held-out RMS 0.0300 against 0.0296) but, with the shadows pushed (Exposure +1.3, Shadows +70, Highlights −40), renders the foliage olive and the shirt grey-blue; with the profile both come out as in the scene.

### Nikon D90

Fitted from 102 usable photos of the 107 shot with the Standard Picture Control among 3,557 D90 NEFs (one photographer; 5 gave tone only), 366,581 colour pairs, with a hue/saturation table and a pooled tone curve. The library is mostly Landscape (3,002 photos) and Vivid (395): a first fit to 300 photos sampled from all of it (289 usable, 245 of them Landscape) rendered reds, skin and yellows 2–3° redder and more saturated than a Standard camera JPEG, as another photographer's 340 D90 NEFs showed on #2093. A profile has one colour whatever the Picture Control, so it is fitted to Standard, the camera's default. Against the camera JPEG, unedited (mean CIE76 ΔE at 200 px), on 48 held-out Standard photos: 2.90 per file, 2.80 with the profile (median 2.71 both; 23 photos closer, 18 farther), 3.19 with the first fit; the public raw.pixls.us D90 file (`nef-nikon-d90.nef`, Standard, not used for fitting): 3.04 per file, 3.27 with the profile, 3.51 with the first fit. On a saturated red bag in sun (one of the held-out photos) the profile is the closest to the camera JPEG: ΔE on the bag 7.59 with its own fit, 5.67 with the profile, 6.52 with the first fit, which rendered it more saturated than the camera did.

## Measured camera looks (Fujifilm X-T4 film simulations)

A camera's picture styles do more than a colour matrix can. Fujifilm's film simulations render saturated colours
lighter or darker than their luminance alone predicts, and Classic Neg. tints its greys, cooler in the shadows and
warmer in the highlights. The form the starting look and the pooled profiles use (matrix, luminance-restoring
hue/saturation table, luminance tone curve, chroma curve) holds neither: fitted per film simulation to the charts below,
it reached medians of 1.1 to 3.1 ΔE2000 on photos, and 0.8 to 2.0 with a value-scaling table and per-channel curves
(95th percentiles up to 4.5). So each of the X-T4's nine colour film simulations is a **measured look**: a 3D lookup
from white-balanced camera RGB to the colour the camera writes, and a profile of its own (`look:x-t4/provia` to
`look:x-t4/eterna-bleach-bypass`) that the profile browser lists for X-T4 raws under "X-T4 looks, measured"
(`develop.profile` refuses one for any other photo, Paste, Sync, Auto Sync and presets leave such a photo its own
profile while carrying the other settings, and the profile menu (and `profiles.menu`) lists a look, in its favourites,
recent and groups, only where it renders; `crates/pipeline/src/looks.rs`, `crates/engine/src/camera_looks.rs`,
`assets/camera-looks/X-T4.json`). The names are plain words ("Vivid", "Muted"); each look's description, shown as its
tooltip, says which of the camera's film simulations it was measured from and that it is not made or endorsed by
Fujifilm. A DNG made from an X-T4 raw has no looks: its decoder develops it with the file's own colour.

**How they were measured.** The X-T4's USB raw conversion mode renders a raw in a chosen film simulation, so the camera
is the measuring instrument. Copies of the CC0 raw.pixls.us X-T4 file 3913 had their sensor data replaced by patches of
known colour, in the uncompressed layout `raf.rs` reads: six training charts with a regular grid of 3,906 colours over
18 exposure levels, each placed twice. The camera converted every chart into all nine looks in Adobe RGB (it renders
once and clips into its output space, and Adobe RGB clips half as many chart patches as sRGB or fewer). It corrects
distortion and vignetting as it converts; both were measured on chart grids and compensated, so patches read correctly
to the corners. Per look, a grid of 17 × 29 × 29 nodes over CIELAB (D50) of the camera colour, taken through the X-T4's
D65 forward matrix from `spectral_table.rs`, holds the camera's Adobe RGB output (gamma 563/256): the least-squares fit
to the patches with a second-difference smoothness penalty, a clipped output counting as a bound rather than a value.
No Fujifilm data, profile or software is used. The asset stores each node as three 16-bit numbers (steps of 1/8192,
under a thirtieth of an 8-bit level), packed losslessly in each look's `packed`: each number's difference from what its
neighbours before it on the grid predict, zlib-compressed and in base64 (`camera_looks::packed_codes` documents the
layout), 0.4 MB for the nine looks. The file format is version 2; version 1 also stored nodes as hexadecimal (`nodes`),
which LightCraft no longer reads.

**How they render.** A look is the whole rendering from scene to display, so it takes the place of the starting look's
tone map and chroma curve. In the finishing stage, after exposure, white balance, Highlights, Shadows, Texture, Clarity,
Dehaze, local adjustments and Calibration (which act on the scene colour, as they would on the camera's sensor), the
pixel is taken back to camera RGB and looked up. Contrast, Whites and Blacks then adjust the look's display colour as
they adjust a rendered photo (`ToneMap::display`, not applied at 0); from process V4, Contrast and Blacks are the
calibrated operators that follow it instead, as they follow the starting look (`light_v3`). Saturation, Vibrance, the
Colour Mixer, Colour Grading, the vignette, curves and grain follow as usual. Amount blends from the photo's starting
look (0 %) to the measured look (100 %). Looks render on the CPU, as LUT profiles do.

- **Camera colour.** A look needs the starting colour the decode applied undone exactly. An X-T4 raw starts from the
  bundled profile's matrix and hue/saturation table, and the table can map two camera colours to one: on a grid of
  object colours up to chroma 90, the worst 1 % come back from the decoded pixel more than 2.9 ΔE76 from the camera
  colour that produced it, up to 24, mostly yellow greens near hue 120 to 150, because another camera colour decodes to
  the same pixel. The plain decode also clips the channel a saturated colour has below 0 in Rec.2020. So a photo whose
  profile is a look is decoded with the matrix alone and keeps such channels (`files::load_vec_for_look`; the media cache
  keeps that decode apart from the plain one, so switching to or from a look decodes the photo again). Everything before
  the look, white balance and healing included, keeps them too, and a look renders on the CPU, so they reach it. For any
  render of that decode without a look (the other profiles' thumbnails, before and after, and the starting look that Amount
  blends with), the finishing stage first completes the starting colour as the plain decode has it: the table at the
  as-shot white balance, then the clip, then the edits (`looks::Starting`). At Amount 0 a photo so renders like the plain
  decode, whatever its white balance and local adjustments are. A look previewed on a photo decoded plainly, as in the profile browser's thumbnails while another
  profile is applied, undoes the table by a few fixed-point steps, which is close except in those colours.
- **Dynamic range.** At DR200 and DR400 the camera exposes the sensor one or two stops darker and brightens its rendering
  back, whatever dynamic range a conversion asks for. Unscaled, DR200 photos came out a stop dark through a look (a
  median of 9.3 ΔE2000 from the camera on 17 such photos). The decoder reads the dynamic range from the camera JPEG's maker note
  (`0x140b` AutoDynamicRange, `0x1403` DevelopmentDynamicRange when it was set by hand; on all 570 raws checked they
  agreed with the dynamic range the camera itself reported converting them at) and the look takes camera RGB scaled by
  it over 100. The per-file fit absorbs this into its tone curve today, which is why it only shows once a fixed rendering
  is applied; 62 % of the contributor's X-T4 raws are DR200. DR400 is not measured.
  A look file can specify the reference EV used to fit its looks (`raw_exposure_bias`). For the X-T5,
  the decoder's baseline exposure is the negative of the raw exposure bias in RAF header record `0x9650`, and
  `camera_looks::exposure` adjusts the raw by the difference from that reference. At DR100,
  the X-T5 records −1.72 EV from ISO 250 and −0.72 EV at ISO 125 and 200. Scaling by dynamic range alone
  made those ISO 125 and 200 photos a stop too bright (about 17 ΔE76 from the camera's conversion,
  compared with 0.9 to 2.4 ΔE76 for the fitted looks with the bias applied). Dynamic range scaling applies when either bias
  is unavailable, including for the X-T4, whose look file has no reference EV.
- **Scale.** Camera RGB is taken relative to the sensor's full range (16,383 at 14 bits), as the looks were measured, not
  to the white level estimated from a clipped frame (`white_from_data`), which sits a little below it.

**Validation.** Each look's limit was set before the results, from the camera's own looks: half the median distance
between the camera's renders of that look and of its nearest other look, at most 1.0 ΔE2000 (on held-out charts and on
photos separately). Photos are compared over flat areas: the mean colour of 8 × 8-pixel blocks on a 780 × 520 frame
whose lightness varies by less than 1 L* (standard deviation), with blocks touching a sensor channel above 95 % of white
left out, against the camera's conversion of the same raw. By this measure the camera's conversion and its original JPEG
differ by a median of 0.14.

| Look | Film simulation measured | Held-out charts, mean | Validation photos (489), median / 95th percentile | Sealed test photos (292), median / 95th percentile | Public raws (3), median | Starting look, validation photos, median |
|---|---|---:|---:|---:|---:|---:|
| Standard | PROVIA | 0.45 | 0.57 / 0.97 | 0.57 / 1.02 | 0.41 | 2.10 |
| Vivid | Velvia | 0.43 | 0.54 / 1.02 | 0.58 / 1.26 | 0.34 | 3.63 |
| Soft | ASTIA | 0.48 | 0.56 / 1.03 | 0.58 / 1.15 | 0.44 | 2.70 |
| Portrait Hi | PRO Neg. Hi | 0.42 | 0.53 / 0.95 | 0.56 / 0.98 | 0.41 | 2.96 |
| Portrait | PRO Neg. Std | 0.43 | 0.56 / 1.04 | 0.57 / 1.40 | 0.42 | 2.85 |
| Muted | Classic Chrome | 0.40 | 0.48 / 0.83 | 0.52 / 1.00 | 0.36 | 3.01 |
| Cinema | ETERNA | 0.44 | 0.59 / 1.07 | 0.60 / 1.28 | 0.48 | 3.38 |
| Negative | Classic Neg. | 0.43 | 0.50 / 0.89 | 0.51 / 0.92 | 0.37 | 5.42 |
| Bleach Bypass | ETERNA Bleach Bypass | 0.44 | 0.53 / 0.88 | 0.55 / 0.87 | 0.40 | 6.53 |

The held-out charts are six charts the fit never saw, with other colours and layouts, including charts of only dark
and only bright colours. The photos are the contributor's own X-T4 raws with enough flat area, chosen by script from
about 14,000 for colour, lighting, lens and ISO coverage. The looks are fitted from the charts alone; the photos were
split into a validation set and a test set before any look was measured on them, and the test set stayed sealed until
this form was final. Only these aggregate figures are shared. Photo and public-raw figures
are this implementation: `lightcraft-cli` exporting each raw through each look in Adobe RGB at a 1,200-pixel long edge,
with the embedded lens corrections on, clipped into sRGB as the camera clips (the camera's own sRGB JPEG is the
reference). They sit a median of 0.14 from the lookup applied straight to camera RGB read from the sensor and
framed through the camera's own lens correction, with 0.13 to 0.17 on each lens (XF16-55, XF70-300 and a 13 mm lens).
On 96 to 100 % of the photos where the camera's two looks differ by at least 0.4, each look is nearer the camera's
render of it than of its nearest other look.
Exported into sRGB directly, LightCraft maps colours outside sRGB in by desaturating them, where the camera clips them;
on the public raws that costs Velvia most (median 0.34 → 1.79) and barely changes ETERNA (0.48 → 0.47) and Bleach
Bypass (0.40).

Against the limits (PROVIA and PRO Neg. Std 0.61, ASTIA 0.64, PRO Neg. Hi and Classic Chrome 0.72, ETERNA 0.85, the rest 1.0): every look passes on both photo sets and on each of the public raws, and every 95th percentile in both sets is within 2.0. The lookup alone, without LightCraft's pipeline, passes on both photo sets (medians 0.45 to 0.54).

**Limits.** The X-T4 only: other bodies sharing its sensor may render alike but are not measured. The monochrome film
simulations, Grain, Color Chrome Effect, Color Chrome FX Blue and the camera's highlight, shadow, colour and sharpness
settings are not part of the looks (each is the camera's default). A smart preview holds the plain decode, and since
encoding version 5 (the X-T4) or 6 (the X-T5) also the matrix and table it was made with, so while the original is
offline a look is shown and exported from it approximately. A smart preview from before that has neither: the photo is
shown with its starting look, the Edit and Profiles panels say so (`profiles.menu` as `notice`), and an export fails
until the original is back or another profile is chosen. Version 7 adds the second reading of an X-T4's as-shot white
(process V55, issue #1364). Only the previews of raws from a camera with measured looks are
rebuilt for versions 6 and 7; the previews of every other photo stay as they are. Convert to DNG skips a photo with a look, which would lose it. A colour or luminance range mask
selects on the look's decode, whose saturated colours differ a little from the plain one's. A photo with an AI-denoised picture is decoded plainly,
and so is every photo in the web build, which has no separate decode for looks: their looks undo the table
approximately. So does a look previewed on a photo without one, in the loupe while it is hovered and in the profile
browser's thumbnails: a preview renders from the photo's own decode, so moving over a look doesn't replace
that decode in memory, and setting the look decodes for it. HDR renders show a look in SDR range.

## Fitted looks (Fujifilm X-T5)

The X-T5's eleven colour film simulations (the X-T4's nine plus REALA ACE and Nostalgic Neg.) are stored in the
same packed format as the X-T4's (`assets/camera-looks/X-T5.json`, listed under "X-T5 looks, fitted").
X RAW STUDIO had the connected camera convert 80 of the contributor's X-T5 raws in each film simulation at DR100,
with the camera's other settings at their defaults. A script selected the raws from 58 shoots for light colour
and ISO (125 to 12,800). The fit used 62 raws and held out 18 from 12 other shoots.

- **Starting grid.** Per simulation, a profile in the starting look's form (matrix and hue/saturation table, then a
  tone and chroma curve pooled over the photos as their median on the exposure-bias-corrected scale) is baked into
  the grid (`crates/engine/examples/bake_look.rs`). This form was the limit found for the X-T4 above: 2.86 CIE76 dE
  mean on the held-out photos.
- **Node fit.** The `probe_look` example swaps a look for one whose nodes hold their own CIELAB coordinates; trilinear
  interpolation reproduces that exactly, so a 32-bit linear export through it holds, per pixel, the colour the app
  hands the look, after decoding, lens corrections, capture sharpening and the exposure bias: not as CIELAB numbers, but
  as L/100 and a and b scaled from the grid's range to 0..1, each raised to 563/256 (the looks' Adobe RGB gamma).
  `tools/fit_look.py` reverses both steps, pairs those with the camera's conversions shrunk to 300 px (edges and
  borders left out, where the two lens corrections and resamplings differ) and fits every node by least squares with a
  second-difference smoothness penalty, the starting grid as a weak prior where the photos have no colour. The
  smoothness weight was chosen on 12 of the 62 (PROVIA).

On the 18 held-out raws, exported by `lightcraft-cli` at a 1,200-pixel long edge and compared with the camera's sRGB
conversion at 200 px (the median over photos of each photo's mean ΔE2000; a coarser measure than the X-T4's flat
blocks, so not directly comparable with its table):

| Look | Film simulation | LightCraft's starting look | Starting grid | Fitted |
|---|---|---:|---:|---:|
| Standard | PROVIA | 3.24 | 2.15 | 1.16 |
| Vivid | Velvia | 4.64 | 2.39 | 1.31 |
| Soft | ASTIA | 3.68 | 2.20 | 1.20 |
| Muted | Classic Chrome | 4.39 | 2.26 | 1.03 |
| Natural | REALA ACE | 3.70 | 2.23 | 1.19 |
| Portrait Hi | PRO Neg. Hi | 4.36 | 2.23 | 1.08 |
| Portrait | PRO Neg. Std | 3.53 | 2.11 | 1.06 |
| Negative | Classic Neg. | 6.74 | 3.67 | 1.04 |
| Nostalgic | Nostalgic Neg. | 3.55 | 2.45 | 1.24 |
| Cinema | ETERNA | 3.31 | 1.98 | 1.04 |
| Bleach Bypass | ETERNA Bleach Bypass | 7.16 | 2.53 | 0.90 |

Every held-out photo is nearer the camera in every simulation after the node fit (ΔE76). The largest error
is 3.5 ΔE76, on a warm ISO 2,500 frame (Velvia). The nodes were first fitted in October 2026, through a decode that
clipped channels below 0, and fitted again in December through the current one; on the held-out photos the two fits
measure alike (medians within 0.02). The fit covers the X-T5 at DR100. DR200 and DR400 rely on
the exposure bias correction, and colours absent from the 80 photos rely on the starting grid. The limits
above on monochrome simulations, camera effects and rendering also apply.

## Sony Dynamic Range Optimizer (DRO)

Sony bodies apply DRO, a local tone operator that brightens darker regions, to their JPEG (and the preview embedded in the ARW) only; the raw data are unchanged, and the factory default is DRO Auto. The tone curve fitted to that JPEG carried the brightening into the raw's starting look, so DRO photos opened lighter than in Lightroom, darktable, Photomator or Affinity, which develop the raw without it (issue #244). On 24 ILCE-7CR photos (Standard creative style) with Lightroom 9.5.1 default exports, mean L* at 200 px: with DRO off, Lightroom matches the camera JPEG (+0.15 L*, all within ±1.4) and LightCraft matches Lightroom (−0.19 L*, median ΔE76 3.6); with DRO Lv3 or Auto (8 photos), Lightroom is 2.4–10.7 L* darker than the camera JPEG and LightCraft followed the JPEG, +6.4 L* from Lightroom (median ΔE76 7.5). The tone curves fitted to 131 ILCE-7CR photos show where: at scene luminance 0.01, 0.02, 0.05 and 0.1 the median DRO Lv3/Auto curve is 8, 10, 9 and 6 L* above the DRO-off one, and from 0.3 up they agree.

The ARW decoder reads the setting from maker-note tag `0xb025` (ExifTool's Sony tag documentation: 0 Off; 1 Standard, 2 Advanced Auto, 3 Auto, 8–12 Advanced Lv1–5, 16–23 Lv1–8; other values are treated as unknown). It was present on all 264 Sony raws checked (98 bodies, DSLR-A100 to ILCE-7CR); the second tag of that name, `0xb04f`, only says off or on and is missing on the older bodies. With DRO on, the look keeps the colour fitted to the JPEG (matrix, hue/saturation table, chroma curve) and its tone curve is lowered, knot by knot, to Sony's curve without DRO wherever that is darker (`assets/camera-tone/sony-dro-off.json`, listed in `assets/ATTRIBUTION.md`). Past its last knot a curve continues as a shoulder whose rate comes from its last two knots, so the second-last knot is lowered only as far as keeps that shoulder at or below the fitted one; the result is never brighter than the fitted curve at any scene luminance. Sony's curve is quantile-matched, as one photo's tone is, over the pooled pairs of 12 CC0 raw.pixls.us ARWs shot with DRO off and the Standard creative style on 10 interchangeable-lens bodies (ILCE-3500, -5000, -6600, -7M3, -7S, -7CR, -9M2, ILCA-77M2, SLT-A57, NEX-F3; the file lists their URLs and SHA-256); pooled the same way from 55 private ILCE-7CR photos with DRO off, the curve differs by at most 1.2 L* between scene luminance 0.01 and 0.5. DRO only brightens, so the photo's own curve bounds the curve without it from above: the 1″ compacts map raw values darker (with DRO off, the DSC-RX100M2, -RX100M5 and -RX10M4 curves lie 8–16 L* below Sony's at scene luminance 0.18) and keep their own curve where it is the darker one. Photos with DRO off or unknown, and other makers, are unchanged.

Measured before → after (mean L* and CIE76 ΔE at 200 px): on the 24 ILCE-7CR photos with Lightroom references, the 8 with DRO on go from +6.4 L* (+4.4 to +10.5) to +0.8 L* (−0.4 to +1.9) against Lightroom's default, median ΔE 7.5 → 3.3; by Lightroom lightness band (L* 0–25, 25–50, 50–75, 75–100) they now differ from it by +2.3, +1.4, −0.8 and −3.0 L* (before +7.8, +9.4, +3.8, −0.8), like the 16 with DRO off (+2.5, −0.1, −2.0, −3.2), which render byte-identically. Of all 131 ILCE-7CR photos, the 56 fitted with DRO on now render 6.1 L* darker than their camera JPEGs on average (0.3 lighter before), as Lightroom renders the measured ones 5.7 L* darker; the 71 with DRO off are byte-identical. Of 116 CC0 Sony files from 100 bodies, 79 were shot with DRO on (71 of them Auto); the 57 changed of the 69 fitted ones render 2.1 L* darker on average (at most 10.8), the 12 others (six compacts, four ILCE-7M4 shots in Vivid, an ILCE-1 and an ILCE-7RM4, whose own curves are already darker) and all 35 DRO-off files are unchanged. The issue's ILCE-7M3 file goes from +0.8 to −6.5 L* against its camera JPEG. Applied to photos shot with DRO off, whose JPEG shows the camera's own curve, the rule would move the 68 fitted ILCE-7CR photos by −0.4 L* (median; at most −4.1) and 25 of 28 fitted CC0 ones by at most −1.8 L*; the exceptions are an ILCE-3500 (−4.7) and the cine bodies FX3 and FX30 (−7.2 and −5.1), whose picture profiles are not the Standard style.

Picture styles other than Standard are lowered to the Standard curve too where it is darker; Lightroom ignores them as well. Nikon Active D-Lighting, Canon Auto Lighting Optimizer and Fujifilm D-Range settings are likely to have the same effect and are not handled yet. Render cache version 23 redraws thumbnails; smart previews built before keep the brightened tone curve in their header until rebuilt.

## Spectral camera matrices and the order of precedence

For 52 camera models LightCraft has colour matrices fitted to the camera's measured spectral sensitivities
(`crates/raw/src/spectral.rs`, generated into `spectral_table.rs` by `tools/spectral_camera_table.py` from
[rawtoaces-data](https://github.com/AcademySoftwareFoundation/rawtoaces-data) v1.1.0, Apache-2.0): 22 Canon, 11 Nikon,
11 Sony, 3 Fujifilm and 5 others, plus the other names rawtoaces-data lists for them (EOS Rebel T3i and Kiss X5 for
the EOS 600D; bodies it lists as sharing a sensor, such as the GFX100S with the GFX 100), and the bodies `SAME_SENSOR`
in `spectral.rs` adds by hand because the table is generated: Fujifilm's 26.1 MP X-Trans CMOS 4 bodies take the X-T3's
(X-T30, X-T30 II, X-Pro3, X100V, X-E4, X-M5) or X-T4's (X-S10, X-S20) matrices. Without them an X-T30 raw whose camera JPEG was shot in Acros
(black and white) got its tone curve on the muted neutral fallback, with a grey sky where the scene had a deep blue
one. Per model the generator fits,
under CIE Standard Illuminant A and under D65, a white-preserving 3×3 from white-balanced camera RGB to XYZ by the
least mean CIE76 error over rawtoaces-data's 190 training reflectances, and writes DNG `ColorMatrix1/2` and
`ForwardMatrix1/2`. The existing DNG colour model then interpolates them for the file's as-shot white, which the
vendor white-balance multipliers give through the same matrices. No number comes from Adobe or from a raw decoder.

A raw starts from the first of these that is available (`camera_preview::starting_colour`):

1. the file's own colour matrices (DNG);
2. a camera profile for its model (bundled or local), with tone and chroma fitted to the file's JPEG;
3. the file-local fit to its own JPEG described above;
   When the full look fails and there is no camera profile, a model with spectral matrices takes their colour instead
   of the generic one in its partial look (see "A partial look in the measured colour" above); accepted full fits
   render as before;
4. the model's spectral matrices, with LightCraft's default tone curve and no JPEG fit;
5. the neutral fallback.

A photo whose profile is a measured look takes the same starting colour, decoded with its matrix alone and without a
camera profile's hue/saturation table: the look's finishing stage undoes that colour exactly, and a render of the photo
without a look applies the table there instead (see "Measured camera looks").

When no look fits a photo of a profiled model (step 2 and 3 both fail: a black-and-white JPEG has no colour, a dark one too few colour pairs), it keeps the profile's colour, with the tone curve fitted alone to its JPEG when that passes the checks of the black-and-white JPEG paragraph above (continued along the profile's pooled tone curve when it has one, below), else the pooled tone curve whole, else LightCraft's default tone curve (`with_profile_colour`). Without a profile, a black-and-white JPEG gives 4 and 5 the tone curve fitted to it. Without a profile, if every existing JPEG fit fails, a near-black frame may take the guarded tone-only fallback described above, after its spectral or neutral colour has been chosen.

Before this, such a photo fell to 4 or 5 and the profile did nothing for it. Measured on two bracketed bursts of one NIKON D780 scene (a colourful woven runner in low sun, ISO 100, f/8, frames 1.1 to 3.7 EV under the burst's brightest, each rendered with Exposure raised by its measured offset and compared with the brightest frame, CIEDE2000 and chroma of the colourful areas), with a local profile pooled from 255 of the photographer's D780 photos: the five frames 2.8 EV or more under have no look (their camera JPEGs are nearly black) and rendered at 35-48% of the reference's chroma with hue off by up to 9° whether or not the profile existed; with the profile's colour kept they render at 88-99% of it, hue within 5°. Frames up to 2.3 EV under fit a look and are unchanged. The pushed frames remain 4-7 L\* darker than the reference: a dark photo's tone curve is fitted to its shadows only (or is the default curve), which the profile's colour doesn't change (the pooled tone curve, next, does).

**A pooled tone curve.** A photo's tone curve only reaches as far as its JPEG's own pixels: a dark photo's ends in the shadows, and past its last knot `CameraTone::apply` goes on as a bounded shoulder whose rate comes from the last two knots. Push such a photo's exposure up and most of it lands on that shoulder. `lightcraft-cli calibrate` therefore also pools tone samples (white-balanced camera RGB → the camera JPEG's luminance, every proxy pixel whose sensor channels are above 0.0001 and whose JPEG luminance is in 0.0003-0.85; the floor applies before the profile's matrix, so channels the matrix sends negative stay in the luminance, as in the render, at most 4,000 per photo; a photo too dark or colourless for colour pairs still gives these, without counting toward the profile's photos, and a black-and-white camera JPEG gives none), and after fitting the matrix fits one curve through it by quantile matching (`fit_profile_tone`): every photo went through the same camera curve, so the pooled scene and JPEG distributions are still one monotone map apart, and dark photos supply the shadows while bright ones supply the highlights (picture styles and Active D-Lighting are averaged). The profile stores it as `tone` (absent in profiles fitted before; of the bundled ones the NIKON D780, D750 and D90 have one). A photo of the model whose look takes the profile's colour keeps its own curve up to its last knot and from there follows the pooled curve, faded from its own level over 1 EV (`extend_tone`; to make room in the curve's 32 knots it drops the photo's knots its curve needs least, by at most one 8-bit code where the JPEG taught it, using fewer extension knots or keeping the photo's curve as fitted otherwise: `thinned_knots`, `LOOK_VERSION` 17); a look fitted with the photo's own matrix (the profile's colour rejected) keeps its curve as fitted, since the pooled one maps luminance through the profile's matrix (`with_pooled_tone`, `LOOK_VERSION` 16); a photo no look fits continues its tone-only curve along the pooled one in the same way, or takes the pooled curve whole instead of the default one when no tone-only curve passes.

On the same D780 brackets with the profile refitted with its tone curve (255 photos), the pushed frames match the reference's lightness: ΔL\* −0.2 to +0.5 for every frame (−1 to −7 before), median CIEDE2000 in the L\* 40-70 band 0.9-2.6 (2.0-13.5 before), hue within 5°. Colourfulness in the second burst comes out 16-28% above the reference in midtones. On 40 D780 photos the profile never saw, rendered unedited and compared with their camera JPEGs, the curve changes nothing that matters: mean ΔE 2.67 with the colour-only profile, 2.68 with the curve (2.77 without a profile), mean ΔL\* +0.71 → +0.73, one photo worse by more than 0.25 (0.38).

The spectral matrices replace the neutral fallback, and the generic colour of a partial look when the full fit fails
and there is no camera profile: a photo whose full JPEG fit is accepted (with or without a profile) renders exactly
as before, and a covered model takes its spectral matrices only when that fit fails the gates or the file has no
usable JPEG. White balance of a covered model is in Kelvin through its matrices whichever
look it got (above, issue #730), and so is that of a model whose presets give the scale; for every other raw
without matrices of its own it stays relative to the as-shot look (`Photo::relative_wb`). `lightcraft-cli calibrate`
still pools the uncorrected camera colour of covered models, so a profile can be fitted for them.

The spectral matrices are measured against the camera JPEG only where the full fit fails (the partial look above:
one R50 photo, one X-E4 photo). No measurement against an accepted file-local fit is recorded here yet. Whether they
should come before the full file-local fit for these models is open until one is.

## Smart previews and the look version

**Before downgrading**, check that you can reconnect your originals. Smart Preview names now include the RAW interpretation for all RAW formats, including DNG and ORF. An older build that looks up previews by file content alone may miss them. Catalog format 30 protects the infrared setting from older writers. For builds that support only format 29 or earlier, [restore the pre-upgrade catalog](catalog-persistence.md#going-back-to-an-older-version) first. Reconnect originals and run Build Smart Previews in the older build before going offline.

**After upgrading**, cached renders, grid thumbnails and loupe previews of RAW photos other than ORF that open from their embedded JPEG are keyed by that interpretation too, so the ones cached before the upgrade no longer match and are drawn again once. This is the same one-time cache loss as a render cache version bump. Photos developed from their sensor data keep their cache hits. If such a photo's original is offline and it has no Smart Preview, its grid thumbnail and loupe preview cannot be redrawn until the original is reconnected.

A smart preview keeps the result of the fit twice: the colour matrix is baked into its pixels and the tone and chroma curves are stored in its header. When the fit changes, a preview built earlier keeps the old look until it is rebuilt, and the render cache version does not reach it (renders are keyed on the library's files, proxies are files of their own).

Version 27 introduced resolved-profile geometry for non-CR3 files. Version 28 extends it to eligible CR3s for file-local fits, pooled calibration and merge/DNG colour tags. Render cache version 89 invalidates thumbnails fitted with the earlier geometry. Existing Smart Previews keep the lens database identity recorded when their originals were decoded.

The fit therefore has a version, `LOOK_VERSION` in `crates/engine/src/camera_preview.rs`, and every smart preview records the version that wrote it in its header line (`look_version`). **Bump the constant in any change that makes the fit give a different result for the same file**: the matrix, hue/saturation, tone or chroma fit, their gates and fallbacks, or how a camera profile feeds them. Changes that leave the fitted look alone don't need it. A header without the field (everything built before it existed) counts as version 0, and so does a value that is not a non-negative integer; a value from a newer build is left alone.

A proxy older than the constant is brought up to date by the existing Build Smart Previews path (`smart_run`), which also repairs damaged proxies:

- only proxies of raws that take the per-file look (`file_local_look`: ARW, NEF, RW2, RAF, CR3, CR2, PEF, SRW, ORF…) go stale; the fit never reaches JPEG, PNG, TIFF or DNG proxies, which are never rebuilt for it;
- when the library is opened and its smart previews folder has not been checked at this `LOOK_VERSION` (the `look-version` marker file in the folder), a background thread looks at those proxies, rebuilds the stale ones from their originals and then writes the marker, so the scan runs once per version bump, not at every opening (no proxy is created, nothing is shown, the UI never waits on a drive);
- Build Smart Previews does the same for the photos it is run on (`refreshed` in its result), whatever the marker says;
- when the original can't be read (offline drive), the proxy and its curve are kept exactly as they are (`staleKept`). The old version in its header is the mark: the next Build Smart Previews with the original online rebuilds it. A rebuilt proxy carries the current version, so nothing is rebuilt twice. A proxy is only ever rebuilt from the original, never from another proxy;
- the check when the library is opened treats an original that a cloud folder keeps online only like an offline one, since reading it would download it; Build Smart Previews reads it;
- the two decode outside the write lock, then recheck the folder and proxy identities under that lock before writing.

Older RAW Smart Previews may have a content-only name. LightCraft can still use them when their stored decoder
facts agree with the catalog, except that a sensor ORF also needs the current decoder identity. For content-only
previews made before version 3 of the Smart Preview format, LightCraft uses the catalog in place of missing
decoder facts only for non-ORF RAW photos recorded as sensor-derived. Such a file cannot show whether it holds
sensor pixels or the embedded preview's, so when Reload from Disk, Recheck Preview-Only Raws or Relink promotes a
preview-only photo with such a file to sensor decoding, a verified sensor Smart Preview is built from the original first. The
promotion waits (the photo stays preview-only) if that build fails, or if the Smart Previews folder was
changed meanwhile. A chosen folder that can't be read (an unplugged drive) does not hold back a RAW other than
ORF: it is promoted without a replacement, and a content-only preview there without decoder facts is not used
afterwards. An ORF waits for that folder on Recheck Preview-Only Raws, because its preview-derived Smart Preview
there is still to be moved. Only the promotion waits: Reload from Disk, Recheck Preview-Only Raws and Relink still give the
photo the file's other facts (size, content hash, dimensions, metadata and lens data, but no sensor white balance),
and report the reason as a warning (Reload `warnings`, Recheck `deferred`, Relink `warnings`). Relink also updates the
photo's path. The catalog records
the promotion and requires decoder facts from then on, including after reopening the library or moving its Smart
Previews. An older catalog may have recorded a photo as sensor-derived without recording its earlier interpretation.
The opening scan runs again (`PROXY_LAYOUT` 2) and rebuilds these proxies from available originals. While the original
is offline, legacy pixels with unknown provenance may still be used for those older records. To repair an unusable preview,
reconnect the original and choose **Build Smart Previews**. When the original is offline,
the opening scan leaves the file in place and finishes so it need not scan the whole library on each open.

A raw's proxy also holds the source its decode made, which the fit does not decide: previews of sensors too small to
bin at preview size are demosaiced like full-size developments. `SOURCE_VERSION` in `crates/engine/src/smart.rs` is
that decode's version, recorded as `source_version` (missing or malformed: 0). **Bump it in any change that makes a
raw's decode give different pixels at preview size** (the demosaic, highlight reconstruction, the colour model); the
render cache version covers renders and in-memory sources, not proxies. Every raw developed from its sensor data goes
stale for it, with or without the per-file look (DNG proxies too); the opening scan and Build Smart Previews treat it
as they treat the look version, with a `source-version` marker of its own. Version 1 is #1328's white-balanced
demosaic. When both versions change in one release the scan runs once, and a rebuilt proxy carries both.

A proxy whose look or source version, or whose encode version (`enc`), is newer than this build's is never rewritten,
even when another of its versions is older: not by the opening refresh, and not by Build Smart Previews (it counts as
`newerKept`). A build that knows both versions brings it up to date; Discard Smart Previews removes it. The
`look-version` and `source-version` markers only move up. `RENDER_CACHE_VERSION` 84 redraws cached full-size renders
for this decode change (83 is reserved by open #3943).

## Photo Merge

A merge (HDR, panorama, HDR panorama) writes a linear DNG of the sources' camera RGB, with the reference frame's colour
tags. A raw without colour matrices of its own has none to give, so its merge used to render with no camera colour: an
HDR merge of CR2s came out green and dark (issue #965). Each source now goes through `starting_colour` as when it is
opened alone, and `starting_colour_tags` writes the result as DNG tags: one forward matrix (from the camera transform,
which already holds an accepted JPEG fit's matrix; a look's own matrix, when it has one, goes on top) with `AsShotNeutral`, the look's brightness of white as baseline exposure, its
hue/saturation table as `ProfileHueSatMap` and its tone curve as `ProfileToneCurve`. Raws with their own matrices (DNG)
keep their tags. Without a look the tags give the colour the raw falls back to (spectral matrices or the neutral
fallback).

The colour matrices declare the white balance the source shows (`files::WbScaleOf::dng_white`), so the DNG opens at the
source's As Shot temperature and tint and a white-balance edit starts from there: the camera's measured matrices
(`lightcraft_raw::spectral`) when they give the source's scale, which reads every white as the source does; else a
matrix under which the as-shot neutral is the white the source's scale shows (Sony's presets' reading, an X-T4's
corrected one, 6500 K / 0 on the relative scale, the file's own white otherwise). A DNG made from a photo on a process before
V55 declares the white that process reads, so the photo's settings mean the same on it. The forward matrix is used only with the as-shot neutral, so the
render at As Shot doesn't depend on them. A colour matrix derived from the forward matrix, as first written, declared
wherever the look and the generic camera model put the white: merges of real ILCE-7M3 brackets opened at 6113–7307 K /
+115 where the ARWs show 3932–5268 K / +7, and any white-balance edit turned them green (CIEDE2000 11–13 against the
ARW at the same Temp/Tint). With the measured matrices they open at the ARWs' As Shot, and the same Temp/Tint renders
within CIEDE2000 0.8–1.7 of the ARW for most changes, about 5 for the largest (5268 → 3200 K, 3932 → 6500 K): the ARW
adapts its fitted look with Bradford, the DNG rebalances in camera space.

The DNG renders close to, not exactly like, the source: a DNG hue/saturation table doesn't keep each pixel's luminance
as the fitted table does, and the chroma curve has no DNG tag, so it is left out. On two CC0 CR2s (EOS 550D, 40D), an
HDR merge of three copies of the photo against the photo alone (200 px, CIE76): mean ΔE 1.07 and 0.47, 95th
percentile 2.65 and 1.15 (26 and 23 before, with no colour tags; 1.47 and 0.66 with the table left out too).

A raw whose white balance is only in its vendor multipliers (CR2, NEF, ARW…) has no `AsShotNeutral` of its own, so a
frame carries the multipliers (`Frame::wb_multipliers`) next to its colour tags. A panorama, and an HDR merge from its
inputs, takes its white balance from the frames that are in it: the median R/G and the median B/G of their multipliers
(the mean of the middle two for an even count; frames without usable multipliers, or outside the panorama, do not
vote), written as `AsShotNeutral`, the reciprocal. Any `AsShotWhiteXY` of the source is dropped with it: a reader takes
it first, and the DNG spec has the two exclude each other. So the result is balanced for what the camera measured for
most of its frames, not for whichever frame came first; an HDR panorama's merged brackets vote with their bracket's
median. With no multipliers anywhere (DNG sources) the reference or first frame's tags are kept as before. For frames
balanced alike this is the neutral `starting_colour_tags` already wrote, so the merged DNG renders as before; it matters
when the camera balanced the frames differently, and for a caller that loads frames without a colour hook
(`load_frame`), whose raw frames carried no white balance at all (issue #1144).

## Nikon crop and preview colour metadata

Nikon maker-note `CropArea` (0x0045) supplies the default `[left, top, width, height]` crop. The decoder validates the rectangle against the active sensor area and falls back to that area for missing or invalid values. The CFA origin is unchanged; cropping follows demosaicing.

An embedded JPEG with neither ICC nor EXIF metadata uses Nikon maker-note `ColorSpace` (0x001e: 1 = sRGB, 2 = Adobe RGB). This fallback is applied before transfer decoding and resizing, and used by quick previews, preview-only RAW and the existing camera-look reference decode. A JPEG's own metadata takes precedence. No fitting algorithm, training split, highlight reconstruction or white-balance control changes are included. Render cache version 12 invalidates older previews.

Synthetic tests cover crop bounds/CFA preservation, colour-space tags, fallback transfer decoding and metadata precedence. A private Nikon Z 8 sample reports an 8256 × 5504 default crop from an 8280 × 5520 sensor. No private sample or Adobe asset is included.

### Samsung SRW

Samsung SRW decoding (uncompressed files) supplies the as-shot white-balance multipliers from the maker note and no colour
matrix, so SRW takes the same fit, gates and relative white balance.

### Canon CR2 and Pentax PEF

CR2 and PEF decode without a camera colour matrix too, but were left out of the fit until issue #310 (CR2 files opening
flat and desaturated: the camera's preview first, then the neutral fallback). They now use the same fit, gates and
relative white balance. This change was not measured on the corpus: the gates keep the fallback for any file whose fit
doesn't pass, so a file can only stay as before or move closer to its camera JPEG. Per-model numbers are still to come.

### Olympus ORF

The ORF decoder supplies the as-shot white balance (ImageProcessing `WB_RBLevels`) and no colour
matrix, so ORF takes the same fit, gates and relative white balance. The reference is the camera's preview JPEG (on the
E-1 the 1280 × 960 one the maker note points to). All three uncompressed reference files are accepted (held-out RMS against
the neutral fallback): E-1 0.126 → 0.014, E-400 0.087 → 0.022, XZ-2 0.061 → 0.023. Supported [compressed ORFs](orf-compression.md)
also develop from sensor data. Against Lightroom Classic's render of a CC0 E-1 photo (2000 px, ΔE00 of the
unedited render) the starting look moved from 11.25 to 8.30. Lightroom frames that E-1 file about 4 × 11 sensor pixels
differently from the crop the file records (`CropLeft`/`CropTop` 36, 34); the file's own crop is kept.

### Database identity and DNG colour tags (PR #2675 review)

Each loaded lens database snapshot is immutable. Its matching and calibration values, including profile order,
form a semantic identity in camera-look render/view cache keys and smart-preview headers and scan markers.
A reload with the same matching and calibration data preserves the identity and leaves current previews valid.
When that data changes, affected fitted smart previews become eligible for rebuilding once their originals are available.
Existing offline proxies remain readable. A missing legacy identity triggers a new check. Proxies from newer
fit or encoding versions retain their downgrade protection.
Smart-preview builds decode the original afresh and capture its database identity before decoding. A reload
or replacement during decoding rejects that write; a later change during encoding leaves the captured identity
on the proxy so it can still be recognized as stale. A scan interrupted by a database change does not mark the
new database as checked. Existing destinations remain untouched when a build is rejected.

DNG conversion and merge resolve the file's own lens warp and correction before removing lens opcodes from the
colour-only sensor fit. The opcodes remain in standalone DNGs and in merge reference corrections.
The DNG colour fit retains only file-owned vignette gains: an external database vignette is not
stored with those sensor samples. External correspondence geometry remains available; normal
photo and pooled fits keep their existing vignetting. Synthetic tests
exercise the production database lookup in a fresh child process, file-warp precedence and merge callback ordering;
they add no real-photo validation beyond the historical evidence above. Profile proposals below 0.90 training
agreement now skip the unnecessary original-side scan; thresholds are unchanged and no timing improvement is claimed.
