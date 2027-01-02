# Catalog persistence

The catalog is two files in the library folder (`crates/catalog/src/journal.rs`): `catalog.snap`, a JSON snapshot of
the whole catalog, and `catalog.log`, one JSON line per change made since. Every change is handed to the log before
its command returns; natively the log's own thread writes and fsyncs it right after, so appending a change never waits for the
drive (a write that fails is held and retried, and switching the library or quitting waits for it). `library.compact` does
wait: it writes and syncs its snapshot before it returns, and the first snapshot after a deferred upgrade copies the files
it keeps before that. Now and then the log is compacted into a new snapshot, natively on a worker thread, which copies
those files too; the log's own thread then replaces the log with what was changed since. Native compaction attempts to
flush the library directory after each rename. On Unix, it falls back to plain `fsync` if the full directory flush is
unsupported. This page covers when the log is compacted, what it costs, what a record in those files states, and what
happens to a library's files when a newer version opens it.

## When the log is compacted

A snapshot rewrites the whole catalog, so its cost grows with the library. `SnapshotPolicy`:

| When | Rule |
|---|---|
| While working | The log is long (2000 records or 16 MB) **and** has grown to a quarter of the snapshot's size; or it has reached 256 MB. |
| On quit, snapshot up to 64 MB | Whatever log there is. |
| On quit, larger snapshot | Only when the log is long (2000 records or 16 MB). |

Before, the log was compacted every 2000 records or 16 MB, and on every quit. For a small library nothing changes. For
a large one, saving follows what changed and not the library's size, and after a quit the log is still never longer
than 2000 records or 16 MB, so what a damaged record in it can cost is what it was. A session that ends without a quit
(a crash, a power cut) leaves the log as long as it had grown, up to the larger of 2000 records (16 MB) and a quarter of the snapshot, and at
most 256 MB; a damaged record in it costs the records after it, which are kept as `catalog.log.damaged-<seq>`. The one
exception is a compaction that fails (a full disk, a share that can't be reached): the next attempt waits for another
2000 records, so the log can pass the 256 MB while writes keep failing.

Writing a few times the final snapshot during an import holds up to a snapshot of 1 GB (four times the 256 MB cap).
Beyond it the cap is what makes a log due, and the snapshot is rewritten once per 256 MB of log.

In the browser (`Store::appends_in_place` is `false`) an append is not an append: IndexedDB reads the file's value and puts
it back whole, and OPFS copies the file it extends, so every save costs the log's length. There the log is compacted by
its length alone, as before (2000 records or 16 MB), whatever the snapshot's size.

When replay leaves virtual copies whose original is missing, LightCraft promotes the oldest surviving copy and
repoints the others after the complete log. It publishes the repair to the session when the snapshot is written.
If an optional format upgrade or copy repair cannot be written and the previous snapshot is still in place,
compatible edits can still be appended while the repair waits for a later snapshot. A compaction that retries the
repair waits for the snapshot so subsequent edits use the saved copy relationships. Undo and Redo that restore
copies from before the repair use the promoted original and preserve the restored copies' names.

`Journal::snapshot`, `snapshot_with_unlogged`, and `snapshot_in_background` accept a shared catalog reference
and decline pending repairs before writing. Use `snapshot_mut`, `snapshot_with_unlogged_mut`, or
`snapshot_in_background_mut` to install a pending repair in the live catalog once the snapshot is written.

## Measurements

`cargo run --release -p lightcraft-catalog --example persist_bench -- <scratch dir> <photos…>`, on an Apple M1 Max
(internal SSD), 2026-10-23, with the machine busy. "Before" is the same benchmark with the old rule (`SnapshotPolicy`
set to compact every 2000 records or 16 MB, and on every quit). The library is 90 % Local browse records of raws on
their import defaults and 10 % library photos with one edit and one history step; a record is 3.7 kB.

### Importing (one change per photo, compacting whenever it is due)

| Photos | Compactions before | Snapshots written before | Time before | Compactions after | Snapshots written after | Time after |
|---|---|---|---|---|---|---|
| 10,000 | 5 | 0.11 GB | 1.7 s | 5 | 0.11 GB | 1.9 s |
| 100,000 | 50 | 9.4 GB | 38.1 s | 15 | 2.1 GB | 16.7 s |

Before, the snapshots written grow with the square of the library (25 times the final snapshot at 100,000 photos);
after, they stay at about 6 times the final snapshot. Appending one change took 4.5 to 5.0 ms (median, with its fsync)
in every run, and the time the caller was blocked by a background compaction stayed at 10 to 25 ms.

**What this does not change.** The whole catalog is still held in memory and still written as one file; a compaction
still takes as long as the snapshot is large (1.5 s on a worker thread at 100,000 photos).

## The stored form

From catalog format 39 on, a photo's record states only what was set (`crates/catalog/src/stored.rs`):

- fields of the photo and of its metadata that are empty, zero or unset are left out;
- develop settings (the photo's, and those of its history steps, versions and import look) are stored as their
  difference from the defaults: `{}` for unedited settings on the first rendering process. New settings are on the
  latest process, which is stated.

A snapshot keeps each AI mask's grid once: the masks refer to a table of grids in the snapshot (#2154), however many
photos, history steps and versions hold the same one. A difference from the defaults can't be read back through such a
reference, so settings that hold such a mask are written whole in a snapshot; the log's records state them as a
difference, with the grid inline.

Reading needs nothing of its own: a missing field reads as its default, so libraries of formats up to 38, which hold
whole records, load as they are and are rewritten in the current format when first opened. Builds before format 39 refuse a
format 39 library. `catalog.query` and the other commands still return every field. That public form of a photo is
also what a Local record's fingerprint and the preview-cache key are made from, so neither changed.

**Whole records.** A library that can't be upgraded at open (a full disk, a folder that can't be written to) still
opens and stays in its old format, and a new library whose first `catalog.snap` can't be written opens too. Until a
snapshot is written, their log gets whole records, as earlier formats wrote them, so nothing is left out that the
files don't state and earlier versions can still read what was added (except where the rules below log a change under
a tag they refuse). The same goes for a format 39 library whose `"defaults"` lack a setting this version has (next
section) while they can't be restated. The exception is a library that must be rewritten before it is used, which is
refused until that can be written: one holding settings or sensor promotion history its old format doesn't protect,
one with a damaged log, or one that states other develop defaults than this version's.

Three rules keep what is left out safe:

- **A value is left out only where that reads back the same.** Which values that holds for is worked out from the
  types themselves on first use, not from a list: not the rendering process (a missing process means the first one),
  and not single fields of a value that is read all or nothing (the crop rectangle).
- **Every difference is read back and compared before it is written.** Settings that would not survive are stored
  whole.
- **The library says what a missing value reads as.** See the next section.

## What a missing value reads as

A record may leave a develop setting out (the photo's, and those of its history steps, versions and import look); a
missing field reads as its default. A default that changed in the code would then change every photo relying on it,
so the library says what its missing values read as:

- From format 34 on, `catalog.snap` states them (`"defaults"`: the settings of a record with nothing stated, a few
  kB once per library), and that covers the log beside it. Every setting is stated, also those whose own JSON is
  left out at their default (for example the white balance scale, the HDR section, the camera's local tone,
  Denoise on or off, Convert Negative, the infrared look and the channel mixer). The rendering process is not
  stated, since a record without one is on the first process in every build. Nor are the entries of lists inside the
  settings (masks, spots): their missing values read as the default of the entry's own type.
- Only what a build could have stated is read from `"defaults"`, since a record that leaves a value out takes a copy
  of it. A key this build's settings don't have, a list with entries, a section that is not an object, and a
  `"defaults"` that is not an object state nothing. A library whose statement still differs and is more than twice the
  size of this build's is refused as corrupt, and left as it is.
- Versions that read only older formats refuse such a library. Its files from before the upgrade are kept, as for
  any other upgrade (see [Going back to an older version](#going-back-to-an-older-version)).
- A build with the same defaults reads the records as they are, at no cost, and so does one that lacks settings the
  library knows (it would not read them whatever it read them over).
- A build that has settings the library never heard of reads them as its own default, then restates `"defaults"` with
  them before a compact record is appended (`LoadReport::defaults_added`; a library that states none is restated the
  same way). If that can't be written, the library still opens, and its records are whole until a snapshot (a
  compaction, or closing) succeeds. A crash at any point leaves the old files whole, or a header that states every
  setting before any compact record.
- A build whose defaults differ reads every record over the library's own, then rewrites the library with its own
  before anything is added to it (`LoadReport::other_defaults`). If that can't be written, the library is refused,
  and the next open reads it the same way: its files still state the library's own defaults, or the new snapshot was
  written but the log was not emptied, and the log's records are then skipped as stale.
- Snapshots before format 34 state none. They are read over the defaults of the build that reads them.

What a missing value reads as in the current build is also pinned by a test (`crates/catalog/src/develop_defaults.json`),
so a changed default is seen when it is made. The test does not cover the entries of lists inside the settings
(masks, spots). A setting that is removed or renamed needs a loader of its own.

## Going back to an older version

**Before upgrading**, close LightCraft and back up the library, including `prefs.json` if present.
That file holds filter presets separately from the catalog. A reader before format 29 can silently drop a
JPEG-only condition. A reader before format 21 can drop a missing-metadata condition. Saving preferences
in that version can erase the condition even if you later restore the newer catalog.

Opening an older library upgrades its catalog. Older versions then refuse to open it and leave it untouched.
The automatic upgrade copies cover the catalog snapshot and log only. Before upgrading, LightCraft keeps these
copies of the files beside the library, byte for byte:

- `catalog.snap.v<format>-<seq>` and `catalog.log.v<format>-<seq>`, where `<format>` is the format they are in and
  `<seq>` the number of the last change the library held when it was upgraded (or, where the upgrade was left for a
  later snapshot, when the library was opened; a library that had no log, or only a log, has only the one file). `Journal::open` reports their names (`LoadReport::kept`) and logs them.
  A file already there under such a name is never replaced or removed (a library restored from an older backup can reach
  the same format and change as a set kept before): if it holds other bytes, the new files are kept as `…-2` (then
  `-3`, and so on, up to 100 sets, after which the upgrade is refused) instead, both alike; if it holds the same bytes, it is the copy already.
- For an undamaged log, if the upgrade at open fails and the old format is still on disk, LightCraft removes
  only the copies that attempt created. Once the upgrade is written, the copies stay. Copies made by a later
  snapshot also stay even if that snapshot fails.
- A library whose files can't be kept, or whose upgrade can't be written (a full disk, a folder that can't be written
  to), is not upgraded: it opens as it is, and the next open tries again. If what is on
  disk after a failed write can't be read back to say whether the upgrade was written, the library is refused instead
  (its way back stays). A library left like that is upgraded by its next snapshot, during the session or when it is
  closed, and that snapshot keeps the files first too (and is not written when they can't be kept). When a snapshot
  during the session does that, LightCraft tells where the files are kept, as it does at open (a snapshot when the
  library is closed, or switched away from in Settings, has no one left to tell: the files are in the folder, named
  as above). The files kept are the library as it was when it opened (the snapshot, and the log up to where it ended
  then): what was changed since is in the files that replace them, not in the kept ones. (An earlier session of this
  version may have added changes while the library stayed in its old format: they are in the log it opened with, and
  an older version may refuse them.) Until then, changes
  go on being appended to the library as it is, in whole records, so that they can be saved at all where there is no
  room for a copy of its files. Changes carrying enabled infrared settings require a format 30 snapshot first. Changes carrying a
  country code require a format 32 snapshot first; when that snapshot can't be written, setting a code (typed, pasted
  or from a metadata preset, at import too) is refused, so that later changes still save. Changes carrying a mask's
  Grain, section eyes or Point Color require a format 33 snapshot first. History control IDs and export boundaries
  (format 40) don't wait: they are left out of the changes appended meanwhile (a step logged without a control ID is
  kept by Compress History), while the open library keeps them for the snapshot. Changes carrying a Lens Blur bokeh shape other
  than Circle don't wait for a format 35 snapshot: they are logged under a tag that older versions refuse. A folder made
  in LightCraft (format 41) doesn't wait either: its record is logged under such a tag. The same applies to empty or
  packed sidecar provenance records (format 45), so an older reader cannot treat one as a profile ID. The date a
  photo moved to Recently Deleted (format 36) doesn't wait either, and has no such tag: an older version replays the
  deletion and drops only the date, while a tag it refused would lock it out of the log after one deletion. Changes
  carrying a mask's Curve, Color Grading, Color Mixer adjustments or Whole Photo mask require a snapshot in format 38,
  42, 43 or 46, respectively. If an older snapshot or a replayed log record already contains enabled infrared settings,
  mask effects, mask Curves, mask grading, mask Color Mixer adjustments or Whole Photo masks, or the snapshot states
  other develop defaults than this version's, the library requires a successful upgrade to open. (If the
  session ends without that snapshot, the next open keeps the log as it is then, which holds those changes, and tells
  so; the files kept earlier stay beside it.)
- A library whose log was damaged is upgraded like any other. The upgrade notice names its kept snapshot and its kept
  log, `catalog.log.damaged-<seq>` with a suffix such as `-2` if needed. The snapshot alone omits the changes held in
  that log. If the library had a snapshot, LightCraft records the kept snapshot and damaged log in a text file,
  one filename per line, before replacing the active snapshot. If it cannot keep the snapshot or record the pair,
  the upgrade stops. Both copies stay even if the upgrade later fails. If the damaged log can't be replaced after
  the upgrade was written, the library is refused. It is also refused if the snapshot can't be read
  back after a failed write to determine whether the upgrade was written. In both cases the error names the kept
  damaged log and its matching snapshot if one was kept. Appending to the damaged log would put new changes after
  the damage, where the next open would miss them.
- Windows needs reliable file identities to create recovery files. On volumes without hard links (FAT32, exFAT), the
  app creates the kept file under its final name exclusively and copies the bytes into it, then syncs it and reads it
  back. When retrying with a matching damaged log already kept, LightCraft needs write access to flush that copy. It
  leaves the bytes unchanged. Before retrying, check the file's permissions if access is denied, and close any program
  blocking access to it.
- If the desktop app can't safely keep recovery files on the current volume, close LightCraft and copy the entire
  library folder to a local NTFS drive on Windows. On Linux, Android and Apple platforms, use storage with reliable
  file identities. All other desktop platforms require reliable file identities. Keep the original library and retry
  by opening the copy. A kept file is never replaced, and a name left by an interrupted write is never reused.
- When keeping a damaged log, the desktop app uses a hidden `.lightcraft-<pid>-<counter>.tmp` staging file. An exclusive
  rename consumes it. Where the app uses a hard link or the exclusive create described above, the staging name remains
  a second file holding the same bytes. A failed
  or interrupted attempt can also leave a staging file, which may be incomplete. LightCraft leaves these names alone
  because an entry at a staging name may have been replaced. With LightCraft closed and the original or reported
  recovery files secured, move any leftover staging files aside without editing them.
- Nothing removes the kept files. They are as large as the library was; LightCraft says so once when it has upgraded
  a library (and `library.info` lists it under `settingsWarnings`). Delete them once the older version is no longer
  wanted.

**To go back on desktop**, record the exact filenames in the upgrade notice before closing LightCraft. If the refusal
names both files, record them before retrying, since a retry can repair the log without reporting the earlier upgrade.
A damaged log and its snapshot can have different suffixes. Several logs can share a change number, so use the name
shown for this upgrade. If the app closed before showing the notice, look for a file such as
`catalog.snap.v6-4-2.with-catalog.log.damaged-4-3.txt`. It identifies the two files that belong together. A record
also survives a failed attempt, so it does not prove an upgrade finished. If several pairs are present and you
cannot identify the one you need, keep them all and do not guess from their suffixes.

1. With LightCraft closed, make an independent copy of the whole library folder, with no hard links to the original.
   Leave the original folder untouched. It holds your later changes, current preferences and all retained copies.
2. In the copy, move any current `catalog.snap`, `catalog.log` and `prefs.json` aside together. Move all copied `catalog.log.damaged-*`
   files to a new folder outside both libraries. An older build may overwrite `catalog.log.damaged-<seq>` when
   it repairs a log.
3. Copy the exact kept snapshot and log from the original folder into the library copy as `catalog.snap` and
   `catalog.log`. If the library had only one file before the upgrade, restore it and leave the other name unused.
4. Restore `prefs.json` in the library copy from the backup made before upgrading. If you have no such backup,
   leave it absent. The older build will start with default library preferences and no saved filter presets.
5. Open the copy with the older build. The catalog reflects the state at upgrade time or, for a deferred upgrade,
   when the session began. The older build replays a damaged log only up to the damage.

**To return to the newer version**, close the older build and open the original library in the newer build.
The newer snapshot, log and preferences are already together in the original folder. Changes made in the older
version stay in its separate copy.

Sidecars written since the upgrade can be newer than the library copy, and a sidecar saved in the older version
would put older positions over the newer ones, or remove them. Before going back, turn off writing XMP sidecars
automatically, and note, while the newer version still has the library open, which positions you removed and which
capture times you corrected since the upgrade, with those times; in the older version, read the metadata of the photos
you placed since from their files before you save it or turn automatic writing on again. (A position that was never
saved to a sidecar is only in the original library.) Reading metadata does not take a position away, and does not
replace a capture time the library already has: before saving or turning automatic writing on, remove again the
positions you removed since, and set again the capture times you corrected since.

## Damaged logs in the browser

The browser build keeps damaged logs but no rollback snapshots. To repair a damaged log, the page must hold the
library's Web Lock to prevent concurrent repairs in different tabs. This applies to both OPFS and
IndexedDB, even if an identical damaged log has already been kept. Without the lock, LightCraft refuses the repair
and leaves the stored catalog as it was.

At startup LightCraft checks at most 32 retained logs and reads up to 32 MiB in total. OPFS supplies file sizes.
IndexedDB stores the size with each new recovery copy in the same transaction. Older IndexedDB copies without a
size, unreadable copies and copies outside the budget keep their names without loading their contents. A retry
can keep another copy when it cannot compare the bytes. A failure to list the folder or read an active library
file still stops startup.

If saving fails on OPFS, leave the page open for the automatic retry. Closing it between file creation and commit
can leave an empty entry. A new page cannot prove it created that entry, so it reserves the name and tries the next
one. If all 100 names are occupied, repair stops with the damaged journal intact.

To retry, close other LightCraft tabs or windows for the site and reload the page in the same browser profile with
the same storage settings. If the browser cannot grant the lock, keep the library in storage until the lock is
available. Avoid `?reset` and clearing site data, which delete the stored library. See [browser storage](web.md#what-works).
