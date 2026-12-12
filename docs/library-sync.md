# Library sync

Two copies of a library, edited apart (a laptop on a trip, the desktop at home), can exchange what changed and
come to the same photos and albums: by **changes files** carried by hand, or **directly over the local network**
between paired computers, with no server and nothing leaving the network. Both use the same merge (below).
Part of issue #880.

## Changes files

File ▸ **Export Changes…** writes what changed in this library to a `.lcchanges` file; File ▸ **Import
Changes…** in the other copy reads it. Carry the file however you like: a USB key, a shared folder, a message
to yourself. Agents use the commands:

| Command | Parameters | Result |
|---|---|---|
| `library.exportChanges` | `path`, `for?` | `{photos, albums, removed, full, leftOut, bytes, for, datedNow}` |
| `library.importChanges` | `path`, `preview?` | `{from, objects, created, updated, removed, unchanged, keptInHistory, skipped, failed, reasons, ahead, restored, complete, behind}` |
| `library.syncInfo` | — | `{enabled, replica, name, libraries: [{replica, name, last}]}` |

- A file holds **every change** by default, so any copy can read it. With `for` (a library from
  `library.syncInfo`, by replica id or name), it holds only what that library hasn't seen yet: it learns what
  that is from the last file it sent here.
- Reading a file is **one undo step**. Reading it again, or reading an older one, changes nothing more.
- `preview: true` says what reading the file would do and changes nothing.
- A file cut short or changed since it was written (its line count and CRC-32 don't match) is refused before
  anything of it is applied.
- The file is as private as the library: it holds the photos' metadata (places, people, keywords) and edits.
  It holds no image data.

A library carries no sync data until it first writes or reads a changes file. Until then nothing below
applies to it, and nothing is written.

## What travels

| Photos | Albums |
|---|---|
| a photo added, removed from the library, put in or taken out of Recently Deleted | an album or folder added, removed, renamed, moved, reordered |
| rating, flag, colour label, capture time | its cover, a smart album's rules |
| each metadata field, each keyword | each photo it holds |
| each develop setting (a list, such as the masks, counts as one) | |

What stays on each computer: where the files are, the History and its place, versions, culling scores, Local
records, stacks, the keyword list, label names, the Quick Collection. A smart album whose rules test other
albums doesn't travel yet (`leftOut` says so).

A photo added on the other side arrives pointing at the path its file had there: if the same file is at the
same place here (a shared drive mounted alike), it is found; otherwise it is missing like any photo whose
file moved, and Find Missing Photos relinks it. Images themselves don't travel in changes files.

## How the merge decides

- Every field of every photo and album carries when it last changed (a hybrid logical clock reading: wall-clock
  milliseconds and a counter, so later changes always read later) and where (the library's *replica*).
- Merging takes, field by field, the **newer** change. Two copies that have read each other's changes hold
  the same values, whatever order changes reached them in.
- A photo whose develop settings give way keeps the ones it had in its **History**, one step back ("Before
  Changes from …"), so nothing edited is lost.
- A photo removed in one copy leaves the other copies' libraries; **its file is never touched**. A removal
  also stops an older copy of the photo, read later, from bringing it back.
- The same photo added to both copies apart (the same file, by content hash and size) is recognised as one
  photo, not two.

Each photo and album also gets a global id, used only in changes files: photo numbers stay this library's
own, so the catalog, its format and its ids don't change.

## Where the data lives

`sync.json` (all of it) and `sync.log` (what changed since, a line per change, folded into `sync.json` from
time to time) sit beside the catalog. A library opened on another computer or from another folder (a copy)
takes a new replica, so a copy and its original never date changes under the same name. Changes made by a
LightCraft without sync, or anything sync didn't see happen, are caught up when changes are next exported or
imported: they are dated then (`datedNow`).

## Over the local network

Settings ▸ **Other Computers** pairs this computer with your others on the same network, then syncs the open
library with them: **Sync Now**, or automatically whenever both are on the network. Only what the library
**shares** travels (below); nothing does until an album is shared.

**What is shared.** An album's menu (or a folder's) has **Share with Other Computers**; agents use
`album.setShared` `{id, shared}` and `library.sharing`. Nothing is shared until it is shared here.

- A shared album travels with its photos; a shared folder with every album under it, albums made in it later
  too. The folders above a shared album travel to hold it, without the rest of what they hold.
- A photo is shared while a shared album holds it (a smart album's photos are worked out on each computer:
  its rules travel, not its photos), and so is the photo a shared virtual copy is made from.
- Sharing is part of the album, like its name: shared on one computer, it is shared on the others. Stopping
  tells the others, and the album stays as it is on them; nothing is removed anywhere. An album moved out of
  a shared folder stays shared, on its own, until it is stopped.
- What isn't shared stays on this computer, its edits too; only bare ids of removed photos travel, so that a
  removal holds everywhere. A computer gives the files (originals, smart previews) of shared photos only.
- An album or photo that becomes shared later, whoever shared it, travels whole to the computers that lack
  it, with the edits made while it wasn't shared.
- Changes files (above) still carry the whole library; `sharedOnly` makes one with what is shared only.

**Pairing.** On one computer, *Pair a Computer…* opens it for pairing for two minutes. On the other, choose it
in the list of computers nearby (or type its address and port), and *Pair*. Both screens show the same 6-digit
code: check it matches and choose *The Codes Match* on both. Agents: `peer.visible`, `peer.pair`,
`peer.confirmPair`. A computer can be renamed, and **forgotten** (`peer.forget`): it is then refused until it
is paired again; what came from it stays.

**What each computer takes** besides the catalog, chosen per paired computer (`peer.set` `content`):

| Choice | Takes | For |
|---|---|---|
| Catalog only | nothing more | the photos' files are already here (a shared drive) |
| Smart Previews (default) | the smart previews of photos whose file isn't here | a laptop with little room or a slow network: every photo can be seen and edited; export is at preview size |
| Originals | the photos' files | the main computer |

Files arrive in chunks, each file checked with SHA-256; a transfer cut short resumes where it stopped (a
`.part` file beside the destination) and a file that fails its check is fetched again whole. Originals go to a
folder of the library named after the computer they came from (or the folder chosen with `destination`),
keeping the name of the folder they were in there; nothing is written over an existing file, and nothing the
other computer names is used as a path. Before files come, the drive must have room for them (and 512 MB to
spare). *Download Original* (`photo.downloadOriginal`) fetches one photo's file from a computer that has it.

**Automatic sync** (`peer.set` `auto`): while it is on for a computer, this one listens for it, syncs its changes
once edits have been still for 3 seconds, and looks for the other's every 30 seconds (and that long after a
sync failed) — never while an import, export or other long task runs. The network threads wake the window as
soon as the other computer asks for something, and a computer listens on the same port from one launch to the
next when it is free, so the others reach it where they last did. A sync's report says how long it took,
part by part (`ms`: `connect`, `changes`, `files`, `total`).

**Commands:** `peer.info`, `peer.setName`, `peer.visible`, `peer.pair`, `peer.confirmPair`, `peer.sync`,
`peer.listen` (a headless session answering other computers for a while), `peer.set`, `peer.forget`,
`photo.downloadOriginal`, `album.setShared`, `library.sharing`. The desktop answers the network every frame; the CLI with `peer.listen`.

### Security

- Nothing listens and nothing is announced until a pairing window is open or a paired computer syncs
  automatically.
- Every conversation is encrypted and both computers prove who they are: Noise
  `Noise_XX_25519_ChaChaPoly_BLAKE2s`, with forward secrecy; the prologue binds the protocol version. A computer
  that isn't paired (or was forgotten) is refused before anything else is said.
- Pairing codes come from the handshake and two random nonces, the responder committing to its own before it
  sees the other's, so a machine in the middle can't make the two codes match except once in a million tries,
  and each try needs both owners to confirm. Three failed pairings in a row make the next ones wait (a minute,
  then longer).
- Each computer's key is in the system's credential store (Keychain, Credential Manager, Secret Service),
  never in a file. `peers.json` (in the settings folder) holds only public keys, names and choices.
- The announcement (DNS-SD, `_lightcraft-sync._tcp`) carries a random instance name drawn anew each time, the
  protocol version and the name the owner gave the computer (by default "LightCraft computer", not its host
  name): nothing that lets the network follow a computer from one announcement to the next.
- A computer sends only what its owner shared, and gives only the files of shared photos, whatever the other
  asks for.
- Every message has a size limit and every frame a deadline; at most 8 conversations are served at once.
  What a paired computer sends is checked like any other input: a changes file must pass its checksum before
  anything of it is applied, and files must match theirs.

### Platforms

macOS asks once for access to the local network (the app declares it; without that, macOS 15 and later block
it silently) and may ask whether to accept incoming connections. Windows asks the first time LightCraft
listens. Some networks (guest Wi-Fi, office networks) keep computers from seeing each other: type the other
computer's address and port then (shown while it is open for pairing). The browser build has no network sync.

## Sources

Hybrid logical clocks: Kulkarni, Demirbas, Madeppa, Avva and Leone, *Logical Physical Clocks and Consistent
Snapshots in Globally Distributed Databases* (2014). Merging by version vectors and per-field
last-writer-wins: Shapiro, Preguiça, Baquero and Zawirski, *Conflict-free Replicated Data Types* (2011);
Almeida, Shoker and Baquero, *Delta State Replicated Data Types* (2018). Field paths: JSON Pointer, RFC 6901.

Noise Protocol Framework, revision 34; X25519, RFC 7748; ChaCha20-Poly1305, RFC 8439; BLAKE2, RFC 7693; HKDF,
RFC 5869; pairing codes with a commitment, Vaudenay (CRYPTO 2005) and ZRTP, RFC 6189 §4.4.1.1; multicast DNS
and DNS-SD, RFC 6762 and RFC 6763.

Code: `crates/catalog/src/sync/` (the merge, no I/O), `crates/engine/src/library_sync.rs` (changes files in the
session), `crates/peer` (keys, channel, pairing, discovery, file transfer), `crates/engine/src/peer_sync.rs`
(network sync in the session), `crates/engine/src/cmd/changes.rs` and `cmd/peers.rs` (the commands),
`crates/ui-egui/src/panels/computers.rs` (Settings ▸ Other Computers).

## Limits

- The Import Changes menu imports straight away (one undo step) and says what it did; there is no preview
  dialog yet (`preview` is there for agents).
- Network sync reaches computers on the same network only: no internet, no relay.
- Choosing which albums' smart previews or originals come (rather than all) is not there yet: 100,000 photos'
  smart previews take about 100 GB.
- The pairing code's scheme should be reviewed by someone versed in it before it is relied on widely.
- Agents driving LightCraft through MCP can't sync over the network (the MCP server doesn't select it).
- A changes file written for one library and read by another leaves out what the first had seen: the reader
  says so (`behind`), and a file written for it (or for everyone) brings the rest.
- Stacks, versions, the keyword list and label names don't travel yet.
- Sharing is by album and folder: a photo can't be shared on its own, nor a smart album's photos.
- Which files come (smart previews or originals) is chosen per computer, not per album yet.
