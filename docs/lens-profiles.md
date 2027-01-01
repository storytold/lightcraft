# Lens profiles from a lens database

Raws that carry no lens correction of their own (DNG `OpcodeList3`, or a camera correction a raw reader converts,
see [sony-lens-corrections.md](sony-lens-corrections.md) and [nikon-lens-corrections.md](nikon-lens-corrections.md)) are corrected from a **lens database in the lensfun
XML format**. The app does not ship any lens database: lensfun's data is licensed CC BY-SA 3.0 and is downloaded at
run time, never bundled and never committed. Adobe LCP profiles are never used.

## Setup: one click

1. Nothing is downloaded without the user's click. On the first launch the desktop app asks once: "Download lens
   profiles? LightCraft can correct distortion and vignetting for many lenses using the open lens database
   (lensfun, about N MB)", with **Download** and **Not Now** (N is the pinned files' sizes added up). Not Now (or
   Esc) downloads nothing and the app doesn't ask again; Settings ▸ General ▸ Lens profiles has **Download Lens
   Database** and a switch that turns the offer back on. The answer is kept with the app's settings (`ui.json`,
   `lensDatabase`: `ask` / `accepted` / `declined`; a value it can't read asks again), and
   `lensfun_download::fetch_on_start` is the one place that decides. After a yes, a start that finds the database
   missing or from an older pin downloads it again (an interrupted download resumes).
   Download fetches lensfun's `data/db` (56 XML files, about 5 MB) into the app's data folder
   (`<config dir>/lensfun`, beside the face and denoise models; see `crates/engine/src/config.rs`), with a row in
   the activity stack (its ✕ stops it). The files are pinned to one lensfun commit by name,
   size and SHA-256 (`crates/engine/src/lensfun_download.rs`); a file that differs is thrown away. A later build with
   a newer pin replaces them once. The files are staged in `<config dir>/lensfun.download`, `SOURCE.txt` (the commit
   and the licence) is written there last, and the staged folder then replaces the old one as a whole: until it is
   in place the previous complete database is used, and if the swap fails it is put back. The app's folder is read
   only when it has `SOURCE.txt`, and a folder whose pinned files are missing or cut short is downloaded again.
   The CLI (`render`, `merge`, `snapshot`) and the headless MCP server read this folder too, but never ask and never
   fetch on their own; `lens.downloadDatabase` fetches it on request from any of them.
2. By default the files come from lensfun's GitHub repository at the pinned commit. `LIGHTCRAFT_LENSFUN_URL` lists
   other places serving the same files (base URLs, tried first), e.g. a copy on LightCraft's own server.
3. `LIGHTCRAFT_LENSFUN_DIR` points at a database of your own instead (lensfun's `data/db`, or a Linux
   distribution's `/usr/share/lensfun/version_1/`); then the app doesn't offer the download, and that folder is read
   even after `lens.downloadDatabase` fetches the app's own copy.

**Looking up lens profiles** shows how many files LightCraft has checked and how many it plans to check.
To stop the lookup, use the × on its activity row. Reads already in progress can finish. LightCraft saves
results in batches, so the next time you open the library it can skip files already checked against the same
database. If you stop the lookup after a database update or an original is offline, LightCraft keeps the
existing correction. The desktop app retries unfinished replacements when you reopen the library with the
same database contents and lookup rules, even after you relocate a folder or relink an original. This
includes photos with a complete profile from the previous database and photos that named no lens.
If enabling lens corrections finishes the lookup for a photo and its same-file virtual copies, reopening
skips that work. A copy that still needs its database correction replaced keeps the lookup queued.
For a copy linked to a different file, use **Reload from Disk** on that copy.
Database replacements can change or remove automatic corrections without adding an undo step.
Stopping the lookup leaves saved changes in place.

The startup preference controls the offer to download the database. Turning it off still lets LightCraft
use an installed database.

When the database arrives (or changes), every library raw without a profile whose lens it knows is read again in the
background and gets its profile; a photo still as imported gets the correction switched on, as import would, and an
edited one keeps its settings. When a download replaced the database's files, the raws whose profile came from the
old database are read again too (they get the new profile, or lose one it no longer gives), and so are raws whose
file named no lens at import. A raw from a camera with a built-in lens that names no lens is read like one whose lens
the database knows, and so is one that names only its lens's specification when the profile of that built-in lens fits
it (issue #3855). Ticking **Enable Lens Corrections** on a photo without a profile looks it up again
too. A raw whose file was read against a database and gave no profile (a lens the database knows by name may still
have no profile for that file: a Nikon DSLR names only its lens's range, which needs a profile named exactly by it)
is remembered with that database's content hash, and isn't read again when a library opens until the database
changes or the way LightCraft finds lenses does (issue #3767). Those raws are also read again when the database
changes, when **Enable Lens Corrections** is ticked on one, or when its file changed or was replaced (Reload from
Disk, relinking, Find Missing Photos, Locate Folder, Convert to DNG).

When a library opens, LightCraft also checks automatic profiles that have only a warp or only shading if the
database has calibration data for both. It keeps the existing correction unless the file yields both. An offline
original is tried again when available. If a full read cannot complete the profile, LightCraft remembers that
result until the database or lookup rules change. This check leaves file corrections and hand-picked profiles alone.

The same sweep checks once whether a DNG with a database profile is a merged panorama (see
[What is applied](#what-is-applied)), even if that profile is complete. A merged one loses the database profile, or
takes the file's own correction if it has one; its develop settings stay. A single frame keeps its profile. A
successful result is remembered, whatever the database version, so later opens don't read the file for it again.
A check that cannot read the original whole keeps the profile and is tried again at a later open. When this check,
the lookup of a missing or partial profile, or a database replacement finds that the DNG is no longer the file the
catalog records, LightCraft remembers that and leaves the merge check to **Reload from Disk** or relinking; the check
itself keeps the profile.

Strong shading that these library-wide checks find is not saved while the library's format upgrade is deferred; it is
tried again after the upgrade.

For automation, `library.refreshLensProfiles` requires `all: true` to replace or remove an existing database
correction, even when the desktop app has an unfinished replacement for that photo; the exception is a merged
panorama that the merge check of a call without `ids` finds. A successful replacement
supersedes the older queued lookup, including when the command uses a different database.
Use `lens.downloadDatabase` to download and select the database and `lens.databaseStatus` to check its status.

A database profile is pinned to the photo: every render (fresh decode, cached preview, thumbnail, export) uses the
profile the catalog holds, never one a decode looked up in a newer database, and the profile is part of the render
and thumbnail cache keys, so a changed profile never shows an old cached render. A file's own correction comes from
the file as before.

The Optics panel says which profile is loaded: "Profile: from the file", "Profile: <lens> (lens database)", or
"No lens profile found for <lens>". For a merged panorama without a profile it says "Merged panorama. Skipping the
lens profile to avoid correcting the frames twice.", even with **Enable Lens Corrections** off. A profile is never
copied between photos: presets, Copy / Paste, Sync and Auto Sync carry Enable Lens Corrections and its amounts, and
each photo keeps the profile of its own lens
(`crates/engine/src/tests/lens_refresh.rs`).

Files are read once per folder and again after a download. Invalid files are skipped with a warning in the log.
Each read logs the folder, whether it is the download or `LIGHTCRAFT_LENSFUN_DIR`, and how many lenses and cameras
it holds; a folder that is missing or holds no lenses is logged as a warning (#2511). The app's own folder before a
download has finished is not read, and says so at info level, since that is the state before the first download.

## What is applied

The lens is identified from EXIF: camera make / model (for the mount and crop factor; the 35 mm equivalent focal
length is used when the camera isn't listed or its crop factor is unknown) and the lens model string. Lens names match on their words; every
number (focal lengths, apertures) in the database name must appear in the EXIF name, and the lens maker must agree
when the file names one.

A panorama merged in Lightroom (`aux:IsMergedPanorama` is true in the XMP embedded in the file; a sidecar's flag
does not count here) gets no database profile: its source frames were corrected before they were stitched (#7059).
A correction in the file itself and a profile chosen by hand still apply. A DNG panorama that got a database profile
earlier loses it when the desktop app opens the library with a lens database installed and can read the unchanged
original (the one-time merge check above); `library.refreshLensProfiles` without `ids` runs the same check. A
successful Reload from Disk, `library.refreshLensProfiles` with `all: true` and the lookup after a database download
remove it too. A render that reads the file again removes nothing: it keeps using the profile the catalog holds.

Some cameras record no lens model at all, only the lens specification: Nikon DSLRs write the lens's focal range and
maximum apertures in their maker note (tag `0x0084`) and no Exif `LensModel`, whatever lens is mounted. For such a
file the lens is looked up by a name built from the specification, `24-70mm f/2.8` (`18-55mm f/3.5-5.6`,
`85mm f/1.8`), and a profile is used only when one of its names is exactly that (ignoring case and punctuation).
The specification fits every maker's lens with that range (a Nikkor, a Sigma, a Tamron), so neither a partial match
nor a name with a maker in it ("Samyang 85mm f/1.4" for "85mm f/1.4") is taken; a database that should correct such
files names its profile that way, e.g. a lensfun entry with an extra `<model>24-70mm f/2.8</model>` for the one
24-70 f/2.8 the photographer owns. lensfun's own database has no such names, so it doesn't correct these files.

A fixed-lens camera's file may name no lens (a Canon PowerShot G7 X CR2, a Sony RX100 II ARW). Its lens can't be
changed, and lensfun files the lens's profile under the camera's own mount (`canonG7X`), so such a file gets its
camera's built-in lens. [Lensfun reserves lowercase initial mount names for fixed-lens cameras](https://lensfun.github.io/manual/latest/el_mount.html);
a body's mount starts with a capital (`Canon EF`), and any lens of the mount could have been on it, so its file gets
none. Without a lens specification, or with one that has an unknown value (an aperture of 0, which EXIF writes when it
doesn't know), exactly one profile with the camera's case-sensitive mount is accepted. With one,
the specification's focal range picks among the mount's profiles (the lens alone, the lens with a converter); a profile
named by focal length (`18-46mm f/3.5-6.4`) must name the same specification. Missing, uppercase, mismatching or
ambiguous mounts get no profile. This identifies an available correction, not evidence that the camera JPEG uses it:
calibration still requires the independent geometry gates described in
[Camera preview colour](camera-preview-colour.md).

| Correction | Models | Interpolated over |
|---|---|---|
| Distortion | `poly3`, `poly5`, `ptlens` | focal length |
| Lateral CA (TCA) | `linear`, `poly3` | focal length |
| Vignetting | `pa` | focal length, aperture (in stops), focus distance (nearest calibrated, by 1/d; infinity when unknown) |

Fisheye and other non-rectilinear lenses get no distortion correction. For rectilinear lenses, LightCraft fits the
distortion and lateral CA as a DNG `WarpRectilinear` polynomial. A fit that misses the error limit gets a second
fit weighted toward its largest displacements. The accepted warp must stay within 0.001 of the half diagonal, or
for a strong distortion within a twentieth of the displacement it removes and never more than 0.002; it must preserve
radial order.

Vignetting normally uses a DNG `FixVignetteRadial` gain polynomial. When that fit misses the 1% tolerance, the CPU
and GPU can evaluate the calibrated attenuation directly, with the same 20× gain ceiling. This keeps distortion
and shading available at 24 mm on the Canon RF 24–240mm F4–6.3 IS USM. Both forms use **Enable Profile
Corrections**, its amount controls, the geometry stage, orientation handling and rendered DNG export.

A raw whose look is fitted to its own camera JPEG (Sony, Nikon, Pentax, Olympus and others without a colour
matrix, and a DNG whose tone is fitted to its preview, [camera-preview-colour.md](camera-preview-colour.md)) has that fit made on the sensor with only the
share of a profile's vignetting correction its camera JPEG shows, measured per photo: the profile describes the
lens, not what the camera did to its JPEG relative to the raw (a Sony JPEG with shading compensation Auto can show
none of it). With an accepted CR3 lens warp, the fit follows the JPEG framing and warp back to the sensor
position for each gain. It keeps the whole correction when the share cannot be measured, for example when too few
usable pixels remain or the warp's source positions are unavailable. The render still applies the profile at the Vignetting amount.

A distortion that stretches the frame past its edges (pincushion, or a wave that turns outward toward the corners)
is zoomed in until the corrected photo fills the frame again, as the cameras' own corrections are, instead of
leaving an empty border for the crop to cut off (#3547). The zoom is the frame-filling zoom of the Sony in-file
correction, zoom in only (`lightcraft_geom::fill_zoom_in`), the largest one any of the three planes needs, so a red or
blue plane with TCA stays inside the photo too: red and blue keep their TCA scale to green, and vignetting is unchanged. A distortion whose frame already reads inside the photo (barrel) is not zoomed, and the
Distortion amount scales the zoom with the rest of the warp. A photo keeps the profile stored when it was looked up:
one looked up before this change keeps its border until Reload from Disk (or `library.refreshLensProfiles` with
`all: true`) looks it up again.

Normalisation follows lensfun's documentation: distortion and TCA radii are 1 at half the shorter side of the
calibration frame (its `cropfactor` and `aspect-ratio`), vignetting radii 1 at its corner; the optical centre is
the image centre (lensfun's `<center>` offsets are not read). Missing or invalid crop factors remain unknown;
only finite values from 0.05 through 20 are accepted. A calibration inherits the lens's crop factor only when its
`cropfactor` attribute is omitted; an explicit invalid override remains unknown. Profiles with an unknown
calibration crop factor are not applied. An explicit crop factor of 1 still means full frame.
On exact lookup-score ties, matching by the file's lens name prefers a known calibration crop; a higher match score
still wins even when its crop is unknown. Without a lens name, the built-in lens lookup takes no profile on a tie, even
when only one of the tied profiles has a known crop.

## Choosing a profile by hand

When the file names no lens, or names it in a way the database doesn't recognise (an old or adapted lens), choose the
profile yourself: with **Enable Lens Corrections** ticked, Optics ▸ **Lens Profile** lists the database's lenses for the
camera's mount and for the mounts the database lists as fitting it (EF lenses on an EF-S body, adapted M42 lenses;
every lens when the database doesn't know the camera); type part of a name to narrow the list, and click the lens or
reach it with the arrow keys and press Enter (issue #1049). Esc closes the list without a choice. The arrow keys and the
wheel on the closed field don't step through the lenses: each step would change the photo. The list is in name order;
Settings ▸ General ▸ Lens profiles ▸ **Lens list order** can sort it by lens maker, then shortest focal length, then
name, which lists a maker's older and newer names for one family close together. `lens.profiles {id?, order?}` lists the same
names (`order` is `name` or `maker`) and `photo.chooseLensProfile {ids?, lens}` applies one to the selected raws.

The profile is read for each photo's own focal length and aperture (a photo that records no focal length can take a
prime, not a zoom), and the photo's **Lens** field takes the profile's name, so the Optics panel ("Profile: … (chosen)"),
the Lens column and the Lens filter say which lens it is. A chosen profile is kept when the file is read again (Reload
from Disk) or the database is looked up again, and it is used even over the file's own correction. Choosing is one undo
step. It isn't written to XMP yet. A photo and its virtual copies that share its file share the choice: choosing on any
of them gives it to all.

The camera look (the tone and colour fitted to the camera's JPEG) is fitted with the chosen profile, as with one the
database found, so its vignetting isn't counted twice. A file with its own correction keeps that one for the fit, as it
is what the camera's JPEG shows. The colour written into a DNG (Photo Merge, Export as DNG, Convert or Copy as DNG)
and a camera profile made from raws still line the raw up with its JPEG by the profile found automatically.

Only Undo takes a choice back: there is no entry yet that returns the photo to automatic matching or to its file's own
correction, and the lens name the file recorded is replaced by the profile's (Reload from Disk doesn't restore it).
Choosing another profile replaces the first.

## Limits

- Only raws: rendered images (JPEG, HEIF, TIFF) are often already corrected in camera.
- The focus distance is not read from maker notes yet: vignetting uses the farthest calibrated distance.
- A profile can be chosen by hand (above), but there is no picker for the camera or for an own calibration yet;
  otherwise matching is automatic and the file's own correction wins.
- Automated tests use synthetic profiles and grids. Historical validation of the fixed-mount fallback and its use for colour correspondences covered five private G7 X II photographs; it was not rerun on the subsequently synchronized source and does not establish geometric accuracy across other cameras or profiles.
