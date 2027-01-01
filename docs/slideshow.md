# Slideshow

LightCraft's slideshow follows Lightroom Classic's Slideshow module (no Adobe assets, templates or designs): the photos
in view played full screen with a layout, overlays, intro and ending screens and fades, and exported as PDF, JPEG or
video. There is no Slideshow module view yet: the settings live in Settings ▸ Slideshow (View ▸ Slideshow ▸ Slideshow Options…)
next to a live preview of the selected photo's slide, and View ▸ Slideshow ▸ Slideshow (⌥⌘↩) plays.

| Part | Commands | Code |
|---|---|---|
| Playback: slide and fade durations, fade colour, random order, repeat, preparing slides ahead, manual slideshow, pan and zoom | `slideshow.playback`, `view.slideshow` | `crates/engine/src/slideshow.rs` (the timeline), `crates/slideshow/src/motion.rs` (the pan and zoom path), `crates/ui-egui/src/panels/slideshow.rs` |
| Layout, options, backdrop: margins, aspect preview, zoom to fill, stroke, shadow, colour, colour wash, background photo | `slideshow.layout` | `crates/slideshow` (the composer, no UI), `crates/engine/src/slide.rs` |
| Overlays: identity plate, rating stars, text with tokens, watermark | `slideshow.overlays` | `crates/engine/src/slide_overlay.rs` |
| Intro and ending screens | `slideshow.titles` | `crates/engine/src/slide_title.rs` |
| Templates: built-ins of our own and the user's (`<settings>/slideshow-templates/*.json`) | `slideshow.templates.*` | `crates/engine/src/slide_template.rs` |
| One slide or screen as a PNG | `slideshow.preview` | `crates/engine/src/cmd/slideshow.rs` |
| Export: PDF, JPEG sequence, AV1 video | `slideshow.export`, `slideshow.exportStatus` | `crates/engine/src/slideshow_export.rs`, `crates/codecs/src/video.rs` |

All settings are library preferences (`prefs.json`); sizes and offsets are fractions of the slide's shorter side, so a
slide looks the same on any screen and at any export size. Playback, the preview, `slideshow.preview` and export draw
the same pixels through the same composer.

## Export

View ▸ Slideshow ▸ Export Slideshow… (or Export PDF / JPEG / Video at the end of Settings ▸ Slideshow) chooses a format and size,
then asks where to write. The slides are the photos in view, in view order, between the intro and ending screens that
are on; random order, repeat, manual slideshow and pan and zoom are playback choices and don't apply. The slide aspect is the Layout's aspect preview
(Screen exports 16:9).

- **PDF** — one page per slide, its picture a JPEG at the chosen quality, the page as many points as the slide has
  pixels (1024 / 1920 / 3840 on the long side; 64–8192 by command). Each page has the slide duration (`/Dur`) and,
  after the first, a fade transition (`/Trans`), which PDF viewers use in presentation mode; "Automatically show full
  screen" sets `/PageMode /FullScreen`. Written by `crates/engine/src/pdf.rs` (shared with the contact sheet), streamed
  to disk.
- **JPEG** — `<name>-001.jpg`, `-002.jpg`… in the chosen folder (created; `name` defaults to the folder's name).
- **Video** — AV1 in MP4 (default) or WebM, 720p or 1080p (64–2160 by command), 24 or 30 fps (25 / 60 by command), no
  audio (music is a later item, LRC-SS-MUSIC). The timeline is sampled at the frame rate: a slide's fade-in is rendered
  frame by frame (a crossfade, or out to the fade colour and in from it), then the slide is held for the rest of its
  duration as **one** sample lasting that long (variable frame rate), so a still slide costs one encoded frame. That
  frame is a key frame: seeking lands on slides. Encoded by `rav1e` (pure Rust, BSD-2-Clause, already used for AVIF) at
  speed 10, 8-bit 4:2:0 BT.709 limited range, in order (low latency, no frame reordering); at most 2 hours.

  The muxers are our own (`crates/codecs/src/video.rs`, from the public ISO/IEC 14496-12 + AV1-ISOBMFF and
  Matroska/WebM specifications): MP4 is `ftyp`, one `mdat` (64-bit size patched at the end) and `moov` with an `av01`
  sample entry (`av1C` holding the sequence header OBU, `colr nclx`, `pasp`), `stts` durations, `stss` key frames and a
  single chunk; WebM is the EBML header and a Segment with SeekHead, Info (duration), Tracks (`V_AV1`, `CodecPrivate` =
  `av1C`), Clusters of SimpleBlocks (the last frame a BlockGroup with its duration) and Cues. Samples are temporal units
  without temporal delimiters. No AV1 decoder is in the product, so the tests check the container structure, sample
  counts and durations; ffmpeg / browsers play the files (checked by hand when the muxers change).

The export runs on a worker thread with a row in the activity stack ("Exporting slideshow": slides done, or frames for
video, and the slide being rendered; ✕ or `activity.cancel {id: taskId}` stops it). PDF and video exports use a
`<file>.part` file until the export is complete.

Before publishing each file, LightCraft checks the output name against library originals, including
missing originals, catalogued symbolic links, intermediate links and their missing targets. Names
that differ only by case are distinct if the destination treats them that way. Missing library folders
elsewhere do not block export. If LightCraft cannot read a catalogued link or determine whether a
library entry is a link, it stops because that link could point to the output. This can happen even
for an ordinary photo in an inaccessible folder. Restore access to the file or folder and retry.

For JPEGs, LightCraft prepares the sequence in a new hidden `.lc-slides-…` folder inside the destination.
It also checks all names before publishing the first slide. If you cancel or the export fails, LightCraft
tries to remove new slides and restore the previous files. If you have imported a slide in place,
LightCraft leaves it in the library and keeps any previous version in the hidden folder.
If you import or relink a photo while LightCraft is replacing or restoring a slide, you may need to retry that action.
An in-place import prepared before a slide was withdrawn may fail even if another file of the
same size now has its name. Check the file at that location before retrying the import.
If a library link now points to a slide
or LightCraft cannot check the link, it leaves the published file in place. If the name is vacant
but now reserved or unverifiable, it stays vacant. In either case, check the error for the location
of any previous file. Restore access and check which file the library should use before moving it.
A link can change while a slide moves into the hidden folder. If LightCraft then detects a new
reservation or cannot verify the name, it keeps the moved file for recovery. The link may temporarily
point to a missing file. Check the numbered `001.part` (published slide) or `001.prev` (previous entry)
for the first slide and the corresponding number for later slides. Another program may have replaced
the file during the move, so check its contents before restoring it. If a library link points
to a backup, LightCraft keeps the backup and warns you. A link change detected during final
cleanup can leave the file under a name such as `001.discard`. Keep that file and `slides.json`
until you have checked which version the library needs.
If another program has changed a file, check the paths in the error message or `slideshow.exportStatus` before restoring anything
by hand. Pass the original `taskId` to `slideshow.exportStatus` after starting another export. You can look up
the last eight exports in this session. A successful export warns if a backup could not be removed.

The desktop app can queue eight more unread notifications. If starting another export would discard
an unread message, the app asks you to wait. Read or dismiss the pending messages, then try again.
This also applies to commands sent to the desktop app with `wait: true`. A later notification can appear
alongside a recovery message without cutting its display time short.

The drive needs file IDs and either exclusive renames or hard links. On drives that require hard links,
LightCraft checks whether it can link the previous file back before moving it. The previous slide moves to
the hidden folder first. The output name is briefly free. If another program takes that name, LightCraft
leaves its file in place and reports where to find the backup. On Unix, another program can still write
through an open file after it moves. On cancellation or a later failure, LightCraft restores the edited
file when it still holds a handle to it. When file handles are scarce, it can only restore backups with
unchanged file information. A substituted or unidentifiable backup is left for manual recovery.

On Unix, LightCraft checks that the destination still names the open folder before moving a slide.
If the folder has moved, check the recovery message for the hidden folder's location. A rename
after that check can still happen. The move then uses the original folder under its new name.
A library link to a missing file there can start showing the published or restored slide.
Avoid moving the destination or changing library links during export and recovery. LightCraft
cannot prevent another program from changing a link after the last check. If a folder moved,
check both locations and the library links before moving or deleting anything.
On Windows, if the drive cannot identify a JPEG immediately after publishing it, the export fails
and leaves that JPEG in place. Check it before restoring any previous version from the hidden folder.

After an interruption, keep both versions until you have checked them. If rendering stopped early, the
hidden folder may contain staged JPEGs before LightCraft has written `slides.json`. If you are unsure
why the list is missing, keep the entire folder.

When present, `slides.json` lists the exact output names in order, even if a public file is missing.
The backup numbers start at one. For example, `002.prev` is the recovery location for the second name
in the list, which might be `Trip-00002.jpg`. Check the contents before restoring anything. An interruption
can leave an empty reservation or an incomplete file. Files ending in `.ready` are newly rendered JPEGs.

If another program moves the hidden folder outside the destination, LightCraft stops automatic recovery.
The error lists published outputs still awaiting rollback, including new files without a backup.
Use the location in the error message when available, or look for the moved folder and its `slides.json`.
A new export leaves existing recovery folders alone. A power loss can interrupt recovery.

A photo that can't be rendered (its file gone or unreadable, a model it needs not installed, an id not in the library)
is counted in the result's `skipped` and named in its `warnings`. A full disk or an unwritable folder is an error.
LightCraft checks for library originals when preparing the export and again before replacing a file.

Encoding speed (rav1e speed 10, measured 2026-10-11 on a 32-thread Linux machine shared with other work): one minute of
slideshow (15 slides of 4 s with 1 s fades, 30 fps: 435 encoded frames) took 35 s at 720p and 74 s at 1080p, slide
rendering included. The cost is in the fades (one encoded frame per frame of fade); held slides cost one frame each.

## Not yet

The Slideshow module view (left-panel template browser, slide editor with draggable guides and overlays), music and
sync to music, pan and zoom in exports, H.264 video, saving a slideshow with an album, export presets.
