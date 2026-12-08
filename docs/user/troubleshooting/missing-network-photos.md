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
2. In LightCraft, choose **File** → **Find Missing Photos…**.
3. Select the folder on the stable mount that contains the missing originals. Choosing the closest matching folder limits how much LightCraft needs to search.
4. For each photo still missing, including ambiguous matches, check its original **File Path** and identify the corresponding original on the stable mount. If you cannot distinguish it from another candidate, leave that photo missing. Once you have identified the original, right-click the photo, choose **Locate Missing File…**, and select that file.
5. Open a relinked photo to check the result. Use the stable mount when importing more photos from this share.

## Why this happens

KDE can give LightCraft a temporary path when you select a network share in the file picker. That path can change between sessions while the originals stay on the server. LightCraft keeps the path it received at import.

## Still stuck?

[Report the problem on the LightCraft issue tracker](https://github.com/storytold/lightcraft/issues). Include the number of photos still missing and whether you can open an original from the stable mount.
