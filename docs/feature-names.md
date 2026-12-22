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

The profile ids (`look:x-t4/velvia` and so on) are saved in catalogs, presets and sidecars and stay stable. "Vivid" and "Portrait" are also built-in profiles, so wherever a look stands apart from its group (the applied profile, favourites and recent ones) the app adds its camera: "Vivid (X-T4)".

Checked on 22 December 2026 against other camera makers' own names for their colour modes, which use the same words descriptively: Standard, Vivid and Portrait (Nikon Picture Controls, Sigma colour modes), Muted (OM System picture modes, Pentax Custom Images), Cinema (Sigma) and Bleach Bypass (Pentax). Negative was found only as Ricoh's "Negative Film" and Soft only as its "Soft Monotone". Trademark registers haven't been searched.
