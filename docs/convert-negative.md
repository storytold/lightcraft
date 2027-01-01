# Convert Negative

**Photo ▸ Convert Negative** renders a scan of a film negative (a camera or scanner capture of colour
or black-and-white film) as a positive. The conversion is part of the photo's edit, like every other
setting: it is non-destructive, it can be switched off, copied to the other frames of a roll, synced,
saved in a preset and undone, and previews and exports convert with the same numbers.

## Using it

1. Select the scan and choose **Photo ▸ Convert Negative**. The conversion goes on and the **Convert
   Negative** panel opens. With several photos selected, the command converts every selected photo that is not yet converted, shown and
   measured, each measured on its own scan. A frame that is already converted, shown and measured is left as it
   is, with the measurement it has. The app says how many frames could not be measured (they convert from the
   preset's levels). Switching it on measures the scan once: the film base (the unexposed film,
   orange on colour negative film) and each channel's black and white point, which come out neutral. With
   **Measure** in Advanced set to Neutral, also a balance that makes the scene average grey. The measurement looks inside the crop, 8 % in from each edge (or the `border` last stated for the photo).
   From process V53 on it also leaves out a film holder or mask that reaches further in, see
   [What the measurement leaves out](#what-the-measurement-leaves-out).
2. **Simple** shows the film preset (Standard, Portra 160 / 400, Ektar 100, Gold 200, ColorPlus 200,
   UltraMax 400, Superia 400, C200, Pro 400H, CineStill 800, Monochrome) and six sliders: Exposure,
   Brightness, Contrast, Temp, Tint and Saturation.
3. **Advanced** adds:
   - **Film Base**: click the selector, then click the unexposed border of the film on the photo. The
     picked colour is the film base (black) over the measured one; the measured white point still
     applies. **Clear** goes back to the measurement.
   - **Gray Point**: the same selector for something in the scene that should come out grey.
   - **Measure**: how the scan is measured, which sets how the measurement balances colour. **Scene Color**
     (the default) makes the black and white points neutral and keeps the scene's own colour. **Neutral**
     also brings the three channels' medians together, so the scene averages grey: it can help a scan with a
     cast the white point does not remove, and it over-corrects a scene dominated by one colour (a field of
     green, a sunset, a night scene). Changing it measures the scan again. Photos converted before Scene Color
     became the default keep Neutral and their measurement, also when they are measured again. A preset without
     a measurement leaves the choice to the photo: when the scan of one that was never converted is measured, that is
     Scene Color. Applying the preset does not take that first measurement. The choice is made in Advanced, but the measurement belongs to the scan
     (like the crop and border it is measured inside), so it applies in Simple too. While a Gray Point
     is active in Advanced, the measured balance does not affect the conversion (the gray point states
     what is neutral), whichever Measure is chosen; clearing the Gray Point brings it back.
   - **Border** (0 … 45 %, next to Measure): how much of each edge the measurement leaves out. Releasing
     the slider measures the scan again with it, as one undo step, and the photo keeps it for its later
     measurements (the same as `border` of `develop.negative`). At 0 the measurement reads the whole crop, a film holder
     in it too.
   - **Tone** (Film, Lab, Linear and Cinematic profiles; Film is the film's own contrast raised by 15 % around middle
     gray, and is Standard's own profile from process V53, where it was Lab Standard) and **Color** (Neutral, Lab Warm, Lab Cool, Print,
     Clean); "From Preset" uses the film preset's own. **White Balance** (As Shot, Warm, Cool, Tungsten
     Film) starts at As Shot: presets carry their warmth in Temp and Tint instead.
   - Highlights, Shadows, Whites, Blacks, Fade, Glow and **Dynamic Range** (stops of scene brightness
     between black and white; fewer render mid-tones brighter, as lab scans do). It is automatic until you
     move it: the slider shows the number worked out from the measurement, half way between 5 stops and the
     range the film recorded (the green channel's density range over the preset's film contrast), from 3.5
     to 7. When the measurement spans more density than film has (over 2.0, a hundred to one in light), something beside the
     film was measured with the picture, and it is 3: crop to the frame and measure again. Resetting the slider makes it automatic again. Up to process V52 it is 3 until you move it.
   - **Color Separation**: the colour separation before the tone curve (the film model's pre-saturation, 1 … 5,
     3 for Standard). The slider is added to the film preset's own, as the Simple sliders are, so 0 keeps
     the preset: one step is 0.04 of the model's scale, so the range reaches 2 either way (4 in total). The model
     keeps the result within 1 … 5, so a preset that is already near one end stops changing there: Ektar 100
     (4.0) above about +25, Portra 160 (2.4) below about −35, for example.
   - **Highlight Tint**, **Shadow Tint** and **Mid-tone Tint**: a Hue (0 … 360°, 0 red, 120 green, 240
     blue) and an Amount (0 … 100) that is added to the film preset's own toning (Amount 0 adds none). The
     hue is turned into the film model's red, green and blue offsets: the hue's pure colour minus its
     channel mean, scaled so that full Amount moves the strongest channel by up to 50. The offsets sum to zero,
     but the model keeps each channel of the sum within −50 … 50, so on a preset that already tones strongly
     (CineStill 800, for one) the last part of Amount can be lost on a channel and the tint then also shifts
     brightness a little. Highlight and Shadow
     Tint also have a Reach (0 … 100, default 30): how far down from white, and up from black, the toning
     reaches.
   - **Highlight Roll-off** and **Shadow Roll-off** (0 … 100): how softly the curve ends in white and in black. Raised, the
     curve flattens near each end (brighter highlights close to white, darker shadows close to black).
   Switching back to Simple ignores the advanced settings without forgetting them. Measure is the
   exception: the stored measurement, made with the chosen Measure, still applies in Simple.
4. **Crop to Frame** finds the exposed frame of the scan. The panel's **Film format** (Auto, 35 mm, Half frame,
   Panoramic, 6×4.5, 6×6, 6×7, 6×8, 6×9) and **Method** (Auto, Film holder, Picture) are remembered; see below for
   what the methods do. It looks for the picture inside the film holder (near black),
   the film border (the base, uniform and the brightest film area) and the sprocket holes (brighter still), and
   crops to it, turned by up to 10° (the crop's straighten angle), inset 1 % of the shorter side so no border line
   remains. It reads the oriented scan whatever the current crop is, uses the picked film base if there is one
   (else the base the scan shows), and with the conversion on it measures the scan again inside the new crop in
   the same undo step (off, it only crops). Thin or light-leaked film, where the picture stays close to the
   base, gets a second look at a lower threshold; a picture with no film border (it reaches the scan's edge
   on two or more sides) is refused instead of cropped wrongly. When there is no clear frame (a flat scan, no
   distinct edges, no film structure the holder method can read, a blank frame, a picture that fills the scan,
   no border around it, a picture-method frame under 30 % of the scan's area, or a margin that leaves no
   frame) it says why and changes nothing. The holder method does not apply the 30 % limit: a half frame
   covers about 12 % of a scan, and it refuses only a frame left under 4 % of the scan.
   Crop by hand instead, or adjust the result with the crop tool, when the edges are faint.
   **Measure Again** after cropping by hand (or when the measurement took in the holder).
   **Done** (or Return) goes back to the panel the Convert Negative panel replaced when Photo ▸
   Convert Negative opened it (the Edit panel when none is known). Everything else in the Edit panel then
   edits the positive.

The **Film negative** box switches the conversion off and on again without losing its settings, as does
the section's eye (`develop.sectionEnabled` with `negative`); resetting the section switches the whole
conversion off.

The panel's sliders belong to the conversion; Vibrance and other adjustments are in the Edit panel. On a
converted photo, Edit says so near its top, and **Conversion Settings** there opens this panel again.

To convert a roll, select its frames and choose **Photo ▸ Convert Negative**: each frame is measured on its
own scan and the conversion is one undo step. To give the frames one preset and the same sliders, convert one
frame, then **Copy Edit Settings** and paste or sync to the rest. The conversion has two settings groups in the
copy, paste, sync and preset checklists, both ticked by default:

- **Convert Negative**: the preset, choices, sliders and picks (JSON name `convertNegative`).
- **Negative Measurement**: the film base, black and white points and balance the scan measured, how the
  measurement balances colour and its border (`negativeMeasurement`).

With only **Convert Negative** ticked, each target keeps its own measurement, and a target that has none is
measured on its own scan (one that can't be measured converts from the preset's levels, and the paste says so in
`notMeasured`). With both ticked the targets convert with the source's measurement, as a lab scans a roll. A
saved selection, preset or command that names the old group, `negative`, means both. A copy states the whole
conversion: copied from a photo that isn't a negative, it switches the conversion off; copied without picks, it
clears the photo's own.

A frame measured on its own takes its densest area for white, so a scene of one color, with nothing white in it, loses
some of that color. **Measure Selection as a Roll** (a button in the panel while more than one photo is selected and the
active photo's conversion is shown) measures the selected frames as one roll, in one undo step. From process V53 on:

- Each frame keeps its own brightness and takes the color of the roll. That color is the line from the median black to
  the median white of the frames, per channel. A black or white point whose color is far from the line (0.16 in natural
  log of the positive's light, over the three channels) is brought to that distance, at the lightness it has. The others
  stay as measured alone.
- The same surface is not equally bright in every frame, as it is with one measurement for all. For frames that must
  match, copy **Negative Measurement** from one of them to the others.
- With **Neutral** under Measure, the mid-tone balance is the median of the frames', the same for all.
- Raws and other files have a color each. It takes three frames of a kind: with fewer, they are measured alone, and the
  app says how many.
- A roll that mixes daylight with night or tungsten scenes has a median between them, so some daylight frames can turn
  toward cyan. Measure the frames of each light as a selection of their own, or choose **Measure Again** on such a frame.

Photos on an earlier process share one measurement of all the frames' samples together. It gives the same surface the
same brightness, and the densest frame sets white for all, so the others can come out dark. **Update to Current Process**
keeps that measurement: measure the roll again after it.

In every process each frame is read inside its own crop, orientation and measurement border. A frame with no pixels to
read (its crop is too small), or from V53 on no tonal range, is left as it was and listed. The command does not switch
conversions on or change their other settings.

### What the measurement leaves out

A film holder is opaque, so it would read as the brightest tone of the scene and set white, and the light beside the film or
in its sprocket holes is brighter than the film base and would set black. From process V53 on, every measurement (one
photo, several, a roll, an import, a paste, a preset) looks for them first, on the crop reduced to about 320 cells on its long
side:

- **The holder** is a connected area that covers at least 90 % of one side of the crop and lets through less light than film
  does: under 3 % of the brightest light in the scan (a density of 1.5), with a part of it under 1 % (2.0). A lamp or the sun
  in the picture does not cover a side, so it is measured.
- When the holder reaches past the border, or is in view and the scan inside the border spans a density of more than 2.0, the measurement
  reads the window that the holder leaves, 16 % in from each of its sides (or the border, when that is more), without the holder's cells. 16 % is
  what the rebate and the sprocket holes take of the width of 35 mm film.
- **Sprocket holes** in a crop with no holder in it are a row of bright marks at one pitch along a side, at least 1.2 times as
  bright as the picture beside them. When they reach past the border, the measurement leaves out the rows of holes and the film
  up to the picture. One row gives the place of the other. The film has to lie straight in the crop.
- Otherwise the scan is measured inside the border as before. A scan cropped to the picture is one of these.

The crop does not change. What it does not find: a holder that lets light through (white or gray plastic, paper), bare light
other than sprocket holes in a scan with no holder, and a holder that covers less than 90 % of every side. A sky on
very dense film can be taken for a holder when it covers a whole side of the crop at a density over 2.0. Crop to the
frame in the first cases, and set **Border** to 0 in the last. Photos measured before keep their measurement until
**Measure Again**.

### Importing converted scans

An import measures every scan whose settings come out of it with the conversion on and no measurement: an import
preset, a default preset (Auto Import uses these), or an XMP sidecar can switch it on. The measurement is the one
Convert Negative makes when it switches the conversion on: the preview-size scan, inside the photo's own crop and
orientation, with its measurement border and balance choice. The import's worker reads the scans a few at a time and
keeps only each measurement and the settings it was made with, so a long import holds no scans in memory and the
interface thread reads none. The commit stores the measurement when the photo's final settings still have those
inputs. Settings that state their own `measured` (a sidecar, or a preset with the Negative Measurement group) keep
it. An Auto white balance in the same import is worked out afterwards, on the measured positive.

A frame with no tonal range to measure, a scan that can't be read, and a photo whose settings changed while the
import ran (a default preset was edited) import converted without a measurement, from the film preset's levels. The
import result lists them as `notMeasured: [{id, reason}]`, and the app shows a toast: the reason for one photo, a
count for several.

A linear scan has to carry its encoding. A TIFF or PNG with an embedded matrix and curve ICC profile whose curve is a
gamma of 1.0 reaches the conversion with its channels as scanned (16-bit values go through the profile's
per-value table, which is the identity for gamma 1.0). An integer file with no encoding information at all (no ICC profile and, for a PNG, no
gamma tag) is read as sRGB, so its values are linearized with the sRGB curve, which a scan that is already linear does not
need and which darkens it. A PNG's gamma tag is honored: `gAMA` of 1.0 without a profile is read as linear. A
profile the decoder can't use is read as sRGB as well. A floating-point file with no profile is read as linear.

### Sliders

| Control | Range | Default | Panel |
|---|---|---|---|
| `negative.exposure` | −5 … 5 stops | 0 | Simple |
| `negative.brightness`, `.contrast`, `.temp`, `.tint`, `.saturation` | −50 … 50 | 0 | Simple |
| `negative.highlights`, `.shadows`, `.whites`, `.blacks` | −50 … 50 | 0 | Advanced |
| `negative.fade`, `.glow` | −100 … 100 | 0 | Advanced |
| `negative.range` (Dynamic Range) | 1 … 10 stops | automatic (3 up to process V52) | Advanced |
| `negative.separation` (Color Separation) | −50 … 50 | 0 | Advanced |
| `negative.highlightHue`, `.shadowHue`, `.midHue` | 0 … 360° | 0 | Advanced |
| `negative.highlightAmount`, `.shadowAmount`, `.midAmount` | 0 … 100 | 0 | Advanced |
| `negative.highlightReach`, `.shadowReach` | 0 … 100 | 30 | Advanced |
| `negative.highlightRolloff`, `.shadowRolloff` | 0 … 100 | 0 | Advanced |

`develop.controls` and the result of `develop.negative` (`dynamicRange`) give the automatic Dynamic Range while none
is set, and `develop.adjust` moves on from it. In stored settings and in `develop.merge`, a `range` of exactly 3 means
automatic; `develop.set` stores a 3 that is set as 3.000001. `develop.resetControl` makes it automatic.

The Border has no `negative.*` control: it is the `border` of `develop.negative`. The Advanced sliders and choices apply only while the panel is in Advanced (the measurement, and so Measure's result, applies in both). Values from a file, a preset
or a client are kept in these ranges.

## How it works

The conversion is the film model of `lightcraft-film`: density grows with log exposure in the straight
part of the film's characteristic curve, so each channel is read relative to the film base (which also
removes the orange mask), levelled between its black and white points in density space, and then
coloured and toned. A preset carries what belongs to the film (the contrast of each layer, its typical
mask colour, a tone profile, a colour model, warmth and toning); the measurement carries what belongs
to the scan. Without a measurement the preset's typical mask colour stands in for the film base. A scan with no tonal range to measure (a blank frame of film base) is converted this way, so its film base can still be picked.

Tones the conversion puts above white are kept, up to 4 stops, from process V53 on. A channel goes no further above white
than the second highest one, so a spot where the scan has no blue left comes out white and not blue. Lower **Exposure** or **Highlights** in
Edit to bring them back. The render of the photo rolls them off into white, from 88 % of white in linear light; an HDR edit
shows them brighter than SDR white instead. **Whites** in Edit acts after that roll-off. Up to V52 the conversion cuts them,
and only its own Exposure brings them back. **Update to Current Process** moves an older photo to the new conversion, which
changes its look.

**Auto Settings** keeps the lightness and contrast that the conversion gave the photo, from process V53 on. Its Exposure
is above 0 only when Dynamic Range is above 5 stops: white stays white over any range, so a longer one darkens the
mid-tones, and Exposure makes up for that. Up to V52 it applies the settings made for a camera raw, which darken most
converted photos.

A camera raw converts as any other scan does from process V53 on, with two differences from V52. The raw's own tone curve,
its local tone mapping and the slider behavior fitted to raws stay off the positive, which has the film's tone. And a raw
is measured and converted in linear Rec.2020: through a camera, the orange of color film lies outside sRGB, and up to V52
its blue was cut to 0 there. Other files convert in linear sRGB in every process. Stored scan values (the
measurement, the film base and the gray point) are in linear sRGB for both, so those of a raw can lie outside 0 to 1. A raw
measured before the update keeps its measurement: **Measure Again** reads the blue that was cut. A film base or a gray point picked before the update is kept too: pick it again.

In the pipeline it is the first step of the scene-linear stage ([`crates/pipeline/src/negative.rs`](../crates/pipeline/src/negative.rs)),
before the camera's local tone mapping (up to process V52) and white balance, so the measurement, the selectors and the
conversion all read the same scan values, and the automatic adjustments (Auto, auto white balance and
its selector, the B&W mix) see the positive. GPU renders run that stage on the CPU while a negative is
converted.

The measurement and the selectors read the preview-size copy of the scan. A selection is read and measured a few frames at a time, in parallel, on rayon's thread pool.

In the app, the conversion of several photos and **Measure Selection as a Roll** run in the background: the window stays usable, the activity stack shows a row (**Converting negatives**, kind `convertNegatives`, or **Measuring the roll**, kind `measureRoll`) that counts the frames and stops with its ✕, and the result is written as one undo step when the last frame is done. Stopping writes nothing. If the library, the undo history or the settings of one of the frames changed while the frames were read (an edit, an undo, another library), nothing is written and a toast says the selection changed: run the command again. Only one of the two runs at a time. A call with `wait: true`, and the CLI and scripts that run without a window, run the command in place and answer with its result; the app answers `{pending: true}` otherwise, also to an MCP call while a window is open (it goes to the window and adds no `wait`: pass `wait: true`, or watch `activity.list`). The measurement uses the
crop as the render shows it: a straighten angle is applied, so the measured area is the turned crop.
Lens and perspective corrections are not.

Crop to Frame is `lightcraft_film::find_frame` ([`crates/film/src/frame.rs`](../crates/film/src/frame.rs)), a pure
function of the scan's pixels (film is a layer 1 crate) with two detectors, chosen by `method`:

- **Film holder** ([`crates/film/src/strip.rs`](../crates/film/src/strip.rs)) reads the film's geometry, for camera
  scans that show the holder and the film border. It reduces the scan to about 480 cells on the long side and tries
  the strip along the rows and along the columns. (1) The strip's long edges are the sharpest steps between holder and
  film across the strip, searched over ±10°. (2) Sprocket holes are rows of bright blobs along the strip at one
  pitch; the pitch of 4.75 mm gives the scale and marks 35 mm film. With two strip edges the film width gives the
  scale (35 mm, or 61.5 mm for 120 film when there are no holes). With one edge or none, the hole pitch and the hole
  rows place the strip. (3) The image band (24 mm across for 35 mm, 56 mm for 120) is placed on the strip's centre
  line, and each long edge moves within 1.5 mm to the strongest steady density step. (4) The short edges come from
  a search along the strip: the frames of a format (36, 18 and 65 mm on 35 mm film; 41.5, 56, 69, 76 and 84 mm on
  120 film) sit on a lattice, and the format, gap and phase with the most step evidence at the lattice's edges, and
  unexposed gaps between them, win. The complete frame nearest the scan's centre is the result, so a faded edge
  is placed from its neighbors. A confidence from the lattice's score and its margin over the next best, and the
  evidence of the long edges, scaled by how well the scale is known (the holes' pitch, the film's width or one
  edge), must reach 0.55, else the detector declines. A stated format competes with the other formats of its family (35 mm, half frame and panoramic, or the 120 sizes) as with Auto and is declined when another one fits the strip best. On a strip with both film edges and no sprocket holes in view, the film's width fits 120 as well as 35 mm, so a stated 35 mm, half frame or panoramic format is declined as not fitting when the frame's long edges are found where a 120 frame would have them, more clearly than where 35 mm puts them; a weak or soft long edge alone does not decline it. It never falls back.
- **Picture** reads the picture against the film base, for scans with no film structure visible, such as a flatbed
  scan of one frame. It sorts the cells into holder, film base or light, and picture, keeps the largest connected
  picture area, picks the angle within ±10° that makes its row and column profiles sharpest, and takes the longest
  run of rows and columns in which most cells are picture. When that finds nothing it classifies again closer to
  the film base (thin film). The base it estimates from the reduced scan is read again from the pixels of the
  rebate beyond the frame's long edges, and a frame with a border on fewer than three sides is refused. Where a
  holder surrounds the film but there is no base to tell the picture from, the frame is the film area inside the
  holder, provided it holds an exposed picture: film base and holder only is not cropped.

**Auto** (the default) tries the film holder first and falls back to the picture detector when the holder method
finds no film structure: no strip edge and no sprocket holes that fit a film format, including a 120 strip whose
two edges it finds but whose frame size it cannot establish. A strip whose frames it places but cannot choose
between is declined, not handed to the picture detector, because a wrong crop is worse than none. The frame
nearest the center must also hold a picture: a blank one is declined, and no other frame is taken instead.

The film presets are starting points built from the stocks' published characteristics; the film names
are their makers' trademarks and only say which stock a recipe takes after.

## Commands

| Command | What it does |
|---|---|
| `photo.convertNegative` | Photo ▸ Convert Negative: switches the conversion on for every selected photo that is not converted (measuring each on its own scan if it has no measurement) and opens the panel. No photo selected: an error. A scan with no tonal range to measure (a flat frame) is converted without a measurement, with the reason in `notMeasured` on the first failed attempt only (the app shows it as a toast: the reason for one photo, a count for several; see the paragraph below the `develop.negative` parameter table). A photo that can't be read, or a crop with no scan pixels, is still an error. |
| `develop.negative` | Switches the conversion on or off and sets its choices; see the parameters below. With `photos: [ids]` (default: the active photo) it converts each listed photo with the same parameters in one undo step, measuring the photos that have no measurement, each on its own scan, while `measure: true` measures each again (an error while a slider drag is in progress on one of the photos: end or cancel the drag first), and returns `{photos: [{id, …the conversion}], notMeasured?: [{id, reason}]}` (the app, with several photos, reads them in the background and answers `{pending: true}` unless `wait: true`): a frame that has no measurement and no tonal range to measure converts without one and is listed, while a stated `measure: true`, `border` or `balance` change that fails for any frame is an error and stores no edit. A list of one photo converts only that photo (no Auto Sync to the other selected photos) and returns the shape below; with `photos` omitted the active photo converts, with Auto Sync. Returns the conversion, with `presetName`, `balance` and, when it measured, the `border` used (%). Switching on a photo with no measurement whose scan has no tonal range to measure (a flat frame) still converts, with no measurement, and `notMeasured` holds the reason on the first failed attempt only (see the paragraph below the `develop.negative` parameter table; a photo that can't be read, or a crop with no scan pixels, is still an error); a stated `measure: true`, `border` or `balance` change is an error instead. |
| `develop.negativePick` | `{x, y, target?}`: the film base (`target: "base"`, the default) or the gray point (`"gray"`) from the scan at a normalized point (outside 0 … 1: the nearest edge). Switches the conversion on and to Advanced, and measures it first if it has no measurement. If the scan has no tonal range to measure, the pick is kept with no measurement and `notMeasured` holds the reason on the first failed attempt only (see the paragraph below the `develop.negative` parameter table). A photo that can't be read, or a crop with no scan pixels, is still an error. |
| `crop.toFilmFrame` | Crop to Frame: `{margin?, method?, format?}`. `margin` is 0 … 10 % of the shorter side (default 1). `method` is `auto` (default: the holder method, then the picture method when the holder method finds no film structure), `holder` (the film's geometry only, declines when unsure) or `picture` (the picture's content only). `format` is `auto` (default), `35mm`, `half`, `pano`, `6x4.5`, `6x6`, `6x7`, `6x8` or `6x9` and applies to the holder detector. Finds the exposed frame of the scan and sets the crop and its angle; measures again when the conversion is on, in the same step. It changes the active photo only, also with Auto Sync on (the frame belongs to one scan). Returns `rect` (normalized in the straightened frame), `angle` (degrees), `measured`, `method` (`holder` or `picture`: the detector that found the frame), and `format` and `confidence` (0 … 1) when the holder detector found it (the keys are left out otherwise). A picked film base that finds no frame is dropped for the base the scan shows, and `note` says so. A crop that can't be measured keeps the frame found and drops the old measurement (the preset's levels apply), with `notMeasured` giving the reason. The panel shows both in its toast. No clear frame: an error that names the method tried, nothing changes. An unknown `method` or `format` is an error. |
| `develop.negativeRoll` | `{photos?, ids?, id?, balance?}`: Measure Selection as a Roll. Measures the frames `photos` names (or `ids`, or one `id`; default: the selection) as one roll and stores on each its measurement, with the balance choice (`neutral` or `scene`; default the active photo's when it is one of the frames, else the first frame's), in one undo step (an error while a slider drag is in progress on one of them: end or cancel the drag first). From process V53 a frame keeps its own levels and takes the roll's color; photos on an earlier process share one measurement of all the frames. Returns `{measured: [ids], skipped: [{id, reason}], measurements: [{id, measurement}], measurement, ownColor: [ids], balance}`: `measurement` is the shared one (`null` when no photo is on an earlier process), and `ownColor` lists the frames measured alone because the roll has fewer than three of their kind (raws, other files). The app reads the frames in the background and answers `{pending: true}` unless `wait: true`. It fails when no frame can be measured, or when photos on an earlier process share samples with no tonal range. It is a command of its own, not a mode of `develop.negative`, because it changes no setting but the measurement and its balance. |
| `develop.copy`, `develop.paste`, `develop.sync` | `groups` may name `convertNegative` and `negativeMeasurement` (see above). A paste or sync that brings the conversion without the measurement to a photo with none measures that photo, and returns `notMeasured: [{id, reason}]` for the ones it could not. |
| `develop.set` | The sliders above, by id. |

`develop.negative` parameters (each optional; an unknown name or a wrong type is an error, and then
nothing changes):

| Parameter | Type | Default | Meaning |
|---|---|---|---|
| `on` | bool | `true` | Switches the conversion on (`false`: off, still applying the other choices) |
| `advanced` | bool | unchanged | The Advanced panel |
| `preset` | string | unchanged | A film preset, any spelling (`portra400`, `Portra 400`, `PORTRA_400`) |
| `tone` | string | unchanged | `film`, `lab_standard`, `lab_soft`, `lab_hard`, `lab_highlight_soft`, `lab_highlight_hard`, `lab_shadow_soft`, `lab_shadow_hard`, `linear`, `linear_deep`, `linear_flat`, `cinematic`, `cinematic_flat`, `cinematic_rich`; `""` = the preset's |
| `look` | string | unchanged | `neutral`, `lab_warm`, `lab_cool`, `print`, `clean`; `""` = the preset's |
| `wb` | string | unchanged | `as_is`, `warm`, `cool`, `tungsten_film`; `""` = As Shot |
| `balance` | string | unchanged (`scene`) | `neutral`: the measurement brings the channel medians together, a grey scene average. `scene`: the scene keeps its own colour. A change measures the scan again in the same edit (also while off); Measure Again and switching on use the stored choice. The result states it as `balance` |
| `measure` | bool | `false`, or `true` when `border` is stated | Measure the scan again (also while off). `false` together with `border` is an error |
| `border` | number | the photo's (8 until one is stated) | % of each edge the measurement leaves out, 0 … 45. Stating it measures the scan again and the photo keeps it: a change of `balance`, `measure` and switching on later measure with it. The result's `border` is the one used |
| `clearBase`, `clearGray` | bool | `false` | Forget the picked film base or gray point |

Switching on keeps an existing measurement. A conversion pasted without one still gets a first attempt.
For a flat frame, `notMeasured` reports a failed attempt once. While conversion stays on, editing the
settings, picking colours or reopening the panel uses the preset's levels without repeating the
measurement or the notice. This lasts while the same preview, crop, orientation and balance are in use.
Switching the conversion off and on again, by the command, the section's eye or Undo, allows a new attempt.
Measure Again (`measure: true`) always retries.

```sh
lightcraft-cli run --import scan.tif develop.negative preset=portra400 app.export path=positive.jpg
```
