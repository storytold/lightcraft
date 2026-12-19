# HDR Develop Preview

The Develop preview shows highlights above SDR white when the window and its display support HDR.
Enable HDR for the photo, then enable **Show HDR photos in HDR on HDR displays** in Settings.
Restart the app after a change to the display setting. The setting defaults to off on Linux because
the native Wayland window cannot accept files dragged from the file manager. Use Import to open files there.

## Source Build

Run `cargo build --locked -p lightcraft` in the LightCraft checkout. Cargo builds the HDR renderer
from `vendor/egui-wgpu`. The other egui crates use LightCraft’s existing Storytold revision.

## Tester Packages

Download the archive for your operating system from the [community HDR tester release](https://github.com/AhmedKhan-GH/lightcraft/releases/tag/hdr-preview-test-804a8772).
These packages use commit `804a8772`. Build from source to test the latest review fixes.
Extract the whole archive, then start the launcher below. It opens the numbered chart in a temporary library.

| Operating System | Launcher |
|---|---|
| macOS on Apple silicon | Open `Run HDR Test.command`. |
| Windows x64 | Open `Run HDR Test.cmd`. |
| Linux x86-64 | Run `./Run-HDR-Test.sh` from the extracted directory. |

The Linux launcher sets `LIGHTCRAFT_HDR_DISPLAY=1` on every launch. In Develop, enable HDR for the photo each time the temporary library opens.

## Display Output

LightCraft renders the photo and controls in linear sRGB in a floating-point texture.
It selects a presentation format for the current monitor. White in the controls stays at the display’s SDR reference level.
On macOS and Windows, the renderer checks the current display about once a second while the window draws.
On Wayland, it reads the compositor’s preferred color description for the window before each draw.
When the current headroom reaches 1× or becomes unknown, LightCraft shows the photo’s SDR rendition.

| Desktop | Output | Display data |
|---|---|---|
| macOS | Metal EDR, extended linear sRGB | Current screen headroom from wgpu |
| Windows | Floating-point scRGB | Current display headroom and SDR white level from DXGI |
| Linux Wayland | Extended linear sRGB or BT.2100 PQ | Reference and peak luminance from the compositor |
| Linux X11 and XWayland | SDR | HDR output unavailable |

Windows uses scRGB when the current monitor reports HDR headroom. With HDR display enabled in LightCraft,
a window can start on SDR and switch to HDR when it moves. Linux needs a compositor that reports output
luminance. On Wayland with Windows-scRGB, each linear unit represents 80 nits. LightCraft scales the scene to the compositor’s reported reference white.
A Wayland compositor can also use a packed 10-bit PQ surface with the same floating-point scene. Where the Vulkan driver supports HDR metadata, the renderer sends the peak to each
new swapchain. On extended linear sRGB that peak is relative: the surface's 1.0 is the output's white and stands
for 80 nits, so the metadata gives 80 nits times the headroom. A driver that presents the surface as Windows-scRGB
(Mesa from 27.0, where the compositor offers it) gets absolute nits instead. For PQ, the final pass converts the complete frame to BT.2020 and encodes the
luminance with ST 2084.

## Photo Rendition

The engine renders the HDR photo as floating-point RGB on the GPU when available. A slider drag stays in HDR
where the GPU renders it; on the CPU the drag shows SDR until it ends. A worker packs
the result into a half-float texture for upload. The presenter compresses highlights near the display’s peak. It keeps the SDR rendition for soft
proofs, diagnostic overlays, and CPU screenshots. The system manages the color profile of an HDR
window. Use Fit in Develop to see the whole photo in HDR. At high zoom, both Before and After show sharp SDR tiles.
Select Fit again to see After in HDR. Before stays in SDR at Fit. A crop that turns or moves the photo uses SDR during the adjustment.
Compare and the secondary window also use SDR. The secondary window uses your selected ICC profile even when the main window uses HDR.

## Display Test

The test chart contains eight original neutral patches. LightCraft’s encoder wrote the chart
as 10-bit PQ AVIF with BT.2020 primaries. The input levels are 0.5, 0.75, 1, 1.25, 1.5, 2, 3
and 4 times reference white, from left to right. Patch 3 is the reference in the file.

The tester package includes the chart. Open it with the launcher.
For a source build, download the [numbered highlight chart](https://raw.githubusercontent.com/AhmedKhan-GH/lightcraft/804a8772e2893213fdf5bb88c197f2e1a85ce009/docs/images/HDR-Patches.avif).
In the checkout, run `cargo run --locked -p lightcraft -- "PATH"`. Replace `PATH` with the full path to the downloaded file.

1. In Develop, select Fit and After, then enable HDR in the Edit panel. Leave Visualize HDR off.
2. Compare the patches above reference white with the editor’s white. Record the last distinct patch.
3. Move the window to an SDR display. Check that the SDR rendition appears with the photo still open.
4. Return to the HDR display. Check that the bright patches return without another edit.
5. Start LightCraft on the SDR display. The tester opens a fresh library on each launch. Enable HDR in Edit again, then move the window to the HDR display and repeat the patch check.

On Windows, change the system SDR content brightness while the chart is open. Compare the controls with white in another SDR app.
Record any brightness change when you switch between windows. To compare DX12 modes, use a source build with saved preferences.
Enable **Prevent G-SYNC/FreeSync flicker** in Settings and restart LightCraft.

For optional diagnostics, add `--control 7980` before the image path in the source-build command. See the [control protocol](control-protocol.md).
The control request `ui.inspect` returns `hdrDisplay.active`, `hdrDisplay.headroom`, and
`hdrDisplay.loupeHdr`. These fields identify the rendition that the app selects.
A screenshot clips highlights to SDR white. Check above-white output on the physical display.
`LIGHTCRAFT_HDR_DISPLAY` overrides the startup setting. Use `1`, `on`, `true`, or `yes` to enable HDR.
Use `0`, `off`, `false`, or `no` to disable it. The app ignores case and surrounding whitespace.
Other values use the saved setting.

Run the following command in the LightCraft checkout to test the vendored renderer and presenter
with the application’s lockfile. The GPU tests also run on an SDR display.

```sh
cargo test --locked -p lightcraft-hdr-display -p egui-wgpu --features egui-wgpu/winit --lib -- --nocapture
```

The test reads pixels from the GPU after the final output transform. It checks SDR white
and a brighter highlight in both scRGB and PQ. The output names the adapter if the test
uses a GPU.
