---
title: Use a camera ICC profile for raw photos
description: Import an ICC profile made for your camera and develop raw photos with it, and why sRGB or Adobe RGB profiles are not camera profiles.
order: 35
---

Choose **File** > **Import Profiles & Presets…** and pick your camera's `.icc` or `.icm` profile. It appears in the **Profile** menu of the Edit panel, under **Camera Profiles**, next to any `.dcp` profiles you imported.

## Steps

1. Choose **File** > **Import Profiles & Presets…**, or drop the `.icc` file on the window.
2. Open a raw photo in Edit.
3. Open the **Profile** menu and choose the profile under **Camera Profiles**.

The photo is decoded again with the profile. White balance stays as it was: the profile changes how the camera's colours are read, not what counts as white. **Temp** and **Tint** keep your camera's scale, so the **White Balance Selector** (W) and the white balance presets work as they do without the profile. A temperature you set before choosing the profile still names the same white, but the picture can look slightly different: the profile reads the camera's colours its own way.

## Which profiles work

LightCraft uses a camera ICC profile that:

- is an input profile (made for a camera or scanner),
- is a matrix profile with linear curves (no lookup tables),
- was made from a linear, white-balanced photo of a colour chart that was not converted to a colour space.

In ArgyllCMS, `colprof -am` makes this kind of profile. Profiles with lookup tables, or with gamma curves, are refused with the reason.

## sRGB and Adobe RGB are not camera profiles

sRGB, Adobe RGB, Display P3 and ProPhoto RGB describe finished images, not a camera's sensor. LightCraft refuses them as camera profiles. To use them:

- choose one as the **Color space** when you export,
- choose your monitor's profile in **Settings** > **Display**.

LightCraft edits in a wider space than all of these, so nothing is lost before export.
