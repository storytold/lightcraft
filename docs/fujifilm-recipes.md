# Fujifilm in-camera recipes

LightCraft reads Fujifilm MakerNote settings from camera JPEGs, the EXIF in a RAF's
embedded JPEG, and Fujifilm TIFF/DNG files that retain the MakerNote. Info shows a
Film recipe card with Copy recipe. `photo.fujiRecipe {id?}` exposes the same lines
to the CLI, control channel and MCP. All Metadata includes a Fujifilm group.

The card includes the available film simulation, dynamic range, white balance and
shift, grain, highlight/shadow, Color Chrome effects, sharpness, colour, noise
reduction and clarity. Missing tags are omitted; unknown numeric values are labelled
as unknown. Tag names and values follow the public
[ExifTool Fujifilm tag table](https://exiftool.org/TagNames/FujiFilm.html).

FilmMode `0x200` is displayed as Velvia/Vivid. Monochrome, Acros and their filters,
and Sepia, are read from Saturation `0x1003` even when FilmMode `0x1401` is absent.
Synthetic regressions cover those cases and fragmented/interrupted file reads.
Manual dynamic range uses DevelopmentDynamicRange `0x1403` for DR100/DR200/DR400.
D-Range Priority `0x1443` takes precedence over the legacy DR tag: the card shows
Auto with its recorded strength, or the fixed Weak/Strong setting, instead of a
misleading DR100 row. Auto strength prefers `0x1444`, Fixed prefers `0x1445`;
either falls back to the other tag when its own is absent, as in the X-H1 files.
Missing and unknown values are
left explicit. These are metadata labels, not exposure or rendering corrections.
Contributor cbram reports 30 X-S10 RAF comparisons and 378 in-camera conversions in
[the PR discussion](https://github.com/storytold/lightcraft/pull/1209#issuecomment-6542675856);
those files have not been independently tested on this branch.

Local verification on 2026-11-01 checked Lorenzo Fontanella's 44 X-H1 ColorChecker
RAF/JPEG originals plus a landscape Auto pair against ExifTool. All 23 pairs
return identical recipes, including film simulation/filter, 5600 K white balance,
manual DR100/200/400 and D-Range Priority Weak/Strong/Auto. The originals were used
locally under their supplied development/test permission; none are redistributed.

Import and Reload from Disk store the recipe, including known absence. Reload also
refreshes corrected recipe labels when the file bytes are unchanged. Older
eligible photos, including DNGs with no recorded camera name, are read on a
worker when Info needs them. Opening Info does not change the library. The cache
key identifies the library and file. Relink and Convert to DNG refresh or
invalidate the recipe, and undo restores it. A DNG LightCraft wrote keeps no
MakerNote, so Convert to DNG, and a later Reload or Relink of that DNG (recognised by
its Software tag while the file is the one stored, or by the conversion the catalog
records), keep the recipe stored from the raw instead of replacing it with an absence.
Find Missing and Redo, which do not read the file, likewise keep the recipe of a photo
the catalog records as a conversion's output. Redo of Relink or Find Missing
discards cached answers so Info can check a replacement at the same path,
even when the previous camera was a different make. A synchronous Find
Missing search retains a recipe only when its own search verified the
file's content hash and the photo still stores that hash; it does not read
the file a second time. A submitted/background search plan invalidates it so whole-file hash
reads do not block the UI; Info can then read it again on a worker.

LightCraft upgrades opened libraries to catalog format 28. Older builds refuse the
new format. If the upgrade is deferred, LightCraft requires a format 28 snapshot
before saving recipe metadata. Imports and compatible edits still save to the older
log without the recipe cache. Until a snapshot succeeds, reopening the library
may require the original files to display recipes. See [catalog persistence](catalog-persistence.md#going-back-to-an-older-version)
for the files kept during the upgrade.

[#3330](https://github.com/storytold/lightcraft/pull/3330) proposed searching by
Fujifilm simulation. The existing `film:` search and film smart-album rules use the
film stock, camera and lens recorded by the photographer. The recipe is available in Info,
through Copy recipe and through `photo.fujiRecipe`. It does not apply film-simulation
rendering, reproduce the camera JPEG or recover a custom recipe name.
