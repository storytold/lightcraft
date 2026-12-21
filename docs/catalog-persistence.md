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
  go on being appended to the library as it is, so that they can be saved at all where there is no room for a copy of
  its files. (If the session ends without that snapshot, the next open keeps the log as it is then, which holds
  those changes, and tells so; the files kept earlier stay beside it.)
- A library whose log was damaged is upgraded like any other. The upgrade notice names its kept snapshot and its kept
  log, `catalog.log.damaged-<seq>` with a suffix such as `-2` if needed. The snapshot alone omits the changes held in
  that log. If the snapshot can't be kept, the library is refused and left as it was. If the damaged log can't be
  replaced after the upgrade was written, the library is refused. It is also refused if the snapshot can't be read
  back after a failed write to determine whether the upgrade was written. In both cases the error names the kept
  damaged log and its matching snapshot if one was kept. Appending to the damaged log would put new changes after
  the damage, where the next open would miss them.
- Windows needs reliable file identities and hard-link support to create recovery files. When retrying with a matching
  damaged log already kept, LightCraft needs write access to flush that copy. It leaves the bytes unchanged. Before
  retrying, check the file's permissions if access is denied, and close any program blocking access to it.
- If the desktop app can't safely keep recovery files on the current volume, close LightCraft and copy the entire
  library folder to a local NTFS drive on Windows. On Linux, Android and Apple platforms, use storage with reliable
  file identities and support for hard links or exclusive rename. All other desktop platforms require reliable file
  identities and hard-link support. Keep the original library and retry by opening the copy.
- When keeping a damaged log, the desktop app uses a hidden `.lightcraft-<pid>-<counter>.tmp` staging file. An exclusive
  rename consumes it. Where the app uses a hard link, the staging name remains a second name for the kept log. A failed
  or interrupted attempt can also leave a staging file, which may be incomplete. LightCraft leaves these names alone
  because an entry at a staging name may have been replaced. With LightCraft closed and the original or reported
  recovery files secured, move any leftover staging files aside without editing them.
- Nothing removes the kept files. They are as large as the library was; LightCraft says so once when it has upgraded
  a library (and `library.info` lists it under `settingsWarnings`). Delete them once the older version is no longer
  wanted. The browser build keeps damaged logs but no rollback snapshots.

**To go back**, record the exact filenames in the upgrade notice before closing LightCraft. If the refusal names both
files, record them before retrying, since a retry can repair the log without reporting the earlier upgrade. A damaged
log and its snapshot can have different suffixes. Several logs can share a change number, so use the name shown for
this upgrade. A library that had a snapshot requires that kept snapshot to go back.

With LightCraft closed, move the current `catalog.snap` and `catalog.log` aside. Rename the kept snapshot to
`catalog.snap` and the kept log to `catalog.log`. If the original library had only one file, restore it and leave the
other name unused.
The older version reads a damaged log up to the damage. It opens the library as it was at upgrade time or, for a
deferred upgrade, when the session began. Later changes remain in the files you moved aside.
