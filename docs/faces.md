# Faces

LightCraft reads the face names other apps (Lightroom, digiKam…) write into your photos, shows them in the loupe
(boxes you can switch off, resize and remove) and groups photos by person in the People view. This page is about the
*models* that find and recognise faces by themselves.

## Nothing is bundled; every model is an opt-in download

No model weights are part of LightCraft. Each one is a file you choose to get, from **Settings ▸ Faces**:

- **Face detection:** [YuNet](https://github.com/opencv/opencv_zoo/tree/main/models/face_detection_yunet) (232 KB, MIT).
  It runs in LightCraft's own code, with no extra runtime. It was trained on the WIDER FACE dataset; an MIT licence on
  weights does not settle that dataset's terms, so this is flagged for the maintainer. It finds faces; it does not
  identify anyone. **Photo ▸ Metadata ▸ Detect Faces** offers the download the first time you use it.
- **Face recognition models** are large (AuraFace is 261 MB), and their licences and training data deserve a decision by
  the person installing them. Everything works without one: names from XMP, the People view, the face boxes.
- **Recognition runs in LightCraft's own pure-Rust CPU interpreter**, shared with the detector. Dense
  convolutions use bounded im2col and single-thread float32 GEMM (ndarray 0.17.2 / matrixmultiply 0.3.11, MIT or Apache-2.0, default/BLAS/threading features disabled);
  depthwise convolutions use row-wise Rust loops. There is no nested thread pool. No C or assembly is compiled by
  this dependency path. Desktop and CLI builds always include recognition (there is no separate cargo feature for it). The browser retains its existing model-install/background-scan restrictions.

### Supported graphs and limits

The pinned SFace 2021dec and AuraFace v1 files both use ONNX opset 11. Their combined operators are **Conv** (including
SFace's depthwise groups), **BatchNormalization**, **PRelu**, **Add**, **Sub**, **Mul**, **Dropout** (inference identity),
**Flatten**, and **Gemm**. The shared engine also supports the detector's Relu, Sigmoid, MaxPool, nearest whole-number
Resize, Transpose and constant-shape Reshape, plus GlobalAveragePool and Identity. This is a limited inference engine:
other operators (including MatMul and Concat), custom domains, training graphs, unsupported attribute combinations,
external/sparse weights and non-float32 inputs/outputs fail to load with an explicit error.

Shapes and attributes are checked before installation's self-test, including all intermediates and the promised output
size. Files are limited to 512 MiB, combined weights to 64 Mi elements (256 MiB of float32), rank to eight and live tensors plus
retained convolution scratch to 512 MiB. All supplied weights and produced activations must be finite. Embeddings retain the
manifest's RGB/BGR and mean/std preprocessing, and are normalized using a bounded float64 norm to avoid float32 overflow.

The agreement figures below come from a one-off comparison against an independent ONNX reference runtime, run outside
this repository; that tooling is not part of it, so those figures cannot be reproduced from here. What the repository
does check is listed under "Agreement and regression coverage".

## Downloading a model

**Settings ▸ Faces ▸ Download** (or Photo ▸ Metadata ▸ Detect Faces, which offers it for the detector):

1. A dialog shows the model's licence, whether commercial use is allowed, what it was trained on (or that this is not
   known) and which site the file comes from. **Download stays disabled until you tick "I have read these terms and
   accept them for my own use".** Nothing is fetched before that.
2. LightCraft downloads the file from the model's own repository (GitHub for YuNet and SFace, Hugging Face for
   AuraFace), at an address pinned to a commit, over https, in pure Rust (the `lightcraft-fetch` crate: no `curl`, no
   OpenSSL). An interrupted download resumes where it stopped.
3. The file must match the model's recorded size and SHA-256, or it is thrown away. A file that matches is installed
   by itself. Nothing else is sent anywhere, and no token or account is involved.

**Open page** opens the model's own page in your browser if you would rather get the file yourself.

## Adding a model file yourself

Adding a model is how you say you want it: once it is installed it is **chosen and recognition is switched on**, with no
further step. The one question is its licence, and that comes first.

1. **Settings ▸ Faces ▸ Add a model file…**, or drop a `.onnx` file on the window.
2. LightCraft looks at the file (it never runs it at this point): it recognises models it knows by their SHA-256, and
   for any other file it reads the input and output shapes and describes what it assumed (112 × 112 aligned faces,
   RGB, `(x − 127.5) / 127.5`, one vector per face: the ArcFace convention that InsightFace models also use).
3. The same dialog shows the licence, whether commercial use is allowed and what the model was trained on, and
   **Install stays disabled until you tick the acceptance box**.
4. The model is copied into LightCraft's models folder and checked against the original by hash.

Non-commercial models (InsightFace, for example) can be added this way for your own use; LightCraft never bundles,
hosts, downloads or links them from a picker, and the dialog says so.

The newest model is the one in use. An earlier one stays installed, **Use** switches back, and each model keeps its own
cache of embeddings (`face-embeddings-<model id>.bin` in the library folder), so going back does not start over. Removing
the model in use hands over to another installed one. Results of the model that was running when you switched are
discarded, never mixed into the new one's index.

### Bring your own models: `catalog.json`

LightCraft's built-in list only holds models whose terms let the project point at them. For anything else (a stronger
recogniser whose weights are for research use, a model you trained, a mirror you trust) put a `catalog.json` in the models
folder. Each entry is a model manifest plus the address to fetch it from, and it then gets the same **Download** button as
a built-in model, with its licence notice shown before anything is fetched. LightCraft ships and links to none of them: what
the file says, and whether you may use the weights, is yours to check (the dialog shows the notice you wrote, in a warning
colour unless you marked the model `"commercial": "yes"`).

```json
{ "models": [ {
    "id": "my-recogniser", "name": "My recogniser (R50)", "version": "1", "role": "embedder",
    "url": "https://example.org/weights/recogniser.onnx",
    "sha256": "(64 lowercase hex digits)", "sizeBytes": 166000000,
    "licence": { "name": "Research use only", "commercial": "no", "notice": "Not for commercial use." },
    "provenance": "Trained on ...",
    "output": { "kind": "embedding", "dim": 512 },
    "thresholds": { "matchCosine": 0.4 },
    "speed": 1.7
} ] }
```

`speed` is optional: how many times faster the model is than a ResNet-100 (1.7 for a ResNet-50, 7 for a MobileFaceNet; see the
next section). Settings ▸ Faces shows it as "1.7× faster than a ResNet-100 model", also before the model is downloaded; leave it
out if you have not measured it and nothing is shown. `input` may be left out (112 × 112 RGB, `(x − 127.5) / 127.5`, the ArcFace convention that InsightFace-style models use); say
otherwise with `"input": {"width": 112, "height": 112, "colour": "bgr", "mean": [0,0,0], "std": [1,1,1]}`. `sha256` and
`sizeBytes` are required (a download is checked against them), the address must be `https`, and the model must give one
vector per face. A bad entry is reported in Settings ▸ Faces and skipped; the rest still load. The same file by hand
(Add a model file…) is recognised by its hash and gets the terms you wrote. Models you cannot or do not want to list can
still be added by file; non-commercial models are never offered by the built-in list.

A download waits in the `.downloads` folder inside the models folder, under a file name LightCraft makes from the end of
its address (for a catalog entry; the built-in models have fixed names). Anything after `?` or `#` is dropped, only
letters, digits, `.`, `_` and `-` are kept, and the name is cut at 80 characters. If the result does not end in `.onnx`,
is just `.onnx` or starts with a dot, the name is `model.onnx`. So `a+b.onnx` and `ab.onnx` get the same name, and so do all
addresses that do not end in a usable `.onnx` name. Names are compared ignoring upper and lower case.

Models whose downloads get the same name are downloaded one at a time: while one is downloading or waiting to be installed,
starting another in the same LightCraft session is refused. Separate sessions (the desktop app, the CLI and the MCP server
running at once) do not know of each other's downloads, and nothing stops them from using the same file.

The models folder is `<config>/models` (`%APPDATA%\LightCraft\models` on Windows, `~/Library/Application Support/LightCraft/models`
on macOS, `~/.config/lightcraft/models` on Linux), or `$LIGHTCRAFT_FACE_MODELS`. The desktop app, the CLI and the MCP
server share it.

## What is known about the models LightCraft recognises

| Model | Licence of the weights | Trained on | Notes |
| --- | --- | --- | --- |
| YuNet 2023mar (detector) | MIT | WIDER FACE | 232 KB |
| AuraFace v1 | Apache-2.0 | "a commercial dataset", undisclosed | 261 MB; the best measured on sculpted busts |
| SFace 2021dec | labelled Apache-2.0 | undocumented (the upstream repository mentions CASIA-WebFace, VGGFace2, MS1MV2) | 39 MB; two questions about commercial use are unanswered upstream |

"Commercial use allowed" in the dialog is the weights' licence; it says nothing about the training data.

## How fast are the models

The current pure-Rust runner was measured in standard release mode (no `target-cpu=native`) on Windows,
Ryzen 9 7945HX, over **40 aligned photographic crops** from `corpus/public-faces` (public-domain sources in
`SOURCES.tsv`). Each call runs on one thread. Preprocessing, inference and unit normalization are included;
model loading, photo decoding, detection and alignment are excluded.

| Model | Pure Rust / face (median) | Speed (R100 = 1×) |
| --- | ---: | ---: |
| SFace 2021dec (39 MB) | **33.82–36.29 ms** | **6.9×** |
| AuraFace v1 (261 MB) | **233.18–252.14 ms** | **1×** |

The ranges are medians from two runs (the rerun reproduced the same embedding errors).
Five faces cost about **169–181 ms with SFace**, or **1.17–1.26 s with AuraFace**, just for recognition; ten faces cost
338–363 ms / 2.33–2.52 s. Decoding, detecting and aligning the photo add to this. The background scan parallelizes photos
using its existing bounded worker pools; the recognizer never creates an inner pool. These serial estimates do not imply
whole-library throughput. Convolution dominates the profiled model time. Dense kernels lower at most 256 positions
with contiguous plane copies and explicit border masks; depthwise kernels remain direct. CPU-dispatched Rust
AVX-512 intrinsics improve supported x86 CPUs; other CPUs and wasm use the dependency's Rust fallback.
AuraFace remains a costly CPU choice (its load time is 120–172 ms).

SFace's builtin speed metadata now uses the measured 6.9× ratio. User `catalog.json` ratios remain user-provided.
Older published tables for MobileFaceNet/R50/R100 came from a different runtime and are not measurements of this runner; architecture
names alone do not guarantee the same speed, and those additional model files were not verified in this task.

### On the GPU

On a machine with a usable GPU, the whole detector and recogniser run on it through wgpu (`crates/gpu/src/faces.rs`).
The interpreter lowers the graph to a flat program for the input's shape (`crates/faces/src/net/program.rs`): each
convolution (`wgsl/faces_conv.wgsl`: an implicit matrix product that gathers the input straight into workgroup memory,
cuts K into slices when a map is small, and a direct kernel for depthwise layers) and every other operator (activations,
batch norm, PRelu, broadcasting add/sub/mul, max pooling, nearest upscaling, transposes, global pooling and the fully
connected layer, `wgsl/faces_ops.wgsl`) is a kernel, every value stays on the device between layers in reused
buffers, and a run is one upload, one submission and one read-back. Shape-only operators make no step. A model that
needs something the program cannot express runs its convolutions one by one on the GPU instead. Several faces of one
photo go together (`Embedder::embed_batch`, up to 16 per submission).

The CPU interpreter remains the reference. After a model loads, a background check (a row in the activity stack, "Checking
the GPU for faces") runs it once on the CPU and twice through the GPU on a fixed test input: the GPU is used only when
every output is within 1e-3 of the CPU's (relative to the output's largest value) **and** it was faster; until then,
and whenever the GPU is switched off (`LIGHTCRAFT_GPU=0`, `LIGHTCRAFT_GPU_BACKEND=off`, the GPU preference, or **Settings ▸
Faces ▸ Run face models on the CPU only**), missing, wrong or slower, the model runs on the CPU. The first GPU error,
or a result of the wrong size or with values that are not finite, drops it for that model. Settings ▸ Faces shows
which device each model runs on (`faces.gpu`). The weights stay on a device of the scan's own (separate from the
editor's) while the model is loaded, at most 768 MB per model.

The background scan's pace also limits the GPU: paused or light, one model run at a time and the GPU busy at most a
quarter of the time (the editor renders on the same GPU); normal, two at once and three quarters; full, as fast as it
goes.

Measured on Linux with a Radeon (Vulkan) and a 32-thread CPU, one call at a time, machine under very heavy load from
other jobs (load average 100–250, so the absolute numbers are noisy):

| Model | CPU | GPU, one layer at a time | GPU, whole network | Batch of 16, per face |
| --- | ---: | ---: | ---: | ---: |
| YuNet (640², one photo) | 58–60 ms | 85–89 ms | 21 ms | – |
| SFace 2021dec | 40–42 ms | 47–51 ms | 9.6 ms | 8.1 ms |
| AuraFace v1 | 295–308 ms | 165–172 ms | 70–73 ms | 71 ms |

`LC_FACE_MODELS=<folder> cargo test --release -p lightcraft-gpu faces::tests -- --include-ignored --nocapture` checks
agreement on the real models and every operator, and prints these timings.

### Agreement and regression coverage

The public-crop embeddings match the reference runtime's outputs:

| Model | Maximum absolute component difference | Mean absolute difference | Minimum cosine | Mean cosine |
| --- | ---: | ---: | ---: | ---: |
| SFace | 2.0266e-6 | 2.0542e-7 | 0.999999999992 | 0.999999999994 |
| AuraFace | 1.2219e-6 | 1.2725e-7 | 0.999999999990 | 0.999999999993 |

Maximum component difference relative to the largest reference component was 8.60e-6 / 7.10e-6, below 1e-3.
Twenty seeded synthetic recognition nets also agree (maximum absolute embedding difference 7.45e-7).
Unit regressions cover normalization, PReLU broadcasting, transposed Gemm/optional bias, odd grouped convolutions,
reuse of padding, retained scratch/constant-copy limits, invalid manifests, overflow, concurrent calls, and malformed/truncated/ambiguous ONNX fields.
These establish inference agreement, not face-identification accuracy or Lightroom parity.

The shared YuNet graph is also compared against the reference runtime on four synthetic pictures. It passes an absolute
1e-6 plus relative 1e-3 tolerance. The reference's sigmoid uses a clamped rational approximation; LightCraft keeps its existing
exponential sigmoid. Tiny confidence outputs differ by at most 4.47e-7 absolute (6.44% relative on the blank picture),
far below the 0.6 detection threshold. Neither pinned recognizer uses Sigmoid. No approximate activation or reduced
precision was introduced to get the speed figures.

`LC_FACE_MODELS=<folder> cargo test --release -p lightcraft-faces runtime::tests::real_models_pass_the_self_test -- --ignored --nocapture`
runs the installation checks against locally supplied, hash-recognized model files. Models/crops stay out of git.

### And how well do they recognise?

Published numbers only, each copied from the model's own page (we have not re-run them). Higher is better. They are
standard face-verification benchmarks: **IJB-C** (hard, mixed-quality photos; true-accept rate at one false accept in
10,000), **CFP-FP** (frontal against profile) and **AgeDB-30** (years apart), both in percent.

| Model | Speed (R100 = 1×) | IJB-C | CFP-FP | AgeDB-30 | Source |
| --- | --- | --- | --- | --- | --- |
| MobileFaceNet (InsightFace buffalo_s / buffalo_sc) | 7× faster | 95.02 | 98.00 | 96.58 | InsightFace model zoo |
| SFace (OpenCV Zoo) | 6.9× faster (current Rust) | not given | not given | not given | OpenCV Zoo says 0.9940 on a set it does not name |
| ResNet-50 (InsightFace buffalo_l) | 1.7× faster | 97.25 | 99.33 | 98.23 | InsightFace model zoo |
| ResNet-100 (AuraFace v1) | 1× | not given | 95.19 | 96.10 | its Hugging Face page |
| TopoFR R50 / R100 / R200 (Glint360K) | 1.7× / 1× / 0.5× | 97.27 / 97.60 / 97.84 | not given | not given | TopoFR repository |

Read with care: the sources report different sets, so the blanks are not zeros and the rows are not all on the same
yardstick. What the numbers do say: a ResNet-50 recogniser is about two points above a MobileFaceNet on IJB-C, a ResNet-100
or 200 adds only a few tenths more, and AuraFace's published CFP-FP and AgeDB-30 are below buffalo_l's ResNet-50 despite being
a ResNet-100 (so it is not the accuracy choice its size suggests). InsightFace's pretrained weights are, in its own words,
"available for non-commercial research purposes only"; TopoFR's page states no licence for its weights.

## Finding faces yourself

**Photo ▸ Metadata ▸ Detect Faces** (`faces.detect`) runs the YuNet detector on the selected photos and adds what it finds as
unnamed face boxes, in one undo step. A new run replaces earlier detections; boxes that came from XMP, or that you drew or
named, are never touched (and a face that already has one is not boxed a second time), and no sidecar is written.
If the camera got the orientation wrong, use **Rotate Left** or **Rotate Right** before running Detect Faces.
The detector follows those turns and ignores crops and other edits. It reports boxes and landmarks in the original
EXIF-oriented photo coordinates, the same frame used by XMP regions. `apply: false` only reports.
It finds faces of about 10 pixels and up in a
640-pixel version of the photo (so very small faces in a large group photo can be missed; looking at tiles is planned).
The detector's output matches OpenCV's own YuNet on a 45-photo public-domain test set (97 of 99 faces found by both,
mean box overlap 0.97), including marble busts and paintings, with no false boxes on the landscape and architecture
photos in the set.

## Editing face boxes with the keyboard

Open a single photo and turn on **View ▸ Loupe Overlay ▸ Face Boxes**. Leave any active
crop, mask, removal or red-eye tool. Press **Tab** to focus a face box. The arrow keys move
the box in the direction you see on screen, even after rotating the photo. **Shift** with
Left or Right adjusts the right edge, and **Shift** with Up or Down adjusts the bottom edge.
Press **Enter** to name the face. Confirming with **Enter** or cancelling with **Esc**
returns focus to that box. **Delete** or **Backspace** removes the focused box.
Focus then moves to the face overlay, where pressing Delete again leaves the photo
and other boxes alone. **Tab** moves on to the next control.

Each change can be undone separately. Moving, resizing and removing boxes leave
the sidecar untouched.

## Suggesting who is in a photo

With **Recognise faces** switched on in Settings ▸ Faces and a recognition model chosen (**Use**; the switch cannot be
turned on before one is, and turns itself off when the last recogniser is removed), LightCraft works out, in
the background, what each face in your library looks like to the model, and uses the faces you have already named to
suggest names for the ones you have not:

- An unnamed face with a good match gets a dim label such as **Jane Doe?** in the loupe. Click it and the name box opens
  with the guess filled in; Enter confirms. Any other unnamed face shows **Add name** when you point at it. Clicking a name
  lets you change it, and clearing the box removes it. Typing completes from the people you have already named.
- **Nothing is ever named for you.** A suggestion is only a label until you confirm it, and a suggestion appears only when
  the match is strong *and* clearly ahead of the next person: it is better to leave a face unnamed than to name it wrongly.
  Naming a face also makes it one of the faces the others are compared with, so the suggestions improve as you go.
- Faces come from the names other apps wrote into your photos (read from XMP), from Photo ▸ Metadata ▸ Detect Faces, or both. A face is
  aligned using the detector's five landmarks (eyes, nose, mouth corners) when it finds the same face, and cut out by its box
  otherwise. Each face goes through the model twice, as it is and mirrored left to right, and the two results are averaged
  (issue #1920): the same person then matches more often. On 1,800 LFW pairs with AuraFace v1, at its match bar of 0.40,
  94.3 % of a person's pairs matched instead of 93.1 % (92.9 % instead of 89.3 % for faces 37 pixels wide, 82.4 % instead
  of 76.8 % at 24 pixels), and no pair of two different people matched either way. It doubles the time the model takes per
  face. Faces scanned before this are embedded again, once, by the next scan.
- Everything stays on your computer. The embeddings (one short list of numbers per face) are cached in the library folder in
  `face-embeddings-<model id>.bin`, one file per model, so switching models back and forth does not start over; if a
  file's `<model id>@<sha256>` tag changes, the old cache is moved aside to `face-embeddings-<model id>.<hash>[.n].bin`
  rather than overwritten (nothing reads or prunes those archives yet; each is about the size of the cache it was, which can grow beyond 1 GiB). They are not part of
  the catalog and not written to XMP.

### The background scan

Turning recognition on starts a scan of the whole library, once, in the background:

- A photo that already has face boxes (from XMP, or drawn, or named) has its faces embedded.
- A photo with **no** face boxes at all is searched with the detector, and what it is sure of becomes that photo's unnamed
  face boxes (marked "Detected by YuNet", so a manual Detect Faces replaces them), embedded in the same pass. Photos are
  searched once: `face-scanned.bin` in the library folder remembers which, so a photo whose boxes you remove is not boxed
  again. These boxes are LightCraft's own bookkeeping: not an undo step, never written to a sidecar.
- Photos you have named faces in go first, then the rest. Raw files are read through the camera's embedded preview (much
  faster than decoding the raw); everything else is rendered at 2048 pixels.
- The scan follows **Rotate Left** and **Rotate Right**, as Detect Faces does: it reads the photo the way you turned it,
  and a photo you turn later has its faces read again. It is not searched again: boxes the scan made on the sideways
  picture stay, and faces it missed there stay missed, until you run Detect Faces on the photo. A turn only reaches the
  results that are loaded: a photo turned from a session that has not run recognition (a single `lightcraft-cli`
  command) or while another recognition model is chosen keeps the old result for that model until it is turned again.
  Results stay loaded when recognition is switched off, so a photo turned then loses its old result and is read again
  when recognition is switched back on.
- **How hard it works follows what you are doing.** While there is work, an idle window updates progress about four
  times a second. If it is already drawing frames, the app calls `faces.pump` up to 20 times a second. A change of pace
  or the last worker finishing can bring the next update forward. Dragging, typing or scrolling starts no new work.
  When the pointer moves or the window is minimized, the scan runs at
  **light**, one photo at a time on two threads. Idle for three seconds, or the window still on screen but with another
  app in front (you are working elsewhere): **normal**, half of the processor's threads. Idle and looking at the progress
  (Settings ▸ Faces, or the People view): **full**, four fifths. Photos already running are never interrupted, and a
  change of pace takes effect at once.
- **Threads and photos.** Most of a photo's cost is its parallel work (decoding, developing the picture), so the pace sets the
  size of a pool of threads for that work: two, half the machine, four fifths. The scan has pools of its own, not the one the
  loupe and exports use (which has no priorities), so a slider drag never queues behind a scan. Earlier measurements (with a different runner) on a 32-thread
  desktop with 4 photos at once: about 6.4 photos a second at full pace (a pool of 25 threads), 6.0 at normal (16) and 1.8
  when light (2 threads).
- **Memory** limits the number of photos at once as much as the processor does: a photo in progress holds about 180 MB
  (peak memory grew by that much per extra worker), so at most half of the memory budget (a quarter of the RAM, at most
  1.5 GiB, unless `LIGHTCRAFT_MEMORY_MB` says otherwise; a container's, cgroup's or Windows job's memory limit counts as the
  RAM when smaller) is given to them, though one photo is always worked on however small the budget: about four photos at
  once on a default setup, whatever the core count. Eight at once was not much faster and needed about twice the memory
  (a 2.0 GB peak against 1.1 GB). `LIGHTCRAFT_FACE_THREADS` replaces these limits with a number of your own. The app queues enough work to
  keep workers busy between updates. With its 250 ms refill interval, the limit for running and waiting photos together
  is five times the worker count plus ten. At light pace that means one running photo and up to 14 waiting. Other callers
  can set `refillMs` on `faces.pump`. The default is 50 ms and the engine limits the interval to 50–250 ms.
- **Earlier scan speed (a different runner).** A mixed raw and JPEG library of 184 photos (the raws read through their embedded previews, 73 photos searched
  for faces) took about 29 seconds on that machine at full pace: roughly 6 photos a second, so the first scan of 10,000 photos
  is a matter of half an hour; after that only new photos are looked at. Settings ▸ Faces shows how many are left, with a progress bar, and the activity stack shows "Finding faces" meanwhile. After you accept a model's terms
  you are returned to that tab, so the download and then the scan can be watched there; the main window has no status bar.
- Opening another library starts a fresh scan state; nothing learned about one library is used in another.

### The People view

Until recognition is set up, a line at the top says what it takes and has one button: **Set up face recognition** (no model
yet: it opens Settings ▸ Faces, where the download is) or **Turn on** (a model is installed, recognition is off: it switches it
on there and then). The loupe's name box offers the same ("Set up name suggestions…" / "Turn on name suggestions"), and so
does a person's page.

**People** shows a card for each named person (their face, with the number of photos they are in on the picture) and, below
a line, the **Unnamed faces**: every face nobody has named, as cropped pictures (the first 3,000; the count at the right
says "3000 of N" when there are more). With recognition running, faces that look
alike are next to each other (put in order by looking at every pair, for up to the first 3,000 embedded faces), and a face
the named ones recognise carries the name they suggest along its bottom edge; click that name to accept it for that face.
To name a group: click faces to select them (Shift-click selects a range, **Select all** takes every one listed), type a
name in the bar that appears (people already named whose name has what you type are offered), press Enter: all of them are named at once, as
one undo step. Selecting names nothing.

The faces are put in order on a thread of their own, so the window never waits for it. After an edit the last finished
order stays on screen, without the faces just named, until the new one comes in; opening People before there is an order
says "Putting the faces in order…" until the first one is ready. A run reuses the last one's comparisons with the
named people and redoes only those that changed: after a naming, the unnamed faces are compared with that person again
and with nobody else. The look-alike order is worked out again in full whenever the set of unnamed faces changes. While the scan runs, the list
takes in what the scan found at most every ten seconds, and at once when the scan is done.

The cards and the unnamed faces are those of the photos the view shows: the source chosen in the sidebar (a folder, an
album, Picks, Recently Added…), whose name follows the **Named People** title, narrowed by the filter bar (a date, a
rating, a keyword…; a person filter aside). Show a shoot's folder to name the faces in it. All Photos, Missing Photos and
Recently Deleted list everyone in the library, and a file only browsed in a folder holds no one until it is added to the
library. A person's page, Rename Person and the suggested names still look at the whole library. With an "in the
last N days" rule (in the filter bar or a smart album shown), the cards and the unnamed faces move on with the clock as
the grid does.

The cards come with the most photos first. The **Sort** menu in the header, left of the count, shows them **By name**
instead: A to Z, ignoring capitals. The choice is saved with the window's settings; `people.sort {by?: "photos" | "name"}`,
without `by`, switches between the two.
In a narrow window the menu loses its label and narrows, and the source's name and the way back to a person shorten, so
nothing in the header overlaps.

`faces.people {sort?: "photos" | "name", limit?, cursor?}` returns a page of cards as data, with the total card count and
`nextCursor`. Start without a cursor and pass `nextCursor` as `cursor` with the same sort until it is `null`. An optional
positive `limit` caps the number of cards. The serialized cards and their separators also have a 6 MiB budget per page.
If a name would make its card exceed the page budget, the card has `name: null` and a `nameCursor`. To recover its
full name, pass `nameCursor` as `cursor` with the same sort. Append each returned `namePart` in order, passing its
`nextCursor` back until it is `null`. Use the card page's own `nextCursor` to continue listing cards. If the list
changes between calls, start again without a cursor.

Right-click a person's card, or use **Rename Person…** on their page, to rename every face of that person in the library
at once (`faces.renamePerson`). The name is matched the way the cards are grouped (trimmed, ignoring capitalization) and
every matching face is stored with the exact new spelling, so a change of capitalization alone updates them all. The
dialog says how many faces that is. If the new name is already someone else, it refuses until **Combine with the existing
person** is ticked; that makes one person, and Undo separates them again. Cancelling changes nothing. A person filter,
the open person page and the way back to it follow the new name. Nothing is written back to the files.

The thumbnail-size slider in the bottom bar sizes the faces here too, with limits of their own. Every face is shown by the
same kind of box: the detector's own box once the scan has looked at it (kept beside its embedding), so a loosely drawn box
from another tool does not make one face look farther away than the next; before the scan has looked at a face it is shown
by its own box.

### A person's page

In **People**, a click on a person opens their page: **only cropped faces**, never whole photos. First the faces named
with their name (a click opens that photo), then **More**: the unnamed faces that look like them, most alike first, up to 1,000. Click one
to confirm it (that names the face, as one undo step, and it moves up into their faces), or × to hide it for this session.
Switching libraries clears these temporary dismissals, so another library's suggestions are not hidden.
The `↑` control at the top left of a suggested face confirms that face and every currently shown, non-hidden suggestion
with an equal or higher similarity score. Its tooltip names the person and shows the number of faces before you act.
Hover a suggestion or focus it with the keyboard and press `A` for the same action. The batch is one undo step;
suggestions below that score, previously confirmed faces and hidden suggestions stay as they were. Nothing is named
without this explicit action.

Renaming or merging a person updates names retained on ignored faces while keeping them ignored. Restoring them uses the updated name.

For blurry crops or false detections, use **Ignore selected faces** in the
Unnamed faces naming bar, or a person's selection toolbar. A person's face tiles (including More)
also offer **Ignore face (blurry / not a face)** on right-click. Ignoring is persistent, catalog-only,
and one undo step per batch. Ignored crops disappear from People, recognition work,
and the confirmed examples used for matching. Their boxes remain in the catalog to suppress an
overlapping detection on future scans. Nothing is deleted from the original photo.

Open **Ignored faces…** from People, or from a person's page when all their faces are ignored.
Select faces, then **Restore selected faces** to include them again. Restoration preserves the original box, name and description; a
restored crop returns to the appropriate People view. This review works without
a recognition model installed. Controls and review counts follow the selected interface language. When there are more than 1,000 ignored faces, use **Previous page** and **Next page** to review all of them; selection is cleared when changing pages. The tiles use the same indexed detector crops as People. Open directly with `view.ignoredFaces`.

### Ignore/restore command contract

- `faces.ignore {faces: [{photo, index, rect, reviewToken}], ignored?: boolean}` defaults to `ignored: true`;
  `false` restores. Supply 1–100,000 entries. Pass the reviewed rows directly from `faces.unnamed`,
  `faces.person` (`confirmed` or `more`) or `faces.ignored`. **Keep each row’s opaque `reviewToken`
  and catalog `rect` together.** The detector-aligned `view` crop cannot replace `rect`.
  The token identifies the photo source, photo ID, index, box, name and description. It stays
  valid across an Ignore/Restore transition, unrelated edits and display-crop updates.
- Validation is atomic, including duplicate and already-desired targets: a missing photo/face,
  changed record or invalid field rejects the whole batch, with no history step. Duplicates count
  once; already-ignored/restored targets succeed with no change. The response is `{changed, ignored}`;
  a wholly no-op retry does not change the revision or Undo/Redo stacks.
  If Unnamed faces cannot find every selected key in its reviewed cache, it refuses the entire
  action, keeps the selection and asks you to clear/reselect; it never silently ignores a subset.
- `faces.person` returns `ignoredTotal`, the count of ignored faces with the requested name across
  the library. `total` and `confirmed` cover active faces. `moreOnly` omits both counts and the
  confirmed list.
- `faces.ignored {offset?: 0, limit?: 1000}` accepts `limit` 1–5,000 and returns
  `{total, offset, limit, hasNext, revision, faces: [{photo, index, rect, reviewToken, view, name, description}]}`.
  Names/descriptions are retained values or `null`. Order is photo id, then region index.
  The derived index follows changed photos; warm pages do not scan the whole library again.
- Offsets refer to the **current revision**, not an immutable snapshot. A region index is not a
  stable cursor across removal/reordering. After restoring a page, refetch the **same offset**
  (do not advance past entries shifted into it); clamp to `floor((total - 1) / limit) * limit`,
  or zero for an empty list. Restore large libraries in page-sized batches until no entries remain.
- After rereading sidecars, reload face lists before submitting or retrying ignore/restore
  selections: region indices may have changed. A different name or description at the same
  index and box returns `staleSelection` on `reviewToken`. Review the new row before retrying.
- Validation failures have distinct codes: `invalidInput`, `missingPhoto` (including a photo
  outside the library), `missingFace`, and `staleSelection`. Engine callers match
  `ErrorKind::FaceRequest`; control replies preserve the existing string `error` and add
  `errorDetails: {code, field, target?}`. `target` is the zero-based entry in `faces` and `field`
  is its field (or a top-level parameter when `target` is absent). MCP tools preserve these
  details in `structuredContent`, including per-step failures in `command_batch`. This applies
  when the default MCP backend routes calls to the open window or runs them headlessly.

These commands require a build supporting catalog format 47 (discover them through
`engine.commands` / MCP `command_list`); they are not available in older builds.

Select all in ignored-face review selects the current page only. On a person's page it selects the displayed confirmed faces (up to 5,000), not hidden results.

Double-clicking a confirmed face opens its photo and preserves the prior selection and range anchor when returning to the person page.

Face naming, ignore/restore, and face-box edits remain catalog-only through
Undo and Redo, even when automatic XMP writing is enabled. They do not mark photos as developed
or add develop-history entries. Manual Detect Faces uses the same catalog-only commit/history policy. The ignored-face review refreshes for metadata/membership changes (including direct-session commands and deletion/restoration) and indexed-crop changes; unrelated ratings do not refetch the page. Unrelated changes preserve the page and selection; changed review entries clear selections so stale region indices cannot be reused. Reading XMP retains local ignored regions, even when the foreign region list omits them; matching boxes keep their original ignored data. Mixed commands and merged Undo/Redo write XMP only for photos with ordinary metadata or develop changes; photos with face-only changes keep their sidecars untouched. If both kinds of changes affect the same photo, its ordinary change still triggers the normal metadata write.

Ignored faces require **catalog format 47**. Opening an existing library (format 46 or earlier)
upgrades its catalog automatically, preserving the appearance of photos that rely on the library's
stated develop defaults, Whole Photo masks, sidecar records, virtual copy relationships, per-mask Color Mixer
adjustments and color grading, folders created in LightCraft, History Compression export boundaries, per-mask Tone Curves,
file identities from header-only imports, Recently Deleted timestamps,
Lens Blur bokeh shapes, mask effects, ISO country codes, sensor promotion history for
Smart Previews, infrared settings, JPEG-only filters, Fujifilm recipes,
DNG origins, album order, film notes and smart album rules, film toning, profiles recorded when reading sidecars, marked Import
steps, smart albums with missing-metadata filters, measured lens shading, measurement borders, source
facts, chosen lens profiles, lens lookup stamps, per-photo denoiser settings, burst ranks, Lens Blur
settings, existing face assignments and boxes, and ignore decisions from earlier feature builds.
If the upgrade cannot be saved, new ignores must wait for a durable format-47 snapshot.
Format 38 already supports mask Curves: a library with those Curves can still open and record
Curve edits in its journal while the upgrade is deferred.
The replaced snapshot and log are kept beside the catalog
as described in [catalog persistence](catalog-persistence.md). Older builds then
refuse the newer format instead of trying to decode it as an older catalog.

The catalog keeps its own region kind for ignored faces. Conversion to shared metadata for
interchange/export omits ignored regions rather than turning them back into ordinary faces;
ordinary region types and unknown type strings retain their geometry and metadata.

**Show photos** puts their photos in the grid; **‹ People** or Escape goes back. "More" only holds faces the scan has
already embedded, so it fills in as the scan goes; it shows faces scoring above four fifths of the model's suggestion bar,
since you look at each one before anything is named. A face is left out when it does not look clearly more like this person
than like anyone else already named, by the margin name suggestions ask for: two people who look alike do not fill each
other's page, and a poor face that looks a little like everybody is offered to nobody. Up to 2,000 of the faces most like
the person are checked, a little at a time, so checked suggestions can appear while scoring continues. New embeddings
from the scan are picked up after the active pass finishes.
When another person's faces are added, suggestions already shown stay visible until they are checked again.

**Settings ▸ Faces ▸ Matching ▸ Ignore a person's odd faces (from behind, misnamed)**, off by default, leaves out the faces
far from a person's average face, both when looking for faces like theirs and when checking against everyone else
(`faces.matching {skipOdd}`). Changing it through Settings or app automation refreshes the open person page. It brings
fewer backs of heads, and fewer photos of someone that look very different (as a child, with a beard).

How well it works: on 755 named faces of marble busts from one museum folder (each face hidden in turn and matched against
shots taken more than five seconds apart), SFace named the right person first 95.5% of the time and AuraFace 94.7%; at
the starting thresholds LightCraft suggests (SFace 0.55, AuraFace 0.40) about 97% of the suggestions were right. Busts are
a hard case in some ways (no skin or hair to go by) and an easy one in others (the same sculpture looks the same in every
shot), so check a model on your own photos before trusting it:

`faces.evaluate` tests a model on *your* photos: it hides each named face in turn, asks who it looks like from the others
(ignoring shots taken within a few seconds of it, which would make it too easy) and reports, for each threshold, how many
suggestions it would make and how many were right.

## Face pictures in the People view

Each face on a person card, in Unnamed faces and on a person's page is a square around the face, about 1.7 times the
face box, cut out of the photo with the photo's own look (`Session::face_job`). Where the pixels come from:

- **An unedited raw** (it still looks the way it was imported, the case in which its grid thumbnail is the camera's
  embedded JPEG too) is cut from its **largest embedded preview** (`crates/engine/src/face_tiles.rs`). The preview is
  read the planned way ([raw-preview-reads](raw-preview-reads.md)): the file's header and the JPEG, never the sensor
  data, and the raw is not developed. The preview is used when it holds the square at **at least ¾ of the pixels the
  tile asks for** (up to the 2,560 px the develop path would use); the square is then enlarged by at most 4⁄3, which
  is not visible at tile size (the camera's JPEG is sharpened, so its pixels carry more detail than a binned raw's),
  and is the bound the raw path already accepts when it bins an X-Trans sensor for a preview. A smaller preview, one of
  another shape than the photo (letterboxed, another aspect ratio), one that does not decode, or a file that is offline
  leaves the face to the develop path below.
- **Everything else** (an edited raw, whose edits the camera's JPEG can't take the way the raw does; JPEG, HEIC and
  other files; a raw whose preview is too small) is a develop render of the photo with its crop replaced by the square,
  from the smallest source level that keeps the face sharp, as before.

Measured on two Sony raws on an external 5400 rpm disk (file cache dropped before each face, a centred face box of 4 %
and 10 % of the frame, 176 and 352 px tiles): an α1 ARW (74 MB, 8640 × 5760 Adobe RGB preview) read 70.6 MiB in
0.77–0.92 s per face before and reads 7.8 MiB in 0.20–0.26 s; an A7S III ARW (25 MB, full-size 4240 × 2832 preview)
read 24.3 MiB in 0.38–0.56 s and reads 1.1 MiB in 0.04–0.09 s. The tiles differ from the develop path's by 2–6 levels
of 255 on average (the camera's rendering against LightCraft's camera look, which is fitted to it).

Rendered faces are kept like other thumbnails: in memory, and in the library's thumbnail cache on disk (`thumbs/`,
within the Settings ▸ Performance cache budget, least recently used files go first). The key is the photo's content
hash, its develop settings with the face's square as the crop, the tile size, the renderer version and the camera
profiles, so an edit, another square or a new renderer makes a new picture, and the next launch shows the faces
without reading the originals. Tile sizes are rounded up to a multiple of 16 px, so moving the thumbnail slider
reuses the pictures of its step instead of rendering every face again.

## Commands

All of this is reachable from the control channel, the CLI and MCP: `faces.models.list`, `faces.models.inspect {path}`,
`faces.models.install {path, acknowledged: true, activate?}`, `faces.models.download {id, acknowledged: true}` (then `faces.models.downloads`, which also installs what has arrived, and `faces.models.downloadCancel {id}`), `faces.models.remove {id}`, `faces.models.select {id}`,
`faces.enable {enabled?}`, `faces.detect {ids?, apply?}`, `faces.index {budgetMs?, ids?}`, `faces.pump` (what the app calls every frame), `faces.suggest {ids?, threshold?, margin?}`, `faces.person {name, more?, budgetMs?, moreOnly?}` (a person's faces and the unnamed faces that look like them. Pass a matching budget of 1–20 ms for scoring and checking candidates against other named people. While scoring continues, rival checks can run one small batch past the shared deadline. The `matching` counts track both stages. Poll until `complete` is true, including after the scan adds embeddings during an active pass. Set `moreOnly` when the caller already holds the confirmed list and counts), `faces.unnamed {limit?, scope?, wait?}` (every unnamed face, look-alikes together, with suggested names; `scope: "view"` keeps to the photos the view shows, as the People view does; `wait: false` answers at once with the last finished order and says in `ordering` whether a newer one is on its way), `faces.setName {id?, index, name}`, `faces.nameFaces {faces: [{photo, index}], name}` (name many at once, one undo step), `faces.renamePerson {from, to, merge?}` (rename every in-library face of one person, or merge two when `merge` is true, one undo step) and `faces.evaluate`. `acknowledged` must be `true`: the caller has shown the user the terms and the user agreed. Installing makes the model the one in use and switches recognition on unless `activate` is `false`.

## Find Blemishes

Photo ▸ Find Blemishes (`spot.findBlemishes`) uses the installed detector's boxes and landmarks to look for small,
round, darker-or-redder spots on each face's skin and adds a heal spot on each, the way Find Dust Spots does for
sensor dust. Eyes, brows, nostrils and the mouth are cut out around the landmarks; faces narrower than 160 px in
the 1600 px analysis image get nothing, as do faces with more than 12 candidates (stubble, freckles and pores are
texture, not blemishes); at most six per face. It needs no model beyond the detector and never changes anything
without a spot you can see and delete (`crates/pipeline/src/blemish.rs`).
