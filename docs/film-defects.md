# Film defects

`spot.findFilmDefects` finds the dust, hairs and scratches on a scan of film that has no infrared pass and
adds a Heal spot for each: a dot for a speck, brushed strokes along a hair or scratch. Spots are ordinary
Remove spots (editable, deletable, one undo step per run), healed on the positive after the negative is
converted. It reads the unconverted scan at its full size, so a 6400 dpi frame (about 54 megapixels) is
decoded once and not kept in the preview cache.

## What it looks for

A defect is opaque. On the scan it is darker than its surroundings in every channel by the same amount,
while the image is dye density with its own color. Its edges are sharp and it sits on grain.

1. The log of the three channels is combined with weights from each channel's grain. The largest Hessian
   eigenvalue of that plane at six scales (1.0, 1.6, 2.6, 4.2, 7 and 11 px) measures how much a dark ridge or
   blob there is. A 64 px block's median and median absolute deviation normalize it, so the threshold
   follows the grain. Only ridge centers count (the gradient is small there and the strength is a local
   maximum across the ridge), so the dark side of an edge is not a candidate.
2. Ridge pixels are joined by hysteresis. A candidate is a speck (compact), a fiber (thin, curved,
   at most 8 mm long, no corners, not a closed loop) or a scratch (thin, straight, long).
3. A candidate is dropped when its flanks are not equally brighter after removing a steady gradient
   (edges), when its channels do not all darken (colored structure), when its edge is wider than a
   defect's (the 20 to 80 % rise of its cross profile; a speck on a smooth surround may have a soft
   edge), when the surround farther out is brighter (the halo of a star or a highlight), when it lies
   in busy structure (the spread of the surround, for a speck and for the sides of a stroke), or when four
   or more strokes of nearly the same direction lie close by (railings, text). Strokes are at most
   0.05 mm wide, need 1.5 times the depth of a speck and cleaner flanks, and a straight one longer than
   2 mm has to run along the strip (within 6 degrees of the scan's long side, the way film scratches
   run), because longer straight lines in other directions are wires, rails and edges.
   Missing a faint defect is preferred to erasing detail.

Sensitivity is 0 to 100 (default 35, 75 for an area). It sets the seed strength (10.5 to 5.5 grain
units), the least depth (0.12 to 0.04 in the natural log of the transmittance ratio) and the widest edge
(4 to 8 px of 20 to 80 % rise). Higher lets fainter marks through. It can also join two marks into one
candidate, which is then judged as a whole. The values were fitted on six frames of one 6400 dpi roll of
color negatives (pixels of 4 µm) and checked on five others. The edge width limit and the scales are in
millimeters of film (see Resolution).

## Resolution

Sizes (the detector's scales, the widest hair, the largest speck, the longest hair, the widest edge)
are stated for a 6400 dpi scan (250 pixels per millimeter of film) and scaled by the scan's pixels
per millimeter, so a camera scan or a 2400 dpi flatbed gets the same physical thresholds. The scale is
the TIFF's resolution tag (XResolution with its unit) when the file has one between 1000 and 25600 dpi (a camera scan
often carries a print resolution, such as 240 or 300 dpi, which says nothing about the film). Otherwise it is the scan's
long edge over 36 mm, the length of a 35 mm frame: a scan of a medium format frame, or a crop of a
frame, needs `pxPerMm` on the command. A scan finer than a pixel at the smallest scale is clamped to
0.8 px, so very low resolutions (under about 80 px/mm) see only the larger defects.

## In the app

For a photo with Convert Negative on, the Remove panel shows **Search** (Whole scan or Crop, sent as `area:
"crop"`, so the crop's straighten angle applies), **Find Film Defects** and **Sensitivity**, which starts at 35, or at 75 when Search is Crop and the photo has a crop, and until it is moved is left out of the command, so the command's own default applies; once moved, its value is sent in both modes. The scan is read
and searched on a worker, with a row in the activity stack ("Finding film defects", with its ✕ and a tile
count) and nothing changes while it runs. When it ends the spots are added as one undo step. A toast states
how many, how many spots the photo's spot area limit left out, how many defects had no clean place to heal from, how
many the limit of a run left out, and whether
the scan has more marks than one run reads. With none of these it says that existing spots already cover all
that was found, or that nothing was found. When the photo changed meanwhile (its settings, its lens or camera profile, its
file, or it was deleted) it says so and nothing is added. A
file replaced on disk during the search is only noticed once it is reloaded: undo the spots and search again.
The command answers `{pending: true}`: `activity.list` shows the search while it runs, and `status` of `ui.inspect` has the
toast's words when it ends, after the photo's file name when another photo is shown by then. `wait: true` or `add: false` runs it in place, holds the window until it ends and returns the report; both are refused while a search runs.

The browser build has no worker to search on. There the button is disabled with a note, and the command returns an
error unless `wait: true` or `add: false` asks for a run in place.

## The command

`spot.findFilmDefects {sensitivity?, add?, area?, pxPerMm?}`

- `area`: `{x0, y0, x1, y1}` (or an array of four) in the coordinates spots use (the oriented, uncropped
  photo, 0 to 1), or `"crop"`. Only that region is searched. The crop is stored in the frame rotated by
  the straighten angle, so `"crop"` maps its four corners into the spots' frame and searches that
  quadrilateral, not the same rectangle of the unrotated photo. A photo without a crop searches the
  whole scan.
- A stroke that crosses the edge of the area is cut there: only its points inside the area become
  spots (a run of one point is a dot), and one that crosses an area narrower than the gap between its
  points leaves a dot there. The area limits the centers of the spots: a spot near the edge heals past
  it by up to its radius.
- `add: false` only reports. A run that adds spots is refused with an error while a develop interaction
  (a slider drag) is open on the photo, because its spots would be a preview with no undo step of their
  own; run it again after the interaction. The app refuses it before it searches, and a search that named an
  `interaction` adds nothing once that interaction is over.
- At most 400 spots per run. Findings outside the area, outside the photo (Geometry can push a part of the scan
  out of it), inside an existing spot that renders or without a clear source do not use up the limit, however many they are, and a
  second run adds only what the limit left out of the first. A stroke longer than 16 radii is cut
  into several spots.
- Each spot has its source chosen on the scan, beside the defect and clear of every other finding,
  including the ones that get no spot (outside the area, covered, or left out by the cap). A part of a defect with
  no clear place near it gets no spot, and the defect is counted in `noSource`. Among the clear places, one that
  also avoids the marks the tests above refused, and what existing spots heal, goes first; when there is none, a source can
  lie on such a mark.
- With a lens or Geometry warp the sources are checked where the spots are placed, against the spot itself and
  every other finding, and off the empty canvas past the scan's edge, and a spot takes the larger of the two scales at its place, so it covers a defect the
  warp stretches.
- On a cropped photo the part of a spot that shows takes its source from inside the crop, because the render
  holds nothing past it. A crop changed after the run can leave a source outside.
- The findings are taken strongest first, equally strong ones in an order that does not change between runs.
- A run reads the 4 million strongest ridge pixels. A scan with more (texture or noise all over) gives
  `truncated: true`: weaker marks may be missing, and searching an area reads them.
- Result: `{spots: [{x, y, size, kind, points?}], added, overLimit, skipped: {weak, shape, edge, colored, glow,
  soft, line, parallel, duplicate, noSource}, capped, truncated}`. `added` and `overLimit` count spots: those added,
  and those not added because the photo's spots would pass the area that renders (96 times what is rendered in
  all, each spot counting its share of the crop or the whole photo and at least 1/128; a long finding's spots are
  added all or none, so a scratch is never healed in part). With `add: false` both are 0: the area is not checked. The other counts are of
  findings (a long scratch is one finding and several spots): `duplicate` those that existing spots cover (a spot past that area renders nothing and covers nothing: a
  finding under it is counted in `overLimit` when it would be added; a source is still kept off it, as off every
  spot, since the mark it was put on is still in the pixels a source reads), `capped`
  those the limit left out (some of them may have no clear source). The other counts of `skipped` include marks up to 2 mm outside the area, which are
  read to judge the lines that cross it.

## Limits

- Dark marks only. Bright scratches (missing emulsion) are not looked for.
- A neutral feature of the scene (a white wire on a negative, a specular highlight, a thin strut along
  the strip) is not separated by color. The tests above leave most of them, not all: on a frame of a
  building with wires, 3 of the 12 largest changes were hairs and the rest were scene highlights and
  vertical struts. On frames of calm scenes the largest changes are hairs.
- A spot's smallest size is 0.1 % of the long edge, so a 2 px speck on a 9000 px scan gets a heal of
  9 px radius.
- The scan is read at its full size (a 54 megapixel frame takes 2 GB while it runs).
- At the default sensitivity, about 1 in 4 or 5 findings is not on an infrared-marked defect (some of
  those are real defects the infrared pass misses), and faint defects (under 10 % transmittance change)
  are mostly left.

## Tried and left out

Measured on six development frames of one roll at sensitivity 35 (944 spots, precision 0.83, touched
recall of defects of depth 0.10 or more: specks 29 %, linear marks 42 %):

- Judging a speck next to structure by a top-hat residual (a closing with a square a little larger than
  the speck, subtracted) instead of its raw surround: specks 35 % but precision 0.79, and on a frame
  with highlights it erased them.
- A rescue of strokes with a failed flank test by a DullRazor-style closing with line elements at 12
  angles: linear marks 46 %, precision 0.82, and only a third of the added spots were on defects.
- A highlight veto (a bright extremum within a few pixels of the defect): no gain in precision, and
  linear marks fell to 38 %.
- Switching the edge width test off: precision 0.79, 0.66 false positives per Mpx, specks 33 %,
  linear marks 49 %.
