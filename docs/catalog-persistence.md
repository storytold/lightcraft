# Catalog persistence

The catalog is two files in the library folder (`crates/catalog/src/journal.rs`): `catalog.snap`, a JSON snapshot of
the whole catalog, and `catalog.log`, one JSON line per change made since. Every change is handed to the log before
its command returns; natively the log's own thread writes and fsyncs it right after, so appending a change never waits for the
drive (a write that fails is held and retried, and switching the library or quitting waits for it). `library.compact` does
wait: it writes and syncs its snapshot before it returns, and the first snapshot after a deferred upgrade copies the files
it keeps on the caller's thread. Now and then the log is
compacted into a new snapshot. This page covers when the log is compacted, what it costs, and what happens to a library's files when a newer version opens it.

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
- The files kept at open stay unless the library is known to be in its old format still, because the upgrade at open
  did not happen (then the files that open wrote are removed again; a copy kept earlier stays): once the upgrade is written, nothing that fails
  after it takes them away. The files a later snapshot keeps (below) stay too, even if that snapshot then fails and
  the library is still in its old format.
- A library whose files can't be kept, or whose upgrade can't be written (a full disk, a folder that can't be written
  to), is not upgraded: it opens as it is, with no copy of this attempt left lying about, and the next open tries again. If what is on
  disk after a failed write can't be read back to say whether the upgrade was written, the library is refused instead
  (its way back stays). A library left like that is upgraded by its next snapshot, during the session or when it is
  closed, and that snapshot keeps the files first too (and is not written when they can't be kept). When a snapshot
  during the session does that, LightCraft tells where the files are kept, as it does at open (a snapshot when the
  library is closed, or switched away from in Settings, has no one left to tell: the files are in the folder, named
  as above). The files kept are the library as it was when it opened (the snapshot, and the log up to where it ended
  then): what was changed since is in the files that replace them, not in the kept ones. (An earlier session of this
  version may have added changes while the library stayed in its old format: they are in the log it opened with, and
  an older version may refuse them.) Until then, changes
  go on being appended to the library as it is, so that they can be saved at all where there is no room for a copy of
  its files. Changes carrying enabled infrared settings require a format 30 snapshot first. If an older snapshot or
  a replayed log record already contains enabled infrared settings, the library requires a successful upgrade to
  open. (If the session ends without that snapshot, the next open keeps the log as it is then, which holds
  those changes, and tells so; the files kept earlier stay beside it.)
- A library whose log was damaged is upgraded like any other. What it was is then its snapshot, kept under the name
  above, and its log, kept as `catalog.log.damaged-<seq>`: the snapshot alone is the library without the changes
  that log held. If the snapshot can't be kept, the library is refused and left as it was; if the damaged log can't
  be replaced after the upgrade was written, it is refused too, and its way back (the kept snapshot and
  `catalog.log.damaged-<seq>`) stays (changes made in it would be appended after the damage, where the next open
  would not read them).
- Nothing removes the kept files. They are as large as the library was; LightCraft says so once when it has upgraded
  a library (and `library.info` lists it under `settingsWarnings`). Delete them once the older version is no longer
  wanted. The browser build keeps none (it always runs the newest version).

**To go back**, close LightCraft. Move the current `catalog.snap`, `catalog.log` and `prefs.json`, where present,
to a separate folder together. Restore `prefs.json` from the backup made before upgrading. If you have no
such copy, leave it absent. The older version will start with default library preferences and no saved filter
presets. Keep the newer preferences out of the older library.

Rename each kept catalog file that exists
to `catalog.snap` and `catalog.log` (a library that had no log, or only a log, kept only the one file: rename only that
one, and leave the other name unused). Where the log was damaged, the kept log is `catalog.log.damaged-<seq>`: it takes
the place of `catalog.log` like any kept log (the older version reads it up to the damage and handles it as it did
before), beside the kept snapshot when there is one. The older version opens the library as it was when it was upgraded (where the upgrade came
from a later snapshot: as it was when it was opened, so the changes made between that and the upgrade are not carried
back either); changes made since, in the newer version, are in the files that were moved away.

**To return to the newer version**, close LightCraft and set aside all three current files again in a different
folder. Put back the newer snapshot, log and preferences together, leaving any missing file absent. Changes
made in the older version stay in its separate copy.

Sidecars written since the upgrade can be newer than the restored library, and a sidecar saved in the older
version would put older positions over the newer ones, or remove them. Before going back,
turn off writing XMP sidecars automatically, and note, while the newer version still has the library open, which
positions you removed and which capture times you corrected since the upgrade, with those times; in the older version, read the metadata of the photos you placed since from
their files before you save it or turn automatic writing on again. (A position that was never saved to a sidecar is only
in the files that were moved away.) Reading metadata does not take a position away, and does not replace a capture time
the library already has: before saving or turning automatic writing on, remove again the positions you removed since,
and set again the capture times you corrected since.
