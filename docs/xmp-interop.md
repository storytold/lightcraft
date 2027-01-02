# XMP sidecars and interchange

LightCraft keeps its catalog as the source of truth, and can also store each photo's metadata and develop settings in
an XMP sidecar next to the original. Sidecars let edits travel with the files (backups, another LightCraft library,
other tools), and let LightCraft pick up edits made elsewhere.

## Sidecar files

| | |
|---|---|
| Name | `<stem>.xmp` by default (`IMG_0001.CR3` → `IMG_0001.xmp`); `<file>.xmp` (`IMG_0001.CR3.xmp`) with `naming: "full"`. Reading accepts either (preferred first) and `.XMP`. With stem naming, files sharing a stem don't share a sidecar: see *Shared names* below. |
| Write | `photo.saveMetadataToFile {ids?}` (Photo ▸ Metadata ▸ Save Metadata to File, ⌘S), or automatically after every change with `library.xmpPreferences {autoWrite: true}` (File ▸ Automatically Write Changes into XMP). Slider drags are written once, when the drag ends; undo/redo rewrite the sidecar. An existing sidecar is **merged into, never replaced** (see *Saving into an existing sidecar*). Written atomically (temp file, fsync, rename). The result lists `written`, `merged` and `backups`. `folder.saveMetadata {path, background?}` does the same for every library photo imported from a folder and the folders inside it (not Local-only browse records, Recently Deleted or virtual copies), with a row in the activity stack; a photo whose file can't be written lands in `failed` and the rest go on. Plain, it does every photo before it returns; with `background: true` it only plans the work and `folder.metadataPump` (a frontend calls it every frame) does it a few milliseconds at a time, so the row shows its count and its ✕ stops it between photos (the sidecars already written stay, `cancelled: true`). |
| Read | On import (`library.import`, the report counts `sidecars`), and `photo.readMetadataFromFile {ids?}` (one undo step). When no sidecar exists, manual rereading takes the packet import takes from the original: the XMP embedded in a raw, DNG, HEIF, PSD, JPEG XL, PNG, TIFF, WebP or JPEG (a JPEG's from its header alone), else, except for a JPEG, one written from a rating the file's Exif states (issue #5700). As at import, only a raw's embedded packet gives develop settings: a rendered file's are already in its pixels and are not applied again. The exception is a library preference, off by default (`library.xmpPreferences {jpegDevelop: true}`; Settings ▸ Import, Apply edits embedded in JPEG files): both then apply the `crs:` settings embedded in a JPEG, for originals saved with their settings but not rendered with them (issue #2993), never ones marked `crs:AlreadyApplied="True"`, and nothing from a JPEG that holds `lc:settings`. Whether a file is a JPEG goes by its content, not its name. Neither reads Extended XMP, so a JPEG whose packet goes on there (`xmpNote:HasExtendedXMP`) gives no settings: that part may say its pixels have them already. One limit of the manual read stays: when there is a sidecar it reads only that, while import keeps the embedded settings beside a sidecar that has none, as for a raw. A discovered sidecar that cannot be read or parsed is reported in `failed`, without applying embedded values. A virtual copy is not read, as it is not saved: its settings live only in the library, and the file is its master's, so it is reported in `failed` and the other photos are read. In the app the files are read on a worker thread, with a row in the activity stack (`readMetadata`) that counts the photos and can stop; the call then answers `{background: true, count}` and the read is committed when the files are read, except for a photo edited, updated or whose file changed meanwhile, which is left as it is and reported in `failed` (`wait: true`, the CLI and MCP without a window read in place). `photo.readMetadataFromFile` never writes the sidecar, even with auto-write on: writing back what it has just read would add `lc:settings`, which later reads prefer over another app's `crs:` edits (issue #934). `folder.readMetadata {path, background?}` reads every library photo of a folder and the folders inside it the same way (one undo step, never writes the sidecars; a photo without a readable sidecar, or edited while a background read waited, is in `failed` while the rest are read; stopped, it commits what it had read). For a photo whose packet has a crop or saved Upright, the folder read takes the file's size and orientation from its headers. It reads and hashes the original, reloading a changed file as `photo.readMetadataFromFile` does, when either differs from the catalog's, or when LightCraft hasn't seen the orientation of the catalogued content since it started (the catalog doesn't record it); a file whose content changed at the same size and orientation may otherwise be left to `photo.readMetadataFromFile`. A background read reads each photo's files on one worker: its packet (a raw without a sidecar is read whole for its embedded one), the file's orientation where face regions need it, and the probe above. The photo is then merged from what the worker read, so no file is read twice, and `folder.metadataPump` waits for the worker no longer than its budget (a short budget may only start it: the caller pumps again). A photo whose file changes while the worker reads it is in `failed`. A file arriving in an import is ranked as if it were catalogued already: it reads its own `<file>.xmp` when another file of its stem (a raw first) owns the shared stem sidecar (issue #1905). |
| Preferences | `library.xmpPreferences {autoWrite?, naming?: stem\|full, regionFrame?: detect\|stored, jpegDevelop?: bool}`, stored in the library's `prefs.json` (an older file without `regionFrame`, or one whose `regionFrame` isn't one of these, reads as `detect`; the other preferences still load; one without `jpegDevelop` reads as off). Every value given is checked first: an unknown value or a wrong type anywhere refuses the whole call, and nothing is changed. `regionFrame` is only about reading face regions: see *Orientation* under Face regions. |

During a slider drag, automatic writes and retries for that photo wait until the preview ends.
If you cancel or return the slider to its starting value, a rating or other edit committed during
the drag still reaches XMP with the restored settings. Edits and retries for other photos
continue during the drag, even when one command changes several photos. Permanent deletion keeps a surviving copy's
slider drag active, even if that copy becomes the original.

With auto-write on, an ownership handoff in a virtual-copy family updates the shared XMP after the catalog change
is on disk. LightCraft merges the new owner's settings into packets it wrote after an ownership handoff for that family
in this session, provided the packet is still present and its contents match what LightCraft wrote.
A metadata read for the new owner reports a pending handoff so it can be retried after saving.

When switching libraries, LightCraft retries waiting writes against the previous library.
If any still fail, it reports them and stops retrying. Reopen that library and use
**Save Metadata to File** when the folder is writable.

What we write (standard namespaces, so other tools can read the metadata):

| Field | XMP property |
|---|---|
| Rating 0–5 | `xmp:Rating` (`-1` for a reject with no stars, the XMP convention other apps read) |
| Colour label | `xmp:Label` (`Red`, `Yellow`, `Green`, `Blue`, `Purple`) |
| Title / caption / copyright / creator | `dc:title` / `dc:description` / `dc:rights` / `dc:creator` |
| Copyright status | `xmpRights:Marked` (`True` copyrighted, `False` public domain, absent = unknown) |
| Rights usage terms / copyright info URL | `xmpRights:UsageTerms` / `xmpRights:WebStatement` |
| Keywords | `dc:subject` (names: `Places`, `Italy`, `Rome`) and, when any keyword has levels, `lr:hierarchicalSubject` (paths: `Places\|Italy\|Rome`, with the flat keywords too) |
| Capture time, GPS | `exif:DateTimeOriginal`, `photoshop:DateCreated`, `exif:GPSLatitude`/`GPSLongitude` |
| Pick / reject flag | `lc:flag` (`pick`, `reject`, `none`) |
| Location | `Iptc4xmpCore:Location`, and `lc:location` (read only when the IPTC property is absent or blank) |
| Film stock / film camera / film lens | `lc:filmStock` / `lc:filmCamera` / `lc:filmLens` (free text, written only when set) |
| Values left unread | `lc:unread` (see [Saving into an existing sidecar](#saving-into-an-existing-sidecar)) |
| Develop settings | `lc:settings` — our complete `DevelopSettings` as JSON (exact round trip, incl. masks, spots, crop and the rendering process; settings without `process` are V1, see [process-versions.md](process-versions.md)) |
| Masks' local Curves, a second copy | `lcKeep:maskCurves` (JSON, written only when a mask has a Curve; see *Older LightCraft versions* below) |
| Masks’ Color Mixers, a second copy | `lcKeep:maskMixers` (JSON, written for masks with mixer adjustments) |

`lc:` is `http://ns.lightcraft.app/lc/1.0/`, `lcKeep:` is `http://ns.lightcraft.app/lc-keep/1.0/`.

The film fields record what exposed a scanned negative. No XMP, Exif or IPTC property for a film stock, or for the
film camera and lens, is documented by the Exif specification or by ExifTool's tag lists, so they live in `lc:`
and other applications do not read them. Exif `Make`, `Model` and `LensModel` keep naming the device that made the
file (a scanner, or the camera that copied the negative). Reading a sidecar takes the three properties like any
other field it states; clearing a field in LightCraft removes its property on the next save.
An image whose own embedded XMP holds a film field is the exception: clearing the field removes it from the catalog and
the sidecar, but importing the unchanged file again as a new photo reads the embedded value back.

Exports embed the three properties in the file's XMP under the metadata policies All (all three) and No camera
(the film stock only); Copyright and None write none. The XMP sidecar of an Original export and the XMP embedded in a DNG export follow the same policy for the film fields. Exif `Make`, `Model` and `LensModel` are not changed, unless the export option
`filmCameraAsExif` is on (Export dialog: Film camera and lens in Exif; default off, only with All). It applies to the rendered formats except AVIF (JPEG, PNG, TIFF, PSD, WebP, JPEG XL and `rendereddng`). `original` and `dng` copy the source file's own Exif and do not use it; an AVIF file has no XMP to keep the replaced device in.
Then `Model` and `LensModel` carry the film camera and film lens (`Make` and `LensMake` are left out), and the
device they replace is written to `lc:scanCamera` and `lc:scanLens` (the names as the catalog keeps them, maker
included) with the makers apart in `lc:scanMake` and `lc:scanLensMake`. Reading such a file puts those two back as the
photo's camera, lens and their makers, exactly as they were before the export (a replaced camera or lens name that was blank is written as an empty `lc:scanCamera` or `lc:scanLens` property, so reading the file back leaves it blank instead of taking the film camera as the device; a blank maker is not written at all and reads back blank, and a lens maker is restored without a lens name), and takes the film camera and lens from `lc:filmCamera` and `lc:filmLens`. No documentation
of another application's handling of Make and Model for scanned film was found.

AVIF exports (SDR and HDR) embed Exif only: the encoder (`ravif` through craft-libs) has no XMP item, so the film fields, like the other `lc:` properties, are not in an AVIF file. With `filmCameraAsExif` on, an AVIF export leaves the Exif `Make`, `Model`, `LensMake` and `LensModel` as the scanner's, because nothing in the file could record the device they would replace.

Reading merges into the catalog with the **sidecar winning** for every field it states; fields it doesn't state are
kept. The one exception is the **capture time**: a valid time embedded in the file (EXIF/IPTC) wins. Invalid EXIF
clock values are skipped, allowing DateTimeDigitized, IFD0 DateTime or embedded XMP to supply the time. If the file
has no valid capture time, the sidecar's `exif:DateTimeOriginal`, else `photoshop:DateCreated`, else `xmp:CreateDate`
(ISO 8601) is used — on import (it then also files a copied photo in its date folder) and by
`photo.readMetadataFromFile` (undoable). An incomplete or malformed XMP timestamp is not projected as a capture time,
remains available in the raw property map, and does not prevent the next valid capture-time property from being used.
`xmp:Rating="-1"` (the XMP convention for rejected) sets the reject flag, also when the sidecar still holds an `lc:flag`
LightCraft wrote before another app rejected the photo. Develop settings come from
`lc:settings` when present (exact); otherwise from the `crs:` fields below (approximate).

When foreign `crs:` settings are only partly transferable, `library.import` includes per-photo `warnings` in its
report. Warnings identify unsupported profile names, saved Upright geometry that can't be kept and will be recalculated, and other
unmapped adjustments. Non-rendering bookkeeping — digests of state LightCraft does not reuse, that is, any
`crs:` field named around a digest such as `crs:AutoToneDigest` or `crs:AutoToneDigestNoSat` — is reported
separately as skipped metadata that cannot make the photo differ from Lightroom. Warnings do not change the source packet or become catalog edits. The toast at the end of the
import groups warnings that say the same thing about different photos into one counted line. It lists at most six
lines and eight field names per line, each list ending in “+N more”. A counted line names no photos: every warning,
with its photo’s path, is also written to the log (Help ▸ Open Log Folder), and `library.import`’s report lists them
all. Pressing the toast dismisses it, and the press does not reach what is under it. Its ✕ button is reachable with
Tab and responds to Return or Space (#3050).

Manual rereading and undo leave the JPEG original unchanged. Manual rereading also leaves sidecar files unchanged,
even with automatic XMP writing on. With automatic XMP writing off (the default), undo/redo leave sidecars unchanged;
with it enabled, subsequent edits and undo/redo can trigger the existing sidecar writer. `photo.allMetadata` uses
its already loaded file bytes for embedded XMP, with an existing sidecar taking precedence.

Manual JPEG rereading uses the first standard XMP APP1 before the first SOS (scan) or EOI (end) marker.
Scanning is limited to a 16 MiB header span, including SOI, segment headers and skipped payloads, and 4096
marker/fill steps after SOI. Non-APP1 payloads are skipped without loading them. Each APP1 payload must be
complete and is at most 65,533 bytes. Header extraction succeeds for the first complete
standard XMP packet within both limits, including a packet ending exactly at either limit; otherwise it
fails without a whole-file fallback, including on I/O errors or an incomplete APP1 whose available bytes
form parseable XMP. A valid JPEG with
XMP beyond those limits therefore cannot be manually reread through this path. Extended XMP assembly and
packets between scans are not supported by manual JPEG rereading.

Packet completeness is stricter than the shared best-effort JPEG extractor; it is not strict whole-JPEG
validation. A complete early XMP packet can be returned without examining the remaining file. Import and
`photo.allMetadata` retain their existing extraction paths. Command regressions in
`crates/engine/src/tests/xmp.rs` cover metadata/undo and sidecar precedence, an over-nested XMP packet and a
truncated APP1 without an XMP signature. Separate reader cases in `sidecar::jpeg_header_tests` use small
counted readers and injected limits for span/step boundaries, complete versus truncated APP1, early stopping,
short reads and I/O errors.

## Older LightCraft versions

A LightCraft version older than a develop setting reads `lc:settings` without it, and its next save of that sidecar
replaces everything in `lc:`. The catalog format keeps such a version out of a newer library, but not away from the
sidecars. Masks' local Curves (catalog format 38) are therefore also written as `lcKeep:maskCurves`, in a namespace of
its own: versions that merge into an existing sidecar (0.2.1 and newer) don't know it and leave it as it is. When this
version reads the sidecar again, each curve goes back to the mask with the same id that still has one of the shapes it
was made for. A mask deleted in the older version stays deleted, and so does its curve. When a mask has the id but none
of the shapes (its only gradient was moved there, or it is a new mask), it gets no curve and the import or read reports
"Mask Curve" as not imported. A mask replaced there by one with the same id and the same shape (Sky for Sky) does get
the curve. The Color Mixer (catalog format 43) uses the same matching rules with `lcKeep:maskMixers`.
A restored mixer keeps its section visibility. An older version renders the edits its catalog format supports.

A mask shape a version doesn't know would be worse than a field it doesn't know: that version couldn't read any of the
`lc:settings` around it. So `lc:settings` holds a Whole Photo mask (catalog format 46) as a radial gradient with radii
of a million times the photo's long edge, a feather of 0.7372 (which renders like none) and not inverted. Older versions
read it, show it as a Radial Gradient that covers the whole photo, and write it again when they save the sidecar. This
version reads such a gradient back as Whole Photo. The feather tells it from a gradient of that size that someone made,
which stays as it is. One resized or inverted in an older version no longer covers the photo, and stays a gradient, as
does one given another feather there.

## Saving into an existing sidecar

A sidecar may already hold another application's data — e.g. its `crs:` develop settings and `xmpMM:History` — often
the only copy of those edits outside that application's catalog. Saving never drops it:

- LightCraft **owns** the properties in the table above: `xmp:Rating`, `xmp:Label`, `dc:title`, `dc:description`,
  `dc:rights`, `dc:creator`, `dc:subject`, `lr:hierarchicalSubject`, `Iptc4xmpCore:Location`, `Iptc4xmpCore:AltTextAccessibility`,
  `Iptc4xmpCore:ExtDescrAccessibility`, `photoshop:City`/`State`/`Country`, `xmpRights:Marked`/`UsageTerms`/
  `WebStatement`, everything in `lc:`, `lcKeep:maskCurves` and `lcKeep:maskMixers`. They are replaced on every save, and removed when
  LightCraft has no value (clearing a title in LightCraft clears it in the file). All of them are read back on import,
  so the library starts from what the sidecar said.
- A sidecar LightCraft **never read** (a Lightroom catalog imported while the photo's drive was away, a sidecar
  put beside a photo after its import, also when the photo's file has an XMP packet of its own, the sidecar of
  another file the photo was relinked to, or an `IMG_1.xmp` where `IMG_1.CR3.xmp` was read) keeps the owned properties LightCraft has no value
  for, except the rating, `lc:` and `lcKeep:maskCurves`: an empty title in the library then doesn't mean that the user cleared it. The save
  lists them in `lc:unread` (property names separated by spaces), so later saves keep them too. A property leaves the
  list once LightCraft has a value for it, and the list goes once the sidecar has been read; from then on, clearing
  the field clears it in the file (issue #6544). `lc:settings` in the file is no proof of a read, as another library can
  have written it: the library records which of a photo's two sidecars it read, also when it read both, and which one it
  saved, so that one put beside the photo later counts as unread. This also applies after Read Metadata from File
  or a folder read takes LightCraft's own settings from inside a raw or DNG. Catalog format 45 stores this record.
  Only a photo without a record (it was added by an earlier version and not saved since while it had one sidecar, or the
  library saved both of its sidecars) still takes it for one, until the photo is relinked to a file in another folder or with another name.
  After Find Missing Photos, Locate Folder or Synchronize Folder pointed the photo at another path that has the sidecars it
  had read or saved beside it, those count as read or saved only while what they hold is unchanged since the search and the library
  stays open. A rename, move, or repair carries that check to the packet's new name, even if the photo's other sidecar
  was read or saved after the search.
- The **capture time** (`exif:DateTimeOriginal`, `photoshop:DateCreated`) and **GPS** (`exif:GPSLatitude`,
  `exif:GPSLongitude`) are replaced only when LightCraft has a value; otherwise the file's stay.
- **Everything else is kept byte for byte**: other namespaces (`crs:`, `xmpMM:`, the rest of `lr:`, unknown
  ones), `xmp:CreatorTool`, comments, the packet wrapper and padding. LightCraft's properties go into one
  `rdf:Description` of their own; owned properties written by another application (in attribute or element form) are
  removed from its description, which otherwise stays as it was.
- Ownership follows the namespace URI, not the prefix spelling. A foreign namespace bound to `lc:` or `xmp:`
  stays foreign: its properties are preserved and do not become LightCraft settings or ratings. Genuine namespace
  aliases remain interchangeable, including namespace declarations containing XML character references.
- A sidecar that can't be read as XMP (not well-formed, not UTF-8, no `rdf:RDF`) is first copied to
  `<name>.xmp.bak-<date><time>` (`-1`, `-2`… if taken — a backup is never overwritten), then replaced. A sidecar that
  can't be read at all (permissions) is left alone and the save fails.

Keywords are written the way Lightroom Classic and darktable write them, so other applications can search them: names
in `dc:subject`, paths in `lr:hierarchicalSubject` (`keywords::to_file`; read back by `keywords::from_file`, which gives
the same keywords). No export option applies to a sidecar, so no keyword is left out and no synonym added. Sidecars
from LightCraft 0.13 and older have paths in `dc:subject`; they still read as paths, and the next save writes them this
way.

Limits: LightCraft doesn't write `crs:`: the other application's
develop settings stay as that application left them, next to LightCraft's own (`lc:settings`, which LightCraft reads
first).

## Shared names

With stem naming, `IMG_0001.CR3` and `IMG_0001.JPG` map to the same `IMG_0001.xmp`. When two or more files in the
library share a stem, the stem sidecar belongs to one of them — a raw first, otherwise the first by file name — and
the others write and read `<file>.xmp` (`IMG_0001.JPG.xmp`), falling back to the stem sidecar for reading when they
have none. So saving one photo never overwrites the other's metadata (`Session::sidecar_naming`).

With stem naming, Rename Photos and Move to Folder refuse a destination where the arriving photo would take
another catalogued photo's existing stem sidecar. For example, if `b.jpg` already owns `b.xmp`, choose a different
name for an incoming RAW instead of renaming it to `b.dng`. Undo and redo check again because a sidecar may
have appeared since the original move. If the JPEG acquired `b.xmp` while the RAW was away, rename `b.xmp`
to `b.jpg.xmp` in the same folder and retry Undo or Redo. If `b.jpg.xmp` already exists, preserve it and move
`b.xmp` to a safe location outside the folder before retrying.

Rename Photos and Move to Folder refuse a move if a different file would hide the photo’s XMP edits or
prevent a sidecar from following it (issue #4718). This also protects a second sidecar that the current
naming preference does not read. Choose a different name or folder to keep both files. If two selected
photos need the same sidecar name, give them distinct names or move them to separate folders. Undo and Redo
cannot choose another name or folder. If one is refused for this reason, move the file at the destination
to a safe place outside the folder without replacing any file, then try Undo or Redo again.

An identical packet can stay in place. Undo and Redo also leave both packets in place when reversing
a copy of a stem sidecar that another photo still shares. A photo leaving in the same batch does not count.

An import ranks the files it is adding the same way, before they are catalogued: a TIFF or JPEG arriving beside a
raw of its stem reads its own `<file>.xmp` and takes nothing from the raw's `IMG_0001.xmp`, whether it arrives
with the raw or after it (issue #1905).

Files share a stem whatever the case of their paths and whichever separator spells them: a Windows library can
hold `S:\Photos\2025\P6650.DNG` beside `S:/Photos\2025\P6650.JPG` (one from an import, one from a folder
synchronization), and the two are still a pair, so the JPEG writes `P6650.JPG.xmp` (issue #4466).

Rename Photos, Move to Folder and their undo and redo follow the same ownership. The file that owns the stem sidecar
takes it along; the other file takes only its own `<file>.xmp` and leaves the stem sidecar where it is, so no copy of
its sibling's packet appears under its new name, and the file left behind never finds a copy of the owner's packet
beside it either (issue #4713). Only a file that is the one file of its stem in the library copies a stem sidecar
that another file on disk (not in the library) still shares, rather than taking it from that file (issue #92).
A file that owns its stem sidecar, or is the one file of its stem in the library, renamed or moved to a name where
another library file ranks first for the stem sidecar (by the same order: a raw first, otherwise the first by file
name, so a TIFF renamed `IMG_0002.tif` beside `IMG_0002.jpg` as much as beside `IMG_0002.CR3`) takes its packet
under its own `<file>.xmp` name instead, so it neither lands in that file's sidecar nor is left behind when the photo
is renamed again (copied, not taken, when another file on disk still shares it); undo moves it back to the stem
sidecar.

## Face regions (MWG)

LightCraft reads face, pet, focus and barcode regions in the Metadata Working Group's region schema
(`mwg-rs:Regions`, `http://www.metadataworkinggroup.com/schemas/regions/`), as Lightroom, digiKam, Picasa and others
write them, from sidecars and from XMP embedded in the file. Named faces become people in the People view
(LR-LIB-PEOPLE in [`parity-checklist.md`](parity-checklist.md)), and every region is drawn as a box in the loupe except focus
regions: an iPhone writes one over the face it focused on, and it is no face to name or move.

- **Read only.** LightCraft never writes `mwg-rs:Regions`; saving a sidecar keeps another application's regions byte
  for byte. Removing or resizing a box in the loupe changes the library only.
- **Areas**: `stArea:x`/`y` are the box's centre, `w`/`h` its size, normalized to the photo (`stArea:unit="pixel"`
  areas are divided by `mwg-rs:AppliedToDimensions`, and dropped without it). Boxes are clipped to the photo; one
  that misses it entirely, or has a non-finite, zero or negative size, is skipped (the rest of the list is kept).
- **Orientation**: regions are stored on the upright (EXIF-oriented) photo. A `mwg-rs:Rotation` of −π/2, +π/2 or ±π
  (how Lightroom marks a box given in the sensor's frame for Exif orientation 6, 8 or 3) is turned back into the
  upright frame; MWG can't say "mirrored", so Lightroom's boxes on mirrored photos (orientations 2, 4, 5, 7) are
  taken as written. Other applications mark boxes drawn on the photo as stored only by their size: when
  `mwg-rs:AppliedToDimensions` has the shape of the photo as stored rather than upright (a photo that Exif orientation
  5–8 turns a quarter turn, and no `mwg-rs:Rotation`), the boxes are turned with the file's own Exif orientation,
  mirror included, when imported and when read again (#2674). The image's own pixel size decides, not a size the
  metadata states, and the orientation is found wherever the file keeps its Exif (WebP after the image data, for
  one). The exception is a raw with a sidecar that has no `mwg-rs:Regions`: its boxes come from the file and the size
  its Exif states decides, and with no such size they are taken as written. A square photo or size looks the same both
  ways and is taken as written. Boxes follow LightCraft's own Rotate Left/Right and flips.
  The `regionFrame` setting (Settings ▸ Import ▸ Face regions in files are drawn on; `library.xmpPreferences`) decides
  this for boxes without a `mwg-rs:Rotation`. **Detect** (the default) is the shape-based rule above. **Stored** reads
  such boxes as drawn on the photo as stored, so they are turned by the orientation the photo is shown by for every
  orientation but the normal one (including a half turn, a mirror, a square photo, and a sidecar without
  `mwg-rs:AppliedToDimensions`), except that a quarter-turn photo whose `mwg-rs:AppliedToDimensions` has the upright
  shape is still read as upright. That orientation is the file's own Exif orientation tag (a raw's decoder), never one
  that only an XMP packet states (the sidecar's, the file's, or the one in the Exif's tag 700); on a Lightroom catalog
  import it is the catalog's orientation, not the packet's `tiff:Orientation`. When any box in a packet has a
  `mwg-rs:Rotation` (Lightroom's), none of the packet's boxes is turned by this rule under either setting. It applies
  when a photo is imported (a Lightroom catalog import too) or its metadata is read from the file
  (`photo.readMetadataFromFile`, Read Metadata from File, and a sync of a folder), and each of these takes the same
  orientation; photos already in the library are not changed until then, and nothing is ever written.
- **Re-reading**: a sidecar that has `mwg-rs:Regions` — even with an empty list — replaces the photo's regions, so
  regions removed in another application go away here too. The size the replaced regions were drawn on goes with them, so a replacement that states none is not turned by the earlier packet's. A sidecar without `mwg-rs:Regions` (an application that
  doesn't do regions) leaves the photo's regions as they are.

## Reading `crs:` develop fields

Many raw developers store edits as `crs:` properties (`http://ns.adobe.com/camera-raw-settings/1.0/`) in sidecars, in
DNG files and in XMP presets. LightCraft reads the common ones and maps them to its own controls. We implemented this
from the public XMP specification and by observing what each field does; no third-party code or preset files were used.
Our pipeline renders differently, so **values carry over but the look is approximate**. One exception: on Apple
ProRAW from process V17 the Light sliders (Exposure, Contrast, Highlights, Shadows, Whites, Blacks) run Lightroom
Classic's own tone chain, fitted to its renders of a CC0 iPhone 12 Pro file ([process versions](process-versions.md)),
so there their values give Lightroom's look closely.

We read these fields; we never write them. Only fields in the packet are applied: the result is a partial settings
object that gets merged like a preset, so everything else keeps its current or default value. Packets marked
`crs:AlreadyApplied="True"` are skipped, because those pixels already contain the edit. Lightroom keeps two sets of
Light sliders, the process-version 2012+ ones (`Exposure2012` …) and the older ones (`Exposure`, `Contrast`, `FillLight`,
`HighlightRecovery`, `Shadows`, `Brightness`, `Clarity`), and newer versions store both on every photo; it renders with
the set of the photo's process version and ignores the other. So do we: under `crs:ProcessVersion` 6.6 and later the
2012 fields are read, below it the older ones, approximated with today's sliders; a packet without a process version
(such as a preset) is older when it has no `…2012` fields. Beyond that, `crs:ProcessVersion` numbers the other
application's renderer and is not mapped: the photo keeps LightCraft's own process, the latest for a newly imported photo
([process-versions.md](process-versions.md)).

| `crs:` field(s) | LightCraft control | Notes |
|---|---|---|
| `Exposure2012` | `light.exposure` | EV, 1:1 |
| `Contrast2012`, `Highlights2012`, `Shadows2012`, `Whites2012`, `Blacks2012` | `light.contrast` … `light.blacks` | −100..100, 1:1 |
| `HDREditMode` | `hdr.enabled` | `1` / `True` = HDR editing on, `0` / `False` off |
| `WhiteBalance` | `wb.mode` | `As Shot`, `Auto`, `Daylight`, `Cloudy`, `Shade`, `Tungsten`, `Fluorescent`, `Flash`; other names → custom |
| `Temperature`, `Tint` | `wb.temp`, `wb.tint` (+ `wb.scale: kelvin`) | Kelvin / tint as written for raws with colour matrices — in the file (DNG) or measured for the camera (`lightcraft_raw::spectral`: ILCE-7M3, D850, EOS 5D Mark III…, issue #730) or read from its white-balance presets (`lightcraft_raw::kelvin_presets`: ILCA-99M2, ILCA-77M2…) — and for presets; the mapped settings say `"scale": "kelvin"` so the value stays Kelvin wherever it lands. Raws LightCraft develops relative to their as-shot look (ARW, NEF, RW2, RAF, CR3, CR2, PEF, SRW of other cameras: 6500 K / 0 means as shot) take the same mired shift from the packet's `AsShotTemperature` / `AsShotTint` instead; without that reference a custom Kelvin stays As Shot and is reported (`Temperature, Tint (custom white balance without AsShotTemperature: kept As Shot)`), because read on the relative scale it would be a large colour cast (issue #510). Note that LightCraft's Kelvin for a camera comes from its measured matrices, Lightroom's from Adobe's: the two scales differ (about 7–10 % on the ILCE-7M3), so the number is carried over, not the exact look |
| `IncrementalTemperature`, `IncrementalTint` | `wb.temp`, `wb.tint` | rendered files: −100..100, 100 K per step from 6500 K (−15 → 5000 K), never below 2000 K; a rendered file with only `Temperature` shifts from `AsShotTemperature` like the raws above when it is present |
| `Vibrance`, `Saturation` | `color.vibrance`, `color.saturation` | 1:1 |
| `Texture`, `Clarity2012`, `Dehaze` | `effects.texture`, `effects.clarity`, `effects.dehaze` | 1:1 |
| `HueAdjustment<Band>`, `SaturationAdjustment<Band>`, `LuminanceAdjustment<Band>` | `mixer.<band>.hue/sat/lum` | bands Red, Orange, Yellow, Green, Aqua, Blue, Purple, Magenta |
| `ConvertToGrayscale` | `treatment` | `True` → B&W |
| `GrayMixer<Band>` | `bw_mix.<band>` | |
| `ParametricShadows`, `ParametricDarks`, `ParametricLights`, `ParametricHighlights` | `curve.shadows/darks/lights/highlights` | |
| `ParametricShadowSplit`, `ParametricMidtoneSplit`, `ParametricHighlightSplit` | `curve.split_shadows/split_mid/split_highlights` | |
| `CurveRefineSaturation` | `curve.refine_saturation` | 0..100 (100 = curve saturation unchanged) |
| `ToneCurvePV2012`, `ToneCurvePV2012Red/Green/Blue` | `curve.master/red/green/blue` | `"x, y"` points in 0..255 → 0..1; a straight 0→255 line = no curve; the red / green / blue curves are read only when `ToneCurvePV2012` and all three channel curves are present (Lightroom Classic ignores them otherwise: a master + red-only packet renders without the red curve) |
| `ToneCurve` (older process versions) | `curve.master` | as `ToneCurvePV2012`, read only when the packet has no `ToneCurvePV2012`; on a raw, a curve named `Medium Contrast` (`ToneCurveName`) is the older process versions' untouched default, like their Contrast 25, Blacks 5 and Brightness 50, and comes in as no curve (see `Sharpness` for the other older default that isn't an edit), so an unedited raw keeps its import look (a rendered file's default was `Linear`, and a preset's curve is read as named) |
| `SplitToningShadowHue/Saturation`, `SplitToningHighlightHue/Saturation` | `grading.shadows/highlights.hue/sat` | |
| `ColorGradeShadowLum`, `ColorGradeHighlightLum` | `grading.shadows/highlights.lum` | |
| `ColorGradeMidtoneHue/Sat/Lum`, `ColorGradeGlobalHue/Sat/Lum` | `grading.midtones/global.*` | |
| `ColorGradeBlending`, `SplitToningBalance` | `grading.blending`, `grading.balance` | |
| `Sharpness`, `SharpenRadius`, `SharpenDetail`, `SharpenEdgeMasking` | `detail.sharpen_*` | a raw's `Sharpness` of 25 under an older process version (`ProcessVersion` below 6.6, or with none, no `…2012` fields) is that version's untouched default and leaves our raw default in place; anywhere else 25 is read as written |
| `LuminanceSmoothing`, `LuminanceNoiseReductionDetail`, `LuminanceNoiseReductionContrast` | `detail.nr_luminance/nr_detail/nr_contrast` | |
| `ColorNoiseReduction`, `ColorNoiseReductionDetail`, `ColorNoiseReductionSmoothness` | `detail.nr_color/nr_color_detail/nr_color_smoothness` | |
| `PostCropVignetteAmount/Midpoint/Roundness/Feather/HighlightContrast` | `vignette.amount/midpoint/roundness/feather/highlights` | |
| `PostCropVignetteStyle` | `vignette.style` | 1 highlight priority, 2 colour priority, 3 paint overlay |
| `GrainAmount`, `GrainSize`, `GrainFrequency` | `grain.amount`, `grain.size`, `grain.roughness` | |
| `LensProfileEnable`, `AutoLateralCA` | `optics.lens_profile`, `optics.remove_ca` | lens profiles are the file's own (DNG-embedded) corrections, which Lightroom applies whatever its profile switch says (our inference): only `LensProfileEnable=1` carries over, `0` leaves the switch as it is |
| `LensManualDistortionAmount`, `VignetteAmount`, `VignetteMidpoint` | `optics.distortion`, `optics.vignetting`, `optics.vignetting_midpoint` | |
| `DefringePurple/GreenAmount/HueLo/HueHi` | `optics.defringe_*` | |
| `ShadowTint`, `RedHue/Saturation`, `GreenHue/Saturation`, `BlueHue/Saturation` | `calibration.shadows_tint`, `calibration.red_hue/red_sat`, … | Calibration panel, 1:1 |
| `PerspectiveVertical/Horizontal/Rotate/Scale/Aspect/X/Y` | `geometry.vertical/horizontal/rotate/scale/aspect/offset_x/offset_y` | |
| `PerspectiveUpright` | `geometry.upright`, `geometry.upright_transform` | 0 off, 1 auto, 2 full, 3 level, 4 vertical, 5 guided; Lightroom's saved correction for the selected mode is kept as it is when it can be (see *Saved Upright geometry*), otherwise LightCraft works the mode out itself (Guided needs guides drawn in LightCraft: Lightroom's aren't read) and photo import says so |
| `HasCrop`, `CropLeft/Top/Right/Bottom`, `CropAngle` | `crop.geometry` | Lightroom's edges are on the stored image (before its orientation) and its straighten angle turns the other way: both go into the frame the photo is shown in (through the file's orientation and the photo's Rotate Left / Right), as the Lightroom catalog import does; for a sidecar or a raw's embedded packet, the current file supplies the frame on import and Read Metadata from File, and Synchronize Folder reuses a probe only while the source size and modification time match; preview-only raws use the embedded preview decoder's orientation; when the frame cannot be known, fresh imports and existing photos keep their current crop and the report names the skipped crop; catalog XMP and develop rows use the catalog's orientation and stored dimensions followed by the photo's Rotate Left / Right, even without a usable develop row for XMP (a row without a stored size still places a crop that isn't straightened, as the size doesn't matter then; a straightened crop is kept out and the report says the size couldn't be read) (readable catalog develop text still supplies the crop, see [lightroom-catalog-import.md](lightroom-catalog-import.md)); `HasCrop="False"` → no crop; the output dimensions other tools write beside it (`CropHeight` / `CropWidth` in `CropUnit` units) are ignored while the crop is consumed - the edges carry the rect - and `CropUnit` / `CropUnits` are unit labels only |

Values pass through our control specs, so anything outside our slider ranges gets clamped.
Lightroom's deferred numeric value `-999999` is omitted before mapping or clamping, including in
white-balance conversions, numeric modes, curves and local adjustments. Unread global fields are
included in the import report; an invalid crop leaves existing geometry unchanged.
Without `HasCrop`, sidecars follow the same rule as catalog import: any valid crop edge or angle
supplies a crop, a missing edge is the frame's own edge and a missing angle is zero. `0/0/1/1` at
angle zero is the full image, and an explicit `HasCrop="False"` always clears the crop.

Synchronize Folder probes sidecar geometry without hashing the source. Supported raw layouts read only
header ranges; layouts whose dimensions depend on samples and other image formats retain a whole-file
fallback. The session reuses a frame while the source size and modification time match.

After an explicit synchronize reports a held crop, the same crop is not reported again in that session
unless its coordinates or source change. Other metadata in the packet is still compared. Reopening the
library reports a held crop again.

Read Metadata from File refreshes changed source content and its cached pixels through the normal
reload operations, as part of the same undo step. Virtual copies of the file are refreshed too, although a virtual
copy itself is never read. Synchronize Folder does the same for the sidecars it reads whose geometry (a crop or a
saved Upright) needs the file's frame; other sidecars are read without looking at the file's content.

`crs:CameraProfile` is kept as the selected name in the photo's import warning and the active profile is left as it is: the name carries no rendering data and never selects an Adobe profile. Import reports such a profile as not applied (colours may differ from Lightroom), except Lightroom's default profiles (`Adobe Standard`, `Adobe Color`), which every sidecar names and which LightCraft's own starting look stands in for.

### Saved Upright geometry

Lightroom saves its Upright analysis with the edit: `UprightVersion`, `UprightTransformCount` (6) and one 3 × 3
matrix per mode, `UprightTransform_0` to `_5`, numbered like `PerspectiveUpright` (0 Off and 5 Guided hold the
identity: Guided is solved from the guides when they are drawn). LightCraft keeps the selected mode's matrix, so the
photo is framed as in Lightroom instead of being analysed again, when

- the mode is Auto, Full, Level or Vertical;
- `UprightVersion` is `151388160` (the only version seen so far; any other is solved again);
- `UprightTransformCount` includes the mode's matrix, and the matrix is nine finite numbers that make a sensible
  correction (no part of the photo at or beyond the horizon, no mirror, no collapse);
- the file's orientation can be read from the file, as it is now: on import, Read Metadata from File and
  Synchronize Folder (Lightroom catalog import doesn't read saved Upright yet: see
  [lightroom-catalog-import.md](lightroom-catalog-import.md));
- the crop has no straighten angle (a straightened crop on top of a saved Upright isn't measured yet).

The matrix's convention was measured on Lightroom's exports, not assumed (issue #205): a forward homography (photo
before correction to photo after it, column vectors) in coordinates normalised to the stored image (x / width,
y / height, origin top left, y down, before the EXIF orientation), applied before the crop, with Lightroom's scale
to fill the frame already in it. LightCraft turns it with the file's orientation into its own frame
(`geometry.upright_transform`, centred coordinates of the oriented image, the photo's own Rotate Left / Right
included) and applies the crop on top, as Lightroom does. Rotate Left / Right later turns the kept correction with
the photo, as it does LightCraft's own Upright.

On three public NEF raws exported by Lightroom Classic 12 with Upright Auto (one shown in portrait, one cropped
with Constrain Crop on), LightCraft's geometry with the kept matrix matches the exports to about half a pixel on
average and under a pixel at worst, at full size; without it, the frames differ by 22 to 36 px on average.

### An Upright correction is the photo's own

A saved Upright matrix, Lightroom's or the one LightCraft's own Upright found, is the analysis of one image: the
correction for that scene, in the frame that photo is shown in. So when settings move or change:

- **Paste, Paste from Previous, Sync, Auto Sync** with the Geometry group:
  - Between a photo and its virtual copies (the same file), the correction moves, turned to each one's Rotate
    Left / Right.
  - Between different files, everything in the Geometry group moves except the correction itself: the Upright
    mode, the Transform sliders, Guided Upright's guides and Constrain Crop. A target whose mode stays the same
    keeps its own correction; one whose mode changes solves its own. Lightroom community experts report the same
    for Lightroom's Synchronize and Copy Settings with only Upright Mode checked, which recompute each photo;
    Adobe's documentation doesn't say, and reports about Auto Sync conflict. Lightroom recomputes even a target
    whose mode stays the same: LightCraft keeps that target's stored correction, which goes stale if the same Sync
    changes its lens corrections (choose the Upright mode again then). Lightroom's separate option to copy the
    computed Upright transforms (identical geometry across brackets) isn't offered.
  - LightCraft used to copy its own solved correction verbatim to other files, applying one scene's correction to
    another. That is no longer done.
- **A crop paste** carries the Rotate Left / Right with it, and the target's own correction turns with it.
- **Presets** keep the Upright mode, the Transform sliders and the rest of the Geometry group, never a correction. A
  preset made before this, which still holds one, has it ignored in the same way, on Apply, as an import preset and
  in the Presets panel's preview.
- **Rotate Left / Right** turns the correction with the photo.
- **Settings JSON** (`develop.merge`, MCP `set_develop`, the CLI):
  - A change of rotation turns the correction the photo keeps, as Rotate does. That holds when the settings are
    sent back whole: a copy read once and sent again after each change, read before a turn, or with its numbers
    rounded (to 6 decimals or more) still states the photo's own correction, in whatever frame it was read.
  - A change of Upright mode drops the correction, to be solved again.
  - A different correction stated in the JSON is taken as given. One within 1e-5 per element of the photo's own,
    which makes about the same picture (within 0.2 px at 6000 px), counts as the photo's own.
  - "Sent back whole" means the JSON states `orientation`, as the whole settings always do. JSON that states a
    correction without an orientation is an edit of it: while the Upright mode stays, the correction (or `null`, to
    clear it) is taken as given, even if it mirrors the current one. With a new mode, only the current correction
    in the current orientation counts as the photo's own.
  - Settings JSON taken from one photo and sent to another file carries the first photo's correction. To copy edits
    between photos, use Copy / Paste or Sync, which keep each photo's own.

Not measured yet: the Transform sliders (Vertical, Horizontal, Rotate, Aspect, Scale, X / Y Offset) together with a
saved Upright (LightCraft applies its own slider mapping on top, as with its own Upright), Level, Vertical and Full
exports (their matrices have those modes' shapes, but no export of them with its raw was available), photos with
Lightroom lens profile corrections, and a straightened crop on top of Upright (solved again, with the warning). Guided
Upright's guides (`UprightFourSegments_*`) aren't read: import says so when the packet's mode is Guided (in other
modes Lightroom doesn't use them).

**Profiles named by presets (`Look`, issue #1001).** A preset keeps the profile it names (`crs:Look`: `Name`, `Group`,
`UUID`, `Amount`; in `.lrtemplate` files the `Look` table) as `profile.look` in its settings. When the user has imported
a profile it names (`profile.import`, or a profile XMP file among the presets: see *Profiles written as XMP* below; the
profile with the same `UUID` first when both have one, else the name compared ignoring case and repeated spaces, the
group breaking ties), applying the preset selects it at the look's amount (`Amount` 1 = 100 %). Lightroom's basic profiles map to our
own (`Adobe Color` → Color, `Adobe Neutral`, `Adobe Vivid`, `Adobe Landscape`, `Adobe Portrait`, `Adobe Monochrome`
→ Monochrome). Any other `Adobe …` / `Camera …` profile and the numbered creative ones (`Artistic 01`, `B&W 05`,
`Modern 10`, `Vintage 02`) can't be used here, and a third-party profile not imported yet leaves the photo's profile as it
is; import reports either per preset (`Profile “Name” (Lightroom's own)` / `(not imported yet)` in `unmapped`).
References are resolved again whenever profiles are imported or deleted, so a pack's profiles and presets can come in
either order. The look's embedded `Parameters` are not read. A preset whose profile was read from XMP with a colour table that
can't be used says so in `unmapped` (`Profile “Name” (its colour table can't be used: <reason>)`).

**Not mapped:** camera profiles (`CameraProfile`; we have our own profile set), red eye, lens blur,
process-version 2010 field names, AI features, and the RGB channel mixer (Lightroom has none; it is kept in LightCraft's
own settings). Local adjustments and spot removal are read as described below.

**Reported, not applied:** the legacy leftovers (`Defringe`, `Smoothness`, the process-version 2010 channel curves
`ToneCurveRed/Green/Blue` - the old master `ToneCurve` is read when the packet has no 2012 curve), the ACR HDR display fields (`SDRBlend` and its siblings, `HDRMaxValue`,
`ToneMapStrength`), `ChromaticAberrationR/B`, `MoireFilter`, `ToggleStyleAmount` / `ToggleStyleDigest`, the
lens-profile strengths away from their default (`LensProfileDistortionScale`, `LensProfileVignettingScale`,
`LensProfileChromaticAberrationScale`), a used `PointColors` set, `LookName`, `Highlight2012`,
`DepthBasedCorrections` / `DepthMapInfo` and a stray top-level `RangeMaskMapInfo` reach the import report as
unmapped adjustments. The packet bookkeeping beside them
(auto-defaults, preview cache, file handling, profile match keys, `Converter`, `What`) is ignored silently. The
coverage test in `crates/engine/src/crs/tests.rs` keeps every field of the Adobe registry in one of those buckets.

## The camera's own defaults (`crd:`)

Nikon Z bodies write the camera's settings, as Camera Raw slider values, into every NEF: an embedded XMP description in
`http://ns.adobe.com/camera-raw-defaults/1.0/` (prefix `crd`, values as elements) with `Sharpness`, `SharpenRadius`,
`SharpenDetail`, `SharpenEdgeMasking`, the six noise-reduction fields, `Exposure2012`, `Contrast2012`, `Saturation`,
`Highlights2012`, `Shadows2012` and `CameraProfile`; the Z 8, Z 9 and Z f also write `Clarity2012` and `Texture`. They
follow the Picture Control (a Standard Sharpening of 3 is `Sharpness` 40, a Sharpening of 9 is 136) and, under Auto,
the values the camera chose for the frame.

With Settings → Import → **Use the sharpening and noise reduction the camera recorded** (`library.preferences`
`{"import": {"cameraDetail": true}}`, off by default) a raw's import look starts from the sharpening, noise-reduction,
`Clarity2012` and `Texture` values its file records, read as the same `crs:` names are and kept within the sliders'
ranges (`crates/engine/src/camera_detail.rs`, issue #6397). A raw that records none, or is shown only from its embedded
preview, keeps the usual defaults, and so does any single value a file doesn't record. A default preset goes on top;
Reset and Before return to it, and the photo counts as unedited. The tone and colour fields are not read: the camera
look fitted to the embedded JPEG already follows them. Photos already in the library don't change when the setting does.

## Spot removal

Heal and clone spots stored as `crs:RetouchAreas` (one structure per spot, a mask component inside) and the older
`crs:RetouchInfo` list (one `key = value, …` line per spot; read on its own when it is all a packet has) become our
spots (`crates/engine/src/crs_masks.rs`, `spots`). Implemented from the public data model and by observing what a
sidecar written for a healed photo contains.

| Field | Ours | Notes |
|---|---|---|
| `SpotType` | `mode` | `heal` (default) or `clone`; the removal method (`Method`) is ours |
| `Masks` → `Mask/Ellipse` (`X`, `Y`, `SizeX`) | a circle spot | centre in image fractions; `SizeX` is a fraction of the width, our size of the long edge |
| `Masks` → `Mask/CircularGradient` (`Top/Left/Bottom/Right`) | a circle spot | the box's centre and half-width |
| `Masks` → `Mask/Paint` (`Dabs`, `Radius`) | a brushed spot | the dabs are the path |
| `SourceX`, `OffsetY` | `source_offset` | the source's **absolute** x and y (despite the name); ours is the offset from the target. Only with `SourceState="sourceSetExplicitly"` (or no state); anything else leaves the source automatic |
| `Opacity`, `Feather` | `opacity`, `feather` | 0..1 → 0..100 |

A spot whose mask is any other kind is reported as `Spot: <kind>`. Sizes are clamped to our spot range. A sidecar's
spots replace the photo's, as its masks do.

## Local corrections (masks)

Masks stored as `crs:` structures are read from sidecars, DNG-embedded XMP, XMP presets and `.lrtemplate` files
(`crates/engine/src/crs_masks.rs`). Four containers hold them: `MaskGroupBasedCorrections` (current) and the older
`GradientBasedCorrections`, `CircularGradientBasedCorrections` and `PaintBasedCorrections`. Each correction becomes one
mask: `CorrectionName` → name, `CorrectionAmount` → Amount, inactive corrections are skipped.

| Field | Ours | Notes |
|---|---|---|
| `LocalExposure2012` | `adjust.exposure` | stored as a fraction, ×4 EV |
| `LocalContrast2012`, `LocalHighlights2012`, `LocalShadows2012`, `LocalWhites2012`, `LocalBlacks2012`, `LocalClarity2012`, `LocalTexture`, `LocalDehaze`, `LocalTemperature`, `LocalTint`, `LocalSaturation`, `LocalHue`, `LocalSharpness`, `LocalLuminanceNoise`, `LocalMoire`, `LocalDefringe`, `LocalToningSaturation` | the matching `adjust.*` | stored −1..1, ×100 |
| `LocalGrain` | `adjust.grain` | stored 0..1, ×100 (a negative value is read as 0) |
| `LocalToningHue` | `adjust.color_hue` | degrees |
| `LocalPointColors`, `LocalColorVariance` (child `rdf:Seq` of the correction: 19 comma-separated numbers per Point Color sample, and the variance) | — | the mask's `point_colors` exist (`mask.pointColor.*`) but the numbers aren't mapped: the photo's own `crs:PointColors` isn't imported either and there is no verified layout to follow. Reported as `Mask: LocalPointColors` / `Mask: LocalColorVariance` when a sample is set (slots of -1 and a variance of 0 are what Lightroom writes for none) |
| other `Local*` sliders (`LocalBrightness`…) | — | no counterpart in our masks: reported as `Mask: LocalBrightness` when set (`LocalCurveRefineSaturation` 100 is neutral) |
| `Mask/Gradient` (`FullX/Y`, `ZeroX/Y`) | linear gradient | full effect at the Full point |
| `Mask/CircularGradient` (`Top/Left/Bottom/Right`, `Angle`, `Feather`, `Flipped`) | radial gradient | box fractions → long-edge radii (presets assume 3:2; sidecars use the photo's shape). `Flipped="true"` means effect inside: in `MaskGroupBasedCorrections` with `Version` 2 (what Lightroom writes for an ordinary radial) and in the legacy `CircularGradientBasedCorrections` Radial Filter, whose default (no `Flipped`) is outside. A `MaskGroupBasedCorrections` radial without `Version` is inside whatever `Flipped` says, and its `Feather` is halved (Lightroom rescales it that way when it upgrades one). Inverting is `MaskInverted` |
| `Mask/Paint` (`Dabs` "d x y", `Radius`, `Flow`, `CenterWeight`, `MaskValue`) | brush | one brush component per correction; `MaskValue` ≤ 0 erases |
| `Mask/Image` `MaskSubType` 1 / 2 | Subject / Sky | other AI selections are reported, not guessed |
| `Mask/RangeMask` `Type` 2 / 3 (`LumRange`, `DepthRange`) | luminance / depth range | lightness converted to our range scale; a range at full strength at white (third `LumRange` value 1) stays open above our scene white; colour ranges are reported |
| `MaskBlendMode` 0 / 1 / 2, `MaskInverted` | add / subtract / intersect, invert | |

Applying a preset adds its masks to the photo's own (masks the photo already has are not added twice), and the Amount
slider scales them. A sidecar's masks replace the photo's, because a sidecar holds the whole edit. Components we can't
carry over are listed in `preset.import`'s `unmapped` as `Mask: <kind>`.

## Local adjustment presets (mask effects)

`mask.importEffects {path | paths, group?, dryRun?}` (and `preset.import`, File ▸ Import Profiles & Presets…, drag & drop)
reads these into the Masking panel's Effect menu (`crates/engine/src/cmd/mask_effect_files.rs`):

| File | How it is read |
|---|---|
| Lightroom Classic `.lrtemplate` (`%APPDATA%\Adobe\Lightroom\Local Adjustment Presets`, `~/Library/Application Support/Adobe/Lightroom/Local Adjustment Presets`) | a Lua table with `type = "LocalizedAdjustmentPreset"`; `title` (else `internalName`, else the file name) → name; `value` holds the `Local*` field names in lower camel case: `exposure2012` → `LocalExposure2012`, mapped as in the table above (`exposure`, `contrast`, `clarity` are the older process version's; the 2012 fields win); `luminanceNoise` → Noise, `toningHue` / `toningSaturation` → Color |
| Camera Raw local-correction `.xmp` (`CameraRaw/LocalCorrections`) | top-level `crs:Local*` properties (or, in a file with `crs:PresetType="Local"` without them, its first correction's); `crs:Name` → name, `crs:Group` → group. Develop presets (no `crs:Local*`) stay develop presets |
| `.lceffect` | ours: `{"format": "lightcraft.maskEffects", "version": 2, "effects": [{name, adjust, group?, favorite?, fields?, with_amount?, brush?, extra?}]}` (a bare array or one effect also reads); `mask.exportEffects {path, names?, group?}` writes it |
| `.zip` | the presets above inside it; its folders give groups |

Groups: a file's folder (relative to the imported folder; names that only say "local adjustment presets" don't count)
names its group, unless the file names one. Lightroom users mark sections of the flat preset menu with **divider
presets**: presets that set nothing, named like `10 ----- DETAIL ENHANCERS ----- 10` (a run of three or more `-`, `=`,
`_`, `*`, `#`, `~`, `—`, `.`). These become groups instead of effects: a preset whose name starts with a number goes to
the divider with the largest number not above it (`12 Sky` under `10 ----- DETAIL ENHANCERS ----- 10` → *Detail
Enhancers*); presets without a number keep their folder's group. An earlier import's divider effects are removed.
Same-named effects are replaced (a star is kept).

Settings with no local slider here are listed per preset in `unmapped` (and the toast) and **kept** with the effect in
`extra` (an `.lceffect` export carries them), but not applied:
`pointColors` (Point Color: `SrcHue/Sat/Lum`, `HueShift`, `SatScale`, `LumScale`, `RangeAmount`, `Hue/Sat/LumRange`
`{LowerNone, LowerFull, UpperFull, UpperNone}`; the photo's own Point Color isn't imported from Lightroom either), `toningLuminance`. Zero values aren't
listed (`refineSaturation = 0` in most files). Lightroom keeps brush size, feather, flow and density per brush, not in
presets, so there is nothing to import for them; an effect saved here can carry them (`brush`).

Applying (`mask.applyEffect {name, id? | ids? | all?, photos?: "selected"}`) sets the sliders the effect carries —
all of them for an imported preset (unnamed ones to 0, as Lightroom does), or only the ones chosen when it was saved
(`mask.saveEffect {fields: "changed" | [..]}`) — and Amount only if it carries it. The effect is remembered for the
mask's kind: the next brush / linear / radial / … mask starts with it (`mask.toolEffect`).

## Preset files

| | |
|---|---|
| Ours: `.lcpreset` | JSON `{"format": "lightcraft.preset", "version": 1, "presets": [{id, name, group, settings}]}`, where `settings` is a partial develop-settings object (only the groups the preset includes). A file can hold one preset or many, and every preset keeps its group. Import also accepts a bare preset object or an array of them. |
| Export | `preset.export {path, ids?, group?}`: all user presets by default, or the given ids or one group. In the app: File ▸ Export Presets…, Presets panel ▸ ⋯ ▸ Export User Presets…, or right-click a group ▸ Export Group…. |
| Import | `preset.import {paths, group?, dryRun?}`: files or folders (recursive): `.lcpreset`, `.xmp`, classic `.lrtemplate` (a Lua table: `value.settings` holds the same field names as `crs:`), photos that carry their edits in XMP ("DNG presets" from mobile apps; their crop, geometry and custom white balance are left out) and `.zip` bundles of any of these. Local adjustment (brush) presets — Lightroom Classic's `.lrtemplate` with `type = "LocalizedAdjustmentPreset"`, Camera Raw's local-correction `.xmp`, our `.lceffect`, also inside zips — become mask effects (`mask.effects`) instead (see *Local adjustment presets* below); the result lists them under `effects`, and divider presets under `effectDividers`. Presets in a folder (or a folder inside a zip) go to a group named after it, unless the file names its own group. The result lists, per preset, the settings that couldn't be carried over (`unmapped`, e.g. `CameraProfile`, a profile named by `Look` that isn't imported, local masks), and the app's toast names them; fields that only describe the preset or the photo (`Cluster`, `SortName`, `Description`, `SupportsAmount2`, `RequiresRGBTables`, `CropConstrainToWarp`, `OverrideLookVignette`, `AsShotTemperature` / `AsShotTint`, empty `PointColors` slots) aren't listed. Older (process version 2010) fields — `Exposure`, `Contrast`, `FillLight`, `HighlightRecovery`, `Shadows`, `Brightness`, `Clarity` — are approximated with today's sliders when the preset's process version is older than 2012 (6.6), or, without one, when it has no 2012-era fields. The older `ToneCurve` is read when the preset has no `ToneCurvePV2012`, as for photos (see the curve rows above). Dropping preset files on the window imports them too. In the app: File ▸ Import Presets…, or Presets panel ▸ ⋯ ▸ Import Presets…. A preset that's already there (same name, group and settings) is skipped. If an id clashes, the import gets a fresh `user.*` id, and built-in presets are never replaced. |
| XMP presets | Read with the `crs:` table above, with `crs:Name` as the name (falling back to the file name) and `crs:Group` as the group (falling back to "Imported Presets"). Only the fields the preset sets are included, so applying it leaves everything else alone and the Amount slider scales it like any other preset. We only read XMP presets; we don't write them. |

LightCraft ships no third-party presets. Its built-in presets are its own values (`crates/engine/src/presets.rs`).

## Luminar looks (`.lmp`, `.mplumpack`)

`preset.import` (and drag & drop, File ▸ Import Profiles & Presets…) also reads Luminar looks: an `.lmp` file is an
XML property list of adjustment layers (each with effects and named sliders, mostly on a −100..100 scale); newer looks
may be a bundle folder `Name.lmp/Contents/preset.lmp`. An `.mplumpack` collection is a zip of `.lmp` files whose
`PresetsInfo.plist` names the group (`GroupName`); the pack's file name is the fallback. Looks get their own name
(`Name`) or their file / bundle name. The sliders with a clear counterpart are carried over; everything else (AI tools,
Orton, glow, LUT layers, colour balance…) is listed in `unmapped` as `Tool.Slider` (e.g. `OrtonFilter.Amount`).
Disabled layers are ignored, layer opacity scales the sliders (and fades curves toward a straight line), and layers
with a blend mode other than Normal or with a mask are reported, not applied. Binary property lists are not read.

| Luminar tool.slider | Ours |
|---|---|
| Develop / Light / Exposure `Exposure` (±100) | `light.exposure` (±4 EV — the scale is our reading, not documented) |
| `Contrast`, `Highlights`, `Shadows`, `Whites`, `Blacks` | `light.*` (same scale) |
| `Temperature`, `Tint` (relative) | relative `Temperature` keeps our mired-shift scale (0.8 mired per step around 6500 K, +20 → about 7250 K), not the 100 K per step of `crs:IncrementalTemperature`; `Tint` as `IncrementalTint`; values above 1000 as Kelvin |
| `Saturation`, `Vibrance` | `color.saturation`, `color.vibrance` |
| Clarity `Clarity`, Structure / AI Structure `Amount` | `effects.clarity` (summed) |
| Dehaze `Amount` | `effects.dehaze` |
| HSL (`MIPLChannelsEffect`) `h`/`s`/`l` + Red…Magenta | `mixer.<band>.hue / sat / lum` |
| Curves `RGB` / `Red` / `Green` / `Blue` (x, y points in 0..1) | `curve.master / red / green / blue` |
| Vignette `Amount`, `Vignette Size` | `vignette.amount`, `vignette.midpoint` |
| Grain `Amount` | `grain.amount` |

## Profiles: 3D LUTs (`.cube`)

`profile.import {paths}` (File ▸ Import Profiles & Presets…, drag & drop) reads `.cube` 3D LUTs — single files,
folders or `.zip` bundles — as creative profiles: they appear in the profile browser under their folder's (or zip's)
name and take the Amount slider (0–200 %) like the built-in looks. The LUT is applied to the finished, display-encoded
colour (trilinear; `DOMAIN_MIN` / `DOMAIN_MAX` honoured; 1D LUTs are not supported). A `.cube` file doesn't say which
colour space it is for, so every one is read as sRGB: for another output space, or a display with a colour profile, it
is resampled as a colour table is (below), and the photo keeps its look. The resampling grid has 64 cells across 0–1,
so a LUT is looked up in sRGB for each pixel instead when the grid can't hold it: a point of the LUT inside 0–1 falls
between the grid's (33, 17 and 65 points over 0–1 fit; 32 points, or a `DOMAIN_MIN` / `DOMAIN_MAX` bound off the grid,
don't), its cells are narrower than the grid's, a value lies outside 0–1, or a value changes more than four times as
fast as its input. So is any LUT at an Amount above 100 % or below a millionth. A colour outside sRGB gets what its sRGB
render does, plus the part outside as far as the LUT keeps that colour. A library on disk keeps a copy of each file in
its `Profiles/` folder.

## Profiles written as XMP (`PresetType="Look"`)

Try [Balanced Color](examples/balanced-color.xmp) to see how a profile works without a colour table.
Save the XMP file, choose **File → Import Profiles & Presets…**, then open the profile browser in **Edit**
and select **Creative → Balanced Color**. Try a photo with bright colours and deep shadows.

At **Amount 100%**, the profile lowers Saturation by 10 and Highlights by 8, raises Vibrance by 8 and
Shadows by 6, and adds 4 to Contrast. It leaves white balance and your slider positions alone. Set Amount
to 50% to halve the adjustments or 200% to double them, up to each slider's limits. At 0% you get the
same rendering as **Color** with your edits intact. To return to a different previous profile, select it again.

A third-party creative profile is an XMP file with `crs:PresetType="Look"`. Both `profile.import` and `preset.import`
(single files, folders and `.zip` packs, which mix presets and profiles) make it an imported profile, never a preset:
its name (`crs:Name`, else the file name), group (`crs:Group`, else `crs:Cluster`, else the folder, named as both commands
name a folder's presets' group), `UUID` and `SupportsAmount` are kept (characters XML can't hold are dropped from the
name, group and UUID, which photos' sidecars carry; a profile file larger than 64 MB, a zip's entry too, is refused as
its file's failure, since the library couldn't read its copy back) with its develop settings (mapped like a preset's), which apply on top of the photo's sliders in proportion to the
profile's Amount (0–200 %; only a profile with `SupportsAmount="False"` applies fully, whatever the Amount: one
that doesn't state it scales with it), like the built-in looks: sliders move by
the profile's difference from their defaults, a black-and-white profile turns the photo black and white, and its point
curves apply when the photo has none of its own, and its post-crop vignette keeps its style (the default style too,
when the file states it). White balance, crop,
geometry and process version in such a file are ignored; other settings a look can't apply (Point Color, masks, lens
corrections…) are listed in the import row's `unmapped` and named in the app's toast.

Its colour table (`crs:RGBTable` naming a `crs:Table_<id>` field) is read and applied
(`crates/pipeline/src/color_table.rs`; the layout below was worked out from test profiles built from our own synthetic
tables):

- the text is base-85 (5 characters → 4 bytes; alphabet `0-9 a-z A-Z` then ``.-:+=^!/*?`'|()[]{}@%$#``; the first
  character of a group is the least significant digit, the 32-bit value little-endian; a last group of k characters
  gives k − 1 bytes; whitespace skipped), holding a `u32` length and a zlib stream of that many bytes;
- that holds a header `1, 1, 3, N` (N points per axis, 2–64), N³ entries of three `u16` (red index slowest, blue
  fastest), each the output minus the grid point's identity value `round(i · 65535 / (N − 1))` modulo 2¹⁶, then the
  table's space: primaries (sRGB, AdobeRGB-compatible (1998) primaries, ProPhoto/ROMM, Display P3, Rec.2020), tone
  curve (sRGB, gamma 1.8, gamma 563/256, and for Rec.2020 the BT.709/BT.2020 curve, which is an **assumption**: no test
  profile pinned it down), gamut handling (clip / extend) and the least and greatest Amount (fractions; 1 and 1 lock
  the profile at 100 %).

The table maps colour encoded in its space to encoded colour in the same space. It applies where a `.cube` LUT
profile does, at the end of the per-pixel stage: for each render it is resampled into a LUT over the output encoding
(through linear Rec.2020, Bradford-adapted to D50 for ProPhoto), so previews, exports in any output space and the GPU
renderer share it. The Amount blends between the colour and the table's result *in the table's encoding*, held to the
file's range (and the slider's 0–200 %); a profile with `SupportsAmount="False"` applies it fully. *Clip* clamps the
table's input and result to 0–1 of its space; *extend* looks up the clamped colour and carries the part outside 0–1
over unchanged (also when rendering in HDR: a *clip* table clips only what falls outside its own space — a colour
above SDR white of the output that its space still holds, such as an sRGB red of 1.2 through a Rec.2020 table, keeps
its headroom, the table being resampled over as much of the output encoding as its space reaches, up to the render's
peak and below 0 (a colour of a wider space than the output's, such as a saturated Rec.2020 colour in sRGB, has
negative output components, and reaches the table as it is), on an SDR render's grid from 0 to SDR white and coarser
ones beyond it, so a colour in SDR range comes out the same in an HDR render as in an SDR one — while an *extend* table carries the part above SDR white over; a profile marked `SupportsHighDynamicRange="False"` never
clips the headroom, whatever its table's rule). The import row says `colorTable: "supported"` — with
`curveAssumed: true` and the note "its colour table applies with an assumed tone curve (Rec. 2020's)" for a
Rec.2020-curve table; a table that can't be used (damaged, or with a value not listed above) leaves the profile with
its settings, the row says `colorTable: "notSupported"`, `tableError` (the reason) and the note "its colour table
can't be used: <reason>" (`"missing"` when the file names a table it doesn't hold). `profiles.list` and
`profiles.menu` items carry the same fields and `note`; the app's profile browser puts the note in the tile's
accessible description and its hover text, and marks the tile with a warning only when the profile loses something
(`notSupported`, `missing`, `unreadable`; not for an assumed curve or a camera restriction), and the import toast builds its sentence from the state and the reason. The table isn't saved
in the preferences: it is read again from the library's copy of the file when the library opens (lists saved before
tables were read, which say `notSupported` of every table, pick them up that way). A copy that can't be read then (an
offline volume, permissions) gives `colorTable: "unreadable"` — not `notSupported`: nothing is judged about the
table — with the note "its colour table can't be read now: <reason>", and a notice once when the library opens; the
profile renders without its table, and a later open that can read the copy decodes it again. A library that isn't
stored on disk (browser storage) keeps no copy at all: once reopened, its profiles with a table say `unreadable`, with
the reason that the library keeps no copy of the file, and are imported again to use the table.

Tables are kept small in memory: a profile keeps only its table's text and facts. Reading a table (an import, a library
opening) checks its layout — stated length, header, grid size, the data ending where the grid says, the facts after it
— without decoding its values; the first render that needs them decodes them. Should that fail, the profile renders
without its table and its rows say `notSupported` with the reason, once, without decoding again for every render. The
cache is keyed by each table's whole text (never by a hash of it), and a table's fingerprint is a 128-bit digest. The
decoded table, and what renders
bake from it (its values resampled for an output space at an Amount), live in one cache shared by all tables and
bounded by bytes (96 MB), least recently used first out, so a library with many profiles holds only the tables in
use; a table that left the cache is decoded again when a render needs it. Nothing is computed under the cache's lock:
bakes on several threads never wait on one another. On the web, a render worker gets the job's snapshot of its
profile with the job (content and fingerprint; a worker keeps the last few profiles it was sent, so a large table
crosses once), so a worker's render and the main thread's inline one are the same pixels under the same keys.
The same profile imported again (same `UUID`, else same name and group) keeps its id and is replaced in place — name,
group, settings, colour table and the library's copy of the file are the new file's — and reported as `existing`, so a
pack given to both commands is imported once. A batch holding two versions of one profile keeps the last one read, in a
dry run (`preset.import`'s `dryRun`: `profile.import` has none) as in the import: one profile row, describing that
version, and the pack's presets resolve against it. A version without
a UUID is the profile with its name and group and keeps that profile's UUID, so presets naming it by its UUID still
find it. One without a UUID whose name and group two profiles with different UUIDs share (in the library or the
batch) could be either: a file is left out (`[file, "not imported: …"]`), and a profile of the library is replaced by
neither file (each is added). The files a batch takes for one profile are decided together: the version kept (the
last one read) takes the profile's UUID and replaces the profile of the library its files replace; when they replace
two (one by its UUID, another by its name) it replaces the one with its UUID, and when neither has it, none of them
is imported (`[file, "not imported: …"]`). Which profiles the library a batch leaves holds (by their UUIDs), and which
profile of the library each replaces, is therefore the same in any order of its files, no two of its profiles share a
UUID, and no profile with a UUID is lost to a namesake. Which version is kept does follow the order (the last one
read), and with it the profile's name and group, and the id of a profile the batch adds (minted from them). Importing the files one at a time can give other profiles, as each file then meets the
library the files before it left: a profile of the library without a UUID that two files with different UUIDs both
match by name and group is replaced by the first one imported (a batch replaces it with neither), and a file without
a UUID imported before the version that renames its profile to its name is added on its own (a batch takes it for
that profile).
Every file read has one row: each file a later one stands in for is listed in `skipped` (`profile.import`) or
`lookProfilesSkipped` (`preset.import`) as `[file, "replaced by <file>"]`; when that file then can't be imported
(its copy can't be written), nothing replaced it, and the row says `[file, "not imported: the file that replaces it
(<file>) couldn't be imported"]`. A dry run (`preset.import {dryRun: true}`; `profile.import` has no dry run) reports
(and resolves the pack's presets against) the profile as it would be, changing nothing. The declared type wins: a file typed `Look` is a profile even when it also carries top-level
`crs:Local…` fields (it never becomes a mask effect), and a file typed anything but `Local` is never a local
adjustment preset. An XMP file in a folder or zip that can't be read is listed in `failed` (preset XMP files there are
passed over), and each damaged entry of a zip is listed in `failed` (as `zip/entry`) next to the presets, profiles and
mask effects the zip gave, even when the rest of it could be read (`profile.import` lists a zip with an entry that
can't be unpacked once, under the zip's name). A file whose copy in `Profiles/` can't be written (disk full, no
access, or the folder itself can't be made) is listed in `failed` under its file name, for `.cube`, XMP and `.dcp`
files alike; the rest of the batch is imported and saved. Every copy is a new file renamed into place. Every imported profile's id (`.cube`, XMP
or `.dcp`) is minted by one rule: a slug of at most 96 bytes, then `-2`, `-3`… to keep it unique, of the profile's
group and name (`.cube` and XMP) or of its camera model and file name (`.dcp`: profiles with the same name stay apart),
so any title gives an id that names its copy. A copy whose name Windows keeps for a device (`con`, `prn`, `aux`,
`nul`, `com1`–`com9`, `lpt1`–`lpt9`, also before a `.`; e.g. `NUL.dcp` from a camera model with no ASCII letters)
gets a `_` after it (`nul_.dcp`), a name no other id's copy has. When the library opens, a saved id of another shape than the app ever
minted (a prefs file edited by hand: `lut:../x`, `lut:My LUT`) is left out with a note; a long id saved by an earlier
version (whose slugs had no cap) loads as it is, and a new copy for it is named by the start of its slug and a hash of
the id. A copy is never written through an id.

`crs:CameraModelRestriction` names the camera a profile is made for: the profile is then offered (`profiles.menu`, the
app's profile dropdown and browser, their Favorites and Recent too — the favourite itself is kept) only while the photo
is from that camera (the catalog's camera name, case and spacing ignored; a restriction without the maker is the
photo's model exactly, after the maker the photo records: `S1` is not the `Testmaker Mini S1`; for a photo added before
the maker was recorded, which words are the maker's isn't known and is never guessed, so the restriction is the end of
the name: `Nikon Z 8` is the `NIKON CORPORATION NIKON Z 8`), or from a camera that isn't
recorded: a camera that isn't known is not another camera, so a photo without one (an offline catalog record, a file
whose metadata names no camera) keeps, renders and is offered the profile rather than losing it. A request that names it
for one photo from another camera (`develop.profile`, Apply Settings JSON `develop.merge`) is refused with a message
naming the camera: the caller asked for exactly that profile there, and success would be untrue. Everything that
carries settings onto photos — Auto Sync, Sync Settings, Paste, Paste from Previous, `preset.apply`, importing with a
preset or a default preset, and reading a sidecar — carries it only to photos from that camera: the others keep their
own profile and Amount (also when the edit carried only the Amount; the raw's own local tone mapping switch is not the
profile's and is carried) and take the rest of the edit, in the same undo step (a photo that keeping its own profile leaves
as it was gets no History entry, and an edit that so changes no photo makes no undo step; a carry no camera rule touched
is recorded as asked, a repeat paste of the photo's own settings included), since refusing would hold back the rest of the edit from every photo. The decision is
whether the carried profile fits the photo, made in one place for all of them; the command's result (and the import's
report, a catalog import's too) counts those photos as `keptOwnProfile` and the app says so, in one wording: in a toast,
the file import's summary, or the catalog import's result window. A photo from another camera that names
it anyway (settings written by an earlier version, or a profile imported again made for another camera, which an edit
leaves as it is) renders without it; the import row and `profiles.list` carry
`cameraModel` and the row's note says so. `crs:SupportsHighDynamicRange="False"` marks a profile made for standard
dynamic range: in an HDR render it shapes the range up to SDR white and never clips the headroom above it away (its
settings are slider offsets, which work in HDR as in SDR; a darkening post-crop vignette darkens the part up to SDR
white and leaves the excess above it). `SupportsNormalDynamicRange`, `SupportsColor` and
`SupportsMonochrome` are informational: a profile applies the same way to colour and black-and-white photos.

A session keeps its own catalogue of what its imported profiles render with (a `.cube` LUT, or a look with its colour
table or without one, never a mix under one id), built anew from the library's list when a library opens; there is no process-wide registry, so two
sessions (or two libraries) giving one id to different profiles never see each other's. A render or export job takes a
snapshot of that catalogue when it is built and renders from it: a library opened, or a profile deleted or imported
again, while an export is under way changes neither the frames still to render nor their cache keys. What a profile
renders with (settings and colour table) is fingerprinted from the same snapshot, and the fingerprint is part of every render, view and thumbnail
cache key: a profile replaced with other content renders afresh, one imported again unchanged keeps its cached
renders.

A photo whose profile is one read from XMP writes the profile's reference into its sidecar as `crs:Look` (name,
group, `UUID`, amount as a fraction — the fields presets name a profile with), so the other app and LightCraft's own
import find the profile again. The reference stands beside LightCraft's develop settings (`lc:settings`), so it is
LightCraft's whenever a save writes them: written when the photo's profile has one, removed when it hasn't (a photo
switched to another profile leaves no stale reference behind, also none another app wrote); only a packet without
LightCraft's develop settings leaves another app's `crs:Look` as it is, and so does a save of a photo whose profile is
an imported one this library doesn't have (the reference is then all that names it: it stays until the profile is
imported or the photo is given another profile). Read back (import, Read Metadata from File,
Synchronize Folder), the reference is resolved against this library's imported profiles by UUID first, then name and
group, like a preset's (a reference naming a UUID never binds by name to a profile with another UUID), and wins over
the imported-profile id in `lc:settings`, which is only unique within the library that wrote it. A reference that finds
no profile here gives the photo an id no import can give (the settings' id may be another profile's here, or be given
to one imported later): the photo renders without a profile until the named one is imported and the sidecar read
again, and a save keeps the reference.
`preset.import` lists these profiles under
`lookProfiles`, and imports them before resolving the pack's presets. A library on disk keeps a copy of each file in
`Profiles/`, and the list (with the settings) in its preferences.

## Profiles: camera profiles (`.dcp`)

The same command (and File ▸ Import Profiles & Presets…, drag & drop) reads DNG Camera Profiles — the user's own `.dcp`
files, e.g. made with a colour-checker tool — as camera profiles (`dcp:<camera>-<file>` ids, listed by `profiles.camera`).
The nearest non-generic folder in the import names the group. Generic folders such as `CameraProfiles` and `CameraRaw`
are skipped. Single files start in *Camera Profiles*, which is also the fallback for profiles with only generic folders.
For grouping, a folder path ending in `.` or `..` uses the name of the folder it resolves to. Folder scans skip the
open library's managed data folders, including its `Profiles/` copies. When `profile.import` encounters identical
camera profiles in one batch, it reports one row per profile ID with the final group. The row has `existing: true`
when the profile was already imported before the batch.
Read per DNG specification chapter 6 (`crates/raw/src/dcp.rs`): `ProfileName`,
`UniqueCameraModel`, `CalibrationIlluminant1/2`, `ColorMatrix1/2`, `ForwardMatrix1/2`, `ProfileHueSatMap*`,
`ProfileLookTable*`, `ProfileToneCurve` and `BaselineExposureOffset`. Choosing one (`develop.profile {id}`) replaces a raw
file's colour model when it is decoded — the file's own white balance, analog balance and baseline exposure stay, and a
profile without a `ProfileToneCurve` (most chart-made ones) keeps the photo's own contrast: the DNG's tone curve, else the
tone of the look fitted to its camera JPEG — so the
photo's source is decoded again when its profile changes; rendered (non-raw) photos ignore it. Smart previews and the
web build's render worker keep the file's own colour. A library on disk keeps a copy of each file in `Profiles/`;
`profile.deleteCamera` (or `profile.deleteImported`) removes one. No profile ships with LightCraft, and the repository
holds none: tests build theirs in memory (`lightcraft_raw::dcp::write_dcp`).

On Unix, a backslash in a folder name is preserved in the camera profile group. An imported LUT can join a named
camera profile group through **Move to Group** in the profile browser.
