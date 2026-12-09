# Catalog persistence

The catalog is two files in the library folder (`crates/catalog/src/journal.rs`): `catalog.snap`, a JSON snapshot of
the whole catalog, and `catalog.log`, one JSON line per change made since. Every change is handed to the log before
its command returns; natively the log's own thread writes and fsyncs it right after, so appending a change never waits for the
drive (a write that fails is held and retried, and switching the library or quitting waits for it). `library.compact` does
wait: it writes and syncs its snapshot before it returns, and the first snapshot after a deferred upgrade copies the files
it keeps on the caller's thread. Now and then the log is
compacted into a new snapshot. This page covers what happens to a library's files when a newer version opens it.

## Going back to an older version

Opening a library saved in an older catalog format with a newer LightCraft rewrites it in that version's format, and
versions that don't know that format then refuse it (safely: they say so and change nothing). So that this is not a
one-way step, the upgrade first keeps the files the library was, byte for byte, beside it:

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
  its files. (If the session ends without that snapshot, the next open keeps the log as it is then, which holds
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

**To go back**, with LightCraft closed: move `catalog.snap` and `catalog.log` away, then rename each kept file that exists
to `catalog.snap` and `catalog.log` (a library that had no log, or only a log, kept only the one file: rename only that
one, and leave the other name unused). Where the log was damaged, the kept log is `catalog.log.damaged-<seq>`: it takes
the place of `catalog.log` like any kept log (the older version reads it up to the damage and handles it as it did
before), beside the kept snapshot when there is one. The older version opens the library as it was when it was upgraded (where the upgrade came
from a later snapshot: as it was when it was opened, so the changes made between that and the upgrade are not carried
back either); changes made since, in the newer version, are in the files that were moved away.

## A photo's content: its SHA-256

A photo's content is known by `sha256`: the SHA-256 of its original file's bytes, as 64 lowercase hex digits, which
any tool can compute (issue #5232). It says whether two photos, or a photo and a file, are the same content (import
duplicates, Find Missing Photos, Update Folder Location, Synchronize Folder, Reload from Disk, merge reuse), and
everything made from the file is named after it (`media::content_key`): cached thumbnails and renders, Smart
Previews, AI Denoise pictures, AI Defringe corrections.

`content_hash` is what came before: a 128-bit SipHash of the same bytes. A photo catalogued by an older version has
it, and what was made from its file is named after it. No new photo gets one. The rules while a library has both
kinds:

- **Names.** A photo that still has `content_hash` is named after it, whether or not it has a `sha256` too; a photo
  without one is named after its `sha256`. So nothing is made again for an old photo because of the upgrade.
- **Comparing.** Two contents are the same by `sha256` where both have one, else by `content_hash` where both have
  that, else not: the two kinds are never compared with each other.
- **Files that come in.** While any photo of the library is known by `content_hash` alone
  (`Catalog::on_older_hash`, a maintained count), a file read for an import, a scan or a reload has its older hash
  taken too, in the read that takes its SHA-256, so that it is matched with those photos. It is not stored for a
  new photo. Once no such photo is left, only the SHA-256 is computed. A library with originals that can never be
  read again stays in this mode; it costs the second hash on every incoming file (about 14 ms per 46 MB on an
  Apple M4 Pro, where SHA-256 alone takes about 24 ms).
- **A file whose content changed** (Reload from Disk, a relink to another file, Convert to DNG) gives its photo the
  new content's `sha256` and no `content_hash`.

### Upgrading a library made by an older version

Nothing is hashed, renamed or made again when the library opens. Its photos are upgraded one by one by a background
job at low priority (activity kind `contentHashes`; the app starts it once per library opening), and
`library.upgradeContentHashes {wait?, ids?}` does the same now and reports
`{upgraded, alreadyDone, skipped: [{id, reason}], remaining}`. `library.info` has the number of photos left as
`onOlderContentHash`. The command is File ▸ Upgrade Content Hashes in the app. Quitting does not ask about the job
(it loses nothing: `activity::GOES_ON_LATER`). Stopped with its ✕, it stays stopped on that computer, by an empty
file `sha256-upgrade-stopped.<computer name>` beside the catalog, until the command is run. Upgrading a photo
(`crates/engine/src/content_hashes.rs`):

1. Its file is read once, taking both hashes. The `sha256` is stored only when the SipHash and the size are the
   ones on record: a file edited since is another content, and the photo stays as it is (`changed`; it is listed in
   `sha256-skipped.bin` beside the catalog so it is not read at every opening, and Reload from Disk takes the new
   content). A file that is gone (`missing`), on a disk that isn't connected (`offline`), kept online only by a
   cloud client (`notLocal`) or unreadable is not opened or not used, and looked at again next time. A SHA-256 is
   never guessed.
2. `sha256` is recorded beside `content_hash` (`Op::SetHashes`) and the log is flushed to disk.
3. What the photo has gets the name made from the SHA-256 too, beside the old one: its Smart Preview a hard link (a
   copy on a disk without them), its AI Denoise picture and AI Defringe correction a copy whose header says the new
   key. Nothing is decoded or rendered.
4. `content_hash` is cleared (`Op::SetHashes`) and the log is flushed again. From here the photo is named after its
   `sha256`.
5. The old names are removed (unless another photo still on `content_hash` has the same content) and the photo's
   grid thumbnails in the disk cache are renamed.

Stopped anywhere, by a crash too, every name the catalog asks for exists: the old ones before step 4, the new ones
after it. A photo left with both hashes is taken up at step 3 by the next run without reading its file. What a crash
between 4 and 5 can cost is the old names of that batch left behind (disk space, until the caches are cleared) and
that batch's thumbnails, which are rendered when next shown. Not renamed, and made again when next wanted: full-size
view renders in the disk cache, AI Denoise pictures made with a model other than the one the photo's settings resolve
to now, and what is only held in memory (decoded sources, AI masks, a face scan in flight). The ops are bookkeeping:
no undo step and no sidecar write.

Both fields and `Op::SetHashes` came with catalog format 16. An older version refuses a format 16 library, so it
cannot drop `sha256` or see a photo without `content_hash`. Going back to the older version by putting the kept
`catalog.snap.v15-*` file back, as described above, opens the catalog as it was before the upgrade: its photos have
their `content_hash` again, but what was renamed for the photos upgraded since is not found under the old names, so
the older version makes their thumbnails, Smart Previews and AI results again as it needs them (the originals and
edits are untouched).
