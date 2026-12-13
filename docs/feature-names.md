# Feature naming

LightCraft uses **Perspective Correction**, **Guided Perspective**, and **Perspective Guides** for its own geometry controls. The section includes Off, Auto, Guided, Level, Vertical and Full modes, so its name does not imply every mode is automatic.

The previous Upright terminology is a naming-review candidate, not a verified finding about trademark registration. These descriptive names are chosen to distinguish LightCraft's own implementation.

## Compatibility boundary

The `geometry.upright`, `geometry.guides` and `tool.guidedUpright` commands, saved tool keys, Rust enum variants and serialized settings remain stable. XMP `crs:PerspectiveUpright` and `UprightTransform_*` mappings and Lightroom import messages still describe the external format accurately. No rendering, import or export logic changes.

All 17 shipped non-English catalogs contain the new labels. The normal CI, perspective-mode tests and a visual panel/tool check remain required before this draft is marked ready.

## Regression coverage

The standard-library-only `display_names` integration tests scan production Rust string literals for the retired display names and preserve explicit compatibility exceptions. They also test identifier, comment and raw-string handling. These focused checks do not replace application or visual testing.

## Import backup copy

The import dialog's option to copy each imported file to a second folder is labelled **Backup to**, and its parameter is `backup`. Both are ordinary descriptive words for what the option does: it keeps a backup copy. The label does not use another photo library's name for its version of this option. Checked 2026-11-27 against the naming standard's names list; no trademark search was run, since the label is plain descriptive wording.

## Scope colour spaces

The scopes' colour space choice (#5362) labels its spaces **sRGB**, **Display P3**, **Adobe RGB (1998) compatible** and **Rec. 2020**, the labels the export dialog's colour spaces already use; a scope's header names the space shortly as **Adobe RGB (1998)**, never the bare "Adobe RGB". These are names of colour spaces we render into, not names of our feature: `standards/naming.md` lists Adobe RGB (1998) as a compatibility name that may stay, and Display P3 and Rec. 2020 are the interchange names of those spaces (ICC profiles, CSS `display-p3`, ITU-R BT.2020). The feature itself is called **Color Space**, plain descriptive wording. Checked 2026-12-12 against the naming standard's rules and names list; no trademark search was run, since no new feature name is introduced.

## Frame from Photo Movie

The Photo menu's **Frame from Photo Movie…** (command `dialog.liveFrame`, engine commands `live.info`, `live.frame` and `live.saveKeyFrame`) picks one frame out of the short movie a phone records beside a photo and saves it as a new photo. Its labels describe what it does in ordinary words: a photo, its movie, a frame. They do not use Apple's name for the phone feature. "iPhone Live Photo" appears only as a factual compatibility statement in the command's description for agents (rule 3 of the naming standard), never in a label, menu, dialog or button. The command ids keep `live` because ids are outside the naming rule's scope. Checked 2026-12-13 against the naming standard's table only; no trademark register search was run, so the standard's rule 4 check on the labels is still open for a maintainer.
