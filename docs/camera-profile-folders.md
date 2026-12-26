# Camera profile folders

LightCraft can develop raws with camera profiles (`.dcp` files) that lie in folders you choose. It reads them where
they are: nothing is copied into a library, and LightCraft ships no profile of its own.

- **Where it looks.** The per-user `Camera Profiles` folder in the config folder, the folders added in Settings ▸
  Profiles ▸ Camera profile folders (Add Folder…), and the folders listed in `LIGHTCRAFT_DCP_DIRS` (separated like `PATH`).
  Nothing else is searched: a link in one of these folders that leads out of it is not followed, and the profiles of a
  folder you remove are no longer used from that moment.
- **Choosing one.** The Edit panel's Profile dropdown lists them under Camera Profiles ▸ maker ▸ camera, beside the
  imported camera profiles, with the raw's own camera (the `UniqueCameraModel` of the file) first. The profile browser
  and the `profiles.menu {id}` answer put the profiles made for that photo's camera in a group of their own, "Camera
  Profile Folders". A raw with no camera profile chosen (on Color, or on a look such as Vivid or an imported creative
  profile, which then applies on top) uses the profile of its camera whose name is the one set in Settings ▸ Profiles
  (a DNG keeps its own colour model). Turn that off with Automatic.
- **Commands.** `profiles.cameraFolders` lists the folders and what they hold, `profiles.setCameraFolders` sets them,
  `profiles.rescanCameraFolders` reads them again, `profiles.setDefaultCameraProfile` and
  `profiles.setAutomaticCameraProfile` set the default name and the automatic choice. `profiles.camera` lists the
  imported camera profiles only; `profiles.cameraFolders {camera?}` adds, for a camera, its profiles in the folders and
  the default one. `lightcraft-cli render --profile-folders` develops with the folders of the machine it runs on.
- **Which photos.** A profile is used only for photos of the camera it names, also when a sidecar or a preset names it: a
  photo of another camera develops with its camera's own colour.
- **Several windows.** The choices are saved in the config folder, shared by every LightCraft session. A save changes only
  what you changed: what another session saved meanwhile stays, and this session takes it over. A session that continues
  without saving (its library could not be opened) uses the profiles and writes nothing.
- **Cost.** A folder that stops answering (a network share that went away) holds a photo up for two seconds at most; photos
  then develop without its profiles until it answers again. The folders are scanned on a worker thread; an index of each file's name and camera, saved in the config
  folder, makes the next start read only the files that changed.
  Files that are not a profile, and folders that could not be listed, are counted as unreadable in Settings and in
  `profiles.cameraFolders`.
