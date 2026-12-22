# Camera profile folders

LightCraft can develop raws with camera profiles (`.dcp` files) that lie in folders you choose. It reads them where
they are: nothing is copied into a library, and LightCraft ships no profile of its own.

- **Where it looks.** The per-user `Camera Profiles` folder in the config folder, the folders added in Settings ▸
  Profiles ▸ Camera profile folders (Add Folder…), and the folders listed in `LIGHTCRAFT_DCP_DIRS` (separated like `PATH`).
  Nothing else is searched.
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
- **Cost.** The folders are scanned on a worker thread; an index of each file's name and camera, saved in the config
  folder, makes the next start read only the files that changed.
