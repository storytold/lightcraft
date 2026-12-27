---
title: Network photos are missing after logging back in to KDE
description: Reconnect missing originals through a permanent mount of the same network share.
verified: 0.22.0
---

## Symptoms

Photos imported from a network share are missing after you log back in to KDE.

1. Select a missing photo and open the **Info** panel.
2. Look at **File Path**. If it starts with `/run/user/` and contains a folder named `kio-fuse-…`, reconnect the photos through a permanent mount of the share.

## Fix

1. Open the same share at a mount point that stays the same after login, such as `/mnt/nas`. If you only access the share through the KDE file picker, ask the person who manages your Linux setup to mount it at a permanent path first. Check that you can open one of the missing originals there.
2. For each missing photo, check **File Path** in the **Info** panel. Use its folder and filename to identify the original on the stable mount. If you cannot distinguish it from another file, leave that photo missing.
3. Right-click a photo whose original you have identified, choose **Locate Missing File…**, and select that file. Open the photo to verify the result. Use the stable mount for future imports from this share.

**Reconnecting a whole folder.** The automatic finder considers every missing photo in the library, including photos from other offline drives. A single candidate with the same filename and size can be assigned even if its contents differ. If filenames could collide, or you are unsure, use the individual steps above.

When you know the files in the folder uniquely identify their missing originals across the library, choose **File** → **Find Missing Photos…** and select that folder on the stable mount. Verify the relinked photos. If LightCraft says that part of the folder couldn't be searched, it relinks only the files whose contents it can confirm. For anything still missing or reported as ambiguous, use the individual steps above.

## Why this happens

KDE can give LightCraft a temporary path when you select a network share in the file picker. That path can change between sessions while the originals stay on the server. LightCraft keeps the path it received at import.

## Still stuck?

[Report the problem on the LightCraft issue tracker](https://github.com/storytold/lightcraft/issues). Include the number of photos still missing and whether you can open an original from the stable mount.
