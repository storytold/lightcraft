# Lightroom Classic catalog import

File → Import Lightroom Catalog… opens `.lrcat` directly. Lightroom, Python, DNG conversion
and a C SQLite runtime are not required. The source database is read-only, including committed
`-wal` pages; a catalog that changes during the read is rejected. LightCraft owns subsequent edits.

File → Open Library… given a Lightroom catalog folder (or an `.lrdata` / `.lrcat-data` folder, or the `.lrcat`)
doesn't make a LightCraft library there: it offers this import instead, with the catalog found
(`crates/engine/src/lightroom_folder.rs`, issue #891), and then asks where the catalog goes as described next
(unless the question is turned off, below).
`lightcraft-cli --library` refuses those places too.

**Where the catalog goes.** Before the import starts, the desktop app asks where the catalog goes (issue #2672),
unless Settings says to always merge (*Turning the question off*, below):

- **Merge into the open library "<name>" (N photos)**: the catalog's photos, collections and edits join the ones
  already in the library open now (the library's name is its folder's name).
- **Create a new library**: named after the catalog file (`Travel.lrcat` → "Travel", or "Travel 2" when a
  "Travel" folder is already there) and placed next to the open library (in its parent folder); both can be
  changed (Choose… picks the folder). LightCraft creates and opens it as File → New Library… does (the folder
  must be new or empty; it is refused while another import runs), then imports the catalog into it. The library
  left behind stays in File → Open Recent Library.
- **Cancel** does nothing.

The window opens on *Merge* when the open library has no photos (there is nothing to merge with) and on *Create a
new library* when it has some.

**Turning the question off.** Settings → General → Library → *When importing a Lightroom catalog*: *Ask where to
import it* (the default) or *Always merge into the open library* (how imports always worked before). The window's
*Don't ask again (always merge into the open library)* checkbox, offered with *Merge*, picks the second; the window
says where to turn the question back on. The choice is an app setting (`ui.json`, `settings.lightroomImport`:
`"ask"` or `"alwaysMerge"`); a settings file without it asks.

A session with no library on disk (in memory, e.g. after Continue Without Saving) has nothing to put a new library
next to: the catalog merges into it without asking, as before.

**Scripts and agents.** The app command `file.importLightroom {path?, into?, name?, location?}` (control channel,
`lightcraft-cli mcp --connect`) chooses without the window: `into: "open"` merges, `into: "new"` creates the library
`name` (default: the catalog's name) in the folder `location` (default: the open library's parent folder; a full
path), opens it and imports. Without `into` it shows the window (and returns `{asking: true, path, into}`, `into`
being the choice the window opens with) or merges when the setting says so. A catalog path that doesn't exist is
refused before a new library is made. The engine command `library.importLightroom` always imports into the library
open now.

A Lightroom Classic catalog backup is imported the same way, as the `.zip` Lightroom writes
(`Backups/YYYY-MM-DD HHMM/<name>.zip`; see *Catalog backups* below).

Equivalent commands:

```text
lightcraft-cli run --library "LightCraft Library" library.inspectLightroom path="Lightroom Catalog.lrcat"
lightcraft-cli run --library "LightCraft Library" library.importLightroom path="Lightroom Catalog.lrcat"
```

The import itself (`library.importLightroom`, `lightcraft-cli run`) adds records to the currently open LightCraft
library; only the desktop window above can make a new library for it first. The desktop result stays open until dismissed and
shows the destination library, the number of records added, missing originals and warnings.
**Show in Library** opens All Photos, clears filters and selects an imported record (not one left in Recently
Deleted; the button is left out when every record is there). Errors stay
readable in the same result window. If another dialog is open, the result waits until that dialog closes. The result
is also available through `library.importLightroom {"status":true}` during that session.

Original files are referenced in place. Ratings, picks/rejects, color labels, XMP metadata,
hierarchical keywords, regular collections/collection sets, virtual copies and mapped develop
settings are imported. An image's caption is taken from Lightroom's own IPTC table
(`AgLibraryIPTC`) when it has one there, since the XMP packet Lightroom caches for the image can
lack it (issue #4043). A colour label keeps its colour when the catalog was made in a German, French, Spanish
or Italian Lightroom, whose default label set names the colours in that language (`Rot`, `Rouge`, `Roja`,
`Rossa`); XMP sidecars with these names are read the same way.
Missing originals remain catalogued for relinking, count as added records and are reported
separately from failures reading files that are present. Known-missing originals are not probed
again. Previously browsed Local records join All Photos even when their originals are offline;
their promotion is counted once and undone together with the catalog import.
One bad record costs that record, not the import (issue #1588). An image whose file, folder or root folder
record is gone from the catalog, or whose original path is empty, is skipped together with its virtual copies, and
so is a virtual copy whose master is not in the catalog: these records are incomplete (Lightroom leaves them behind
and ignores them). So are the contradictory records of a damaged catalog: images that repeat another image's
id, and a virtual copy whose master is itself a virtual copy. Of the images with one id, the first original that can
be imported keeps it (its file, folder and root folder records are there and its file is of a type LightCraft reads),
else the first virtual copy of such an original, else the first image. The others are left out before anything else
looks at them, wherever they are in the catalog, so they can't take its records or virtual copies with them; they are
left out even when the image that keeps the id is itself skipped. An image whose own id is not a whole number (a fraction such as 1.5, text, or NULL
where the table does not number its rows itself) or does not fit in 64 bits is left out the same way: it is not
image 1 or image 0, so it takes none of their records.
The result lists them as data (`skipped`: each image id with its reason,
`missingFile`, `missingFolder`, `missingRoot`, `incompletePath`, `masterSkipped`, `missingMaster`,
`masterIsCopy`, `duplicateId` or `invalidId`; the image id is `null` for `invalidId`), also in
`library.inspectLightroom`, and the desktop result window says how many in the UI language (one line for
incomplete records, one for contradictory ones, one for damaged ids).
A `rootFile`, `folder` or `rootFolder` that is not a whole number (NULL, text or a fraction) names no record, so its
image is skipped with the same reasons; it does not resolve to the record whose id is 0 (or 1 for 1.5) and merge
into that record's photo.
A keyword or collection
hierarchy that loops, or is nested more than 64 levels deep, is cut with a warning instead of failing the import:
a loop is cut once, at its oldest keyword or collection (the lowest id), which is imported at the top level, so all
photos' keywords in it are paths in one tree; a keyword nested too deep keeps the 64 levels nearest to it. A capture time that isn't a
date, including an impossible one such as 2026-02-30, is left out with a warning naming the image, which imports
without it. Such a time an earlier release stored on a library photo is cleared on reimport (with a warning when the
catalog has no time for the photo), a new virtual copy doesn't inherit it, and undoing the import puts it back.

A catalog that can't be read at all still fails the import, before any photo is imported, with an error that
names the file and says what is wrong, not "invalid parameters": "the Lightroom catalog … can't be read: …" (it
is missing, not allowed, too large, too short to be a database, or changed while it was read, or a table
it needs is past an import limit), "the Lightroom catalog … is damaged: …" (the
database or its write-ahead log is broken, or a table every catalog has — `AgLibraryRootFolder`,
`AgLibraryFolder`, `AgLibraryFile`, `Adobe_images` — can't be read), or "… is not a Lightroom Classic catalog
(or is damaged): it has no … table". A library import index (`Interop/lightroom-index.json`) that can't be read
is an error naming that file. These are `ErrorKind::Other`; a cancelled import stays `Cancelled`.
Virtual copies count as added records too; reimport reports zero additions when all
records already exist. Existing LightCraft
edits are preserved by default; `updateExisting=true` explicitly replaces them. Persistent import
identity prevents reimport from duplicating virtual copies and collections. One undo step reverses
catalog changes; any saved recovery archives remain available. When the catalog's data can't be
applied (for example collections it can't match safely, from a catalog with no identity at a
path an earlier catalog had), the import stops with that error. Only the checks made before any photo is added
leave the library as it was, undo and redo history included. When a later batch fails (or its
save does), the batches already added stay as one undo step, with the import index listing them
and without collections, and the command returns the error; importing again continues, as after a cancel. The batch that
failed is taken back.

Records marked `VIDEO` in the source catalog appear in the **Videos** type filter, including
offline originals. Reimport also repairs the classification of videos imported as images by
older builds, preserving their IDs, edits and album/stack membership. This does not add video
playback, frame previews or video discovery through folder synchronization.

Before changing records, the importer attempts to save source image records, decoded XMP,
verbatim develop settings, history, snapshots and collection content to compressed
`Interop/lightroom-import-N.lca` recovery archives in the LightCraft library. The records of skipped images are
kept there too (`skipped_photos`, with the reasons in `skipped`), as an imported image's are; one skipped for a
repeated id has only its own row, since the other records under that id go to the image that keeps it, and so has one
skipped for a damaged id, with that id as the catalog has it. An archive too big
for the size limit leaves these records out first (below). Archiving is
best-effort: a size limit, or a failure writing the archive itself, produces a warning (naming the
`Interop` folder) and does not prevent photo import; an `Interop` folder that can't hold the import
index refuses the import first (below). On a volume without hard links (exFAT, FAT, some network
shares) an archive is published by claiming its name with an exclusive create and renaming over
it, so it still never replaces an existing archive or one another writer claims the same way; a
process that deletes or replaces the claimed placeholder before the rename is not guarded against.
Unchanged source data reuses its existing archive. History-step and snapshot settings that Lightroom
Classic 13 and later store compressed are decoded into it; settings that can't be decoded, or past 32 MiB of
them in one table, are left out of it, with a warning. Other opaque SQL BLOBs are skipped. Each archive is
capped at 32 MiB (uncompressed and on disk). One past that is saved without the records of skipped images. If it is
still too big, `skipped` lists only the first 1,000 of those images, each with its id and reason, or none if there
is no room for those either, and `skipped_unlisted` says how many more there were. With no room even for that number,
both are left out (the import result still lists them all). Only then do the
history-step and snapshot settings go too, again first with every skipped image listed, and only an archive too
big even then is not saved. A warning says which of these happened. At most eight archives and 128 MiB total are
retained. Oldest managed archives are retired; legacy `.json` archives remain untouched. When an
archive is saved but cleanup afterwards fails (a temporary file or an old archive that can't be
removed), the report still names the archive and a separate warning names what was left behind.
`Interop/lightroom-index.json` records imported identities. The index is required, so the
importer checks its folder before adding photos. When
`Interop` is a link or a file rather than a folder, or a folder in which a file can't be created
(read-only, no permission), the import is refused before anything changes, with an error naming
the folder. Nothing lands outside the library. The check can't catch everything: when the index
write itself fails after the photos are imported (the disk fills up, or the index would exceed 16 MiB),
the import reports the write failure, the photos stay, and a retry may import their virtual copies again,
because the index doesn't list them. Source catalogs and originals are never overwritten.

Native import reads referenced database pages on demand (at most 64 KiB per page), rather than
loading the whole `.lrcat`. Database files are capped at 16 GiB and 16,777,216 pages; the WAL
remains capped at 1 GiB. Tables still have a 256 MiB encoded-payload budget and one million rows,
individual records are capped at 64 MiB, and XMP packets at 16 MiB. These limits can still reject
large catalogs with dense tables; file size alone no longer determines the memory allocation.
The open file and source path are checked again after all tables are read. Close Lightroom before
importing: metadata checks detect ordinary concurrent changes, but are not SQLite snapshot isolation.

The in-tree, read-only Rust SQLite B-tree reader follows SQLite's public file-format
specification; it introduces no dependency or C runtime.
Optional history, keyword and collection tables that exceed limits are skipped with warnings;
required photo tables still report errors (naming the catalog and the table). A develop settings, metadata, keyword, history, snapshot or
collection member record whose `image` is not a whole number (missing, NULL, text, a fraction or outside the 64-bit integer range)
belongs to no photo: it is left out, with one warning per table; a collection member stays in the
recovery archive but joins no album. A record whose `image` is a whole number naming no photo in
the catalog is still dropped without a warning. Unrelated unsupported schemas are ignored. A needed
WITHOUT ROWID or virtual table produces an explicit error, handled as a warning when optional.

Develop settings reuse the existing XMP/preset mapper. A photo Lightroom marks untouched
(`hasDevelopAdjustmentsEx` = -1) imports with the develop settings a file import of it gives (its import look, else
its built-in defaults, which for a raw include sharpening and colour noise reduction, also when its original is
missing), without what its XMP sidecar adds. Its catalog settings are archived and otherwise left out, since an older
version's untouched defaults would otherwise read as edits, and so are the develop settings in its catalog XMP (the
packet's metadata still applies). The one exception is the crop: Lightroom doesn't count a crop as a develop
adjustment, so such a photo still takes its catalog crop (and only that), which marks it edited when the crop changes
its frame. An untouched virtual copy gets its master's import look rather than the master's edits, and not the
settings the master's XMP sidecar gave it. Re-imported with `updateExisting`, a photo already in the library that
Lightroom marks untouched goes back to that look too, in its own rendering process, and keeps its own Rotate Left /
Right and Flip. The reset replaces all of the photo's develop settings, masks and spots included, so it discards edits made in
LightCraft since the earlier import. This reset doesn't re-read the photo's XMP sidecar: develop settings a sidecar
gave the photo when it was first imported are replaced too (the sidecar's metadata is kept). A photo the same import
has just added from its file keeps the settings its XMP sidecar gave it. The report omits unmapped fields of
untouched photos, except a crop it had to leave out (below).

For an edited photo whose develop settings the import applies, readable catalog develop text supplies every mapped
setting. Omitted settings, including masks and crop, revert to the camera defaults even if the file's sidecar,
the catalog's cached XMP, the virtual copy's master, or the existing record supplied a value. An explicit invalid
or deferred crop keeps the crop present before the text was applied. `HasCrop=false` clears it.
Crop edges are on the stored image, so a crop is also left as it was, and reported, when the catalog gives no
readable orientation for the photo. Without a readable size, a crop that isn't straightened is still placed (its
aspect doesn't matter), and a straightened one is left as it was and reported. The catalog's XMP
still supplies metadata and settings outside the text mapping, such as heal and clone spots,
unless the packet is marked `AlreadyApplied`, which develops nothing. The import also keeps the photo's LightCraft
rotation and rendering process at the values they had after XMP was applied. With absent
or unreadable develop text, the record keeps its settings as supplied by the preceding import steps and catalog XMP.

Supported sliders, curves and mask structures remain editable. The rendering is approximate, with gaps in camera
profiles, Adobe AI models, some masking and retouch fields, and process-version algorithms. The report lists
unmapped fields of edited photos. Lightroom's saved Upright correction isn't read from catalogs yet: how a catalog
stores it, and whether the catalog's orientation agrees with the decoded file, haven't been checked on a real catalog.
The mode is solved again and the report names `Upright`, whether it is in the develop settings or the XMP. XMP
sidecars keep it: [xmp-interop.md](xmp-interop.md), *Saved Upright geometry*.

Lightroom's `ProcessVersion` selects how its sliders are read. LightCraft's own
rendering process comes from the record or from LightCraft settings in XMP
([process-versions.md](process-versions.md)). When a recovery archive is saved, it retains source settings/history/snapshots
and original smart-collection rules. Smart collections become regular albums with current
membership, and so do saved prints, books, slideshows and web galleries (with the photos they hold). A LightCraft
album nests only inside a folder (a Lightroom collection set). A collection or creation Lightroom keeps elsewhere,
such as a print saved inside a plain collection, or one whose parent is system-only or gone from the catalog, joins the
nearest collection set above it, or the top level, and the result names it under warnings (issues #2165, #2532).
Quick Collection and unsaved creations are system-only and not imported; publish collections live in tables the
importer doesn't read. A collection the catalog lists twice imports once; a different collection with the id of an
earlier one is left out with a warning naming both, and the photos listed under that id go to the first. A
collection member whose `collection` is not a whole number (missing, NULL, text or a fraction) joins no album, with
one warning; it does not join the collection whose id is 0 (or 11 for 11.5). Archived
history and snapshots are source data, not native LightCraft history yet.
A Custom white balance on a raw LightCraft develops relative to its as-shot look (ARW, NEF, RW2,
RAF, CR3, CR2, PEF, SRW; Lightroom names them all `RAW`) can't be taken as Kelvin: the catalog keeps no
as-shot white for Custom photos, so the photo stays As Shot and `Temperature, Tint` are reported
(issue #510; a DNG keeps the Kelvin value, and an XMP packet with `crs:AsShotTemperature` is
shifted by the same mired difference, see [xmp-interop.md](xmp-interop.md)). A raw whose camera has
measured colour matrices (`lightcraft_raw::spectral`: ILCE-7M3, D850, EOS 5D Mark III…), or whose white-balance
presets give a Kelvin scale (`lightcraft_raw::kelvin_presets`: ILCA-99M2, ILCA-77M2…), edits in Kelvin
and keeps the Kelvin value too (issue #730) — when its file was found and probed, since the camera is
read from the file, not from the Lightroom catalog; a missing file is treated as a relative-scale raw
until Reload reads it.
Lightroom's `-999999` deferred-adjustment sentinel is omitted from both catalog and XMP mappings;
it is reported for an edited photo, included in any saved archive, and never clamped into a real slider value. Deferred Adobe Auto Tone
is not evaluated by the importer; LightCraft's Auto control remains available after migration.

New photo records move into staged operations. The importer retains the row state that later
virtual copies and repeated rows need. Applying catalog operations collects affected source-cache
IDs before consuming the operations, avoiding another full operation copy. Full-strength develop
patches reuse their JSON without serializing an unused copy of the current settings.

Native desktop inspection and import use a cancellable background worker. Import checks whether the
catalog's collections can become albums before adding any photos. A deterministic error such as
exhausted album numbering stops the import at that point. The worker probes originals, parses XMP
and maps develop settings in batches of 256, with masters before virtual copies. Photos appear as
the library accepts each batch. Progress reports the current step and the number of photos added.

Cancelling in the activity stack keeps the accepted batches. Collections are added when the import
completes. Run the import again to continue and add its collections. The import groups its changes
for undo, and edits made between batches retain their own undo steps. Batches from a closed or
switched library are rejected, even if the same path has been reopened.

The catalog log and the import index are saved separately. The index worker waits for the catalog
log before writing a snapshot of the imported identities. A newer cumulative snapshot can replace
one still waiting, and the final save runs after any write already in progress. A master can be
found by path during reimport. Virtual copies depend on their index entries, so a crash between the
catalog and index writes or a failed index write can leave copies without entries. The import
reports final write failures. CLI commands run the pipeline synchronously. Browser builds reject
native catalog import.

Originals are described from their headers: for DNG, CR3, CR2, ARW, RAF, RW2 and SRW files the
pixel data, nearly all of a raw file's bytes, is never read (`lightcraft_raw::sparse`; on the
raw.pixls.us corpus a CR3 or DNG is described from 2–3 % of its bytes, the result identical to
reading all of it). A raw LightCraft doesn't decode yet, shown from its embedded preview, is read
with that preview: a few megabytes of its tens. NEF, ORF, PEF and ARW6 files (their header probe looks at samples), JPEG and other rendered files and
files under 4 MiB are read whole, as a normal import reads them. On a 38,500-photo catalog with
1.1 TB of originals on a USB SSD (mostly EOS R5 Mark II CR3s, plus DNG, ORF and JPEG files) the
import took about 2 minutes instead of about half an hour. A raw described from its headers gets no content
hash. A later import of a copy of it from elsewhere still finds it by hashing it then (when at most 16
photos without a hash share the copy's size), and that hash is kept. Until a photo has a hash, Find
Missing Photos matches its file by name and size only, and Reload from Disk takes the same file as
unchanged (its size, dimensions and preview state decide: no undo step, previews kept). A
background pass filling in the missing hashes would lift both limits. Sidecars are looked for in a listing of each folder,
read once, rather than by asking the drive for each possible name (slow for files that aren't there
on exFAT and network drives).

Archive version 1 begins with the 12 bytes `LC-LRARCH\0\x01Z`, followed by zlib-compressed JSON.
Recovery readers must cap decompression at 32 MiB. JSON retains source identities, photo paths,
settings, decoded XMP, keywords, history, snapshots, collection definitions and membership.

The importer uses shared Rust code on macOS, Windows and Linux. When a root folder's recorded
path isn't a folder on this computer (a catalog copied from another machine), the importer uses
the path relative to the catalog that Lightroom records for root folders on the catalog's volume
(`relativePathFromCatalog`), when that is a folder, and reports the remapping as a warning. Copying
a project folder with its catalog inside it therefore keeps its originals linked. Other moved
originals stay missing; use LightCraft's missing-photo relinking tools to update their paths.

Original and root folder paths are resolved with the catalog as the document and are looked at
only when they are on this computer or on the network share the catalog itself is on
(`crates/engine/src/doc_path.rs`). An original on another computer (`\\server\share\…`,
`//server/…`, `file://server/…`), a device path, or one whose folder or file name in the catalog is
an absolute path is not looked at: the import lists it as missing with a warning and leaves the
photo and its virtual copies out of the library. To import originals on a share, open the catalog
from that share. A path that is not a path on this computer (a Windows drive path read on macOS or
Linux) is not looked at either and stays catalogued as missing. After the import, Settings ▸ General ▸
Missing photos (on by default) looks for it on this computer's drives: its path below the drive
letter, under each mount (`file.findMissingOnOtherDrives`), relinked only on proof that the file is
that photo. The catalog records neither a file size nor a content fingerprint for an original the
import could not read, so there is nothing to prove it with: the file found is only reported, as not
confirmed, for the user to check with Locate, and is never relinked by itself.

## Online-only originals

Originals in a cloud-synced folder (Dropbox, iCloud Drive, OneDrive, Google Drive) are often
online-only: a placeholder that the sync client downloads when it is read. The import asks only the
file's metadata whether it is one (`crates/engine/src/cloud_files.rs`: `SF_DATALESS` on macOS, the
Cloud Files recall attributes on Windows; nothing, and no system call, on other systems), and does not
read it: the photo is added from the catalog's record, like a missing original, but is not reported
missing (the report counts these as `cloudOnly`). The bulk "Preparing photos in the background" preview build skips them too,
and so do grid and filmstrip thumbnails: a thumbnail job for an online-only original (told on the
worker, and only when no thumbnail is kept) only takes a thumbnail already in the cache
(`RenderJob::cache_only`; a larger kept size, as Build Previews writes, is shrunk to the size asked for), and
without one the cell shows a cloud ("Online only · no preview kept"). The renewal of older Smart Previews when a
library opens after an update leaves these originals alone as well. Preparing the neighbours of the photo
open in the loupe (`prefetch_neighbours`) is not covered: it can still download an online-only neighbour.
A photo's original is downloaded when it is opened, or when a preview build is asked for; the cells
that showed the cloud are asked again when a build of previews ends, and a photo's own cell when it opens.

## Catalog backups

Lightroom Classic backs a catalog up as `<catalog folder>/Backups/YYYY-MM-DD HHMM/<name>.zip`: one `.lrcat` (plus,
since Classic 12, a small `<name>.lrcat-data/` folder the import does not need). Someone who has removed Lightroom
and its catalog may have nothing else, so `library.importLightroom` / `library.inspectLightroom` and File ▸ Import
Lightroom Catalog… take the zip directly (issue #2592, `crates/engine/src/lightroom_backup.rs`):

- The `.lrcat` entry is inflated by streaming (stored or deflated, ZIP64 included) into a private folder,
  `Interop/lc-lrbackup-<pid>-<time>-<n>/` in the open library (the system's temporary folder when the library is not
  on disk), checked against the zip's size and CRC-32, read like any catalog, and removed after the read, on an
  error and on cancel alike. A folder left by a crash is removed by the next backup import once it is a day old.
  The zip is only read. A zip with no `.lrcat`, more than one, a damaged or cut-short entry, or a catalog over
  16 GiB is refused with a message. A known space shortage is refused before extraction; later write errors are reported.
- The import's `source` is the zip. Paths the catalog records relative to itself (`relativePathFromCatalog`) are
  taken from where the catalog was: two folders above a dated backup folder, else next to the zip.
- Open Library given `Backups/` without its catalog, or a dated folder in it, makes no library there and offers the
  import: of the dated folder's zip, of the only backup in `Backups/`, or, when `Backups/` holds several, of the zip
  the person picks (the file dialog asks).
- Collections are matched across imports by the catalog's own id (`Adobe_storeProviderID` in
  `Adobe_variablesTable`), which every backup of the catalog keeps, so importing a backup of a catalog already
  imported adds no collection twice. Collections imported by earlier releases, keyed on the catalog's path, are
  still found by that key. Each key records the id it was written for, so two catalogs with different ids that sat
  at the same path keep their own albums. A catalog without `Adobe_storeProviderID` (every Lightroom Classic
  catalog checked, from Lightroom 7 to Classic 13, has one; only a damaged or foreign file lacks it) is known by its
  path alone. If that path is already associated with a known catalog ID, the importer refuses the ambiguous
  match rather than silently combining different catalogs. Unowned legacy path keys can still match. Photos are matched as
  before, by Lightroom's image id and path: a backup whose photos were at another place (an older backup from
  before a move) adds them as other records.

Checked on 2026-10-22 on a real catalog (2,740 photos, 96 collections) and its four backups from Lightroom 7
(2018) to Classic 13 (2023), 88 MB zips holding 138 MB catalogs: each zip imports the same photos and collections
as its unpacked catalog in about 2.4 s on an Apple M4, leaves no file behind and is not changed.

## Historical local validation

Validated in a local Linux environment after upstream reconciliation: 47 catalog-focused tests, nine pipeline spot tests, the exact sparse-catalog regression, and all eight `cargo xtask ci` stages passed. The full gate recorded 3,166 passing test executions, zero failures, and 28 ignored tests. An original synthetic sparse catalog with a required image-table page beyond 1 GiB also passed headless application import and selection; its expected missing-original placeholder retained its five-star rating. This snapshot check does not establish native-window coverage or dense-catalog performance.
