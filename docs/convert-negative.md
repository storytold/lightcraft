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
   orange on colour negative film), each channel's black and white point, and a balance that makes the
   scene average grey (unless **Measure** in Advanced is set to Scene Color). The measurement looks inside the crop, 8 % in from each edge (or the `border` last stated for the photo), so the film holder
   and the sprocket holes stay out of it.
2. **Simple** shows the film preset (Standard, Portra 160 / 400, Ektar 100, Gold 200, ColorPlus 200,
   UltraMax 400, Superia 400, C200, Pro 400H, CineStill 800, Monochrome) and six sliders: Exposure,
   Brightness, Contrast, Temp, Tint and Saturation.
3. **Advanced** adds:
   - **Film Base**: click the selector, then click the unexposed border of the film on the photo. The
     picked colour is the film base (black) over the measured one; the measured white point still
     applies. **Clear** goes back to the measurement.
   - **Gray Point**: the same selector for something in the scene that should come out grey.
   - **Measure**: how the scan is measured, which sets how the measurement balances colour. **Neutral**
     (the default) brings the three channels' medians together, so the scene averages grey. A scene
     dominated by one colour (a field of green, a sunset) then comes out too neutral: **Scene Color**
     keeps the scene's own colour and makes only the black and white points neutral. Changing it
     measures the scan again. The choice is made in Advanced, but the measurement belongs to the scan
     (like the crop and border it is measured inside), so it applies in Simple too. While a Gray Point
     is active in Advanced, the measured balance does not affect the conversion (the gray point states
     what is neutral), whichever Measure is chosen; clearing the Gray Point brings it back.
   - **Border** (0 … 45 %, next to Measure): how much of each edge the measurement leaves out. Releasing
     the slider measures the scan again with it, as one undo step, and the photo keeps it for its later
     measurements (the same as `border` of `develop.negative`).
   - **Tone** (Lab, Linear and Cinematic profiles) and **Color** (Neutral, Lab Warm, Lab Cool, Print,
     Clean); "From Preset" uses the film preset's own. **White Balance** (As Shot, Warm, Cool, Tungsten
     Film) starts at As Shot: presets carry their warmth in Temp and Tint instead.
   - Highlights, Shadows, Whites, Blacks, Fade, Glow and **Dynamic Range** (stops of scene brightness
     between black and white; fewer render mid-tones brighter, as lab scans do).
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
4. **Measure Again** after cropping to the frame (or when the first measurement took in the holder).
   **Done** (or Return) goes back to the panel the Convert Negative panel replaced when Photo ▸
   Convert Negative opened it (the Edit panel when none is known). Everything else in the Edit panel then
   edits the positive.

The **Film negative** box switches the conversion off and on again without losing its settings, as does
the section's eye (`develop.sectionEnabled` with `negative`); resetting the section switches the whole
conversion off.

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

Frames of one roll shot at different exposures, or with different scenes, measure differently on their own, so
the same patch can come out at different brightness in each. **Measure Selection as a Roll** (a button in the
panel while more than one photo is selected and the active photo's conversion is shown) measures the selected frames together and stores that one
measurement on each frame that gave pixels, in one undo step. Each frame is read inside its own crop, orientation and
measurement border, and the black and white points and the balance come from all the samples together. A frame
with no pixels to read (its crop is too small) is left as it was and listed. It does not switch conversions on or
change their other settings.

### Sliders

| Control | Range | Default | Panel |
|---|---|---|---|
| `negative.exposure` | −5 … 5 stops | 0 | Simple |
| `negative.brightness`, `.contrast`, `.temp`, `.tint`, `.saturation` | −50 … 50 | 0 | Simple |
| `negative.highlights`, `.shadows`, `.whites`, `.blacks` | −50 … 50 | 0 | Advanced |
| `negative.fade`, `.glow` | −100 … 100 | 0 | Advanced |
| `negative.range` (Dynamic Range) | 1 … 10 stops | 3 | Advanced |
| `negative.separation` (Color Separation) | −50 … 50 | 0 | Advanced |
| `negative.highlightHue`, `.shadowHue`, `.midHue` | 0 … 360° | 0 | Advanced |
| `negative.highlightAmount`, `.shadowAmount`, `.midAmount` | 0 … 100 | 0 | Advanced |
| `negative.highlightReach`, `.shadowReach` | 0 … 100 | 30 | Advanced |
| `negative.highlightRolloff`, `.shadowRolloff` | 0 … 100 | 0 | Advanced |

The Border has no `negative.*` control: it is the `border` of `develop.negative`. The Advanced sliders and choices apply only while the panel is in Advanced (the measurement, and so Measure's result, applies in both). Values from a file, a preset
or a client are kept in these ranges.

## How it works

The conversion is the film model of `lightcraft-film`: density grows with log exposure in the straight
part of the film's characteristic curve, so each channel is read relative to the film base (which also
removes the orange mask), levelled between its black and white points in density space, and then
coloured and toned. A preset carries what belongs to the film (the contrast of each layer, its typical
mask colour, a tone profile, a colour model, warmth and toning); the measurement carries what belongs
to the scan. Without a measurement the preset's typical mask colour stands in for the film base. A scan with no tonal range to measure (a blank frame of film base) is converted this way, so its film base can still be picked.

In the pipeline it is the first step of the scene-linear stage ([`crates/pipeline/src/negative.rs`](../crates/pipeline/src/negative.rs)),
before the camera's local tone mapping and white balance, so the measurement, the selectors and the
conversion all read the same scan values, and the automatic adjustments (Auto, auto white balance and
its selector, the B&W mix) see the positive. GPU renders run that stage on the CPU while a negative is
converted.

The measurement and the selectors read the preview-size copy of the scan. A selection is read and measured a few frames at a time, in parallel, on rayon's thread pool.

In the app, the conversion of several photos and **Measure Selection as a Roll** run in the background: the window stays usable, the activity stack shows a row (**Converting negatives**, kind `convertNegatives`, or **Measuring the roll**, kind `measureRoll`) that counts the frames and stops with its ✕, and the result is written as one undo step when the last frame is done. Stopping writes nothing. If the library, the undo history or the settings of one of the frames changed while the frames were read (an edit, an undo, another library), nothing is written and a toast says the selection changed: run the command again. Only one of the two runs at a time. A call with `wait: true`, and the CLI, MCP and scripts, run the command in place and answer with its result; the app answers `{pending: true}` otherwise. The measurement uses the
crop as the render shows it: a straighten angle is applied, so the measured area is the turned crop.
Lens and perspective corrections are not.

The film presets are starting points built from the stocks' published characteristics; the film names
are their makers' trademarks and only say which stock a recipe takes after.

## Commands

| Command | What it does |
|---|---|
| `photo.convertNegative` | Photo ▸ Convert Negative: switches the conversion on for every selected photo that is not converted (measuring each on its own scan if it has no measurement) and opens the panel. No photo selected: an error. A scan with no tonal range to measure (a flat frame) is converted without a measurement, with the reason in `notMeasured` on the first failed attempt only (the app shows it as a toast: the reason for one photo, a count for several; see the paragraph below the `develop.negative` parameter table). A photo that can't be read, or a crop with no scan pixels, is still an error. |
| `develop.negative` | Switches the conversion on or off and sets its choices; see the parameters below. With `photos: [ids]` (default: the active photo) it converts each listed photo with the same parameters in one undo step, measuring the photos that have no measurement, each on its own scan, while `measure: true` measures each again (an error while a slider drag is in progress on one of the photos: end or cancel the drag first), and returns `{photos: [{id, …the conversion}], notMeasured?: [{id, reason}]}` (the app, with several photos, reads them in the background and answers `{pending: true}` unless `wait: true`): a frame that has no measurement and no tonal range to measure converts without one and is listed, while a stated `measure: true`, `border` or `balance` change that fails for any frame is an error and stores no edit. A list of one photo converts only that photo (no Auto Sync to the other selected photos) and returns the shape below; with `photos` omitted the active photo converts, with Auto Sync. Returns the conversion, with `presetName`, `balance` and, when it measured, the `border` used (%). Switching on a photo with no measurement whose scan has no tonal range to measure (a flat frame) still converts, with no measurement, and `notMeasured` holds the reason on the first failed attempt only (see the paragraph below the `develop.negative` parameter table; a photo that can't be read, or a crop with no scan pixels, is still an error); a stated `measure: true`, `border` or `balance` change is an error instead. |
| `develop.negativePick` | `{x, y, target?}`: the film base (`target: "base"`, the default) or the gray point (`"gray"`) from the scan at a normalized point (outside 0 … 1: the nearest edge). Switches the conversion on and to Advanced, and measures it first if it has no measurement. If the scan has no tonal range to measure, the pick is kept with no measurement and `notMeasured` holds the reason on the first failed attempt only (see the paragraph below the `develop.negative` parameter table). A photo that can't be read, or a crop with no scan pixels, is still an error. |
| `develop.negativeRoll` | `{photos?, ids?, id?, balance?}`: Measure Selection as a Roll. Measures the frames `photos` names (or `ids`, or one `id`; default: the selection) together and stores that one measurement, with the balance choice (`neutral` or `scene`; default the active photo's when it is one of the frames, else the first frame's), on every frame that has pixels to contribute, in one undo step (an error while a slider drag is in progress on one of them: end or cancel the drag first). Returns `{measured: [ids], skipped: [{id, reason}], measurement, balance}` (the app reads the frames in the background and answers `{pending: true}` unless `wait: true`). It fails when no frame can contribute or the pooled samples have no tonal range. It is a command of its own, not a mode of `develop.negative`, because it changes no setting but the measurement and its balance. |
| `develop.copy`, `develop.paste`, `develop.sync` | `groups` may name `convertNegative` and `negativeMeasurement` (see above). A paste or sync that brings the conversion without the measurement to a photo with none measures that photo, and returns `notMeasured: [{id, reason}]` for the ones it could not. |
| `develop.set` | The sliders above, by id. |

`develop.negative` parameters (each optional; an unknown name or a wrong type is an error, and then
nothing changes):

| Parameter | Type | Default | Meaning |
|---|---|---|---|
| `on` | bool | `true` | Switches the conversion on (`false`: off, still applying the other choices) |
| `advanced` | bool | unchanged | The Advanced panel |
| `preset` | string | unchanged | A film preset, any spelling (`portra400`, `Portra 400`, `PORTRA_400`) |
| `tone` | string | unchanged | `lab_standard`, `lab_soft`, `lab_hard`, `lab_highlight_soft`, `lab_highlight_hard`, `lab_shadow_soft`, `lab_shadow_hard`, `linear`, `linear_deep`, `linear_flat`, `cinematic`, `cinematic_flat`, `cinematic_rich`; `""` = the preset's |
| `look` | string | unchanged | `neutral`, `lab_warm`, `lab_cool`, `print`, `clean`; `""` = the preset's |
| `wb` | string | unchanged | `as_is`, `warm`, `cool`, `tungsten_film`; `""` = As Shot |
| `balance` | string | unchanged (`neutral`) | `neutral`: the measurement brings the channel medians together, a grey scene average. `scene`: the scene keeps its own colour. A change measures the scan again in the same edit (also while off); Measure Again and switching on use the stored choice. The result states it as `balance` |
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
