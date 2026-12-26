# Map

The Map view (Window ▸ Map ▸ Map View, ⌘⌥3 / Ctrl+Alt+3) shows the photos that have a GPS position on a slippy map.
This page describes the view, geotagging, where the map's tiles come from, what is sent over the network,
and the commands behind it.

## Map view

The map shows the photos of the current list (the same source, filter and sort as the grid) that have a
valid GPS position as pins. A position that is out of range or not a number counts as no position.

- **Pins and clusters.** Pins closer than about 60 points merge into a cluster with their count. The
  groups are cells anchored to the world, not the screen, and each zoom's cells nest in the one above, so
  panning never regroups the pins and zooming in only splits clusters. Positions are projected once per
  change of the photo list; clustering then costs one hash lookup per photo in view (see Performance), and
  only when the view, the listed photos that have a position (which they are, their order or where they are)
  or whether the pins are shown (Hide Pins, the Untagged filter) changed: a still map reuses its last grouping.
- **Selection.** Selected photos' pins are yellow. A cluster holding selected photos is yellow and carries a
  small blue bubble with how many of its photos are selected. A click on a pin selects its photo; a click on
  a cluster selects all its photos, the first one active. The filmstrip shows them selected and scrolls to
  the active one. ⌘-click (Ctrl-click) adds them to the selection instead. Hovering a photo in the filmstrip makes its pin (or the
  cluster holding it) pulse.
- **Opening.** A double-click on a pin opens its photo in Detail; on a cluster it zooms in two levels.
  Hovering a pin shows its photo's thumbnail. A cluster's card says which of its photos it shows ("2 of 7") and
  has previous / next buttons: the card stays open while the pointer moves onto it, and takes the pointer (a click
  or the wheel on it isn't the map's, and a pin under it isn't hovered). It opens below its pin when there is no
  room above it, clear of the filter bar. By keyboard, a focused pin shows its card and Shift+← / Shift+→ step it
  (see the keys below; the card's buttons are for the pointer and are not Tab stops); `map.hoverCard` does the
  same without a pointer. A screen reader hears the card's photo count when it opens and when it steps.
- **Moving around.** Drag the map to pan, scroll to zoom around the pointer, double-click the empty map to
  zoom in. Alt-drag (Option-drag) draws a box: let go, and the map zooms to show it. The bottom toolbar has the Map Style list, Tracklog, Fit to Photos, − / the zoom slider / +, Hide Pins
  and Lock Markers. The chevron next to its first button (which folds the navigator panel) lists them with check boxes: untick one to hide it (saved in `ui.json`;
  `map.toolbar {item, on?}`); its command and keys still work. The first time the map is shown in a session it fits the photos with a position; after that it
  stays where you left it.
- **Photos without a position.** "N photos without GPS" at the bottom left counts the photos of the list
  that have none. Drag them onto the map from the filmstrip (below), type a position in the Info panel, or use
  Photo ▸ Auto-Tag from Tracklog….

The filmstrip runs under the map, as in Detail: View ▸ Filmstrip, `/` (F6), or the Filmstrip button at the
right of the bottom bar, which in the Map view takes the place of the grid's thumbnail size.

**Performance.** Clustering 50,000 photos in view (spread over Europe, zoom 5, 240 clusters) took 1.7 ms in a
release build on the machine this was measured on (the `many_photos_cluster_quickly` test prints it).

## Search

The field at the map's top right (under the location filter bar) finds a place and centres the map on it:

- **Coordinates** go there as typed, in any form the Info panel's GPS field takes (`48.8584, 2.2945`,
  `48°51'30"N 2°17'40"E`, `40.7484 N 73.9857 W`).
- **Place names** are looked up in the offline GeoNames list that Fill Location from GPS uses (towns of 15 000
  people or more): places whose name starts with what you type come first, then those with a later word that does
  (`par` finds Paris, then Cormeilles-en-Parisis), the most populous first. The accent-free spelling also matches
  (`montreal` finds Montréal). Without the list, the field offers Download Place Names.
- Return goes to the first place listed, a click to another; the map shows it with a **search pin** in the theme's
  accent colour until Esc in the field or the next search. Nothing you type leaves the machine.

- **Sights and smaller places**: Settings ▸ Map ▸ **Place names** chooses what the field (and Fill Location from GPS)
  looks in: **Towns of 15,000+** (the default, the small download) or **All places**, the places file `places.lcpoi`
  next to it (built from the GeoNames dump by **Build Places File** in the same place, or `lightcraft-cli places build`: towns of 1,000 people or more, peaks, museums,
  beaches and other sights of the world). With All places the field finds sights too, each shown as close as its kind
  fits (a museum closer than a town), and Fill Location takes the nearest town of that file or of the town list, whichever is nearer, so a small town is
  named itself and a file of one region doesn't leave out, or misplace, a photo beyond it. Nothing is sent anywhere. Until you build the file, the field's All places uses a small sample of Canada built into LightCraft (towns of 1,000 people or
  more and sights; `assets/places/places-ca.lcpoi`) and the settings say so; Fill Location never uses the sample: it looks in the built file and the town list, and stops with an error when
  neither is there. With the places file damaged, the field answers from the town list, Fill Location stops with an
  error instead of filling from a list you didn't choose, and the settings say why; the choice stays as you made it.
  The first search reads the places file in the background: the field says "Loading places…" and lists what its text
  finds once the file is ready. Fill Location and `map.find` wait for it.
- **Building the places file**: download `allCountries.zip` (about 400 MB) from
  <https://download.geonames.org/export/dump/> with `admin1CodesASCII.txt` and `countryInfo.txt`, and **unzip it
  yourself** into a folder (`allCountries.txt` is about 1.5 GB: have the space; LightCraft does not download or unzip
  it). Settings ▸ Map ▸ Place names ▸ GeoNames folder ▸ **Build Places File** (or `lightcraft-cli places build --input
  FOLDER`, or the command `map.buildPlaces`) reads that folder in about a minute, with progress in the activity list,
  and writes about 130 MB (`places.lcpoi`) to the place names folder. The dump is CC BY 4.0: "GeoNames, geonames.org".
- A place picked from the list gets a box under the field, headed by the place's name (another text typed since does
  not change what the box applies): **Apply to Selected Photos** writes its City,
  State/Province, Country, ISO country code, its position (GPS) and, for a sight inside a town such as a museum
  or a street, its own name as Location, to the selected photos, in one undo step. Empty fields are filled; when
  a photo already has other text in one of them or another GPS position, the box asks **Replace** or **Cancel**
  first. Replacing takes the address as a whole: a field the place doesn't have (a peak without a City) is cleared,
  and asked about first, so no part of another place stays beside the new position (a Location stays when the town
  applied is the photo's own). The position is LightCraft's from then on, also when the photo already had it: saving
  metadata replaces the one in the photo's sidecar, and the message says so when nothing else changed. A town has
  only a centre, not where the photo was taken, so before it becomes the position of photos without GPS the box
  asks "Set the GPS position of the selected photos to the centre of this area?" (**Apply** or **Cancel**); a
  sight (a museum, a peak) sets it without asking. The button is disabled, with the reason under it,
  while no photo is selected; the GeoNames credit stays in the box.

`map.placeSource {all?}` (engine) reads or sets the choice above; `map.search {query, limit?}` (engine) lists what a query finds; `map.applyPlace {place, overwrite?}` (engine) writes one of its places to the photos; `map.find {query}` (app) goes to the first place.

## Geotagging

As in Lightroom Classic's Map module:

- **Drop photos on the map.** Drag photos from the filmstrip onto the map and let go where they were taken.
  The drag carries the selection, or only the photo dragged when it isn't selected. While they are over the
  map a pin with their count follows the pointer; the drop gives every one of them that point's position,
  overwriting a position they had. That is one undo step, "Set GPS Coordinates" (`photo.setGps`). A release
  over the map's toolbar or location filter bar, over a panel floating above the map, or outside the map,
  changes nothing.
- **Move a pin.** Drag a single photo's pin to its new place: one undo step. A cluster isn't moved:
  dragging it pans the map, as a drag on the empty map does, so zoom in until the photo has its own pin. A
  pin let go outside the map (over the filmstrip, say) or over a floating panel stays where it was.
- **The map's right-click menu.** On the empty map: **Add GPS Coordinates to Selected Photos** gives the selected
  photos the point clicked, and **Paste Coordinates to Selected Photos** the position Copy Coordinates took (one undo
  step each, "Set GPS Coordinates"). On a pin: **Copy Coordinates** (a single photo's pin) keeps its position for
  Paste Coordinates and copies it as text (`48.858400, 2.294500`), **Create Album…** opens Create Album with the pin's
  photos (the selection stays as it was), and Remove GPS Coordinates. Photo ▸ Metadata ▸ Copy Coordinates / Paste Coordinates do the
  same for the active photo and the selection (`map.copyCoordinates {id?}`, `map.pasteCoordinates {ids?}`).
- **Lock Markers** (the bottom toolbar, ⌘K / Ctrl+K in the Map view, `map.lockMarkers {on?}`) stops pins
  from being moved; dragging one then pans the map. Add GPS Coordinates to Selected Photos and Paste Coordinates
  (the map's menu, Photo ▸ Metadata ▸ Paste Coordinates and `map.pasteCoordinates` without `ids`) then place only the
  selected photos (the active one when none is selected) that have no position yet. It is saved with the window state (`ui.json`).
- **Remove GPS Coordinates.** Photo ▸ Remove GPS Coordinates clears the position of the selected photos; a
  right-click on a pin offers the same for that pin's photos. One undo step, "Remove GPS Coordinates"
  (`photo.removeGps`; `photo.clearGps` is its older name).
- **The poles.** The map can't show them (Web Mercator stops at ±85.05° latitude), so a drop or a pin move
  reaches 85.05° north or south at most. The longitude of a drop on the world's repeat at low zoom is
  wrapped into −180…180. Type a position closer to a pole in the Info panel's GPS field.
- **Sidecars.** Positions are written to XMP sidecars as EXIF GPS (`exif:GPSLatitude`, `exif:GPSLongitude`)
  when sidecars are written (Photo ▸ Save Metadata to File, or at once with automatic XMP writing on). For a
  photo whose position you set or cleared in LightCraft (a drop, a pin move, Remove GPS Coordinates, the Info
  panel's GPS field), the sidecar takes LightCraft's position as it is: clearing it, or undoing a geotag,
  removes the GPS from the sidecar. The library remembers these photos (`prefs.json` `gpsOwned`), so a
  position cleared before you close it still leaves the sidecar when it is written later. A photo whose position you never touched here keeps
  whatever GPS another app put in its sidecar, since LightCraft doesn't read GPS from sidecars.

`map.state` reports the view (`lat`, `lon`, `zoom`, `maxZoom`, `source`, `offline`, `attribution`), the map
canvas, whether the filmstrip is drawn, every pin or cluster drawn in the last frame (`pins`: `ids`, `count`,
`selected`, screen `x` / `y`, `lat` / `lon`; at most 500 listed, `clusterCount` counts them all),
`clusterMs` (near 0 on a frame that reused the last grouping), `withGps` / `withoutGps`, `lockMarkers`, `movingPin` (`{id, x, y}` while a pin is dragged),
`hovered` (the hovered pin's photos), `hoverCard` (`{ids, index}`: the card shown) and `hoverPhoto` (the photo on it), `stripHover` (`{id, x, y}`: the photo hovered in the filmstrip and its pin) and `drop` (`{count, x, y, lat, lon}` while photos are carried over the
map). Widgets: `map:canvas`, `map:pin:<first photo id>`, `map:fit`, `map:lockMarkers`, `map:withoutGps`,
`map:hoverThumb`, `icon:map:hoverThumb:<prev|next>`, `map:pinMenu:<addGps|pasteCoordinates|copyCoordinates|createAlbum|removeGps>`, `map:attribution`.

## Info panel map

The ISO country code (two letters, upper case) is a field of its own, shown and edited under Country. It is kept in the library but not yet written to or read from XMP sidecars and exported files: the shared metadata reader and writer (craft-metadata in craft-libs) has no field for `Iptc4xmpCore:CountryCode` until storytold/craft-libs#10190 is merged and LightCraft's craft-libs rev is bumped. The field says so (its placeholder and tooltip), and `photo.setMeta` returns a `note` when it sets one.

Under the location fields, the Info panel shows a small map of the active photo's place (with several photos
selected, the active one's): the fields' width, 160 points tall, zoom 14 (or the tile source's deepest zoom),
the photo's pin and the tile credit. Near a pole, where the map stops at ±85.05°, the pin stays on the map's edge.
A photo without a valid position has no map. The map doesn't pan; a click opens the Map view centred there at
zoom 14. **Open in Browser** (formerly Show on Map) still opens the place on openstreetmap.org.

It draws from the same tile service and texture cache as the Map view, so tiles it loaded are not fetched again
when you open the Map view. It asks only for the tiles it shows (no ring around them), and only while it is on
screen: with the Info panel closed or the map scrolled out of view, nothing is fetched for it. Offline it stays
grey with the pin and "Map tiles are off".

`map.state` reports it as `miniMap`: `{photo, lat, lon, zoom, rect, pin, tiles: {drawn, fromParent, missing,
offline}}` (null when it wasn't drawn in the last frame). Widgets: `info:miniMap`, `info:miniMapAttribution`.

## Location filter

The bar over the map (show or hide it with `\` in the Map view, or Window ▸ Map ▸ Location Filter Bar) narrows
the photos in view, as Lightroom Classic's Location Filter does. Each choice shows its count:

- **Visible on Map**: the photos whose position is inside the part of the world the map shows. The count
  follows the view at once; the filmstrip follows once the view has rested for a quarter of a second, so
  panning doesn't refilter it every frame. A view set by a command (`map.setView`, `map.fit`, zoom) applies at
  once. When the map is wider than the world, every longitude counts; a view across ±180° wraps.
- **Tagged**: the photos with a valid position. **Untagged**: those without; the map then shows no pins and
  says the photos can be dragged onto it from the filmstrip.
- **None**: no narrowing.

It sits on top of the library's own filter (source, Filter Bar, search), which it never changes: the
filmstrip, the selection and the keys follow it while the Map view is shown, and leaving the Map view brings
back exactly the grid's list. The choice is kept for the session. Pins always come from the photos before the
location filter, so a pin's photos are the ones it would narrow to.

It is made of two smart-rule fields that `library.filter`, smart albums and the rule editor also take
(Location group):

- **Has GPS** (`hasGps`, yes / no) counts only a valid position: finite, latitude −90…90, longitude
  −180…180.
- **GPS Area** (`gpsArea`, is inside / is outside) takes `{south, west, north, east}` in degrees. East < west
  means the box crosses the antimeridian and wraps. Edges count as inside, and a photo without a position is
  neither inside nor outside. Missing edges, text, out-of-range values or south north of north are refused by
  `library.filter`, `album.createSmart` and `album.setRules`; the rule editor shows four numbers.
  `album.ruleFields` reports its kind as `area`.

`map.locationFilter {mode?: visible | tagged | untagged | none}` sets it (without `mode`, reports) and returns
`{mode, visible, tagged, untagged, all, area, countMs, shown}` (`area`: the box Visible on Map narrows to;
`shown`: the photos in the filmstrip now). `map.state` reports the same as `locationFilter`. Widgets:
`map:filterBar`, `map:filter:<mode>`, `map:untaggedNote`.

**Performance.** Narrowing 50,000 photos to an area took 9 ms, and counting 20,000 positions in one 0.1 ms, in a
release build (`narrowing_and_counting_many_photos`).

## Saved locations

Saved locations are named circles on the map: a centre and a radius (1 m to 1000 km), measured along the
Earth's surface, so a circle across ±180° or around a pole holds what it should.

- **The list** is in the navigator panel at the left of the map (Window ▸ Map ▸ Map Navigator), above its **Albums**
  section: open it (its header) to pick another album without leaving the map, and the pins follow. Each location
  shows how many photos in view are inside it. A click goes to it (the map centres and zooms to show it) and
  makes it the active one. Its checkbox selects its photos in view, or takes them out of the selection. Its
  right-click menu has Go To, Select Photos, Rename…, Edit Radius…, Private, Move To, and Delete…, which asks first.
- **Edit Radius…** opens a field under the row: type the radius in metres, kilometres, feet or miles (the unit
  is remembered in `ui.json`) and press Return or Apply. It is kept in metres (`map.location.update {radius}`);
  past 1 m–1000 km it is refused and the field stays open, and so is a number such as "1,500" that could be a
  decimal comma or a thousands separator. Apply with nothing typed keeps the radius as it is.
- **Drop photos on a location.** Photos dragged from the filmstrip and let go on a location's row get its centre,
  overwriting a position they had: one undo step, "Set GPS Coordinates" (`photo.setGps` with the location's
  `lat` and `lon`). A folder's row, or a row under a floating panel, takes nothing. Place names aren't filled
  in; Fill Location from GPS does that.
- **`+`** makes a new location around the selected photos that have a position (a radius that holds them, 10 % to
  spare, at least 100 m), or at the map's centre with a 1 km radius when none has. Its name is offered for
  editing at once.
- **Folders.** Locations can be kept in folders, and folders in folders (up to 16 levels). The folder button next
  to `+` makes one (in the folder picked, or at the top level); `+` also makes its location in the folder picked.
  A click on a folder's name picks it; a click on the picked folder again, or on a location at the top level,
  unpicks it, back to the top level.
  A folder's disclosure button opens and closes it (remembered with the library); its count and checkbox cover
  every location inside it, at any depth, each photo once. Its right-click menu has New Folder Inside, Rename…,
  Move To, and Delete…, which asks first: what the folder holds moves up to its parent, nothing else is
  deleted. To move a location or a folder, drag it onto a folder (onto the list's header for the top level), or
  use Move To in its right-click menu. A folder never goes inside itself or a folder it holds.
- **By keys.** With a row's name focused (Tab), Up and Down move to the row above and below, Right opens a
  closed folder (an open one: to its first row), Left closes an open folder (else to the folder holding the
  row), Return goes to a location or picks a folder, F2 renames the row, and the Menu key or Shift+F10 opens
  the row's menu (the arrows or Tab move through its items, Return runs one; Esc closes it and the row has the
  keys again). Return or Esc in a rename or Edit Radius… field also gives the row its keys back.
- **On the map** every location in view is drawn as a circle with its name; private ones are red. The active
  one has a centre handle and a radius handle: drag them to move it or change its size (saved when let go over
  the map, not over a floating panel). Lock Markers keeps them in place; a drag then pans the map.
- **Private locations.** A photo inside one is exported without its location, as if "Remove location info" were
  on for it: no GPS and no place fields (sublocation, city, state, country) in rendered exports. An Original or
  DNG export of such a photo is refused when the file itself carries GPS or place names, as with Remove location
  info. The photo keeps its position in the library. The Info panel shows no map for it (so no tiles of the
  place are fetched) until you click Show Map. The Map view asks the same: while its centre is inside a private
  location (after Show in Map, Fit to Photos, or panning there) it draws no tiles and fetches none, in the
  navigator's overview map either, and says "In private location" with Show Map; panning the centre out of the
  location, or Show Map, ends that (asked once per location until another library is opened). Pins and
  circles are your own data and are still drawn. A wide view whose centre is outside the location can still
  include it; use the offline map style (Settings › Map) to keep the Map view off the network.
  While the saved locations are incomplete (see below: entries were left out, or `locations.json` couldn't be
  read), a location left out may have been private, so neither map fetches tiles anywhere until you click Show
  Map: the Map view and the Info panel say why in place of the map (Keep This List, or reopening the library once
  the file is readable, ends that). One Show Map covers both maps until another library is opened.
- **Where they are kept.** In `locations.json` in the library folder, written atomically on every change, outside
  the catalog's journal: they are not undo steps. The file is hostile input: one that doesn't parse is kept aside
  as `locations.json.corrupt-<time>` with a warning and the library opens without locations; entries that aren't
  valid (NaN, out of range, an empty name, a duplicate id, past 10,000 locations or 1,000 folders) are left out one by
  one after the file is kept aside, and a location or folder whose folder is missing (or folders nested in a loop, or past 16 levels)
  goes back to the top level the same way. A file that can't be read is never overwritten in that session: the
  list then says to make it readable and reopen the library. Keep This List is offered after location entries were
  left out and after a damaged file was set aside (the file stays writable then), not when the file couldn't be read.
  Until the list is kept, each open also says so in a warning (not when the file couldn't be read: its read error
  says what happened).
- **Older libraries.** Builds of this branch before kept saved locations in `prefs.json` (`savedLocations`). On
  first open they are written to `locations.json`, read back to confirm, and only then left out of `prefs.json`
  (from its next save). Until confirmed, and when `locations.json` is damaged, `prefs.json` keeps them. Their ids
  become numbers.

The rule editor and smart albums also have **GPS Radius** (`gpsRadius`, Location group): is inside / is outside
`{lat, lon, radius}` (degrees, metres).

| Command | Params | Result |
|---|---|---|
| `map.locations` | — | `{locations: [{id, name, lat, lon, radius, private, folder, photos, inView}], count, folders: [{id, name, parent, open, photos, inView}], incomplete, countMs}` (`folder` / `parent`: the folder id, null at the top level; `photos`: library photos inside; `inView`: of the photos in view; a folder's counts cover every location inside it, at any depth, each photo once; `incomplete`: see `map.locations.confirm`) |
| `map.location.add` | `{name, lat, lon, radius?, private?, folder?}` or `{name, fromSelection: true, ids?, radius?, private?, folder?}` | The new location with its counts (`folder`: a folder id; none: the top level) |
| `map.location.update` | `{id, name?, lat?, lon?, radius?, private?, folder?}` | Checked as a whole: nothing changes when any part is refused (`folder`: a folder id, or null for the top level) |
| `map.location.remove` | `{id}` | `{removed, name, deleted}`; the photos keep their positions |
| `map.location.photos` | `{id, inView?}` | `{id, ids, count}` |
| `map.locations.confirm` | — | `{incomplete: false, notSaved?}`: after location entries of `locations.json` were left out or the file was damaged (`map.locations` → `incomplete`), exports remove the location of every photo that has one; this keeps the list as it is so they go by its private locations again (the list's Keep This List button). Refused when `locations.json` couldn't be read or kept safe at open: make it readable and reopen the library |
| `map.folder.add` | `{name, parent?}` | The new folder (open) with its counts; `parent`: a folder id (none: the top level). Refused past 16 levels or 1,000 folders |
| `map.folder.update` | `{id, name?, parent?, open?}` | Checked as a whole; `parent` null moves it to the top level. A folder never goes inside itself or a folder it holds, nor past 16 levels |
| `map.folder.remove` | `{id}` | `{removed, name, movedTo}`; what it held (locations and folders) moves up to its parent, nothing else is deleted |
| `map.folder.photos` | `{id, inView?}` | `{id, ids, count}`: the photos inside every location in the folder, at any depth, each once |
| `map.location.show` / `map.location.select` / `map.location.new` | `{id}` / `{id}` / `{name?}` | Go to a location / select its photos in view / a new one at the map's centre or around the selection, in the folder picked in the list (app only) |

`map.savedLocations.list`, `.create` and `.delete` are the older names of `map.locations`, `map.location.add` and
`map.location.remove` (ids are numbers now). `map.state` reports `locations` (each drawn: `{id, x, y, radiusPx,
active}`), `activeLocation` and `locationDrag`. Widgets: `map:location:new`, `map:location:<id>`,
`map:location:check:<id>`, `map:location:menu:<goto|select|rename|private|delete>`, `map:location:confirmDelete`,
`map:locations:header` (drop a row on it for the top level), `map:locations:confirm` (Keep This List), folders: `map:folder:<id>`,
`map:folder:check:<id>`, `icon:map:folder:toggle:<id>`, `icon:map:folder:new`, `map:folder:menu:<newFolder|rename|delete>`,
`map:folder:confirmDelete`, `field:folderName` and `field:locationName` (the rename fields), and in Move To
`map:menu:moveTo`, `map:move:top` and `map:move:<folder id>`; `button:showPrivateMap`, and the Map view's `map:privateNote` and `button:showPrivateMapView`.

The list stays in the navigator panel of this branch's Map view rather than over the map's top-left corner.

## Track logs

A GPS track log (GPX) can be shown on the map and used to place the selected photos by their capture time, as
Lightroom Classic's Map ▸ Tracklog does.

- **Load.** The Tracklog button in the map's bottom toolbar ▸ Load Tracklog… picks a `.gpx` file. It is read on a
  worker thread, with a "Loading tracklog <file>" row on the activity stack, so a large file never freezes the
  window; the map fits the log when it lands. A file that isn't GPX, has no tracks or no timed points, is larger
  than 50 MB or has more than 2 million timed points (or 10,000 tracks) is refused with a message, and the log
  loaded before stays. The log is for the session only: it isn't saved with the library.
- **Recent Tracklogs.** The Tracklog menu lists the last 5 logs that loaded, newest first (kept with the window
  state in `ui.json`, not with a library; a refused file isn't listed). Picking one loads it again; a file that is
  gone is greyed. Clear Recent Tracklogs empties the list.
- **Drawing.** Each track's segments are projected once when it loads. Every point gets a Douglas–Peucker rank, so
  the line for a zoom keeps the points above that zoom's tolerance (about 0.6 points of error; the ends are always
  kept), built once per zoom in chunks that are clipped to the view. Lines are cut where they cross ±180° and
  never drawn across a gap between segments. Measured on a synthetic 2-million-point track in a release build:
  370 ms to build, 1–29 ms per zoom level, under 1 ms per frame of clipped lines.
- **The menu** lists the tracks (up to 40; `map.trackLog {active}` picks any), each with its point count: picking
  one makes it the active one (drawn on top, the others dimmed) and the one Auto-Tag uses; All Tracks uses every
  one. It shows the active track's start, end and duration on the camera's clock, Set Time Zone Offset… (the
  camera's offset from UTC, as `+02:00`; asked for when Auto-Tag runs without one), Auto-Tag N Selected Photos
  (hovering it says how many fall within the track's time), Fit Map to Tracklog, Load Another Tracklog… and Clear
  Tracklog.
- **Before tagging**, the selected photos (up to 5,000) are marked as white dots where their capture times fall on
  the track, so a wrong offset shows before anything is written.
- **Auto-Tag** sets the selected photos' positions from the active track by capture time (interpolated between
  points of a segment, else the nearest point within 10 minutes; never across a segment break), in one undo step,
  leaving photos that already have a position alone. It is `photo.autoTagTracklog {loaded: true}`.

| Command | Params | Result |
|---|---|---|
| `map.trackLog` | `{path?, gpx?, active?: index or "all", offset?: "+02:00" or hours or null, clear?: true (alone)}`; `{}` reports | Load (synchronously), pick the track, set the offset or clear → `{loaded, path, name, points, untimed, tracks: [{index, name, points, segments, start, end, duration}], active, activePoints, start, end, duration, offset, startLocal, endLocal, loadMs, generation}` |
| `photo.autoTagTracklog` | `{loaded: true, ids?, offset?, maxGap?, replace?, dryRun?}` (or `{path}` / `{gpx}` as before) | Tag from the Map view's log |
| `map.loadTrackLog` | `{path?}` (without it, a file dialog) | Read a log on a worker thread (app only) → `{loading: path}` |
| `map.trackLog.autoTag` / `.setOffset` / `.fit` | `{offset?}` / `{offset?}` / — | The menu's Auto-Tag, Set Time Zone Offset… and Fit Map to Tracklog (app only) |

`map.state` → `trackLog` adds `loading` (the file being read), `drawn` (lines, points handed to the painter, the
level's points, zoom, `levelMs`, `clipMs`), `ticks` (the marks on screen) and `onTrack`. Widgets: `map:tracklog`,
`map:tracklog:<load|info|offset|autoTag|fit|clear|name>`, `map:tracklog:track:<index|all>`, `map:tracklog:recent`,
`map:tracklog:recent:<index>`, `map:tracklog:recentClear`.

The track maths, the loader and the menu are ported from PR #916 (Jason Baldwin); the GPX parser's track indexes,
names and caps are in the shared craft-metadata library this repository already uses.

## Keys and menus

In the Map view (and only there; elsewhere the keys keep their meaning, see `docs/library-shortcuts.md`):

| Key | Action |
|---|---|
| ⌘K / Ctrl+K | Lock Markers on / off |
| `\` | Location filter bar shown / hidden |
| `H` | Photo pins hidden / shown (Hide Pins) |
| `O` | Saved locations list (the navigator panel) shown / hidden |
| `=` / `-`, ⌘= / ⌘- | Zoom the map in / out |
| ⌘0 | Fit to Photos |
| ⌘1 … ⌘6 | The Map Style list's styles, in its order (`map.style1` … `map.style6`) |
| ⌘⇧K / Ctrl+Shift+K | Map legend shown / hidden |

**By keyboard.** Tab reaches the pins; with a pin (or group) focused, the arrow keys move to the nearest pin in
that direction, Return or Space selects its photos (⌘/Ctrl+Return adds them to the selection) and its preview
shows, as on hover; Shift+← / Shift+→ step a group's card through its photos. The other Map keys keep working.
Screen readers hear each pin as a button ("Photo pin" or "Group of 3 photos, 1 selected", with "2 of 7" for the
photo a group's card shows) that their Click action selects.

**Hide Pins** (`H`, the bottom toolbar, `map.showPins {on?}`) hides the photo pins: hidden, they can't be clicked,
hovered or dragged. Saved locations and the track log stay. The choice is saved with the window state (`ui.json`).

**Window ▸ Map** gathers the map's commands, greyed outside the Map view: Fit to Photos, Zoom In / Out on Map, Map
Pins, Lock Markers, Location Filter Bar, Location Filter ▸ (Visible On Map, Tagged, Untagged, None), Saved
Locations ▸ (New Location…, Saved Locations List), Tracklog ▸ (Load Tracklog…, Auto-Tag Photos from Map Tracklog,
Set Time Zone Offset…, Fit Map to Tracklog, Clear Tracklog) and Map Tiles…. Window ▸ Map keeps the panel toggles
(Map View, Map Navigator, Location Filter Bar, Map Legend, Lock Map Markers).

**Settings ▸ Map** (Map Tiles…, `map.settings`): the tile source (each built-in one usable now, the Esri styles only
with a key; Offline), or a custom tile server (URL template, attribution, max zoom) applied with Apply or Return,
never while typing. A server that is refused (not `https://`, a missing placeholder, no credit, a bad max zoom) shows
why, and nothing changes. Then the tile cache's size with Delete Cached Tiles, what a tile server sees, a link to this page,
and the ArcGIS API key. The map's offline note ("Map tiles are off (Settings › Map)") points there.

| Command | Params | Result |
|---|---|---|
| `map.showPins` | `{on?}` | Hide Pins off / on (toggles without `on`) → `{on}` (app only) |
| `map.showLocations` | `{on?}` | The saved locations list (navigator panel; the toolbar's first button folds it) → `{on}` (app only) |
| `map.navigatorWidth` | `{width}` | The navigator panel's width (dragging its edge, or Left / Right with the edge focused), kept within 180–420 points and saved in `ui.json`; the map keeps at least 240 → `{width}` (app only) |
| `map.toolbar` | `{item, on?}`: `style`, `tracklog`, `fit`, `zoom`, `pins` or `lock` | Shows or hides that toolbar item (toggles without `on`) → `{item, on, hidden}` (app only) |
| `map.hoverCard` | `{photo?, step?, close?}`: opens the hover card on the pin holding `photo` (it stays open without the pointer until closed or another pin is hovered), steps through the open card's photos (`step` wraps), or closes it → the map state (`hoverCard`, `hoverPhoto`) (app only) |
| `map.showAlbums` | `{on?}` | The navigator panel's Albums section, under the saved locations (toggles without `on`; saved in `ui.json`) → `{on}` (app only) |
| `map.settings` | — | Opens Settings ▸ Map (app only) |

`map.state` also reports `showPins`, `showLocations` and `navigatorWidth`. Long location and folder names are cut short with … in the panel and shown in full on hover. Widgets: `map:hidePins`, `map:navigator:toggle`, `map:navigator:resize`, `settings:mapSource:<id>`,
`settings:mapSource:custom`, `field:mapTemplate`, `field:mapAttribution`, `field:mapMaxZoom`, `button:mapCustomApply`,
`settings:mapError`, `settings:mapCacheSize`, `button:mapClearCache`, `link:mapDocs`.

## Tile sources and cache

The tiles are raster images in the Web Mercator projection (256 px, zoom 0–19). Where they come from is a
library preference (`prefs.json` → `mapSource`), set with the Map Style list at the bottom of the map or
the `map.tileSource` command:

| Source | Id | Tiles | Max zoom | Credit shown on the map |
|--------|----|-------|----------|-------------------------|
| OpenStreetMap (default) | `osm` | `https://tile.openstreetmap.org/{z}/{x}/{y}.png` | 19 | © OpenStreetMap contributors |
| OpenTopoMap | `opentopomap` | `https://tile.opentopomap.org/{z}/{x}/{y}.png` | 17 | Map data: © OpenStreetMap contributors, SRTM \| Map style: © OpenTopoMap (CC-BY-SA) |
| Offline | `offline` | none: a grey map, nothing is fetched and no tile service runs | 19 | — |
| Custom | your id | an `https://…/{z}/{x}/{y}…` template you give, with its credit | 0–24 | the credit you give (required) |

The credit of the source in use is always painted at the bottom right of the map, never behind a toggle.
A stored source is checked again when the library opens: one that is damaged or not `https://` falls back
to OpenStreetMap and the rest of `prefs.json` is kept. A custom source that points at OpenStreetMap's own
tile servers (`tile.openstreetmap.org`, whatever its id) is the OpenStreetMap source, with its credit and
zoom 19: another credit, or a higher zoom, is refused.

**Cache.** Tiles are cached on disk in the per-user cache folder: `~/Library/Caches/LightCraft/maptiles` on
macOS, `%LOCALAPPDATA%\LightCraft\Cache\maptiles` on Windows, `$XDG_CACHE_HOME/lightcraft/maptiles` (else
`~/.cache/lightcraft/maptiles`) elsewhere, `<exe dir>/LightCraftData/Cache/maptiles` in portable mode, or
`$LIGHTCRAFT_MAP_CACHE` when set. Each source has its own subfolder. Clearing and trimming the cache only
delete files named as LightCraft names its tiles (`<source>/<z>/<x>/<y>.tile`, with numeric `z`, `x` and
`y`, and their temporary files); point `$LIGHTCRAFT_MAP_CACHE` at a folder of its own. The cache follows the server's
`Cache-Control` / `Expires` headers (7 days when there are none), refreshes an expired tile with a
conditional request (`If-None-Match` / `If-Modified-Since`; a `304` only renews it) while still showing it,
writes atomically (a temporary file renamed into place), deletes and fetches again an entry that is
damaged, and stays under 500 MB by deleting the least recently used tiles. `map.cacheInfo` reports its size;
`map.clearCache` empties it.

On screen, up to 256 tile textures are kept (least recently used dropped first); a tile that is not
loaded yet is drawn from a loaded tile up to four zoom levels above it, else the map's grey shows.

## OpenStreetMap tile usage policy

LightCraft uses OpenStreetMap's tile server under its tile usage policy
(<https://operations.osmfoundation.org/policies/tiles/>, read 2026-11-14):

- **Only what is in view.** The tiles requested are those drawn plus at most one ring around them, at the
  zoom drawn. There is no prefetching, no "download area" and no offline download. When the view moves,
  queued requests that left it are dropped before they start, and the newest view's tiles nearest the
  centre go first. When no map is on screen for two frames, the queue is emptied.
- **Gently.** At most two requests at a time. After an error, a `429` or a `5xx` the host is left alone with
  exponential backoff (1 s doubling up to 5 min, at least its `Retry-After`), then asked one request at a
  time until it answers. A tile the server refuses (404, not an image) is not asked for again for 10 min.
- **Identified.** Every request carries `User-Agent: LightCraft/<version> (+https://github.com/storytold/lightcraft)`,
  and nothing about you. Requests never send `Cache-Control: no-cache` or `Pragma`.
- **Cached** as described above, honouring the server's headers.
- **Checked.** A response over 2 MiB, one that is not a PNG, JPEG or WebP image of at most 1024 px a side,
  or one that does not decode is an error for that tile, never a crash, and is not cached.
- **Visible.** While tiles are queued or loading, one "Loading map tiles" row is on the activity stack.

Sessions that a host has not put online (tests, the web build) never fetch tiles.

## Esri layers (your own ArcGIS key)

Two Esri map styles are offered once you give LightCraft your own ArcGIS Location Platform API key:
**Esri Streets** (`esri-streets`, Esri's `arcgis/streets` style) and **Esri Outdoor (topographic)**
(`esri-topo`, the `arcgis/outdoor` style). This is the "bring your own key" pattern of QGIS, darktable and
digiKam: LightCraft has no Esri account of its own, and your tile use counts against your key.

**Setting it up.** Create a free ArcGIS Location Platform account at <https://location.arcgis.com>, create an
API key with the static basemap tiles privilege (`premium:user:staticbasemaptiles`) and nothing else, and paste
it in Settings ▸ Map ▸ ArcGIS API key, then press Return or Apply (`map.setEsriKey {key}`; `""` removes it).
The key is checked for its shape only; nothing is sent until a map shows an Esri style. The Esri styles then
appear in the Map Style list at the bottom of the map.

**Without a key** the Esri styles are not in the Map Style list, `map.tileSource` refuses them with a message
saying a key is needed and where to get one, and nothing is fetched from Esri. A library saved with an Esri
style opens on OpenStreetMap with a one-line notice; `prefs.json` keeps the Esri choice, which comes back once
a key is set.

**The key is a secret.** It is kept in LightCraft's settings folder in `map-keys.json` (readable only by you
on macOS and Linux), never in the library, `prefs.json` or `ui.json`. It is not journaled, never logged, never
shown again after you apply it (Settings shows only whether one is set), and `map.tileSource`,
`map.providers` and `map.setEsriKey` report only `esriKeySet: true | false`. It is sent only to Esri's tile
server, as the `token` query parameter of tile and metadata requests. The tile cache is keyed by style and
tile (`maptiles/esri-streets/<z>/<x>/<y>.tile`), never by URL, so the key is in no file name or cache entry;
an error message that would quote a request URL has the key replaced by `[key]`.

**The service.** Tiles come from Esri's static basemap tiles service,
`https://static-map-tiles-api.arcgis.com/arcgis/rest/services/static-basemap-tiles-service/v1/arcgis/<style>/static/tile/{z}/{y}/{x}?token=<key>`
(read 2026-11-15: <https://developers.arcgis.com/rest/static-basemap-tiles/>,
<https://developers.arcgis.com/rest/static-basemap-tiles/arcgis-streets-tile-get/>). Its tiles are 512 px PNGs on
the same grid as a 256 px pyramid one level down ("zoom levels are 1 less"), so LightCraft fetches the 512 px
tile once and cuts the four 256 px tiles it holds out of it; at zoom 0 it scales the world tile down. The same
fetch queue as for OpenStreetMap applies (two requests at a time, backoff, cache with the server's
`Cache-Control`). The keyless `services.arcgisonline.com` / `server.arcgisonline.com` endpoints are not used:
Esri's terms summary (<https://www.esri.com/content/dam/arcgisonline/docs/tou_summary.pdf>, April 21, 2025)
allows them only with Esri software or an ArcGIS subscription.

**No imagery.** The static tiles service has no satellite imagery style (only `arcgis/imagery/labels`, a
labels overlay), and Esri's `arcgis/topographic` and `arcgis/imagery` styles exist only as vector styles, which
this renderer can't draw. Earlier builds of this branch offered World Imagery and World Topographic Map from the
keyless endpoints; a library saved with World Imagery opens on OpenStreetMap (its saved value can't be read
any more). Outdoor is Esri's raster topographic style.

**Credit.** While an Esri style is shown the map's credit is "Powered by Esri" followed by the style's data
credits, taken from the style's metadata (`…/arcgis/<style>/static?f=json`, its `copyrightText`), fetched once
per style with the key. The answer is checked: at most 64 KiB, JSON, one line of plain text of at most 400
characters, no markup. Until it arrives, or when it fails, the credit is the providers the service's
documentation lists: "Powered by Esri | Esri, TomTom, Garmin, FAO, NOAA, USGS, © OpenStreetMap contributors,
and the GIS User Community". The service's page says: "Applications that use this service must display both
basemap and data attribution."

**Terms: what was checked and what wasn't.** Read on 2026-11-15: the static tiles pages above (tile URL, 512
px PNG, zoom 0–22, `token` parameter, the privilege, "2 million free then $0.15 per 1,000 tiles", metadata
calls free) and <https://developers.arcgis.com/documentation/security-and-authentication/api-key-authentication/>
(API keys "are typically embedded directly into client applications", usage "is billed to the ArcGIS
subscription … associated with the developer's account who created the key"). Not verified, because the pages
were not readable: Esri's attribution guide (<https://developers.arcgis.com/documentation/esri-and-data-attribution/>
returned an empty page) and the ArcGIS Location Platform Agreement
(<https://www.esri.com/content/dam/esrisites/en-us/media/legal/platform/platform-legal.pdf>), so whether its
terms limit keeping tiles in a local cache is not confirmed. Your key, your account: read those terms before
use.

**Custom templates.** A custom tile source (`map.tileSource {urlTemplate, attribution}`) may carry your own
key in its URL, for any provider, on your own responsibility. It is stored as you typed it in `prefs.json`
(it is the source's URL), and it stays checked: `https://` only, `{z}`, `{x}` and `{y}` each once, at most
512 characters.

**Other keyless providers (checked, none added).** CARTO's free basemaps are for non-commercial use only;
OpenFreeMap serves vector tiles only, which this renderer can't draw. OpenStreetMap stays the default and
OpenTopoMap the other keyless choice.

## Privacy

The tile server sees which tiles you look at (so roughly which places), your IP address and the
User-Agent above. Nothing else leaves the machine: no photo, place name or coordinate is sent except as the
tile `z/x/y` in the URL. Reverse geocoding (place names from GPS) is offline (`metadata.reverseGeocode`,
GeoNames). Choose Offline to fetch nothing.

The map's search field sends nothing, while you type or after: places are looked up in the GeoNames files on the machine,
which are downloaded once. They are CC-BY 4.0 data (<https://www.geonames.org>): the credit "GeoNames (geonames.org),
CC-BY 4.0" is shown in the box that applies a place, and `map.search` and `map.applyPlace` return it as `attribution`.

## Commands

| Command | What it does |
|---------|--------------|
| `map.tileSource` | `{}` reports the source; `{id: "osm" \| "opentopomap" \| "esri-streets" \| "esri-topo" \| "offline"}`, `{offline: true \| false}`, or `{urlTemplate, attribution, maxZoom?, id?}` sets it (saved in `prefs.json`); the Esri styles need a key → `{…, esriKeySet}` |
| `map.setEsriKey` | `{key}`: sets your ArcGIS API key (`""` or null removes it); shape-checked only, never journaled or reported → `{esriKeySet, notice}` |
| `map.providers` | The sources offered now, with credit and max zoom |
| `map.cacheInfo` | `{bytes, tiles, capBytes, dir}` of the tile cache |
| `map.clearCache` | Deletes every cached tile |
| `map.state` | The view, the pins drawn (with how many of their photos are selected), counts, a pin move or a drop in progress (app only; see Map view) |
| `map.fit` | Fit the view to the photos with a position (app only) |
| `map.setView` | `{lat?, lon?, zoom?}`: centre and zoom; lat −90…90 (shown within ±85.05°), lon wrapped, zoom 0…24 shown within the source's own range (`zoom: 22` on OpenStreetMap shows 19); anything else is refused (app only) |
| `map.zoomIn` / `map.zoomOut` | One zoom level in / out (app only) |
| `map.search` | `{query, limit?, wait?}`: typed coordinates → `{coordinates: {lat, lon}}`; else the places whose name (or other spelling) starts with the query (then those with a later word that does), most populous or best known first, from the offline place names, or, with `map.placeSource {all: true}`, from `places.lcpoi` next to them → `{places: [{name, label, location, city, state, country, iso, lat, lon, kind, area}], attribution}`; at most 200 characters, no control characters; `wait: false` answers `{places: [], loading: true}` at once while the places file is still being read (ask again); nothing is sent anywhere |
| `map.buildPlaces` | `{input: folder, minPop?, aliases?}` → `{started, path}`: builds `places.lcpoi` in the background from the GeoNames dump unzipped in `input` (`allCountries.txt`, `admin1CodesASCII.txt`, `countryInfo.txt`); always written to the place names folder; cancellable in the activity list; `map.placeSource` reports `build` (idle, running, done, failed; done with `current: false` once another build replaced the file) |
| `map.placeSource` | `{all?: bool}` → `{all, notice, placesFile, placesFileBytes, build, attribution}`: which place names `map.search` and `metadata.reverseGeocode` use: `all: false` (default) the town list, `all: true` the places file `places.lcpoi` next to it; kept with the app settings (Settings ▸ Map ▸ Place names); with `all: true` and no places file the built-in sample of Canada answers `map.search` only (`sample: true`): `metadata.reverseGeocode` and `metadata.fillLocations` use the built file and the town list (the nearer town of the two; `source` / `sources` say which) and are an error when neither is there; with a damaged file `map.search` answers from the town list, those two refuse, and `notice` says why (found when something searches, not by this status; the choice stays) |
| `map.applyPlace` | `{ids?, place: {location?, city?, state?, country?, iso? or countryCode?, lat?, lon?, area?}, clearPlace?, overwrite?, dryRun?, preview?}`: writes one place `map.search` found (its place fields, country code and position) to the photos (`ids`, else the selection) in one undo step → `{changed, replaces, areaGps, gpsOwned, attribution}`; empty fields and a missing GPS position are filled; `overwrite: true` is the user's yes, needed to replace other text (with a position the address goes as a whole: a field the place lacks is cleared) or another position, and to give photos without GPS the centre of an area (`area: true`, a town); `clearPlace: true` first clears the photos' place fields and code (typed coordinates carry none); `dryRun` counts the photos it would replace something in (`replaces`) and those that would get an area's centre (`areaGps`), changes nothing and returns a `preview`: an apply given it is refused when the place, the photos, their metadata or the library changed since; `gpsOwned` counts the photos whose sidecar GPS is LightCraft's from now on; the country code is two letters; `lat`/`lon` come together, in range; refused with no photo or no field to write |
| `map.find` | `{query}`: centres the map on the first place `map.search` finds and shows the search pin; `""` removes the pin (app only) |
| `map.lockMarkers` | `{on?}`: Lock Markers on / off, toggles without `on` (app only) |
| `map.locationFilter` | `{mode?}`: the location filter (visible, tagged, untagged, none) and its counts (app only) |
| `photo.setGps` | `{ids?, lat, lon}`: sets the position of the photos (default: the selection), one undo step; lat −90…90, lon wrapped into −180…180; unknown ids are refused |
| `photo.removeGps` | `{ids?}`: removes the position of the photos (default: the selection), one undo step; unknown ids are refused; `photo.clearGps` is its older name |
| `map.copyCoordinates` | `{id?}`: keeps the photo's position (default: the active photo) for Paste Coordinates and copies it as text; refused for a photo without one (app only) |
| `map.pasteCoordinates` | `{ids?}`: gives the photos (default: the selection; with Lock Markers on, its photos without a position) the copied position, one undo step (app only) |

The tile core (Web Mercator maths, source checks, cache, fetch queue) and the pin clustering are ported
from PR #797, and the pin moves, Lock Markers, Remove GPS Coordinates and the sidecar GPS rule from PR #810,
both by Jason Baldwin.
