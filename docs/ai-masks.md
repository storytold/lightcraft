# AI masks (Sky, Subject, Background, Object and Describe)

LightCraft selects objects with **SAM 3** (Segment Anything with Concepts, Meta 2025), run in
pure Rust by `crates/segment` on [candle](https://github.com/huggingface/candle): on the GPU
through Metal on Apple silicon Macs with macOS 15 or later (if the Mac's GPU can't run it, it runs on the CPU, see the worker below); on Linux, Windows and other Macs the image encoder (most of the work) runs on the GPU
through wgpu (Vulkan / DX12, Metal on a Mac), with the two necks and the text detector's DETR encoder and mask
decoder, and the rest on the CPU, falling back to the CPU when there is no usable GPU
([Where it runs](#where-it-runs)).

**The model is optional.** It is not part of LightCraft, and nothing requires it: without it,
Object, Describe and Lens Blur's **Find Subject** offer to download it; Sky, Subject and
Background use the legacy detectors. Every other feature (and every existing mask, see below) works, and no render, export or command ever waits for it.

Lens Blur reuses this same optional SAM 3 model for **Find Subject**; it does not add or download a
separate model. The automatic subject estimate used before Find Subject finishes (or when **Auto**
is selected) uses existing person mattes when available, otherwise a local saliency heuristic, so
that fallback does not require SAM 3.

## Using them

In the Masking panel (M):

- **Subject** and **Background**: with SAM 3, select the photo's subject as Lens Blur's **Find
  Subject** does: the people and animals at the camera's recorded focus point, or at the likeliest
  subject in the photo (`lens_blur::subject_point`), else the object there. The mask starts as an
  Object waiting for that selection and becomes a Describe selection of `person, animal` (shown as
  Subject); the selection is stored with the mask. **Background** is the same selection as one
  inverted component, so its edge is the subject's. Both also work as Add / Subtract / Intersect
  components, and `mask.add` reports `{pending, subject: "camera" | "photo"}`. Adding the mask and
  filling it are two undo steps, as with Find Subject. Without the model they keep the legacy
  estimate (the photo's person mattes when present, else the saliency heuristic): `mask.add` /
  `mask.addComponent` report `legacySubject: true`, and the app says so once per session, as for
  Sky. Saved Subject and Background masks keep their legacy rendering.
- **Sky**: selects the sky using SAM 3 with the fixed prompt `sky`, including when adding,
  subtracting or intersecting a component. It uses the same background worker, stored mask,
  edge controls and detail refinement as Describe. If no sky is found, no mask is created.
  Without the model (including builds without SAM support), Sky automatically uses the legacy
  detector: an embedded DNG sky matte when present, otherwise the sky heuristic. It does not
  open model setup or start a download: `mask.add` / `mask.addComponent` report `legacySky: true`,
  and in a build with SAM support the app says so in a toast once per session. While the model is
  downloading, Sky uses the legacy detector without that toast. A configured remote SAM worker takes precedence over
  that fallback; errors from an installed model or remote worker remain visible.
  Existing saved Sky shapes keep their original DNG semantic matte / heuristic rendering;
  create a new Sky mask to replace one with SAM 3.
- **Object**: click the thing you want; every click refines the selection. ⌥-click (Alt) a part
  to leave it out. Clicks show as green (include) and red (leave out) dots.
- **Describe**: type what to select — `sky`, `trees`, `the red car` — and press Return. Every
  instance the model finds (score above 0.5) joins the mask; if nothing matches, nothing is
  created and you are told so. Around what it found, the mask follows the model's semantic mask
  for the phrase, which is sure inside and runs on where two instances touch (the instances'
  own masks alone left a sky or a net about 70–90 % selected and a thin line between two people
  side by side).
- Several things at once: `car, road` (comma-separated) selects each and merges them.
- **+ / −** under the selected mask (and the Add / Subtract / Intersect menus) combine
  selections: Describe `car`, click the mask, + ▸ Describe… `road`; − ▸ Describe… `people` takes
  the people out of a sky mask; − ▸ Object then clicks remove one object.
- **Edge** (per selection, −100…100): below 0 a crisper border, above 0 a feathered one (up to 2 %
  of the long edge, so previews and exports match).
- **Edges follow the photo** (issue #3272): the model's grid (288² over the whole photo) has
  ~20 px cells on a 24 MP export, so a plain enlargement put the mask's edge up to a cell off the
  subject's and a raised Exposure drew a bright outline around it. Where the grid is coarser than
  the output, the mask's logits are guided-filtered by the photo's log luminance (the fast guided
  filter, a window of 1.5 grid cells, so a preview and an export put the edge in the same place):
  near the edge the selection follows the photo's tones, ≈ 0 a pixel or two outside a subject that
  stands out from its background and ≈ 1 inside. Pixels whose surroundings are all in or all out,
  and edges the photo has no contrast across, keep the plain enlargement. Refine Edges then works
  on the combined mask and finds these edges in place. Cost on an M2 Pro, per AI selection: +22 ms
  and +12 MB at 24 MP, +46 ms and +17 MB at 60 MP, +7.5 ms on a 2.7 MP preview.
- **Detail:** about a second after the last click (or right after a description), the photo
  around the selection is analyzed again, zoomed in, from a sharper source (~5 s on an M4 Pro,
  in the background); the result is kept as a high-resolution patch (at most 4 per selection),
  so small objects get 5–10× finer edges than one pass over the whole photo gives. The patch is
  the one of the model's answers closest to the selection; when none is close, the selection stays.

The first Sky, Object or Describe on a photo analyzes it (the image encoder runs once per photo and
look: ~3 s on an Apple M4 Pro, plus a one-time ~6 s for compiling GPU kernels and loading the
model after launch; ~0.6 s on an RTX 5070 under Linux, of which 0.45 s is the image encoder and
0.12 s the click features, plus ~1–2 s once for loading the model onto the GPU; ~11 s with all of
it on the CPU of a 12-core Ryzen 9 3900X). That starts in the background as soon as you pick
Object; after it, each click takes ~35 ms and each description ~0.6 s (~0.15 s and ~2 s on that
CPU). Everything the model does runs on its own worker thread: the window stays responsive, a
click shows its dot at once and the selection follows when it's computed ("Selecting…" /
"Analyzing the photo…" under the mask tiles). The model is unloaded after 10 minutes without use
(it takes several GB of memory) and loaded again when needed.

The result is stored with the mask: the model's 288 × 288 mask logits over the uncropped photo
(quantized, compressed, ~10–30 KB). Renders and exports sample them at any resolution and never
need the model, so masks survive moving the library to a machine without it, and the web build
renders them. Editing the photo's look later does not recompute a mask (click again to update).

### Pasting settings with masks

When **Masking** is included in copied settings, **Paste Edit Settings**, **Paste Selected
Settings** and **Paste Settings from Previous** recompute every Object and Describe component
on each destination photo, using its pasted look. Local adjustments, component names,
Add/Subtract/Intersect, inversion, Edge and manual components are preserved. The source photo's
segmentation and detail patches are not reused. Object masks reuse their normalized include/exclude
points; check the result if the subject moved far from those points. An Object without include
points must be selected on the source photo before copying.

Each destination photo is analyzed once per paste, and identical selections are computed once:
the same description or the same Object points on the same destination and pasted look reuse the
first result. This covers a mask duplicated and inverted, the same description in several masks,
and pasting the same masks to a photo again (from the same or another source photo) while the
pasted look leaves that photo's model input unchanged. A paste that changes the look, a replaced
file or a different photo computes again. The latest 256 pasted selections are kept until
LightCraft quits.

The app stays responsive and shows **Recomputing AI masks** in Activity. You can move to another
photo and paste again before the first paste finishes: each click captures its destination
photos and copied settings, then runs in order. Waiting operations show **Queued AI mask paste**
and the first destination's filename in their own cancellable Activity rows. Each click's
settings are applied together as one undo step only after all its selections succeed; separate
clicks remain separate undo steps. Cancelling or failing one operation does not discard later ones.

At most 64 operations and 10,000 AI selections can be pending across all pastes. A new paste
requiring AI-mask recomputation is refused as a whole if any destination already has a pending
AI-mask paste; wait for that paste to finish, or cancel it in Activity before trying that photo
again. Pastes excluding Masking still apply immediately. A change to a pending destination
invalidates its older AI-mask paste. The older paste stays pending until it checks the destination
before its next job or commit. A new AI-mask paste may still be refused for overlap until then,
or you can cancel the older paste in Activity.

Cancel, a missing or damaged model, a destination edited while waiting or computing, or an edit
interaction still open on any destination when computation finishes leaves the entire paste
unapplied. Finish or cancel the interaction, then paste again; interactions on unrelated photos
do not block the paste.
A description with no match produces an empty selection. SAM 3 must already be installed
(or a remote worker configured); nothing downloads automatically.

Immediate refusals are shown as errors from every paste entry point. Paste Selected Settings
keeps the chosen groups open on refusal so they can be corrected and retried. A queued paste
shows progress in Activity. “Settings pasted” appears after a synchronous paste applies settings
to at least one destination, including destinations that already had those settings.

Builds without the AI model (the web build, the CLI and MCP, where the model can never be
installed) do not recompute: the same pastes apply every chosen group immediately, and the
Object and Describe components keep the shapes stored with the copied masks, which render without
the model. Those shapes were computed on the source photo, so check them on each destination.

Subject, Sky and Background already evaluate on each photo during rendering; their current
heuristic/model limitations are unchanged. Sync Settings, Auto Sync and presets are not covered
by this paste-specific recomputation yet.

Control/MCP: `develop.paste` and `develop.pastePrevious` return `{pending: true, changed: 0,
targets, queued, task}` in the desktop app when inference is pending. `queued` distinguishes a
waiting operation from one started immediately; `task` is its stable Activity id.
`activity.list` reports progress (`kind: "segment"`); `activity.cancel` discards the operation
and removes its row on the next poll, even if the worker has not replied. Inference already
submitted to the shared worker may finish in the background, but its result is ignored; later
pastes keep their place and may still wait for that worker. Waiting-mode clients complete the
computation before returning `{changed}`.

## Where it runs

| | Image encoder (once per photo) | Click features, clicks, descriptions |
|---|---|---|
| macOS 15 or later on Apple silicon | GPU: Metal (candle) | GPU: Metal (candle) |
| Linux, Windows, other Macs (Intel, or macOS before 15; not yet tried on such a Mac) | GPU: wgpu compute on Vulkan / DX12, Metal on a Mac (`lightcraft-gpu`, module `sam3`) | the two necks and the text detector's DETR encoder and mask decoder on the GPU (wgpu); the click decoder, the text encoder and the DETR decoder on the CPU (candle) |
| no usable GPU, `LIGHTCRAFT_GPU=0` / `LIGHTCRAFT_GPU_BACKEND=off`, or the GPU failed; where the image encoder runs on wgpu also GPU rendering off | CPU (candle) | CPU (candle) |
| **CPU** chosen in Settings (any platform, macOS included) | CPU (candle) | CPU (candle) |

Measured on Linux (AMD Ryzen 9 3900X, 12 cores / 24 threads; NVIDIA RTX 5070), release build,
the photo already rendered:

| Step | CPU only | On the GPU |
|---|---|---|
| Image encoder (once per photo) | 30.2–31.2 s | 0.49–0.57 s (0.43–0.44 s of it on the GPU, see [gpu-pipeline.md](gpu-pipeline.md#sam-3-backbone-m12)) |
| Loading the model (once, and again after 10 min idle) | ~1.5 s | ~1.8 s (device and kernels 0.16–1 s, weight upload ~1.1 s) |
| A photo's whole analysis before its first click | 32.3–33.4 s | 0.56–0.69 s |
| Click features (once per photo, before the first click) | 2.1–2.3 s | 0.12–0.19 s (the tracker neck on the GPU, 38 ms) |
| A click | ~0.14 s | ~0.14 s (CPU) |
| First description on a photo (detector features + text) | 6.3–6.9 s | 0.5–0.8 s (1.3 s the very first time, with the detector loading) (the detector neck, the DETR encoder and the mask decoder on the GPU) |
| A further description | 4.4–4.5 s | ~0.7 s (the DETR encoder and the mask decoder on the GPU, 24 + 33 ms; the rest on the CPU) |
| A prompt used before (on this or an earlier photo; the latest 16 are kept) | ~4.35 s | 0.45–0.46 s (no text encoder) |

(CPU: `cargo run -p lightcraft-segment --release --example sam3_bench -- <model dir>`; GPU:
`LIGHTCRAFT_SAM3_DIR=<model dir> cargo run -p lightcraft-gpu --release --features sam --example
sam3_backbone_bench -- --app`, and the desktop app's log lines, `SAM 3 loaded in …` and `SAM 3
analyzed …`. What each GPU part takes: [gpu-pipeline.md](gpu-pipeline.md#sam-3-backbone-m12).)

**Falling back.** When the GPU can't be used (no adapter, a software one, the driver refuses the
device, not enough memory) the model loads with the image encoder on the CPU. When the GPU fails
on a photo (device lost, an output of the wrong size or with NaN), that photo is analyzed again on
the CPU and the model stays there until it loads again (except while LightCraft is closing: then
the work ends with its error, and nothing starts on the CPU). Neither is an error: the log says why
(`SAM 3 backbone accelerator unavailable (…)`, `SAM 3 backbone failed on … (…)`), and so do
Settings and `segment.model.status`.

**Forcing the CPU.** Choose **Settings ▸ AI Masks ▸ Run on: CPU**
(`segment.settings {"runOn": "cpu"}`; back with `"auto"`, the default). It puts all of SAM 3 on the
CPU on every platform, macOS included (candle's CPU device instead of Metal), for a GPU that can't
run the model, and leaves GPU rendering alone. The choice is kept in
`<config>/models/sam3-settings.json` (`{"runOn": "cpu"}`) and `segment.model.status` reports it as
`runOn`. Automatic also gives way to the switches every GPU compute in LightCraft follows (AI
Denoise, faces): `LIGHTCRAFT_GPU=0` / `LIGHTCRAFT_GPU_BACKEND=off` at start (no GPU at all for the
process) put SAM 3 on the CPU on every platform, macOS included; **Settings ▸ Performance ▸ Use the
GPU for rendering** off (`app.gpu {"enabled": false}`) does so where the image encoder runs on the
wgpu kernels (outside macOS, and on a Mac candle's Metal backend can't use), while on the other Macs
candle keeps Metal. When a switch changes where it runs, a model
already loaded moves at its next request (it loads again).

**Seeing where it runs.** Settings ▸ AI Masks shows what the image encoder runs on
(the GPU's name, "Metal GPU" or "CPU", with the reason when it is not on the GPU) and how long the
last photo took. `segment.model.status` → `backend` says the same for agents and scripts:

```json
"backend": {
  "device": "NVIDIA GeForce RTX 5070 (Vulkan)",
  "runtime": "wgpu",
  "heads": "CPU; the necks, the DETR encoder and the mask decoder on the GPU",
  "fallback": null,
  "encodeMs": 1234,
  "analyzeMs": 3456
}
```

`device` is what runs the image encoder (`null` until the model first loads), `runtime` `wgpu`
(LightCraft's kernels) or `candle`, `heads` what runs the rest, `fallback` why the encoder is not on
the GPU where it could be, `encodeMs` the last image encoder run and `analyzeMs` the last photo's
analysis before its first click (encoder and click features). The log (info level) has each load
(`SAM 3 loaded in …: the backbone on the …, the rest on the CPU; the necks, the DETR encoder and the
mask decoder on the GPU`) and each photo (`SAM 3 analyzed W×H in …: backbone … on the …, click features … on the …`).

## Remote Metal inference

Native builds with `sam` can keep the editor, RAW files, library, and exports local while
a Mac runs SAM 3. Build both ends from the same revision. On the Mac, install the model
as described below, then run:

```sh
cargo build --release --locked -p lightcraft-segment --bin lightcraft-sam3-worker
target/release/lightcraft-sam3-worker "$HOME/Library/Application Support/LightCraft/models/sam3" 127.0.0.1:8793
```

The worker's folder needs the whole model for Object masks. With the text detector alone the
worker makes Describe, Sky and people and animal selections, and refuses a click.

On the editing computer, start an SSH tunnel in one terminal and LightCraft in another:

```sh
ssh -N -T -o ExitOnForwardFailure=yes -L 127.0.0.1:8793:127.0.0.1:8793 user@your-mac
LIGHTCRAFT_SAM3_REMOTE=127.0.0.1:8793 lightcraft
```

Object clicks, Describe prompts, detail refinement and Lens Blur's Find Subject (people and animals,
from the camera's focus point when the file records it) use the remote worker; a worker older than the
app rejects a request it doesn't know with an error, so update both together. **Run on** (Settings
▸ AI Masks, `segment.settings`) only places local inference: the remote worker
always runs on the Mac's Metal device, whatever is chosen here. Only the
rendered model input (long edge at most 1008 pixels) and prompts cross the tunnel. The
worker caches the current photo; detail crops do not replace that cache. Returned masks
stay in the local library, so later adjustments and exports work without the connection.

The worker requires Metal (an Apple silicon Mac with macOS 15 or later; elsewhere it says why and exits) and accepts one editing connection at a time. It loads weights
on demand and releases them when the client disconnects or remains idle for ten minutes.
If the listener reports an accept error, the worker logs it, waits 100 ms, and retries; startup
validation and bind errors still stop the worker.
Both endpoints require loopback addresses: SSH provides authentication and encryption.
The listener has no independent authentication; do not expose it through a public proxy. Any
process of any user on the worker Mac can connect to it, and on the editing computer a local
process listening on the port while the tunnel is down receives the rendered model input, so use
this only on machines whose local users you trust.

No local weights are required in remote mode. An unavailable worker produces an explicit
error, not a silent CPU fallback. Restore the tunnel and retry. Unset
`LIGHTCRAFT_SAM3_REMOTE` to use the local model again. This offloads segmentation only,
not RAW development, denoising, or upscaling. The model licence below still applies.

## Getting the model

### In the app (recommended)

Open **Settings ▸ AI Masks** and choose **Download…**, or press **Install…** in the notice that a Subject,
Background or Sky mask used basic detection. Describe and Lens Blur's Find Subject offer the same download when they
need it. The dialog names the size, the folder and the licence (the SAM License: Meta's terms, not LightCraft's;
downloading the model means accepting them), and nothing is downloaded until you choose **Download**.

The app downloads SAM 3.1 from public repositories, without an account. LightCraft also reads SAM 3, which Meta gives
to each person ([By hand](#by-hand)):

| | SAM 3.1 (the in-app download) | SAM 3 |
|---|---|---|
| From | [`Comfy-Org/sam3.1`](https://huggingface.co/Comfy-Org/sam3.1), Meta's checkpoint stored as F16; the tokenizer files from [`unsloth/sam3.1`](https://huggingface.co/unsloth/sam3.1) | [`facebook/sam3`](https://huggingface.co/facebook/sam3) |
| Account | none | Hugging Face, with Meta's approval |
| Size | 1.7 GB | 3.4 GB |

Both make every kind of mask. The text detector alone (as in `unsloth/sam3.1`), put in the folder by hand, makes
Describe and Sky masks, and Subject for people and animals. Object then offers the download, which replaces it.

The download runs in the background (close the dialog and keep working; the Masking panel shows its progress), can be
cancelled, and resumes where it stopped if interrupted (also after quitting). Each file is written as `<name>.part` (the public download's as
`<name>.public.part`, so it never resumes what a mirror of yours left, or the other way around) and
moved into the model folder only when complete and verified against its pinned size and SHA-256; a file that doesn't
match is deleted, never used. If the download fails, the dialog says why and LightCraft carries on without the model.

**Remove** in Settings ▸ AI Masks deletes the model and names the room it gives back. Masks already made stay.
If a file is empty, or the weights are cut off, damaged or stored in a type LightCraft doesn't read (it reads F32, BF16 and F16), the tab says the model can't be read and offers to download
it again or remove it. If only `vocab.json` or `merges.txt` is missing, empty or damaged, the download fetches those
two files (1.4 MB) and leaves the weights in place.

Agents and scripts use the same commands (control channel, `lightcraft-cli mcp --connect`):
`segment.model.status`, `segment.model.download {"acknowledged": true, "sizeBytes": …}` (refused without the
explicit `acknowledged`: pass it only after the user agreed to the download and the licence; `sizeBytes` is the size
they were shown, from the status, and refuses the download when another model would come),
`segment.model.cancel`, `segment.model.remove {"id": "sam3"}` (deletes the model's files and partial downloads
from the model folder, nothing else (a link is removed, not what it points to); a model that is loaded but idle is
unloaded first, so LightCraft's worker no longer holds its files open, and if it does not unload within a few seconds
nothing is deleted. Another program that has a file open can still keep its space; Settings ▸ AI Masks has it as a button that
names the size).

### Download locations

SAM 3 can be downloaded in the app from mirrors of your own: base URLs where `<base>/model.safetensors`,
`<base>/vocab.json` and `<base>/merges.txt` live. They are tried in order:

1. `LIGHTCRAFT_SAM3_MIRRORS` (environment variable; URLs separated by commas or spaces);
2. the file `models/sam3-mirrors.txt` in LightCraft's settings folder (one URL per line, `#`
   comments) — `~/Library/Application Support/LightCraft/` (macOS), `%APPDATA%\LightCraft\`
   (Windows), `~/.config/lightcraft/` (Linux);
3. the built-in list, `DEFAULT_MIRRORS` in `crates/segment/src/fetch.rs`, which is empty.

With a mirror set, the app downloads SAM 3 from it. Without one, it downloads SAM 3.1 from `PUBLIC_PATHS` in the same
file, each pinned to one revision of its public repository. `LIGHTCRAFT_SAM3_TOKEN`
is never sent there.

Hugging Face's `facebook/sam3` can't be a default: it is **gated** (each person must accept the
licence there, wait for approval and download with their own token). Someone with access can
use it as their mirror:

```sh
LIGHTCRAFT_SAM3_MIRRORS=https://huggingface.co/facebook/sam3/resolve/main \
LIGHTCRAFT_SAM3_TOKEN=hf_... lightcraft
```

(`LIGHTCRAFT_SAM3_TOKEN` is sent as a bearer token only over https, and only to the mirror's own
host — not to the storage host it redirects to.)

The download is plain HTTP/1.1 over TLS in pure Rust (rustls with the RustCrypto provider and
the Mozilla root certificates; no OpenSSL, `ring` or `aws-lc`, nothing compiled from C), with a
15 s connect timeout and a 30 s stall timeout; it follows redirects but doesn't use HTTP proxies.

### By hand

Put `model.safetensors`, `vocab.json` and `merges.txt` from `facebook/sam3` in the model folder:
`models/sam3/` in the settings folder above, or the folder `LIGHTCRAFT_SAM3_DIR` names. It must be
the Hugging Face format (3,439,938,512 bytes for SAM 3; the text detector alone, as in
`unsloth/sam3.1`, is read too): `sam3.safetensors` from community mirrors, renamed, is
Meta's original checkpoint, and LightCraft says so instead of loading it. SAM 3.1 is the exception:
its original checkpoint (`sam3.1_multiplex`) saved as safetensors, also in F16, is read under Meta's names and
has both Describe and Object. Developers
can use the installer scripts, which download from Hugging Face with your token and verify the
weights:

```sh
HF_TOKEN=hf_... tools/install-sam3.sh            # macOS, Linux
tools/install-sam3.sh --check                     # verify an installation
```

```powershell
$env:HF_TOKEN = "hf_..."; .\tools\install-sam3.ps1   # Windows
```

## Licence of the model

LightCraft's code is MIT OR Apache-2.0; `crates/segment` (a port of Apache-2.0 code) is
Apache-2.0. **The SAM 3 weights are neither**: they are Meta's, released under the **SAM
License** (<https://github.com/facebookresearch/sam3/blob/main/LICENSE>), a custom licence that
is not an OSI open-source licence. It grants a non-exclusive, worldwide, non-transferable,
royalty-free licence to use, reproduce, distribute, copy, modify and create derivative works of
the "SAM Materials", subject to its terms, including: anyone redistributing them must provide a
copy of the licence with them, and derivative works are distributed under its terms; uses
subject to ITAR, military or warfare purposes, nuclear industries, espionage, guns or illegal
weapons, and reverse engineering are prohibited, and trade controls (sanctions, export rules)
apply; the materials come "as is", without warranty; Meta may terminate the licence on a breach
(then the materials must be deleted); California law governs. Read the licence itself — this
summary is not legal advice.

Therefore:

- **The weights are never part of this repository, its releases or installers**, and must not be
  committed.
- They reach a user's computer only when that user asks for them, after the dialog names the
  licence (or when they install them by hand).
- Whoever hosts a mirror redistributes the SAM Materials and must follow the licence (ship it
  next to the files).

## Commands (control channel, MCP)

| Command | Params | |
|---|---|---|
| `mask.add` | `{kind: "sky", seg?}` | SAM 3 with the fixed text `sky` when available, stored as a Prompt shape; otherwise legacy Sky detection |
| `mask.add` | `{kind: "object", points?: [[x,y],…], exclude?: [[x,y],…], seg?}` | an Object mask (empty until clicked) |
| `mask.add` | `{kind: "prompt", text, seg?}` | a Describe mask |
| `mask.addComponent` | `{op: add\|subtract\|intersect, kind: "sky"\|"object"\|"prompt", …}` | the same as a component |
| `mask.objectPoint` | `{x, y, exclude?: bool, id?}` | one click on the selected mask's Object selection (≤ 64 clicks) |
| `mask.refineDetail` | `{id?, component?}` | the zoomed-in detail pass → `{started}`. Returns `started: false` while new Object clicks for that component await application. |
| `segment.prepare` | `{}` | load the model and analyze the active photo → `{busy}` |
| `segment.model.status` | `{}` | `{available, installed, remote, dir, loaded, busy, detailBusy, analyzing, objects, unreadable, runOn, backend, sizeBytes, diskBytes, license, licenseUrl, mirrors, download}`. `busy` includes selection results waiting for an open develop interaction to end. |
| `segment.settings` | `{runOn?: "auto" \| "cpu"}` | where SAM 3 runs ([Where it runs](#where-it-runs)) → `{runOn}` |
| `segment.model.download` | `{acknowledged: true, sizeBytes?}` | start the download in the background; `sizeBytes`, a whole number (the size the user was shown), refuses it when another model would come → `{started, installed, downloading}` |
| `segment.model.cancel` | `{}` | stop it (it resumes next time) → `{cancelled}` |
| `segment.model.remove` | `{id: "sam3"}` | delete the model's files and partial downloads from the model folder, nothing else; refused while it downloads or computes a mask (a zoomed-in detail pass counts); a loaded but idle model is unloaded first, and if that cannot be confirmed within a few seconds nothing is deleted → `{removed, bytes}`. Removal is not atomic: a file that cannot be deleted (e.g. another program holds it open) makes the command fail with an error naming it, after the other files are already deleted, and no `{removed, bytes}` is returned; check `segment.model.status` (`installed`, `diskBytes`) for what is left |

`remote` reports the configured endpoint, not its health. `installed` describes local weights only.
`backend` is where the model runs and how long the last photo took ([Where it runs](#where-it-runs)); `null` in a
build without AI masks.
`download` is `{running, done, total, file, error, cancelled, finished}`: `cancelled` is true when the last
download was cancelled (its `error` says so in words; decide on the flag). An AI mask command refused because
the model is not installed (or still downloading) fails with an error that starts with "The SAM 3 model is
not installed"; inside LightCraft it is `ErrorKind::ModelMissing(Sam3)`, which is what the app offers the
download on.

Coordinates are normalized to the uncropped, oriented photo, like every mask shape. `seg` passes
a stored segmentation (as `mask.list` / the develop settings hold it): the mask is made without
the model. Without the model, the AI kinds fail with an error starting "The SAM 3 model is not
installed" that says how to get it.

In the desktop app the commands don't wait for the model: `mask.objectPoint` returns
`{pending: true}` and the selection is applied when it's computed (one undo step per settled
selection); `mask.add {kind: "prompt"}` (and `kind: "sky"` when SAM 3 is available) returns `{pending: true}` and the mask appears when
something is found (or a message says nothing was). `lightcraft-cli` and the headless MCP server
wait and return the result (when built with the `sam` feature; the default CLI has no AI masks).

## Implementation notes

- `crates/segment` ports the Hugging Face `transformers` implementation (Apache-2.0; see
  `NOTICE` — the ported files say so and that they were modified): the 32-layer ViT backbone
  with 2-D RoPE and windowed attention, the feature pyramids, the SAM 2-style prompt encoder and
  two-way mask decoder for clicks, and the CLIP text encoder, DETR encoder/decoder (box
  relative-position bias, presence token), pixel decoder and semantic head for text. The CLIP tokenizer is a
  small BPE in `tokenizer.rs`. `meta_names.rs` maps the names of Meta's SAM 3.1 checkpoint to the Hugging Face ones.
  SAM 3.1 has three feature pyramids and two mask decoders: clicks use `interactive_convs` and
  `interactive_sam_mask_decoder`, and the video tracker's parts are not read. The downloader (original code) is the `lightcraft-fetch` crate, shared by any model that is downloaded; `fetch/` here says what SAM 3 needs.
- candle is pinned at 0.11.1. Releases 0.10.0 to 0.11.0 make `candle-core` depend on `tokenizers`
  with the Oniguruma C library; 0.11.1 builds it with the pure-Rust `fancy-regex` backend, and the
  product is pure Rust. Weights are read with positional reads (no
  memory map: `unsafe` stays in `lightcraft-sysmem`), only the tensors a path needs, and every
  tensor's byte range is checked against the file's length when it is opened (a truncated or
  damaged file is an error, never a crash).
- The image encoder can run outside candle: `lightcraft_segment::BackboneAccel` (pixels in, the
  backbone's `[1024, 72, 72]` features out), built from the checkpoint through `WeightReader` and
  given to `Sam3::load_accelerated`. `lightcraft-gpu` (feature `sam`, on with the engine's `sam`)
  implements it in WGSL. `Sam3` checks every result (size, finite values) and drops the
  accelerator for the candle backbone on the first failure; `Sam3::backbone_device` /
  `accelerated` / `backbone_fallback` report it. The engine's worker picks the placement
  (`Placement` in `worker.rs`).
- The engine (`crates/engine/src/segment/`) owns one worker thread with the model and the last
  encoded photo; the session sends it jobs and receives results over channels, never holding a
  lock the model holds. Each job runs under `catch_unwind`: a panic inside candle becomes an
  error and the model is reloaded on the next request; busy counters are reset by drop guards.
- GPU fallback (issue #1974): a job that fails on the GPU (a panic or a candle error in a Metal
  kernel on an Apple silicon Mac) frees the model and runs once more on the CPU. If that works, the model stays on the CPU until LightCraft restarts and
  the user is told once ("The GPU couldn't run the AI mask model…"); if the CPU fails too, the
  error is reported and the next job tries the GPU again. Missing or damaged model files and
  remote-worker errors are not retried. `LIGHTCRAFT_GPU=0` or `LIGHTCRAFT_GPU_BACKEND=off` keep
  the model on the CPU from the start.
- Before candle sets up Metal, `metal_usable` (`crates/segment/src/lib.rs`) asks the Mac once
  (issue #2251). candle's Metal backend sets up residency sets, which macOS 15 brought: before 15
  that setup panics, and the worker caught the panic and ran the job again on the CPU (LightCraft
  0.9.1's older candle got past setup and then closed the app with an Objective-C exception). Its
  matmul kernels use `simdgroup_matrix`, which Apple documents for Apple 7 GPUs; what an Intel
  Mac's GPU does with them on macOS 15 is not known. So only macOS 15 or later with an Apple 7 GPU
  uses it; other Macs run the model as on Linux, and the remote worker says why and exits.
- Hostile documents: a selection keeps at most 4 detail patches (when read and when rendered),
  each at most 1024² logits; more than 64 clicks are never sent to the model.
- Accuracy: `crates/segment/tests/it/reference.rs` compares every stage against the Python
  reference (`tools/sam3_reference.py`); on Metal the backbone matches to 7e-5 relative error
  and masks to ~5e-5. f16 was tried and rejected (overflow, ~7 % faster).
- Speed on the CPU: candle runs elementwise operations and layout copies on one thread, batched
  matrix products one pair after another and transposed convolutions one output channel at a
  time. `cpu.rs` fuses the bias adds, activations, rotary encoding, window partitioning, head
  split/merge, the detector's box bias and the pixel decoder's GroupNorm into parallel kernels
  (the same operations in the same order: bit-identical), runs attention as one task per batch,
  head and block of query rows (256 KB of scores, so they stay in the core's cache), and the
  necks' 2 × 2 transposed convolutions as one matrix product each. Those two change how gemm
  blocks its sums, so results move by float rounding only, as they do between two CPUs (gemm
  picks its blocking from the cache sizes): against the tensor operations the backbone differs
  by 1e-5 relative and the masks by at most 7e-4, and fewer than 4e-7 of the mask pixels change
  side. On a 12-core Ryzen 9 3900X: encode ~37 → ~11 s, a description ~6 → ~2 s, getting ready
  for clicks ~2.3 → ~0.8 s.
- The engine feature `sam` (on in the desktop app, off for web and CLI) gates the model; without
  it the commands report that the build has no AI masks.

**Developers:** the accuracy test against the Python reference needs `torch` and
`transformers` (`tools/requirements-sam3-reference.txt`):

```sh
python3 -m venv .venv-sam3 && .venv-sam3/bin/pip install -r tools/requirements-sam3-reference.txt
.venv-sam3/bin/python tools/sam3_reference.py photo.jpg ref.safetensors
LIGHTCRAFT_SAM3_DIR=<model dir> LIGHTCRAFT_SAM3_REF=ref.safetensors cargo test -p lightcraft-segment --release -- --nocapture
```
