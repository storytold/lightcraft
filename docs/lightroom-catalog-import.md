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
shows the destination library, where each of the catalog's photos went, missing originals and warnings.

**Where the photos went** (issues #2589, #1584). The report accounts for every image of the catalog, once:
`inCatalog` is the catalog's image count (its `Adobe_images` rows: masters and virtual copies, as Lightroom's All
Photographs counts them), and these add up to it:

| Report key | Catalog photos that… |
|---|---|
| `added` | became new library records (offline originals and virtual copies included), or whose record this import's file import made, or browsed Local photos that joined the library |
| `alreadyInLibrary` | matched a library photo (by path, or by the import index on reimport); the record is updated in place |
| `inRecentlyDeleted` | matched a library photo in Recently Deleted; it stays there |
| `notSupported` | aren't a file type LightCraft reads (a document or a program; a video the catalog lists as one becomes a video record, in `added`), with their virtual copies; `notSupportedTypes` counts them by extension |
| `pathRefused` | have an original the import doesn't look at (below), with their virtual copies; no record is made |
| `incomplete` | have incomplete catalog records (`skipped`) |

Catalog photos at one path (a catalog can list a file twice) share one record: the first is counted for it and the
others as `alreadyInLibrary`, and each goes on from what the earlier ones gave the record, so one without develop
settings doesn't undo another's. Should the counts not add up, a warning says by how much. `imported` (records added, as before) stays in the report
and normally equals `added`. The toast says, for example, "45091 photos in the catalog: 16521 added, 812 already in
the library" (only the outcomes some photo had); then, apart, how many originals couldn't be read, since each of
those is also one of the outcomes (a new one is added as a placeholder). The result window has one line per outcome.
**Show in Library** opens All Photos, clears filters and selects an imported record (not one left in Recently
Deleted; the button is left out when every record is there). Errors stay
readable in the same result window. If another dialog is open, the result waits until that dialog closes. The result
is also available through `library.importLightroom {"status":true}` during that session.

Original files are referenced in place. Ratings, picks/rejects, color labels, XMP metadata,
hierarchical keywords, regular collections/collection sets, virtual copies and mapped develop
settings are imported. Missing originals remain catalogued for relinking, count as added records and are reported
separately from failures reading files that are present. Known-missing originals are not probed
again. Previously browsed Local records join All Photos even when their originals are offline;
their promotion is counted once and undone together with the catalog import.
An image whose file, folder or root folder record is gone from the catalog, or whose original path
is empty (Lightroom leaves these behind and ignores them), is skipped together with its virtual
copies instead of failing the whole import. The result lists them as data (`skipped`: each
image id with its reason, `missingFile`, `missingFolder`, `missingRoot`, `incompletePath` or
`masterSkipped`), also in `library.inspectLightroom`, and the desktop result window says how many in the UI language.
Virtual copies count as added records too; reimport reports zero additions when all
records already exist. Existing LightCraft
edits are preserved by default; `updateExisting=true` explicitly replaces them. Settings read from an
original's own XMP (embedded or a sidecar) while the import adds it, or while it was browsed, are not
existing edits: a record the import itself adds, or a Local photo unchanged since browsing, takes the
catalog's settings (#3434, #3707). When the catalog has develop settings for the photo, they start
from the camera's defaults, not from what the file's XMP, a default import preset or a virtual
copy's master gave the record, since Lightroom leaves settings at zero out of its develop text;
without any, the record keeps what it has, and the result's warnings say what its XMP sidecar
names that LightCraft doesn't apply (a camera profile, Upright geometry, unmapped adjustments).
The catalog also keeps an XMP packet for each photo, which can be older than its develop settings. When
the catalog has develop settings LightCraft can read, they decide every setting they can carry, for every
photo whose settings the import applies (a photo already in the library included, with `updateExisting`
or when it has no edit of its own): a setting they leave out is at the camera's default, not what the
packet or the photo had. The packet still gives the photo its metadata (title, caption, creator,
location…) and what LightCraft can't read from the develop settings (heal and clone spots, and the parts of
LightCraft's own settings they don't cover). The develop settings also decide the photo's masks: masks only
the packet has are dropped. The rest stays as it was before the develop settings were applied: the photo's
rotation in LightCraft and its process version, which a packet carrying LightCraft's whole settings
(`lc:settings`) sets first, as it always has. Without develop settings, or with ones that can't be read, the packet's settings apply
as before.
Any change after browsing, a rating or keyword included, makes a Local photo's settings count as
existing. Persistent import
identity prevents reimport from duplicating virtual copies and collections. One undo step reverses
catalog changes; any saved recovery archives remain available. When the catalog's data can't be
applied (for example collections it can't match safely, from a catalog with no identity at a
path an earlier catalog had), the import stops with that error and adds no photos: the records it
had already made for the catalog's originals are removed, and photos browsed in Local are Local
again. The undo and redo history are as they were before the import.

Records marked `VIDEO` in the source catalog appear in the **Videos** type filter, including
offline originals. Reimport also repairs the classification of videos imported as images by
older builds, preserving their IDs, edits and album/stack membership. This does not add video
playback, frame previews or video discovery through folder synchronization.

Before changing records, the importer attempts to save source image records, decoded XMP,
verbatim develop settings, history, snapshots and collection content to compressed
`Interop/lightroom-import-N.lca` recovery archives in the LightCraft library. Archiving is
best-effort: a size limit or write failure produces a warning and does not prevent photo import.
Unchanged source data reuses its existing archive. History-step and snapshot settings that Lightroom
Classic 13 and later store compressed are decoded into it; one that can't be decoded, or past 32 MiB of
them in one table, is archived without its settings, with a warning. Other opaque SQL BLOBs are skipped. Each archive is
capped at 32 MiB (uncompressed and on disk); one past that with its history-step and snapshot settings is
saved without them, with a warning, and skipped only when still too big. At most eight archives and 128 MiB total are
retained. Oldest managed archives are retired; legacy `.json` archives remain untouched.
`Interop/lightroom-index.json` records imported identities. Source catalogs and originals are
never overwritten.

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
required photo tables still report errors. Unrelated unsupported schemas are ignored. A needed
WITHOUT ROWID or virtual table produces an explicit error, handled as a warning when optional.

Develop settings reuse the existing XMP/preset mapper. Supported sliders, curves and supported
mask structures remain editable, but this is approximate rendering: camera profiles, Adobe AI
models, some masking/retouch fields and process-version algorithms are not reproduced. Unmapped
fields are reported. Lightroom's `ProcessVersion` is not mapped: newly imported photos are on
LightCraft's latest rendering process, and photos already in the library keep theirs
([process-versions.md](process-versions.md)). When a recovery archive is saved, it retains source settings/history/snapshots
and original smart-collection rules. Smart collections become regular albums with current
membership, and so do saved prints, books, slideshows and web galleries (with the photos they hold). A LightCraft
album nests only inside a folder (a Lightroom collection set). A collection or creation Lightroom keeps elsewhere,
such as a print saved inside a plain collection, or one whose parent is system-only or gone from the catalog, joins the
nearest collection set above it, or the top level, and the result names it under warnings (issues #2165, #2532).
Quick Collection and unsaved creations are system-only and not imported; publish collections live in tables the
importer doesn't read. A collection the catalog lists twice imports once; a different collection with the id of an
earlier one is left out with a warning naming both, and the photos listed under that id go to the first. Archived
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
it is reported, included in any saved archive, and never clamped into a real slider value. Deferred Adobe Auto Tone
is not evaluated by the importer; LightCraft's Auto control remains available after migration.

New photo records are moved into staged operations; only masters needed for virtual copies
retain a second owned record while the import commits.
Applying catalog operations collects affected source-cache IDs before consuming the operations,
avoiding another full operation copy. Full-strength develop patches reuse their JSON without
serializing an unused copy of the current settings.

Native desktop inspection/import runs on a cancellable background worker with progress. Only
prepared catalog operations commit on the owner thread; archive index writing stays on a worker.
Late results from a closed or switched library are rejected, including reopening the same path.
Ordinary edits during preparation remain intact. CLI commands complete synchronously using the
same preparation/commit pipeline; browser builds reject native catalog import.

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
an absolute path is not looked at: the import leaves the photo and its virtual copies out of the library, with a
warning naming it, and counts them as `pathRefused`. They get no record because a record would have the app look at
that path later (previews, Find Missing Photos), which is what the refusal prevents; so they are not listed as missing
either. To import originals on a share, open the catalog
from that share. A path that is not a path on this computer (a Windows drive path read on macOS or
Linux) is not looked at either and stays catalogued as missing.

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
without one the cell shows a cloud ("Online only · no preview kept"). Preparing the neighbours of the photo
open in the loupe (`prefetch_neighbours`) is not covered: it can still download an online-only neighbour.
A photo's original is downloaded when it is opened, or when a preview build is asked for; the cells
that showed the cloud are asked again when a build of previews ends, and a photo's own cell when it opens.

## Catalog backups

Lightroom Classic backs a catalog up as `<catalog folder>/Backups/YYYY-MM-DD HHMM/<name>.zip`: one `.lrcat` (plus,
since Classic 12, a small `<name>.lrcat-data/` folder the import does not need). Someone who has removed Lightroom
and its catalog may have nothing else, so `library.importLightroom` / `library.inspectLightroom` and File ▸ Import
Lightroom Catalog… take the zip directly (issue #2592, `crates/engine/src/lightroom_backup.rs`):

- The `.lrcat` entry is inflated by streaming (stored or deflated, ZIP64 included) into a private folder,
  `Interop/lc-lrbackup-<pid>-<time>/` in the open library (the system's temporary folder when the library is not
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
