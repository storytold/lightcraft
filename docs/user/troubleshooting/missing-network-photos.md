---
title: Network photos are missing after logging back in to KDE
description: Reconnect missing originals through a permanent mount of the same network share.
verified: 0.22.0
---

## Symptoms

Photos imported from a network share are missing after you log back in to KDE. If the original path starts with `/run/user/` and contains a folder named `kio-fuse-…`, reconnect the photos through a permanent mount of the share.

## Fix

1. Open the same share through a stable mount such as `/mnt/nas`. Check that you can open one of the missing originals there.
2. In LightCraft, choose **File** → **Find Missing Photos…**.
3. Select the folder on the stable mount that contains the missing originals. Choosing the closest matching folder limits how much LightCraft needs to search.
4. Open a relinked photo to check the result. Use the stable mount when importing more photos from this share.

## Why this happens

KDE can give LightCraft a temporary path when you select a network share in the file picker. That path can change between sessions while the originals stay on the server. LightCraft keeps the path it received at import.

## Still stuck?

See [Get help with a problem](get-help.md).
