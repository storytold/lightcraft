# What's new in LightCraft

## Unreleased

### Sort people by name
- The People view's header has a **Sort** menu: the Named People cards **Most photos first**, as before, or **By name**,
  A to Z (#2496). The choice is kept. `people.sort` changes it through the control channel, and the new `faces.people` lists pages of cards in either order from the command line and MCP.

### Color Mixer for masks

- Open Color Mixer in a mask to adjust Hue, Saturation and Luminance across eight color bands inside the selection.
  The section has its own visibility control, and you can include the mixer in an Effect preset (#5491).
  Catalog format 43 stores the adjustments.

### Fast strokes with the Remove tool have no gaps
- A quick stroke with Remove, Heal, Clone or Content-Aware Fill now follows the pointer from press to release,
  including quick turns with a small brush. Before, it could start late and leave parts of the path unretouched.
  Strokes you already made keep their look.

### Crop to Frame finds the frame on more camera scans
- Crop to Frame in the Convert Negative panel now reads the holder and the bare film around the picture before it looks
  at the film's size. That helps most with 120 film in a holder that covers the film's edges, 35 mm film that fills the
  scan, and slides. Check the crop: some scans still get a wrong one or none (#6104).

### Import from a camera over USB says what it left behind
- Files that LightCraft can't import, such as video clips, stay on the camera. The import review and the messages now
  say how many there were, as they do for a memory card, so you don't erase the card too soon (issue #7666).

### A converted negative keeps its highlights for the Edit panel
- Tones that Convert Negative puts above white are no longer lost: lowering Exposure or Highlights in Edit brings them
  back. They roll off softly into white, and an HDR edit shows them as highlights.
- Dynamic Range is worked out from each scan until you move it. It was 3 stops for every scan, which flattened most.
- Standard has a new tone profile, Film, which keeps the film's own contrast. Lab Standard is still in the Tone menu.
- Backlit photos start darker than before. Exposure in Edit lifts them.
- This is process V53. Photos converted before keep their look until you choose Update to Current Process.

### Mac: slideshow exports and moves to a network share
- On a Mac, exporting a slideshow to a folder on a network share (SMB) could fail at the very end with "Operation not
  supported", after the whole video was rendered. So could moving photos there from another disk. Such a share refuses
  the strictest way to write a file through to its disk, and LightCraft now uses the next best there (issue #7646).

### Convert Negative keeps the scene's color by default
- A new conversion makes only the film's black and white points neutral (Measure: Scene Color in Advanced). Before, it
  also made each picture average gray, which gave night, flash and one-color scenes a cast. Neutral is still there
  under Measure.
- Photos you already converted keep the look they have, and so do presets and sidecars that hold a conversion with its
  measurement. To give such a photo the new default, choose Scene Color under Measure.
- A preset that has Convert Negative but not Negative Measurement leaves the balance to the photo. On a photo you never
  converted, the scan is now measured with Scene Color. A paste and an import measure at once. Applying such a preset
  doesn't: the photo converts from the film preset's levels until you choose Measure Again.

### Fewer photos of plain sky open dark and grey
- A raw that shows almost nothing but an even sky (or another nearly uniform surface) could open darker and greyer
  than the shots around it, because there was too little contrast to learn the camera's look from. LightCraft now
  tries to learn it from what little contrast there is. A photo whose camera JPEG doesn't clearly match the raw still
  opens as before, and so do photos that already got their look from the JPEG (issue #7557).

### Photos moved to another drive keep their file date
- Moving photos to a folder on another drive or a network share no longer changes their modification date to the time of
  the move. For a scan or another photo without a capture time, that is the only date it has. A drive that
  can't store the date still uses the time of the move (#7722).

### Every color label has its own name
- Two color labels can no longer get the same name. A file stores only the label's name, so a photo with one of them
  could come back from its file with the other color. Edit Label Names now says so and stays open (#7716).

### Exported photos keep their color label
- A photo exported with its metadata now carries its color label as well as its stars, so other apps and a later import
  show both. Before, the label was left out (#7714). AVIF files still carry only the stars.

### Exporting again with Skip is quick
- With "If file exists" set to Skip, a photo whose file is already in the folder is now skipped at once. Before,
  LightCraft developed the whole photo first and then threw the result away, so adding a few missing photos to an
  export took as long as making all of it (issue #7724).

### Your own fonts in the browser version
- A site that hosts LightCraft can add fonts for album names, keywords and other interface text, for example Vazirmatn
  for Persian, without rebuilding it: put them in the fonts folder next to the page and list them in
  fonts/manifest.txt (#7503). A font is downloaded when text needs its script. HOSTING.md in the web download has an
  example. Watermarks and slideshow text keep using the fonts built into LightCraft.

### A script hears that Edit In can't open an editor
- For agents and scripts: `lightcraft-cli snapshot` can't start another program, but `photo.editInExternal` and
  `photo.editInPhotoCraft` made their copies there and reported success. They now fail and make no copy, so the run
  exits non-zero. `photo.editExternal` still makes copies without opening them (#7572).

### Convert Negative and Edit point to each other
- With a conversion on, Convert Negative says that its edits are for the conversion and that further settings are in
  Edit. On a converted photo the Edit panel says "Converted from a negative", and **Conversion Settings** opens the
  conversion again.

### Blacks below 0 darkens JPEG and TIFF photos properly
- On JPEG, TIFF and other rendered photos, lowering Blacks now moves the black point. Before, even -100 barely changed
  the photo (#7268).
- Photos already in the library keep their look until you choose Update to Current Process or Reset.

### A folder made with New Folder on Disk… appears in Folders at once
- Right-click a folder, choose New Folder on Disk…, name it and Create: the new folder now has its own row in Folders
  straight away, with 0 photos, and the sidebar scrolls to it (it is not chosen, so the photos you selected to move
  into it stay selected). Before, no row appeared until a photo was in the folder, so there was
  nothing to move photos into. Move Selected Photos Here and dragging photos onto the row work on the
  empty folder, and it stays one row as it gains photos. If every photo later leaves it, the row stays
  (it is yours) until you choose Remove from Library on it, which takes the row away, and Undo brings it back; Undo
  of the creation removes the folder and its row, Redo brings both back. Renaming or moving the folder in
  LightCraft takes the row along. A folder you rename or delete outside LightCraft keeps its row, empty, like a folder
  whose photos are missing.
  Since catalog format 41, `FolderRecord.made` records which folders LightCraft created.

### Virtual copies survive permanent deletion of their original
- The oldest surviving virtual copy becomes the original, and the other copies point to it and keep their names.
  Undo restores the previous copy relationships. Catalog format 44 records these changes with `Op::SetCopy`.
  Older versions refuse format 44 snapshots and logs that use this operation.

### Photos edited in 0.23 look as they did there
- 0.24.0 rendered photos edited in 0.23.0 with a newer Color Mixer, Color Grading, Highlights and Shadows, so their
  colours changed without an edit (a green cast in one report). They now look as they did in 0.23.0 (#7576).
- This covers every photo whose saved settings use process 18 or 19. A photo imported in 0.23.0 has them, so one that you
  adjusted in 0.24.0, also for the first time, changes too; **Photo ▸ Update to Current Process** gives it the newer tools.
  Photos on 0.24.0's own process 28 are not affected.
- One exception: a DNG with another raw converter's edits saved inside it can look different in its base contrast. Both
  versions took that from a preview which already showed the edits, so they counted twice (#6762).

### Print and contact sheets follow the grid's order
- Print… and Contact Sheet PDF… placed the selected photos in the order you had clicked them, so a Shift+click upwards
  or a new sort left them mixed up on the page. They now come in the order the grid shows them, as exports do.

### File and folder names use the camera's plain name
- `{camera}` in a file name, a subfolder or a slideshow caption now gives the name the Info panel shows: "Nikon Z 8"
  instead of "NIKON CORPORATION NIKON Z 8", "Canon EOS R5" instead of "Canon Canon EOS R5". Existing files keep their
  names. If your import folders contain `{camera}`, new imports go into a folder with the new name.
- The filter bar's Camera list shows the plain names too, so its button no longer reads "NIKON CORPORATION NIK…".
- The camera lines of the info overlay on the open photo (Loupe Overlay) show the same plain name.

### Set as Before uses the version you picked
- With two versions of the same name, for example made from two "Exposure" steps, Set as Before on the newer one showed
  the older one on the Before side. It now uses the version you right-clicked.

### Import: a reloaded Duplicate isn't taken for the original
- After Reload from Disk on a photo made with Photo ▸ Duplicate, importing another copy of the same file named the
  Duplicate as the photo you already have. It names the original again. A Duplicate reloaded before this version still
  counts as the original.

### Colour pickers: a click beside the photo changes nothing
- With the White Balance Selector, the Channel Mixer's or Point Color's picker, the Film Base or Gray Point selector or a
  targeted adjustment armed, a click or drag on the empty canvas beside the photo no longer counts as one on the photo's
  edge. The photo keeps its settings and the tool stays armed (#7530).

### Bright reds and oranges keep their colour (process V52)
- A saturated colour too bright for the screen, such as a red LED or stage light, went salmon or pink. It now keeps
  its hue and more of its colour, and gets somewhat darker instead. Very bright lights still go to white (#5368).
- Photos you have already edited keep their look. Update to Current Process gives them the new one. See
  [process versions](process-versions.md).

### Import review: photos beside the options
- The import review is two panes, the photos and the options, and each scrolls on its own. The window around them doesn't
  scroll, so importing from a camera shows several rows of photos in an ordinary window instead of one (#7203).
- The window opens larger. In one too narrow for two columns the options are below the photos.

### Two-finger swipes pan with a brush open
- On macOS, with the Remove tool or the Masking brush, a two-finger swipe on a trackpad or a Magic Mouse now pans
  the zoomed photo in any direction, as it does with no tool open. It used to resize the brush, or the Remove spot
  under the pointer (#7215). The mouse wheel, `[` and `]` still change the brush size. Windows and Linux don't report
  whether a scroll is a swipe, so there it still resizes.
- On macOS, a swipe that starts right after a turn of the mouse wheel now pans instead of carrying on the wheel's zoom.

### The built-in denoiser works on Fujifilm X-Trans photos
- Turning on AI Denoise for an X-Trans raw used to say that only Bayer raw files can be denoised. The built-in
  denoiser (a classical filter, nothing to download) now cleans them too, before the demosaic, so the noise is not spread
  into a coarse mottle first. The switch, the Amount and exports work as for other raws. The default Amount on first use
  is 70 on these cameras. An installed model for Bayer sensors is still not used on them: the panel says to choose
  Built-in. It runs on the processor only for now. In the storytold/lightcraft GitHub repository, see the X-Trans section
  of [docs/denoise.md](denoise.md#x-trans).

### Large libraries
- The catalog takes less space on disk: a photo's record states only what was set (no empty fields, no default develop
  settings). A synthetic test photo with no metadata went from 3.2 kB to 0.2 kB. The saving depends on your photos:
  camera metadata and edits are still stored, and settings with an AI mask are still stored whole in the main catalog
  file. Edits, history steps and versions are stored as what differs from the defaults.
- Compact records were introduced in catalog format 39. Libraries are upgraded when first opened and can't be opened
  by earlier versions afterwards.
  Most libraries that can't be upgraded yet (a full disk, a read-only folder) still open, and most changes are written
  in the full form until the upgrade can be. Changes that need a newer format than the library's (for example an
  infrared edit in an older library) are not saved until the upgrade succeeds. Writing the full form doesn't make
  saving work on a full disk. Some libraries must be upgraded before they open: newer settings their old format can't
  protect, a damaged log, or different stated defaults.

### Auto-Stack keeps a burst in order when the file numbers start over
- A burst that ran from DSC_9999 on to DSC_0001 within one second was stacked with DSC_0001 first. When the camera
  recorded the fraction of the second for every shot, they are now stacked in the order they were taken.

### Square Grid without captions
- View ▸ Grid Info has None, which hides the text above each photo in Square Grid and gives the photo that room.
  The menu's check mark also shows None when captions are off in Settings.

### Rename and Move to Folder keep a photo's metadata with it
- Renaming or moving a photo to a name where a different XMP sidecar already sat, one that belonged to no photo
  in your library, reported success but left the photo's own sidecar at the old name, so the photo then read the
  other file. LightCraft now refuses, names both files and changes nothing. Choose a different name or folder and
  try again. Undo and redo check too; their names and folders are fixed, so move the file in the way to a safe
  place outside the folder, without replacing any file, and try again (issue #4718).

### The two keyword lists say what they do
- The left sidebar's By Keyword section browses photos by keyword. Pointing at a row says “Show photos with …”
  and tells you when child keywords are included. The chosen row says “Stop showing only photos with …”
  because clicking it clears the keyword filter. Your saved sidebar arrangement stays in place.
- In the Keywords panel's Keyword List, a tick box says “Add … to the selected photos (3)” or “Take … off …”
  once all of them have the keyword. With no photo selected it says “Select photos to tick”.

### Lens database profiles fill the frame
- A lens database profile whose distortion correction stretches the frame past its edges (for example a zoom at its
  long end) now zooms the corrected photo in to fill the frame, as the cameras' own corrections do. It used to leave
  a curved empty border along the edges (issue #3547). Barrel corrections are unchanged. A photo whose profile was
  looked up earlier gets the new correction after Photo ▸ Reload from Disk.

### Lens corrections for more Sigma lenses
- A file that names its lens with Sigma's year code, such as 35mm F1.4 DG HSM | Art 012, now gets the profile the lens
  database lists as Sigma 35mm f/1.4 DG HSM | A. Before, you had to pick it by hand (issue #5151).
  Photos already in the library get it the next time the library opens.

### Fujifilm X-T5 film simulation looks
- Open the profile browser on an X-T5 raw and choose from eleven colour film simulations under **X-T5 looks, fitted**,
  including REALA ACE and Nostalgic Neg. On 18 photos held out of the fit, the median difference from the camera's
  conversion was 0.9 to 1.3 ΔE2000 depending on the simulation. The looks account for the camera's one-stop
  exposure difference at ISO 125 and 200. LightCraft fitted the looks independently from the camera's own conversions.
- Smart Previews of X-T5 raws made before this update can't show these looks while the original is offline. They are
  rebuilt when the library is opened with the originals online; for one that was offline then, run Build Smart Previews
  once it is back. X-T4 Smart Previews made before this update are rebuilt the same way.

### Folders of albums show their photos
- Clicking a folder in the sidebar's Albums section shows the photos of every album and smart album inside it,
  folders inside it included, each photo once. The grid is titled with the folder's name and follows the sort and
  the filter bar. The triangle beside the folder opens and closes it; a click on the row no longer does.
- A folder's view can be saved as a smart album that follows the folder. It can't be made in, or moved into, the
  folder it shows (it would include itself): that folder is no place to drop it, isn't offered under Move to, and
  commands say why.
- Agents show a folder with `library.source {"kind": "album", "id": <folder id>}`; `albums.list` reports a folder's
  `count`.

### Preview Color Grading Blending at full saturation
- Hold Alt (Option on macOS) while dragging **Blending** to see how the tonal ranges mix. The preview shows wheels
  that already have a tint at saturation 100. Release Alt to see your actual colours again while you keep dragging
  (#6526).

### A library this LightCraft already has open says so
- When a library can't be opened because this same window or program already has it open, the message now says
  that, instead of naming another LightCraft with this window's own process number (#2683). This is told from the
  locks the program holds, so where the system can tell the lock file's identity it holds also when the library's
  owner note is missing. When no one can tell who has the library open, the message says the program can't be
  identified instead of calling it another LightCraft.

### Lightroom Upright comes across
- Photos edited in Lightroom with Upright Auto, Full, Level or Vertical now keep the correction Lightroom saved
  with the edit instead of being analysed again (issue #205), so they open framed as they are in Lightroom. Upright
  Auto matches Lightroom's exports to under a pixel; Full, Level and Vertical use the same saved correction but
  haven't been compared with exports yet. Not covered yet: Transform sliders or a straightened crop on top of
  Upright, and Lightroom's lens profile corrections (details in docs/xmp-interop.md, *Saved Upright geometry*).
  This works for XMP sidecars and DNG files with the edit inside, on import, with Photo ▸ Read Metadata from File
  and with Synchronize Folder. Lightroom Classic catalogs still have it worked out again for now, and the import
  says so.
- Rotate Left and Rotate Right turn an Upright correction with the photo. It used to stay as it was, so the photo
  came out skewed after a turn. Settings JSON that changes the rotation (Apply Settings JSON, MCP `set_develop`, the
  CLI) turns it the same way, also when the settings are sent back whole, again after each change or with their
  numbers rounded.
- An Upright correction stays with its photo: it is the analysis of that one image. Paste, Sync and Auto Sync give a
  virtual copy the correction turned its way. Other photos get the rest of the Geometry settings (the Upright mode,
  the Transform sliders, guides) and keep their own correction, or work out their own when the mode changes; Lightroom
  community experts report that Lightroom's Sync with only Upright Mode checked works out each photo too. Presets keep
  the mode, never a correction. LightCraft used to copy its own correction to other photos as it was, which applied
  one scene's correction to another.
- A crop read from an XMP sidecar now lands where Lightroom put it on photos shown on their side (portrait raws),
  and straightened crops keep Lightroom's frame. A portrait crop used to cut the wrong side of the photo.
  Synchronize Folder reads sidecars the same way, and its report lists what a sidecar couldn't carry over.
- Lightroom's Upright values 2, 3 and 4 now read as Full, Level and Vertical. They used to come in as Level,
  Vertical and Full.
- Guided Upright doesn't come across yet (Lightroom's guides aren't read), and the import report says so. The
  report no longer lists Lightroom's Upright analysis fields as adjustments that weren't imported.

### Paste Selected Settings pastes the crop and Remove
- Copy Edit Settings still leaves Crop, Masking, Remove, Red Eye and Lens Blur out by default, so a plain Paste
  doesn't change them. Ticking one of them in Paste Selected Settings (⇧⌘V) now pastes it from the copied photo;
  before, a group the copy had left out was silently skipped.
- A crop pasted, pasted from the previous photo, synced or carried by Auto Sync onto a photo of another shape keeps its
  aspect ratio, angle and relative size instead of being stretched, and stays centred where it was as far as the photo
  allows (a straightened crop off the centre can move in to stay inside the turned photo). A locked ratio such as 3:2
  is kept even when it crops nothing on the copied photo; an Original lock takes the new photo's own shape. On a photo
  of the same shape the crop is pasted as it is. Presets apply their crop as stored. Auto Sync carries a new crop
  rectangle or angle as the two together, refitted the same way except on a photo with an aspect lock of its own
  (below), and leaves that lock unless you changed it. A new lock on its own is fitted to each photo's crop, unless
  the crop already has that shape.

### Auto Sync keeps each photo's crop to its own aspect lock
- When Auto Sync carries a new crop rectangle or angle, but not a new aspect lock, to a photo with a lock of its own,
  the crop now takes that lock's ratio, at the same angle and relative size and centred where the active crop is as
  far as the photo allows. Before, it took the active crop's shape while the photo stayed locked to another ratio
  (issue #6238).

### Export shows the file size before you export
- The Export dialog says how large the export will be, next to the number of photos, in every format. For one photo it is the size the file will have with the
  settings chosen. For several, up to eight spread through them are exported in memory and the rest projected from those. It is worked out in the background a moment after
  the settings change, and nothing is written. When the first photo has AI Denoise or AI Defringe on and it hasn't run yet,
  the dialog says to open that photo.

### Export with Previous tells automation how it went
- In the desktop app, a control or MCP client that runs Export with Previous to a saved folder now gets its answer
  once the folder has been checked: what the export gave, the Export dialog that opened to choose another folder, or
  the error, instead of an early "running in the background" answer. When the previous settings came from the Export
  dialog (they ask for a background export), what the export gives is only that it was accepted,
  `{background: true, total}`, with `queued` when another export is running or waiting; the answer does not wait
  for the files. Follow it in `ui.inspect` → `export`; `export.last` is the most recent export to finish (or a
  waiting export that could not start), which may be another one when exports overlap. The window shows the same
  messages as before.

### The import review keeps up with big scans
- The import review no longer copies its whole list of files on every frame, and its counts and file type buttons
  no longer build a piece of text per file when the file's type is already in upper case (a lower-case extension,
  as on a file that could not be read, still builds one). On a test list of 20,000 files a frame took about a
  third of the time it did before (#5354); other lists will differ.

### Recently Deleted remembers when each photo was deleted
- LightCraft now keeps the date and time a photo moved to Recently Deleted, and Recently Deleted lists the latest
  first. Hover a thumbnail there or open the Info panel to read it; screen readers hear it with the file name.
- Sort by Date Deleted is in the Sort menus there (`library.sort` key `deleteDate`). The sort key and direction you
  choose in Recently Deleted are kept apart from your library's; the date grouping is one choice for both.
- Photos deleted before this version have no date, and none is made up for them: they say so and count as the
  oldest, so they come last when the newest is first. Restoring a photo clears its date; deleting it again gives it a
  new one, and Undo keeps the old. A duplicate made of a photo there is dated when it is made.
- This changes the library's format (36). Older versions of LightCraft can't open an upgraded library. The desktop
  app keeps the files from before beside the library, as for any upgrade; the browser version keeps no such copy
  (#2690).
- In the browser version, the dates LightCraft records (when a photo was imported, edited or deleted) are now your
  computer's local time. Before, every one of them was the same fixed date; dates already recorded stay as they are.

### Point Color has a field you can drag
- Under the sample swatches, a small field now sets a Point Color sample's Hue and Saturation together: drag right
  or left for hue, up or down for saturation. The cross in the middle is the sampled colour and the ring is the
  shift. A strip beside the field sets Luminance, and two named patches below compare the sampled colour with the
  shifted one (#6529).
- The field and strip change the same values as the sliders, work from the arrow keys, and each drag is one undo
  step. They work for the photo's samples and for a mask's.

### Adjust a Color Grading wheel with the arrow keys
- Tab to a wheel in Color Grading, then Left/Right turn its hue by a degree and Up/Down change its saturation by one.
  Hold Shift for steps of five. Undo takes back the change. In 3-Way the wheel shows its hue and saturation while it has
  the keyboard focus, and screen readers hear them (issue #6525).
- Shortcuts that hold Cmd/Ctrl with an arrow, such as Cmd/Ctrl+Up and Cmd/Ctrl+Down for the flag, work while a wheel has
  the keyboard focus (issue #7094).

### Find Film Defects
- On a converted film negative, the Remove panel's **Find Film Defects** looks for dust, hairs and scratches on the
  scan, where they are opaque marks against the light the film passes, and adds a Heal spot for each: a dot for a
  speck, a stroke along a hair or scratch. A **Sensitivity** slider sets how much it takes, one run is one undo step,
  and every spot stays editable. It finds dark marks only, and on busy scenes it can still take some thin structure,
  so check the spots with Visualize Spots. See `docs/film-defects.md`.

### The filmstrip keeps the active photo in view when it gets narrower
- When a side panel opened or the window shrank, the active photo near the right end of the filmstrip could be
  cut off or hidden. The strip now scrolls just far enough to show all of it; if you had scrolled away from it,
  the strip stays where it was (issue #6870).

### A window whose graphics memory runs out no longer stays blank
- On Windows with DX12, a graphics card with little free memory could fail on LightCraft's first frame and leave a
  blank white window. LightCraft now closes such a window and tries to save text being typed and library changes.
  If it cannot save an edit, the stop message names it. Otherwise it can start again with the next renderer.
  If the GPU fails later, LightCraft can restart and render photos on the CPU, as after other GPU failures.
  If you asked it to quit, including with your Quit key, from the menu or through an agent, it quits quietly
  unless there are unsaved changes to report. This works the same on macOS, Linux and Windows (#6901).

### Import from cameras that don't show up as a drive (Windows)
- Cameras and phones that connect over USB without appearing as a drive (they talk PTP or MTP: a Fujifilm X100T,
  a Leica M11, most phones) are listed in File ▸ Import from Device next to memory cards (issue #1005). Choosing
  one copies the photos the library doesn't have yet off the camera, with progress and ✕ in the activity stack,
  then opens the import review with **Move** checked. Photos already imported (same file name, size and capture
  time) are not read again, and a cancelled copy carries on where it stopped. Nothing on the camera is changed.
  Agents use `library.fetchCamera` with the command line or a headless MCP server.
- A camera with two card slots: a backup copy of a shot is taken once, and two different photos of one name are
  both copied, each keeping its name.
- A camera's photos wait in the temporary folder, which the system clears, so the review offers **Copy** and
  **Move** for them, not **Add in place**.
- After ✕, a new camera read can start once the camera has answered the cancelled one.

### Import from cameras that don't show up as a drive, on macOS too
- On macOS, cameras and phones that talk PTP over USB (a Leica M11, most cameras in their default USB mode) are now
  listed in File ▸ Import from Device as well, read through ImageCaptureCore, the framework Image Capture and Photos
  use. The system keeps the connection, so Image Capture and other apps can stay open. Same flow as on Windows:
  only new photos are copied, with progress and ✕, then the import review opens with **Move** checked (issue #1005).
  Checked with a Leica M11-P over USB 2.0: 352 photos (12.7 GB) listed in under 0.1 s once the camera has built
  its catalog, DNGs copied at about 24 MB/s, byte-identical, with the camera's capture times. iPhones work the same
  way: unlock the phone (and tap Trust the first time); LightCraft waits up to 30 s for it.

### AI masks on Intel Macs and older macOS
- On an Intel Mac or a macOS before 15, AI masks now skip the model library's Metal path, which before macOS 15 fails.
  Recent builds fell back to the processor when it failed; LightCraft 0.9.1 could instead close on macOS before 15.
  They use the graphics card as on Linux and Windows, or the processor; Settings ▸
  Performance ▸ AI masks shows which. Apple silicon Macs with macOS 15 or later are unchanged (#2251).

### Move Files to Trash in the app
- On macOS, Windows, Linux and other Unix systems, choose **Photo ▸ Move Files to Trash…** or use a photo's grid menu.
  The app asks first, then moves the files and their unshared XMP sidecars in the background. ✕ on the activity row stops after
  the file in hand, and the photos not reached stay in the library.
- In Recently Deleted, **Move All Files in Recently Deleted to Trash…** does the same for everything there.
- If a disk has no Trash, a separate question comes after the rest has moved, before anything is erased. Erased
  files can't come back. That erase runs in the foreground.
- Undo and Redo of the step move the files in the background.
- MCP clients now need the server option `--allow-trash-files` to move files to the Trash or to redo such a move.
- On Windows (issue #1849) the files go to the Recycle Bin, and Explorer can restore them too. Windows deletes a file
  for good when it can't put it there. LightCraft doesn't let it: a photo on a network share, a memory card or a disk
  whose Recycle Bin is turned off stays where it is until you answer the separate question about erasing it, and a file
  larger than the Recycle Bin stays too. If Windows cannot identify the drive, the move fails. Paths recorded with
  forward slashes also work for Trash, Undo and Redo on Windows. Trash refuses paths with a file or folder name
  ending in a dot or space, because Windows could shorten the name and select a different file.
  A photo that stays in the library protects the file Windows opens for its recorded path and the sidecars it may use.
  A file that Undo puts back has the access rights of its folder again, so other accounts on the computer can open it.
- If Windows reports a move and LightCraft cannot verify where the photo's file went, LightCraft tells you to look for
  it in the Recycle Bin and the photo stays in the library. When that happens to a sidecar the photo still leaves the
  library, and `photo.trashFiles` names the sidecar in `sidecarsLost`. The command keeps the file report with `notSaved`
  if the catalog cannot be saved after a file is erased or its location becomes unknown. Undo and Redo also preserve
  lost-file warnings when the catalog cannot be saved.
- Delete in a Local folder on Windows now asks to move the files to the Recycle Bin, as on the other systems. It used to
  put the photos in Recently Deleted.
- Not available in the browser.

### Reload from Disk picks up a corrected camera or lens name
- Reload from Disk (`photo.reload`) now takes the camera, make, lens and lens make names the file states, for the
  photo's original and virtual copies too. It used to keep a name the catalog already had, so a lens name or Make
  fixed with a metadata editor stayed wrong in the Lens and Camera columns and filters (the Camera filter could list
  one body twice), while the lens profile was already looked up by the new name (issue #4182). A file that states no
  name keeps the names stored by an earlier read, a virtual copy you did not select keeps a name of its own, and a lens
  name that a lens profile you chose by hand gave the photo stays (its lens make follows the file). A file that names
  your film camera or film lens keeps the photo's camera or lens as it is.
- Locate Missing File (`photo.relink`) to a different file now keeps those two as well.

### Help add support for a raw LightCraft can't decode
- The **Preview only** notice in the Edit and Info panels now says how to submit a sample file of a raw variant
  LightCraft can't decode yet, with a link to raw.pixls.us. The site publishes every file, with its metadata, under
  CC0, so only send your own test shots you don't mind sharing. A file that is most likely damaged or over a size
  limit, one whose original hasn't been found on its drive (yet), or a codec LightCraft has no licence for gets
  no such link (issue #650).

### Choosing the Smart Previews folder again by another name keeps its previews
- Settings → Performance → Smart previews: choosing the folder already in use by another name (a link to it or to
  the library, a `..` spelling, another letter case, a network share reached under another server name or a second
  mount) no longer deletes its smart previews with **Move them** or **Delete them**. A smart preview is never
  removed from the old folder while the new folder shows it under another name; when LightCraft can't
  check the new folder, the preview is kept and the error reported (#6896).
- Moving or deleting smart previews, and putting back one a crash left aside, never moves, replaces or deletes a
  file in either folder that is not a smart preview of LightCraft (another name or other contents, a link, a
  folder). It stays where it is, and the change of folder lists it as not handled. A smart preview that an earlier
  version left cut short by a full drive or a crash, even an empty one, is still moved or deleted with the others.
- A smart preview that a crash left set aside while previews were moved or deleted is counted with the folder's
  previews, so the change of folder asks what to do with it. Move and Delete take it with the others even when its
  name is taken; with Leave it goes back under its name when it can, or stays in the old folder.

### Imported virtual copies keep their own keywords and caption
- File ▸ Import Lightroom Catalog… no longer gives a virtual copy its original's keywords or caption when the copy
  has none of its own in Lightroom. Such a copy showed up under keywords it never had, in filters, smart albums and
  exported metadata. Copies already in the library are unchanged: remove the keywords there if a copy has them.
- If the catalog's keywords or captions could not be read at all, a new copy still takes them from its original.

### Sony α7CR: brightness with Adobe Standard close to Lightroom's (process 49)
- Unedited Sony α7CR (ILCE-7CR) raws developed with an imported camera profile that has no tone curve of its own, such
  as Adobe Standard, now start about as bright as in Lightroom. They started about a third of a stop too dark (#523).
  This is rendering process 49: photos already in your library keep their look until you choose Photo ▸ Update to
  Current Process. It needs the original file: while that is offline, anything newly rendered from the photo's Smart
  Preview has the brightness it had before. DNG files don't get it, so Convert
  to DNG and Copy as DNG keep the raw of such a photo and say why, and a DNG export warns. See
  [The default base curve](default-tone.md).

### Vibrance on raw photos acts much as in Lightroom (process 41)
- To the right, Vibrance on a raw photo now lifts muted colours clearly more and holds back on skin tones. To the left, it
  takes more colour out of coloured areas and darkens them (#521). It was compared with Lightroom on photos with a camera
  profile that has no tone curve of its own, such as Adobe Standard; other raws use the same rule.
- Black & white photos, Apple ProRAW, JPEGs and other finished images, and photos with a measured camera look keep the
  Vibrance they had. This is rendering process 41: photos you already edited keep their look until you choose Photo ▸
  Update to Current Process. See [Vibrance on a raw](vibrance-stage.md).

### Local Moiré and Noise keep the colour of dark areas (process 37)
- In a mask, Moiré and positive Noise smooth colour without tinting noisy shadows: very dark, noisy areas used to
  drift towards a colour cast, mostly purple or blue (#2866). This is rendering process 37: photos you already
  edited keep their look until you choose Photo ▸ Update to Current Process.

### Blacks moves raw shadows in even steps (process 31)
- Global Blacks darkens or lifts the shadows of a raw photo in more even steps, with or without a camera look or an
  imported camera profile, and the black point moves from the first small step (#1371). ProRAW photos keep their own
  tone controls. This is rendering process 31: photos you already edited keep their look until you choose Photo ▸
  Update to Current Process.

### Lightroom catalog crops follow a photo you turned
- A Lightroom catalog import now turns an edited photo's crop with the Rotate Left or Rotate Right you gave
  the photo in LightCraft, as it already did for its masks and for photos Lightroom marks untouched. This
  covers a photo updated from the catalog and a new virtual copy of a photo you turned. Before, the crop was
  placed as if the photo were not turned, so it cut a different part of the picture.

### Smoother slider drags in large libraries
- Adjusting exposure now keeps the grid layout, date headers and stack badges in place. LightCraft also
  reuses the photo list and sidebar counts when the edit cannot change them.
- Filters such as **Edited** and **Unedited**, sorting by **Edit Date** and smart albums that depend on
  edits still update as you drag. Photo Grid adjusts its rows when cropping or rotating changes a photo's shape.

### Faster Lightroom catalog imports
- LightCraft reads only the parts it needs from supported raw files. In one test, a 38,500-photo catalog
  with 1.1 TB of originals on a USB SSD imported in about two minutes, down from about half an hour.
- Photos appear batch by batch while LightCraft prepares the rest in the background. Cancelling keeps
  the photos already added. Importing the catalog again continues and adds its collections.

### Run face models on the CPU only, chosen during a check
- When the switch was turned on while LightCraft was still checking the GPU for a face model, the model ran on the GPU
  anyway once the check ended. It now stays on the CPU.
- The check of a recognition model that was replaced meanwhile no longer decides what **Settings** and `faces.gpu` say
  about the new one.

### Rotating a photo with faces no longer rewrites the whole face file
- After Rotate Left/Right on a photo with recognized faces, LightCraft wrote the library's whole face file again,
  hundreds of megabytes in a big library, while the window waited. It now adds only what changed.

### Grain inside a mask
- Each mask has a Grain slider (0 to 100), in its Effects group, that adds film grain where the mask is, fading with its
  edges and Amount, on top of the Effects panel's Grain. Size and Roughness stay the Effects panel's, as in Lightroom
  Classic. Effect presets carry it, and Lightroom's `LocalGrain` is imported. Photos without local grain render as
  before.

### Mask section eyes
- The Light, Color, Effects, Detail and Point Color groups of the selected mask each have an eye on their header, like
  the Edit panel's (`mask.sectionEnabled` for agents and scripts). It switches that group's adjustments off without
  resetting them, and back on; the sliders and values stay.

### Point Color inside a mask
- Each mask can carry its own Point Color samples (up to 8, the same Hue, Saturation, Luminance, Variance and Range as
  the photo's), in a Point Color group of the selected mask: the eyedropper (which also works in the full-screen
  preview), the samples and their sliders; no Visualize range yet. Agents and scripts use `mask.pointColor.pick`,
  `.set`, `.delete` and `.clear`. The samples apply inside the mask, fading with its edges and Amount, like Lightroom
  Classic's mask Point Color, and are rendered on the GPU. Lightroom's `LocalPointColors` is reported when a sidecar has
  it, not imported. Photos without mask Point Color render as before.

### A Curve in every mask
- Masks have a Curve of their own (issue #1932): open the Curve group under Light in a mask's adjustments. It is the
  Tone Curve's editor with the RGB, Red, Green and Blue point curves (click to add a point, drag it, double-click to
  remove it, double-click a channel to reset it) and the same Point Curve presets, so a curve saved from the Tone
  Curve can be used in a mask and the other way round. It works inside the mask only, faded by its feather and
  Amount, on the rendered tones after the photo's own curves. The group's eye switches it off without losing its
  points. Local adjustment presets don't keep it yet.
- Catalog format 38 introduced `Mask.curve`. A LightCraft version that predates format 38 refuses a library with that
  format or later. While a library can't be upgraded, a mask's curve is refused rather than saved where an older
  version would lose it. XMP sidecars keep a second copy of the curves, so they come back after an older version has
  saved the file.

### A folder's menu has one order, in Folders and in Local
- Right-clicking a folder in Folders or in Local opens a menu in the same order, in groups: what it does with the
  library's photos (Synchronize Folder…, Locate Missing Files…, Find Missing Photos Here), then reorganizing the disk
  (New Folder on Disk…, Rename Folder…, Move Folder To…, Move Selected Photos Here), Set Color Label, Show in Finder,
  and removal last. A disk's row and a Local place keep that order with the groups that apply to them.
- An item that can't apply right now is grayed out, and its tooltip says why, instead of disappearing: Move Selected
  Photos Here until photos are selected, Synchronize Folder… in Local for a folder with no library photo, Keep in
  Local on a place already kept, Remove from Local for a folder inside a place.
- A folder row that holds other disks as well (such as a Volumes folder with a disk mounted below it) has no Move
  Selected Photos Here at all, as dropping photos on it is refused too.
- Show in Finder on a folder, and Keep in Local, now say why when they fail.
- Rename Folder… in Local starts from the folder's own name on disk, as in Folders.

### AI masks follow a profile you import again
- Import a new version of the profile a photo uses, and the next Subject, Background or Object selection looks at the
  photo as it is now. Before, it could still work from the picture the old version gave.

### Copy as DNG no longer holds back later changes in an older library
- When a library from an earlier version could not be upgraded (its folder couldn't be written, for one), an import with
  **Copy as DNG** still went through, and ratings or titles given after it were not saved. The import now stops before it
  copies anything and says why. Importing without **Copy as DNG** still works, with one exception: adding a raw again
  restores its deleted DNG, and if the library has no record of the raw that DNG was made from, the restore has to record
  it. While such a library can't be upgraded, that import is refused too and adds nothing to the library (issue #6822).

### Copy as DNG and Photo Merge no longer drop the infrared look
- **Copy as DNG** wrote the camera's ordinary colours into photos whose sidecar or preset turns on **Infrared camera
  look**, without a word. Those raws are now copied as they are, and the import says so. It also says when a raw could
  not be converted for another reason.
- **Photo Merge** did the same to the merged DNG. It now refuses photos with the look on and says which one.
  **HDR for Each Bracket Set** goes on with the other sets, and the message after each later merge of the batch still
  says which set was refused, or how many were.

### A replaced monitor profile is noticed (Windows)
- When a monitor's colour profile was replaced by one of the same size with the same date, for example by a tool that
  keeps the file's dates, previews kept the old profile until LightCraft was restarted. They follow the new one now
  (issue #6596).

### lightcraft-cli render refuses export options it can't use
- `lightcraft-cli render --opt preset=…` wrote the file without the export preset and said nothing. The options for
  the file's name and folder (`naming`, `conflict`, `dir` and the like) were left out the same way. `render` now stops
  and names the option; `lightcraft-cli run` with `app.export` takes them all, except `background`, which only the
  desktop app acts on (use `lightcraft-cli run --connect`; the first reply says the export was accepted, not that it
  is finished).

### Camera profiles from Panasonic, Olympus, Pentax, Samsung and other raws
- `lightcraft-cli calibrate` found nothing in a folder of Panasonic RW2 files. It now reads every raw format whose colour
  LightCraft fits to the camera's own JPEG: RW2, RWL and Panasonic's RAW, ORF, PEF, SRW, ERF, MRW and SR2 besides the
  Sony, Nikon, Fujifilm and Canon ones (issue #4061).

### A new camera profile shows on photos you have open
- When `lightcraft-cli calibrate` wrote a new profile for a camera while the app was running, raws already open kept
  their old colours, and editing one could keep the old colours for good, even after a restart. Now they are read
  again with the new profile (issue #6670).

### Saving works while another program briefly has the file open (Windows)
- An XMP sidecar, a settings file or the library could fail to save with "Access is denied" when a virus scanner or a
  backup tool had the old file open just then. LightCraft now tries again for a moment first (issue #6940). The app's
  own settings file (`ui.json`) waits the same way (issue #7092).

### A release over a floating panel no longer changes the map underneath
- In the Map view, letting go of a photo, a pin or a saved location's handle over a floating panel used the map
  position hidden behind the panel, and a photo let go over a panel covering the Saved Locations list went to the
  location behind it. Now nothing changes there, as over the map's toolbar.

### A Lightroom import shows what it does after reading the photos
- After reading the photos, importing a Lightroom catalog looked for the XMP sidecar of each one by asking the disk for
  up to a dozen file names, and counted nothing meanwhile: with tens of thousands of photos on a slow drive the window
  stood at "0 of 31503 · Adding photos…". Now it lists each folder once, and both the folders and the
  sidecars are counted (issue #6971).

### Clipping warnings for shadows and highlights on their own
- Each of the two buttons in the corners of the histogram now switches its own clipping warnings: the left one those for
  shadows, the right one those for highlights. **J** and a click on the histogram itself still switch both together
  (issue #6890).

### LightCraft knows how much memory a Windows computer has
- On Windows, LightCraft now reads the computer's memory, as it does on macOS and Linux, and the memory limit of the
  job object it runs in (a container, a CI runner, a launcher or sandbox) when that is less (issue #3652).
- The automatic size in Settings ▸ Performance ▸ Memory for caches is now a quarter of that memory, at most 1.5 GB. It
  used to be 1.5 GB on every Windows computer; one with less than 6 GB now gets a smaller cache. Choose a size there to
  set one yourself.
- **Photo Merge** plans for that memory instead of assuming 8 GB. A panorama can be larger on a computer with more, and
  smaller on one with less. A merge that can't fit is refused with a message.
- An export enlarged past the photo's own size is refused when it needs more memory than that. The 32-bit version doesn't
  refuse one when that memory, after any job object's limit, is 4 GB or more.

### Merges use the memory they can get under a memory limit (Linux)
- In a container, or with another memory limit set, photos read more than once stayed in the file cache and were counted
  as used memory, so a photo merge could be made smaller or refused although it would have fit. The system can take that
  cache back at any time, and it counts as free now (issue #6956).

### Settings ▸ Faces follows the GPU rendering preference
- With **Use the GPU for rendering** off, Settings ▸ Faces still named the GPU for the face models, although they ran on
  the CPU. It shows the CPU now, with the reason. Face models loaded while it was off stayed on the CPU until a restart;
  turning it on again now checks the GPU for them (issue #6945).

### Import: a new album's name can be deleted and typed again
- In the import screen, deleting the last letter of a new album's name also switched the album back to None. Now the
  name field stays, empty, and an import started without a name asks for one (issue #7014).

### Lens profiles for EF-S and RF-S lenses on full-frame Canon bodies
- A full-frame Canon body records only the middle of its sensor with an EF-S or RF-S lens, but the lens database's
  profile was applied as if the photo covered the whole sensor. The vignetting correction came out several times too
  strong and turned the corners white. It is now applied for the smaller frame. For photos already in the library,
  select them and choose **Reload from Disk**. That keeps a profile you chose yourself under Optics: there, pick
  another profile and then yours again (issue #7048).

### Catalog format 35 saves the Lens Blur bokeh shape
- Lens Blur's out-of-focus highlights can take the shape Circle (as before), Bubble, 5-Blade, Ring or Cat Eye. The
  shape is saved with the photo's settings, its history and its versions. Agents set it with `lensBlur.bokeh`.
- **Older versions cannot open a library upgraded to format 35**, so they cannot drop a saved shape by saving the
  library again. On desktop, LightCraft backs up the old catalog files in the library folder before upgrading.
  See [how to go back to an older version](catalog-persistence.md#going-back-to-an-older-version).

### Left and Right on a button in the Edit panel no longer change the photo
- After Tab had gone from a slider to a button in the Edit panel, such as 3-Way in Color Grading, Left and Right still
  went to the next photo, as they do on a slider. Now only a focused slider passes them on, also when Tab and Right
  arrive together: a Right that follows the Tab is judged by the control the Tab moved to (issue #7023).

### Cancelling HDR for Each Bracket Set always stops it
- When you cancelled **HDR for Each Bracket Set** at the moment one of its merges finished, the next set was merged
  anyway. The merge that finished is still added, and nothing is merged after it.

### Changing only the letter case of a file name in a folder that can't be listed (Windows)
- In a folder whose files you may change but not list, renaming `img.jpg` to `IMG.jpg` gave `IMG-1.jpg`. It gives
  `IMG.jpg` now, unless the file has more than one name on disk (hard links) or its drive gives no full 128-bit file
  id: then LightCraft can't tell and still numbers the name (issue #6854).

### Left and Right go on working after a photo's right-click menu
- After a photo's right-click menu had been used or closed, Left and Right no longer moved between the photos until you
  clicked in the photo: the menu left the keyboard focus on the photo it was opened on. Now they go on as before, in
  the Detail view, the filmstrip, the grid, Compare and Survey. The right-click menus of people and of the histogram,
  the Tone Curve and the Color Grading wheels did the same and no longer do. A menu opened from the keyboard still gives
  the focus back to where it was opened.

### Build Previews goes on after a camera profile is saved
- A camera profile saved while previews were being built, for example by a calibration running at the same time, made
  every raw photo still to come fail, each after it had been read and rendered in full. These photos are now set
  aside unread and built with the new profile right after (issue #6983).

### Cancelling a quit keeps the photos that wait to be imported
- With tasks running and changes that can't be saved, LightCraft asks twice before it quits. **Quit Anyway** at the first
  question and **Cancel** at the second dropped the photos that still waited to be imported, for example ones opened from
  Finder, without a word. They are imported now (issue #6948).

### Opening a library after an update leaves online-only originals in the cloud
- An update that changes how raws are decoded or how camera looks are fitted renews the Smart Previews made before it
  when the library opens. That downloaded originals a cloud folder keeps online only. Now their older Smart Previews
  stay, and **Build Smart Previews** renews them when you ask for it (issue #7148).

### A Photo Server without encryption says so
- **Settings → Integrations** now says when a Photo Server's `http://` address sends its API key unencrypted, for the
  servers you have added and while you type an address. An `https://` server, or one at `localhost` or a
  loopback address such as `127.0.0.1` or `[::1]`, gets no note (issue #7216).

### Dropping an import looks at its copies again before removing them
- When an import from the Photo Server is dropped, the copies it had made are cleaned up. If another program put its own
  file in a copy's place while the copy was being read, that file was removed. Each copy is now looked at once more
  right before it is removed, and a file that is no longer the copy stays (issue #7208).
- The copies are now read in the background. With many large raws the window stopped responding until all of them were
  read and removed (issue #7209).

### Resetting Lens Blur puts the bokeh shape back
- `develop.resetSection` for Lens Blur reset the sliders but kept the bokeh shape, such as Ring. The shape goes back to
  Circle with them (issue #7206).

### Importing mask effects when the disk is full
- Mask effects that were imported but could not be written to disk were reported only as an error, as if nothing had
  been imported. The import now says what it added, and that it isn't on disk yet (issue #7125).

### Soft proofing with a printer profile whose file is gone
- When the file of the printer profile you proof with was moved, deleted or on a drive that is no longer connected, soft
  proofing couldn't be switched off, and its warnings couldn't be switched. Both work now, with the profile as it was
  read before. A choice that needs the file is refused with the reason, and the controls keep showing what is in use
  (issue #7245).

### Remove: undoing while a pin is dragged
- Undoing with the button still down could make the rest of the drag move another spot. The drag ends now, and the rest
  of it moves nothing (issue #7122).

### Synchronize Folder says what it couldn't take over
- When a photo's `.xmp` file held something LightCraft couldn't take over, such as a crop it couldn't place,
  **Synchronize Folder** only said that the metadata was read. The message at the end now sums up what was left out,
  grouped and capped as after an import; the log has every warning (issue #7232).

### Build Previews no longer keeps a photo without its camera look
- A photo with a measured camera look, whose original was offline and whose Smart Preview was too old to show that
  look, was built without it, and that picture was kept as the photo's preview. Such a photo now counts as failed and
  nothing is kept; build it again once the original is back (issue #7210).

### Converting to DNG beside a virtual copy with a file of its own
- **Convert to DNG** refused a photo when one of its virtual copies used a measured camera look, even if that copy had
  been relinked to another raw and would have stayed as it was. Only copies on the photo's own file count now
  (issue #7207).

### Saving metadata keeps the title of a sidecar LightCraft never read
- With automatic XMP writing on, the first change to a photo whose sidecar was never read (a Lightroom catalog
  imported while the drive was away, a sidecar another app added after the import, or the sidecar of another file the
  photo was relinked to) removed the title, caption,
  keywords and other texts the library had no value for from that sidecar. Now they stay in the file until you give
  the photo a value of its own or read the sidecar with **Read Metadata from File**. Rereading a raw or DNG's
  embedded settings leaves a later sidecar unread. The rating is still LightCraft's (issue #6544).
- Catalog format 45 records which sidecars were read or saved. Older versions refuse to open an upgraded library.

### Reading a crop from a sidecar when memory is short
- To place a crop from an XMP sidecar, LightCraft sets aside memory as large as the photo's file, up to 512 MB. When
  the system couldn't give it, the app could end. Now the app goes on and tries the file's full reading. If that fails
  too, the sidecar's other settings are read, with a warning that the crop was left out (issue #7188).

### Read Metadata from File no longer applies a sidecar that isn't the photo's any more
- If the sidecar naming preference changed while the files were read, or a raw with the photo's name was imported, the
  photo got what the other sidecar said. It is now left as it is and listed as failed, to be read again (issue #7187).
- The same goes for a folder's metadata read in the background: a photo read before such a change is left as it is
  (issue #7271).

### Open Original no longer holds up the window
- Photo ▸ Edit In ▸ Open Original in Other Editor now looks for the original files in the background, so the window
  keeps answering while a sleeping or disconnected drive is asked; the editor starts when the check is done. A check
  that takes long shows in the activity list, where ✕ stops it and nothing is opened. When some of the photos can't
  be opened, the message now says how many were skipped and why (issue #7163).

### Read Metadata from Files

- Read Metadata from Files for a folder no longer runs forever when reading one of the photos fails unexpectedly: that
  photo is listed as failed, with the reason, and the others are read (issue #7259).

### Build Previews no longer keeps the plain picture of a denoised photo
- When a photo's denoised picture was deleted while Build Previews ran, the build kept the photo without the denoise as
  its preview and counted it as built. It now keeps nothing and counts the photo as failed (issue #7260).

### Virtual copies from a Lightroom catalog
- A new virtual copy of a photo you already have no longer lists that photo's **History** steps and **Versions** as its
  own.

### Soft proofing uses exactly the profile you picked
- When a profile's file name ended in a space, such as a non-breaking one, soft proofing looked for the name without it:
  it used another profile of that name, or said the file was missing. The name is now used as it is (issue #7227).

### A call that names an ended interaction starts nothing
- Read Metadata from File, Reload from Disk, Auto, Auto Fix, converting negatives, measuring a roll and Find Similar
  Photos ran in the app although the call named an `interaction` that had ended or never was. They are refused now, as
  every other command is (issue #7190).

### Portrait iPhone ProRAW photos and Camera Local Tone Mapping
- An Apple ProRAW photo taken upright got its **Camera Local Tone Mapping** in the wrong places since 0.22.0: one side
  too bright, the other too dark. The camera's gains are on the right parts of the picture again, also for a DNG with a
  crop of its own. The previews of photos that use it are made again (issue #7278).

### Choosing an aspect that crops nothing leaves other photos' crops alone
- With Auto Sync on, choosing the **Original** crop aspect on an uncropped 6048 × 4024 photo no longer resets the crops
  of the other selected photos, and the photo itself no longer counts as cropped. A few other sizes had the same
  rounding, such as 7728 × 5152 with 3 × 2 (issue #7398).

- On Windows, choosing photos on a camera or phone in the Import Photos dialog says that they have no path there, and
  that **File ▸ Import from Device** imports them. Nothing happened before (#4155).
- **Browse Folder…** in Local, **Copy to** and **Backup to** in the import review, and every other button that opens a
  file or folder say so too when what you chose is on a camera or phone. They did nothing (#7604).

### Hide photos until you restart
- **Photo ▸ Hide Until Restart** (also in the grid's right-click menu) takes the selected photos out of the grid, the
  filmstrip and the map while you cull, without rejecting, rating or removing them. A collapsed stack goes whole. A
  chip above the grid and the label on the photo in Detail say how many the current view would show. Click the chip's × or
  the label, or choose **View ▸ Show Hidden Photos**, to have all hidden photos back. With filters on, a click
  on the label in Detail clears those too. If it named only filters, because they leave the hidden photos out as well,
  click it again once it counts them. Nothing is saved: hidden photos also return when LightCraft restarts or opens
  another library (issue #7338).
- Automation: `photo.hide`, `library.showHidden` and `library.hidden`; `library.state` says `hiddenInView`. In Compare
  and Survey `library.select` refuses a hidden photo.
- Hiding or deleting the photo whose mask or retouching spot is chosen no longer leaves that choice on the next photo,
  where Delete could take away a mask of its own.
- **Remove GPS Coordinates** moved to **Photo ▸ Metadata**, beside Copy and Paste Coordinates.

### A virtual copy relinked to another file keeps its own Upright correction
- Paste, Sync, Paste from Previous and Auto Sync no longer give a virtual copy that was relinked to another file the
  original's Upright correction, or the original the copy's: each was worked out for its own picture. The Upright mode
  and the other Geometry settings are still carried over (issue #7397).

### A photo with very many named faces no longer hangs the app
- A sidecar that names tens of thousands of faces on one photo no longer blocks LightCraft each time the photo's
  people are read, for a search, a rule or the People view: 40,000 names took about half a minute, now a few
  milliseconds. Grouping a very large selection into one stack is quicker too (#2566).

### Export: overwrite only what changed

**If file exists** in the Export dialog has a fourth choice, **Update** (#7309). Exporting a set again then renders
only the photos whose original, edit, metadata, export options or watermark graphic changed since, and replaces their
files. After an update of LightCraft all of them are rendered once more, as it may render them differently, and a file
is replaced only if it comes out different. Update leaves up-to-date files alone and keeps any file this library
didn't export or whose content or identity can't be verified. Update checks an image and its recorded XMP sidecar
together while they still belong to the same photo, even when switching to a format that writes only the image or
recreating a missing image. A surviving XMP that the filesystem recognizes under another spelling is checked before
Update recreates its image. Every conflict policy carries forward a verified sidecar from the same photo when
recreating its image. An image-only overwrite leaves the sidecar with the photo whose export last wrote it.
Update checks the files again just before replacing them and reports an incomplete export if an output it skipped as
identical has disappeared. A save between that final check and replacement can still be overwritten. You can cancel
while Update looks for existing files or while the batch runs. The desktop end message says how many were exported,
up to date and kept. Update works in export presets, as
`conflict=update` in the CLI and as `"conflict": "update"` in automation, whose results now count written, up to date,
skipped and failed photos. The library keeps the record this needs from the first export with this version: files
exported earlier are kept as they are until you export them once more with **Overwrite**. It remembers up to 50,000
of the latest export records that still own files after compaction. A session without a library on disk forgets them
when it ends, so use a library for command-line exports you want to update later.

### Crop says when a photo's stored size is wrong
- Crops are worked out from the size LightCraft stored when it added the photo. When that no longer matches the file,
  a 3:2 crop can come out as a long strip. That happens, for example, when a landscape picture takes the place of a
  portrait one with the same name on a memory card. The Crop panel now says so, with a button that reloads the photo
  from disk, and Build Previews says how many such photos it left without a large preview. For agents, the crop
  commands return a `warning` and `library.buildPreviews` lists the photos as `wrongSize` (issue #7049).

### Pin points to watch their pixel values
- Pixel Values, under the histogram in Edit, can now show several places of a photo at once (#7301). Right-click the photo
  and choose **Pin Pixel Values Here**, or choose **Pin a Point** from the menu on the strip. Each point has a numbered
  ring on the photo and a row with its values, which change as you edit.
- Drag a ring to move it, and use the × on its row to remove it. With the keyboard, Tab to a ring, move it with the arrow
  keys (Shift for bigger steps) and remove it with Delete.
- A point stays on its place in the photo when you crop, rotate or straighten. Points aren't part of the edit, and they
  are gone when you close LightCraft.

### Cancelling a quit keeps an import that had not started
- After Quit Anyway at the question about running tasks, LightCraft may still ask about changes it couldn't save. Cancel
  there now also brings back an import that had its files but had not started yet, with the choices made for it. Its
  photos were left out without a word (issue #7455).

### LUT profiles look the same in every colour space
- With an imported `.cube` profile, a photo exported to Display P3 or Adobe RGB came out with other colours than its
  sRGB export, most of all in greens and yellows, and a photo on a wide-gamut display could look different from its
  export. The profile now gives the same colours everywhere, highlights of an HDR photo included. sRGB exports are
  unchanged (issue #7331).

### Filter the import review
- The import review can show only some of the files it found: by file type, by colour label and by whether they are
  **locked** (read-only, the mark a camera's protect button leaves on the card). **Check All**, **Uncheck All** and
  Shift-click then keep to the files shown; the review says how many checked files are hidden, and **Uncheck Hidden**
  leaves them out of the import. A file the library already has goes by its photo's label and doesn't count as locked;
  with **Import as new**, a deleted photo's file goes by its own. `library.importPreview` takes the same `filter`, and
  `onDeleted` (#7337).

### A background result is not applied after its edit has ended

- **When you or an agent end an edit, background work asked for as part of it no longer lands afterwards.** Read
  Metadata from File, Reload from Disk, Auto Settings, Auto Fix, converting several negatives, measuring a roll and Find
  Similar Photos still applied their result when the `interaction` the call named ended while the files were being
  read. Nothing is applied now, and a message says why (issue #7246).
- **The same now holds for Find Missing Photos and for redoing a Convert to DNG.** An agent's search in a folder or on
  the other drives relinks nothing, and the redo stays available, when the `interaction` the call named ended meanwhile
  (issues #7633 and #7634).

### Reading a folder's metadata keeps edits made meanwhile to virtual copies
- While `folder.readMetadata` reads a folder in the background, an edit of a virtual copy whose photo's file has changed
  no longer disappears when the read ends (issue #7445).

### Find Missing Photos can be stopped
- The searches for missing photos, in a folder and on the other drives, have a ✕ in the activity stack. It ends the search
  at once, also when a network share doesn't answer, which used to refuse every further search until LightCraft was
  started again (issue #7452).

### Import leaves a deleted photo alone when the library has the same picture in use
- With two photos of the same content, one of them in Recently Deleted, importing another copy of the file could offer to
  restore the deleted one and bring it back next to the photo that was there all along. The file now counts as a
  duplicate of the photo in use, in the import review and in the import (issue #7471).

### A batch of commands stops when the editor doesn't open
- For agents and scripts: when **Edit In** made its copies but the editor didn't open them, or a photo got no copy, a
  batch counted the step as done and went on. The same went for **Open Original** when the editor didn't open some of
  the files. The MCP `command_batch` tool, `lightcraft-cli run` and `lightcraft-cli snapshot` now count such a step as
  failed and keep its result, which names what was copied or opened. `command_batch` and `run` stop there unless told to
  go on; `snapshot` goes on and exits non-zero (issue #7405).

### Reading a camera again keeps a library photo's original
- A photo's only file could be deleted, or replaced by another shot of the same name, when a camera connected by cable
  was read again. It happened when the library had added the file from LightCraft's temporary camera folder through a
  link to that folder. Such a file is now recognised as in use and left alone (issue #7088).

### Locate Missing File says when a raw keeps its embedded preview
- A raw shown from its embedded preview is developed from its raw data once a version of LightCraft can read it. When
  you located such a photo's moved file and its old Smart Preview couldn't be replaced, the photo kept the embedded
  preview without a word. A notice now says so, why, and how to try again (issue #7342).

### See where you are in the photos
The bottom bar shows which photo of the grid and filmstrip is active, such as 612 / 1807. It follows the sort order and the filter, and is left out when the window is too narrow for it.

### Skin and red clothes no longer turn yellow in snow photos
- LightCraft learns a raw's starting colour from the JPEG the camera stored in it. A photo of almost only white and blue,
  such as people in the snow, has too little red to learn from, and its few reds, pinks and faces could come out yellow
  or green. Such a colour is now refused, and the photo starts from its camera's profile or measured colour where
  LightCraft has one, or else from the average colour of the cameras it knows (issue #7421).

### The choice of an AI Denoise or face model is saved while another program looks at the file
- On Windows, choosing or removing an AI Denoise or face model, or turning face recognition on or off, no longer fails at
  once when a virus scanner or the search indexer has the settings file open for a moment. It is tried again for a short
  while, as other settings files are (issue #7456).

### Pasted Geometry settings fit the crop with Constrain Crop on
- Paste, Sync and Paste from Previous now shrink the photo's crop to fit its new warp when Constrain Crop is on, as
  moving the sliders does. The Crop tool used to show the old crop, blank corners included. Quick Develop and
  `develop.set` with `ids` do the same (issue #7399).
- When an Offset moves the photo past the crop's centre, the crop now moves onto the photo. It used to shrink to a
  sliver that the picture could miss altogether.

### Updating photos from a catalog adds a History step
- Importing a Lightroom catalog again with existing photos updated replaced a photo's settings but not its History, whose
  last step was then settings the photo no longer had. The new settings are now a History step, and the earlier edit
  stays listed to go back to (issue #7175).

### An import the library refuses says why
- When the library could not take the photos of an import (for example an older library in a folder that can't be written
  to), the message counted them as "not readable". It now says that adding them failed, and why. Photos that were added
  but could not be saved to disk yet are counted as added, with that reason.
- A new album chosen for an import is made with its first photos. An import that adds none no longer leaves an empty
  album behind (issue #6873).
- Copying or moving photos into the library first asks whether the library's folder can be written to, and copies nothing
  if it can't. A slow drive no longer holds the window while it answers, and the import can be cancelled meanwhile
  (issue #6873).

### A person's page no longer offers someone else's faces, nor faces like everybody's
- A person's More faces left out nobody: a face that looked a little like them was offered even when it looked much more
  like someone already named, so when two people look alike, one's page offered the other's faces. And poor faces
  (tiny, blurred, from behind), which look a little like everybody, filled the pages of people with many photos.
  A face is now offered only when it looks clearly more like this person than like anyone else already named, by the
  same margin as name suggestions. The check covers up to 2,000 of the faces most like the person and shares the
  page's time budget with scoring. Rival checks can run a small batch past the deadline so checked suggestions can
  appear while scoring continues. The next pass picks up new embeddings from the scan, and suggestions already shown
  stay visible until they are checked again.
- Settings ▸ Faces ▸ Matching ▸ Ignore a person's odd faces (from behind, misnamed), off by default: a person's faces
  far from their average face (a head from behind, a dark profile, someone else named by mistake) no longer count
  when their page looks for faces like theirs, nor when it checks a face is clearly more like them than like anyone
  else. In a library where one person's 776 faces included 37 such, nearly every face offered on their page was a
  back of a head; with it on, the page offers their face. Fewer suggestions, though, for photos of someone that look
  very different (as a child, thirty years later). Agents: `faces.matching {skipOdd}`.

### A mask of the whole photo
- Masking ▸ Whole Photo makes a mask that covers everything, in one click. Its adjustments go on top of the photo's
  own, so a preset can carry them without touching the sliders, and Subtract or Intersect takes parts out of it: all
  but the sky, for example. Agents and scripts use `mask.add {"kind": "wholePhoto"}`. An older version of LightCraft
  can't open a library this one wrote. The desktop app keeps the old catalog snapshot and log beside the library; the
  browser version keeps no copy. Preferences are not part of that copy, so back them up separately (issue #7298).
- XMP sidecars stay readable by older versions: there a Whole Photo mask is a radial gradient far larger than the
  photo, which covers all of it, and this version reads it back as Whole Photo.

## 0.24.0 (2026-12-24)

### Faces stay on the GPU after it once runs out of memory
- When the GPU had no memory left for a face model's data, every face model went on with the CPU until LightCraft was
  restarted. Now only that model does, and the others keep using the GPU (issue #6600).

### Album dialogs keep to the library they were opened in
- Rename Album left open while another library opened (from the menu bar, or by an agent) renamed the album with the
  same number in that library, and a new smart album was made there with rules that could name that library's albums.
  Both now change nothing and say why, and a new album, folder or smart album from the filter asked for inside a folder
  closes with the library it was asked in.

### No more pink skin and neon greens from a photo with few colours
- LightCraft learns a raw's starting colour from the JPEG the camera stored in it. An indoor flash photo that is mostly
  skin could teach it a colour that fitted the skin but turned blown skin pink and leaves neon green. Such a colour is
  now refused, and the photo starts from the measured colour of its camera where LightCraft has one (a Nikon D800E, for
  example), or from the neutral look (issue #6584).

### A preset's preview on the next photo
- Resting the pointer on a preset or profile now previews it on every photo. After a preview on one photo, the same
  preset on another photo with the same settings and size (the next shot of a series, a virtual copy) showed no
  preview until another preset was hovered.

### Panels scroll again when their column is collapsed to icons
- Opening Tools, Presets or Library from the icon of a collapsed column now scrolls as it does when the column is
  expanded. Before, the mouse wheel did nothing there, and dragging the scroll bar could leave the panel blank
  (issue #6028, #5720).

### Import → Move no longer leaves a pair's shared sidecar behind
- Moving a raw and its JPEG (or any two photos of one name) that share an `IMG_1.xmp` sidecar now removes the
  sidecar from the source once both photos have moved. Before, it could stay behind on the card, reported as kept
  beside a photo that was already gone. It still stays when one of the two is not moved, and when its copy at the
  destination or in the backup folder is no longer the same. A large import in the app moves its files in groups:
  a pair that falls into two groups can still leave its sidecar on the card, and
  the earlier group can report it as kept even when the later group removes it.

### An export preset no longer overrides the size you ask for
- Exporting with a preset and a size of your own, for example `app.export {"preset": "JPEG (Small)", "percent": 50}`
  from an agent or a script, now exports at the size you gave. Before, the preset's own size could win: a built-in
  preset's long edge over a `shortEdge`, `megapixels` or `percent`, and one saved from the Export dialog with a size
  over every size but a `resize` object, `longEdge: 0` (full size) included, with no error. The rest of the preset still
  applies.

### A smart album's summary names its Type, album and import date
- The **Matches:** line of New Smart Album, a smart album's tooltip in the sidebar and `rulesText` in `albums.list`
  now say when the rules are a **Type** of HDR, Panoramas or HDR Panoramas, an album, Recently Added's import
  date, or a fixed set of photos (a Find Similar result). Before, these were left out, so a smart album saved from
  such a view read "all photos" above a count of only some. Which photos match is unchanged. In languages other
  than English the **Matches:** line and the tooltip still leave out the album and the import date.

### Photo Merge counts a photo and its virtual copy once
- A virtual copy is the same file as its photo, so Photo Merge no longer reads that file twice. With a photo and
  its virtual copy both selected, the merge dialog counts them as one photo and the merge uses the photo; the two
  alone are refused as too few to merge. HDR Panorama no longer refuses a selection whose brackets are complete
  because a virtual copy was in it.
- HDR for Each Bracket Set (`merge.hdrBatch`) no longer takes a photo stacked with its virtual copy for a bracket
  set and merges it with itself. Such a photo joins the bracket it was shot in, as an unstacked photo does.

### Slideshow export says when it left photos out
- When a photo can't be prepared for a slideshow export (for example its Denoise model is no longer installed), the
  message at the end now counts it as skipped, as it does for a photo whose file is missing. Before, the export
  finished with fewer slides and said nothing.

### Dragging a tone curve point no longer moves it sideways between close neighbours
- In a tone curve with points very close together (from an imported preset, a sidecar or an agent), dragging a point
  up or down also moved it sideways, to the middle between its neighbours or away from the closer one. It now keeps
  its place, and still can't be dragged past a neighbour.

### An export goes on after a photo that fails
- In the desktop app, `app.export` for several photos without `background: true` stopped at the first photo that
  failed while it was exported (a missing original, for one) and didn't say which files it had written. It now
  exports the rest and lists the failed photo with its error, as the desktop app's **Export** dialog and headless
  exports do. In the web app every export of several photos, from the **Export** dialog and menus too, now goes on
  as well. A photo that can't be prepared (a generated demo photo exported as Original, for one) still stops the
  whole export before anything is written (issue #6736).
- `lightcraft-cli run` and `snapshot`, and an agent's batch of commands, count an export that left photos out as
  failed, so a script still learns of it from the exit status.

### Locate Missing File reads the exposure of a photo that was never read
- A Lightroom catalog import keeps a photo whose file was not there as a record without shutter speed, aperture,
  ISO or focal length. Locate Missing File (`photo.relink`) now fills those empty details from the file it is pointed
  at, and with them an empty map position, flash, exposure compensation, serial number, focus point and capture
  time (so the photo can move in a date sort), as one undo step with the new location; before, they stayed empty
  until Reload from Disk. What the catalog gave is kept, and a position you removed stays removed. A photo that was
  read when it was imported is relinked as before, and Find Missing Photos does not read them yet (issue #3965).

### Exports keep the exposure compensation
- A photo exported as JPEG, TIFF, PNG, WebP, AVIF, JPEG XL, PSD or a DNG of the rendered photo with Metadata set to
  **All** now carries the exposure compensation the camera recorded, beside the shutter time, aperture and ISO.
  Before, it was left out, so other apps showed the export with none. **No camera**, **Copyright** and **None**
  leave it out as they do the other capture settings. Original and raw-data DNG exports are unchanged.

### Recent Keywords keep their numbers after a restart
- Adding a keyword with Alt+1…9 (⌥1…9 on macOS) from Recent Keywords left it under the same number until LightCraft
  was closed, but the saved list had it moved to number 1. Quitting soon after and starting again could find the
  keywords under different numbers than before. Now Recent Keywords come back in the order they were left in.

### Sync and Paste switch HDR off
- Sync Settings, Copy and Paste, and Paste Settings from Previous with the **Light** group now switch HDR off on
  a photo when the photo the settings come from has HDR off. Before, the target took the Light sliders but stayed
  an HDR edit, though Auto Sync already switched it off. Presets are unchanged: one made from a photo without HDR
  leaves HDR as it is.

### Settings say when a face model stopped using the GPU
- When a face model gave up the GPU while it ran, for example because the GPU ran out of memory, it went on with the
  CPU, but **Settings** and `faces.gpu` still named the GPU. They now show the CPU and why.

### Long-named slideshow templates import a second time
- Importing a slideshow template with a long name (about 60 characters or more), when a template of that name is
  already there, now adds it as a copy ending in " (2)", " (3)"… like any other. Before, the import was refused
  with "too many templates named …". The copy's name is shortened to at most 64 characters, number included.

### Pick samples into its own Color Range
- In a mask with more than one Color Range, the **Pick** button of a later one put the picked colours into the first.
  They now go to the one whose button you pressed, and only that button shows as on.

### Export as DNG no longer drops the infrared look
- Exporting the raw data of a photo with **Infrared camera look** on as a DNG wrote the camera's ordinary colours and
  reported success. The export now says that a DNG can't hold the look, as **Convert to DNG** does. Exporting the
  rendered photo, as a DNG or in another format, keeps it.

### Export Slideshow's running time rolls over to the next minute
- The Export Slideshow dialog could show a running time of "0:60", for example for 17 photos at 3.5 seconds each.
  It now shows "1:00".

### Misspelled print colour settings are refused
- `print.set` and imported print templates now refuse an unknown name inside `job.color`, such as `sixteenbit` for
  `sixteenBit`, as they already did in every other section. Before, it was ignored and the command reported success.
  Names inside `job.color.profile` are still not checked.

### Full screen stops loading map tiles
- Opening the full-screen preview or a slideshow over a map no longer leaves the map's queued tiles
  downloading behind the photo: they are dropped a moment after the photo opens. A download already under way
  may still finish. The dropped tiles load again when the map is back on screen.

### An agent's folder scan no longer freezes the window
- For agents and scripts connected to the running app, `folder.scanChanges` and `folder.synchronize` read the folder in
  the background. Before, the window stopped responding until they were done. They show in the activity list, where ✕
  stops them; a stopped one is answered with an error, and opening another library stops them too. A synchronize asked
  for while another one or an import runs is refused, and so is an agent's import while a folder is being synchronized
  (issue #6688).
- The new photos of a folder you browse in Local while a folder is being synchronized appear once that is done.
- A photo you relink or remove while its folder is being synchronized is left as it is, and one you edit keeps the edit
  instead of taking what its sidecar says.

### An imported look's curve fades with its layer all the way to the ends
- A Luminar look (`.lmp`) with a tone curve on a layer below 100 % opacity, whose ends were moved in from the corners,
  was imported with its darkest and brightest parts at full strength. Now they fade with the rest of the curve. Looks
  imported before keep the old curve; import them again to get the new one (issue #6645).

### The Info panel's burst note is translated
- After Assisted Culling, the note that a photo is the best of its burst, or in one, now shows in your language
  where a translation exists. Before, it stayed in English in every language.

### Ctrl+Shift+H no longer starts an HDR merge (Windows and Linux)
- Ctrl+Shift+H ran two commands: it showed or hid the Histogram, and with two or more photos selected it also
  started an HDR merge with the last settings. It is now the Histogram's key only, and HDR with Last Settings is
  on Ctrl+Alt+H. The macOS app keeps its keys; the web app uses the new one on every system.
- On Windows and Linux, giving a command a Ctrl key that a merge command has now takes the key from the merge
  command, as it does for every other command.

### A Location changed in another app is read from the sidecar
- **Read Metadata from File**, import and folder synchronisation now take a photo's **Location** from the sidecar's
  standard property (`Iptc4xmpCore:Location`). Before, when another app had changed it, LightCraft kept the value it
  had saved itself, and the next save wrote that old value back over the other app's.

### Rotated JPEG XL photos get the right size
- A JPEG XL photo stored turned a quarter (a portrait saved sideways, say) was catalogued with its width and height
  swapped, though it showed upright: the size read as landscape and a smart album on aspect ratio filed it on the
  wrong side. New imports get the upright size. A photo imported before keeps the old size until its file
  is read again (Reload from Disk).

### Drag over the photo to pick a range of colours
- With a Color Range mask's eyedropper, drag a rectangle over the photo to pick the colours under it, up to eight at
  a time. A click still picks one colour, ⇧ adds to the samples (a ⇧-drag leaves out colours already picked), and Esc
  gives up a rectangle while you drag. Picking from the photo now goes up to 64 samples (before, five). Agents: `mask.sampleColor` takes
  `x2` and `y2`, the opposite corner of the rectangle (issue #6532).

### Name suggestions follow Rotate Left and Rotate Right
- Face recognition now reads a photo the way you turned it, as Detect Faces already did. A photo that the camera
  stored on its side and you put upright had its faces compared sideways, so it could get few or wrong name
  suggestions, and the background scan could miss its faces.
- While recognition is on, turning a photo reads its faces again, in the background, for the recognition model in
  use. A photo that was already searched is not searched again: **Detect Faces** finds faces missed on the sideways
  picture. Photos turned before this update, or in a session that has not run recognition (such as a single
  `lightcraft-cli` command) keep their old result until they are turned again.

### The Keyword List follows a keyword renamed in the sidebar
- Renaming a keyword from the left panel's Keywords section (right-click → **Rename Keyword…**) left the Keyword
  List in the right panel on the old name: the renamed level folded shut, nothing was picked any more, **−** went
  grey and **+** no longer offered to put the new keyword inside the picked one. Now the pick and the open levels
  move with the keyword, as they do when it is renamed in the Keyword List itself.
- Merging a keyword from the same menu (right-click → **Merge into…**) does the same: the pick and the open levels
  move to the keyword it was merged into.

### A mask component rename left open does not come back
- Closing LightCraft while a mask component's name was being edited reopened that name field on the next launch, on
  any photo with a matching mask. The unfinished rename is now dropped when the app closes.

### Assisted Culling counts a photo and its virtual copy as one shot
- A photo and its virtual copy were grouped as a burst of two look-alike shots, and one of them could be picked as
  the best. By themselves they are no burst now. When there are real look-alike shots, the copy joins the burst its
  photo is in.

### Move the Vectorscope and Waveform where you want them
- Each scope's settings menu can move it to its own column, below the photo view or into a floating window, and back
  under the histogram. A scope in its own panel grows with the panel and stays up with any tool open. Its place is
  remembered. You can also drag a scope's tab out from under the histogram to where you want it, and drag its panel
  back onto the histogram. For agents and scripts, the new `view.scopePlace` command does the same.
  If you save settings in an older version, the scopes return to the histogram when you upgrade again.

### Albums above folders
- In the Albums panel, folders and albums can now be dragged into any order, mixed together: drop an album on the
  top edge of a folder to put it above it, or a folder on the top or bottom half of an album to put it among the
  albums. A list you never ordered still shows its folders first; Sort Contents A–Z goes back to that.
  `album.reorder` takes a `before` of either kind.

### Cancelling a model download works up to the end
- A face recognition or noise reduction model whose download was cancelled while the finished file was being
  checked was still installed and switched on. It is now thrown away, as at any other time.

### View > Before/After ticks the Top/Bottom layouts
- Before/After Top/Bottom and Before/After Split Top/Bottom now have a check mark in the menu while they are on, as
  the other two layouts do.

### The Optics eye switches Defringe in the preview
- With Defringe as the only Optics correction in use, switching the Optics section off or on with its eye left the
  preview as it was until another edit. The preview now follows at once. Exports were already right.

### Keywords with accented names are listed where you look for them
- The Keyword List, the sidebar's Keywords and an exported keyword list now order names as people read them: a
  keyword starting with an accented letter is beside its plain letter (Brno, Čechy, Dálnice) instead of after
  every Z, and numbers in a name count by value (Trip 2 before Trip 10), as Folders already does. `keyword.list`
  returns the same order.

### Scripts: deleting another mask's last component keeps the selected mask
- `mask.component` with `action: "delete"` on the only component of a mask that is not the selected one deletes
  that mask and leaves the selection alone. Before, the selection jumped to the last mask, so a following command
  without an `id` edited the wrong one. The Masking panel was not affected.

### A headless render refuses a photo id that isn't one
- `lightcraft-cli run … ui.render` without the desktop app rendered the active photo, and reported success, when its
  `id` was not a whole number (`id=7.5`, `id=IMG_7`, or `"id": "7"` in a script). It is now an error, as it already
  was in the desktop app. Leaving `id` out still renders the active photo.

### Name boxes find people by any part of their name
- Naming a face now also offers named people whose name contains what you type, so "jane" finds "Doe, Jane" too.
  Names that start with it still come first. This works in the unnamed faces' name box and in the one under a face
  in Detail.

### Saved locations count library photos only
- For agents and scripts, a saved location's `photos` count and the ids from `map.location.photos` and
  `map.folder.photos` (without `inView`) no longer include photos that were only browsed in Local and never added to
  the library. A location folder's `photos` count follows. `inView` still counts the photos in view, so it can be the
  larger of the two while a Local folder is shown. The Saved Locations panel is unchanged.

### Delete All Masks in the Masks panel
- Right-click a mask in the Masks panel and choose **Delete All Masks** (right under Delete Mask) to remove every mask
  of the photo at once, for example after trying several AI masks. It is one undo step, so Undo brings all of them
  back (issue #2466).

### Reduce motion stops the scroll bounce
- With **Settings ▸ Interface ▸ Reduce motion** on, a trackpad or touch scroll that reaches the edge of a list or
  panel now stops there instead of pulling past it and springing back (issue #5737). Only trackpad and touch scrolls
  ever bounced; mouse wheels and scroll bars are not affected. A trackpad scroll that reaches the end of a list inside
  a scrolling panel now carries on into the panel, as a mouse wheel does. With Reduce motion off, scrolling bounces
  as before.

### People: longer lists
- Unnamed faces lists up to 3,000 faces, where it stopped at 600, and **More** on a person's page lists up to 1,000
  look-alikes, where it stopped at 120.

### Move Files to Trash from automation
- `photo.trashFiles` removes the selected photos or the photos named in `ids` from the library and moves
  their files and unshared XMP sidecars to the system Trash. This runs immediately, without a confirmation.
  To do the same for all photos in Recently Deleted, use `library.emptyRecentlyDeleted {"files": "trash"}`.
  Empty Recently Deleted still keeps files on disk by default.
- If a file needs to move and its disk has no Trash, the photo and file stay in place and the result lists
  the photo ID in `noTrash`. A file shared with a photo that stays in the library stays on disk, so the
  selected photo's record can be removed without appearing in `noTrash`. Passing `"noTrash": "delete"`
  explicitly allows permanent erasure on those disks. Undo can restore the library records and recover
  files still available in the Trash. It cannot recover erased files. Where the system cannot tell in
  advance that a disk has no Trash (as on Linux), the first `"noTrash": "delete"` call erases nothing: it
  returns the photo in `noTrash` with a `retryOf`, and erasing needs a second call with that report.
- To retry `photo.trashFiles`, pass the approved photo IDs in `ids` together with the report's
  `retryOf` value and `"noTrash": "delete"`. The report does not select the photos for you.
- For Empty Recently Deleted, pass `retryOf` with `"files": "trash"` and `"noTrash": "delete"` to
  target only reported photos still in the bin. Without `retryOf`, the entire current bin is targeted.
- If a file was replaced or relinked between attempts, check `changedOriginals` in the result. Verify
  each listed photo's current file and get fresh approval before retrying. After restarting LightCraft,
  request a new `noTrash` list before allowing permanent deletion.
- `sidecarsLeft` reports XMP sidecars left behind for originals that moved or were erased. Sidecars stay
  on disk after permanent erasure, when another photo needs them, or when the sidecar move fails.
  If an original's move fails, its sidecars stay with it.
- If Undo cannot put a file back, run Redo, clear the obstruction at the original path, then run Undo
  again. If a new edit discarded Redo, or a failed command left a restore pending outside history,
  clear the obstruction and run `library.retryTrashRestores` in the same session. A pending XMP
  sidecar stays in the Trash until the retry can verify the original at its old path.
- Restore requests do not survive a restart. After an interruption, check the system Trash for missing
  originals and sidecars and put them back manually before repeating cleanup.
- Keep other programs from changing files during permanent deletion. The identity check and removal
  are separate operations. If catalog removal unexpectedly fails after erasure, the error identifies
  the erased originals. `library.lastFailedTrashCommit` lists their IDs, paths and whether each record
  was removed. Neither Undo nor the system Trash can recover permanently erased files.
- If files were erased and the library then can't be saved, the result still comes back, with the reason in
  `notSaved`, in place of an error without it (issue #6624). `lightcraft-cli run`, `lightcraft-cli snapshot` and
  the MCP `command_batch` tool still count that as a failure.
- A home Trash that is a symbolic link you own is used where it leads, if that folder is yours and private
  (or inside a private folder of yours). It takes only files on the disk it leads to; a file on another
  disk, including the disk the link itself is on, uses that disk's own Trash. `files/`, `info/` and a
  disk's own Trash must not be links.
- An external disk can use its own Trash even when the home Trash cannot be created. Moving files to
  the Trash is unavailable on Windows and in the browser.

### Fewer file checks for the Missing Photos count
- With My Photos open, LightCraft checks library files in the background and updates the count as files
  disappear or return. It checks new and moved files as they change. Rating a photo, adding a keyword or
  changing an album no longer triggers another scan of the whole library.
- Full checks start when you open a library and resume five minutes after the previous round ends.
  They pause during imports, import review scans, folder synchronization and Local folder listings.
  Switching libraries stops the previous library’s check.

### See what the White Balance Selector is about to pick
- While the selector is armed, a loupe beside the pointer (or the keyboard cursor) magnifies the pixels it would
  sample and shows their red, green and blue in percent with the current white balance applied, so a neutral spot
  reads equal numbers. Exposure and tone are not included. Options under the White Balance row hide the loupe, set
  the sample size, and keep the selector open after a pick until you press Escape or its button. Agents:
  `develop.wbSample`, `develop.wbPick {size}` and `tool.wbOptions` (issue #6528).

### A Global wheel in Color Grading
- Color Grading has a fifth tab, **Global**, for the wheel that tints all tones at once, with its Hue, Saturation and
  Luminance. Its tint already showed on photos imported with one, but the panel had no way to see or change it. A dot on
  the tab marks a photo whose Global saturation or luminance is not zero, and an eye-off mark on it shows while the
  Global eye hides that wheel for viewing, so the tab says so from 3-Way too (issue #6521).

### `lightcraft-cli merge` stops when a file can't be read
- `lightcraft-cli merge hdr`, `panorama` and `hdr-panorama` now stop with an error that names each file that could
  not be read, and write nothing. Before, they merged the files that were left and reported success, so a bracket
  or panorama could be missing a frame without a word. `hdr-batch` is unchanged.

### Edit In opens the copies it made when a later photo fails
- When Edit In ran on several photos and one of them could not get its copy (a full disk, a file that is gone), the
  copies already made stayed in the library but nothing opened and only the error showed. Now those copies are
  selected and open in the editor, and the message says how many photos got no copy and why. Edit In stops at the
  first photo that fails. Agents: `photo.editExternal` then succeeds with `notMade: [{id, error?}]` beside `copies`
  (the photo that failed, with its `error`, and those not tried after it); it is still an error when no copy was made.
  When the library can't be saved after the copies were made, `notSaved` gives the reason beside them, in place of an
  error without them (issue #6116). `lightcraft-cli run`, `lightcraft-cli snapshot` and the MCP `command_batch`
  tool still count that as a failure. When saving works again, the message keeps saying which photos got no copy.

### Read Metadata from File leaves virtual copies alone
- Photo → Metadata → **Read Metadata from File** no longer replaces a virtual copy's rating, flag, label, metadata
  and develop settings with what its original's XMP file says. A copy's settings live only in the library, so it is
  not read, as it is not saved: the message counts the photos that couldn't be read and gives the reason, and the
  originals in the same selection are read as before.

### Preview a Color Mixer band's range
- Hold **Alt** (**Option** on a Mac) while dragging a **Hue**, **Saturation** or **Luminance** slider to see the
  selected colours against grey. The preview and histogram leave out that band's edits until you release Alt.
  The preview estimates the range from the rendered photo, so strong colour edits or desaturation can change
  which colours appear highlighted. B&W mix sliders have no range preview (issue #3397).

### Agents: the export tool applies its JPEG XL options
- The MCP `export` tool lists `jxlLossless`, `jxlEffort` and `jxlProgressive`, and ignored all three: asking for a
  lossless JPEG XL wrote a lossy one at the default effort and reported success. They now reach the export, as they
  already did through `command_run app.export`.

### Locate Missing File… relinks the photo you chose it on
- Right-clicking a missing photo in a selection and choosing Locate Missing File… now relinks that photo. Before,
  the chosen file went to the active photo of the selection, which could be one that wasn't missing. It also stays
  with that photo when another one is clicked while the file dialog is open, and does nothing, with a message, when
  another library was opened in the meantime. Agents: `photo.locate {"id": 12}` names the photo; without `id` it is
  the active one.

### Copy Before's Settings to After keeps the crop and rotation
- View ▸ Before/After ▸ **Copy Before's Settings to After** and **Swap Before and After Settings** now give the photo
  what the Before side shows: the Before adjustments in the photo's current crop and rotation. Before, they also
  put back the crop and rotation the Before settings were saved with, so a photo cropped or turned since then lost
  its framing (for the default Before, the import state, it went back to uncropped and unrotated).

### Less work for the filter bar while faces are found
- The filter bar's camera, lens, keyword and film lists were made again from the whole library after any change to a
  photo's metadata, such as each photo the background face scan found faces in, or a new title. They are now made
  again only when a camera, lens, film note or keyword changed, or a photo came or went (part of issue #5537).

### Slider drags with Lens Blur on do less work
- Dragging Exposure no longer renders the blur again at every step, unless a mask sets the focus or has a blur of its
  own (it may select by brightness). With the focus on the photo's subject, sliders that come after the blur, such as
  Contrast, also no longer estimate the subject from the whole photo at every step. The picture is the same
  (issue #5346).

### A clearer selection in the filmstrip
- A selected thumbnail in the filmstrip now has a ring set a little apart from the picture, in place of the grey
  cell behind it. The active photo's ring is the heavier one. The grid, Compare and Survey are unchanged.

### Raws can start from the camera's sharpening and noise reduction
- Nikon Z cameras record their Picture Control's sharpening (and, on the Z 8, Z 9 and Z f, its clarity and mid-range
  sharpening) and their noise reduction in every NEF. Turn on Settings → Import → **Use the sharpening and noise
  reduction the camera recorded** and new raws start from the values their file records instead of LightCraft's
  generic ones. A raw that records none, or is shown only from its embedded preview, keeps the usual defaults, and so
  does any single value a file doesn't record. A default preset still goes on top, and Reset returns to that import
  look (the camera's values with the default preset over them). Off by default; photos already in the library don't
  change. Agents: `library.preferences {"import": {"cameraDetail": true}}` (issue #6397).

### Language: Sync with System
- Settings ▸ General ▸ Language has a new first choice, Sync with System. Choosing it switches to the system's
  preferred language right away (the browser's in the web build) and keeps following it each time LightCraft starts.
  Before, a language chosen once was kept for good and nothing went back. A new installation starts with it chosen,
  and choosing any language turns it off.

### The desktop app starts in the system's language
- On macOS, Windows and Linux, a library with no saved settings now opens in the first of the system's preferred
  languages that LightCraft has a catalog for (Russian for `ru-SK`, German for `de-AT`), as the web build follows the
  browser's languages. Before, it opened in English unless `LIGHTCRAFT_LANGUAGE` was set. A language chosen in
  Settings ▸ General ▸ Language is kept as before.

### Rating, flag and colour label changes confirm what happened
- Rating, flag and colour label changes show the same bottom toast from shortcuts, menus and buttons. This includes
  `Shift+X`, `Shift+Z`, `Shift+U`, grid `Shift+P` and `[` / `]`. When Shift or Auto Advance moves on, the toast reports
  what was applied to the photo you just worked on. A refused shortcut shows no toast and leaves the photo unchanged.
- For a batch, the toast counts distinct photos the command acted on, including any that already had the value
  ("Rated ★★★ · 12 photos"). A bracket or backtick step that leaves mixed values says "Rating changed · 12 photos"
  or "Flag changed · 12 photos".

### Undo after the first Custom Order move
- Dragging photos in an album while another sort is on switches the view to Custom Order. Undoing that move now also
  brings back the sort that was shown before it, so the album looks as it did before the drag; redo switches to Custom
  Order again. A sort chosen after the move stays (issue #6373).

### Lightroom catalog imports clear stale edits

- When the import applies an edited photo's catalog develop settings, omitted sliders, masks and crop return to
  their defaults. This clears stale values from cached XMP, file sidecars and existing records. If the catalog
  supplies an invalid or deferred crop, the import keeps the crop it already has and applies the remaining
  settings. Cached XMP still supplies metadata and heal and clone spots. For edited photos without readable
  develop settings, the import continues to use the cached XMP when available.

### Leaving a text field saves your edit
- Edits to Info, Copyright, Creator, the Auto Import album, slideshow text and template names, and effect preset
  names now save even when you hide the field, switch libraries, close the window or quit. Press Esc to cancel.
- If an edit can't be saved, LightCraft stops the close, quit or library switch and shows the error. Correct the
  text to save it, or repeat the action without changing the text to discard it.

### Develop compressed Olympus and OM System ORFs
- Supported lossless ORFs now open with their sensor data. To update a photo previously marked **Preview only**,
  connect the original and open its library or revisit its folder in Local. LightCraft keeps your edits and history
  and updates existing Smart Previews. See [ORF support and recovery](orf-compression.md).

### The grid's thumbnails follow the memory budget, and unreadable files stop filling the log
- The thumbnails the grid and the filmstrip kept off screen were capped at 600 pictures whatever Settings ▸ Performance ▸
  Memory for caches said: a small budget still gave them up to about 400 MB, and a large one never used its room. Those
  off screen are now kept up to a quarter of the budget (the ones on screen stay, over it if need be), so a smaller
  budget keeps fewer pictures off screen and a larger one more.
- A folder whose files can't be read (a drive that went to sleep, a card of damaged files) wrote a warning, with the
  file's path, for every photo the grid asked about, and kept a note of each one for as long as the app ran. The log
  now has the first 20 such warnings and then one a second, saying how many it left out (in a line of its own once
  the failures stop); `LIGHTCRAFT_LOG=debug` still lists every one. The notes, which keep the grid from asking for
  the same file every frame, are kept for the photos on screen, and for 1,024 others at most.
- `ui.inspect` reports the grid's thumbnails and the budget past which the ones off screen are dropped, and
  `library.memory` the photo records of the catalog, which the memory budget doesn't limit (`docs/control-protocol.md`,
  `docs/gpu-pipeline.md`).

### Loading thumbnails look different from unreadable ones
- A grid cell or filmstrip tile whose thumbnail hasn't arrived yet now shows three small dots on its gray placeholder.
  One whose file can't be read still shows its warning icon. The dots stand still (so a Reduce motion setting has
  nothing to stop), and they are left off tiles too small to hold them. A video's placeholder stays plain.

### Custom Order in albums
- Put an album's photos in the order of your story: View → Sort → Custom Order (or the sort menu in the bottom
  bar), then drag photos in the grid; a line shows where they land. Dragging while another sort is on switches to
  Custom Order, as in Lightroom Classic. Without dragging, View → Sort → Move Earlier in Album (⌘⇧←, Ctrl+Shift+← on Windows and Linux) and Move Later in
  Album (⌘⇧→) move the selected photos one place. A stack moves as one, wherever its photos are. The order is saved with the album; photos added later go at
  the end. Rename `{seq}` and export number a selection in this order. Agents: `album.orderPhotos`,
  `album.setPhotoOrder`, `album.moveEarlier`, `album.moveLater`, `library.sort {"key": "custom"}`. Duplicate Album
  (`album.duplicate`) keeps the order, so the copy can be arranged independently. Libraries saved with it can't
  be opened by older versions (catalog format 26).

### Catalog format 27 remembers which raw a DNG came from
- LightCraft now saves a content hash for both the original raw and the converted DNG. This lets Import recognise
  the raw after you reopen the library and lets Restore check that the DNG still matches.
- **Older versions cannot open a library upgraded to format 27**, even if you never convert a photo. On desktop,
  LightCraft backs up the old catalog files in the library folder before upgrading. If it has to defer the upgrade,
  compatible changes can still be saved. Saving a DNG’s origin requires a successful upgrade first.
  See [how to go back to an older version](catalog-persistence.md#going-back-to-an-older-version).

### Photos keep an ISO country code (catalog format 32)
- The Info panel has an ISO Country Code field under Country (two letters, for example FR). It is kept in the library
  only for now, not in XMP sidecars or exported files. Agents: `photo.setMeta {"countryCode": "FR"}`.
- **Older versions cannot open a library upgraded to format 32**, even if no photo has a code: they would drop the
  codes without saying so. LightCraft keeps the old catalog files as for format 27. If it has to defer the upgrade,
  setting a country code, or importing with a metadata preset that holds one, is refused until the upgrade succeeds.
  See [how to go back to an older version](catalog-persistence.md#going-back-to-an-older-version).

### A key for Constrain Crop
- In Help ▸ Keyboard Shortcuts, enable **Show commands without a shortcut** to assign a key to Constrain Crop.
  The key toggles the setting and announces its new state even with the Geometry panel closed. Scripts can run
  `geometry.constrainCrop` (issue #4874).

### Previews are built once
- Background preparation now builds previews at the same size as File ▸ Previews ▸ Build Standard-Sized Previews
  (the Settings → Performance size, else at least 2560 px), so that build skips them instead of rendering every one
  again (issue #3947).
- A library whose photos were prepared in the background before this change is prepared once more, at the new size,
  the first time it is opened.

### Naming faces no longer makes the window wait
- In People, the unnamed faces are put in order in the background. Naming a face takes it off the list at once and the
  others stay where they are until the new order is ready. The comparisons with the other named people are reused.
- While the scan is finding faces, the list is refreshed at most every ten seconds instead of at every photo.

### Views that follow the library
- The grid goes back to All Photos whenever the album or smart album it shows goes away, by whatever way:
  deleting it did already; undoing its creation, redoing its deletion or opening a library whose last view was of an
  album since removed left an empty grid titled "Album". A filter that names such an album lets go of it (and does not
  take it up again if the album comes back), a saved filter naming an album since deleted applies without it, and
  `library.filter` refuses an album that doesn't exist. Opening another library starts with no filter, no target
  album and no "previous photo", as after a restart: they named albums and photos of the library before.
- When an undo takes selected photos away, commands on the selection act on the photos that are left; when none is
  left they are not available, so nothing is recorded and redo still brings the photos back. Rating the selection
  used to fail for all of it when one photo was gone.
- A smart album saved from the view of an album is marked ⚠ when that album is deleted, instead of being
  quietly empty. OK in Edit Smart Album, or Update Rules from Current Filter, saves its rules without the album that
  is gone and clears the mark.

### Smart album dialogs count their photos in the background
- With the New Smart Album, Edit Smart Album or Create Smart Album dialog open while photos are imported or synchronized,
  the dialog no longer counts the whole library on the main thread for each change the library makes. How many photos
  match is counted in the background: the dialog shows "Counting…" until the first count is made, keeps showing the
  last count with an "updating…" mark under it while the library changes, and shows the new count once it is made. If
  a count fails, the dialog says "Couldn't count the photos". This holds for the desktop app whenever it can start a
  background thread; the web version, and a desktop app that can't start one, still count on the main thread. The
  Edit Smart Album view of an album saved to match nothing ("Allow saved rules to match photos") also still counts on
  the main thread.

### Adding a curve point no longer bends the curve toward the pointer
- Clicking the Tone Curve graph to add a point now puts it on the curve at the clicked spot's input value, as in
  Lightroom Classic, so a click no longer bends the curve toward the pointer (LightCraft Classic issue #340). The point
  used to land at the pointer's height, so a click a pixel off the line already bent the curve.

### Sorting a big library by file name is faster
- Every comparison of two file names went through the Unicode lower-casing tables, even for a plain camera name such
  as `IMG_1234.CR3`. The start that two names share in plain ASCII characters is now skipped byte by byte, and the
  rest is compared in ASCII lower case too; only a rest with a non-ASCII character goes through the tables. Numbers in
  names still sort by value, and the order is the same for every name. In a library of 1.66 million photos, measured
  before numbers sorted by value, sorting every photo by file name took about 3.8 s and then about 0.9 s (a view's sort
  of its own photos: 3.9 s and 1.6 s); a sort by capture date, which reaches the names only for photos that tie, went
  from 0.83 s to 0.76 s.

### Auto Fix: light and colour in one click
- Photo ▸ Auto Fix (Alt+Shift+A, also in the grid's right-click menu) does what Auto Settings does and also removes a
  clear colour cast with the automatic white balance, in one undo step, on every selected photo it can read: a photo
  that can't be read (offline, no decoder) is left out and reported. A photo that is already neutral keeps its white
  balance, and a second Auto Fix changes nothing. Auto Settings is unchanged
  (`develop.autoFix`, issue #4856).

### An empty Folders section offers the import
- The sidebar's Folders section, when it has no imported folders yet, now offers Import Photos… and (in the desktop
  app) Import from Folder… as rows under "No imported folders yet", instead of only saying it is empty. Folders' header
  also has a + like Albums' and Keywords', with the same two items, so the import is there when Folders is not empty
  either. Hovering Local's header now says what it is: "Folders on this computer, browsed without adding them".

### Find missing photos on another drive
- File ▸ Find Missing Photos on Other Drives looks for each missing photo at the same path on the other drives: another
  drive letter on Windows, or another disk under /Volumes, /media or /mnt. A library whose drive letter changed, or whose
  photos are on a copy of the disk, finds them again without searching folder by folder. A file is relinked only when
  something proves it is the photo: its content matches (the whole-file comparison, on by default, when the library
  knows it), or both its size and the capture time in its header match. A content match wins over a capture time edited
  since. A file that only has the right name or another capture time, and look-alikes on several drives, are reported
  as not sure and left for you to confirm, never guessed. The relink is one undo step.
- After a Lightroom catalog import, the originals it couldn't find are looked for this way automatically. Both are
  in Settings ▸ General ▸ Missing photos. A catalog gives no file size or content for an original the import couldn't
  read, so a file found for one of those is reported as not confirmed, for you to check with Locate, not relinked.

### Large libraries
- Saving follows what changed, not the size of the library: the catalog file is rewritten once there are at least 2000
  changes since the last rewrite and they have grown to a quarter of its size, where it used to be rewritten every
  2000 changes. Importing 100,000 photos rewrote it 50 times (9.4 GB written); it is now 15 times (2.1 GB). Quitting no
  longer rewrites a large catalog for a handful of changes. In the browser, where every save rewrites the whole log,
  the catalog is still rewritten every 2000 changes. Numbers and the measurements behind them: `docs/catalog-persistence.md`.
  A session that ends without a quit can leave up to 256 MB of log to replay at the next open.

### Moving a folder says where it went
- After Move Folder To…, the message now says where the folder went in plain words, for example Moved “Trip” into
  “Archive”. Edit → Undo moves it back. When library photos went with the folder, it adds “Photos: 12”. The Folders
  tree and Local show the same message, which replaces “Moved; 12 photo(s) relinked” in both. The new message is
  English until its translations are added.

### Explicit export paths honor the conflict policy
- An export to a single `path` now uses the same `unique`, `skip` or `overwrite` policy as a destination folder,
  including a preset's saved policy. Unique keeps existing files and chooses a numbered name in the requested
  folder. An Original export's image and XMP keep the same basename. Read `files[].path` for the chosen destination.
  An explicit path naming a catalogued original, its sidecar or a folder is refused under every policy.

### Save or read the metadata of a whole folder from a script
- `folder.saveMetadata {path}` and `folder.readMetadata {path}` (CLI and MCP) do what Save Metadata to File and Read
  Metadata from File do for the selection, for every library photo imported from a folder and the folders inside it.
  Each run shows a row in the activity stack. With `background: true` the work only advances while the caller runs
  `folder.metadataPump` again and again (the app doesn't yet), and then the row's ✕ stops it between photos: a stopped
  save keeps the sidecars it wrote, a stopped read commits what it read as one undo step. A photo whose file can't be
  written or read is listed in `failed` and the rest go on. The Folders menu items that use them come later.

### Lens profile for photos browsed under Local
- A lens profile can now be chosen by hand for raws you are only browsing under Local, not just those in the library.
- When a lens profile can't be applied, a message now says why.

### Stacks added to albums keep all their photos
- A collapsed stack added to an album now brings every photo in the stack: dragged onto an album, with Add to Album,
  with B (Add to Target Album, the Quick Collection unless another album is the target) and with New Album's Include
  selected photos. B on a collapsed stack that's all in the album takes the whole stack out. This holds when a filter
  hides the stack's top photo too. Before, only one photo went in, and the album still showed the stack badge until
  the stack was ungrouped (issue #4977).

### Automatic sources for spots near a photo's edge
- A Clone, Heal or Remove spot placed near the edge of a photo, or a stroke brushed into an edge, could pick a source
  that reached past the photo and left stripes. The automatic source now stays inside the photo where it can
  (issue #5622). Spots already saved without a source look as they did.
- A Heal or Remove stroke brushed along a long thin feature, such as a cable, could pick a source further along the same
  feature and copy it back. The automatic source now keeps off the stroke's own path and is matched along the whole
  stroke (issue #5832).

### Saturated colours keep their depth with imported camera profiles (process 23)
- A camera profile you import (a `.dcp` file) that brings its own tone curve now applies that curve to each colour
  channel instead of to brightness alone, the way the profile was made to be applied. Saturated colours under a
  contrasty profile, such as red fruit in flash light, no longer come out paler and lighter than intended. This is
  rendering process 23: photos you already edited keep their look until you choose Photo ▸ Update to Current Process.

### Lens profile list ordered by make and focal length
- Settings ▸ General ▸ Lens profiles has a new "Lens list order". "By make and focal length" lists Optics ▸ Lens
  Profile by lens maker, then shortest focal length, so a maker's older and newer names for one lens family (a
  "Zoom-Nikkor" and a "Nikkor" 24-70mm) are listed close together. "By name" is the default and lists them as before.

### Older Nikon raws open with their own white balance
- A Nikon D70 raw could open nearly colourless with a green cast, because the white balance it records was not read
  (issue #6035). It is now read, so the photo opens close to the camera's JPEG; thumbnails and smart previews are
  redrawn.

### Colour edits and floating-point DNGs
- A black-and-white photo no longer changes with Color Mixer settings left over from when it was in colour.
- A floating-point DNG that LightCraft writes stores its white level as a whole number, as the DNG format requires,
  so strict readers accept it.

### One Enter Full Screen row in the macOS View menu
- On macOS the View menu showed two "Enter Full Screen" rows: LightCraft's and the one macOS adds itself (not with
  LightCraft in German). Now there is one, LightCraft's. It reads "Exit Full Screen" while the window is full screen
  and uses the system's key, ⌃⌘F, instead of ⇧⌘F. Windows and Linux are unchanged (⇧Ctrl+F). (A `--memory` session
  doesn't change the setting that switches macOS's row off, so on a Mac where LightCraft only ever ran that way,
  macOS's row stays. When a launch argument or an installed profile keeps macOS's row on, LightCraft says so at
  start.)

### Captions from a Lightroom catalog
- A Lightroom catalog import now also reads captions from Lightroom's own IPTC table, so a photo whose cached XMP
  lacks the caption Lightroom shows gets it. Before, captions came only from the XMP Lightroom caches inside the
  catalog, which often doesn't have them (issue #4043).

### The Before view no longer shows your edits while it renders
- Switching to an edited photo with Before showing (the Before view, Side by Side, Top/Bottom and both wipes) no
  longer shows the edited photo on the Before side until the Before render arrives. Only a thumbnail rendered from
  the photo as it is, while that is its Before state, stands in for it; otherwise the Before side says it is
  rendering, or shows why its render failed and how to try again (Reload from Disk, or Locate Missing File when the
  original is offline). In the wipes the edited view stays on its side of the line (issue #2248).

### Your own crop aspect ratios
- The Crop panel's aspect menu keeps ratios you save under a name: type the width, height and a name in the Custom
  rows and press Save. Edit List at the bottom of the menu reorders and deletes them and hides built-in ratios you
  don't use (Free and Original always show). The list is the same in every library. Picking a saved ratio puts its
  name on the aspect button. Agents driving the app reach the same list with `crop.aspects`,
  `crop.customAspect.save`, `crop.customAspect.delete`, `crop.customAspect.move` and `crop.builtinAspect.hide`; a
  `lightcraft-cli` or MCP session keeps its own list only while it runs (issue #1854).

### Only you choose the program Edit In starts
- A control-channel or MCP client can no longer make LightCraft start a program of its choosing (issue #2551). Edit In
  and Open Original in Other Editor accept an editor named by automation only when it is the one set in
  Settings ▸ External Editing, or PhotoCraft. Automation can't change those two settings either: `ui.set` refuses
  them, and nothing it types or pastes into their fields stays. Type your editor there yourself, as before.

### Library files are never read or locked through a link
- Opening or checking a library no longer reads or locks a file through a symbolic link at a catalog file's name
  (issues #2552, #2122). Links at `catalog.snap`, `catalog.log` and the settings files such as `prefs.json` are no
  longer read, so a private file can't be copied into the library as a damaged settings file, and a link at
  `catalog.lock` is no longer locked or, when dangling, created. Appending to `catalog.log` and cutting it back, which
  already refused a link, now also refuse one put there while the file is being opened. A link, or anything else that
  isn't a regular file, at a catalog file's name keeps the library from opening, with a message naming it, until it is
  removed. At a settings file's name it is left alone: the defaults are used with a warning, and that file isn't
  overwritten until the link is removed. At `catalog.lock` the library still opens, but without its lock, so a
  second program could open it too until the entry is removed; a warning names the file and says to remove it. A hard
  link is a regular file and is used as before.

### Go back to where a photo's History starts
- A photo's first edit in History now also lists an **Import** step at the bottom: the photo's settings before that
  edit. Click it to go back to them; the later steps stay listed until the next edit, as with any History step. Photos
  that already have History keep their list as it is (issue #4203).

### Preset groups of your own
- ⋯ → New Group… makes a group without moving a preset: it stays listed while empty, and is saved with the library.
- A group of your own has Rename… and Delete Group… on its header. A group with built-in presets offers neither.
- Add to Favorites on any group's header, built-in ones included, stars it and lists it above the other groups.

### Exposure no longer burns out JPEGs (process 22)
- Raising Exposure on a JPEG, PNG or TIFF used to turn every tone it lifted past white flat white, so a small
  move could ruin the highlights. It now brightens the shadows and midtones by the full amount and eases the
  highlights towards white, keeping their detail. Raws and darkening are unchanged. This is rendering process 22:
  photos you already edited keep their look until you choose Photo ▸ Update to Current Process.

### Quieter date headings in the photo grid
- With Group by Date set to Automatic, days with only one or two photos that sit next to each other in the same month
  now share one heading instead of each getting their own, such as "September 2026" or "September 2026, 1–18". Days
  with more photos keep their own heading, and choosing Day, Month or Year yourself works as before.

### A few consistent text sizes
- Text in the Edit and Info panels now comes in a few consistent sizes, and small text is slightly larger.
- Menus, buttons and other controls across the app follow.
- The About dialog's font credit names the embedded craft-fonts as one group instead of listing every family, so
  the dialog fits a short window at the larger text size (issue #5114).

### `library.groups` follows the grid in Recently Added and Recently Deleted
- In Recently Added the command now returns import-date headings, as the grid shows, and in Recently Deleted it
  returns none (issue #5926).

### Lens profile corrections for strongly distorting zooms
- Raws from the Sony E PZ 18-105mm F4 G OSS between about 19 and 24 mm showed "No lens profile found" because the
  barrel distortion could not be fitted closely enough. A strong distortion now accepts a slightly looser fit, and
  raws remembered as having no profile are read again when a library opens (#4208).

### Canon RF 24–240mm lens profile corrections at 24 mm
- A raw taken at 24 mm with the Canon RF24-240mm F4-6.3 IS USM could show "No lens profile found" even with the
  matching lens database installed, because the distortion and the shading did not fit the correction's error limits
  at f/4 and f/8. The distortion fit now tries a second fit weighted toward the largest errors (the same fit for all
  three colour planes), and strong shading that a gain curve cannot follow is kept as the measured attenuation
  instead. LightCraft retries missed profiles when the original is available. If an automatic profile has only
  distortion or only shading and the database offers both, it also checks for the missing correction (part of #329).
- Catalog format 20 stores strong lens shading as attenuation. Older versions can no longer open a library after
  it has been upgraded to format 20. If LightCraft cannot make the backup, it defers the upgrade and older
  versions can still open the unchanged library. While the upgrade is deferred, strong shading found automatically
  waits for it, so the library stays readable by the previous version as far as lens shading goes.

### Highlights adapts to each photo's tonal range (process 18)
- Highlights now adapts to the photo: on a photo with a wide range from its darkest to its brightest tones it
  recovers more and reaches further into the upper midtones, and on a flat photo it acts more gently. A zoomed-in
  view, a preview and an export of the same photo get the same result. A black border or backdrop no longer makes it
  overreach.
- Shadows takes its full amount again: process 13 eased it off at large amounts, which on process 18's Lightroom
  base curve left Shadows +50 and +100 too weak.
- This is part of rendering process 18: photos you already edited keep their look until you choose Photo ▸ Update to
  Current Process. See [Highlights relative to the frame's range](hs-range.md).

### A default base curve for camera profiles without one (process 18)
- A raw developed with an imported camera profile that has no tone curve of its own, such as Adobe Standard, now gets
  a default base tone curve, applied hue preserving, instead of the tone of the camera's JPEG. Panasonic Lumix S9,
  S5, S5 II and S5 IIX raws (RW2) have a measured exposure offset; other cameras get the same curve without one, so
  they can come out a little lighter or darker. This is part of rendering process 18: photos you already edited keep
  their look until you choose Photo ▸ Update to Current Process. See [The default base curve](default-tone.md).

### Colour Grading wheels reach different tones and spare colours already leaning their way (process 18)
- The colour grading wheels now tint with a strength and direction that depend on the wheel's hue, reach different
  tones (the shadows wheel spares the deepest blacks and reaches into the midtones, the global wheel acts most on the
  midtones), and give less tint to colours that already lean its way, so a warm grade no longer oversaturates warm
  colours. Blending, Balance and Luminance change with them. This is part of rendering process 18: photos you
  already edited keep their look until you choose Photo ▸ Update to Current Process. See
  [Colour Grading](grading-stage.md).

### Colour mixer bands in new places, stronger at large amounts (process 18)
- Each band of the colour mixer now covers different colours (a red-orange such as skin answers to Orange, Blue
  reaches further towards aqua and purple), and Hue, Saturation and Luminance act more strongly at large amounts
  than at small ones. The mixer now works before Whites, as in Lightroom, where it used to come after it. This is part
  of rendering process 18: photos you already edited keep their look until you choose Photo ▸ Update to Current
  Process. See [The colour mixer](mixer-stage.md).

### The mouse's Back and Forward buttons go to the previous and next photo
- The side buttons of a mouse now run Previous Photo and Next Photo, the commands ← and → run by default: Back shows
  the previous photo and Forward the next one, in Loupe and Develop as in the grids, slideshows and the map. Before,
  LightCraft ignored them. They keep these commands when the arrow keys are reassigned. Like the arrow keys, they do
  nothing while a dialog or a text field has the keyboard, and they also do nothing while a menu is open or a drag is
  under way. Pressed over a slider or another control, they only change the photo: the control under the pointer is
  left as it was.

### The update prompt's What's new link opens the release notes
- In the window that offers a new version, the What's new link (and Download, where the update can't install itself)
  did nothing on the desktop app: they asked egui to open the page, which this build of the app can't do on its own.
  They now open in your browser, as LightCraft's other links do (issue #3689).

### The People view follows the folder or album you are in
- People lists the named people and unnamed faces of the photos the view shows: the folder, album, Picks or Recently
  Added chosen in the sidebar, narrowed by the filter bar (issue #2516). The source's name follows the Named People
  title. Before, the cards only followed the filter bar and Unnamed faces listed the whole library, so naming the faces
  of one shoot meant scrolling past everyone else, and Show photos for someone from another shoot gave an empty grid.
  All Photos, Missing Photos and Recently Deleted list everyone in the library, narrowed by the filter bar, which now
  narrows Unnamed faces too.

### Convert Negative
- Photo ▸ Convert Negative renders a scan of a film negative as a positive, with a Simple and an Advanced panel, film
  presets, film base and gray point selectors, and a choice of whether the measurement balances the scene to grey or keeps its colour. The conversion is part of the photo's edit, so it can be copied
  to the other frames of a roll, synced, saved in a preset and undone. See [Convert Negative](convert-negative.md).
- Crop to Frame in the Convert Negative panel finds the exposed frame of the scan, crops to it (turned by up to 10°)
  and measures the scan again in the same step. The Film holder method reads the holder, the sprocket holes and the
  standard frame sizes of 35 mm and 120 film (the Film format choice states the format, or Auto detects it) and
  declines when unsure; the Picture method reads the picture against the film base, for scans with no film structure
  such as a flatbed scan of one frame. Auto tries the holder first.
- Convert Negative acts on the selection: every selected frame that is not yet converted, shown and measured is converted and measured on its own scan, in one undo step, and the app says how many frames could not be measured. A frame already converted, shown and measured is left as it is.
- Copy Settings, Sync and Create Preset list **Negative Measurement** apart from **Convert Negative**, both ticked by default. Pasting the conversion alone keeps each frame's own measurement and measures a frame that has none.
- **Measure Selection as a Roll** measures the selected frames together and gives every frame that gave pixels that one measurement (`develop.negativeRoll`).
- The Advanced panel adds Border (how much of each edge the measurement leaves out, measured again when you release the slider), Color Separation, highlight, shadow and mid-tone tints (Hue, Amount and, for highlights and shadows, Reach) and Highlight and Shadow Roll-off. Border is `develop.negative`'s `border`; the others are `negative.*` controls. All are part of the photo's edit, and at their defaults the picture does not change.
- The catalog format is now version 24 (the new Convert Negative controls). Once this version has opened a library,
  older versions refuse it, as with every format change.
- An import that converts a negative (an import preset, a default preset, Auto Import or a sidecar) measures each scan that has no measurement of its own, on the import's worker, and an Auto white balance is worked out on the measured positive. A frame with no tonal range imports converted without a measurement, and the import says so (`notMeasured`).

### Close or group panels from their tool icons
- Right-click Presets or a tool icon to close its panel or move it into the other panel's tab group.
  Click the icon to reopen its panel at its saved place.

### Film stock, film camera and film lens
- Scanned film can record the stock it was shot on, the camera that exposed it and that camera's lens: three fields
  in the Info panel's new Film group, also for several selected photos at once, with the values already in the library
  a click away. They are kept in the XMP sidecar, copied with the other metadata, and found by the filter bar, text
  search and smart album rules.
- Exports carry the film fields in their XMP, as far as the metadata setting allows: All writes the three, All except
  camera writes the film stock only, and Copyright and None write none. AVIF files hold no XMP, so they carry no film
  fields. The export dialog's **Film camera and lens in Exif** option, off by default, writes the film camera and lens
  as the file's camera model and lens, keeping the scanner's own in the XMP so importing the file again restores it. It
  works only with the All setting and not for AVIF.

### Lightroom catalogs import into libraries on exFAT drives
- Importing a Lightroom catalog into a library on an exFAT or FAT drive (or a network share without hard links) no
  longer fails with "cannot atomically publish archive: Operation not supported": the recovery archive in the
  library's `Interop` folder is saved another way that still never replaces an existing archive. When the archive
  can't be saved at all, the import goes on and warns, naming the folder, as documented. An `Interop` folder that can't
  be written to at all (or is a link) is refused before any photo is imported, naming it, since the import index must
  be saved there; a failed import-index write now names the file instead of reporting "invalid parameters".

### Background previews wait for the face scan
- While faces are being found, the background preparation (Settings ▸ Performance) no longer builds the previews of
  every photo in view at the same time: both decode and develop each photo, and side by side they slowed the scan and
  the window. A preparation already under way pauses, and the previews are built once the scan is done, also when you
  are back in the grid by then (issue #5466).

### Show in Folders lands on the photo
- Photo ▸ Show in Folders, and the same item in a photo's right-click menu, now make that photo the active one in its
  folder. From a multi-selection that is the photo you right-clicked, and the selected photos in that folder stay
  selected (issue #3455).
- The grid and the filmstrip scroll back to the photo, also when its folder was already shown and you had scrolled away
  (issue #3456).
- A photo hidden under the top of a collapsed stack is shown: its stack opens (issue #3457).
- When the filter bar hides the photo in its folder, Show in Folders says so and asks you to clear or change the
  filter, instead of showing the folder without a word. In the Map view, when its Location Filter hides the photo,
  the message says so and asks you to set it to None.

### A taller filmstrip
- Drag the filmstrip's top edge up to make it taller, with bigger thumbnails and easier-to-read stars, as in
  Lightroom; double-click the edge for the usual height. From the keyboard, Tab to the edge and use Up and Down,
  Home for the usual height and End for the tallest. LightCraft remembers the height (issue #4110).

### Exports wait their turn
- Starting an export while another is still running no longer fails with "an export is already running": the new
  one waits as a "Waiting to export" row in the activity stack and starts as soon as the one before it ends.
  One that adds to Apple Photos also waits while another import holds Photos. ✕ on a waiting export drops it. Each
  export uses the photos as they were when you asked for it (issue #2965).

### Report a Bug
- Help ▸ Report a Bug… (issue #1015), next to Send Feedback…: describe what happened and LightCraft saves a report
  file with the system info and the logs (up to the last 4 MB of each), shows it in Finder or Explorer, and opens a
  new GitHub issue in your browser filled in with what happened, the system info and the end of this run's log, for
  you to check, attach the file to and submit. Your home folder and photo file names are hidden unless you untick the
  box, and the dialog previews the issue and lists the logs the file takes. LightCraft uploads nothing itself; the
  issue's text reaches GitHub when its page opens.

### Opening a library says so
- Choosing a library in File ▸ Open Recent Library, or in the Open Library dialog, now closes the menu and says
  which library is opening until it is open (issue #2718). A large library used to open with the menu still on
  screen and no sign of what was happening, so the app looked hung. An error opening it shows as a message.

### Colour labels from a Lightroom in another language
- Import Lightroom Catalog… and XMP sidecars now keep the colour labels of a Lightroom Classic used in German, French,
  Spanish or Italian, whose default label set names the colours in that language (`Rot`, `Jaune`, `Verde`, `Viola`…).
  Before, those photos came in with no label (issue #4560).

### A new sort order or a reshuffle keeps your place
- Choosing another sort, flipping its direction, pressing Reshuffle or changing the date grouping no longer leaves the
  grid scrolled to where the photos used to be. If the active photo was on screen, the grid scrolls to wherever it
  landed (the filmstrip follows it too); if you had scrolled away from it, the grid starts at the top of the new
  arrangement. Rating or editing a photo under a sort it affects still never moves the scroll position.

### Memory follows a container's limit
- On Linux, LightCraft now sizes its caches from the memory limit of the container, Flatpak, systemd scope or CI
  runner it runs in, when that is less than the computer's memory (issue #3072). It used to size them for the whole
  computer, so it could use more than the limit allows and be stopped. Photo merges, and exports enlarged past a
  photo's own size, also check against the limit whether they fit in memory.
- The automatic size in Settings ▸ Performance ▸ Memory for caches is a quarter of that memory, at most 1.5 GB, and
  it no longer has a 256 MB minimum. So on Linux and macOS, a computer with less than 1 GB of memory gets a smaller
  cache than before: 128 MB with 512 MB of memory, where it used to get 256 MB. On Windows the automatic size is
  still 1.5 GB.

## 0.23.0 (2026-12-13)

### Profile XMP files import as profiles
- A creative profile shipped as an XMP file (`crs:PresetType="Look"`) is now imported as a profile, from Import
  Profiles and from Import Presets, alone, in a folder or inside a zip pack, instead of becoming a preset that
  listed its colour table as "not carried over". Its own settings apply at the profile's Amount, and presets of the
  same pack that name it (by UUID, else by name and group) pick it up in either order. Its colour table applies
  too, in the table's own colour space and within the Amount range the file allows; a table that is damaged or of a
  kind not known leaves the profile with its settings, and the import says why in one line (issue #1001).
- A profile file that also carries local adjustment fields stays a profile; a zip's damaged entry is reported next to
  what the zip gave; a profile made for one camera is offered for that camera's photos only (and for photos whose
  camera isn't recorded, which keep the profile they name), Sync, Paste, Auto Sync,
  presets, importing with a preset and reading a sidecar leave other cameras' photos their own profile and Amount and
  say how many, and Apply Settings JSON refuses it for another camera's photo as Set Profile does; a photo using such a
  profile names it in its XMP sidecar; and an export under way keeps its profiles when another library opens.
- A profile whose file can't be read when the library opens (an offline drive) says so once, in its menu entry and
  in the profile browser, and gets its colour table back on a later open; colour tables take less memory and no
  longer make first renders wait on one another.

### The loupe stays smooth in a big library
- Opening the loupe and stepping through photos no longer freezes the window for seconds in a library of many photos
  (about 2.4 s at 100,000 photos). The filmstrip and the photos prepared ahead used to copy and search the whole
  view on every frame, and the first steps started the background preparation (Settings ▸ Performance), which planned
  every photo in view in one go. They now work on what the filmstrip shows, and the preparation plans a few hundred
  photos per frame (LRC-PERF-PREP). The "Preparing photos in the background" row shows while they are planned, with no
  count until the photos are planned and the build starts, and its ✕ stops the planning.

### Broader Whites and parametric curve, hue-preserving tone curves (process 18)
- Whites now reaches into the upper midtones, and the Highlights, Lights, Darks and Shadows regions of the
  parametric curve are broader, overlap and add up when several are set. A contrast curve no longer turns orange
  towards red: the point curve keeps colours' hue, and the red, green and blue curves act on their channel after it.
  This is rendering process 18: new photos (and Reset) get it, photos you already edited keep their look until you
  choose Photo ▸ Update to Current Process. See [Whites and the tone curves](curve-stage.md).

### Folders sits right under Albums
- The sidebar now lists Albums, Folders, Local, By Date and Keywords: the folders your photos were imported from come
  right after Albums, ahead of Local, which stays the way to browse any folder on this computer. A sidebar still in
  the previous usual order is moved once, the first time this version opens it, keeping what you hid or folded; one
  you arranged yourself is left as it is, and a Folders you drag back below Local stays there. Reset Sidebar Sections
  gives the new order.

### Zoom to 1600 %
- The detail view now zooms to 1600 % instead of stopping at 800 %: zoom in, pinch, the wheel, the bottom bar's zoom
  menu (which now offers 800 % and 1600 %) and `view.navigate` all reach it, so you can check single pixels
  (issue #2652).

### Untouched raws keep their camera's preview
- A raw you haven't edited that was imported before its camera's white balance moved to Kelvin shows the camera's
  preview again, as its thumbnail and as the loupe's first picture, instead of a render of the whole raw
  (issue #4259).
- A raw whose as-shot white balance LightCraft hasn't read from its file yet no longer counts as edited, and Reset
  Edits gives it a raw's sharpening, colour noise reduction and Remove Hot Pixels.

### The tool strip's buttons no longer overlap in a short window
- In a short window or at a large interface zoom, Keywords and Info on the right-hand tool strip were drawn over More
  and History & Activity, and More could disappear under the Keywords icon. When there isn't room for both groups,
  Keywords and Info now follow More and the strip scrolls, so every button stays whole and clickable (issue #4711).

### Synchronize Folder after resizing or removing a face box
- Resizing or removing a face box the detector found, or undoing that, no longer lets Synchronize Folder act on an
  older scan of the folder: what it does now matches what a fresh scan shows (issue #5160). A manual Detect Faces on
  a photo of the folder also makes the saved scan out of date, so Synchronize Folder scans the folder again; faces
  found in the background still leave it current.

### Show in File Manager selects the photos on Linux
- On Linux, **Show in File Manager** now selects the photo, or every selected photo, in a file manager that offers
  the freedesktop `FileManager1` service, instead of opening only its folder. Without that service the active photo's
  folder opens, as before; when the selected photos are in several folders, a message says how many of them that
  folder doesn't show.
- The window no longer freezes while the file manager starts or stays open: Show in File Manager, Help ▸ Open Log
  Folder and **Show in File Manager** on a sidebar folder now run in the background. A sidebar folder now opens itself,
  not the folder above it. When the folder opener fails within a moment of starting, an error says so; a failure
  after that is not reported (issue #4652, #4658).

### Setting for how face regions in files are drawn
- Settings ▸ Import has a new "Face regions in files are drawn on" choice. Some applications draw their face boxes on
  the photo as stored, before its orientation turns it, but don't say so in a way LightCraft can tell from the box
  size, so the faces landed beside the people on rotated photos. Choose "The photo as stored, before it is turned"
  to turn those boxes by the file's orientation; the default still tells from the region size. It applies to photos
  imported or read again with Read Metadata from File afterwards (`library.xmpPreferences` `regionFrame`, issue #4935).

### Export warns when {album} has no album
- A Subfolder with `{album}` is left empty while the library isn't showing an album, or when the album's name has
  nothing usable in a folder name. When `{album}` is all there is, the files go straight into the export folder (with
  Same folder as original photo, into each original's folder); with other parts (`deliveries/{album}`) the rest of the
  subfolder still applies. The Export dialog now says so under the field, Export with Previous and Export with Preset
  say so when the export ends, and `app.export` returns a `warning` (issue #5182).

### Apple ProRAW no longer opens far too dark
- Apple ProRAW photos you add now start with Profile ▸ Camera local tone mapping on, so they open looking as the
  iPhone shows them. Apple's tone curve in these files is made to work together with the camera's local tone map;
  with the map off, the curve alone closed the shadows and midtones, and recent iPhones' ProRAW (JPEG XL compressed)
  opened about 1.5 stops too dark. Lightroom's default look for ProRAW applies the map as well. Photos already in
  your library keep their settings: turn the option on in the Profile panel.

### Gradients go where you drag
- Picking Linear or Radial with the pointer, under Create New Mask or in a mask's Add, Subtract and Intersect menus,
  no longer drops a gradient at a fixed spot (issue #2311). You drag on the photo, as in Lightroom: a linear gradient
  runs from the press to the release, a radial one is centred on the press. ⇧ keeps a linear gradient horizontal or
  vertical and makes a radial one a circle, and ⌥ (Alt) draws a linear one out both ways or a radial one from a
  corner. Esc puts the tool down, and one Undo removes the drawn gradient. By keyboard, and with L and R, a gradient
  is still placed at once.

### Rights metadata per export
- Exports from the command line, automation and saved presets can set the creator, copyright notice and status, usage
  terms and copyright URL written into the files, for a client delivery or a publication's credit, without changing the
  library (issue #5067). An Original export leaves the copied file's embedded metadata as it is and writes the
  override only to its XMP sidecar. The creator also feeds the `{creator}` file-name token, and a TIFF
  carries the override in its XMP only, not in the Artist and Copyright tags.

### A second 6, 7, 8 or 9 takes the colour label off
- Pressing a colour label key again takes the label off, as in Lightroom: 6 on a red photo clears its label. Photo
  ▸ Set Color Label does the same for the colour the photo has. With several photos selected, the active photo
  decides, as the Info panel's colour circles do. Shift+6 to Shift+9 still set the label and go on (issue #3081).

### Delete in Recently Deleted deletes permanently
- In Recently Deleted, the Delete key deletes the selected photos permanently, as Photo ▸ Delete Permanently does.
  It used to ask to move them to Recently Deleted, where they already were, and then do nothing. The files stay on
  disk, and Undo brings the photos back (issue #4425).

### Albums sort by capture date again
- An album sorted by Capture Date, with no filter on, listed its photos in the order they were added to the album, and
  descending only reversed that. It now lists them by capture date, as All Photos, folders and smart albums do
  (issues #4411 and #5143).

### AI agents in the open window
- While the open LightCraft window accepts agents, an AI app's plain `lightcraft-cli mcp` works in it by itself: no
  port, token or flag to configure. A window started with `--control PORT` keeps that port open for the whole run,
  and `lightcraft-cli mcp --connect PORT` reaches it as before. LightCraft Nightly takes no agents in its window
  this way. The new Settings ▸ AI Agents page shows the connection and sets the port, the folders the agent is told
  to use and what happens while LightCraft is closed (issue #5139).

### Local folders forget untouched raws again
- Raws you only browsed under Local with LightCraft 0.2.0 or older, and never changed, are forgotten again once their
  folder hasn't been browsed for the days set in Settings ▸ Performance ▸ Forget unchanged photos (issue #4255):
  since Remove Hot Pixels existed, each of them counted as changed and was kept. This is for raws whose white
  balance isn't shown in Kelvin; raws whose white balance is shown in Kelvin, DNGs among them, are still kept. Files
  and sidecars are never touched.

### No more flat grey in some unedited raws
- A raw whose camera JPEG is darker toward the frame's edges than in its middle could open posterised, before any
  edit: a white sheet filling the frame came out as a flat grey with contour bands, a dark ring around the subject and
  pale colours turned into orange blobs. On those frames the starting look learned the JPEG's darker edges as a tone
  curve that held over a stop of the scene at one grey. Such a curve is no longer used, and those frames start the way
  other photos whose camera JPEG can't be followed do: a partial look when it fits, else the camera's measured colour,
  or a neutral starting colour for a camera without one. The ILCE-7M3 frames that showed it now render smooth, though
  darker and cooler than their camera JPEG. Thumbnails and smart previews of affected raws are redrawn.

### Lens profiles are no longer looked up again at every start
- Opening a library ran "Looking up lens profiles" over the same raws every time, reading every file again (minutes
  on a large library on a network share), for photos it had already looked up (issue #3767). The quick check that
  picks the photos only asks whether the lens database knows the lens by name, while the lookup itself is stricter:
  a Nikon DSLR raw names only its lens's range ("50.0 mm f/1.8"), which matches some maker's profile by name, but its
  file gets only a profile named exactly by that range. Such a photo found nothing and was picked again at the next
  start. A lookup that found nothing is now remembered with the database it used, so the photo is read again only
  when the database changes (a download or update), when Enable Lens Corrections is ticked on it, when an agent asks
  for every photo (`library.refreshLensProfiles` with `all`), or when its file changed or was replaced (Reload from
  Disk, relinking, Find Missing Photos, Locate Folder, Convert to DNG).
- The catalog format is now version 16 (`Photo.lens_checked`, `Op::SetLensChecked`). Once this version has opened a
  library, older versions refuse it, as with every format change.

### Reload and Locate keep a photo's file facts current
- Reload from Disk and Locate Missing File now update what the catalog knows about a photo's file from the file
  itself: whether it is a raw or a rendered image, its file type, its lens data and the As Shot white balance. A raw
  replaced by a JPEG (or the other way round) no longer keeps the old type, and a photo whose camera was read wrongly
  at import edits white balance on the right scale. Your edits survive, a lens profile you chose is kept, and
  locating the same file at a new place keeps a camera or lens name you corrected. Undo restores the facts the photo
  had before.
- The catalog format is now version 18 (the file kind of a relink, the stored white balance scale). Once this version
  has opened a library, older versions refuse it, as with every format change.

### Renaming one photo of a pair no longer gives it the other's metadata
- When two photos in the library share a name apart from the extension (a raw and its JPEG, or `IMG_0001.jpg` and
  `IMG_0001.tif`), Rename Photos and Move to Folder now move the shared `IMG_0001.xmp` only with the photo it belongs
  to. A photo whose same-named sibling is not in the library still copies the shared sidecar, leaving the sibling's. Renaming or
  moving the other photo used to put a copy of that sidecar under its new name, and renaming the owner left a copy
  behind; either way one photo later read the other's rating, metadata and edits. Undo and redo do the same
  (issue #4713). Renaming a photo to a name whose shared sidecar another photo in the library comes first for (a raw
  of that name, or else the file whose name sorts first) keeps its edits under its own `<file>.xmp` name rather than
  in that photo's sidecar.

### macOS: the traffic lights are centred on the top bar
- The red, yellow and green window buttons now sit in the middle of the top bar's height, in line with its buttons and search field. Before, they kept macOS's own title-bar position and sat about 4 points higher. They stay centred when the window is resized, leaves full screen or changes appearance.

### Skip the update check at startup
- In Stable, turn off **Check for updates at start** under Settings ▸ General ▸ Startup. Use
  `--no-update-check` to skip it for one launch. **Help ▸ Check for Updates…** still checks on request.

### Filter for originals or virtual copies
- The filter bar has an Originals and copies menu next to Edited or not: Virtual copies shows only the virtual copies,
  Originals only the photos they were made from and the others, and it combines with the type and the other filters,
  so you can find the alternate edits of a shoot quickly (issue #5029).

### Filter for photos without a colour label
- The filter bar's Label group has a No label button after the colour swatches: on its own it shows the photos without
  a colour label, and with colours on it shows those photos too, so you can find what you haven't labelled yet while
  culling (issue #5028).

### Apple ProRAW tone chain fitted to Lightroom (process 17)
- On Apple ProRAW files with a profile tone curve, the Light sliders now run through a tone chain fitted to
  Lightroom Classic exports of an iPhone 12 Pro ProRAW, applying the profile curve to colour as well as brightness
  (issue #4195, #613). New photos (and Reset) get it; photos you already edited keep their look until
  Photo ▸ Update to Current Process.
- A source without the curve, including an older offline smart preview, keeps V16 rendering.

### File names sort by their numbers
- Sorting by File Name now reads the numbers in a name as numbers, so `IMG_2.jpg` comes before `IMG_10.jpg`
  instead of after it. Letters still ignore case. The import list, Recently Added and Auto-Stack use the same
  order (#4881).

### JPEG brackets merge in linear light
- Photo ▸ Photo Merge ▸ HDR… now works out the tone curve the camera applied to JPEG brackets, from the bracket
  itself, and undoes it before merging, so the frames agree more closely about each part of the scene. It needs
  the photos' exposure times and a bracket with a range of tones; when the curve can't be worked out, the bracket
  merges as before and the dialog says why. An HDR panorama's brackets share one curve (#4853).

### Second Window from the toolbar
- The monitor icon marked **2** in the bottom toolbar opens or closes the second window. It shows whether the
  window is open and stays in sync with Window ▸ Second Window, its shortcut and the window’s close button.

### Brush Feather works on strokes (process 16)
- A brush stroke's edge now fades over the Feather you set. Overlapping dabs used to pile their soft edges up into an
  almost hard one: at Feather 100 and Flow 100, halfway out from a stroke's centre line was 90 % covered, and is
  now 50 %, as one dab is. Below Flow 100 a soft brush's centre builds up as a hard one's does, and Feather shapes only
  the edge. Auto Mask strokes, whose edge follows the photo's, are unchanged. New photos (and Reset) get it;
  photos you already edited keep their brushes until Photo ▸ Update to Current Process.

### Brush Flow as in Lightroom (process 15)
- Flow now builds up the way it does in Lightroom: one stroke at Flow 25 covers a little under half, at Flow 50 about
  three quarters, where it used to cover 90 % and more, and a slow stroke covers the same as a fast one (issue #4045).
  New photos (and Reset) get it; photos you already edited keep their brushes until Photo ▸ Update to Current Process.

### The rating and label keys can be remapped
- The rating keys 0–5 and the color-label keys 6–9 are now rows of Help ▸ Keyboard Shortcuts: Clear rating, Rate ★ to
  Rate ★★★★★, and the Red, Yellow, Green and Blue labels. Each starts on its digit and can be given another key like any
  command, and Photo ▸ Set Rating and Set Color Label show the key each row has. A rating or label moved to another key
  answers to that key alone; a digit given to another command is taken from its rating or label, and ↺ gives it back.
  The new key does what the digit did: it rates or labels the selected photos (the active photo in Compare and Survey)
  and moves on with Auto Advance. Shift with a digit still rates or labels and moves on, and stays a fixed key, listed
  under Fixed keys.

### The digit row of French AZERTY keyboards
- On a French AZERTY keyboard the 4 key types `'` (the 8 key of the macOS French layout types `!`), and pressing it
  without Shift did nothing: the digit shortcuts only knew the digit. These keys now rate and label like the digits,
  without Shift and without moving on. `-` (the 6 key of a French PC keyboard) stays Decrease Grid Thumbnail Size and
  `+` (the 1 key of Czech and Slovak keyboards) stays Increase Grid Thumbnail Size; on those layouts give the label or
  rating another key in Help ▸ Keyboard Shortcuts.

### The White Balance Selector picks the spot you click on a corrected photo
- With lens or perspective correction on, the White Balance Selector read the photo's colour at another spot than the
  one under the pointer: the correction moves pixels, and the click wasn't moved back with them. Near the edges of a
  strongly corrected photo that was often the colour next to the one you clicked. It now samples the pixel you click.

### A slow render says so even with the loading message off
- With View Options' Show message when loading or rendering photos turned off, the loupe now still says "Rendering…"
  once a render has been on its way for 3 seconds, so the old picture on screen doesn't look like a frozen app. A render
  that finishes sooner stays quiet, as the setting asks. The same goes for a photo with nothing on screen yet: its
  centred "Rendering…" appears after 3 seconds. With the message on, nothing changes: it still appears after half a
  second (at once over an empty canvas).

### Screen readers name filmstrip thumbnails like the grid's and read thumbnails as selectable items
- A thumbnail in the filmstrip is now named as the grid's cell for the same photo is: the file name, then its rating,
  flag and color label ("LC01207.JPG, rating 3 of 5, picked"), and it says whether it is selected. It was named with
  the file name only, so VoiceOver told you less in Detail than in the grid.
- A thumbnail, in the grid and in the filmstrip, is also a selectable item now, not a check box: on macOS VoiceOver
  used to say "checked" or "unchecked" for it; it now reports the photos you have selected as selected and the
  others as not selected.

### Rating and flagging from the right-click menu, and P / U in the Crop panel, follow the culling rules
- In Compare and Survey, choosing Set Rating or Set Flag from a photo's right-click menu changed every selected
  photo, and Set Color Label the active photo, which was not always the one you clicked. All three now change only the
  photo you right-clicked, in the pane or tile and in the filmstrip: choosing one of them on a selected photo there
  makes it the active one and keeps the selection (opening and closing the menu changes nothing), as the keys,
  the bottom bar and the Info panel judge the active photo. The three rows now go the way the Photo menu's rows do,
  so Auto Advance moves on after them, once, as it does after a key; in the grid they still change every selected
  photo.
- With the Crop panel open, P (Pick) and U (Unflag) skipped the culling rules in Detail: Auto Advance did
  not move on. They now behave as with the panel closed. X still swaps the crop's aspect there.

### Lens profiles for compact cameras that name no lens
- Raws from compact cameras that record no lens name, such as the Canon PowerShot G7 X or the Sony RX100 II, now get
  their lens profile when the lens database has one for that camera (issue #3855). The lens is built in, so the camera
  tells which lens it is. Photos already in the library pick it up the next time the library is opened with the lens
  database installed, when the database is downloaded, or when Enable Lens Corrections is ticked: untouched photos get
  the correction switched on, edited photos keep their settings. A camera with interchangeable lenses whose file
  records neither a lens name nor a lens specification still gets no profile, since any lens could have been on it.

### Choose a lens profile by hand
- When LightCraft finds no lens profile for a raw (the file names no lens, or names it in a way the lens database
  doesn't know), pick it yourself: Optics ▸ Lens Profile lists the lenses that fit your camera's mount, and typing
  narrows the list. The photo's Lens field takes the profile's name, and the choice stays when the file is read
  again (issue #1049).

### Truer colour for hard-to-match raws from cameras with measured colour
- Some raws, often night shots under coloured LED or neon light, are too hard for LightCraft to match to the camera's
  own JPEG. Until now they opened with generic colour and could look washed out and shifted in hue: on a Canon EOS
  R50, a wall lit magenta came out blue-violet. When the camera model has measured colour matrices and no camera profile
  (the EOS R50 and dozens of other Canon, Nikon, Sony and Fujifilm bodies), these photos can now start from that
  measured colour, with the brightness and contrast matched to the camera's JPEG when that fit succeeds. Photos whose
  full colour match to the camera's JPEG already worked are unchanged. Thumbnails and smart previews of affected raws
  are redrawn.

## 2026-12-02

### Lightroom catalogs with undated photos import again
- A Lightroom Classic catalog with photos of unknown date (stored as `0000-00-00T00:00:00`) no longer stops the whole
  import with "not a date". Those photos keep the capture time their file gives them, and the import report lists
  each one under its warnings (issue #5001).

## 2026-12-01

### LUT profiles move with their library
- A library moved or restored to another folder lost its imported LUT profiles without a word: they were still listed
  and set on their photos, but every render came out as if no profile were set. They are now found in the moved
  library's Profiles folder, as camera profiles already were. A LUT profile whose file is gone stays in the list, and
  choosing it says the file is missing instead of quietly rendering with no profile (#4902).

### A new preset no longer takes another preset's place
- Create Preset could give a new preset the id of one already in the list once a preset had been deleted. The two
  then acted as one, and the second was lost when the library was opened again. A new preset now always gets an id
  of its own, and a library whose preset file already holds two presets with one id keeps both when it opens, the
  second under a new id (#4903).

### Importing a LUT profile again keeps the one there is
- Importing a `.cube` profile that was already imported added it a second time, with a second copy in the library's
  Profiles folder and a second entry of the same name in the profile browser. The same LUT (same profile name, group
  and table) now returns the profile already there, as camera profiles do; a changed table under the same name is
  still imported as a new profile (#4901).

### Print shows the photo with its latest edits
- The Print dialog's page could show a photo as it was before its latest edits, for example still in colour after
  switching it to black and white in Develop, when no grid or filmstrip had shown the photo since. The page now
  updates each photo to its current edits, as the grid does; the printed PDF was already right (#4849).

## 2026-10-31

### Filter for unrated photos
- In the filter bar, Rating "= exactly" or "≤ at most" with no stars now shows the photos without a rating, as in
  Lightroom. Before, it switched the rating rule off and showed every photo. "≥ at least" with no stars still shows
  everything, and the chip above the grid reads "Unrated" (issue #3417).

## 2026-10-29

### Select by a single star rating
- Edit ▸ Select by now lists each rating on its own (★ only through ★★★★★ only) below the “and higher” rows,
  next to Unrated. Choosing ★★★ only selects the photos in view rated exactly three stars, where before the menu
  could only select three stars and up (#3311).

## 0.22.0 (2026-11-28)

### ISO for Panasonic and Leica raws
- Panasonic and Leica raws (RW2, RWL and the older RAW files) now import with their ISO. Many bodies used to show
  none (issue #3508). Photos imported earlier get it with Photo ▸ Reload from Disk.

### Brush Density
- The brush has a Density slider beside Size, Feather and Flow, as in Lightroom: the most a stroke covers, however
  many times you paint over it (issue #4005). Effect presets carry it with the other brush settings.

### Scripted imports say what they skipped
- `library.import` now reports what its folder walk left out, `skipped: {unreadable, unsupported}`, as
  `library.importPreview` already did, so a script or MCP client can tell a skipped file from a missing one (#4319).

### The crop shows its size in pixels
- The Crop panel shows the size the crop leaves, in pixels (as a full-size export makes it, such as 2160 × 2700 px),
  and dragging a crop handle shows it beside the pointer as it changes, so you can keep a minimum resolution while
  you crop (issue #4106).

### Shift+Tab hides all the panels
- Window ▸ Hide All Panels (Shift+Tab, Lightroom Classic's Toggle All Panels) hides the left sidebar, the right panel,
  the Presets column and the filmstrip; the next press brings back exactly what was shown, so a panel that was already
  hidden stays hidden. Showing a panel by hand in between starts over, and with no panel shown and nothing to bring
  back it shows the usual panels. A keymap that gives Shift+Tab to another command
  keeps it, and in a text field Shift+Tab still moves the keyboard focus (carries #1195).

### AI Defringe
- Optics ▸ Defringe has an AI Defringe switch with an Amount. It removes colour fringes of every hue (purple,
  blue-violet and green edges from the lens) with a trained model and leaves real colours alone. Install a model of your
  own in Settings ▸ AI Defringe: LightCraft comes with none. Each photo's correction is made once in the background and
  kept, so switching it off and on or moving Amount is instant, and an export makes it if it is missing. See
  [AI Defringe](ai-defringe.md).

### Space opens a photo from the grid
- In the Grid and the Square Grid, Space opens the active photo in Detail, fitted to the window, as in Lightroom
  Classic (issue #4417). There, Space toggles the zoom as before.

### Face suggestions match the same person more often
- Each face is now read both as it is and mirrored, and the two are averaged before it is compared with the faces you
  have named. On the LFW benchmark with AuraFace, about 1 in 6 of a person's photos that used to miss the match bar now
  reach it, and more for small faces in group photos, with no more strangers matched (issue #1920). Recognising a face takes about
  twice as long, and the faces already scanned are scanned once more, in the background.

### Pressing at the search box's edge no longer moves the window
- On macOS the top bar is the window's title bar, and the search box's padding around its text still belonged to
  it: a press there, where a text selection often starts, dragged the whole window instead. The whole box is now
  the search field's. A click anywhere in it puts the cursor in the field, and only the bar's empty space moves the
  window (#2807).

### One capture time for several photos
- Edit Capture Time with several photos selected moves them all by the same amount, as before; tick "Give every
  selected photo this time" under Set date & time to give each of them exactly the time you type instead
  (issue #4205).

### Import several Lightroom catalogs at once
- File ▸ Import Lightroom Catalog… now takes several catalogs. The first asks where it goes, as before; the others are
  imported after it, one by one, into the same library, so two catalogs end up in one library without starting each
  import by hand. Each catalog's result is shown in turn. If an import is cancelled or fails, the rest of the batch is
  not imported, and closing the destination window without importing drops it.

### Export subfolder variables
- The Export dialog's Subfolder field now supports `{album}` (active album name sanitized for filesystem safety, empty outside an album view), `{date}` (batch export date in `YYYYMMDD`, local time), and `{hour}` (batch export time in `HHMM`, local time). An **Insert…** dropdown next to the field inserts tokens at the cursor. Tokens are stored in presets and expanded at export time, so the same preset produces dated subfolders on every use.

### Edit in Other Editor works again on a photo whose copy was never changed
- Running Edit in Other Editor a second time on a photo, with its first copy left as LightCraft rendered it (the editor
  didn't open, or was closed without saving), failed with "invalid parameters for `photo.editExternal`", never opened
  the editor, and left another full-size `-Edit-N.tif` on disk each time. The render is the same bytes as the existing
  copy, so the library skipped it as a duplicate. The editor now opens that existing copy, and the file just written
  is removed.

### Heal meets its surroundings (process 14)
- A healed spot is now pinned to the photo around its edge: on a gradient (a sky, a shaded wall, a cheek) it no
  longer leaves a faint disc or ring, and a dark line a few pixels or more beyond the spot's edge no longer smudges
  into it. Texture taken from a brighter or darker area keeps its contrast relative to the light where it lands, instead of
  turning blotchy in shadows or flat in highlights, and Heal and Remove scale the patch's grain to the area around it.
  Heal, Remove and Clone read their source at whole pixels, so the patch is no longer softened by blending between
  pixels. Very large spots keep the previous heal. This is rendering process 14: new photos (and Reset) get it, photos
  you already edited keep their look until you choose Photo ▸ Update to Current Process. See
  [process versions](process-versions.md).

### Cleaner edges in raw exports
- Exports of raw photos and the 1:1 view no longer draw thin yellow, green or cyan outlines along sharp white edges
  (a white boat against the sky, window frames), green and cyan rims around small bright reflections such as
  sunlit wet rock or water, or magenta and green rims around blown-out lights and sky (issue #1328). The colours
  were made while the sensor's red, green and blue samples were filled in to full pixels: that happened before
  white balance, and the pixels next to blown-out samples were not recognised as blown out. Both are fixed.
- Dark twigs, wires and leaf edges against a blown-out sky keep their brightness.
- Bright coloured highlights (a setting sun, neon tubes) keep their brightness right up to their blown-out centre.
- Previews of most cameras never showed it and don't change. Previews of cameras with smaller sensors (Bayer sensors
  under about 4600 pixels on the long side; Fujifilm X-Trans under about 5760 pixels,
  such as the 16 megapixel X-E1) were filled in the same way and are fixed too. Smart previews of raws that are out of
  date are rebuilt from their originals once, in the background, when the library is next opened; ones whose original
  is offline keep theirs until Build Smart Previews runs with it online. Exports and 1:1 views of photos you have already
  edited change along such edges and in fine detail. Even areas change by about 0.5 ΔE on average (their noise grain is
  rendered slightly differently), with no shift in colour.

### Synchronize Folder finds new photos in folders beside the catalog
- When a library was made inside a folder of photos (the catalog files next to folders such as `misc/` or `2026/`),
  Synchronize Folder on one of those folders said the library was up to date however many photos had been added: the
  scan never looked inside the library's folder, only at the photos already imported from it. It now walks those
  folders like any other, and so do importing a folder and browsing it in Local. LightCraft's own folders there
  (`thumbs/`, `Originals/`, `Smart Previews/`, `Profiles/`, `Interop/`, `denoise/`) are still never read as photos,
  nor is the library reached through a link to it.

### Shorter names in Open Recent Library
- File ▸ Open Recent Library lists each library by its name instead of its whole folder path, so the menu stays
  narrow. Two libraries with the same name show just the folders that tell them apart, written like the grid's
  folder titles (`2025/work`, `2026/work`; `~` for your home folder). The full path is still shown in the launch
  window's list of recent libraries (issue #4000).

### Flatpak updates
- Help ▸ Check for Updates can now reach the release service and update standalone Flatpak bundles.
  This permissions repair must first arrive through your existing host-side update method. Flatpaks
  managed by a software repository continue to use its package manager, and launcher-pinned versions
  keep their selected version.

### Export Effect Presets leaves your originals alone
- Export Effect Presets… (`mask.exportEffects`) now refuses a path that is a photo's original or its XMP sidecar, as
  the other exports do, and writes the file atomically. It used to write the presets over whatever file it was given,
  and a failed write (a full disk) could leave a cut-off file where an earlier export was.

### A Channel Mixer in the Edit panel
- The Edit panel has a new Channel Mixer section, above Calibration: three output rows — Red, Green and Blue — each with
  three sliders saying in per cent how much of each colour goes into it (−200 to +200). It starts neutral, each row taking
  only its own colour, so existing photos render exactly as before until you move a slider. It is mainly for infrared
  photography: swap red and blue, or pull down a channel that white balance can't reach (issue #2158). For the usual
  infrared workflow, click the section's eyedropper and then click foliage — the photo turns neutral there — and press
  Swap Red and Blue beside it for the classic false-colour look. The spot you click keeps the brightness it has with no
  mix, whatever mix you start from, and the eyedropper never changes Exposure: when a mix has to be scaled down to fit
  the sliders, it tells you how much darker the photo came out instead. A spot it can't use (too dark or too
  saturated) leaves the eyedropper on, so you can click another one straight away. Lightroom has no
  channel mixer, so these settings travel only with LightCraft.
- Channel Mixer is its own entry in Copy Settings, Sync Settings and Create Preset, separate from Color Mixer: copying
  the Color Mixer onto an infrared photo leaves its swap alone. With Auto Sync on, the other selected photos get the
  whole mixer, never a part of it.

### Film grain that looks like film (process V7)
- Grain now comes from a simulated emulsion of crystal layers (after Aurélien Pierre's model): dense, soft and cloudy
  rather than dots on top of the photo. It fades out towards black and white as on a print, so shadows keep their depth
  and blown highlights stay clean, and the fit-to-window preview shows the grain you will export. Amount, Size and
  Roughness keep their meaning and Lightroom Classic's strength and grain size. This is rendering process 7: new photos
  (and Reset) get it, photos you already edited keep their grain until you choose Photo ▸ Update to Current Process.
  See [film grain](grain.md).

### Shadows, Texture and the Global wheel closer to Lightroom (process V13)
- Global Shadows eases off at large amounts as Lightroom's does (issue #523): +100 acts at 0.43 of what it did, +52 at
  0.6, and small amounts less so (about 12 % less at +10). Strong Shadows no longer lift the darkest tones about 6 L*
  above Lightroom's render of the same edit. Highlights keeps its amounts, and masks keep theirs. New photos get it; photos edited before
  keep their look until Update to Current Process.
- A negative Texture smooths at two thirds of what it did: at −27 it took about 8 % more fine detail than Lightroom
  does. The global colour-grading wheel tints at 0.45 of what it did: a Global tint of 16 made a photo visibly pinker
  and warmer than Lightroom's (+2.8 a*, +2.2 b*). The shadows, midtones and highlights wheels are unchanged.
- Fitted to 56 Lightroom exports of real portrait edits (Canon EOS R6 and R5 raws): mean ΔE to the exports 9.5 → 9.0,
  and on the 16 landscape photos the sidecar fixes of #2239 don't touch, 8.4 → 7.8.

### Colour noise reduction (process V6)
- Colour noise reduction removes colour noise at the raw default 25, where it used to leave most of it, and keeps
  colour edges at high values instead of bleeding them into fringes (issue #815). It filters the colour differences
  R−Y and B−Y, leaving brightness exactly as it was, along edges found in a denoised guide, and takes isolated
  coloured specks out. New photos get it; photos edited before keep their look until Update to Current Process. A zoomed
  view is smoothed like the same part of the whole photo and the export.

### The web build can be embedded
- A page framing LightCraft in an iframe can open it with `?host=parent` and speak to it over `postMessage`, the
  protocol PdfCraft, GridCraft and DeckCraft share: it hands photos in, receives exports and backups instead of
  downloads, runs commands and hears whether closing would lose unsaved changes (issue #2270; `docs/web.md`).
  A parent on another origin, or a page with an opaque origin, keeps the normal downloads.
- A page can also run LightCraft in its own document, with no iframe: `data-host="page"` on the canvas carries the same
  messages as `CustomEvent`s on the canvas instead of `postMessage` (issue #2270; `docs/web.md`). `?host=parent` wins
  when a page asks for both.

### A library is written only to the folder it was opened from
- LightCraft wrote a library's files to wherever the library's path led at that moment, not to the folder it had opened.
  When a share was mounted over the library's folder, or the folder was moved away and another put in its place while
  the library was open, it wrote into that other folder: it could replace another library's catalog (`catalog.snap`
  and `catalog.log`) with its own, and closing the library removed the note another program had left in
  `catalog.lock.owner` to say that it has the library open (issue #3240).
- LightCraft now remembers the folder it opened (its device and inode number) and, before every save, checks that the
  library's path still leads to it. If it doesn't, nothing is written: not the catalog, its log, the library's
  settings, the lock note or a thumbnail. The not-saved warning says why, names the path and asks you to put the
  original folder back; your changes are kept in memory, quitting asks first as it does for any unsaved change, and
  saving goes on by itself once the original folder is at its path again. That holds for photos, albums and presets; a
  preference that could not be saved is reported where you changed it, and is written with the next preference you
  save. Opening the library at that path again takes the lock of the folder that is there now, so it is refused while
  another program has that library open.
- Saving keeps working after a drive or share is mounted again. A volume that is mounted again gets a new device
  number, and some file systems number their folders anew at every mount (FAT and exFAT drives on Linux, sshfs). The
  folder at the path still counts as the one that was opened when it holds exactly the lock note this session wrote
  into the folder it opened (the note holds a value no other lock's note has), or when it is the same volume mounted
  again: the same inode number and the same creation time under another device number (a system that doesn't know
  when a folder was created can't tell that from another folder). On the same device an inode number is given again
  to a folder made later, so two creation times that are known and differ are two folders. A copy of the library's
  folder made while the library was open holds that note too and counts as the library, and so does a clone of its
  volume; a share mounted over the folder, with another library in it or with nothing, never does. A copy lacks the
  changes made after it was made: they are written to it by the next snapshot, which holds them all, and until then
  they are kept in memory and reported as not saved. If neither tells, the folder counts as another one and nothing is
  written.
- Dropping the lock removes the lock note only if it is the one this session wrote, with the bytes it wrote, in the
  folder it locked or one that holds that note; another program's note is left alone.
- Import ▸ Move removes the originals from the card only after the library's catalog is on disk, not just handed over
  to be written: when the library can't be saved, the originals stay on the card.
- On Windows a folder's identity isn't available to the program yet (Rust's standard library offers it only on its
  nightly builds), so there the check notices a path that no longer leads to a folder, not one that leads to another
  folder; the lock note is protected there too.
- On every system, files outside the library's catalog and settings are still written by path, some of them over what
  is there: originals copied into the library (always under a new name), Smart Previews, profiles, the face-scan
  record (`focus-scanned.bin`), the Lightroom import's `Interop` folder, and what is done to the photos stored in the
  library's `Originals` folder (their sidecars, Save Metadata to File, rename, delete from disk, duplicate and
  conversion to DNG).

### Remove Hot Pixels
- Detail ▸ Noise Reduction has a new box, Remove Hot Pixels (raws only), on for newly imported raws (issue #1345).
  At high ISO single photosites read far brighter than all their neighbours and turn into small red, green or blue
  dots that noise reduction only makes fainter. They are now replaced before the raw is developed. A point of light
  spread over neighbouring photosites, such as a star, is kept; untick the box for star fields that need every
  single-photosite point. Photos edited earlier keep their look: the box is off for them.
- Raws you haven't edited that were imported before the box existed show their camera's preview again, as their
  thumbnail and as the loupe's first picture, instead of being developed from the raw for the thumbnail
  (issue #4255). The box doesn't count either way: a raw whose only change is Remove Hot Pixels switched on or
  off keeps its camera preview too.
- A raw that would have more than 0.2 % of its photosites replaced is left unchanged: such a photo doesn't look like
  hot pixels on a sensor. Stars and other points of light that are kept don't count, so a dense star field still
  loses its hot pixels. Settings ▸ Performance ▸ Hot pixel limit sets the share (0.05 % to 1 %).
- Raws you haven't edited that were imported before the box existed no longer count as edited (issue #4255): they
  lose the edited badge in the grid and filmstrip, the Edited filter and smart albums with a Has Edits rule leave
  them out, leaving one no longer saves an automatic version, and lens data read later (Reload from Disk, a lens
  database update) turns their lens correction on, as for other unedited raws. The box doesn't count either way:
  switching only Remove Hot Pixels on or off isn't an edit, unless the raw has a recorded import look (a default
  preset records one only when it changes the settings, so a raw imported with a preset that leaves the camera
  defaults has none).

### Raising Exposure keeps raw highlights (process 5)
- Raising Exposure on a raw no longer turns the brightest tones the sensor recorded white (issue #1632). The tone
  curve now eases into white a stop at a time instead of reaching it within about a stop of the sensor's white: at
  Exposure +1 and +2 a sky, a lit wall or a face keeps its detail where it used to go flat white. At Exposure 0 the
  brightest tones render a few codes darker (on average 1 code or less on the photos measured), and fully clipped
  areas such as a blown sky stay slightly below pure white until Exposure lifts them further. A DNG whose own tone
  curve already reaches white at the sensor's white renders as before. This is rendering
  process 5: new photos (and Reset) get it, photos you already edited keep their look until you choose Photo ▸ Update
  to Current Process. See [process versions](process-versions.md).

### On macOS, a long job keeps the Mac awake
- While an export, import, preview build, merge or other job you started is running, the Mac no longer goes to sleep
  on its own and macOS no longer slows the app down when its window is hidden or minimized. Both end as soon as the
  last job finishes or is canceled.

### A synchronize canceled at the very end says it finished
- Canceling Synchronize Folder when it had already handed over its last piece of work still showed "Stopped · Imported N",
  although every photo had come in. "Stopped" now appears only when something was left undone; a Cancel that
  arrives too late to stop anything shows the normal result.

### No point added on top of another on the point curve
- Clicking the point curve's graph level with a point, but away from it, added a second point at the same spot in the
  input range, and the curve fell off a cliff between the two. A drag already kept a point at least 1 % of the graph
  from its neighbours (neighbours less than 2 % apart, as in a curve stored before this change or read from a file,
  leave no room: the dragged point stays midway between them); adding a point now keeps the same distance from every
  point, so a click or a drag that begins that close to a point adds nothing.

### The targeted-adjustment button is a plain ring with a dot
- The Tone Curve's targeted-adjustment button (and the label before the Color Mixer's Hue / Saturation / Luminance
  tabs) drew a ring with a pair of arrows jammed against it, which looked like one blob and sat off-centre in its
  button. It is now a ring with a dot, centred, as the tool looks in Lightroom Classic. The tooltip and the message
  shown when the tool is on still say to drag up or down on the photo.

## 2026-11-02

### The Windows title bar is readable from the moment the window opens
- When LightCraft's appearance differs from the one set in Windows (the dark default on a light Windows, for one), the
  title bar kept the system's colour with the title in LightCraft's, so the title looked blank until focus moved to
  another window. It now takes LightCraft's colours as soon as the window has focus.

## 2026-11-01

### Moving photos to a network share is about nine times faster
- Moving photos to a folder on another disk or a network share (dropping them on a folder in Folders, Move to
  Folder…) and importing with Copy or Move to another disk now write each file in 1 MiB pieces instead of 8 KiB ones.
  On a network share every write waits for the server: a 24 MB raw took about 13 s to copy over gigabit Ethernet to an
  SMB share, and now takes about 1.4 s (issue #3561). Each copy is still synced to disk and compared with the original,
  and a move removes the original only after that.

### Korean and Vietnamese text in exports draws whole
- macOS often stores Korean file names decomposed (NFD), each syllable as its jamo. Contact-sheet captions, export
  watermarks, slideshow overlays and print page text drew those as loose jamo (`ㅈㅔㅈㅜㄷㅗ` for `제주도`), and
  decomposed Vietnamese letters lost their stacked marks. Text is now composed before it is laid out, so both draw as
  they do in the app (issue #3480, #3277).

## 2026-10-31

### Find Similar Photos no longer freezes the window
- The first search reads every photo in the library, and it did that on the thread that draws the window, so in a large
  library the app stopped responding and Windows offered to close it (issue #3468). The photos are now read in the
  background: a "Find Similar Photos" row in the activity stack counts them, you can keep working meanwhile, and its ✕
  stops the search. A stopped search leaves the view as it was, and the next one goes on from what was read. The menu
  item is off while a search runs, and opening another library stops it. When a search ends the grid shows the photos it
  found, also from the Photo menu, and a message says how many. `library.findSimilar` from the control channel and
  `mcp --connect` still gets `{photos}`, now when the search ends; a caller that stops waiting (the control server
  gives a request 60 s) can ask again once that search has ended (while it runs, a new request is refused as already
  running), and what was read isn't read again.

## 2026-11-01

### Import a Lightroom catalog backup as it is
- File ▸ Import Lightroom Catalog… also takes the `.zip` backups Lightroom Classic writes in its `Backups` folder
  (issue #2592), for when Lightroom and its catalog are gone and only the backups and the photos are left. LightCraft
  unpacks the catalog into a temporary folder in the library, imports it and deletes the copy; the zip is not
  changed. Open Library given a `Backups` folder, or one of its dated folders, offers to import the backup.
- Importing a backup of a catalog you already imported no longer adds every collection a second time: collections
  are matched by the catalog's own id, which its backups keep, instead of by the catalog file's path.

## 2026-11-04
### Remote SAM worker recovers from accept errors
- A transient connection-accept error is logged and retried after a short pause, so one failed accept no longer
  stops the remote Metal worker (#2574). Startup validation and bind failures still report an error.
### Reference View's empty state paints on every platform
- Its instruction now uses the supported menu arrow symbol, avoiding a missing-glyph panic while the view is drawn.
### Opening an image at launch honors the Detail startup view
- When LightCraft starts with a new or already-catalogued image path, an explicit Startup View → Detail View opens
  the selected image in Detail after the asynchronous import completes. Grid and Last continue to open launch files in
  Photo Grid. Populated-library launches without image arguments keep their saved view. (#3028)
## 2026-10-30

### The pointer stays visible in the Flatpak on GNOME Wayland when its cursor theme loads by name
- In the Flatpak on a Wayland desktop without the cursor-shape protocol (GNOME 46, for one), the mouse pointer could
  vanish for good after Crop & Rotate or a brush hid it: the sandbox couldn't see any cursor theme. The Flatpak now
  points at the host's cursor themes, as VectorCraft's does (issue #1657). Where the host's default theme is a
  symlink the sandbox can't follow (Ubuntu's `/etc/alternatives`), name a theme once:
  `flatpak override --user --env=XCURSOR_THEME=Adwaita ai.storyteller.lightcraft`, with in place of `Adwaita` any
  cursor theme installed in `/usr/share/icons` or `~/.local/share/icons` (a theme in `~/.icons` also needs
  `flatpak override --user --filesystem=~/.icons:ro ai.storyteller.lightcraft`).

### ↑ and ↓ keep the Survey together
- In Survey (N) and Compare (C), ↑ and ↓ now step through the photos on screen, as → and ← do. Before, they ran the
  grid's Photo Below and Photo Above, which selected a single photo, so the survey shrank to that one photo
  (issue #3640).

### The web version no longer offers a Lightroom catalog import it can't do
- In LightCraft in the browser, File ▸ Import Lightroom Catalog… did nothing when chosen: the browser build can't read a
  Lightroom catalog and has no dialog to pick one. The item is now greyed out there, as Import from Folder… already
  is without a folder dialog (the empty library already left the button out). Run any other way (a key you gave it,
  the command palette, an agent) without a path, it and the folder and tracklog imports and Find Missing Photos… say
  there is no file or folder dialog instead of doing nothing (issue #3655). The desktop app is unchanged.

### Lightroom catalogs with a print inside a collection import their collections
- Lightroom Classic can keep a saved print, book, slideshow or web gallery inside a plain collection, but a
  LightCraft album sits only inside a folder. Importing such a catalog stopped at the end with "parent must be an
  existing folder" and brought over no collections, and photos whose originals were offline were lost with them
  (issues #2165, #2532). Such a collection now joins the nearest collection set above it, or the top level, and the
  import result names it under warnings; so does one whose parent is system-only or gone from the catalog.

### Lens distortion correction for the Sony A7 III
- Raws from the Sony A7 III (ILCE-7M3) now get the camera's own distortion correction, read from the file, like
  the A7R IVA's: straight lines stay straight at wide angles (the FE 16–35 F4 ZA at 16 mm shifts detail near the
  corners by up to about 40 px on a 24 MP photo) and at long ones (the FE 28–70 at 70 mm). Measured against the
  camera's JPEG, the median error is well under a pixel (up to about 1.5 px in the 16 mm corners). Optics ▸ Enable Lens Corrections turns it off and Profile Distortion scales
  it; photos imported before this pick it up with Photo ▸ Reload from Disk. Vignetting and chromatic aberration
  from Sony files are not applied yet.

### Lens corrections without grey corners
- Lens profiles, the camera's own distortion correction, manual Distortion and Chromatic Aberration now crop just
  inside the corrected photo, as in Lightroom, so no grey corners or edge marks show. Perspective corrections still
  need Constrain Crop to do the same.

### The Flatpak may talk to the accessibility bus
- The Flatpak package now has access to the accessibility bus (`org.a11y.Bus`) and no other new permission; its network, Pictures folder and GPU access are unchanged. Without it the sandbox hid the bus, which AccessKit needs to reach a screen reader such as Orca; this has not been tried with Orca yet. The Flatpak build is the only one affected.

### A keyboard shortcut for Clear Color Label
- Clear Color Label is now a command of its own in Help ▸ Keyboard Shortcuts, so it can have a key like Set Rating or
  Set Flag; before, only the red, yellow, green and blue labels (6–9) had keys and clearing a label was menu-only. It has
  no key until you give it one. Photo ▸ Set Color Label ▸ None runs it and shows its key. The key clears the label of
  the selected photos as one undo step, only the active photo in Compare and Survey, and moves on with Auto Advance,
  as the other label keys do.

### Samsung panoramas import
- Some panoramas from Samsung phones were refused as truncated ("the image data doesn't end with an end-of-image
  marker"), although other apps open them whole: their image data runs straight into the Samsung (SEF) block at the
  end of the file, with no end-of-image marker in between. When the file ends with a valid SEF block, the image now
  ends where that block begins, so these photos import, show and build previews. A JPEG that is really cut short is
  still refused.

### Photos waiting for a library wait for a running import too
- Photos given on the command line or dropped on the launch list are imported once a library opens. If another import
  or a Synchronize Folder is still running then, they now wait for it to end instead of being dropped, and a message
  says so (issue #2779).

### Export sizes keep the pixels typed
- Export ▸ Image Sizing kept pixel sizes only in steps of 16, so a typed 1080 became 1088 and 3000 became 3008. The
  long edge, short edge, width and height fields now keep any whole number of pixels.

### The control channel refuses pointer positions that aren't on any screen
- `ui.click`, `ui.move`, `ui.drag`, `ui.dragWidget`, `ui.pointer` and `ui.scroll` with a coordinate or delta far past
  any screen (such as `1e308`) used to queue an infinite or NaN position. A debug build panicked on it and a release
  build handed it to every widget. Numbers outside ±1,000,000 are now an error, and nothing is queued.

### The histogram stays SDR when HDR is switched off
- After an HDR edit was dragged and HDR was then switched off, dragging a slider showed the old HDR histogram (with its
  SDR / HDR colour bar) again until the drag ended. The histogram now follows the edit: an SDR edit shows the SDR
  histogram while you drag, too.

### At most 64 red eye corrections per photo
- Every pixel of a render goes through every red eye correction, so a sidecar, preset or agent with thousands of
  them could stall a preview or export for hours. A photo now renders its first 64, and Red Eye refuses a 65th.

### Reliability
- A damaged or crafted Olympus ORF, Samsung SRW, Sony ARW or Pentax PEF whose strip sizes add up past the largest
  64-bit number no longer crashes LightCraft (debug builds) when it is read: the file is refused, or read as far as
  its data go.

### A colour-range mask keeps at most 64 samples, however it arrives
- A colour-range mask compares every pixel with every colour it has sampled, so a mask with thousands of samples
  could stall a render or export, or lose the GPU for the rest of the session. `mask.add` and `mask.update` already
  kept the first 64; a sidecar's `lc:settings`, a preset, `develop.merge`, `render --settings` and the catalog and
  edit history now keep the first 64 too, in order, and the extra ones are skipped as they are read. Masks made in
  the app (up to 5 samples) are unchanged.

### A SAM 3 model in the wrong format says so
- Object and Describe need `model.safetensors` from `facebook/sam3` in the Hugging Face format. The
  `sam3.safetensors` on community mirrors is Meta's original checkpoint, with other tensor names; installed in its
  place, AI masks failed with "unsupported dtype C64". LightCraft now says that the file is Meta's original
  checkpoint and which file it needs instead.

### Reliability
- A photo with a mask id at the 32-bit limit (from a damaged or hand-edited sidecar, a paste or an agent) no longer
  breaks the masks added after it: new masks, duplicates and the masks of a preset each get an id no other mask has.
  Before, the next id wrapped around to 0, so a second new mask shared the first one's id (debug builds crashed).

## 2026-10-29

### A person's page opens in seconds in a large library
- Finding the unnamed faces that look like a person (a person's page, and again after each face confirmed there) now
  runs on every processor core, and each comparison of two faces uses the processor's vector instructions. In a
  library of 92 000 unnamed faces, a person with 4 100 named ones is estimated to have taken about 2 minutes 40 seconds
  on one core of an Apple M1 Pro, with the window frozen, and now about 3 seconds (both measured on 3 000 of those
  faces, 5.3 s and 0.1 s, and scaled up). Name suggestions and the order of the unnamed
  faces get the faster comparison too.

### Move Folder To… no longer freezes the window
- Move Folder To…, in the menu of a folder in Folders or Local, now opens its folder dialog the way Import and Move to
  Folder… do: the window keeps drawing and answering while you choose, and the folder moves when the dialog closes,
  with the same "Moved; N photo(s) relinked" message. Before, the dialog held up the whole window until it closed;
  on Linux with X11 the app could stop responding altogether. While the dialog is open, another library can't be
  opened (the move belongs to the library it was started in), and while Open Library… or New Library… waits for
  its folder, Move Folder To… is unavailable.

### A library on a disconnected drive is reported at launch, not replaced
- When the library LightCraft last opened is missing at launch, because its drive or network share isn't connected
  yet or it was moved, the window now says it couldn't open the library and offers Try Again, Choose Another
  Library…, Continue Without Saving and Quit. Before, LightCraft quietly made a new, empty library at that path,
  filled it with the demo photos and opened it, so it looked as if the photos and edits were gone. Nothing is
  written there now, and Try Again opens the library once its drive or share is back: on an empty folder left in
  its place, such as a share's mount point, it says so again instead of making a new library there. A library
  folder LightCraft isn't allowed to read is reported as unreadable, with the system's reason, not as gone. A
  library given with `--library` or `LIGHTCRAFT_LIBRARY`, and the default location on first launch, are still
  created as before.

### The histogram's clipping buttons read in light themes
- The two buttons at the histogram's top corners (shadow and highlight clipping) are no longer near-black tiles with a
  grey chevron. They take the theme's own raised fill, and the chevron stands out from it in Charcoal, Midnight, Silver
  and Paper alike.

### Object and Describe masks show their pins
- With Show Pins on, an Object mask now has a pin where you first clicked the object, and a Describe mask has one in
  the middle of what its description found. Before, these masks had no pin on the photo, so they couldn't be picked
  there. Clicking a pin selects its mask; dragging it changes nothing, as these masks follow what they selected.
  With the Object tool on, a click on another mask's pin selects that mask too, instead of adding a click to the
  selected Object mask, and a click on the selected mask's own pin adds nothing. Subject, Sky, Background and the
  range masks still have no pin.

### A dialog no longer dims the macOS title bar
- On macOS the top bar is the window's title bar, and the window buttons drawn over it stayed bright while a dialog dimmed
  the bar under them. As under a macOS sheet, the dialog's backdrop now leaves the bar alone: its buttons are inactive, a
  click on it does not close the dialog, and dragging its empty space still moves the window. Windows, Linux and full
  screen are unchanged.

## 2026-10-28

### The empty photo grid names Import Photos' shortcut as it is bound
- When a view is empty and the way in is File ▸ Import Photos…, the message under "No photos" used a fixed "Cmd+Shift+I" (or a translation's fixed copy of it) whatever the platform or the binding. It now shows the key as the menu bar writes it (on a Mac its glyphs, elsewhere Ctrl+Shift+I) on its own line under the sentence, follows a remapped key, and names no key when Import Photos has none. The sentence now wraps in a narrow window instead of running off its edge.

### The photo in Detail is named with its file for screen readers
- With VoiceOver, the photo in Detail view is now announced with its file name, rating, flag and colour label ("Photo:
  IMG_0042.JPG, rating 4 of 5, picked") instead of only "Photo", as the grid names the same photo.

### The grid's thumbnail size slider is a slider to screen readers
- With VoiceOver, the Thumbnail size control at the right of the grid's bottom bar is now announced as a slider with its
  value and range, instead of a button with no value. Increment and Decrement (VoiceOver's Control-Option-Up and Down) and,
  while it has the keyboard focus, the Up and Down arrow keys change it by one step, as the `=` and `-` keys do.

### Local's standard places can't be renamed by mistake
- The Pictures, Desktop, Downloads and Home rows of Local no longer offer Rename Folder… or Move Folder To…. Before,
  the Rename prompt began with the row's translated label rather than the folder's name, so in German pressing OK
  on “Bilder” renamed your real Pictures folder to “Bilder”, and Home could be renamed the same way. Folders inside
  them, and folders you keep in Local with Browse Folder…, rename as before, starting from their real name. The
  `folder.rename` and `folder.move` commands now refuse the home folder and its Pictures, Desktop and Downloads too,
  so a script or an agent can't do it either.

### The window's parts are named for screen readers
- The top bar, the tool strip and the bottom bar are now announced as toolbars (Top bar, Tool strip, Bottom bar), and the
  sidebar (Library), the photos, the Tools panel (or Presets) and the filmstrip as landmarks, so a screen reader can list
  them and jump to one instead of walking every control. Nothing on screen changes. Not yet tried with a real VoiceOver session.

### Dialogs are exposed to screen readers as dialogs
- Export, Settings and the other dialogs, the library chooser and the prompts that stop the window (the quit question, a
  library that could not be opened, a settings file problem) are now exposed to screen readers as dialogs: modal ones, so the
  rest of the window is marked as blocked while one is open, and an alert dialog for the prompts. The answer to Check for
  Updates is a dialog too, but not a modal one. Before, each was a plain group that only carried the dialog's title.
- An alert dialog also carries what it says as its description: a screen reader can read the library problem's path, error and
  explanation, or a prompt's text, together with the dialog.

### Screen readers no longer read the shortcut with every button name
- Icon-only buttons (the tool strip, the view buttons and Before/After and Filmstrip in the bottom bar, the top bar's
  Import Photos…, the mask overlay and White Balance Selector buttons, the slideshow controls) are now announced by
  their label alone ("Edit", "Presets", "Photo Grid"), and the shortcut is the button's description ("E", "Shift+P",
  "G"), which VoiceOver reads after a pause or on request. Before, it read "Edit (E)" every time it landed on the
  button. This holds in every language, including Japanese and Traditional Chinese, which write the shortcut in
  full-width brackets. The tooltip you see on hover is unchanged.

## 2026-10-27

### Transparent images stay transparent in PNG, TIFF and WebP exports
- Exporting a PNG logo or cut-out with transparency as PNG, TIFF or WebP keeps its transparency, instead of
  flattening it onto white (issue #2976). Edits apply to the colour only; crop, rotation, lens and Transform
  corrections and resizing move the transparency with the picture, and hard and soft edges keep their colour. All
  three store it as straight (unassociated) alpha. JPEG, and the other formats without transparency in this export,
  still composite onto white, and the grid and loupe still show transparent areas on white. Transparent exports
  render on the CPU for now; other photos still use the GPU. If an export that can keep alpha uses
  a Smart Preview for an original format that can carry transparency, the completion message asks
  you to reconnect the original and export again to preserve transparency.

### One feedback row in the macOS Help menu
- On macOS the Help menu showed macOS's own "Send LightCraft Feedback" row above LightCraft's Send Feedback…. Only
  LightCraft's row is left; it opens a new issue on the project's GitHub. (A `--memory` session doesn't change that
  setting, so on a Mac where LightCraft only ever ran that way macOS's row stays.)

### The Edit menu loses its Language submenu
- Choose the interface language in Settings ▸ General ▸ Language, which already lists every language. Edit no longer carries 18 more rows for it, on any platform.

### The Edit menu groups Select Only Active Photo and Paste Settings from Previous with their kin
- Select Only Active Photo now sits under Deselect All, and Paste Settings from Previous under Paste Selected Settings…, instead of both after Settings…, near the end of the Edit menu. On macOS, where Settings… lives in the application menu, the Edit menu no longer shows two separator lines in a row.

### Screen readers name the sidebar's disclosure triangles
- Each triangle in the left sidebar (album folders, local folders, By Date, imported folders, keywords) and in the
  keyword list now says which row it opens or closes: "Expand Travel", "Collapse 2026". They were all named just
  "Expand" or "Collapse", so VoiceOver read a list of identical buttons.

### Screen readers and Voice Control name the grid's date headers as they read
- A date header in the photo grid is now named with the text it shows ("Sunday, 20 September 2026 · 1 photo"), where
  it was named with the bare date key ("2026-09-20"). VoiceOver reads what a sighted person reads, and Voice Control's
  "click Sunday" finds the header.

### Reading a photo from a network share asks the server less
- Checking a photo (before an import, and for Reload, Recheck, Relink and Convert) asked for the file's size, then
  opened it, then asked for its modification time as a question of its own. It now opens the file once and reads
  both from the open file, so each photo costs the server fewer round trips (about a quarter less time to read a
  set of photos from an SMB share, in one measurement on one share). What is imported and the messages for a file
  that can't be read are the same.

### A refused name prompt stays open and says why
- A one-line prompt (Rename Folder, New Folder on Disk, the preset and version names, New Library for a name it can't
  use, Auto-Tag from Tracklog) that the app refuses, for example a folder name that is taken, now stays open with what
  you typed and shows the reason, so you can change the name. Before, it closed without a word. A New Folder on Disk
  that works now says so: “Created folder “Selects” in “2026/Shoot””. Cancel and Esc still close the prompt.

### The macOS menu bar shows every row
- File ▸ Export… no longer reads “Custom…”, File ▸ Export with Preset keeps its Custom… row, and Photo ▸ Add to Album keeps New Album…. When two menu rows ran the same command, the menu bar left the second one out and gave the first one its label; now each row is its own item and a click on either one runs the command. The View menu now also lists its second Layout Image row (without a key), as the in-window menu does.

### Shortcuts read the same way everywhere on macOS
- Wherever LightCraft shows a shortcut (the menu bar's labels, a button's tooltip, the empty-library hint, the
  line under "No photos" in an empty album, the Keyboard Shortcuts dialog and its search) it lists the modifiers in
  the order macOS menus use, Control, Option, Shift, Command: `⇧⌘I` where it used to say `⌘⇧I`. The line under
  "No photos" also shows the shortcut as it is bound now, and as Ctrl+Shift+I on Windows and Linux, where it
  always said Cmd+Shift+I. Windows and Linux otherwise keep the order a shortcut is written in.

### Screen readers name a slider's value field "value"
- The number beside a slider is now named "Exposure value" (the slider's name and "value"), and "Click to type a value,
  drag to change it" is its description. It was named "Exposure: Click to type a value, drag to change it", so
  VoiceOver read the whole sentence each time it reached the field, once for every slider in the Edit panel.

### The Window menu lists the open windows
- On macOS the Window menu now shows a row for each open window (the main window, and the second one from
  Window ▸ Second Window while it is open), below Bring All to Front. Before, the menu ended at Bring All to Front
  and listed no window. macOS also adds its own window items there: Fill, Center, Move & Resize and Full Screen Tile
  on macOS 15 and later, and Minimize All, Zoom All and Arrange in Front while Option is held.


## 2026-10-26

### Panels come back as they were
- Close Masking, Crop, Remove or Red Eye and the panel you came from is there again, at the same width and scroll
  position, and the photo doesn't move; if the panel was hidden, it stays hidden. Pressing a panel key a second time
  (I for Info, M for Masking, C for Crop, H for Remove) or its tool-strip button puts back exactly what the right
  column showed before: Edit → I → I is Edit again, Masks → I → I is Masks, and a closed panel stays closed.

## 2026-10-25

### Import from Folder… offers the photos you browsed in Local
- A folder you browsed in Local no longer shows its photos as "In library" and out of reach in the Import review:
  they are offered, checked, and importing them brings the browsed photos (with their edits) into the library where
  they are. Copy and Move still leave them out, since they can't be copied from where they already are, and the
  review says keywords and presets apply to new files only when they are set for such photos.
- A copy you only browsed in Local (another path with the same content) no longer makes the import report "already in
  the library", even after the library photo was permanently deleted and the library reopened, and a library photo
  with the same content is matched before a browsed copy is promoted. Several browsed copies of one file import once.
- Files with the same content as a browsed photo are listed as identical copies in the folder, not as already in the
  library, which doesn't have them. With Copy or Move, which leave the browsed photo out, the first of those files
  that isn't browsed itself is offered and checked instead, so that content can still be copied in from the folder.
- A browsed file that another application replaced since (its size on disk is no longer the one that was browsed) is
  read again: it is compared with the library by what it is now, and importing it brings its record up to date (size,
  dimensions, content) as it joins the library.

### A one-field white balance edit no longer shifts the other one
- Settings that name only a white balance temperature, or only a tint — `develop.merge`,
  `lightcraft-cli render --settings <partial JSON>`, an MCP `set_develop {settings: …}` call, or a hand-written
  preset naming one of the two — used to change the colour balance of photos they never mentioned. On a raw edited in
  Kelvin the field the partial left out was re-read on the other scale: `wb {temp: 5800}` on a photo at 5000 K /
  +12 tint came back at 5800 K with the +12 read as a relative shift, moving the green–magenta balance by a visible
  amount. The kept field now carries the look the photo had, and the result is stored on the scale that photo is
  edited on.
- The same partial on a photo still on As Shot — or on a named white balance preset, on a raw with a Kelvin scale —
  stored the number without any render ever reading it: those modes answer their own white, so the panel showed
  5800 K over a picture still at the file's white. That white is now written out as Custom values before the partial
  lands; a partial that names a mode itself still gets that mode.
- Presets made from a photo and the crs / XMP and Luminar importers name mode, temperature, tint and scale together,
  and partials naming both fields (or neither) behave exactly as before; a partial that says `"scale": "kelvin"` is
  still read in Kelvin.

### JPEG ICC chunks are validated before colour conversion
- JPEG ICC profiles are assembled only when every chunk is present exactly once, the sequence numbers and
  declared totals agree, and every APP2 segment is complete. Reordered valid chunks still work. An invalid
  sequence uses the existing unsupported-profile sRGB fallback, including when the JPEG is a raw preview.

## 2026-10-26

### Pushed shadows of raws no longer turn magenta
- Raw decoding no longer clips each colour channel at zero. Near black, sensor noise through the camera's colour
  matrix has negative values, and clipping kept only the positive half of each channel's noise, so dark areas
  pushed up came out purple or magenta, most visibly with saturating camera profiles. In the fitted view, thumbnails
  and other views smaller than the photo, where neighbouring pixels are averaged first, pushed shadows now keep their
  real colour (a lens-cap frame pushed 4 EV rendered magenta; it is now black), and cached thumbnails are rendered
  again. At 100% and in full-size exports white balance still clips each channel before noise reduction (#840).

### `>=` and `<=` work in the search box
- Fielded search tokens now take inclusive comparisons: `rating:>=3`, `iso:<=400`, `f:>=2.8`, `focal:<=50`. Before,
  the `=` was read as part of the number, so such a search quietly showed no photos at all.

### Keywords
- **No more ghost text in the Keywords list.** Some cameras write their whole keyword list as one metadata entry,
  a keyword a line; LightCraft now reads it as one keyword a line, and repairs libraries that already hold such a
  keyword when they open. A name with a line break in it is drawn on one line in the sidebar and the Keyword List.

### The mask overlay shows when it helps
- One rule now decides when a mask's overlay covers the photo: when you switch it on with **O** (or the eye by the
  Masks title), while the pointer is on one of the mask's parts (the rows under its name) or its pin, or by itself for a mask that
  has no settings yet, so you see what it selects. The pointer on the mask's own row shows nothing, so its eye
  switches the effect on and off with nothing over the photo. A mask with settings (its own or a preset's) never shows the overlay by itself, so you can
  judge its effect: picking, creating, duplicating or adding to such a mask no longer covers the photo. While a
  slider is at work nothing covers the photo, not even an overlay switched on with O; it comes back when you let go.
  During a mask drag or a brush stroke, hovering shows no overlay; an overlay switched on with O, or a mask without
  settings, keeps showing what it selects. While an Object click or a description is still being computed, no stand-in
  overlay shows.
### Color Mixer: HSL
- **Color Mixer: HSL**, laid out as in Lightroom Classic: **Mixer | Point Color** tabs, then
  **Adjust: HSL / Color**. HSL shows **Hue, Saturation, Luminance** or **All** (the three stacked,
  each with its heading): eight colour sliders each, with coloured tracks, and a targeted
  adjustment per group. HSL is the default and your choice is remembered. Point Color is now the
  Color Mixer's second tab.
### Import rename numbering stops safely at its limit
- Copy and Move imports can use the last representable rename number once. If more renamed files remain, each is
  reported as failed with guidance to lower `renameStart` or leave `rename` blank; completed transfers stay
  accounted for and catalogued. A `renameStart` value outside this platform's range is rejected before setup.

### Incomplete timestamps no longer become plausible photo times
- An ISO date ending in `T`, a clock with extra components, or a malformed fractional second is no longer read as a
  different valid time. XMP keeps the original property available and can use the next valid capture-time field;
  GPX treats an invalid point time as untimed, so it cannot tag a photo at a fabricated time.

### Invalid EXIF capture clocks no longer become plausible dates
- An EXIF capture time with extra clock components is ignored as a whole. LightCraft can use a valid DateTimeDigitized,
  IFD0 DateTime or embedded XMP value instead, while All Metadata continues to show the original tag. This also keeps
  malformed timestamps from creating false matches when geotagging from a track log.

### Drags reach the screen a frame sooner
- The window queues one frame ahead of the display again instead of two, as eframe does by default (since #136 it
  used egui-wgpu's high-throughput setting). Sliders, crop handles, brushes and every other drag show up one display
  frame sooner: 8.3 ms at 120 Hz, 16.7 ms at 60 Hz. On a MacBook Pro at 120 Hz, a heavy develop drag went from
  about 18 ms to about 10 ms between a frame being handed to macOS and macOS compositing it, with the same 120 frames
  a second. On a Mac the window also holds one drawable less: its width × height × 4 bytes, 15–22 MB for a
  1200–1500-point-wide window on a Retina display.

## 2026-10-28

### Choose how many of a person's faces a name suggestion is based on
- Settings ▸ Faces ▸ Matching ▸ Faces per person in a match: a face was always matched to a person by the mean of the
  2 of their faces most like it, so in a large library two odd photos of someone (blurred, in profile) were enough for
  a stranger to be suggested as them, and confirming the suggestions in a batch then snowballed. Choose 1 to 8 (2 is
  still the default): more faces mean fewer wrong suggestions for people with many photos. Only the scores of people
  with more faces than the count before can fall: a person with fewer faces is scored on the ones they have, so one
  face keeps the same score at every count. It applies to name suggestions, a person's More faces and the unnamed
  faces. Agents:
  `faces.matching {topFaces}`; `faces.suggest` and `faces.evaluate` take `topFaces` too, so `faces.evaluate` can
  compare counts on your own photos. (#3250)

## 2026-10-24

### Reduce motion
- **Settings ▸ Interface ▸ Reduce motion** (`view.reduceMotion` for scripts and agents) turns off the animations
  that move or turn: a click on the photo or Z zooms at once instead of easing in, the interface's own small easing
  stops, every spinner (a busy button's too) becomes a still dot, and every sweeping progress bar becomes a still
  segment, and scrolling to a photo (the grid and the filmstrip following the active photo) jumps instead of
  gliding. Fades that tell you something changed (toasts, the slideshow's crossfade and its control bar) stay. On macOS
  it follows System Settings ▸ Accessibility ▸ Display ▸ Reduce motion until you change it in Settings; **Use the
  system setting** beside the tick box hands the choice back. On Windows, Linux and the web version it is manual for
  now (off by default). Pinch and scroll zoom were never animated.

### Settings has a filter that finds a section on whatever tab it is
- Settings has a filter above its tabs. Type a word, or part of one, and the sections that have it are listed with
  the tab each is on, whichever tab was open: the names of tabs and sections, labels, buttons and explanations
  are all looked through, and every word typed has to be there. Click a section (or press Return for the first, or ↓
  to go down to them) and its tab opens at it. Esc empties the filter; a second Esc closes Settings. The choices of a
  closed list and tooltips are not looked through. Scripts: `field:settingsFilter`, `settingsFound:<tab>:<section>`
  for each section found, and `heading:<its English name>` for where a section starts, whatever the interface
  language.
### AI Denoise follows the photo's real noise
- The built-in denoiser used to read a photo's fine texture as noise, so it always believed a photo was at least as noisy as
  about ISO 12800 and over-smoothed quiet photos while under-cleaning noisy ones. It now measures each colour channel
  separately, ignores texture, and sets its strength from the noise it actually finds. On clean photos from a Canon EOS R and
  an R6 Mark III with noise added at real ISO levels, the result at ISO 25600 is 2.2 to 2.7 dB closer to the original, and at
  ISO 51200 about 5.5 dB closer; at ISO 6400 it is 0.6 to 1.0 dB closer, and quiet photos are no longer smoothed
  needlessly. Photos denoised before are denoised again when they are next needed. See [AI Denoise](denoise.md).

### Better built-in AI Denoise
- The built-in denoiser now cleans with block-matching collaborative filtering: similar blocks of the picture are
  grouped, transformed together and thresholded, so more fine detail survives at the same level of cleaning. On a
  public raw with added noise it scores 0.25 to 0.6 dB higher than before at every noise level and keeps more
  texture at medium to extreme noise (medium: 44 % of it against 42 %; extreme: 12 % against 9 %), a little less at
  light noise (58 % against 62 %), with no colour blotches or isolated specks. It is as fast as the old filter on the processor, and when the computer has a graphics card that is faster
  it runs there: on an RTX 4080 SUPER a photo's tiles go about 6 to 10 times faster, with the same picture (Settings ▸ AI
  Denoise ▸ Run on chooses; Automatic times both). Photos
  denoised before are denoised again the next time they are needed. See [AI Denoise](denoise.md).

### Imports and moves on a network share ask it less
- Import no longer asks a network share about each photo's `.xmp` sidecar (up to nine names, each a round trip) when
  the folder's listing, which the import or the Add Photos review has already read, shows there is none. A sidecar in
  any letter case (`.xmp`, `.XMP`, `.Xmp`, or `<file name>.xmp`) is still found and read. A folder that changed since
  it was listed, or was too recently changed to tell, is asked about photo by photo. For the folders that have not
  changed since the review listed them, importing the photos picked in the review also stops asking the share
  whether each one is a file or a folder before the first one is handled.
- Renaming photos, moving them to another folder, and undoing either look for their sidecars in one listing of each
  folder that eight or more photos leave, instead of asking for four names per photo. Sidecars the listing shows
  still move with their photos (`.xmp` or `.XMP`, as before).
- Folders that could not be listed completely or whose time can't be read, and files you add one by one, are checked
  as before.

### Drag and drop says what a drop will do
- Photos dragged over an album now say how many a drop adds ("Add 2 photos to “Garden”"), or "Already in “Garden”"
  when it holds them all, in which case letting go does nothing at all (no undo step, no message). When some are there
  already, the message after the drop says how many. Over the Keyword List, the label says how many photos get the
  keyword, or that they all have it.
- Rows that can't take photos now show it instead of staying silent: a smart album, an album folder and the Keywords
  in the sidebar show the not-allowed cursor while photos are over them, and letting go says why and where to drop
  instead (Edit Smart Album…, an album inside the folder, the Keyword List).
- A keyword dragged over itself or over a keyword inside it shows the not-allowed cursor and says "Can't go inside
  itself".
- Esc gives up a drag of photos, as it already did for albums, sidebar sections and keywords: that press ends the drag and does nothing else
  (it does not also close a dialog, leave full screen or light back on). A drag started before entering full screen or a slideshow now ends with the mouse button, so Esc works there again.
### A library keeps a copy of itself before it is upgraded
- Opening a library saved in an older catalog format upgrades it, and versions that don't know the new format can't
  open it afterward. In the desktop app, the library as it was is now kept beside it (`catalog.snap.v<format>-<seq>`,
  `catalog.log.v<format>-<seq>`), and LightCraft says where once: to go back, see `docs/catalog-persistence.md`. A
  library that can't be kept is not upgraded. The browser build keeps no copy (it always runs the newest version).
### A right-click on a text field while you carry photos opens no menu
- While you drag photos from the grid, a right-click on a text field, such as the search box, opens no Cut, Copy and
  Paste menu. Before, the menu opened over the field the photos were on. Right-clicking a field without a drag works
  as before.

### Typed GPS coordinates are validated before editing metadata

- Entered coordinates must contain a complete decimal or degrees/minutes/seconds value. Unknown text, exponent notation, wrong-axis or conflicting hemispheres, and minutes or seconds outside [0,60) are rejected instead of being silently ignored and reinterpreted. A rejected GPS value also leaves the other fields in the same metadata edit unchanged.

### The Slideshow settings page stays put while the preview renders

- In Settings ▸ Slideshow, the line under the slide preview ("The selected photo as a slide…") now shows from the first
  frame instead of only once the preview has finished rendering. Before, it appeared with the render, pushing the page
  below it down by a line, so a click made in that moment could land beside the control you aimed at.

### A refused move no longer switches the Move Photos question off
- Ticking Don't ask again in the question that appears when you drop photos on a Folders row used to be remembered even when the move was then refused (for example because a file of the same name is already in that folder). The choice is now kept only once the move has started, so a refused move leaves the question on.

### Importing a folder from a network share waits less
- After the import review, the import used to check that each photo was still as the review had seen it by asking the
  disk about one photo after another, so on a network share every photo waited for a round trip to the server. It now
  asks about up to 16 photos at a time, the same wait for every 16 instead of for each one. Reading the photos in the review
  is unchanged.
- Looking for each photo's `.xmp` sidecar, which asks the disk several names for every photo, also goes up to 16
  photos at a time.

### Original export checks embedded place names when removing location
- Original copies are refused when “Remove Location Info” is enabled and the source contains GPS or a nonblank sublocation, city, state or country. Use JPEG or TIFF for rendered output; DNG is available for raw photos.

### Auto straighten finds the horizon and plumb lines
- Auto straighten (Auto in the crop panel, or a double-click with the Straighten tool) now finds a sea or
  landscape horizon among waves and clouds, and levels buildings by where their verticals converge, so a photo shot
  upward is no longer turned by the lean of its walls. Measured on 113 photos straightened by hand in Lightroom
  Classic, it straightens 50 of them instead of 29, without making more of them worse.
- It turns a photo by at most 5° (before: 10°); only two of those photos needed more.

### Sidecar keywords stay searchable in other applications
- Saving an XMP sidecar wrote each keyword's path into `dc:subject`, so after any change, even a star rating, a
  photo keyworded `Places|Italy|Rome` listed `Places|Italy|Rome` there instead of `Places`, `Italy` and `Rome`,
  and a search for "Rome" in Lightroom, darktable, digiKam or another DAM no longer found it. Sidecars now get the
  names in `dc:subject` and the paths in `lr:hierarchicalSubject`, as Lightroom Classic writes them, and LightCraft
  reads them back as the same keywords. A sidecar written by an earlier version is put right the next time it is
  saved.


### A change that could only be partly taken back is saved and can be undone
- When a change made of several steps (such as deleting photos that sit in stacks) failed part-way and LightCraft
  could not put everything back, what it had changed stayed in the open library but was neither saved nor undoable,
  so a restart brought back the old state and Undo could not finish the job. Such a change is now saved as it
  stands, the error says it was only partly taken back, and Undo finishes taking it back once whatever stopped the
  rollback (such as a file that could not be moved back) is gone. While that remains, Undo reports it and keeps the
  rest of the change.

### Relative-date filters and smart albums follow the clock
- A current view or source count using “in the last” rules now refreshes when the session clock moves into a new
  minute, even when no catalog edit occurred. This fixes stale photos remaining in the grid and stale counts for
  direct or nested smart albums. Held views keep photos that expired until Refresh View while admitting photos that
  newly match; expiry itself does not create an undo step.

### The histogram's tonal zones adjust the Basic tones
- The histogram is a control surface again, as in Lightroom Classic: hovering one of its five zones (Blacks, Shadows,
  Exposure, Highlights, Whites) tints it and shows its name and value under the plot ("Exposure: +0.45 EV"). Dragging one
  sideways moves that control — the zone you pressed stays locked while the pointer crosses the others, Shift drags a
  tenth as far, and the whole drag is one undo step. Double-clicking a zone puts its control back to its default.

### Drag the parametric Tone Curve
- In the Tone Curve's parametric mode the graph is now drawn from the renderer's own curve, so it always matches the
  photo, and the line can be dragged: pressing it picks the region under the pointer (Highlights, Lights, Darks or
  Shadows) and moving up or down changes that slider, as one undo step. Hovering the line names the region first.
## 2026-10-24

### Virtual-copy numbering stops cleanly at its limit
- Creating a numbered virtual copy now reports when the `Copy N` sequence is exhausted, before any copies in a
  batch are created. An explicit name remains available even when the numeric sequence is full.

### A right-click while you carry photos opens no menu
- While you drag photos from the grid, a right-click opens no context menu, on an album, folder or keyword row in
  the sidebar or on any other row or thumbnail that has one. Before, the menu opened on the row the photos were over.
  The menu of a text field (Cut, Copy, Paste) is not held back.

### Adding photos that are already in an album no longer costs an undo step
- Add to Album and dragging photos to an album now leave the album, the undo history and Redo alone when every
  photo was in the album already. Before, they still recorded an undo step, so Redo was lost and Undo had a step
  that changed nothing. Photos the library no longer has (a selection kept after an Undo took them away) are also
  left out of a new album made from the selection, out of Add to Album, and out of the target album (B), which does
  nothing and says nothing when none of them is left, and counts only the photos it changed.

### Reorder rules and groups in the smart album editor
- Every rule and every group in the New / Edit Smart Album window has a grip (six dots) at the start of its row. Drag it
  to move the row: a line shows where it will land, the row's name follows the pointer, and Esc gives the drag up. Drop
  on a rule inside a group to put it in that group, beside the group's frame to take it out; drag a whole group to
  nest it in another. A group can't go inside itself or deeper than three levels: the pointer shows a not-allowed
  cursor and says why, and nothing moves. A group a move leaves empty goes away.
- With the keyboard, Tab to a grip and press ↑ or ↓ to move the row one place (at the end of a group it moves out of
  the group), → to move it into the group above it (or below it, if that is the one next to it) and ← to move it out
  of its group. The focus stays on the moved row's grip, and a screen reader says where the row is: "Rule 2 of 4:
  Rating is ≥ 3. Move with the arrow keys".
- OK saves the rules in the order shown, in one undo step like any other change to the rules.

### Lightroom catalog import keeps the settings of each history step
- Importing a Lightroom Classic catalog saves its history steps and snapshots in a recovery archive in the library.
  For catalogs from Lightroom Classic 13 and later, the archive kept each step's name and date but not its
  settings, because those versions store them compressed. They are now decoded and kept. A step whose settings
  can't be read is kept without them, with a warning, and the import goes on.
- When an archive with the history settings would be too big (over 32 MiB), it is now saved without them, with a
  warning, instead of not at all.

### Big libraries take less memory
- Photos whose develop settings are equal now hold them once in memory: every unedited JPEG, PNG or other rendered
  file, every raw on the same import look, and the equal history steps, versions and import looks of one photo. (A
  raw's unedited Kelvin settings carry its own as-shot white balance, so those share only with raws of the very same
  white balance.) On a test library of 100,000 photos, 90 % unedited JPEGs, 8 % raws with one as-shot white balance
  and 2 % edited, a photo takes about 2.8 kB where it took 4.4 kB (285 MB instead of 441 MB). Nothing changes on
  screen, and the library's files are byte for byte what they were, so earlier versions open them as before.
### An album caught in a loop is empty, and says so
- A smart album that tests another album, which tests it back (or that tests itself), used to show a share of
  its photos, and which photos depended on the album you asked about. Now every album on such a loop shows no
  photos, however you look at it: in the grid, in the count beside it in the sidebar, and in an Album rule of
  another smart album.
- The empty album says why instead of "No photos": "This album is in a loop, so it shows nothing", then the album it
  loops through and where to fix it (Edit Smart Album…). The row in the sidebar keeps its ⚠, and hovering it says the
  same.
- An album that only tests a looping album is not on the loop: it keeps working, and sees the looping album as empty
  (so an Album rule set to "isn't" that album matches every photo). Change the rules of one album on the loop and its albums hold
  their photos again.
- A library that already holds such a loop opens as before; only what the albums on it show changes.
## 2026-10-23

### AI Denoise works out of the box
- Turning on AI Denoise no longer asks for an ONNX model and a `denoise-model.json`: LightCraft's own built-in
  denoiser runs automatically. Installing a model of your own is optional (Settings ▸ AI Denoise ▸ Your own model);
  Stop using returns to the built-in one. The set-up prompt and its "resume after installing" flow are gone. See
  [AI Denoise](denoise.md).
- The built-in denoiser measures the photo's noise once, cleans the four colour planes together on variance-stabilised
  data (so colour blotches go too), and cleans harder, with a second pass, the noisier the photo is. Colour noise gets
  a wider pass of its own, and in heavy noise isolated specks are smoothed away. On a public raw with added noise it
  scores 3.7 to 10.4 dB higher than the noisy picture, the most at heavy noise, and keeps more fine texture there
  than before (heavy noise: 22 % of it against 20 %; extreme: 9 % against 7 %).

### Export subfolders stay inside the export folder
- An export subfolder (typed in the Export dialog, saved in a preset or passed to `export`) can no longer lead
  outside the chosen folder (issue #2571). `..` and `.` parts and a leading `/` are dropped, and `\` and `:` become
  `_`, so a shared preset with `../..` in its subfolder writes inside your folder instead of elsewhere on disk.
  Nested subfolders such as `Client/Jobs` still work.

### Place names always download into the settings folder
- Download Place Names (for Fill Location from GPS) always saves the GeoNames files in the settings folder (issue
  #2575). An agent or script driving LightCraft could name another folder and another server, and have that
  server's files written there; it is now refused. Each file is saved complete or not at all, and replaces whatever
  is in its place instead of writing through a link to somewhere else.

### Open or fold a whole branch of the sidebar
- Hold Option (Alt on Windows and Linux) and click a row's triangle in the left sidebar to open or fold that row
  and all the rows inside it, however many: a folder of albums with the folders in it, a folder of the library
  down to its last folder, a keyword with the keywords inside it, a year with its months. A plain click still
  opens or folds the one row.
- What you open or fold inside it afterwards holds for that row. A folder that appears inside it later is as
  the last Option-click on a row above it left the rest.
- In Local, Option-click folds everything inside the folder; opening opens the one folder (opening them all
  would read every folder inside from the disk).
- The sidebar's rows are not remembered between sessions, so a branch opened or folded this way starts again as
  the sidebar starts.
- For scripts: `ui.clickWidget` takes `alt: true` for this click.

### Videos in the grid are no longer sent to the image decoders
- A video in the library (an MP4 or MOV brought in from a Lightroom catalog) no longer asks the image decoders for a
  grid thumbnail (issue #2682). They can't read one, so each video failed with "unrecognised image format", showed a
  "!" and was tried again whenever the library changed, filling the log. Its cell now keeps the plain placeholder until
  LightCraft can show video frames. The background face search skips videos too, instead of failing on each one at
  every launch. A video is recognised by its type, by the format `VIDEO` that Lightroom catalogs
  give videos, or by its extension (`.mp4`, `.mov`, `.m4v`, `.avi`, `.mts`, `.m2ts`, `.3gp`, `.mkv`, `.webm`, `.wmv`,
  `.mpg`, `.mpeg`).
### Right-button drags no longer pick up photos in the grid
- Dragging with the right mouse button over a photo in the grid used to pick up the photos and, on a photo that wasn't
  selected, replace the selection with it. Now only the left button drags photos, and a right-button release while you
  are dragging photos no longer drops them on an album, folder or keyword. Right-click still opens the photo menu.

### A damaged GIF or BMP can no longer crash an import
- A GIF or BMP whose header claims an enormous picture (a file of a few dozen bytes can claim a billion pixels) is
  now refused with an error when importing or opening it (issue #2553). Before, LightCraft set aside memory for the
  whole picture, several gigabytes, and could close without warning, losing unsaved work. At import, a GIF or BMP
  picture larger than 4 megapixels now has its size read from the header instead of being decoded; smaller ones are
  still decoded, so a damaged file is caught then. A picture that is mostly blank (a run-length-encoded BMP that ends
  early, or a GIF whose first frame is smaller than the picture) still opens up to 4 megapixels; a larger one is
  refused, because opening it would still set aside memory for the whole picture.

### Merge previews after a failed one
- The HDR, Panorama and HDR Panorama dialogs make a new preview each time they open (issue #2708). After a preview
  had failed once, for example because a photo's file was missing, opening the dialog again with the same options
  showed neither a preview nor an error until an option was changed.

### Edits read from a sidecar are kept in range
- LightCraft edits read back from an XMP sidecar (Read Metadata from File, or at import) are now checked like presets
  and pasted settings: sliders and curves are kept in their ranges and the straighten angle within ±45° (issue
  #2555). A turned crop that reaches far past the photo is trimmed to the photo when it is shown or exported. Before,
  a damaged or hand-edited sidecar could set a crop that made a full-size export ask for trillions of pixels and
  close the app. Crops made with the crop tool are unchanged.

### Text boxes in Settings
- Esc in a text box of Settings (Copyright, Creator, the Auto Import album, the two External Editing boxes) gives
  the text back and stays in Settings; in the first three it used to save what was typed, and in all of them it
  closed the window. Those three now have the Cut / Copy / Paste menu too, and what is typed in Copyright or
  Creator is saved when another tab is clicked, where it used to be dropped.

### The histogram stays in view
- The histogram stays at the top of the Edit panel while its sliders scroll under it (issue #2679). It used to scroll
  away with them, so it was out of sight while using the sliders further down the panel.

### No maze pattern in noisy raws
- Flat areas of high-ISO raws, such as a dim wall or a blurred background, could show short horizontal and vertical
  strokes instead of grain, often orange and blue under warm light. Noise reduction made them stand out more, because
  it smooths the grain around them. The demosaic chose between a horizontal and a vertical guess at each pixel, and
  in a flat area the noise alone decided which. Where neither guess is clearly better it now blends the two, so the
  noise looks like grain. Edges are as sharp as before. Thumbnails and previews that LightCraft rendered from a raw
  are redrawn; the camera's own embedded preview, shown for an unedited raw until its render is ready, is unchanged.

### Tab leaves the name field in New Album, New Smart Album and the name prompts
- In New Album, New Smart Album, Save Metadata Preset and the other dialogs with one name field, the field has the
  keyboard focus when the dialog opens, and Tab now moves on to the check box, Cancel and OK (Shift+Tab goes back).
  Before, the field took the focus back every frame, so only Return and Esc got you out of it. Return still
  confirms and Esc still cancels.

### A thumbnail that can't be read is tried again only when its photo changes
- A file the grid can't draw (a damaged JPEG, a file the decoders can't read) was decoded again after every change to
  the library, even a change to another photo: face recognition and metadata reads at launch made each such file
  fail 20 to 40 times in a few minutes, one log warning each time (issue #2682). It is now tried again when that photo
  changes (Locate Missing File, Reload, an edit) or when the library can't say which photos changed. A photo whose
  file is missing, such as one on a drive that is unplugged, is still tried again at every change, so it comes back
  once the drive does.

### Foreign XMP metadata survives namespace-prefix collisions
- Saving a sidecar keeps another application's properties even when its namespace uses prefixes such as `lc`
  or `xmp`. Those foreign properties no longer become LightCraft settings or ratings when imported.

### The log can show every thumbnail and preview LightCraft asks for
- With `RUST_LOG=warn,lightcraft*=info,lightcraft_ui_egui::render=debug` (or `LIGHTCRAFT_LOG=debug`), the log has a
  line for each picture LightCraft asks for, with its file, and one for how it ended: drawn, or dropped and why.
  Before, only failures were logged, so the log couldn't tell a file asked for 37 times from one asked for once and
  failing inside (issue #2682).
  The usual log is unchanged. See [Get help with a problem](user/troubleshooting/get-help.md).

### Find Missing Photos finds the files of a library made on Windows
- A library made on Windows records its originals with Windows paths. Opened on macOS or Linux, its photos are
  missing until relinked, and Find Missing Photos found them only by their content, so it missed every photo it had
  no fingerprint for (such as photos brought in from a Lightroom catalog) or that had been edited since, even in a
  folder holding every file under the same name. It now matches them by name as it does any other photo: the name
  after the last `/` or `\`, in any letter case, checked against the size when the library has one. Several files
  of that name are still reported rather than guessed, and undo puts back the paths as they were.

### Auto straighten leaves straight photos alone
- Auto straighten (Auto in the crop panel, or a double-click with the Straighten tool) no longer turns a photo by
  more than 10°, and acts only when at least three lines agree. Before, it often turned photos that were straight:
  the edges of wooden planks, a branch or a bird's wing were taken for the horizon, sometimes for a 25° turn.
- When it finds no horizon or vertical lines, it says so instead of doing nothing without a word.

### PSD and PSB metadata stays available
- LightCraft now imports PSD and PSB files with EXIF and XMP image resources. Capture dates, GPS and descriptive fields
  stay available in All Metadata; PSD edit copies keep their capture date. Original exports with Remove Location Info enabled
  are refused when a PSD or PSB embeds GPS, since LightCraft cannot strip metadata from a byte-for-byte original copy.

### Quitting on macOS leaves no lock note
- Quitting LightCraft on macOS no longer leaves `catalog.lock.owner` in the library folder. The note, which names the
  program that has the library open, stayed behind after Quit and the window's close button, pointing at a process
  that no longer existed. The library's lock is now released as soon as everything is saved, as it already was on
  the other systems.

### Asking for the missing photos no longer freezes the window
- `library.missing` (the control channel and `mcp --connect`) looked at every photo's file on the thread that draws
  the window, so on a library of hundreds of thousands of photos on a network share the app stopped answering for
  minutes. The files are now checked in the background: a "Missing Photos" row in the activity stack counts them and
  its ✕ stops the check, and the request is answered with the same list when the check ends. A second request meanwhile
  shares the running check. A caller that stops waiting (the control server gives a request 60 s) gets the answer of
  that check when it asks again within ten minutes, instead of another walk of the share, as long as the photos have
  not changed since; otherwise the files are checked again. If photos change while the files are being checked (an
  import adds some, others are removed, moved to Recently Deleted or relinked), the answer leaves out the photos that
  no longer apply, a photo added meanwhile is not part of that check, and the answer is not kept for a later request.


### Choose where a Lightroom catalog goes
- File ▸ Import Lightroom Catalog… now asks first: merge the catalog's photos, collections and edits into the
  library open now, or create a new library for them, named after the catalog and placed next to the open library
  (both can be changed). LightCraft opens the new library, then imports the catalog into it. Cancel does nothing.
  Open Library… on a Lightroom catalog goes through the same choice.
- To import as before without the question, choose Settings ▸ General ▸ When importing a Lightroom catalog ▸
  Always merge into the open library, or tick Don't ask again in the window. Ask where to import it brings the
  question back.

### Choose which library opens at launch
- Settings ▸ General ▸ **At launch**: *Open the last library* (as before) or *Ask me*. With *Ask me*, LightCraft
  starts with a window listing your recent libraries: each one's name, the folder it is in and when you last opened
  it. One that is gone (moved, renamed, on a disconnected drive), can't be read or no longer holds a library is
  greyed out with the reason. Each one is checked in the background, showing *Checking…* until it answers (and that
  the drive isn't answering after 5 s), so the list never waits on a network share that is offline or a disk that
  has to wake up; File ▸ Open Recent Library uses the same answers (it greys out only libraries that are gone). Making the list only looks: it never locks or writes anything in your libraries, so one
  that another program has open is reported, with who has it, when you press **Open**, and the window stays. The
  last library is selected; **Open** (or Return, or a double-click) opens it,
  **Open Another…** asks for a folder, **New Library…** makes one, **Quit** (or Esc) quits. ↑ and ↓ move through
  the list.
- Holding Alt (Option on a Mac) as the window appears shows the same list once, over the library that opened: open
  another one from it, or press Esc to keep working where you were. On a Mac, an Option key held from before
  LightCraft starts is only noticed once it changes, so press it as the window appears.
- `--library` and `LIGHTCRAFT_LIBRARY` still decide the library when given, and `lightcraft-cli` never asks.
- File ▸ Open Recent Library ▸ **Remove from List** forgets one library, and the launch window's **Remove from
  List** does the same. Only the entry goes: the library and its photos stay where they are. Agents use
  `app.recentLibraries {remove: path}`; its list now also says when each library was last opened (`lastOpened`).
- Photos dropped on the window while the list (or the window of a library that couldn't open) is up wait for the
  library you open and are imported into it, as files given on the command line are; presets dropped then are
  refused with a note, since they belong to a library.

### Editing a smart album made from an album keeps the album
- A smart album saved from the view of an album stays limited to that album when you edit its rules and press OK. It used to match the whole library afterwards, because the rules dialog has no album field and replaced the album along with the rules.
### Drag photos from the filmstrip
- You can now drag a photo from the filmstrip onto the sidebar, as you can from the grid: onto an
  album, a folder or a keyword. Dragging a selected photo takes the whole selection; dragging one that isn't selected
  takes just that photo and selects it. In the Compare view, a photo that isn't selected is dragged alone and the
  selection, the active photo and the two photos on screen stay as they were. Clicking a filmstrip photo works as
  before: outside Compare it selects the photo, and in Compare a plain click puts the photo into the active side.
### Dropping photos on a folder or album that shares its name
- When photos are dragged onto a Folders row and another folder has the same name (two folders called `Home` on
  different disks), the label at the pointer, the Move Photos question and the message afterwards name the folder
  it is in, for example `Home (/Volumes/Archive/Photos)`, so you can tell which one you are about to move them
  into. Long parent paths keep their last names behind `…/`, unless that would read like another folder's path of the
  same name (a mirror on another disk): then the whole path is shown. A name that nothing else uses stays as it was, except that a network share's row is now
  named as the Folders list shows it (`photos on tokyo`) instead of by the last part of its mount path.
- Photos dropped on an album that shares its name with an album in another folder say so too (`Garden (Travel
  2026)`). Two albums with the same name in the same place have nothing to tell them apart by and keep the plain
  name.

### Panel layout messages, face recognition prompts and the second window's title in your language
- The messages shown when a panel layout cannot be restored or a panel move is not applied, the face recognition
  prompts (the banner and the name box's offer, with their buttons), the "Face recognition is on" and "is installed"
  messages, and the title of the second window are now in the interface language in all 17 languages. They stayed in
  English before. So did "The download failed", shown under a denoise or face recognition model's download when the
  download gives no reason.


## 2026-10-22

### The crash log moved to the settings folder
- The desktop app keeps `lightcraft-panics.log` in its settings folder now, next to `logs/`, instead of the system
  temp folder (issue #2572). On Linux and FreeBSD every user shares that folder, so someone else could create the
  file first to read what LightCraft wrote there, or plant a link that made it write into another file. A `--memory`
  session, `LIGHTCRAFT_NO_PREFS` and an empty `LIGHTCRAFT_CONFIG_DIR` keep no crash log; panics still go to standard
  error.
- An empty or relative `HOME`, `APPDATA` or `XDG_CONFIG_HOME` no longer puts the settings folder (and the crash log
  and logs in it) under the folder LightCraft was started from: it is ignored (`XDG_CONFIG_HOME` then gives way to
  `HOME`), and with no usable one there is no settings folder: panics then go to standard error only.

### Exports don't create a photo's sidecar
- Saving an export, a preset or any other file as `IMG_1.xmp` or `IMG_1.jpg.xmp` in the folder of the library photo
  `IMG_1.jpg` is now refused when no sidecar is there yet, as writing over an existing one already was. The library
  would have read the new file back as that photo's edits.

### Dodge and burn with the brush on the photo itself
- With the mask overlay hidden (O, View ▸ Show Mask Overlay or the eye beside Masks, or after a mask slider hid it),
  the brush stroke you are painting is no longer drawn in the overlay colour while you hold the button, so the photo
  stays visible as you dodge and burn (issue #2549). The stroke's effect still appears when you let go. With the
  overlay shown, the stroke is tinted as before; a colour overlay at opacity 0 leaves it untinted too.


### Reliability
- Opening a library no longer writes through a link left at the lock's owner note (`catalog.lock.owner`): the link
  is removed and a new note made in its place, so the file it pointed to is never changed (as for the catalog's
  temporary files, issue #1502).

### Keys reach text fields and the shortcut editor on macOS
- While a text field has focus, the native menu now lets go of the keys the field needs (`G`, the digits `0`–`9`,
  `P`, `U` and the like), and while Keyboard Shortcuts is recording a key it lets go of all of them (⌘, and ⌘Q in
  the LightCraft menu too), except the system's own items (Hide LightCraft ⌘H, Hide Others ⌥⌘H, Close Window ⌘W
  and Minimize ⌘M) and the two keys of the Help menu (⌘/ and F1). Before, the menu item kept its key on macOS, so the
  key could still run the menu command instead of reaching the field or the editor. The keys come back on the menu
  items when the field loses focus or recording ends; the menu's order, checkmarks and enabled state are unchanged.

### Find the grid shortcut in View
- Photo Grid and Square Grid now show the grid-cycle shortcut (G by default) in the View menu. The hints follow
  shortcut changes; clicking a menu row still selects that grid (issue #2500).

### GPX track logs read escaped values correctly
- Coordinates, elevations and times in a GPX track can contain XML character references such as
  `&#53;`. LightCraft now decodes those characters before parsing values, reports malformed or
  undeclared references as an error, and keeps CDATA literal. Auto-Tag places photos at the track
  position represented by their capture time.

## 2026-10-21

### Fujifilm X-T4 film simulation looks
- X-T4 raws can now be shown in each of the camera's nine colour film simulations: open the profile browser and pick one
  from "X-T4 looks, measured", such as "Vivid" (its tooltip names the film simulation it was measured from). Each look
  was measured by having an X-T4 convert colour charts in that film simulation, so it follows the camera's own colour
  and contrast: on 781 photos it lands a median of 0.50 to 0.59 ΔE2000 from the camera's own conversion, depending on
  the look. Exposure, white balance and your other edits apply as usual, Amount blends back towards the starting look,
  and photos shot at DR200 are brightened a stop as the camera brightens them. Looks render on the CPU, so editing with
  one is slower than with other profiles. Measured from the camera; not made or endorsed by Fujifilm.
### Settings window
- Settings is one size on every tab and stays where it is as you go through them; before, each tab made its own
  size and the tabs moved under the pointer. The tabs stay in place while a long page scrolls (in a very short
  LightCraft window, where the page has too little room to scroll by itself, the tabs and the page scroll together), a
  page that goes on below shows a scroll handle without the pointer on it, and each page remembers where it was
  scrolled to, also when Settings is closed and opened again.
- Nothing in Settings runs off the side any more. A row with more choices than fit (the languages on General) wraps
  onto further lines and a long label wraps in its column, where both used to widen the window: in a small
  LightCraft window the labels and the Close button of General ended up off screen.
- The Slideshow tab is one column like the other tabs, with the slide preview first, instead of a column beside the
  preview that made Settings much wider on that tab. The preview stays above the page while it scrolls, so pointing
  at a template further down still shows it there (in a very short window it scrolls with the page instead). Pointing
  at a template no longer pushes its rows out from under the pointer, and the Export buttons wrap.
- A long folder (General ▸ Library ▸ Location, the folder Auto Import watches, the smart previews folder, a monitor
  profile's file) is shortened to its last folders ("…/Pictures/Library") on one line; rest the pointer on it for
  the whole path.
### One star rating control
- The stars in the bottom bar, the Info panel and the filter bar are now one shared control, and the badges on grid
  cells, filmstrip thumbnails and the Compare caption use the same drawing. Hovering a star in the filter bar now
  previews the rating like the others do, and with a star focused (Tab), ← and → lower and raise the rating.
### Progress looks the same everywhere
- Download, scan, denoise and activity progress now use one bar that fills the width it is given, with its text on
  it, and a gentle sweep while the amount of work isn't known yet. Waits that only said "Selecting…", "Waiting to
  start…" or "Installing…" now show a small turning arc beside the text, and a thumbnail still being made shows a
  quiet placeholder that fits the theme in the grid, the filmstrip and Compare. Screen readers hear a progress
  indicator with its percentage.
### Menu names that say what they are
- Switches in the menus are named for what they show, with the check mark saying whether it is on: Filmstrip ✓,
  Focus Point ✓, Clipping ✓, Photo Counts ✓, Mask Overlay ✓ instead of Show Focus Point ✓. No two commands share a
  name any more: View ▸ Detail is now Detail View (the Edit section Detail keeps its name), Window ▸ Edit is Edit
  Panel, and Compare Before and After is Before/After Side by Side, next to Split and Top/Bottom.
- The preview cache command has one name, Discard Preview Cache, in File ▸ Previews and in the toast that confirms
  it. Keyboard shortcuts are unchanged.
### Dropping files shows what will happen
- While files are dragged over the window, it dims and a card says what dropping will do: review the photos and
  folders for import, import the presets, or open the face model. If a dialog is open, the card asks you to close it
  first, and a drop is refused with a message instead of replacing the dialog. The same goes while an import is
  running, and in the web version.
- The import review of a finished scan (a drop, or File ▸ Import) no longer replaces a dialog you opened in the
  meantime; it opens as soon as that dialog is closed.
- Photos and folders dropped on the window now open the same import review as File ▸ Import, so you pick add, copy or
  move, the destination and a preset before anything is imported. Settings ▸ Import ▸ "Import dropped files without
  review" brings back the old behaviour of importing at once.
- In the web version, a dropped file the browser can't read, or that can't be imported, now shows a message instead of
  failing silently.
- For scripts: `ui.dropFiles` hovers files over the window or drops them, as the operating system does.
### Counting many smart albums is faster
- Counting every smart album at once (the numbers in the Albums list, and the `albums.list` command) now works out an
  album that other smart albums test (“album is …”) once for the whole library, instead of again for every album
  that tests it. On a synthetic library of 312,000 photos with 77 smart albums, 51 of them testing one shared album,
  the full count took about 14 s instead of about 23 s on a heavily loaded machine; the rest is the text rules of
  the albums themselves. The counts are the same as before, including for albums that loop through each other.

### Cleaner thumbnails in the grid
- With Settings ▸ Interface ▸ Grid ▸ Ratings & flags set to Stars on hover (the default, which used to read "When rated
  or hovered"), a photo now shows its stars and its edited mark only while the pointer is on it or it is selected.
  Before, every rated photo wore the badge bar, which in a mostly rated library made it look like Always. Pick and
  reject flags and colour labels stay on every thumbnail. Always and Never work as before.

### Searching a big library keeps up with your typing
- Typing in the library search stalls less on a library of hundreds of thousands of photos. The search used to
  lower-case a photo's file name, title, caption, camera, lens, location, format, every keyword and the names of the
  people on its faces again for each photo and each letter you typed. It now keeps that text, makes it the first time
  you search, and keeps it up to date as you edit titles, captions, keywords, people and file names. Smart albums with
  a Text rule keep their own text the same
  way, made the first time such an album is counted or shown. Which photos match is unchanged. On a test library of
  312 000 photos, finding the photos for a word took about 50 ms where it took 120 to 160 ms. The first search makes
  the text, which takes a fraction of a second and about 32 MB of memory at that size; a Text rule's text is another
  33 MB. Searches with `camera:`, `lens:` or `name:` gain less (about 70 ms became about 60 ms).
### Selection rings you can see in the light themes
- The active photo's white outline vanished on Silver and Paper's light grid, and told the active photo from the other
  selected ones by lightness alone. Now the active photo has a heavier ring (3 pt, with a thin line against the photo so
  it also shows on a white one) and the other selected photos a lighter one (1.5 pt), in colours each theme picks to
  stand out from its grid. The filmstrip rings its photos the same way, and so do Compare, Reference and Survey (where
  the ring is the only sign of the active photo) and the People view's chosen person.
### Smart albums open and count faster on large libraries
- A smart album that tests another smart album and also a file path or other text (for example "in Rejects, and the
  path contains …") now checks the quick rules first and the slow ones last, so most photos are ruled out before the
  other album is asked about them. The photos in the album and their order are the same, and the rules still show in
  the order you wrote them. (A library whose smart albums test each other in a circle, which LightCraft doesn't let
  you make, or test each other 32 deep, keeps testing the rules as written.) On a 312,000-photo test library, opening
  51 such albums in turn went from about 19 s to about 5.8 s (about 377 ms to 113 ms each; a busy machine,
  so rough numbers).
### A count never covers a name in the sidebar
- In the left panel, the count of a deeply indented row (a folder, keyword or album) no longer prints over its icon
  and name when the panel is narrow. It follows the name, wholly past the panel's edge, and scrolling sideways
  reaches it; so does the colour dot of a labelled folder. A row with room for its name keeps its count at the edge, as before.

### Dialog buttons say what they do
- The confirm button in dialogs now names its action instead of "OK": Create for a new album, smart album, folder or
  preset, Rename for photos, albums, keywords, people and presets, Create Stacks for Auto-Stack, Change Time for Capture Time,
  Copy and Paste for settings, and Export 12 Photos in the Export dialog. Rename Photos now explains what its Tags
  button lists and what happens on disk, instead of pointing at the button. Contact Sheet, Auto-Stack and
  Slideshow Export no longer say "1 photos" or "1 stacks". The Import review's Move button counts photos that are
  in Recently Deleted apart, since they are restored and their files stay where they are: "Move 2 Photos · Restore 1
  Photo".

### The same marks on every thumbnail
- The filmstrip's thumbnails now carry what the grid's do: a virtual copy has its "Copy N" tag, so a copy and its
  master tell apart; the stack badge can be clicked to expand or collapse the stack, with the same tooltip (now
  translated); the colour label is a dot, and the grid's photo-shaped placeholder stands in until the picture is drawn.
- A thumbnail that can't be drawn shows a warning icon instead of a bare "!". Hover it to read why, and where to go:
  right-click ▸ Locate Missing File… when the original is gone, Reload from Disk otherwise.
- In the Photo Grid a colour label is no longer a tinted band over the bottom of the picture; it is the dot in the
  row of marks, as in the Square Grid and the filmstrip.
- On a narrow thumbnail (a portrait photo at the smallest size) the marks no longer run over the photo's edge: the
  copy tag drops its name, the edited mark goes, five stars become one star and the number, and what still doesn't fit is left out;
  the stack badge sheds its icon and then the "1/" of "1/12". Nothing is painted outside the photo. The Preview pill sits
  above the marks on the filmstrip too, and steps aside for the stack badge. In the Photo Grid, which has no tinted
  surround, the label dot is kept before the stars on a narrow photo and stays when ratings and flags are turned off.
- The filmstrip now dims rejected photos as the grid does, and in the grid the dim sits under the marks, so the red
  reject flag stays clear. Right-clicking the stack badge opens the photo's menu.
- Screen readers say "rating 3 of 5" in every language, instead of building "stars" from an English plural.

### Find photos whose file is in the library twice
- Smart albums and the library filter have a new rule, File ▸ Same Content as Another Photo. It finds the photos
  whose file has the same content as another photo's, under another name or in another folder, such as a copy made
  with Photo ▸ Duplicate. Virtual copies don't count, and neither do photos in Recently Deleted or only browsed in
  Local. An album with the rule keeps its count up to date as copies are deleted, restored or removed.
- The rule needs the library to have recorded each file's content. Photos added by an import have it; photos taken
  over from a Lightroom catalog don't until you run Photo ▸ Reload from Disk on them, so they match nothing until
  then, even when their files are identical.

### Menus that fit the screen
- The View menu is down from 63 rows to 36, so it opens without scrolling on a laptop's menu bar. Its overlays,
  before/after and slideshow items sit in submenus: Loupe Overlay, Before/After, Mask Overlay (every overlay mode and
  colour, with the current one checked), Crop Overlay and Slideshow.
- The panel toggles (My Photos Panel, Right Panel, Sidebar Sections, Photo Counts, Filmstrip, Histogram, Navigator) moved to
  the Window menu. Photo ▸ Metadata gathers the metadata commands, including Metadata Preset, Save Metadata to File
  and Detect Faces.
- File no longer lists Discard Preview Cache twice (it is one command), View no longer lists
  Choose and Layout Image twice, and every command has a fixed place instead of sitting in a pile at the end of
  its menu.
- Keyboard shortcuts are unchanged.
### Sharper resampling in HDR and panorama merges
- Merged photos (HDR and panorama) are resampled with a sharper filter (Lanczos-3 instead of bilinear). Moving a
  photo by half a pixel used to lose a third of its finest detail; now it keeps most of it, without halos around
  hard edges such as clipped highlights.

### Scrolling past editing sliders
- Leaving a selected slider disarms its vertical mouse-wheel adjustment (issue #1355), even when the pointer leaves
  and comes back between two screen updates. Scrolling back over it now scrolls the panel instead of unexpectedly
  changing the photo. Click or drag the slider again to adjust it with the vertical wheel; keyboard arrow
  adjustments and an ongoing drag still work. A slider reached with Tab takes the arrow keys but not the wheel:
  click it to scroll-adjust it. Sideways scrolling still adjusts the slider under the pointer without selecting it
  first.

### A pinch no longer re-renders the photo at every zoom step
- Pinching the loupe now keeps the size the fit view is rendered at until the gesture is quiet, as it already did for
  the render sizes and windows. Before, each frame of a pinch asked for a new full-frame render at a new size.

### Fujifilm lens corrections that match the camera
- X-T4 raws now read the lens's own distortion and vignetting tables the way the camera does. Many photos from zoom
  lenses got no distortion correction at all (more than half of those checked from the XF16-55 and XF70-300), and
  corners came out up to 6.5 % brighter than in the camera's JPEG. The corrected photo now lines up with the camera's
  framing. Other recent Fujifilm bodies whose tables have nine knots are read the same way, but only the X-T4 was
  measured. Thumbnails are redrawn when the library next shows them.

### Reference view reliability
- Escape now leaves Reference for Detail without changing the active photo or its edits; the next
  Escape returns to the grid. A dialog, tool or Lights Out still handles Escape first.
- Opening or creating a different library clears the pinned reference. Photo IDs belong to one
  catalog; a pin no longer silently becomes another library's photo with the same numeric ID.
- Missing or Recently Deleted photos cannot be pinned. Deleting the pinned reference stops drawing
  it; re-entering Reference chooses a live photo, and restoring the deleted photo makes it pinnable again.
  In Recently Deleted, Set as Reference Photo is greyed out, and a refusal says to restore the photo.
- Switching library from Reference view goes to the grid instead of an empty Reference canvas. A refused
  or failed switch keeps both the reference and the Compare pair.
- `photo.setReference` refuses an `id` that is not a photo id (a string, a negative or fractional
  number) instead of pinning the active photo; only an absent or null `id` means the active photo.

### Edit Capture Time leaves a capture time it can't read as it was
- A capture time that is cut short, has seconds that aren't digits or has text after it (a Lightroom catalog's capture
  time is copied as it is) is no longer shifted into a clean-looking wrong time: Edit Capture Time leaves the photo as
  it was and says so, and its preview says the photo's time can't be read instead of previewing a wrong one.
  `photo.setCaptureTime` counts those photos as `unreadable`. Set date & time still repairs such a photo selected on
  its own; with other photos selected it says why it can't move them by the same amount. When the dialog can't make a
  change (a time that isn't a date, a shift past year 9999), it now says why and stays open, instead of closing.

### Month names in folder and file name templates
- Date templates take the month by name: `%B` gives January, `%b` gives Jan. Import ▸ Folders ▸ Custom template…
  `{date:%Y}/{date:%B}` files photos into 2026/January, 2026/February…, the layout many existing libraries already
  use. The names are English in every interface language, so folders don't change when the language does. Rename
  Photos and export file names take them too.

## 2026-10-20

### Windows: photos follow the monitor's colour profile
- On Windows, photos are now shown through the colour profile Windows assigns to the monitor the window is on
  (Settings ▸ System ▸ Display ▸ Color profile, Color Management, or a calibrator's profile), while no monitor profile
  is chosen in Settings ▸ Display. Before, they were shown as sRGB, so a wide-gamut monitor showed them oversaturated
  and a calibration was ignored unless you picked the profile by hand. Moving the window to another monitor, or
  changing the profile in Windows, is followed within about a second.
- While Windows manages colour itself (HDR on, or Auto Color Management on Windows 11), photos stay sRGB: Windows
  converts them for the monitor then. Settings ▸ Display ▸ **Use Screen Profile** goes back to this after choosing a
  profile by hand. See [display profiles](display-profiles.md).

### Smart albums check File Path rules faster
- A smart album rule on File Path (contains, doesn't contain, is, isn't, starts with, ends with, is empty, isn't
  empty) no longer builds new text for every photo. On a synthetic library of 312,000 photos, a File Path "contains"
  or "doesn't contain" rule took about 17 ms per pass instead of about 62 ms, around 3.5 times faster, with the same
  photos matched; about 6 ms of that is only reading the paths. Paths and rule text with letters beyond A–Z are
  compared as before.
## 2026-10-19

### AI Denoise on DirectX 12 with NVIDIA GTX 10-series cards
- AI Denoise on the GPU under DirectX 12 (the Windows default) gives the same result as on the CPU again on an NVIDIA
  GeForce GTX 1070. The driver ran the denoise network's output stores wrong, so every second pixel's colour
  channels came out shifted and the denoised photo was wrong without any error. Vulkan was not affected.

### The Before label stays in view when zoomed in
- Zoomed in, the "Before" label (\ key or the Before view) now sits at the canvas' corner instead of leaving the
  screen with the photo's corner (issue #2267).

### Synchronize Folder on a folder that is up to date
- When the scan finds nothing to import, relink, remove or read, the Synchronize Folder dialog says the library is up
  to date with the folder and has one Close button. It used to show four greyed choices, two of them still ticked,
  and a Synchronize button that started a job with nothing to do. Files it skipped (already in the library elsewhere,
  or unreadable) are still listed.

### Hidden Local locations come back one at a time
- With several locations removed from Local, "Show N hidden locations" now lists them, so each comes back on its own
  (Restore All is there too). The row used to bring every hidden location back at once (issue #2114).

### Rating in a filtered view keeps your place
- When a filter shows only one-star photos and you take the star off a photo, it leaves the view and the photo after
  it is now selected, so you carry on from where you were (issue #2312). The same goes for flags and colour labels,
  in Picks and in smart albums. Before, the photo stayed selected although the grid no longer showed it, and → or
  Auto Advance jumped back to the first photo of the view. With Auto Advance on, or with Shift+0–5, you land on the
  photo after it: no photo is skipped.

## 2026-10-18

### Thumbnails of Lightroom HDR and panorama merges in a second
- Grid and filmstrip thumbnails of DNGs that Lightroom merged (HDR, Panorama, HDR Panorama) now develop from the
  small copies of the raw image Lightroom keeps inside the file (256 to 2048 px), not from the whole merge. A 23836 ×
  7078 drone panorama's 512 px thumbnail took 38 s and now takes about a second, with the same look; your edits still
  apply. Loupe previews larger than the biggest copy, 1:1 views and exports still read the full image.

### Fewer false "not imported" warnings for Lightroom raws
- Importing raws with Lightroom XMP sidecars no longer lists settings Lightroom writes only for itself as adjustments
  that weren't imported: `CompatibleVersion`, the camera and lens profile checksums, the lens profile's name, file and
  setup, the crop's "constrain to image" option, and the lens profile's strength when it is at its default of 100 %.
  A raw sidecar used to name all of them for every photo. Settings LightCraft really doesn't apply, such as `Look`,
  are still reported.

### Fill Location from GPS: no more neighbouring town in City
- The offline place names list towns of 15,000 people or more, so a photo taken in a smaller one got the nearest larger
  town in City, sometimes another municipality (issue #2242). The Fill Location tooltip and the command help now say so,
  and `metadata.reverseGeocode` takes `maxDistance` (metres): past it, City stays empty (State and Country still fill)
  and the reply names the town it found as `nearestCity`.

### A preset that couldn't be saved is no longer lost silently
- When presets.json can't be written (a full disk, or the browser's storage quota), the new or changed preset now
  counts as unsaved, like other changes: the top bar warns, saving is retried, and quitting asks first (issue #2266).
  Before, the failure was only logged, and the preset could be lost without any warning.

### Portrait crop ratios stay portrait
- A crop ratio no longer flips to the photo's orientation (issue #2253): after X turns the crop portrait, picking
  another ratio (4 × 5, 2 × 3…) keeps it portrait, as in Lightroom, and a Custom ratio taller than wide gives a
  portrait crop.

## 2026-10-17

### Short Epson and Mamiya raws are refused
- An Epson ERF or Mamiya MEF whose raw strip runs past the end of the file is now an error on import (issue #2119).
  Before, the header probe trusted the declared strip length and sized its sample buffer from it, so a few KB of file
  could make it allocate gigabytes.

## 2026-10-16

### Nikon D750, D780 and D90 colour profiles from one library
- Raws from the Nikon D750, D780 and D90 now start from a built-in colour profile, made with
  `lightcraft-cli calibrate` from about 300 photos per camera (about 100 for the D90, all shot with the Standard
  Picture Control), with the camera's tone curve. Colours that one photo
  shows only a little of, and shadows you push up, keep the camera's colour instead of whatever that photo's own fit
  learned.

### Dark raws keep their camera's colour and tone
- A raw whose camera JPEG is too dark (or too colourless) to fit a look to no longer drops its camera profile's
  colour for the dull neutral fallback: it keeps the profile's colour, with the JPEG's tone curve when one fits, else
  the default tone curve. Photos of profiled cameras that were underexposed and pushed back up keep their colour: on
  NIKON D780 frames 3.7 EV under with a local profile, from about 40% of the properly exposed frame's colourfulness
  to about 95%.
- `lightcraft-cli calibrate` now also learns the camera's tone curve from all the photos it reads, and a profile
  made with it carries the curve. A photo of that camera follows its own JPEG's curve as far as that JPEG shows it
  and the camera's curve beyond, so an underexposed shot pushed back up matches a properly exposed one in
  brightness instead of coming out 4–7 L* darker. Profiles made before keep working; refit them to get the curve.

### Synchronize Folder shows that it is listing the folder
- A folder with tens of thousands of photos, above all on a network share, can take minutes to list before
  Synchronize Folder checks a single photo. Its row in the activity stack used to sit at "0 of 64085" with an empty
  bar all that time, as if it had stopped. It now says how many folders and files it has listed so far, with a bar
  that moves on its own, and then counts the photos it checks. The dialog says the same.
- ✕ on the row stops the listing too, not only the checks after it.

### The photo grid keeps up with imports into a large library
- While photos are imported into a large library, the grid takes in each batch as it arrives instead of reading
  every photo of the view again: at about 180,000 photos a batch cost the window a tenth of a second, over and over
  for as long as the import ran. Changing one photo's capture time or crop is quicker too.

### Menu paths without boxes
- Messages that name a menu path, such as "View → Clear Filters to see all" or the External Editing help in
  Settings, showed a box between the menu names: the interface font has no glyph for the small triangle used
  there (issue #1950). They use → now, as the translations already did, and so do these notes. The remove
  mark of each filter under "+N more" was a box too; it is an × now.

## 2026-10-15

### Photo Merge takes each photo once
- A merge that names the same photo more than once (through `ids` on the control channel, MCP or the CLI) now merges
  it once (issue #1947). Naming one photo three times no longer "merges" it with itself, and a long repeated list no
  longer decodes the photo again for every entry.

### Constrain Crop tightens the crop you see
- Geometry ▸ Constrain Crop now changes the crop itself, as in Lightroom (issue #1927). Ticking it, or moving a
  Geometry slider, Upright or a lens correction while it is ticked, shrinks the crop about its centre until the blank
  corners left by the correction are gone, and the Crop tool shows the tighter crop. Before, it only applied when the
  photo was shown outside the Crop tool, so in the Crop panel, where the checkbox is, nothing seemed to change. A crop
  you draw by hand is kept as drawn, and unticking keeps the tighter crop.

### Web: no backup that misses unsaved changes
- In the browser version, File ▸ Back Up Library… no longer reports success while a save is failing (storage full or
  cleared): the backup copies the stored library, so it left out the changes that couldn't be saved (issue #1508). It
  now refuses to start and says how many changes are unsaved and why. LightCraft retries the save with every change;
  back up once nothing is left unsaved.

### Web: an unreadable library is not opened
- In the browser version, a library file that exists but can't be read at start-up is no longer taken for a missing
  one (issue #1507). LightCraft used to open the library without it, showing an incomplete catalog that the next save
  would write over the stored copy. It now leaves the library unopened, saves nothing and says which file couldn't be
  read; reload the page to try again.
## 2026-10-14

### Model downloads time out on a name that doesn't resolve
- Model downloads (AI denoise, faces, SAM) give up on a server name that doesn't resolve within the connect timeout,
  and Cancel stops a download that is still looking the name up (issue #1532). The lookup used to block with no time
  limit, and each of a server's addresses then got the whole connect timeout of its own.

### Sony A7CR distortion correction

- Full-frame 3:2 Bayer A7CR raws with distortion Auto or forced Auto now use their embedded distortion table. The corrected render is closer to the camera JPEG geometry. Off files keep their original geometry. APS-C, aspect crops and lossless M/S remain excluded.
- The warp also supplies the geometry needed by the lens-aligned camera-look fit in PR #1586. The pairing code is a separate change. Details and numeric validation are in `docs/sony-lens-corrections.md`.

### Lightroom radial masks on the right side
- Radial masks brought over from Lightroom Classic (catalog import, XMP sidecars, edits inside DNGs and presets) now
  apply their effect inside the circle, as Lightroom does, instead of outside it (issue #1815). A mask inverted in
  Lightroom stays inverted, and older Radial Filters keep their Effect Outside / Invert Mask setting. Photos imported
  before this keep the masks they got: Photo ▸ Read Metadata from File reads a sidecar's again.

### Delete in an album removes from the album only
- In an album, the Delete key now takes the selected photos out of the album, as in Lightroom. It used to move them
  to Recently Deleted, so they also left their folder's view (issue #1805). They stay in the library and in their
  folder; Edit ▸ Undo puts them back in the album. Photo ▸ Remove from Album does the same and now shows the key.
  To delete photos from the library from an album, use Photo ▸ Delete Photo or right-click ▸ Delete Photo. In a smart
  album, Delete changes nothing: its rules decide what it shows.

### Local folders select a photo
- Showing a Local folder now makes its first photo the active one, as albums and the other sources do (issue
  #1447), or keeps the photo you had when the folder holds it. Before, the photo from the previous view stayed active:
  Photo Grid marked nothing, and Detail, the histogram and the photo info showed a photo that isn't in the folder.

### Nikon Z 6II, Z 8 and D5300 colour profiles
- Raws from the Nikon Z 6II, Z 8 and D5300 now start from a colour profile built from a few hundred photos from each camera, the same way the
  Sony and Fujifilm profiles were made, instead of fitting each photo's colour on its own. Colours that one photo
  shows only a little of come out closer to the camera's JPEG.

### Closer camera colour for lens-corrected raws
- Raws from cameras that correct their own JPEG for lens distortion (Panasonic and Fujifilm with that setting on, the
  Sony A7R IVA) now start from colours closer to the camera's. The starting look was being fitted against a JPEG that
  didn't line up with the raw near the edges. Photos you already imported pick this up when their previews are rebuilt.

### HDR merges of moving lights, and many brackets at once
- A star, the moon or a light that moves between the photos of a bracket (a night bracket on a tripod) no longer
  leaves a black hole where the middle photo had it clipped. With Deghost, the brightest photo's copy of it in a
  dark sky is now removed too.
- Photo ▸ Photo Merge ▸ HDR for Each Bracket Set merges every bracket among the selected photos with the last HDR
  settings, one after the other: each stack, and photos taken less than a second apart at different exposures.
  From the command line: `lightcraft-cli merge hdr-batch FOLDER`.
- Merging uses about a quarter less memory: three 67 MP raws need 3.8 GB instead of 4.8 GB.

### XMP sidecars catch up after a network share comes back
- With automatic XMP writing on, an edit to a photo whose folder can't be written (a network share that dropped
  out, a folder that went read-only) used to be written only to the library, with a line in the log, so the sidecar
  stayed behind the edit. LightCraft now says once that the sidecars are waiting, tries again every few seconds once
  the files are reachable, and says when they're written. `library.retrySidecars` does it on request.

### Reliability
- A damaged or crafted raw can no longer make LightCraft set aside gigabytes of memory before finding out the file is
  bad (issue #1512): a compressed PEF whose data is too short for the size it declares, an uncompressed TIFF-based
  raw whose tile claims far more samples than it holds, and an ARW6 with a broken tile are refused first. All 74
  files in the test corpus still decode.

### Reliability
- Thumbnails and previews are written to the cache on disk by one background writer instead of a new thread for
  each image (issue #1522). When renders come in faster than the disk takes them, at most 128 MB of images wait;
  past that a write is skipped (the image stays in memory and is written by a later render), so a slow disk can't
  pile up threads and memory.

### Reliability
- Saving the catalog and resuming a model download no longer write through a link left at the temporary file's
  name (`catalog.snap.tmp`, `model.onnx.part`): the link is removed and a new file made in its place, so the file it
  pointed to is never changed (issue #1502).

### Reliability
- A photo whose file was replaced (Reload Changed Files after an outside edit) no longer keeps the faces recognition
  made from the old pixels: they are made again from the new file, and a scan still busy with the old file when it
  changed doesn't put its faces on the new one (issue #1524).

### Settings stays put when you change tabs
- The Settings window keeps its top edge and width when you switch tabs, so the tab row no longer jumps around
  under the pointer. It used to be centred, so every tab of a different height moved it.

### Layout image over the loupe
- View ▸ Loupe Overlay ▸ Choose Layout Image… draws a PNG with transparency over the photo in the loupe, such as
  a magazine cover's masthead and cover lines, so you can frame a shot for the page it is made for. It fits inside
  the photo, follows zoom and pan, and ⌥⌘O shows or hides it. The same menu sets its opacity and a matte that
  darkens the photo outside it. The layout stays chosen across launches.

### Smaller JPEG exports
- JPEG exports are 12–14 % smaller at the same quality, with exactly the same pixels (issue #1373): each file now
  carries Huffman tables made for its own picture instead of the standard example tables. Every viewer opens them
  as before.

### Reliability
- A photo whose Defringe amount was stored far past the sliders' 20 (in a damaged catalog or sidecar) no longer
  crashes LightCraft each time it renders: the amount acts as 20.

### Lens names for Nikon DSLR raws
- Photos from Nikon DSLRs like the D700, D750, D80 or D5300 now show which lens they were taken with, for example
  "24.0-70.0 mm f/2.8". Those cameras don't write a lens name, so the lens field was empty and you couldn't filter or
  search by lens. LightCraft now reads the lens range Nikon keeps in its own maker note, the way Lightroom shows a
  lens it doesn't have a name for. Newly imported photos show it.

### Import when a card is connected
- Settings → Import → Cameras and Cards has an option to open the import review as soon as a camera or memory card
  is connected, the same review File → Import from Device opens. It's off by default. A card that's already in when
  LightCraft starts doesn't ask, and if a dialog is open or an import is running it waits until that's done.

### Local folders
- Photos deleted (or moved) by another app no longer stay in a Local folder, failing to load and logging an error
  each time you look (issue #1392): the next time you browse the folder, in a later session, they're left out. A photo you had rated, flagged or
  edited stays, marked missing, so its changes aren't lost; photos in My Photos are unchanged.

### Full-resolution panoramas
- Panorama and HDR Panorama merges keep the resolution of their photos instead of stopping at 40 megapixels
  (issue #1455), up to 512 MP and 65,000 pixels on the long edge, as in Lightroom. When the full size needs more
  memory than the computer has, the panorama is made as large as fits (five 51 MP photos: up to 166 MP with
  16 GB, 355 MP with 32 GB) and the message says so. The merge also frees each photo's pixels once they are
  projected, so it needs less memory than before at any size (an 81 MP stitch: 4.4 GB instead of 6.2 GB).

### Nikon D600, D610 and D5000
- Raws from the Nikon D600, D610 and D5000 no longer show a bright line down the right edge (issue #1627). Their
  sensor data runs a few columns of filler past the picture, which stayed in the image; these bodies now develop
  at the camera JPEG's size (6016 × 4016 for the D600 and D610, 4288 × 2848 for the D5000, as the D90 already
  did). On the D600 and D610 the white level is also measured inside the picture, so the filler can't pass for
  clipped highlights.

### More Canon EOS R6 Mark II C-RAW files decode
- Some EOS R6 Mark II C-RAW files (about 1 in 50 in one photographer's library) opened as their preview with
  "Canon CRX adaptive QP value 172" or "175". They now decode from the sensor data. Photos imported before this
  switch over with Photo ▸ Reload from Disk.

### Nikon raws without coloured edge bars
- Raws from older Nikon bodies no longer show a thin coloured or dark bar along one edge (the right edge, or the top
  of a portrait photo): masked sensor columns were being developed as part of the picture (issues #976, #914,
  #1236). The D7000, D5100, D800, D800E, Df, D4, D3, D3S, D700, D300, D300S, D600, D610, D810, D4S, D5600,
  Coolpix A, D3000, D40X, D60, D80, D2Xs, D200, D3200, D3100, D5000, D40, D50, D70, D70s and Nikon 1 V1 now show
  the area the camera itself frames, a few pixels smaller than before.
### An empty library leads to Import
- A library with no photos now opens on the Photo Grid with the sidebar (Square Grid stays as it is), instead of a
  Detail view that pointed at an empty grid. The grid and Detail view offer Import Photos… and, in the desktop app,
  Import Lightroom Catalog… as buttons, and say that photos (and, in the desktop app, folders) can be dropped into
  the window. The shortcut they show is the one Import Photos… has now.
- The top bar has an Import button, beside Export, in every library.

### Reliability

### One kind of button
- Dialogs' buttons and About's Discord link are drawn by one button component: primary (filled with the accent),
  secondary, danger (filled red) and ghost, in three sizes, with an icon or without, and an icon alone (named for
  screen readers). Each darkens a little when hovered and more when pressed, shows a ring where the keyboard is, and
  its text reads at 4.5:1 or more on its fill in every theme. Dialog buttons are 30 points tall, like the welcome's.

### A dialog's confirm button says it's the next step
- In dialogs, the confirm button is on the right with Cancel to its left, and filled with the accent when it makes or
  brings in something (Import N Photos, Merge, Save, Create, Download…). Delete and Remove stay plain, so a destructive
  choice is never the eye-catching default.
### Straight brush strokes with ⇧-click
- With the brush, click once, then ⇧-click somewhere else: the brush paints a straight line between the two, and
  further ⇧-clicks carry on from the last point, as in Lightroom. Change the brush size, feather or flow before the
  ⇧-click and the line tapers from the old values to the new ones. The whole line is one undo step.
  `mask.brushStroke {connect: true}` does the same for agents.

### Local folders you browse are kept
- Browsing a folder under Local now records it as browsed, so the photos in folders you use aren't forgotten after
  the number of days set in Settings → Performance. Only the `library.browse` command recorded it before, so a
  folder browsed every day from the sidebar was forgotten anyway and read again from scratch on the next visit,
  which is slow on a network share.

### Hard-edged Heal and Clone spots
- A spot with Feather at 0 no longer draws black pixels exactly on its radius. This also fixes spots at 0% Opacity
  changing pixels along their edge. The hard edge now leaves pixels on the radius unchanged.

### Search finds people
- Typing a person's name in Search Photos finds the photos with that named face (issue #1449).
- Quotes keep several words together: `person:"Jane Doe"` finds exactly that person, `"jane doe"` those words side
  by side, and `keyword:"new york"` a keyword of two words.

### Where the camera focused
- **View ▸ Show Focus Point** (⌥F) draws the autofocus frame the camera recorded over the photo, in Detail, Compare
  and Survey, following rotation and crops; the Info panel says how it focused (`AF-C · Wide · Animal Eye Tracking`).
  Lightroom has no such view.
- **Z zooms to it**: Toggle Zoom centres on the focus point, so checking that the subject is sharp is one key
  (View ▸ Zoom to Focus Point turns this off). Photos without a point zoom as before.
- Sony α1 (ILCE-1) and A7S III (ILCE-7SM3) raws for now; manual-focus shots and Wide shots that only report the frame
  centre show nothing. More cameras will follow. Details: [focus-points.md](focus-points.md).
- **Photos already in your library get theirs in the background**: LightCraft reads just the few kilobytes of each
  file that hold the focus point (about 100 photos a second from a spinning disk), with a *Reading focus points* row
  in the activity stack you can stop. Photo ▸ Read Focus Points runs it by hand.

### Cleaner HDR merges
- Bright windows in an HDR made with Photo ▸ Photo Merge ▸ HDR no longer take a magenta tinge from the brighter
  photos along the areas they clipped: right next to a clipped area, a photo's colour isn't used. It showed most when
  the highlights were darkened or saturated.
- The same photos give the same HDR whatever order they are selected in; before, a different order could change a
  few pixels.

### HDR merges keep the white balance
- An HDR merged from raws that LightCraft colours from the camera's JPEG (CR2, NEF, ARW…) now opens at the same
  As Shot temperature and tint as its photos, and changing the white balance no longer turns it green. Sony ARW
  merges used to open at about 7000 K / +115 where the photos show 4000–5300 K / +8. HDRs merged before this keep
  their old white balance; merge them again.

## 2026-10-13

### Edits keep up in a large library
- A small edit (a keyword, a rating, a flag, a slider) no longer has the grid's list worked out again from every
  photo: only the photos the edit touched are asked about again and put at their place in the order. In a library of
  67,000 photos that step went from 37 ms to under 1 ms. Still worked out whole: an edit to more than 256 photos, a
  change to an album, a stack or the keyword list, an album shown in its own order, Recently Added, Missing Photos,
  and a view that asks about "the last N days".
- With no filter set, the count of the source is taken from the list instead of from a second pass over the library.
- The side panels keep a tally an edit cannot have changed: a rating or a slider changes none of the folders,
  keywords, dates, people and counts; a keyword leaves the folders, the dates and the counts as they are. With both
  side panels open, the frame after a keyword went from about 156 ms to about 54 ms in that library (2 ms with the
  panels closed, from 71 ms).
- The count beside each smart album in the left panel follows an edit the same way: the album asks only the photos
  the edit touched, where it asked every photo of the library after each edit (about 25 ms an album in that library).
  With that, the frame after a keyword is at about 29 ms there. New rules, a change to an album or the keyword list,
  an edit to more than 256 photos, and each new minute for an album that asks about "the last N days" are still
  counted from every photo.
- Still tallied from every photo on each edit: the filter bar's lists of cameras, lenses and keywords.

### A view can hold its photos until you refresh it
- View ▸ Hold View Until Refreshed (off unless you turn it on; kept with the library). With it on, an edit that makes
  a photo stop matching the view keeps it in the view: a keyword given in a smart album of photos without keywords,
  a flag taken off in Picks, a rating that falls under the filter bar's. With it off, as before, the photo leaves the
  grid at once and every photo after it moves up. View ▸ Refresh View (also in the sort menu while the hold is on),
  Reshuffle, another source, filter or sort, or new rules for the smart album shows what matches now.
- Photos that start matching still appear at once, and deleting a photo or taking it out of the album or folder
  shown still takes it out of the view.

### The window opens at the size you left it
- LightCraft's window opens at the size it had when you last used it, and zoomed (macOS) / maximized if it was: it
  used to open at 1600 × 1000 every time. Double-click the top bar to zoom the window, quit, and it is zoomed when
  you come back; un-zoom it and it goes back to the size it had before.
- Full screen is not remembered (the app opens as a window), and neither is where on the desktop the window was:
  the system places it.
- On macOS the system does not tell LightCraft when a window is zoomed from the Window menu or resized after a
  zoom, so it goes by the window's size, and when in doubt takes the window for a window of the size it has: it
  comes back as large as you left it, but not as a zoomed window. That is so after a zoom from the Window menu
  with the Dock at a side of the screen, or of a window already as wide as the screen. Zoomed by a double-click
  on the top bar it comes back zoomed. The other way round, a window you drag out until it is as wide as the
  screen and nearly as tall counts as zoomed.
- For scripts: a size set with `ui.resize` is remembered like any other, so a script that needs a size sets it.

### Keyword List: a keyword shows that one inside it is applied
- In the Keyword List (right panel ▸ Keywords), a keyword whose box is empty now carries a dot in it when the
  selected photos have a keyword inside it, at any depth: with `Places › Italy › Rome` on a photo, `Places` and
  `Italy` show the dot and `Rome` the tick. A folded keyword no longer hides that something in it is applied.
  Resting on the box names what is inside.
- The tick and the dash are as they were, and are about the keyword itself: all of the selected photos have it, or
  some do. A keyword the photos have themselves shows that, not the dot. A click on the box still gives the
  keyword itself to the selected photos.

### HDR merges keep the lens correction
- An HDR made with Photo ▸ Photo Merge ▸ HDR now keeps the lens correction the photos carry (Sony's, Panasonic's
  and Leica's, and the one some DNGs carry, e.g. from drones): Optics ▸ Enable Lens Corrections straightens it as it
  does the photos it was made from. HDRs merged before this don't have it; merge them again.

### Portable mode
- A file named `portable.txt` next to the LightCraft program makes it keep its settings, logs and downloaded
  models in a `LightCraftData` folder beside it instead of the per-user settings folder (issue #1200), as
  PhotoCraft does. If that folder can't be written, the usual folder is used and the log says why.

### Reliability
- Importing a preset zip that unpacks to far more than any preset (a "zip bomb") is refused with a message naming
  the file, instead of asking for gigabytes of memory, which could end LightCraft.

### Reliability
- A crop of no size (from an agent or a sidecar) no longer gives the Detail view a photo of no size to lay out
  (its width over its height was 0 / 0, which stopped debug builds); it shows as a single pixel's colour.

### Reliability
- A crop a hair wide (or of no size), set by an agent or read from a sidecar, no longer crashes or hangs the
  render with Clarity, Dehaze, Texture or Highlights / Shadows on: their blurs are held to the picture's size.
- A crop of no size with healing spots or masks no longer crashes the render: samples outside the picture read its
  edge.

### Reliability
- A library whose catalog file was damaged (or edited by hand) in a way that still reads no longer crashes
  LightCraft when it shows a stack, or hangs it when a folder is moved: on opening, records are put back under
  their own ids, stacks keep only photos that exist (at least two), folders inside themselves move to the top,
  and new photos never reuse an id in use. What was repaired is written to the log.

### Nikon lens corrections
- Raws from the Nikon Z 6II, Z 8 and Z f now open with the camera's own distortion correction, as Lightroom applies a
  built-in profile: straight lines near the edges stay straight and the framing matches the camera's JPEG. It works
  with Z lenses and with F-mount lenses on the FTZ adapter, follows the in-body stabilisation's shift of the optical
  centre, and can be turned off under Lens Corrections. Vignetting correction from the file comes later.

### Thumbnail cache stays in its folder
- The thumbnail cache no longer follows a shard folder (`thumbs/ab/`) that is a symlink or junction to somewhere
  else (issue #1504): trimming or clearing the cache can't delete files outside it, and thumbnails are never read
  from or written through such a link.

### Synchronize Folder asks a network share less
- A Synchronize Folder scan no longer asks the disk about every photo of the library in the folder (is its file
  there, has it a sidecar): it has just listed the folder, and reads the answers off the listing. On a network share
  each of those questions is a round trip. Measured on a hard disk over SMB, for folders of 1,600 to 2,400 photos
  that had not changed: 4.6 to 7.1 s of questions after the listing (about 3 ms a photo), now under 0.05 s. The
  listing itself took 4 to 5 s and is as it was.
- The disk is still asked wherever a listing can't be sure what a file system would say: about a name that is
  there in another case, a link, a name Windows reads another way (`aux.jpg`, a `~`, a `:`, a dot or a space at the
  end), a folder the scan did not walk to its end, and, in a folder that holds any name with a character outside
  ASCII (an umlaut, a curly apostrophe, a dash), about every name the folder does not list. Names it does list are
  answered there too. In such a folder the scan saves less, and its checks now start after the listing where they
  ran beside it.
- A photo the folder lists is there for the scan, also where its file could not be opened by its path (a folder
  that may be listed but not searched, a path longer than the system takes): such photos used to be listed as
  missing. And a share that drops after the scan has listed a folder no longer turns that folder's photos into
  missing ones.

### Large libraries: Synchronize Folder, import and sidecars start sooner
- Opening Synchronize Folder, an import review or an import no longer makes a table of every photo in the library
  before it looks at the first file. In a library of 3.5 million photos that held the window for about 6 s before
  a Synchronize scan began (now under 1 s), 2.6 s before an import review (now 0.05 s) and 1.7 s before an import
  (now 0.05 s). The scan looks up only the files it finds and the contents it reads, on its own thread.
- Writing one photo's XMP sidecar (Save Metadata to File, or automatically after an edit) no longer works out who
  owns every shared sidecar name in the library: 2.4 s a write in that library, now under 1 s.
- Nothing else changes: the same files are found new, already there, moved or missing, and sidecars get the same
  names.

### Faces load faster in the People view
- Faces on unedited raws are cut from the camera's preview inside the file instead of developing the raw (issue
  #1440): a Sony α1 face reads 8 MB instead of 70 MB, an A7S III face about 1 MB instead of 24 MB, several times
  faster on an external hard disk. A face whose preview is too small, and any edited photo, is still developed from
  the raw, so it keeps its look.
- Raws whose preview is in Adobe RGB (Sony α1 among others) no longer read the whole file for their grid thumbnail:
  only the header and the preview are read, as for other raws.
- Faces are kept in the thumbnail cache at a few fixed sizes, so moving the thumbnail slider no longer renders them
  all again.

### Reliability
- A raw file whose black level is stored as "not a number" (or infinity), or a floating-point DNG with such
  samples, no longer crashes LightCraft at 1:1 or on export: the bad values read as black.

### Reliability
- Exporting a photo more than 65,535 times as long as it is wide (a one-pixel strip), or opening the Export dialog's
  watermark preview for it, no longer crashes LightCraft; the export is capped at the encoders' 65,535 pixels.

### Reliability
- Dragging a Tone Curve point that sits very close to its neighbours (two clicks side by side, or a curve from a
  sidecar, a preset or an agent) no longer crashes LightCraft; the point stays between them. Curve points sent to
  `develop.curve` are kept in order, and a sidecar curve with a "NaN" or "inf" point is ignored.

### Reliability
- A demo photo whose stored size was damaged (a width of 4294967295) is rendered at its own size instead of
  one that overflows.

### DNG camera identity
- DNG export and Convert to DNG no longer duplicate the camera make when the model already
  contains it: `Canon EOS R6` stays `Canon EOS R6`, rather than `Canon Canon EOS R6` (the camera
  identity subissue in #840). The separate Make and Model tags keep their original values.
  This does not change colour matrices, camera calibration or RAW noise rendering.
### Building from source
- The English and Simplified Chinese build guides now describe command-local job and release
  profile overrides for memory-constrained builders (issue #1196), including why packaging
  recipes can override inherited settings. Default release profiles and application behavior
  are unchanged; the guidance does not guarantee a build will fit every 16 GB machine.
### Lightroom catalog import
- A Lightroom Classic catalog whose changes are all still in its `.lrcat-wal` file (a new catalog Lightroom has
  open and hasn't written back yet) imports instead of failing with "unsupported SQLite schema format".

### Reliability
- An export enlarged far past the photo's size (20000 typed for 2000 with Don't Enlarge off) no longer ends
  LightCraft: an enlargement stops at 512 megapixels, as in Lightroom, and one that needs more memory than the
  computer has is refused with the size it would take, before it starts.
### Confirm matching faces together
- On a person's page, the ↑ control on a suggested face confirms it and all shown suggestions with equal or higher
  similarity as one undo step. Hover or focus that face and press A for the same action; hidden suggestions stay hidden.

### Noise reduction looks the same at every size
- Luminance and colour noise reduction no longer look much stronger in grid thumbnails and the filmstrip than in
  the loupe (issue #960). Their radii are now set in the original photo's pixels, so a thumbnail, the fitted loupe
  and a smaller export look like the full-size result scaled down; 1:1 views and full-size exports are unchanged.
  Like in Lightroom, judge noise reduction at 1:1: at small sizes the noise it removes is mostly averaged away.
  Cached thumbnails are redrawn.
- When the graphics driver resets the GPU while LightCraft is exporting or rendering (issue #1337, seen on Windows
  with NVIDIA), LightCraft still stops, because its window can't keep drawing on the lost device, but it now says
  "LightCraft stopped unexpectedly" and why, instead of "could not open its window", and the next start renders
  on the CPU and explains how to turn the GPU back on.

### Resetting a slider
- Resting the pointer on a slider's name or its thumb now says that a double-click resets it ("Exposure — double-click
  to reset it"), in every language (issue #1436).
- A double-click on the thumb is a single step in History and Undo. Its first click no longer nudges the value to
  where the pointer landed, and a single click on the thumb leaves the value alone.

### Slider drags on large raws
- Dragging a slider no longer re-renders the edited photo's filmstrip thumbnail on every frame; it follows once you
  let go. On a 64 MP raw the first of those renders decoded the whole file again, which held up the loupe's
  previews for up to a second.
- A thumbnail of the photo open in Detail is made from its already decoded preview instead of decoding the file
  again.
### Dehaze while zoomed in
- With Dehaze on, panning a photo zoomed to 1:1 or moving a slider while zoomed no longer samples the whole
  original again to find the haze colour. On a 64 MP raw (Sony A7R VI) that took ~0.2 s of CPU per pan and per
  slider step; a slider step now takes ~5 ms on the GPU.
### Thumbnails of raw files appear sooner
- Grid thumbnails and the first picture in the loupe of an unedited raw now come from the smallest JPEG the camera
  stored that is big enough, not always from the largest one. On a Sony A7R VI file a 512 px thumbnail decodes
  0.3 MB of JPEG instead of 5.6 MB and is ready several times sooner; Nikon and Panasonic raws with a mid-sized
  JPEG get faster too.
## 2026-10-12

### Canon CR2 highlights
- Blown highlights in CR2 files from the Canon EOS 50D, 60D, 450D (Rebel XSi), 500D (Rebel T1i), 550D (Rebel T2i),
  1200D (Rebel T5) and 100D (Rebel SL1) now count as clipped (issue #1272). They used to stop at 81–98% of white, so
  highlight recovery missed them and, darkened, they took a colour cast instead of going neutral grey.
## 2026-10-12

### Pentax raws without black borders
- Raws from the Pentax KP, KF, K-3 Mark III (and Monochrome), K-70, K-1, K-1 Mark II, K-S1, K-S2 and 645Z no longer
  show a black (or, on the 645Z, white) band along one or more edges (issue #1271). The sensor's masked border is
  left out, so these photos come out a little smaller, closer to the camera's own JPEG. Crops and masks on photos
  edited earlier may shift by a few pixels.
## 2026-10-12

### Camera-look deep shadows

- The starting look fitted from a raw's camera JPEG now uses its darkest tones too (issue #1307).
  Photos with deep shadows no longer have to extend the first measured tone in a straight line to black.
  Existing smart previews are refreshed when their originals are online, and cached renders are redrawn.
### Slider drags follow the pointer more closely
- With a GPU, a slider drag's preview is drawn in the same frame as the slider moves instead of one frame later,
  when the preview renders in a few milliseconds (it waits at most 40 % of a frame for it; slower renders, such as
  on the CPU, are not waited for).
## 2026-10-12

### Kelvin white balance for more Sony cameras
- Sony ILCA-99M2, ILCA-77M2, SLT-A33, DSC-RX10, ILCE-3500 and ILCE-7S raws now show white balance in Kelvin too,
  read from the white-balance presets the camera stores in every ARW: a photo shot at 3400 K on the camera reads
  3396 K, one on the Shade preset 7493 K. As for #730, only the numbers change: edits made on the old relative
  scale keep their look, and As Shot shows the real temperature once the file is opened.
## 2026-10-12

### Bold text in other scripts
- Arabic names and other Arabic text in headings, chosen tabs and other bold places are now drawn bold, as Latin text
  beside them is; they used to stay at regular weight.
## 2026-10-12

### Older raw cameras
- Canon PowerShot G9 raws open with the camera's white balance (White Balance ▸ As Shot); it used to start from a
  neutral default.
## 2026-10-12

### Older raw cameras
- Olympus E-10 raws open with the camera's white balance (White Balance ▸ As Shot) and without the grey haze in
  the shadows: the black level recorded in the file is now subtracted.
### Told when there is no GPU
- When GPU rendering is on but no graphics processor can be found, LightCraft now says so once at start-up instead
  of quietly rendering everything on the CPU, much more slowly. Help ▸ System Info says why. On NixOS this happens
  when a `cargo` build runs outside `nix develop` (no Vulkan loader); start it from there.
## 2026-10-12

### Leaf and Hasselblad raws
- The Hasselblad Lunar's raws (a Sony NEX-7 inside) now develop from their sensor data with every editing tool,
  instead of opening as their embedded preview. Photos imported earlier switch over with Photo ▸ Reload from Disk.
- An uncompressed Leaf Aptus 22 MOS no longer opens as a dark, colourless picture of its sensor mosaic: it imports
  as a raw and shows its embedded preview (preview only, with the reason), as the compressed MOS files do.
## 2026-10-12

### Zoomed 64 MP raws stay decoded
- Panning a photo zoomed to 1:1, or moving a slider while zoomed, no longer decodes the whole raw again each time on
  high-resolution cameras such as the Sony A7R VI (64 MP). Their decoded original (~800 MB) is bigger than the
  default cache share (768 MB), so it was evicted as soon as it was stored. The original of the photo shown in Detail
  now stays, like its preview, until another photo or view is shown.
- Zooming in with Before/After side by side decodes the original once: the Before side used to decode its own copy
  beside the After's, and a window asked for again while the first was still decoding (a pan, the layout settling)
  started yet another decode.
- A zoomed view keeps the GPU copy of the original while it is on screen: pausing for a few seconds between pans no
  longer frees it, which cost a re-upload of about a second on the next pan (800 MB for a 64 MP raw). It is freed
  once you zoom out or move on.
- The kept original no longer pushes everything else out of the cache: on a 64 MP raw it filled the cache share
  alone, so the photo's preview and thumbnail sources and its neighbours' were decoded from the raw again on every
  edit at 1:1, every zoom out and every step to the next photo.

## 2026-10-11

### Keywords panel
- The titles **Keywords** and **Keyword List** in the Keywords panel fold their sections shut and open again, so
  the list of every keyword is one click away however many keywords the selected photos have. What is folded is
  remembered.
- Settings ▸ Interface ▸ Keywords of the selection ▸ **Grouped by parent** lays the selected photos' keywords out by
  the keyword they are inside: "Places › Italy" once, on a line of its own, with Rome, Venice and the others side by
  side under it. A long list stops after eight lines with "+N more", and the suggestions say only the keyword's own
  name. Whole names, one chip per keyword, stays the default.
- A selection without keywords now says "No keywords yet" where its chips would be.
- Typing in **Add keyword** offers the library's matching keywords right under the box. ↓ and Return (or a click)
  give the offered keyword and keep the cursor in the box for the next one; Return alone still adds what you typed.
  A name the library doesn't have is marked as a new keyword before you press Return, so a misspelling no longer
  becomes a keyword unnoticed. The suggestions further down stay put while you type.
- With several photos selected, the Keywords panel says how many photos its keywords belong to. The × on a keyword
  is a larger target that lights up on its own, and taking a keyword off several photos at once now says which
  keyword left how many photos, and that Edit ▸ Undo puts it back.

### HDR and panorama merges of CR2 keep their colour
- Photo Merge of Canon CR2 (and other raws whose colour LightCraft fits from the camera's own JPEG, such as NEF and
  ARW) gives the merged DNG the colour each photo has when opened alone (issue #965). An HDR merge of CR2s used to come
  out green and dark.
### "Rendering…" on the photo
- The loupe says "Rendering…" at the bottom of the photo when what it shows isn't the finished photo yet: the
  camera's embedded JPEG while a raw decodes, the previous render while an edit renders, or the magnified frame
  while the 1:1 detail is on its way. It appears once that has lasted half a second, so quick renders never show it.
- If LightCraft can't open a photo (its original is on a drive that isn't connected, or the file is damaged) but has
  its embedded JPEG or a thumbnail to show, the loupe now says so at the bottom of the photo ("Original offline · no
  smart preview" or "This photo can't be opened", the reason on hover) instead of showing that preview as if it were
  the photo.
### `--import <folder>` takes HEIC
- `lightcraft-cli run --import <folder>` (and the MCP tools that take folders) now picks up HEIC, HEIF and Nikon NRW
  files, the same files as `library.import` (issue #1080). They used to be skipped without a word.
- Compare and Reference View panes say "Rendering…" (or that the photo can't be opened) the same way, so a
  magnified preview isn't taken for the photo when checking focus at 1:1.

### Lens corrections
- Sony A7R VI (ILCE-7RM6) raws are corrected for lens distortion from the table the camera records in each file,
  under Optics ▸ Enable Lens Corrections, on by default for newly imported photos. On 33 photos shot with the camera's
  correction on (24–70 mm, 100 mm macro, 200–600 mm) the render lines up with the camera's JPEG within 0.68 px at
  1440 px at the corners, where it was up to 17 px off before. The camera's lateral chromatic aberration table is read
  too, but not applied by default: our demosaic already hides most of that colour fringing, and the table on top made
  it slightly worse. The vignetting table is read but not applied: the camera's own JPEGs don't apply it either. This
  covers lossless, Compressed and Compressed HQ (ARW 6.0) ARWs alike. The A7R IVA (ILCE-7RM4A) has its own distortion
  correction, checked against Sony's exports; other Sony bodies record the same tables, but they stay uncorrected until
  they are checked the same way. Photos imported earlier get the correction with Photo ▸ Reload from Disk (when still
  at their import settings). See `docs/sony-ilce7rm6-lens-corrections.md`.

### The thumbnail cache is no longer taken for your photos
- LightCraft's cached thumbnails no longer show up in Windows Photos / Gallery or other photo apps as pictures of
  yours (issues #610, #1066). They were ordinary `.jpg` files in the library's `thumbs` folder, which is usually
  inside Pictures, so every thumbnail (one for each photo, size and state of its edits) was listed as a photo.
  They are now kept under a name that is no picture's. The ones already there are taken over, not rendered again:
  the first time a library opens after this update, "Tidying the thumbnail cache" shows in the activity stack
  while they are renamed (it can be stopped, and goes on at the next open).
- Opening a library no longer rewrites the date of every thumbnail it shows, which made them all look new at each
  launch. Reading a thumbnail writes nothing (but for one that went unused for a week, whose date is brought
  forward); what was read is remembered for the session, so a full cache still lets go of what is not in use first.
- A `thumbs` folder that holds nothing but the cache says that it is one (`CACHEDIR.TAG`), so backup programs that
  go by that can leave it out. It is safe to delete while LightCraft is closed, as before. A `thumbs` folder that
  also holds files of yours (a library opened on a photo folder that had one) is not tagged, and your files in it
  are left as they are. Note that files there named exactly like the cache's own (`ab/ab…` with 32 hex digits and
  `.jpg`) have always been taken for the cache's, and are renamed with it.
- If you go back to an older version, it renders its thumbnails again as `.jpg`. This version then takes those
  over one by one as they are used; the rest stay until the cache makes room.

### Nikon raws without coloured edge bars
- Raws from older Nikon bodies no longer show a thin coloured or dark bar along one edge (the right edge, or the top
  of a portrait photo): masked sensor columns were being developed as part of the picture (issues #976, #914). The
  D7000, D5100, D800, D800E, Df, D4, D3, D3S, D700, D300, D300S, D600, D610, D810, D4S, D5600, Coolpix A, D3000, D40X,
  D60, D80 and D2Xs now show the area the camera itself frames, a few pixels smaller than before.

### JPEG XL export
- Export as JPEG XL (issue #247): Format ▸ JPEG XL in the Export dialog, `format: "jxl"` for agents and the CLI
  (`render in.raw -o out.jxl`). Quality as for JPEG, or Lossless; Effort (Fast / Normal) trades time for a
  smaller file; Progressive files show a coarse version first. 8- or 16-bit, sRGB, Display P3 or Rec. 2020 (lossless
  files also Adobe RGB and ProPhoto), metadata as for JPEG. With HDR output, photos edited in HDR are written as
  16-bit Rec. 2020 PQ. Not in the web version yet.
- Lossy JPEG XL files in Display P3 or Rec. 2020 now open in their real colours; saturated colours used to come in
  noticeably duller.

### Export next to the originals
- The Export dialog has Export to: Specific folder (as before) or Same folder as original photo, like Lightroom
  Classic (issue #956). With the second, each photo is exported into the folder its original is in, plus the
  Subfolder if you give one (say `Exports`), so a batch from several folders lands next to each set of originals.
  "If file exists" works per folder as usual, and an original is never written over.
- A photo that has no folder on disk (a demo photo, or one in the web version's browser storage) or whose folder
  is missing (moved, drive unplugged) is not exported; it gets its own error naming it.
- The choice is saved in export presets and Export with Previous. Agents pass
  `destinationMode: "sameAsOriginal"` (or `"specificFolder"`) to `app.export`; `dir` is then not needed.

### Alt/Option-drag previews
- Hold Alt (Option on macOS) while dragging Exposure, Highlights or Whites to see which areas clip to white: the
  photo turns black, fully clipped areas show white and areas clipped in one or two channels show those channels'
  colour. Shadows and Blacks do the same for clipping to black, on white (issue #937).
- In Detail ▸ Sharpening the same key shows Amount in greyscale, Radius and Detail as the fine detail being
  sharpened, and Masking as the mask: white is sharpened, black is protected. Radius and Detail don't change the
  render yet, so their preview stays the same while you drag them. Noise Reduction's Luminance, Detail and Contrast
  show the photo in greyscale.
- The preview lasts while the key and the slider are held, and never changes the edit, its history or exports.
- Linux: KDE Plasma (and some other desktops) move windows with Alt+drag. If Alt+drag moves the window instead,
  set the window manager's move modifier to Meta.

### Open Library knows a Lightroom catalog
- Choosing a Lightroom Classic catalog folder in File → Open Library… (or one of its `Previews.lrdata` /
  `.lrcat-data` folders, or the `.lrcat`) no longer makes an empty LightCraft library inside it (issue #891). The
  library open now stays, and LightCraft says "This is a Lightroom catalog, not a LightCraft library" and offers
  **Import Lightroom Catalog…** with that catalog, or Cancel. `lightcraft-cli --library` refuses those folders too.

### Canon EOS R5 Mark II
- Canon EOS R5 Mark II C-RAW files that opened as "preview only" (more than half of them, depending on the
  scene) now develop from their sensor data with every editing tool, like the camera's other raws. Photos
  imported earlier switch over with Photo ▸ Reload from Disk.

### Switching libraries
- File ▸ New Library… asks for a name, then where to put it, and opens the new library (issue #902).
- File ▸ Open Recent Library lists the last 8 libraries; ones that are gone (moved, drive disconnected) are greyed
  out. Clear Recent Libraries empties the list.
- The open library's name shows under My Photos at the top of the left panel and in the window title.
- `lightcraft-cli --library` given a library's own file (`catalog.snap`) opens its folder instead of failing with
  "File exists".
- Agents use `app.newLibrary {path, name}`, `app.recentLibraries` and `app.clearRecentLibraries`.

### Edit in PhotoCraft
- Right-click a photo ▸ Edit In ▸ Edit in PhotoCraft (or Photo ▸ Edit In, ⇧⌘E) renders a copy with your edits, stacks it
  with the original and opens it in PhotoCraft. LightCraft finds PhotoCraft where its installer put it (Windows,
  macOS, Linux packages, AppImage, Flatpak), and says so if it isn't installed, before making a copy.
- The copy is a 16-bit PSD by default, which PhotoCraft saves straight back to with File ▸ Save; when you come back to
  LightCraft the copy shows what you saved.
- Settings ▸ General ▸ External Editing: the format (PSD or TIFF), colour space and bit depth for PhotoCraft and for
  the other editor (Edit in Other Editor, now ⌥⌘E), and where PhotoCraft is if you use a portable copy.
- Export can write PSD too (flat, 8- or 16-bit).

### Faster GPU exports
- Exports with noise reduction, Texture, Clarity, Dehaze or Highlights and Shadows can be much faster on the GPU,
  depending on the graphics card. On a Windows laptop with an AMD Radeon 780M, a full-size export of a 24 MP raw
  with those edits went from about 3.7 s to 1.9 s. Photos look the same as before.

### Reliability
- Upgrading from a Windows installer older than 0.6 (such as 0.5.0) keeps LightCraft in the folder it was installed
  in, instead of moving it back to Program Files (issue #399). If that folder has been deleted since, the upgrade
  installs to Program Files.
- A photo that runs into a bug in LightCraft while it renders (in a raw decoder or the editing pipeline) now fails
  like a photo that can't be opened, with the reason, instead of rendering forever; its thumbnail stops waiting too.
  Each such bug used to take one of the render threads with it, so after a few of them no photo rendered until
  LightCraft was restarted. The bug is still written to the log (Help ▸ Open Log Folder) for a report.

### Library sorting
- Photos that tie on the sort key (equal ratings, one import batch, a burst shot within the same second) now sort by
  file name, then id, instead of import order. Recently Added keeps a batch in file name order, and Auto-Stack orders a
  burst by file name, so the first file is the cover.

### More of the rendering on the GPU
- LUT profiles, masks with Refine Edges and soft proofing into a colour space render on the GPU (they used to send the
  whole render to the CPU; soft proofing to a printer or paper profile still renders on the CPU), and so do spot removal, defringe and the histogram (they used to bounce the image through the CPU mid-render).
  Results match the CPU within 3 levels in 8 bits (mean under half a level; `docs/gpu-pipeline.md`).
- Grid, filmstrip, preset and profile thumbnails render on the GPU once it is ready (about a quarter faster on an RTX
  5070, and the CPU stays free for decoding raws).
- While a slider is dragged, the loupe is drawn straight from the GPU: rendering and drawing share the window's
  graphics device, so drafts are never copied to memory and back (`LIGHTCRAFT_GPU_WINDOW=0` turns this off).

### Large preset collections
- A library holding thousands of presets (a Lightroom collection imported whole: 11 000 presets, a 42 MB
  presets.json) stays responsive. Every command used to re-serialize the whole list to see whether it had changed
  (~0.6 s per slider tick); now the list is saved only after it changes, and a slider tick takes ~2 ms.
- The Presets panel builds only the rows in view (and their thumbnails) instead of every preset on every frame; the
  preset pickers in Import and Settings ▸ Import scroll the same way.
- Importing a large collection and opening its library no longer compare every preset with every other.

### Slideshow export: PDF, JPEG and video
- View ▸ Export Slideshow… (or the Export buttons at the end of Settings ▸ Slideshow) writes the slideshow out, like
  Lightroom Classic's Export PDF, Export JPEG and Export Video: the photos in view as their slides, with the layout,
  overlays and the intro and ending screens, in view order.
- **PDF:** one page per slide at 1024, 1920 or 3840 pixels on the long side, at a JPEG quality you choose. Each page
  carries the slide duration and fade, so a PDF viewer's presentation mode plays it as a slideshow, and "Automatically
  show full screen" asks the viewer to open it that way.
- **JPEG:** numbered files (`Holiday-001.jpg`, `Holiday-002.jpg`…) in a new folder.
- **Video:** AV1 video in an MP4 (or WebM) file at 720p or 1080p, 24 or 30 frames per second: each slide stays up for
  its duration and the fades are rendered frame by frame (crossfades, or fades through the fade colour). The video has
  no sound yet. It is AV1 rather than Lightroom's H.264, which has no open encoder we can ship; current browsers,
  VLC and recent phones and TVs play it.
- The export runs in the background with its row in the activity stack; ✕ stops it and leaves no half-written file
  behind. A photo that can't be read is skipped and named in the message at the end. Agents use `slideshow.export`
  (`slideshow.exportStatus` for the result).

### Slideshow templates
- Settings ▸ Slideshow now opens with a template browser, like Lightroom Classic's Template Browser. A template holds
  everything about how a slideshow looks and plays: the playback timing and fades, the layout, options and backdrop,
  the overlays and the intro and ending screens. Click one to apply it; point at one to see it on the selected photo in
  the preview beside it without changing anything.
- Five built-in templates of our own: Plain Black (the photo on black), Gallery Wall (a light wall, a white mat and a
  soft shadow, with the caption and rating under the photo), Edge to Edge (photos cropped to fill the screen), Cinema
  Wide (16:9 with black bars, the title in the corner, fades through black and a closing card) and Shooting Data (the
  exposure, ISO, focal length, camera and lens under each photo on a dark backdrop).
- Save the current settings as a template of your own; right-click it to update it with the current settings, rename,
  export or delete it, and import templates others share with you. Your templates are `.json` files in the settings
  folder's `slideshow-templates` folder, shared by all your libraries.
- Applying a template can't be undone with Edit ▸ Undo (slideshow settings are library preferences), so the settings it
  replaced are listed as "Previous settings" until you quit: click that to go back.
- A template file that can't be used (damaged, from a newer LightCraft, too large) is listed as skipped instead of
  stopping the others, and a template whose identity plate image or background photo isn't there still applies, with a
  note saying what is missing. Agents use `slideshow.templates.*`, and `slideshow.preview {template}` renders a template
  without applying it.

### Slideshow intro and ending screens
- A slideshow can now open with an intro screen and close with an ending screen, like Lightroom Classic's Titles
  panel. Each is switched on on its own and has a background colour and, centred on it, your identity plate (the one
  set under Overlays: its text or image) or a line of text of its own, in the plate's colour or one you pick, at a
  scale. Each stays up for its own duration (by default the slide duration) and fades in and out like a slide.
- The intro plays once before the first photo; the ending after the last photo when Repeat is off (while repeating
  the show runs until you stop it, so the ending doesn't come up). Random order never moves them, ←/→ step across them,
  and the control bar says Intro or End while one is up (the photo count only counts photos).
- Set them in Settings ▸ Slideshow ▸ Titles; the preview there switches between the photo's slide, the intro and the
  ending. They are saved with the library. Agents use `slideshow.titles`, and `slideshow.preview {title: "intro"}`
  renders a screen as a PNG.

### Slideshow overlays
- Slides can now carry Lightroom Classic's Slideshow overlays: an identity plate (a line of text in a colour, or an
  image file such as a PNG logo with transparency, at a size and opacity, optionally drawn behind the photo), the
  photo's rating as stars, and any number of text overlays (up to 16) built from tokens: `{caption}`, `{title}`,
  `{file}`, `{date}`, `{exposure}` ("1/250 s at f/8"), `{iso}`, `{focal}`, `{camera}`, `{lens}`, `{rating}` and the
  other file-naming tokens, with a size, colour, opacity and an optional soft shadow (opacity, offset, radius, angle).
  Each sits at one of nine anchors of the slide or of the photo, moved by an offset, and never leaves the slide.
- The export watermark can be drawn on every slide's photo too ("Use export watermark" takes the one you last
  exported with).
- Set them in Settings ▸ Slideshow ▸ Overlays; the slide preview there and View ▸ Slideshow show them. Sizes are a
  share of the slide, so slides look the same on any screen. They are saved with the library. Agents use
  `slideshow.overlays`; `slideshow.preview` now also returns where each overlay landed.

### Slideshow layout, options and backdrop
- Slides can now be laid out like Lightroom Classic's Slideshow Layout, Options and Backdrop panels: margins (all four
  linked, or each on its own), Zoom to Fill Frame (crop the photo to fill its cell), a stroke border (colour, width),
  a cast shadow (opacity, offset, radius, angle), and a backdrop colour with an optional colour wash (a gradient from a
  second colour, at an angle and opacity) and a background image (a photo from the library, at an opacity).
- Set them in Settings ▸ Slideshow, which now shows the selected photo as a slide as you change them (with the margin
  guides, at the screen's aspect or 16:9 / 4:3). Sizes are a share of the slide, so a slide looks the same on any
  screen. They are saved with the library.
- View ▸ Slideshow plays the composed slides, prepared ahead off the UI thread like before, so fades and the playback
  controls work as they did. With the default layout (no margins, border, shadow or backdrop) it plays the photos as
  before. Agents use `slideshow.layout`, and `slideshow.preview` returns one composed slide as a PNG.

### Slideshow playback
- View ▸ Slideshow (⌥⌘↩) now plays with Lightroom Classic's Playback settings: how long each slide stays up, a fade
  between slides (a crossfade, or through black, white or any colour; 0 cuts), random order (every photo once per
  pass, a new order each time round), repeat (off: the slideshow ends after the last photo) and preparing previews in
  advance (the next two slides render while the current one is up, so a fade never waits or flashes).
- Change them in Settings ▸ Slideshow (View ▸ Slideshow Options…); they are saved with the library. Agents use
  `slideshow.playback`; `view.slideshow` takes any of them for one run (`interval` still sets the slide duration).
- While it plays, moving the pointer shows a small control bar: previous, play / pause, next, the slide number and
  end. Space pauses, ← / → step (a cut), Esc ends. A slide's time starts once it is shown sharp.

## 2026-10-10

### Dialogs fit the window
- A dialog taller than the window no longer runs off it (issue #781): on a 1366×768 screen the Export dialog's title
  and its Cancel / OK buttons were off screen, so it couldn't be confirmed. Now its options scroll and the title and
  buttons stay visible. Long lists in dialogs (What's New, All Metadata, Keyboard Shortcuts) get shorter to fit.
  Dialogs that fit look as before.

### Previews match exports on Mac screens
- On macOS, photos are shown through the profile of the screen the window is on while no monitor profile is chosen in
  Settings ▸ Display (issue #787). On P3 screens previews used to look more saturated than the exported files in
  Preview or Photos. Moving the window to another screen is followed; **Use Screen Profile** goes back to it after
  choosing a profile file.

### Sidebar sections
- Arrange the left sidebar your way: drag Albums, Local, By Date, Folders or Keywords by its header to move it (a line
  shows where it will go), or right-click a header for Move Up / Move Down.
- Hide the sections you don't use: View ▸ Sidebar Sections, or right-click a header ▸ Hide This Section. Right-click
  the My Photos title to bring one back, or choose Reset Sidebar Sections. The arrangement is remembered.
- In a long section, the header stays at the top of the sidebar while you scroll through its rows, so you always see
  which section you are in and can fold it from there.
- Sections are easier to tell apart: a hairline between them, the fold chevron in the same column as the rows'
  triangles, a highlight under the pointer. A folded section shows how many rows it holds, counts of 0 are fainter,
  and a section with nothing in it says so instead of disappearing.
- Recently Deleted is listed with All Photos, Recently Added and Picks under My Photos.
- Keywords has a + in its header, like Albums: Create Keyword Tag without opening the Keyword List.
- Agents: `view.sidebarSection`, `view.sidebarMoveSection`, `view.sidebarReset`; `ui.set` takes `sidebar`.

### Kelvin white balance for raws whose camera has colour matrices
- Raws from the 52 camera models whose colour matrices LightCraft has measured (Sony ILCE-7M3, ILCE-7M4, ILCE-7RM3,
  Nikon D850, Canon EOS 5D Mark III and others) now show white balance in Kelvin, as a DNG does and as Lightroom
  does: As Shot reads the file's white (an ILCE-7M3 sample: 4268 K / +7), the Temp slider runs 2000–50000 K and the
  Daylight, Cloudy, Shade, Tungsten, Fluorescent and Flash presets set real temperatures (issue #730). The matrices
  only convert between the camera's multipliers and Kelvin; the colour look is what it was.
- Nothing already edited changes: a Custom white balance set on the old relative scale renders pixel for pixel as
  before, and becomes the Kelvin value with the same look the next time it is edited. A photo imported earlier shows
  its real As Shot temperature once the file is opened (or Reload reads it).
- Lightroom's `crs:Temperature` for these raws is read as the Kelvin it is (sidecars, Lightroom catalogs, presets);
  raws of other cameras keep the as-shot shift of issue #510. The two Kelvin scales come from different matrices and
  differ by about 7–10 % on the ILCE-7M3; which one is off is still open.

### Fujifilm lens corrections
- Fujifilm RAFs from 59 camera models now get the lens correction the camera stores in the file: distortion (with the
  camera's own zoom to fill the frame) and vignetting, as with Panasonic and Sony files. The Optics profile controls
  adjust or switch them off, and DNG export keeps them. Lateral chromatic aberration data is not applied: our
  demosaic already lines the colour planes up. Details and measurements: `docs/fuji-lens-corrections.md`.

### Appearance
- Settings ▸ Interface ▸ Appearance Mode: Sync with System, Dark Mode or Light Mode, above a light
  and a dark theme card, each previewing its theme (dark: Charcoal, the look so far, or Midnight;
  light: Silver or Paper). New and existing installs stay dark; following the system is opt-in.
- The top bar's appearance button cycles Auto, Light, Dark (a monitor, sun or moon), and View ▸
  Appearance lists the modes and themes. On Linux, Auto follows the desktop portal's colour scheme
  as it changes, without polling.

### Add to Apple Photos (macOS)
- The Export dialog has **Add to Apple Photos**, with an optional album. The files are exported to your folder as
  usual and then added to Photos, into a top-level album of that name (made when it's missing). The toast says how
  many Photos added, or why it added none. Export with Previous and export presets repeat it.
- The first time, macOS asks whether LightCraft may control Photos. Photos may ask about duplicates; files it skips
  show as a partial import.
- Agents: `app.export {addToPhotos, photosAlbum}`, `export.addToPhotos {paths}` for files already on disk, and
  `export.photosImports`. See [Add to Apple Photos](apple-photos.md).

### Activity stack
- Long-running tasks show in one place, top left under the top bar, as in Lightroom Classic (issue #345): imports and
  folder scans, exports (and the contact sheet PDF), Synchronize Folder, Build / Smart Previews, Lightroom catalog import, Photo Merge, model downloads, the face scan,
  AI Denoise and Find Missing Photos. Each row has the task's name, a progress bar, the count and what it is working
  on; ✕ stops the tasks that can stop. Three rows show, then "+N more". The separate export panel and the progress
  windows and toasts are gone.
- Quitting while a task that can be stopped is running asks first ("Quit Anyway" stops it).
- Agents list and stop tasks with `activity.list` and `activity.cancel`; `ui.inspect` reports them as `activity`.

### Importing a deleted photo again
- Importing a file whose photo is in Recently Deleted brings the photo back, with its edits, rating and albums
  (issue #706; before, the import skipped it as "already in the library" while the grid showed it deleted). The
  import review checks such files, marks them "Will be restored" and counts them as "in Recently Deleted"; the
  choice next to that (Restore them / Import as new / Leave them) now starts on Restore. Files dropped on the window
  restore the photo too and say "Restored 1 photo from Recently Deleted". A deleted photo whose file was moved is
  relinked to the file it is imported from. Browsing a folder in Local, Auto Import and a Lightroom catalog import
  never restore anything. Agents: `library.import` → `onDeleted` defaults to `restore` (`skip` keeps the old
  behaviour, `fresh` imports a clean copy and deletes the old record).

### Formats
- File extensions match whatever their letter case: `IMG_0001.JPG` and `DSC_0002.NEF` as Nikon writes them, `.Jpg`
  after a rename, an `.XMP` sidecar. Adding photos or a folder, Browse Folder (Local), drag-and-drop, the CLI and the
  sidecar lookup always did; the Add Photos dialog on Linux did not until 0.5.0 (GTK and the desktop portal match
  `*.jpg` case-sensitively, so `.JPG` and `.NEF` files were hidden — issues #342 and #705).

### Reliability
- Closing a library releases its lock explicitly (issue #680). On Linux and macOS the lock used to go with the file
  handle, and a program being started by another thread at that moment held a copy of the handle until it was fully
  launched, so reopening the library straight away could be refused with "This library is already open in another
  LightCraft program" although nothing had it open. Nothing in the shipped app is known to hit the window today; it
  made a lock test flaky, and the fix closes the window for good.

## 2026-10-09

### HDR PNG export
- With **HDR output** on, a photo edited in HDR can now be exported as a **16-bit PNG** with the PQ curve in Rec. 2020,
  like the HDR AVIF: the same brightness, with SDR white at 203 cd/m², and content light levels recorded.
- The colour is described by the PNG `cICP` chunk, not an ICC profile. HDR-aware viewers (current Chromium-based
  browsers, for example) show it in HDR; **viewers that don't read `cICP` show the PQ values as if they were sRGB**,
  so the picture looks flat and washed out there. That's how PQ PNG works, not a broken file: for a picture that
  looks right everywhere, export a JPEG with HDR output on (an SDR image plus a gain map).

### Smart album rules
- The rule editor's field menu is grouped: Rating, Pick Flag, Color Label and Any Searchable Text at the top, then
  submenus for Source, File, Date, Keywords & People, Description, Camera Info, Location, Size, Develop and Assisted
  Culling.
- New fields: Keyword Count ("2 or more", "exactly 2"…), People and People Count (named faces), Shutter Speed (written
  as 1/250), File Extension, Video Duration, Copy Name, In a Stack, Alt Text, City, State / Province, Country, Long
  Edge, Short Edge, Aspect Ratio (landscape / portrait / square), Cropped and Treatment (in color / black & white).
  Size rules measure the photo as shown: Megapixels now counts the cropped photo, like Long Edge, Short Edge and
  Aspect Ratio (a 24 MP photo cropped to a square is 16 MP).
- Choice values read as words in every language: "Public Domain", "Picked", "Black & White" rather than ids like
  `publicDomain` (rules and agents keep using the ids; `album.ruleFields` adds `choiceLabels`).
- Rule values are checked: a rating of 9, a date like 2026-13 or "banana", a "between" whose dates are the wrong
  way round, "in the last 0 days", a colour label that doesn't exist, "contains" with nothing to look for, an
  album that is gone, or an empty group is reported with its rule ("rule 2.1: no rating 0–5 is 9")
  instead of quietly matching nothing or everything. New date rules start at the current year.
- A smart album can include or exclude another smart album: "Keywords contain travel" and "Album isn't Excluded Photos"
  leaves out whatever Excluded Photos matches, as its rules change. The album picker shows your albums as in the sidebar
  (folders open on click) or finds them as you type part of a name or folder (↑ / ↓ and Enter to pick); albums that
  can't be picked, such as one that would make an album include itself, are greyed with the reason. Esc with a dropdown or calendar open in a dialog
  closes just that.
- Date rules have a calendar button: pick a day, a month or a whole year (Year / Month / Day), in your language; the
  two dates of a "between" can't be picked out of order; Esc closes just the calendar. It picks dates, not times (a
  time is typed, and picking a day replaces one). Typing still works, and "2026-10-01 10:00" (a space for the
  T) now matches.
- Rule problems are shown in your language and name the field the way the menu does ("Title: needs something to look
  for").
- A smart album whose rules no longer check (an album they test was deleted) is marked ⚠ in the sidebar; its tooltip
  says what to fix, and `albums.list` reports `problems`.
- Editing a smart album's name and rules is one step: both or neither, and one undo takes both back
  (`album.setRules` takes `name`).
- The rule editor marks each rule that needs fixing right under it and keeps OK disabled until they are fixed. An
  Album rule is "is" or "isn't" an album, picked with the album picker.
- Yes/no fields (Has Edits, Cropped, Has GPS…) read Yes / No instead of true / false. A rule sent as `"false"` now
  means no (it used to count as yes), and a value that is neither yes nor no is refused.
- Any Searchable Text also finds the state / province, alt text, people and a virtual copy's name.

### Keyword lists
- File ▸ Import Keywords… and Export Keywords… read and write keyword list files as Lightroom Classic does (a keyword
  a line, a tab per level, synonyms in braces, keywords left out of export in brackets). Capture One, darktable, Adobe
  Bridge and Photo Supreme (its Formatted Vocabulary File) use the same files, so keyword lists move between them and
  LightCraft. Importing adds the keywords you don't have, in one undo step; a file it can't read says which line, or
  to save it as UTF-8. Exporting warns about keywords Capture One won't import, and names any keyword the format can't
  hold (such as a name in brackets), which it leaves out so the file always reads back.

### Keyword sets
- Keyword Set ▸ Edit Set… edits a set's nine keywords in place, one field per ⌥ key, and renames it (or saves the edits as a new
  set). An empty field leaves its key empty instead of moving the keywords after it; editing Recent Keywords and naming
  them saves a new set.

### Keywording box
- The chips at the top of the Keywords panel are the keywords of every selected photo, not only the active one's; a
  keyword only some of them have is marked with an asterisk (hover: how many). Only the × removes a keyword, from
  every selected photo; a chip's menu acts on the selection (add to all, remove, show photos, edit) and no longer
  deletes a keyword from the whole library.
- Switch to & Containing to see the keywords with the keywords containing them, or to Will Export to see what
  exported files will carry for the selection.
- The keyword set's buttons and the suggestions follow the selection too; the typing boxes get the Cut / Copy / Paste
  menu, and Return in the painter's box starts painting.

### Keyword List
- The Keywords panel ends with a Keyword List, as in Lightroom Classic: every keyword with its photo count, those no
  photo has yet too. Filter it, tick a keyword to give it to the selected photos (a dash: only some have it), or click
  the arrow to see its photos.
- Create keywords with + (inside the one you picked, with synonyms, and given to the selection if you like), edit one
  by double-clicking it, delete one with − after a confirmation. Right-click for more: create inside, Put New Keywords
  Inside This Keyword, Purge Unused Keywords.
- Drag a keyword onto another to nest it, or onto the list's title to bring it back to the top level; photos dragged
  from the grid onto a keyword get it.
- Right-click ▸ Put New Keywords Inside This Keyword: new keywords, made with + or typed in the box above, go inside
  it. The list is there with no photo selected too, to set up keywords first.
- Keyword tag options decide what exported files carry: Include on Export, Export Containing Keywords, Export
  Synonyms. Exports now write keyword names to `dc:subject` and their paths to `lr:hierarchicalSubject`, and keywords
  imported from files (or read from sidecars) keep the hierarchy `lr:hierarchicalSubject` gives them.

### Text fields
- Right-click Search Photos, a slider's typed value, the Info panel's fields, the name field of New Album, Rename
  Album, New Smart Album, Rename Keyword, Merge Keywords and similar dialogs, or the name field under unnamed faces for
  Cut, Copy, Paste and Select All. Esc in them gives back the text from before you started typing (in the Info panel it
  no longer saves it). Return in those dialogs now confirms them, and their name opens selected. More fields will
  follow.
- On Windows and Linux, Ctrl+C outside a text field copies edit settings and Ctrl+V pastes them (⇧Ctrl+V: Paste
  Selected Settings). Ctrl+V only reaches LightCraft while the system clipboard holds text; otherwise use Edit ▸ Paste Edit
  Settings.

### Dialogs
- System Info, All Metadata and What's New end with one Close button, like About, instead of Cancel and OK
  (issue #782).

### Synchronize Folder
- Right-click a folder (or a disk other than the startup disk) in the sidebar's Folders section ▸ Synchronize
  Folder…. The folder and the folders inside it are scanned in the background for photos added on disk, photos whose
  file is gone, photos whose file was renamed or moved within the folder, and XMP sidecars changed by other apps; then
  choose what to do: import the new photos and relink the moved ones (the defaults), move the missing ones to Recently
  Deleted, read the metadata updates. A folder on a disk that isn't connected is reported as such. Synchronizing
  runs in the background with a row in the activity stack (✕ stops it); everything it does is one undo step, and no file on disk
  is touched. Agents use `folder.scanChanges` and `folder.synchronize`.

### Folder colour labels
- Right-click a folder (or a disk other than the startup disk) in the sidebar's Folders section ▸ Set Color Label ▸ a colour or None. The row
  shows the label's dot before its photo count. Agents use `folder.label` (`path`, `label`); `library.folders`
  reports each row's `label`.
- A label follows its folder when it is renamed or moved in LightCraft, together with the labels of the folders
  inside it; undo and redo carry them back and forth.
- The catalog format is now version 4 (`Catalog.folder_records`, `Op::SetFolderRecord`). Once this version has
  opened a library, older versions refuse it, as with every format change.

### Monitor profiles
- Settings ▸ Display ▸ Choose Profile… shows photos through your monitor's ICC profile (matrix/TRC or LUT-based), so
  colours are right on wide-gamut and calibrated displays instead of oversaturated. The Detail view renders straight
  into the display's own gamut; thumbnails and other previews are converted to it. Histograms, the preview caches
  and exports don't change. Agents use `app.displayProfile`. See [display profiles](display-profiles.md).

### Highlights and Shadows (process 2)
- Highlights and Shadows keep the fine detail of the tones they move (issue #632): pulling Highlights down on a bright
  sky no longer flattens the twigs, lines and texture in it, and lifting Shadows keeps the texture of dark areas, much
  as Exposure would; the edges between bright and dark regions stay as sharp as before. This is rendering process 2:
  new photos (and Reset) get it, photos you already edited keep their look until you choose Photo ▸ Update to Current
  Process. See [process versions](process-versions.md).

### Masking
- Drag anywhere inside the selected radial gradient's ellipse to move it, including rotated
  ellipses and radial components in compound masks. Edge and rotation handles keep their existing
  functions, and one Undo restores the entire drag.

### Crop rotation
- Outside the crop box, where dragging rotates the photo, the pointer is a curved double arrow, and the angle is shown
  next to it while you rotate (issue #534). For an exact angle, type it in the new Angle field under Straighten and press Return
  (Esc keeps the old angle; a decimal comma works too), or click the Straighten value; hovering any slider's value now says it can be typed.

## 2026-10-08

### Albums tree
- Album folders fold with the same disclosure triangle as Local, By Date, Folders and Keywords.
- Right-click a folder ▸ New ▸ Create Album… / Create Smart Album… / Create Smart Album from Filter… / Create Folder…
  makes it inside that folder (`dialog.newAlbum`, `dialog.newFolder`, `dialog.smartAlbum`, `dialog.newSmartAlbum` take `parent`).
- Drag an album or folder onto a folder to move it there (a closed folder opens after 0.6 s under the pointer; a
  "Albums" header takes it back to the top level; Esc cancels; holding a dragged album or photos near the top or bottom edge of the sidebar scrolls it). Drop on the top or bottom half of another album,
  or the edge of another folder, to place it before or after it: that folder is then ordered by hand. Right-click ▸
  Sort Contents A–Z (or ＋ ▸ Sort Albums A–Z at the top level) goes back to by name. To put a folder after an open
  folder, fold that folder first (the bottom of an open folder means "inside"). Agents use `album.reorder`
  (`id`, `parent?`, `before?`) and `album.sort`.
- The catalog format is now version 3 (`Album.order`, `Op::SetAlbumOrder`). Once this version has opened a library,
  older versions refuse it, as with every format change.

### AI RAW denoise
- Detail has a per-photo AI Denoise switch and Amount. Bayer RAW photos use a disposable cache, with matching previews and exports and pure-Rust CPU/GPU inference.
- Optional models are installed separately after accepting their terms; no weights are bundled. See [setup and limitations](denoise.md).

### Library keyboard culling
- Colour labels tint thumbnail surrounds in Square Grid and the Detail filmstrip, and a translucent footer along the bottom of the photo in Photo Grid. Label confirmations use a matching pale colour.
- Setting or clearing a colour label shows a brief bottom confirmation, like rating a photo; custom label names appear in the message too.
- On macOS, ratings `0–5`, labels `6–9` and pick/unflag `P/U` now reach the app even when shown in the native menu (issue #283; adapted from PR #261).
- `Shift+6–9` labels and advances. `Shift+P` picks and advances in Photo Grid and Square Grid; it opens Presets in other views. With Auto Advance on, Shift still moves only once.
- Help → Keyboard Shortcuts includes the number-key bindings. See [library shortcuts](library-shortcuts.md).

### Keyboard shortcuts
- Shortcuts are editable: Help ▸ Keyboard Shortcuts (⌘/) lists every command with a search box; click a shortcut and
  press the new keys (Esc cancels), × removes it, ↺ restores the original, Reset All undoes every change. A key that
  belonged to another command moves to the new one. Menus show the new keys; agents use `app.setShortcut`.
- Return presses OK in Choose Edit Settings to Copy (⇧⌘C) and Paste Selected Settings (⇧⌘V), and Esc cancels them
  (issue #735).

### Formats
- HEIC / HEIF photos (iPhone and Mac) open now: the optional `lightcraft-heif` crate (heic-rs, pure Rust) behind
  codecs' `heif` feature — 8- and 10-bit, alpha, grid tiles, the container's rotation/mirror/crop, ICC, EXIF and XMP.
  Off by default (HEVC patents are the distributor's call, same as PhotoCraft); official builds pass `--features heif`.
- HEIC colours now match libheif to within one code value (they were up to ~10 off): the HEVC stream's own
  full-range/matrix signalling is honoured (iPhone photos are full range), chroma is upsampled like libheif, grids
  take their tiles' ICC profile, and `imir` mirrors the way libheif writes it. Importing a HEIC reads its size from
  the container instead of decoding it; small previews use the file's embedded thumbnail. The release packages
  (macOS, Windows, Linux, FreeBSD, Nix) now really are built with HEIC support; a build without it reports
  "HEIC/HEIF support isn't included in this build" for each `.heic`/`.heif` at import.

### Editing
- The Tint slider works the right way round (issues #188, #321): left adds green, right adds magenta, as its track
  shows and as in Lightroom, and Tint values in Lightroom XMP sidecars now render as they do there. A custom Tint
  saved in an earlier version now shifts the other way; set it again (or re-run Auto / the white-balance picker).
- White balance on DNGs (and other raws with a colour matrix) re-develops the photo for the new white through the
  camera's own colour matrices, as Lightroom does, instead of shifting the colours of the as-shot rendering: a grey
  lit by the chosen white comes out grey and saturated colours move as the camera records them. The eyedropper and
  Auto use the same model. Custom white balances on these photos render slightly differently than before.
- Crop (issue #295): a Lock toggle keeps the aspect ratio on every handle, Custom takes your own ratio (Apply), and
  dragging a handle into the image edge stops there instead of pushing the crop out of shape.

### Library and views
- Trackpads: pinch to zoom around the pointer and scroll with two fingers to pan the photo; panning keeps the photo
  inside the view. A plain mouse wheel over a zoomed photo pans it too.
- A Folders section in the sidebar lists the folders your photos were imported from; choose one to see its photos.
- Select All and multi-selection show every selected photo in the grid and filmstrip, not only the active one
  (issues #187, #298). Importing files that are in Recently Deleted asks whether to leave them there, restore them
  (with their edits) or import them as new; the trash view's Photo menu has Empty Recently Deleted.
- The Import Photos review opens bigger and can be resized; its photo grid fills it (issue #337). Shift-click checks
  or unchecks a range of photos (issue #338).
- When a folder holds several file types, the Import Photos review has a toggle per type (`ARW · 120`, `JPG · 120`):
  import only the raws and leave the JPEGs beside them (issue #344).

### Languages
- The interface is available in Spanish (issue #371), German and Russian (Edit ▸ Language), alongside English,
  Chinese (Simplified and Traditional), Japanese and Brazilian Portuguese.

### Editing
- Type an exact value into any slider (issue #322): click the number next to its name, type (`1.5`, `-20`, `5600`)
  and press Return; Esc keeps the old value.

### Editing
- The eye on the Light, Color and Detail section headers now hides their adjustments, as it already did for Effects,
  Optics, Geometry and Calibration (issue #316).

### Library
- Choosing a date under By Date or a keyword under Keywords shows those photos from All Photos, as their counts
  promise, instead of filtering whatever album or folder was open, which often showed nothing (issue #341).
)
)

## 2026-10-07

### RAW decoding
- Olympus ORF raws get the starting look fitted to the camera's own JPEG too, instead of opening flat and grey (the
  E-1, E-400 and XZ-2 corpus files: all accepted), with white balance relative to the as-shot look as for the other
  formats. On an E-1 photo the starting render moved from ΔE00 11.3 to 8.3 against Lightroom's. Photos already
  imported pick it up when re-rendered.
- Samsung SRW files without compression now open as raws: NX5, NX10, NX11, NX20, NX200, NX210, NX1000, NX1100, EX1
  and WB2000. The compressed ones (NX1, NX30, NX300, NX500, NX2000, NX3000, NX3300, NX mini) still open from their
  camera JPEG. Photos already imported pick the change up on Reload.
- Raws from 52 camera models (22 Canon, 11 Nikon, 11 Sony, 3 Fujifilm and 5 others, plus their other names) whose
  camera JPEG can't be fitted no longer open with the neutral fallback: they start from colour matrices fitted to the
  camera's measured spectral sensitivities, from the Academy Software Foundation's rawtoaces-data. A camera profile
  and the fit to the photo's own JPEG still come first, so photos that had a fitted look keep it. See
  [camera preview colour](camera-preview-colour.md#spectral-camera-matrices-and-the-order-of-precedence).
- Canon CR2 raws no longer open too dark with blocked-up shadows: the black level was measured over border columns
  that light already reaches (left of the image area Canon records), 4 % of the range too high on the EOS 6D. It is
  now measured on the masked columns alone (8 corpus bodies, EOS 40D to 5DS R). On a 6D photo the starting render
  moved from ΔE00 7.6 to 5.2 against Lightroom's.
- Canon CR2 and Pentax PEF raws get the same starting look fitted to the camera's own JPEG as ARW, NEF, RW2, RAF
  and CR3, instead of opening flat and desaturated (issue #310). Photos already imported pick it up when re-rendered.
- JPEG XL compressed DNGs (DNG 1.7) now open: lossless tiles decode sample for sample (checked on synthetic files);
  lossy tiles decode too, keeping the raw values above 1.0 instead of clipping them (checked on one real file). A tile that cannot be decoded makes the file open from its embedded
  preview, with the reason, instead of showing a black tile. A JPEG XL preview stored in the DNG is used like an
  embedded JPEG.
- Apple ProRAW's gain table map (its local tone mapping, `ProfileGainTableMap`) is now read and kept when a photo is
  exported or converted to DNG. It is not applied by default: Lightroom Classic renders ProRAW without it. To see a
  ProRAW the way the iPhone renders it, turn on Profile ▸ Camera local tone mapping (shown for photos that carry the
  map); the option is per photo, so presets and Copy Settings carry it.
- iPhone ProRAW and other DNGs that carry their own segmentation mattes (DNG semantic masks) use them for the Select
  Sky, Subject and Background masks instead of our heuristics, so the sky is selected where the camera found it
  (checked on one CC0 iPhone 12 Pro ProRAW). Photos without mattes are unchanged.
- Panasonic and Leica raws (RW2, RWL) are now corrected for lens distortion the way the camera corrects its own JPEG
  (issue #256): the correction the camera records in the file is applied under Lens Corrections ▸ Enable Profile
  Corrections, on by default for newly imported photos, with the same framing as the camera's JPEG. At 12 mm the
  12–32 mm kit zoom was off by about 5 % of the image width at the corners before. Files shot with the correction off
  are unchanged; photos imported before this change get it when imported again.
- Canon CR3 raws now develop from their sensor data: lossless RAW and C-RAW, checked sample for sample on the EOS
  M50, R100, R8 and RP (on the RP also in 1.6× crop mode). CR3 files the decoder can't read yet still open from their embedded JPEG, as before.
- Canon EOS R7 C-RAW files develop from their sensor data too, instead of opening from their embedded JPEG. For R7
  C-RAWs imported earlier, Photo ▸ Reload from Disk picks up the raw data.
- Canon CRW, Minolta MRW, Sigma X3F, Kodak KDC, Leaf MOS and Epson ERF files that LightCraft can't decode yet
  now import as "preview only" with their embedded JPEG instead of failing. A raw whose data is damaged but whose
  preview is intact does the same.
- Raw files whose raw data sits in a private block of a TIFF (Phase One / Leaf IIQ, Canon EOS-1D / 1Ds and Kodak DCS
  TIFFs) are no longer opened as a thumbnail-sized ordinary image. They are recognised as raws LightCraft can't decode
  yet and import as "preview only", with the reason.
- Sony ILCE-7M4 downsized lossless ARWs now decode subsampled YCbCr tiles into linear RGB,
  preserving RAW editing & full-resolution export instead of using embedded JPEG previews.
- Sony A7R II (and other) raws whose camera JPEG is lens-corrected no longer open grey and too dark (issue #232): the
  starting look is fitted to the camera JPEG away from edges when the misaligned edges spoil the fit on all pixels.

### Lightroom Classic catalogs
- File → Import Lightroom Catalog… opens `.lrcat` directly, with originals referenced in place.
  Ratings, flags, labels, keywords, collections/sets, virtual copies and supported edits migrate;
  existing LightCraft edits are preserved by default. Source settings/history are archived, unsupported
  fields are reported, and the original Lightroom database stays read-only. Rendering is approximate.

## 2026-10-05

### Reliability
- The Windows installer asks where to install LightCraft (Program Files by default; upgrades keep the folder you
  chose) and ends on a page saying it was installed, with a "Launch LightCraft" box. It used to finish without a word,
  so a successful install looked like nothing had happened (issues #18, #399). Silent installs (`/qn`, `/passive`)
  show no dialogs and take `INSTALLFOLDER=...`.
- If the desktop app can't open its window (for example when no graphics device can be used), it now says so in a
  message box that names the log file, instead of quitting without a trace (issue #260).
- On Linux and FreeBSD, file dialogs (Import Photos…, Open Library, Export, presets, keyword lists…) are children of
  the LightCraft window. The xdg-desktop-portal picker used to open as a separate top-level window on Wayland
  ("Failed to associate portal window with parent window" in the portal's log): tiling compositors put it beside the
  app, and with LightCraft fullscreen it was hidden altogether, so Import Photos… looked like a hang until the
  dialog was found and closed.
- On macOS, single-key shortcuts that appear in the menu bar now work: E, C, H, M, ⇧P, I, K, D, ratings 0–5,
  labels 6–9, P / U and the rest did nothing, because macOS only passes ⌘ / ⌃ combinations and function keys
  to the menu bar and the app ignored those keys, assuming the menu bar would handle them. Keys outside the menus
  (Space, G, X, ⌫) and ⌘ shortcuts were not affected.
- `--memory` sessions keep their promise to save nothing (issues #164, #169): UI changes made in one no longer
  land in `ui.json` (where they replaced the saved settings), and the GPU crash sentinel no longer creates the
  settings folder there. The same goes for the temporary session offered when the library can't be opened.
- The desktop app keeps a log file: `logs/lightcraft.log` in its settings folder (Linux `~/.config/lightcraft/logs/`),
  with the logs of the two previous runs beside it, so warnings and crashes of a run started from a desktop menu or the
  Dock can be attached to a bug report. `LIGHTCRAFT_LOG` works as before; `RUST_LOG` takes env_logger-style
  directives. See README → Quick start → Logs.
- Help → Open Log Folder shows that log file in the file manager (Finder, Explorer, or the folder on Linux), so it
  can be attached to a report without hunting for the settings folder (issue #260).
- `lightcraft-cli` logs warnings on stderr too (issue #168); `LIGHTCRAFT_LOG` or `RUST_LOG` picks another level.
- LightCraft no longer crashes at launch on Windows PCs whose Vulkan driver is broken (issue #136, e.g. some Intel UHD
  630 drivers): on Windows the window and GPU rendering use DirectX 12 only and never load the Vulkan driver unless
  asked to. `LIGHTCRAFT_GPU_BACKEND=dx12 | vulkan | metal | off` (or wgpu's `WGPU_BACKEND`, which GPU rendering
  ignored before) chooses the graphics backend; `off` renders on the CPU. The GPU now starts after the window
  is up, and only when Settings ▸ Performance ▸ Use the GPU for rendering is on; if LightCraft ever dies while
  starting the GPU, the next launch starts with GPU rendering off and says how to turn it back on.
- The Windows app no longer quits at launch with "Parent device is lost" when another program's `dxcompiler.dll` is
  on the DLL search path without its `dxil.dll` (issue #471): DirectX 12 shaders now always compile with the
  compiler built into Windows (FXC). `WGPU_DX12_COMPILER=dxc` uses a `dxcompiler.dll` instead.
- Exports and renders never write over a photo's original (issue #93): exporting into the photo's own folder with
  the same name and "Overwrite" (or Export with Previous repeating it), an exact output path from the control
  channel or MCP, a merge preview path or `lightcraft-cli render IMG.jpg -o IMG.jpg` is refused with a clear
  message, and the original is left byte for byte. Ordinary earlier exports are still overwritten when asked.
  Exported files are written to a temp file and then renamed into place, so a full disk or an unplugged drive
  never leaves a truncated file; the XMP sidecar of an "Original" export follows the "If file exists" choice too.
- Convert to DNG, Copy as DNG, Photo Merge and smart previews no longer write straight to the final file (issue
  #106): a DNG is checked against the raw data, written to a temp file, synced and read back before it gets its
  name (never replacing a file), and only then is the photo relinked or the raw copy removed — a failed write
  leaves no DNG and keeps the raw. Smart previews are written the same way; a damaged one (cut short by a crash or
  a full drive) no longer counts as built and Build Smart Previews replaces it.
- Import ▸ Copy verifies every copy, like Move (issue #96): each file is written as a new file, synced to disk and
  checked against the content read from the card. A copy that fails or differs is removed and reported as a failed
  import — so "import complete" means the copies are good before you format the card — and a name that is taken
  gets -1, -2… instead of being replaced.
- Faster exports and card imports, with the same protection for what can't be recreated (issue #134): exports,
  renders and screenshots are still written to a temp file and renamed into place, but no longer forced to disk
  one by one — they can always be exported again, and on a USB drive or a NAS that per-file sync dominated a large
  export. The catalog, XMP sidecars, settings, DNGs, merges, smart previews and the copies an import makes are still
  synced. Import ▸ Copy now checks each copy against the content hash taken while scanning the card instead of
  reading the card a third time (Move still compares byte for byte before it deletes a source); a file that changed
  on the card after Review Import is reported instead of being imported with stale details. Checking an export path
  against the library's originals no longer scans the whole library when nothing is at that path.
- Saving metadata to an XMP sidecar another application wrote no longer replaces it (issue #92): LightCraft merges its
  fields in and keeps the rest — e.g. that application's develop settings and edit history — byte for byte. A
  sidecar that isn't valid XMP is copied to `<name>.xmp.bak-<time>` first. With the default stem naming, a raw and a
  JPEG with the same name (`IMG_0001.CR3` + `IMG_0001.JPG`) no longer share one sidecar: the raw keeps `IMG_0001.xmp`,
  the JPEG uses `IMG_0001.JPG.xmp`.
- A save that fails part-way (a full disk, a network share that drops) no longer looks like a damaged catalog
  afterwards (issue #101): the partial write is cut off before LightCraft retries, so the next launch replays every
  change. Catalogs already holding such a fragment load in full. Quitting while the catalog log can't be written
  still saves your queued changes in the closing snapshot.
- The catalog has a format version (issue #102). Opening a library from an older LightCraft upgrades it; a library
  written by a newer LightCraft is refused with "this library was written by a newer version of LightCraft" and left
  untouched — older versions no longer read part of it as a damaged log. Once this version has opened a library,
  LightCraft 0.2.0 and older refuse it ("unsupported format … v2").
- The control port (`--control`) closes a connection as soon as it receives anything that isn't a JSON request
  (issue #94): an HTTP request from a web page can no longer carry a command in its body. Lines are capped at
  4 MiB and connections at 16.
- A sleeping NAS, a dropped network share or a USB drive spinning up no longer freezes the window (issue #104):
  whether originals are there is checked on a worker thread (grid thumbnails, the Info panel, the photo menu, Missing
  Photos); importing (also by drag and drop), Find Missing Photos, Build / Discard Smart Previews, the Rename preview,
  the Local folder tree and Auto Import read the disk on worker threads too. The import progress window has Cancel.
- Browser version (experimental), keeping a library safe (issue #107): File ▸ Back Up Library… downloads the catalog
  and every imported photo as one zip, and File ▸ Restore Library from Backup… brings it back (the current library
  is kept). A failed save (storage full) now shows the unsaved warning and is retried, a photo that can't be stored
  isn't added, a second tab shows a message instead of overwriting the first, `?reset` asks first, and the page says
  when the browser may evict the library. Hosting: the sample cache headers no longer mark the (unhashed) files
  immutable, and HOSTING.md describes the actual build.
- Canon CR2 photos from the EOS 7D, 50D, 60D, 550D, 600D, 1200D, 1300D, 5D Mark II and 1D Mark IV (and other
  models whose sensor starts on a green-blue row) no longer come out magenta (issue #85): the colour-filter
  layout is read from each file instead of assumed.
- Exports are never black because of the GPU (issue #78): a GPU render that runs out of device
  memory, exceeds the GPU's buffer limits, hits a driver error or reset, or comes back
  incomplete is redone on the CPU — the file is the same image either way. Work is sent to the GPU
  in short pieces so slow integrated GPUs aren't reset by their watchdog. `ui.inspect` → `perf`
  (`gpuReason`, `gpuFallback`), Help ▸ System Info and Settings ▸ Performance say why the GPU isn't
  used (e.g. a skipped software adapter such as llvmpipe) and why the last render fell back.
- The thumbnail cache only ever counts and deletes its own files (issue #98): a library opened on a folder that
  already has a `thumbs/` folder of other pictures no longer loses them when the cache is trimmed or cleared.
- Settings files are never quietly reset (issue #103): a damaged `prefs.json`, `presets.json` or `view.json` is kept
  as `<name>.corrupt-<time>` and you're told; one that can't be read (e.g. locked by another program) is left alone
  for the session instead of being overwritten with defaults. The app settings (`ui.json`, which remembers your
  library) are written atomically and saved as soon as you open another library, not only at quit. Quitting while
  changes couldn't be saved tries once more, then asks: Try Saving Again, Quit Anyway or Cancel.

## 2026-10-02

### Presets and profiles
- Import presets from other editors: XMP presets, classic `.lrtemplate` files, "DNG presets" from mobile apps and `.zip`
  bundles of any of these — whole folders at once, grouped by pack. Masks inside presets come along.
- Luminar looks: `.lmp` files and `.mplumpack` collections import as presets (grouped by collection); the sliders
  with a counterpart here come along, the rest is listed.
- 23 new built-in presets: Portrait, Landscape, Urban, Food, Seasons, Vintage and B&W toners.
- Importing XMP presets no longer lists bookkeeping fields (`Cluster`, `SortName`, `SupportsAmount2`, the as-shot
  white, empty Point Color slots…) as settings that couldn't be carried over.
- A preset whose lens-profile switch is off no longer turns off the lens corrections built into a DNG (iPhone ProRAW
  and other files with embedded distortion / vignetting corrections), matching what the preset does elsewhere.
- XMP presets apply their red / green / blue curves only when they also have the master curve and all three channel
  curves, as Lightroom does: a preset with just one channel curve (or no master curve) leaves the channels alone.
- Imported `.cube` LUT profiles appear in the Profile menu and the profile browser, grouped by their folder, and stay
  favourites across restarts (issue #328).

### Library
- Photos in Recently Deleted can be restored from the app: right-click ▸ Restore (or Delete Permanently), also in the
  Photo menu. The filmstrip has the photo context menu too. Adding a file again that is in Recently Deleted no
  longer just says "duplicate skipped": it opens the side panel on Recently Deleted with the photo selected and says
  how to restore it or delete it permanently and import it afresh. (For a fresh start on a photo, Reset Edits,
  Cmd+Shift+R, keeps the photo and clears its edits.)
- Canon CR3 files show their full-size embedded JPEG (e.g. 6960 × 4640 on an EOS R6 Mark III) instead of the
  1620 × 1080 preview, and import with their metadata: capture time, camera, lens, exposure, GPS and XMP. Their raw
  data is not decoded yet, so they stay preview-only. For CR3s imported earlier, Photo ▸ Reload from Disk (now in
  the Photo menu and the photo context menu) picks up the full-size preview and fills in the camera metadata they
  were missing, without touching anything already set.
- Rename Photos never overwrites another photo when only the letter case changes (issue #95): on case-sensitive
  volumes (Linux, case-sensitive APFS) `img_1.JPG` next to `IMG_1.JPG` is a different photo and the renamed one gets
  `img_1-1.JPG`; on case-insensitive volumes the case change still goes through.
- Rename Photos reports files it could not move back after a failure (issue #105), e.g. when a network share drops
  mid-batch: the error lists them (old → new) and the library points at their new names (an undoable partial rename),
  so none shows as missing. Renaming one of a raw + JPEG pair copies their shared `IMG_0001.xmp` instead of taking
  it away from the other (issue #92). Find Missing Photos also finds renamed files by their content, prefers a content match
  over a same-name same-size look-alike, and skips (and reports) photos it can't tell apart instead of guessing.
- Rename Folder… and Move Folder To… (Local) can be undone and redone (issue #97): the folder moves back on disk with
  its photos and XMP sidecars, and the photos point at it again. If something now occupies the old place, the undo
  is refused and nothing is overwritten.
- Smart albums with a rule editor: match all / any / none, nested groups, 26 fields.
- Quick Collection and target album (B in the grid), keyword sets (⌥1–⌥9), colour-label sets.
- Colour-label filter with several labels at once; expandable folder tree in Local.
- Import: copy to any folder, by day / by month / one folder, rename on import, metadata preset, Copy as DNG.
- Import ▸ Move: photos go into the destination (with the same folders and renaming as Copy, e.g.
  `Photos/2026/20260114/20260114_001.jpg`) together with their XMP sidecars; each original leaves the card only after its
  copy is verified and in the library. Duplicates and files that fail stay where they were.
- Watched-folder auto import; Convert to DNG; Duplicate; Build Standard / 1:1 / Smart Previews.
- Export file names use the Rename Photos tokens ({title}, {seq:2}, {date:%Y-%m-%d}…), plus new {num}, {folder}, {lens}, {iso}, {rating}, {creator}.
- Copyright status, rights usage terms and copyright info URL in Info, metadata presets and exports.
- Auto-Tag from Tracklog: GPS locations for your photos from a GPX track log, matched by capture time.
- A change that can't be saved to disk (full or unplugged drive) is no longer silent: the command reports
  "saved in memory but not written to disk", the top bar shows a warning, and LightCraft keeps retrying until the
  save goes through.
- Smaller, faster catalogs: photos you only looked at in Local (never added, rated or edited) are forgotten once
  their folder has not been browsed for 30 days — your files and sidecars stay, and browsing the folder shows them
  again. Change the period (or turn it off) in Settings → Performance.
- A library is open in one program at a time (issue #99): opening a library that LightCraft or `lightcraft-cli` already
  has open — on this computer or another one sharing the folder — says who has it ("already open in LightCraft (process
  123 on studio-mac)") instead of letting both write and silently drop each other's edits. A crash never leaves the
  library locked: the lock is the operating system's and goes away with the program.
- If your library can't be opened at launch (open in another program, unreadable, on a drive that isn't connected,
  written by a newer LightCraft), LightCraft says so and why, and offers Try Again, Choose Another Library…, Continue
  Without Saving and Quit (issue #100). It no longer quietly starts a demo session that looked like a reset library and
  lost everything at quit; a temporary session shows a banner the whole time and never writes to your library.

### Editing
- Optional remote SAM 3: keep the native editor local and run Object, Describe, and detail
  inference on a Mac through SSH. Saved masks still render and export offline.
  See [remote Metal inference](ai-masks.md#remote-metal-inference).
- AI masks with SAM 3 (Object and Describe in the Masking panel): click an object to select it (⌥-click leaves a
  part out), or type what to select ("sky", "the red car", "car, road"); both combine with other masks, have an
  Edge setting, and get a sharper zoomed-in pass in the background. The model runs inside LightCraft in pure Rust
  and never freezes the window. It is optional and not part of LightCraft (Meta's SAM License, about 3.4 GB): the
  first time you use an AI mask, LightCraft asks before downloading it, shows the progress, can cancel and resume,
  and checks the file before using it. Masks keep their selection, so they render and export without the model.
- Auto Sync: edits apply to every selected photo. Auto B&W mix. Automatic versions.
- Colour-range masks: click the photo to sample. Luminance ranges: range bar, smoothness, luminance map.
- ⌘-drag to straighten, ⇧G Guided Upright, a grid while transforming.
- Nikon NEFs start from a colour and tone look fitted to the camera's own JPEG, as Sony ARWs do, instead of a muted,
  greenish neutral rendering (issue #150); white balance is adjusted relative to the as-shot look. 12-bit NEFs
  (e.g. D750, D780, D850, D7500, Z 50) no longer render nearly black or with crushed shadows: their black level was
  read in the wrong units.

### Viewing and sharing
- Slideshow, second window, All Metadata, System Info.
- Edit in External Editor (⇧⌘E): a 16-bit TIFF copy, stacked, refreshed when you come back.
- Lossy DNG files and Smart Previews open as raw photos.
- Compressed Nikon NEFs (lossless and lossy compressed, 12- and 14-bit — e.g. D3200, D5100, D7000, D750, D850, Z 50)
  now develop from the raw data instead of the camera's embedded JPEG, so a B&W or other picture style set in the
  camera no longer gets baked in. Photos already imported as "preview only" switch over on Reload. (Files that
  Nikon splits into two differently compressed halves still use the preview for now.)
- Panasonic and Leica raws (RW2, RWL and the older RAW files, DMC-LX1 to DC-S1R II) develop from the raw data in
  every format the cameras write. Most bodies opened as preview only before: GH1–GH5, the G, GX, GF, GM, FZ, LX and
  TZ/ZS series, Leica D-Lux, V-Lux and C-Lux, and the GH6, GH7, G9 II, S5 II and S9 generation. They start from a
  colour and tone look fitted to the camera's own JPEG, as Nikon and Sony raws do, framed in the aspect ratio set in
  the camera; mapped-out sensor defects are filled in. `.rwl` and `.raw` files are imported too. Photos already
  imported as "preview only" switch over on Reload.
- Sony ARWs from before about 2017 (RX100, RX100 II–V, RX10, NEX, SLT, ILCE-6000, A7 / A7 II / A7R II and their
  siblings) no longer open bright green (issue #148): their as-shot white balance and black level are read from the
  file (Sony stores them only in scrambled maker-note data on these bodies), the few columns of padding at the right
  edge are cropped away, and "12-bit uncompressed" files are no longer clipped. The RX100 series renders much closer
  to the camera's own JPEG.
