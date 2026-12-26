# Fill locations from GPS

In **Info**, use **Fill Location** for the selection or **Fill view** for every eligible photo
in the current main view. The view can be the library, an album or a Local folder. Folder
subfolders, search and filters are respected. There is no need to select every photo.

The first lookup needs **Photo → Download Place Names (GeoNames)**. Once downloaded, lookups
run offline. Images and GPS coordinates are not uploaded.

Fill view snapshots the visible photos when clicked, skips photos without valid GPS, and fills
only missing City, State / Province, Country and ISO country code values. Existing text is kept, and a country code
is added only beside an empty Country or the Country found (never one that could contradict it). An empty Country stays
empty beside a kept code of another country. The shared activity
stack shows progress and Cancel. Cancel before completion leaves metadata unchanged. The completed
batch is one undo step. Changing GPS or editing fields during a lookup cannot apply stale values.

Values are saved in the catalog, including for photos browsed in Local, and survive reopening.
**All Metadata → Catalog · saved values** shows them separately from EXIF and XMP read from disk.
Writing metadata to disk remains controlled by LightCraft’s existing XMP settings / explicit write
commands (**Photo → Save Metadata to File**, or **File → Automatically Write Changes into XMP**). Filling locations does not rewrite original image files.

The GeoNames city list provides a nearby populated place, not an address or administrative boundary
lookup. The nearest city may be approximate, especially in rural or border areas. Precise Location
(street, neighbourhood or landmark) is left blank because this dataset does not provide it.

Automation clients use `metadata.fillLocations` (optional `ids`, otherwise the current view),
`metadata.pumpLocations` and `metadata.applyLocations`. `metadata.pumpLocations` runs the next bounded
batch of lookups, changes no photo and is not journaled; it answers `ready` once every lookup is done.
`metadata.applyLocations` saves the places as one undo step (finishing any lookups still to do) and is
the step recorded in the command journal. `metadata.fillLocations` answers a `job` number: pass it to
`metadata.applyLocations` so the save cannot take a later Fill view, and read `last` from
`metadata.pumpLocations` to learn how a job ended when the desktop saved or dropped it first; for a saved job its
`saved` says whether the library has the save as of that call. A `job` that is not such a number is refused. A
field that was empty at the start, typed and then cleared stays cleared, whether or not a pump ran in between. The desktop pumps the job automatically and saves
it when it is ready; it is listed/cancellable through the existing `activity.list` / `activity.cancel` commands.
