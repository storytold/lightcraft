# Hardware parity

> **Last reviewed:** 2026-10-10 · **Target:** Adobe Lightroom Classic 15.5 / Lightroom 9.6 · **Changes:** [revision history](#revision-history)

What Lightroom does with the machine's hardware, per platform, and what LightCraft does. Sources:
[gpu-pipeline.md](gpu-pipeline.md), [display-profiles.md](display-profiles.md), [denoise.md](denoise.md),
[ai-masks.md](ai-masks.md), `crates/gpu`, `crates/engine/src/devices.rs`, `crates/ui-egui/src/panels/second.rs`.

| Feature | Target | LightCraft: macOS | Windows | Linux / BSD | Web | Status |
|---|---|---|---|---|---|---|
| GPU for display and editing | Metal / DX12, "Use GPU for display / image processing / export" | wgpu Metal: geometry, resize, blur, WB, NR, guided filter, dehaze, masks, finish; CPU fallback per render | DX12 only (Vulkan opt-in, #136) | Vulkan (CPU ↔ GPU equivalence verified on an AMD Radeon 8060S, RADV, and an Intel Iris Xe, ANV) | CPU only (no WebGPU yet) | 🟡 defringe, spot removal, heuristic masks, long brushes stay on CPU; 16-bit and linear float exports render on the GPU and fall back to the CPU |
| GPU export | ✅ | ✅ (6000 × 4000 in ~0.3 s vs ~1.2 s CPU) | ✅ | ✅ | — | ✅ (black-export fix on an Intel iGPU, #78) |
| AI on GPU / neural engine | Metal / DirectML / Core ML, model per feature | AI denoise on the Neural Engine (Core ML, Apple silicon), GPU or CPU (setting; 7.8 ms vs 238 ms a tile on an A18 Pro); SAM 3 on Metal via candle; faces on GPU when faster (CPU-only setting) | CPU / GPU denoise; SAM 3 image encoder, necks, DETR encoder and mask decoder on the GPU (wgpu, DX12), the rest of the heads on CPU (untested on DX12 so far); faces GPU / CPU | CPU / GPU denoise; SAM 3 image encoder, necks, DETR encoder and mask decoder on the GPU (wgpu, Vulkan), the rest of the heads on CPU (a photo's analysis ~0.6 s on an RTX 5070 vs ~33 s on a Ryzen 9 3900X, a description ~0.5–0.7 s vs ~4.5 s); faces GPU / CPU | — | 🟡 no DirectML; Core ML only for denoise (Apple silicon); SAM 3's click decoder, text encoder and DETR decoder on CPU outside macOS; faces have no Core ML / Neural Engine path |
| HDR (EDR) display | ✅ (macOS EDR, Windows HDR) | ⬜ | ⬜ | ⬜ | ⬜ | ⬜ (LR-VIEW-HDR-DISPLAY) |
| Monitor profile | automatic per display, follows the window | ✅ the screen's profile, followed across screens | ✅ the profile Windows Color System assigns to the window's monitor, followed across monitors and profile changes; sRGB while Windows colour-manages the desktop (HDR, Auto Color Management) | 🟡 colord's profile (one display, or all sharing one); no follow across monitors | — | 🟡 Linux per-monitor follow missing |
| Second window / second monitor | ✅ (Classic) | ✅ (⌘F11) | ✅ | ✅ | — | ✅ (Classic secondary-window keys missing) |
| Pen pressure / tilt (brush masks) | ✅ pressure for size / flow | ⬜ winit reports no tablet pressure on macOS | 🟡 pen force from winit touch events (untested on a tablet) | ⬜ winit has no X11 / Wayland tablet input | 🟡 pointer-event force where winit passes it | 🟡 brush size and flow follow pen pressure wherever egui gets a touch force (Brush ▸ Pen Pressure); no tilt; macOS / Linux tablets wait on winit |
| Trackpad gestures | pinch zoom, pan | ✅ pinch, two-finger pan | 🟡 (winit) | 🟡 | 🟡 | ✅ on macOS |
| Card readers / cameras as import sources | ✅ (devices panel, eject after import) | ✅ mounted volumes with DCIM, and PTP cameras and phones through ImageCaptureCore (`crates/cameras`) | ✅ mounted volumes, and PTP/MTP cameras and phones through Windows Portable Devices (`crates/cameras`) | ✅ mounted volumes | — | 🟡 no eject-after-import check; PTP/MTP cameras on Windows and macOS (Linux: PTP over USB not yet) |
| Tethered capture | ✅ Classic (Canon, Nikon, Sony, Leica) | ⬜ | ⬜ | ⬜ | — | ⬜ |
| Printers | ✅ Print module, printer colour management | ⬜ (PDF contact sheets only) | ⬜ | ⬜ | — | ⬜ |
| Control surfaces (MIDI / Loupedeck via plug-ins) | via SDK plug-ins | control channel and MCP can drive every command | same | same | — | 🟡 different mechanism; no MIDI mapping |
| Multi-core CPU | ✅ | ✅ worker pools, parallel JPEG decode, parallel import copy | ✅ | ✅ | single thread | ✅ |
| Memory pressure | managed | ✅ memory budget, `crates/sysmem` returns allocator pages on macOS | ✅ budget from the RAM, held to the job object's memory limit | ✅ budget | — | ✅ |

## Score

**~40% ready** (estimated): the GPU editing path is real and fast (measured: 24 MP exposure drag
3.9 ms on GPU vs 22–42 ms CPU; NR drag 18 ms vs 301–471 ms), but HDR display, pen pressure,
tethering, printing, per-monitor profiles on Linux and Neural Engine inference for SAM 3 and faces are missing. GPU
correctness is proven on Apple GPUs and on Linux on one AMD GPU (Radeon 8060S, Vulkan / RADV) and one
Intel iGPU (Iris Xe, Vulkan / ANV): the equivalence suite passes with the same max 1–2 LSB as on Metal,
[gpu-pipeline.md](gpu-pipeline.md#correctness-cpu-oracle-and-equivalence-tests).
NVIDIA and Windows DX12 still rely on user reports.

## Remaining (Opus 5.5 agent hours)

| Work | Hours | Needs |
|---|---:|---|
| HDR display (EDR on macOS, Windows HDR, Linux where possible) | 10–20 | an HDR display to verify (human) |
| OS monitor profile: follow the window across displays on Linux | 2–4 | multi-monitor setup |
| Pen pressure for brush masks: done where winit reports a touch force; macOS and Linux tablets need winit tablet events (or a pure-Rust tablet layer) | 3–8 | a tablet |
| Remaining stages on GPU (defringe, spot removal, masks) | 10–20 | |
| Tethered capture (PTP over USB in pure Rust, Canon / Nikon / Sony first) | 25–45 | cameras (human) |
| Printing with colour management | 15–25 | printers (human) |
| Neural-engine inference for the other AI features (SAM 3, faces) and DirectML | 8–16 | depends on the AI model decision; denoise on the Neural Engine is done |
| **Total** | **73–138 h** (the core set for beta, HDR display + monitor profile + pen pressure: 15–32 h) | |

## Revision history

| Date | Change | Summary |
|---|---|---|
| 2026-12-11 | minor | CPU ↔ GPU equivalence suite run on an Intel Iris Xe (RPL-U, Vulkan, ANV, Mesa 26.0.8, Linux): 35 tests / 419 cases pass, max 1 LSB, no test skipped; first Intel GPU verified |
| 2026-12-10 | minor | Correction to the 2026-10-30 entry: the Core ML rescale is exact in real arithmetic (powers of two); the 16-bit rounding is not exact and is counted (`fp16_report`: a few weights round to zero) |
| 2026-11-05 | minor | Score: AI denoise on the Neural Engine is no longer listed as missing; SAM 3 and faces remain |
| 2026-11-02 | minor | Memory pressure: Windows sizes the memory budget from the RAM, held to the job object's memory limit (#3652) |
| 2026-10-30 | minor | AI Denoise runs on the Apple Neural Engine through Core ML (`crates/coreml`, the model rewritten in pure Rust with an exact fp16 rescale); AI row updated, remaining hours revised |
| 2026-10-20 | minor | Monitor profile: Windows reads the window's monitor profile from Windows Color System (`crates/wincolor`), sRGB while Windows colour-manages the desktop; verified on Windows 11 by setting and clearing a Display P3 profile while the app ran. Remaining monitor-profile work 4–8 h → 2–4 h |
| 2026-10-17 | minor | AI on GPU: SAM 3's text detector mask decoder also runs on the GPU through wgpu on Windows and Linux (a description ~0.5–0.7 s with the text cache and box bias of the same change) |
| 2026-10-17 | minor | AI on GPU: SAM 3's necks and DETR encoder also run on the GPU through wgpu on Windows and Linux |
| 2026-10-17 | minor | AI on GPU: SAM 3's image encoder runs on the GPU through wgpu on Windows and Linux (CPU fallback; follows the GPU switches); faces run on the GPU when faster |
| 2026-10-13 | minor | Cameras as import sources: PTP cameras and phones on macOS through ImageCaptureCore (issue #1005) |
| 2026-10-12 | minor | Monitor profile: Linux reads the display profile from colord; macOS row reflects #787 |
| 2026-10-12 | minor | CPU ↔ GPU equivalence suite run on an AMD Radeon 8060S (Vulkan, RADV, Linux): 16 tests / 135 cases pass, max 2 LSB, mean ≤ 0.0003; first GPU verified outside Apple |
| 2026-10-12 | minor | Pen pressure: strokes record per-point pressure from egui touch force, scaling dab size and flow; per-platform status |
| 2026-10-15 | minor | Cameras as import sources: PTP/MTP cameras and phones on Windows (issue #1005) |
| 2026-10-10 | major | Created |
