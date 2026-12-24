# Olympus compressed ORF: shared decoder adoption

The compressed ORF decoder introduced by [LightCraft #3775](https://github.com/storytold/lightcraft/pull/3775) was withdrawn in [#3916](https://github.com/storytold/lightcraft/pull/3916). The earlier clean-room and derivation claims remain withdrawn. This change does not restore that app-local decoder.

LightCraft uses the shared `craft-raw` implementation from [Craft Libs #2356](https://github.com/storytold/craft-libs/pull/2356). That change records the methodology, the reported [LightCraft #1162](https://github.com/storytold/lightcraft/pull/1162) source, and 23 exact sensor references. The workspace already pins the shared decoder. LightCraft uses a decoder-specific stamp to recheck older catalog records and keep incompatible pixels out of the cache.

The shared library owns the decoder, format tests, sensor hashes and reference checker. LightCraft retains app-specific import, render, embedded-preview fallback and offline-proxy tests. The existing generic raw corpus sweep can exercise all 23 reference files when they are available. This is measured sample coverage, not a claim of every camera mode, colour calibration or Lightroom rendering parity. The separate coverage process governs headline and per-model verification counts.

## Existing libraries

Keep the originals connected. Opening a library rechecks its ORFs in the background. In Local, revisit the folder to recheck its ORFs in place. A folder visit leaves unrelated folders alone. Missing originals keep their previous state until they can be checked. Edits and history survive, though colours and brightness can change when the same edits apply to the sensor image.

Use **Reload from Disk** (`photo.reload`) to check one file, including an old record with a wrong format label. **Recheck Preview-Only Raws** (`library.recheckPreviewOnly` with `all: true`) also checks Local ORFs. In automation, a supported ORF has `kind: "raw"` and `previewOnly: null` in `catalog.query`.

A legacy app-version stamp is stale even when the app version is unchanged. The new stamp identifies the ORF decoder. Update `lightcraft_raw::ORF_DECODER_VERSION` when support or pixel interpretation changes. The same identity invalidates older renders. Other preview-only formats retain app-version checks.

Before switching a preview-only ORF to sensor data, Recheck builds a sensor Smart Preview if the photo had a usable preview-derived proxy. If the build fails, the previous preview stays usable offline. The app shows a warning. The `library.browse` and `library.recheckPreviewOnly` commands report the photo under `deferred`. Reconnect the original and the Smart Preview folder and retry. A recheck creates no proxy for a photo that had none.

ORF render and smart-preview identities change with this decoder. Smart previews also distinguish sensor pixels from preview-derived pixels, so a late worker or Undo cannot overwrite another interpretation's offline image. Content-only legacy sensor-ORF proxies are retained on disk but cannot be loaded: even `raw: true` facts cannot establish which older decoder wrote their pixels. Reconnect the original and use **Build Smart Previews** to rebuild the current identity. The old files also continue to protect Local records from automatic forgetting. Legacy preview-derived ORF proxies with matching facts remain usable, including after Undo; matching-facts proxies for other raw formats and ordinary JPEG proxies without facts keep their compatibility.

When the sensor decoder reports an error, LightCraft can use an intact embedded preview. Those pixels retain rendered-image semantics for editing and export. A file without a usable sensor image or preview reports an error.

One damaged-strip case can bypass this fallback. If a recognized compressed strip contains corrupt codes and has at least two bytes per sensor sample, the shared decoder can interpret the bytes as uncompressed Word16 samples. The result can display incorrect sensor pixels even when the file contains a valid JPEG preview. Valid uncompressed files can share that prefix and the same compression tag. The [shared decoder’s layout policy](https://github.com/storytold/craft-libs/blob/ef61dfcc77558e2c2caea9664c19b35c31a54456/crates/raw/docs/orf.md) accepts those files, and its result exposes no separate warning about a failed compressed interpretation. Rejecting that prefix in LightCraft would also reject genuine Word16 images. A reliable distinction needs additional evidence in the shared decoder.
