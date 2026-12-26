# Sony lens-correction validation

> **Last reviewed:** 2026-11-16

How close the general rules of [sony-lens-corrections.md](sony-lens-corrections.md)
get to flat fields and to the camera's own corrected output. The files are a
reference only: nothing below is fitted into the rules. Renders are LightCraft's
release CLI with Optics ▸ Enable Profile Corrections and Remove Chromatic
Aberration off and on; media stays
outside the repository.

## Vignetting on flat walls

An α1 II with the FE 50mm F1.4 GM and the Sigma 85mm F1.4 DG DN | Art, shot
against an evenly lit wall with the camera's Shading menu Off, Auto and Low.
Brightness relative to the centre, in stops, at 35 / 55 / 75 / 90 % of the
half-diagonal:

| Capture | Uncorrected | Corrected |
| --- | --- | --- |
| 50mm f/1.4, Shading Off | −0.41 / −0.97 / −1.93 / −2.78 | 0.00 / −0.02 / −0.10 / −0.25 |
| 50mm f/1.4, Shading Auto | −0.02 / −0.12 / −0.33 / −0.58 | +0.02 / 0.00 / −0.07 / −0.25 |
| 50mm f/2.8, Shading Off | −0.05 / −0.21 / −0.72 / −1.43 | 0.00 / −0.02 / −0.05 / −0.21 |
| 50mm f/5.6, Shading Off | −0.05 / −0.25 / −0.68 / −1.33 | 0.00 / −0.07 / −0.28 / −0.59 |
| 85mm f/1.4, Shading Off | −0.33 / −0.82 / −1.58 / −2.35 | +0.02 / +0.02 / 0.00 / −0.10 |
| 85mm f/1.4, Shading Auto | −0.15 / −0.44 / −0.85 / −1.20 | +0.05 / +0.02 / 0.00 / −0.04 |
| 85mm APS-C, Shading Off | −0.12 / −0.36 / −0.67 / −0.94 | +0.05 / +0.05 / +0.07 / 0.00 |

The rule never brightens a corner past the centre by more than 0.07 stops.
What it leaves is the part of the lens's falloff the camera's own table does
not describe: about a quarter of a stop in the far corners, and 0.6 stops at
f/5.6, where the 50mm's table is weakest. Placing the table's last knot at the
crop's corner, like the distortion and CA tables, is the convention; a knot
spacing 5–10 % shorter flattens the 50mm further but overshoots the 85mm by up
to 0.37 stops.

Only the α1 II has been measured on a flat field. Other bodies use the same rule
and records; on their Auto captures the camera typically bakes in only part of
its table (an α9 III at 55mm: a capture gain of 1.95 at the edge against the
table's 4.49), and LightCraft adds the rest, so corners end brighter than in the
camera's own JPEG, which is not flat. A 1.4× / 2× teleconverter capture on an
A7R V recorded no capture gain at all with Shading on Auto: the whole table is
applied.

### Teleconverters on flat walls

An α1 II with the FE 70–200mm F4 Macro G OSS II, with Sony's 1.4× and a
Viltrox 2× (which reports itself as Sony's), each setting shot with Shading
Off, Low and Auto. Corner brightness (90 % of the half-diagonal) relative to
the centre, in stops:

| Capture | Uncorrected (Off / Low / Auto) | Corrected (Off / Low / Auto) |
| --- | --- | --- |
| 1.4× at 98mm, f/5.6 | −0.47 / −0.38 / −0.28 | −0.02 / 0.00 / −0.03 |
| 1.4× at 280mm | −0.53 / −0.42 / −0.35 | −0.09 / −0.09 / −0.09 |
| 2× at 140mm, f/8 | −0.41 / −0.39 / −0.34 | −0.14 / −0.14 / −0.14 |
| 2× at 400mm | −0.29 / −0.29 / −0.26 | −0.04 / −0.04 / −0.04 |

The three menu settings start apart (the camera bakes in more of its
correction with Auto) and end at the same place: only the remainder is added.
These long-lens tables are flat to mid-frame and then steepen sharply, which is
why the gain follows the table itself between knots rather than a fitted
polynomial (a polynomial could not follow the knee at 280mm and 400mm and left
those captures uncorrected). A door frame filling the corners of other frames
of the set made them unusable as flat fields.

Distortion against the camera's preview on the α1 II's four-shot pixel-shift
composite of the 2× at 140mm: 2.6 → 0.17 px, the same as its single frame. The
lens has almost no lateral CA with the converter at f/8 (0.03–0.05 px); the
file's curve leaves 0.09 px on the single frame and 0.24 px on the composite,
within the noise of a scene with few edges.

## Lateral CA against the camera's own JPEG

Corner red / blue misregistration, in pixels, measured the same way in
LightCraft's 16-bit render and the camera's JPEG of the same capture (CA menu
Auto). JPEG stores colour at reduced resolution, which flatters the camera's
numbers somewhat.

| Body and capture | Uncorrected | LightCraft | Camera JPEG |
| --- | --- | --- | --- |
| A7, still life | 0.40 / 0.23 | 0.21 / 0.23 | 0.03 / 0.07 |
| A58, still life | 0.25 / 0.88 | 0.12 / 0.24 | 0.13 / 0.12 |
| A65, still life | 0.39 / 1.30 | 0.19 / 0.32 | 0.13 / 0.20 |
| A77, still life | 0.46 / 0.79 | 0.15 / 0.50 | 0.25 / 0.45 |
| A57 | 0.03 / 0.41 | 0.03 / 0.15 | 0.19 / 0.15 |
| RX1R | 0.16 / 0.25 | 0.07 / 0.05 | 0.07 / 0.07 |
| ZV-E10 II | 0.87 / 0.60 | 0.28 / 0.08 | 0.18 / 0.08 |
| A7R | 0.06 / 0.12 | 0.05 / 0.04 | 0.03 / 0.02 |

On A7R III and A7R IV ARW2 captures with little blue fringing to begin with, the
file's blue curve adds 0.1–0.7 px (A7R IV, FE 24–70mm F4 ZA at 25mm: red 1.31 →
0.02 px, blue 0.06 → 0.68 px). It is the file's own table, applied as written.

## Distortion against the camera's preview

Remaining displacement of image features toward the corners against the
camera's embedded preview (distortion menu Auto), in pixels of the full image:

| Capture | Uncorrected | Corrected |
| --- | --- | --- |
| A7R III, 24–70mm F2.8 DG DN Art at 24mm | 30.2 | 1.9 |
| A7R V, FE 70–200mm F4 Macro G II at 200mm | 21.8 | 0.7 |
| A7R III, 100–400mm DG DN at 275mm | 11.6 | 0.2 |
| A7R V, FE 70–200mm F4 Macro G II at 70mm | 8.8 | 0.5 |
| α1 II, FE 50mm F1.4 GM at f/5.6 | 54.0 | 1.2 |
| RX100 VII | 16.5 | 5.4 (a uniform 0.1 % scale; see below) |
| α1 | 9.5 | 0.05 |

The same lens and settings with the camera's distortion menu Off get the same
warp (α1 II, 50mm f/5.6: 64.2 px with Off, 63.1 px with Auto).

### The general rule against the per-body conversions it replaced

An earlier revision of this work converted distortion per body and mode, about
sixty layouts each with its own measured limits and, for some, its own reading
of the table. The general rule replaced them. Both were run on every file:

| Of 3,373 files with a warp | Files |
| --- | --- |
| No longer corrected | 0 |
| Newly corrected | 9 |
| Same warp within 0.5 px (full image) | 2,879 |
| Within 2 px | 213 |
| Further apart | 272 |

Where they differ and the camera's preview is full size, each was measured
against it (corner / median displacement, px):

| Capture | Per-body | General rule |
| --- | --- | --- |
| A7R V, three captures | 3.8–4.1 / 2.8–3.4 | 0.6–0.8 / 0.3–0.5 |
| A7S III | 5.2 / 4.0 | 1.3 / 0.7 |
| A7R V, 4:3 crop | – / 0.40 | – / 0.16 |
| A7 II, 16:9 | 0.7 / 0.4 | 0.9 / 0.6 |
| α1 | 2.4 / 0.8 | 4.2 / 0.25 |
| A7C II | 3.4 / 1.0 | 4.5 / 0.4 |
| ZV-E10 II, two captures | 1.7–2.0 / 1.2–1.3 | 3.6 / 1.8–2.1 |
| A6700, E 16–55mm, two captures | 3.9 / 0.7 | 4.0–12.3 / 1.5–4.3 |

The per-body readings were closer at the frame edge on four bodies and further
off on two; none of the differences reaches 0.2 % of the image width. The A6700
takes the library's existing A7R VI-family conversion, unchanged by this work.
Compact cameras (RX100, RX10, ZV-1, RX0) do not enlarge their JPEG to fill the
frame after correcting, as the interchangeable-lens bodies do; the general rule
does, which leaves the RX100 VII's 5.4 px: the same shape at a 0.1 % different
scale.

## Which files are corrected

Every Sony raw at hand was probed with the final build: 190 public CC0 files
(raw.pixls.us, 79 models), 3,532 earlier validation samples (82 models) and 867
owner and working files. Counted are the files whose tables carry data (not
empty, not "no correction parameters"); 197 hand-edited test files are left out:

| Set | Distortion | Lateral CA | Vignetting, Shading Off |
| --- | --- | --- | --- |
| Public | 160 / 160 | 160 / 160 | 8 / 8 |
| Validation samples | 3,195 / 3,196 | 3,127 / 3,150 | 239 / 239 |
| Owner and working files | 400 / 400 | 280 / 280 | 57 / 57 |

By kind of capture (all sets):

| Capture | Files | Distortion | Lateral CA | Vignetting |
| --- | --- | --- | --- | --- |
| Pixel shift (4- and 16-shot `.ARQ`) | 14 | 14 / 14 | 14 / 14 | 14 / 14 |
| Teleconverter (1.4×, 2×) | 109 | 106 / 106 | 107 / 108 | every capture with a remainder |
| Crop and aspect modes | 133 | 122 / 122 | 128 / 128 | 82 corrected; the rest had nothing left to add |

Against the camera's embedded preview (Distortion on Auto), the corrected
geometry lands within 0.1–1.5 px where the uncorrected one is off by 4–56 px:
for example an A7R V with a 1.4× teleconverter at 840mm 7.5 → 0.08 px, an α1 II
24 → 0.3 px, a ZV-E10 II 12.7 → 0.9 px, an FX3 25 → 0.95 px, an A6700 4 →
0.85 px.

Left to the lens database:

- an A6500 capture whose table's `SR2SubIFD` copy is missing (stripped by an
  editor), so nothing confirms it;
- one CA table out of range and one whose two copies disagree;
- vignetting with Shading on Auto or Low and no capture-gain record, and on
  compact cameras (RX100, RX10, ZV-1, RX0, HX), which always apply their own:
  nothing is added;
- 217 files that LightCraft does not decode at all (ARW1, DSLR-A100, SRF,
  truncated downloads).

A7 II 16:9 captures record the 16:9 crop as their own reference. Placing CA and
vignetting on the 3:2 sensor frame of the crop's width, as the ZV-E10 and A7R
IIIA record it in that mode, brings the corner red fringe against the camera's
preview from 0.81 to 0.05 px and from 0.41 to 0.14 px on two captures; their
distortion, placed on the same frame, lands within 0.6–0.9 px.

When the file records no distortion (an empty table: 165 files, mostly bodies
that write none with the menu Off), its CA is still corrected and Lensfun
supplies the distortion; with the downloaded database, 155 of them got it.
