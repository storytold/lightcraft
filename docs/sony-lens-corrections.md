# Sony in-file lens corrections

> **Last reviewed:** 2026-11-17

Sony cameras write the lens's distortion, lateral chromatic aberration and
vignetting into every ARW: three radial tables (11 or 16 knots), the camera's
menu setting for each, and, for vignetting, the capture gain the camera applied
to the stored samples. LightCraft reads them with **one general rule per
correction**, the same for every lens and body. There are no per-lens
calibrations: a file the rule cannot read is marked unsupported and the lens
database (Lensfun) stands in, as it does for other makers.

Optics ▸ Enable Profile Corrections turns distortion and vignetting on or off,
and its Distortion and Vignetting amounts scale them like any profile; Optics ▸
Remove Chromatic Aberration applies the file's lateral-CA map (for other files
it estimates CA from the image), as in Lightroom. A raw with its own corrections
imports with both on. The Optics panel names the source: "from the file", or
the lens database with "this file's own corrections are not supported".

## Camera menu settings

Sony never warps or shifts the stored samples for distortion or lateral CA: the
camera's Off, Low or Auto setting only says whether its own JPEG was corrected,
and the tables describe the lens either way. LightCraft corrects both whatever
the setting was. Only a record that says "no correction parameters available"
(manual and many adapted lenses) is left alone.

Vignetting is different: with Shading on Auto or Low the camera multiplies the
stored samples by its capture gain. LightCraft removes only what remains (below).

## Distortion

The table's words are a relative radial scale (Q14, 16384 = 1) at evenly spaced
output radii from the centre to the corner of the camera's reference rectangle.
LightCraft fits a DNG `WarpRectilinear` to it (or a degree-14
`WarpRectilinear2` for moustache curves the four-term warp cannot follow within
0.25 px at 1440 px). Newer bodies also write an alternate 19-knot record; it is
read the same way with its crop-first radial map.

The conversion names no camera and no lens. Everything it needs is in the file:
the knot count, the reference rectangle (the sensor's own frame, which stays
3:2 when Sony's tags select a 4:3, 1:1 or 16:9 crop), and whether the alternate
record is present and usable. `craft-raw` checks it against positions that
Sony's own converter moved in files differing only in their table
(`general_conversion_matches_independent_sony_exports`,
`the_map_and_its_warp_match_independent_sony_positions`).

`craft-raw` had three conversions validated per body before this rule existed
(A7R IVA, A7 III and A7CR, and the A7R VI's separate one). They are kept as
they were, and only they write `OpcodeList3`. The general rule's warp goes into
`OpcodeLists::fallback_warp`, as does a validated one the camera did not apply
(menu Off or Low), so `OpcodeList3` and the camera-look fit keep describing
what a validated camera did. The renderer applies whichever is present.
[sony-reference-validation.md](sony-reference-validation.md) compares the
general rule with the per-body conversions it replaced.

The validated conversions take precedence because they are closer where they
were measured. The A7 III and A7R IVA ones are the general rule's own map.
The A7CR's is within 0.83 px (at 1440 px) of its camera JPEG with the
FE 16-25mm at 16 mm, where the general rule is 5.9 px off; on a 50 mm both are
within 0.1 px. On the A7R VI, `craft-raw`'s
`docs/sony-ilce7rm6-lens-corrections.md` scored the general formula at 1.43 px
worst against 0.60 px, all of it at the wide end of the 24-70mm GM II. The
general rule's known weakness is therefore the wide end of a strongly barrelled
zoom. A body measured against its own camera JPEGs should gain a validated
conversion in `craft-raw`; every other body gets the general rule.

## Lateral chromatic aberration

The table's red and blue words are relative radial shifts (2^21 = the radius)
at evenly spaced radii from the optical centre to the reference corner.
`lightcraft_raw::sony_ca::SonyCa` resamples the red and blue samples by them
before demosaicing (Bayer) or before the colour transform (lossless M/S camera
RGB, merged pixel-shift composites); green is untouched and clipping is tracked for highlight recovery. It
runs before AI Denoise, with separate corrected and uncorrected products.

The distortion that goes with it must be one warp shared by every colour: the
file's own, or, when the file records no distortion (many bodies write an empty
table with the menu Off), Lensfun's, with every colour following its green plane
so its own colour offsets do not repeat the correction (the Optics panel says
"from the file, with Lensfun distortion"). A file that records a distortion the
general rule cannot read gets no CA map, since the two must agree.
`SonyCa::refusal` gives the reason a file is not corrected.

## Vignetting

A shading-table word `w` is a gain of `1 / (1 − w / 16384)`: the camera's own
correction at that radius (an Auto capture's capture-gain record restates it).
`lightcraft_raw::sony_shading::SonyShading` divides it by the gain the camera
already applied at the same radii (the capture-gain record; unity for a capture
shot with Shading Off) and applies what remains as the profile's vignetting,
like any lens profile's: the gain is the same for every colour, so it gives the
same result after the colour transform as before it, and the Vignetting amount
changes the render without decoding the raw again. Like the distortion and
lateral-CA tables, the knots run from the centre to the corner of the 3:2
reference rectangle (the full frame, or the APS-C / Super 35 frame in a crop
mode); a 4:3, 1:1 or 16:9 crop inside it takes its part of the same field.
Between knots the gain follows a monotone cubic through the table itself: it
passes through every knot, never overshoots between two and never decreases
outward, so the sharp knee of a long lens's falloff (flat to mid-frame, then
steep) is followed as recorded.

With Shading Off the result removes most of the lens's falloff without
overshooting; with Auto, the camera's correction is already in the samples and
little remains. A camera menu on Auto or Low with no capture-gain record leaves
nothing that can be known to remain, so nothing is added and Lensfun vignetting
is suppressed (the samples already carry the camera's).

## Unsupported files

The general rules refuse, and Lensfun is used instead, when:

- a table is empty or says "no correction parameters" (manual and many adapted
  lenses, which carry no lens data);
- a table's two copies (raw IFD and `SR2SubIFD`) disagree, or its words are out
  of range or not monotonic (vignetting);
- the frame is an in-camera crop mode stored inside the full sensor frame, or
  an aspect crop whose tags name no sensor frame, where the table's radius
  cannot be placed (an untagged 16:9 raw, the A7 II's, is placed on the 3:2
  frame of its width like the bodies that record it; a 4:3 sensor's own frame
  is used as it is);
- a table whose second copy (in the encrypted `SR2SubIFD`) is missing, as when
  an editor strips Sony's private data: nothing confirms the first;
- CA, when the file records a distortion the general rule cannot read;
- vignetting, when the camera's menu applied a gain the file does not record
  (Auto or Low with no capture-gain record; compact cameras such as the RX100,
  RX10, ZV-1 and RX0 always apply their own and have no menu): the samples
  already carry the camera's correction, so nothing is added.

Raws LightCraft does not decode at all (DSLR-A100, A200–A390 ARW1, DSC-F828
SRF) get no corrections. The A7R VI's lateral CA follows the general rule and
has not been compared with its camera JPEGs.

## Pixel shift, crop modes and teleconverters

- **Pixel shift:** four-shot and 16-shot composites merged in Imaging Edge
  (`.ARQ`) carry the same records; the tables address the composite's frame (the
  16-shot one at twice the linear size), and CA is resampled on the merged RGB.
  Verified layouts: the A7R III's and α1 II's four-shot composites (the α1 II's
  tagged DNG LinearRaw, its channels matched against a source frame) and the
  A7R IV / A7R V / α1 16-shot ones. Four-shot composites from the A7R IV, A7R V
  and α1 are refused by the decoder until a sample confirms their channel order.
- **Crop modes:** APS-C / Super 35 captures record tables for that frame;
  aspect crops (4:3, 1:1, 16:9) inside a 3:2 reference use the reference's field.
- **Teleconverters:** the camera writes tables for the lens and converter
  together (a Viltrox 2× reports itself as Sony's 2X Teleconverter and gets the
  same tables); they are applied like any other. With a converter mounted, the
  α1 II locks its distortion menu on Auto.

## Validation

Your own and public files are the reference, not an input:
[sony-reference-validation.md](sony-reference-validation.md) records how close
the general rules get to flat fields and to the camera's own corrected output,
and the audit of which files are supported.
