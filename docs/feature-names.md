# Feature naming

LightCraft uses **Perspective Correction**, **Guided Perspective**, and **Perspective Guides** for its own geometry controls. The section includes Off, Auto, Guided, Level, Vertical and Full modes, so its name does not imply every mode is automatic.

The previous Upright terminology is a naming-review candidate, not a verified finding about trademark registration. These descriptive names are chosen to distinguish LightCraft's own implementation.

## Compatibility boundary

The `geometry.upright`, `geometry.guides` and `tool.guidedUpright` commands, saved tool keys, Rust enum variants and serialized settings remain stable. XMP `crs:PerspectiveUpright` and `UprightTransform_*` mappings and Lightroom import messages still describe the external format accurately. No rendering, import or export logic changes.

All 17 shipped non-English catalogs contain the new labels. The normal CI, perspective-mode tests and a visual panel/tool check remain required before this draft is marked ready.

## Regression coverage

The standard-library-only `display_names` integration tests scan production Rust string literals for the retired display names and preserve explicit compatibility exceptions. They also test identifier, comment and raw-string handling. These focused checks do not replace application or visual testing.

## Measured camera looks

The looks measured from a camera's own picture styles have plain descriptive names: Standard, Vivid, Soft, Muted, Portrait Hi, Portrait, Cinema, Negative and Bleach Bypass for the Fujifilm X-T4. The names Fujifilm gives its film simulations appear only in each look's description, shown as a tooltip, where they say what was measured; every description also says the look isn't made or endorsed by Fujifilm.

The Fujifilm X-T5's fitted looks use the same names for the same film simulations, plus **Natural** and **Nostalgic** for the two the X-T4 doesn't have (REALA ACE and NOSTALGIC Neg.).

The profile ids (`look:x-t4/velvia` and so on) are saved in catalogs, presets and sidecars and stay stable. "Vivid" and "Portrait" are also built-in profiles, so wherever a look stands apart from its group (the applied profile, favourites and recent ones) the app adds its camera: "Vivid (X-T4)".

Checked on 22 December 2026 against other camera makers' own names for their colour modes, which use the same words descriptively: Standard, Vivid and Portrait (Nikon Picture Controls, Sigma colour modes), Muted (OM System picture modes, Pentax Custom Images), Cinema (Sigma) and Bleach Bypass (Pentax). Negative was found only as Ricoh's "Negative Film" and Soft only as its "Soft Monotone". Natural and Nostalgic were checked the same way on 27 December 2026: Natural is a mode in Panasonic Photo Styles, Pentax Custom Images and Olympus picture modes, and Canon has used Nostalgic for a faded-colour effect and Nostalgia for a Picture Style. Trademark registers haven't been searched.

## Import backup copy

The import dialog's option to copy each imported file to a second folder is labelled **Backup to**, and its parameter is `backup`. Both are ordinary descriptive words for what the option does: it keeps a backup copy. The label does not use another photo library's name for its version of this option. Checked 2026-11-27 against the naming standard's names list; no trademark search was run, since the label is plain descriptive wording.

## Glow

Effects > Glow is labelled **Glow**, with the styles **Bloom**, **Diffusion**, **Halation**, **Motion** and **Streak** and the sliders **Glow** (its amount), **Range**, **Spread**, **Warmth**, **Direction** and **Softness**. Each is an ordinary descriptive or optics word for what it does: bloom, diffusion and halation are the light-scattering effects of lenses, diffusion filters and film; motion and streak describe the shape of the trail. None is on the naming standard's names list. Checked 2026-12-10 against that list only; no trademark register search was run, since the labels are plain descriptive wording. The setting keys (`effects.glow.*`) and stored style values stay stable if a label changes.

## Temp slider scale

The setting that spreads the Kelvin Temp slider is labelled **Temp slider scale**, with the choices **Standard**, **Logarithmic** and **Even in mireds**. Each is an ordinary descriptive word for how the track is spread. The stored value of Standard stays `lightroom`: an internal name, not shown. No trademark search was run, since the labels are plain descriptive wording.

## Scope colour spaces

The scopes' colour space choice (#5362) labels its spaces **sRGB**, **Display P3**, **Adobe RGB (1998) compatible** and **Rec. 2020**, the labels the export dialog's colour spaces already use; a scope's header names the space shortly as **Adobe RGB (1998)**, never the bare "Adobe RGB". These are names of colour spaces we render into, not names of our feature: `standards/naming.md` lists Adobe RGB (1998) as a compatibility name that may stay, and Display P3 and Rec. 2020 are the interchange names of those spaces (ICC profiles, CSS `display-p3`, ITU-R BT.2020). The feature itself is called **Color Space**, plain descriptive wording. Checked 2026-12-12 against the naming standard's rules and names list; no trademark search was run, since no new feature name is introduced.

## Photo Server import

The feature for browsing and importing a self-hosted photo library is labelled **Photo Server** (for example, **Import from Photo Server**). Those are ordinary descriptive words for a server that supplies photos, not the name of the compatible server product.

The `immich.*` command ids, `file.importImmich`, stored server settings and Rust types keep their stable names. Descriptions may name Immich to explain compatibility, API-key setup, connection results and the source of an imported photo; those statements describe the external server, not LightCraft's feature name. Keyboard Shortcuts keeps the former label **Import from Immich…** as a non-displayed search alias, so searching for the old name still finds the command.

Checked 2026-12-10 against the naming rules above. No trademark-register search was completed for this label; the name is recorded here as the feature's descriptive wording, not as a clearance finding.

## Find Film Defects

The finder for dust, hairs and scratches on film scans (#5911) is labelled **Find Film Defects** in the Remove panel, with a **Sensitivity** slider, and its command is `spot.findFilmDefects`. "Film defects" is the plain description of what it finds; no other product's name for this kind of feature is used. Checked 2026-12-16 against the naming standard's rules and names list; no trademark search was run, since the label is plain descriptive wording.

## Crop to Frame

The Convert Negative panel's button that crops a film scan to its exposed frame is labelled **Crop to Frame**, and its command is `crop.toFilmFrame`. Both are plain descriptive words for what it does: it crops to the frame of the film. They do not use another product's name for a similar function. Checked 2026-12-16 against the naming standard's rules and names list; no trademark search was run, since no product name is used.

The Crop to Frame choices are labelled **Film format** (Auto, 35 mm, Half frame, Panoramic, 6×4.5, 6×6, 6×7, 6×8, 6×9) and **Method** (Auto, Film holder, Picture), with the command parameters `format` and `method`. The format labels are the film sizes (35 mm and 120 film, frame dimensions in centimeters) and the methods say what the detector reads: the holder around the film, or the picture. No other company's feature or product name is used. Checked 2026-12-16 against the naming standard's rules and names list; no trademark search was run, since no product name is used.

## Convert Negative toning controls

The Convert Negative panel's Advanced controls for the film model are labelled **Border**, **Color Separation**, **Highlight Hue**, **Highlight Amount**, **Highlight Reach**, **Shadow Hue**, **Shadow Amount**, **Shadow Reach**, **Mid-tone Hue**, **Mid-tone Amount**, **Highlight Roll-off** and **Shadow Roll-off** (under the small headings Highlight Tint, Shadow Tint and Mid-tone Tint). They are plain descriptive words for what each control does to the film model (the measurement border, the colour separation before the tone curve, the colour of the toning, how far it reaches, the roll-off into white and black). Checked 2026-12-16 against the naming standard's rules; no trademark search was run, since no product name is used.

## Import templates

The import review's saved sets of choices are labelled **Import template**, with a **Template name** field and the buttons **Save Template** and **Delete Template**. They are plain descriptive words for what the row does, beside the review's existing folder template. No other product's feature name is used. Checked 2026-12-30 against the naming standard's rules and names list; no trademark search was run, since the labels are plain descriptive wording.

## Film fields

The three metadata fields for scanned film (#5897) are labelled **Film stock**, **Film camera** and **Film lens**, in an Info panel group labelled **Film**, with a **Film stock from library** (and camera, lens) menu under each field. The stored ids are `filmStock`, `filmCamera` and `filmLens`, and the XMP properties `lc:filmStock`, `lc:filmCamera` and `lc:filmLens`. Each label is the plain word for what the field records. Checked 2026-12-16 against the naming standard's rules and names list; no trademark search was run, since no product or feature name is used. The export option that writes the film camera and lens as the file's camera and lens is labelled **Film camera and lens in Exif** (`filmCameraAsExif`); Exif is the name of the metadata standard the fields belong to, not a product name.

## Measure Selection as a Roll and Negative Measurement

The button that measures several selected scans of film negatives together (#5780) is labelled **Measure Selection as a Roll**, and the settings group that holds a scan's measurement in the copy, paste, sync and preset checklists is **Negative Measurement** (its partner is **Convert Negative**). Both are plain descriptive words for what they do: a roll is a roll of film, and the measurement is the scan's measurement. They use no other product's feature name. Checked 2026-12-16 against the naming standard's rules; no trademark search was run, since no product name is used.

## Balanced Color

The optional XMP example uses **Balanced Color** to describe a look that reduces saturation and lifts vibrance.
[VSCO](https://vsco.co/vsco-education/journal/film-x-agfa-ultra-100), [Mastin Labs](https://mastinlabs.com/collections/lightroom-presets/products/fuji-pushed-lightroom)
and [Skylum](https://marketplace.skylum.com/products/primary-colors) use the words descriptively in photography.
[Topaz's Balance Color](https://docs.topazlabs.com/photo-ai/enhancements/balance-color) has a similar name and addresses colour casts.
This example leaves white balance alone.

On 2026-12-30 I checked the spaced and unspaced spellings of Balanced Color and Balanced Colour in
[USPTO](https://tmsearch.uspto.gov/), [TMview](https://www.tmdn.org/tmview/) and [WIPO](https://branddb.wipo.int/).
WIPO returned six exact matches for Balanced Color in Indonesia in Nice classes 29, 30 and 32 (food and drinks).
I found no matching photography software mark in these searches or on [Adobe's list](https://www.adobe.com/legal/permissions/trademarks.html).
The name describes the sample file only. This check does not establish legal clearance.
