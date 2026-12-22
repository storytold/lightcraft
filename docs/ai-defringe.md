# AI Defringe

Optics ▸ Defringe ▸ **AI Defringe** is a per-photo switch with an **Amount** (0 to 100). It removes colour fringes of
every hue (purple, blue-violet, green) with a trained network, and leaves real colours alone. Turning it on the first
time starts at 100; turning it off keeps the Amount. It acts on the requesting photo only (Auto Sync never copies its switch or Amount),
and is undoable. Resetting Optics clears the switch. The manual Defringe sliders below it (Purple and Green Amount and their hue ranges) still work, on
their own or together with it.

## Installing your own model

AI Defringe needs a model, and **LightCraft ships none**. The ONNX must meet
[the defringe model contract](#the-model-contract).

1. Use the compatible ONNX on its own, or put the model author's `defringe-model.json` beside it.
   To supply that metadata yourself, use the example in Settings ▸ AI Defringe ▸ **Model manifest help**
   or the template below. Without JSON, LightCraft derives the name from the file and shows the
   licence as "Not stated".
2. In Settings ▸ AI Defringe, choose **Install from file…** and select the **ONNX file**.
3. Review the name, licence and notice shown in Settings and choose **Accept and Install**.

The manifest records the licence published by the model's author. If the licence
is missing or unclear, check with the author before using the model commercially.

If LightCraft reports a malformed `defringe-model.json`, correct it or move it out of the ONNX
folder before retrying with the ONNX alone.

Without a model, the section says where to install one. If you remove an installed model,
you can still switch AI Defringe off on photos that used it. Builds without the model runtime
(the web build, or a native build without the `denoise` feature) say so.

## How it works

For each photo with AI Defringe on, the model reads the picture at the Defringe stage: the full-size source (or the
smart preview while the original is offline or unreadable) developed with the default settings up to that point
(white balance, exposure, lateral chromatic aberration removed, and the camera's own lens corrections; no crop or
rotation). Its correction is kept as a gain per channel for each pixel it
changes, applied to the source picture before the develop pipeline. Lateral chromatic aberration correction reads each
colour plane of a pixel from a slightly different place in the source, so each plane's gain is moved back to where it
was read from (spread over the four source pixels around it). So:

- The edit never makes the correction again. Moving any slider, Amount included, uses the one already made.
- A render smaller than the source (the loupe, thumbnails) takes the mean gain over each of its pixels, so thin
  fringes aren't missed between samples.
- An export with AI Defringe on and no correction yet makes it before it renders, and fails with a message when no
  model is installed. It never comes out without the correction it was asked for.

The correction of the photo being edited is made in the background (Activity shows it and can cancel it) and kept in
`<library>/ai-defringe/<key>.lcadf`, named by a hash of the photo's content, the lens database profile pinned to it, the model file's
SHA-256 and the algorithm version (`crates/engine/src/aidefringe.rs`, `VERSION`). It is cached data: Clear (`aiDefringe.clear`) deletes it and it
is made again when wanted. A file is compressed, checksummed and read as hostile input. Up to 24 corrections stay in
memory; each holds only the pixels it changes.

Inference runs in pure Rust on the processor, with the same ONNX reader and convolution runner as AI Denoise
(`crates/denoise/src/defringe.rs`). The network runs on 256 px tiles overlapping by 32 px, blended with linear ramps,
and tiles without an edge are skipped. The picture is converted to OkLab once, as one plane covering the whole picture
(12 bytes a pixel, about 288 MB for 24 MP). The network's output is built in bands of 768 rows, so only one band's
blend buffers exist at a time; the result is identical to working on the picture whole (`bands_and_tiles_leave_no_seams`). On an Apple M-series
processor a 24 MP photo's tiles take about 1.5 s with ten threads. There is no graphics card path yet.

### What the host does with the network's output

The network only proposes a change; the host decides how much of it to keep. These guards are fixed, not learned:

1. **Lightness is never changed.** Only OkLab a and b move.
2. **Only near edges.** The change is scaled by `smoothstep(0.05, 0.20, r)`, where `r` is the range of OkLab L within
   7 × 7 px, so flat areas are never touched.
3. **Bounded.** The change is at most `0.15 · tanh(Δ)` per channel, scaled by the gate's sigmoid, and no larger than
   the pixel's own chroma plus 0.01.
4. **To grey, not past it.** The part of the change against the pixel's colour stops at grey.
5. **Not green unless it was.** A pixel that wasn't green (chroma above 0.01, hue 100° to 170°) keeps at most 0.01 of
   green chroma.
6. **No more colourful than its neighbourhood:** at most 1.2 × the highest chroma within 7 × 7 px.
7. **Toward the surroundings.** Of each change, only the part that moves the pixel toward the mean colour of the
   untouched pixels within 7 px is kept, at most up to it, and rules 4 to 6 are applied to it again. Without this, a correction that stopped at grey could move
   a purple fringe sideways into a brown-orange rim.
8. **Exact elsewhere.** A pixel whose colour moves by 1e-5 or less keeps its exact value.

## The model contract

`defringe-model.json` is optional. If you supply one, replace `file` with the exact ONNX
filename (no path), the example `sha256` with the actual hash of that file, and `licence`
with the licence stated by the author. `notice` and `url` are optional. All other fields
below are required, and unknown fields are refused. The JSON is limited to 64 KiB.
AI Denoise uses a [different, required manifest](denoise.md#denoise-manifest-example).

```json
{
  "id": "my-defringe",
  "name": "My defringe model",
  "version": "1",
  "licence": "Replace with the model's licence",
  "file": "my-defringe.onnx",
  "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
  "contract": "lightcraftDefringe1"
}
```

Use a short identifier of up to 64 ASCII letters, digits, dots, underscores or hyphens for `id`.
`name` and `version` are the model's display name and version string.
Keep `contract` set to `lightcraftDefringe1`.

To compute the SHA-256 of your ONNX, replace the example path with the path to
your model file. Keep the path in quotes if it contains spaces.

- PowerShell: `Get-FileHash -Algorithm SHA256 -LiteralPath "./my defringe.onnx"`
- macOS: `shasum -a 256 "./my defringe.onnx"`
- Linux: `sha256sum "./my defringe.onnx"`

Copy only the 64 hexadecimal digits into `sha256`.

The ONNX file is read by LightCraft's own bounded reader: operators Conv, LeakyRelu, MaxPool (2 × 2), ConvTranspose
(2 × 2, stride 2), Concat and DepthToSpace (CRD), as for AI Denoise.

- **Input** `[1, 20, 128, 128]`: a 256 px tile of five planes folded space-to-depth 2 × 2 (channel `c·4 + i·2 + j` is
  plane `c` at row offset `i`, column offset `j`). The planes are OkLab L, a and b, `log2(Y + 2⁻¹²) / 12` with Y the
  Rec.2020 luminance, and the clip mask (1 where the 5 × 5 mean of the brightest channel is within 7 % of the
  picture's top). The picture is linear Rec.2020 divided by its top (the 99.9th percentile of the brightest channel),
  and converted to OkLab by way of linear Rec.709 with negative values clamped.
- **Output** `[1, 3, 256, 256]`: Δa and Δb before `tanh`, and the gate before its sigmoid.

The install command takes back the model description `aiDefringe.models.inspect` gave, which the user accepted, and
installs nothing if the file or its description changed since. Installation checks the manifest, the file's size (at most 256 MB) and SHA-256, the network's shape, and runs it twice
on a synthetic fringe: it must give finite colours, the same answer both times, and keep lightness. A model that fails
is not installed and the one already there stays.

## Commands

`aiDefringe.toggle {id?, enabled?}`, `aiDefringe.status {id?}`, `aiDefringe.pump`, `aiDefringe.make {id?}` (makes a
correction now and waits, for scripts), `aiDefringe.retry {id?}`, `aiDefringe.clear`, and `aiDefringe.models.inspect
{path}`, `.install {path, model, acknowledged: true}` (`model` is the description `.inspect` gave, which the user
accepted), `.remove`. The develop control is `optics.aiDefringe` (with
`optics.ai_defringe_on` in the settings, as AI Denoise has `enhance.denoise_on`). The models folder is
`<config>/defringe-models`, or `$LIGHTCRAFT_DEFRINGE_MODELS`. LightCraft writes and deletes only an `installed` folder
inside it, so the models folder can be one that holds other files. That folder holds the model (`installed/model`) and,
during an install, the new model being written (`installed/installing-<process id>`) and the previous one
(`installed/previous`), kept until the new one is in place.

## Limits

- No model is distributed with LightCraft or offered for download.
- The correction is made from the plain picture, not the AI-denoised one.
- Export preparation sizes AI Defringe work from the correction's grid or from metadata and a
  short header prefix, without decoding the original; damage to the original's body after a
  valid header is left to the renderer's loader/fallback, so such an export may reserve the
  full-size estimate even when the render falls back to a smart preview.
- Processor only; a graphics card path and a background queue for photos other than the one being edited remain to
  do.
- The Amount scales the gain linearly; at Amount 100 the result is the model's.
