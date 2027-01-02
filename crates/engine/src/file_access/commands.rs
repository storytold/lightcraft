//! Which commands may run while automation roots are in force, and which of their parameters are
//! paths. [`check_command`] runs in [`crate::Session::execute`] before any command, so a path an
//! agent gives is checked even where the command itself has no check of its own, and a command
//! nobody has looked at yet is refused instead of being trusted. The tests below walk the command
//! registry: a new command doesn't pass until it has a line here.

use serde_json::Value;

use super::{Access, check_read, check_write, current};
use Access::{Read, Write};

/// What a command's parameters mean to the automation roots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// No parameter names a file or folder. What the command reaches through the library (a photo's
    /// original, its sidecar) is checked where it is opened; the app's own folders are not confined
    /// (`docs/mcp.md`).
    NoPaths,
    /// These parameters name files or folders. A dot goes into an object; a value may be one string
    /// or a list of them, at any depth. A name ending in `[0]` is a list of rows whose first cell is
    /// the path, as in `[[path, size]]`; the other cells are not paths.
    Paths(&'static [(&'static str, Access)]),
    /// Refused while roots are in force, for this reason.
    Refused(&'static str),
}

/// The commands with paths among their parameters (`app.export` is the MCP server's own).
const PATHS: &[(&str, &[(&str, Access)])] = &[
    ("aiDefringe.models.inspect", &[("path", Read)]),
    ("aiDefringe.models.install", &[("path", Read)]),
    ("app.export", &[("path", Write), ("dir", Write), ("watermark.image", Read)]),
    ("curve.exportPresets", &[("path", Write)]),
    ("curve.importPresets", &[("path", Read), ("paths", Read)]),
    ("denoise.models.inspect", &[("path", Read)]),
    ("denoise.models.install", &[("path", Read)]),
    ("export.checkTarget", &[("path", Write)]),
    ("export.contactSheet", &[("path", Write)]),
    ("faces.models.inspect", &[("path", Read)]),
    ("faces.models.install", &[("path", Read)]),
    ("folder.create", &[("parent", Write)]),
    ("folder.label", &[("path", Read)]),
    ("folder.move", &[("path", Write), ("into", Write)]),
    ("folder.readMetadata", &[("path", Read)]),
    ("folder.rename", &[("path", Write)]),
    ("folder.saveMetadata", &[("path", Write)]),
    ("folder.scanChanges", &[("path", Read)]),
    ("folder.synchronize", &[("path", Read)]),
    ("keyword.export", &[("path", Write)]),
    ("keyword.import", &[("path", Read)]),
    ("library.autoImport", &[("folder", Read)]),
    ("library.autoImportScan", &[("listing[0]", Read)]),
    ("library.browse", &[("path", Read)]),
    ("library.findMissing", &[("folder", Read)]),
    ("library.import", &[("paths", Read), ("destination", Write), ("backup", Write)]),
    ("library.importLightroom", &[("path", Read)]),
    ("library.importPreview", &[("paths", Read)]),
    ("library.inspectLightroom", &[("path", Read)]),
    ("library.removeFolder", &[("path", Read)]),
    ("library.smartPreviewsLocation", &[("path", Write)]),
    ("library.source", &[("path", Read)]),
    ("mask.exportEffects", &[("path", Write)]),
    ("mask.importEffects", &[("path", Read), ("paths", Read)]),
    ("merge.hdr", &[("previewPath", Write)]),
    ("merge.hdrPanorama", &[("previewPath", Write)]),
    ("merge.panorama", &[("previewPath", Write)]),
    ("map.search", &[("dataset", Read)]),
    ("map.trackLog", &[("path", Read)]),
    ("metadata.downloadPlaceNames", &[("dataset", Write)]),
    ("metadata.fillLocations", &[("dataset", Read)]),
    ("metadata.placeNamesStatus", &[("dataset", Read)]),
    ("metadata.reverseGeocode", &[("dataset", Read)]),
    ("photo.autoTagTracklog", &[("path", Read)]),
    ("photo.editExternal", &[("dir", Write)]),
    ("photo.moveToFolder", &[("folder", Write)]),
    ("photo.relink", &[("path", Read)]),
    ("preset.export", &[("path", Write)]),
    ("preset.import", &[("paths", Read)]),
    ("print.exportPdf", &[("path", Write)]),
    ("print.set", &[("job.color.profile.path", Read)]),
    ("print.template.export", &[("path", Write)]),
    ("print.template.import", &[("path", Read)]),
    ("profile.import", &[("paths", Read)]),
    ("slideshow.export", &[("path", Write)]),
    ("slideshow.overlays", &[("identityPlate.image", Read), ("watermark.image", Read)]),
    ("slideshow.preview", &[("path", Write)]),
    ("slideshow.templates.export", &[("path", Write)]),
    ("slideshow.templates.import", &[("path", Read)]),
];

const REFUSED: &[(&str, &str)] = &[
    ("export.addToPhotos", "hands files to another application"),
    ("immich.albums", "reads/writes Immich server settings or downloads from an external photo server outside the automation roots"),
    ("immich.browse", "reads/writes Immich server settings or downloads from an external photo server outside the automation roots"),
    ("immich.import", "reads/writes Immich server settings or downloads from an external photo server outside the automation roots"),
    ("immich.servers", "reads/writes Immich server settings or downloads from an external photo server outside the automation roots"),
    ("immich.test", "reads/writes Immich server settings or downloads from an external photo server outside the automation roots"),
    ("immich.verify", "reads/writes Immich server settings or downloads from an external photo server outside the automation roots"),
    ("library.devices", "lists the volumes mounted on this computer"),
    ("library.fetchCamera", "reads from a connected camera outside the automation roots"),
    ("library.findMissingOnOtherDrives", "searches other mounted drives outside the automation roots"),
];

const NO_PATHS: &[&str] = &[
    "activity.cancel",
    "activity.list",
    "aiDefringe.clear",
    "aiDefringe.make",
    "aiDefringe.models.remove",
    "aiDefringe.pump",
    "aiDefringe.retry",
    "aiDefringe.status",
    "aiDefringe.toggle",
    "album.addPhotos",
    "album.clearQuick",
    "album.create",
    "album.createSmart",
    "album.delete",
    "album.duplicate",
    "album.move",
    "album.moveEarlier",
    "album.moveLater",
    "album.orderPhotos",
    "album.removePhotos",
    "album.rename",
    "album.reorder",
    "album.ruleFields",
    "album.setCover",
    "album.setPhotoOrder",
    "album.setRules",
    "album.setTarget",
    "album.sort",
    "album.toggleTarget",
    "albums.list",
    "app.gpu",
    "app.hotPixelLimit",
    "app.memoryBudget",
    "beforeAfter.copyAfterToBefore",
    "beforeAfter.copyBeforeToAfter",
    "beforeAfter.resetBefore",
    "beforeAfter.setBefore",
    "beforeAfter.swap",
    "catalog.query",
    "catalog.stats",
    "crop.applySuggestion",
    "crop.aspect",
    "crop.aspects",
    "crop.autoStraighten",
    "crop.box",
    "crop.builtinAspect.hide",
    "crop.customAspect.delete",
    "crop.customAspect.move",
    "crop.customAspect.save",
    "crop.drag",
    "crop.reset",
    "crop.rotateAspect",
    "crop.set",
    "crop.straighten",
    "crop.suggest",
    "crop.toFilmFrame",
    "curve.applyPreset",
    "curve.deletePreset",
    "curve.presets",
    "curve.reset",
    "curve.savePreset",
    "denoise.cancel",
    "denoise.clear",
    "denoise.models.download",
    "denoise.models.downloadCancel",
    "denoise.models.downloads",
    "denoise.models.list",
    "denoise.models.remove",
    "denoise.models.select",
    "denoise.models.test",
    "denoise.photo.info",
    "denoise.photo.model",
    "denoise.pump",
    "denoise.queue",
    "denoise.settings",
    "denoise.status",
    "denoise.toggle",
    "develop.adjust",
    "develop.auto",
    "develop.autoBwMix",
    "develop.autoFix",
    "develop.autoSync",
    "develop.beginInteraction",
    "develop.cancelInteraction",
    "develop.controls",
    "develop.copy",
    "develop.curve",
    "develop.endInteraction",
    "develop.get",
    "develop.hdr",
    "develop.infrared",
    "develop.matchExposure",
    "develop.merge",
    "develop.mixerNeutralPick",
    "develop.mixerSwapRB",
    "develop.negative",
    "develop.negativePick",
    "develop.negativeRoll",
    "develop.paste",
    "develop.pastePrevious",
    "develop.profile",
    "develop.quickAdjust",
    "develop.reset",
    "develop.resetControl",
    "develop.resetSection",
    "develop.sectionEnabled",
    "develop.set",
    "develop.sync",
    "develop.targeted",
    "develop.treatment",
    "develop.updateProcess",
    "develop.wb",
    "develop.wbPick",
    "develop.wbSample",
    "edit.redo",
    "edit.undo",
    "export.deletePreset",
    "export.photosImports",
    "export.presets",
    "export.savePreset",
    "faces.detect",
    "faces.enable",
    "faces.evaluate",
    "faces.gpu",
    "faces.index",
    "faces.models.download",
    "faces.models.downloadCancel",
    "faces.models.downloads",
    "faces.models.list",
    "faces.models.remove",
    "faces.models.select",
    "faces.models.test",
    "faces.nameFaces",
    "faces.people",
    "faces.person",
    "faces.pump",
    "faces.renamePerson",
    "faces.setName",
    "faces.suggest",
    "faces.unnamed",
    "filter.applyPreset",
    "filter.deletePreset",
    "filter.presets",
    "filter.savePreset",
    "focus.pump",
    "folder.metadataPump",
    "geometry.constrainCrop",
    "geometry.guides",
    "geometry.upright",
    "geometry.upright.auto",
    "geometry.upright.full",
    "geometry.upright.level",
    "geometry.upright.off",
    "geometry.upright.vertical",
    "grading.copyWheel",
    "grading.pasteWheel",
    "grading.pickWheelColor",
    "grading.resetWheel",
    "grading.setWheelColor",
    // the mask's grading controls: an id and values, no path
    "mask.grading.set",
    "faces.matching",
    "library.hidden",
    "library.showHidden",
    "photo.hide",
    "history.clear",
    "history.compress",
    "history.list",
    "history.next",
    "history.previous",
    "history.restore",
    "journal.list",
    "keyword.create",
    "keyword.delete",
    "keyword.deleteSet",
    "keyword.edit",
    "keyword.info",
    "keyword.list",
    "keyword.merge",
    "keyword.move",
    "keyword.nextSet",
    "keyword.previousSet",
    "keyword.purgeUnused",
    "keyword.rename",
    "keyword.saveSet",
    "keyword.setDefaultParent",
    "keyword.setShortcut",
    "keyword.sets",
    "keyword.shortcut",
    "keyword.suggest",
    "keyword.toggleFromSet",
    "keyword.toggleShortcut",
    "keyword.useSet",
    "label.applySet",
    "label.deleteSet",
    "label.names",
    "label.saveSet",
    "label.setNames",
    "label.sets",
    "lensBlur.bokeh",
    "lensBlur.brushReset",
    "lensBlur.brushStroke",
    "lensBlur.findSubject",
    "lens.databaseStatus",
    "lens.downloadDatabase",
    "lens.profiles",
    "library.buildPreviews",
    "library.cancelPreviews",
    "library.clearFilter",
    "library.clearPreviews",
    "library.compact",
    "library.dateHistogram",
    "library.down",
    "library.emptyRecentlyDeleted",
    "library.filter",
    "library.findSimilar",
    "library.folders",
    "library.forgetLocal",
    "library.groups",
    "library.holdView",
    "library.info",
    "library.lastFailedTrashCommit",
    "library.memory",
    "library.missing",
    "library.next",
    "library.preferences",
    "library.previewProgress",
    "library.previous",
    "library.recheckPreviewOnly",
    "library.refresh",
    "library.refreshLensProfiles",
    "library.retrySidecars",
    "library.retryTrashRestores",
    "library.select",
    "library.selectAll",
    "library.selectBy",
    "library.selectNone",
    "library.shuffle",
    "library.smartPreviews",
    "library.sort",
    "library.state",
    "library.toggleAutoWriteXmp",
    "library.toggleFilters",
    "library.up",
    "library.xmpPreferences",
    "map.cacheInfo",
    "map.clearCache",
    "map.filterPhotos",
    "map.folder.add",
    "map.folder.photos",
    "map.folder.remove",
    "map.folder.update",
    "map.location.add",
    "map.location.photos",
    "map.location.remove",
    "map.location.update",
    "map.locations",
    "map.locations.confirm",
    "map.providers",
    "map.savedLocations.create",
    "map.savedLocations.delete",
    "map.savedLocations.list",
    "map.setEsriKey",
    "map.tileSource",
    "mask.add",
    "mask.addComponent",
    "mask.adjust",
    "mask.applyEffect",
    "mask.brushStroke",
    "mask.component",
    "mask.delete",
    "mask.deleteAll",
    "mask.deleteEffect",
    "mask.duplicate",
    "mask.duplicateEffect",
    "mask.effects",
    "mask.favoriteEffect",
    "mask.invert",
    "mask.move",
    "mask.objectPoint",
    "mask.pointColor.clear",
    "mask.pointColor.delete",
    "mask.pointColor.pick",
    "mask.pointColor.set",
    "mask.refine",
    "mask.refineDetail",
    "mask.rename",
    "mask.renameEffect",
    "mask.renameEffectGroup",
    "mask.sampleColor",
    "mask.saveEffect",
    "mask.sectionEnabled",
    "mask.select",
    "mask.setColorSection",
    "mask.setEffectGroup",
    "mask.toolEffect",
    "mask.update",
    "mask.updateEffect",
    "mask.visible",
    "merge.hdrBatch",
    "metadata.applyLocations",
    "metadata.applyPreset",
    "metadata.deletePreset",
    "metadata.presets",
    "metadata.pumpLocations",
    "metadata.savePreset",
    "photo.addToLibrary",
    "photo.allMetadata",
    "photo.analyze",
    "photo.chooseLensProfile",
    "photo.clearGps",
    "photo.clearLabel",
    "photo.convertToDng",
    "photo.copyMetadata",
    "photo.cycleFlag",
    "photo.decreaseFlag",
    "photo.decreaseRating",
    "photo.delete",
    "photo.deletePermanently",
    "photo.duplicate",
    "photo.flag",
    "photo.flipHorizontal",
    "photo.flipVertical",
    "photo.fujiRecipe",
    "photo.increaseFlag",
    "photo.increaseRating",
    "photo.inspect",
    "photo.labHistogram",
    "photo.label",
    "photo.moveToBurst",
    "photo.pasteMetadata",
    "photo.pick",
    "photo.rate",
    "photo.readFocusPoints",
    "photo.readMetadataFromFile",
    "photo.reject",
    "photo.reload",
    "photo.removeGps",
    "photo.removeRegion",
    "photo.rename",
    "photo.renamePreview",
    "photo.renameTokens",
    "photo.restore",
    "photo.rotateLeft",
    "photo.rotateRight",
    "photo.saveMetadataToFile",
    "photo.setCaptureTime",
    "photo.setGps",
    "photo.setMeta",
    "photo.setRegion",
    "photo.smartPreview",
    "photo.trashFiles",
    "photo.unflag",
    "photo.vectorscope",
    "photo.virtualCopy",
    "photo.waveform",
    "pointColor.delete",
    "pointColor.pick",
    "preset.apply",
    "preset.create",
    "preset.createGroup",
    "preset.delete",
    "preset.deleteGroup",
    "preset.favorite",
    "preset.favoriteGroup",
    "preset.move",
    "preset.rename",
    "preset.renameGroup",
    "preset.saveRecipe",
    "preset.update",
    "presets.list",
    "print.cell.add",
    "print.cell.delete",
    "print.cell.move",
    "print.cell.page",
    "print.cell.photo",
    "print.cell.resize",
    "print.cell.stack",
    "print.get",
    "print.layout.autoLayout",
    "print.layout.clear",
    "print.layout.newPage",
    "print.reset",
    "print.template.apply",
    "prefs.backgroundPrep",
    "prefs.setBackgroundPrep",
    "print.template.delete",
    "print.template.folder.create",
    "print.template.folder.delete",
    "print.template.folder.rename",
    "print.template.list",
    "print.template.move",
    "print.template.save",
    "profile.deleteCamera",
    "profile.deleteGroup",
    "profile.deleteImported",
    "profile.favorite",
    "profile.moveImported",
    "profile.renameGroup",
    "profile.renameImported",
    "profiles.camera",
    "profiles.list",
    "profiles.menu",
    "redeye.add",
    "redeye.catchlight",
    "redeye.delete",
    "segment.model.cancel",
    "segment.model.download",
    "segment.model.status",
    "segment.prepare",
    "segment.settings",
    "slideshow.exportStatus",
    "slideshow.layout",
    "slideshow.playback",
    "slideshow.templates.apply",
    "slideshow.templates.delete",
    "slideshow.templates.list",
    "slideshow.templates.rename",
    "slideshow.templates.save",
    "slideshow.templates.update",
    "slideshow.titles",
    "spot.add",
    "spot.delete",
    "spot.findBlemishes",
    "spot.findDust",
    "spot.findFilmDefects",
    "spot.refreshSource",
    "spot.select",
    "spot.update",
    "stack.auto",
    "stack.collapseAll",
    "stack.expandAll",
    "stack.group",
    "stack.moveDown",
    "stack.moveUp",
    "stack.remove",
    "stack.setTop",
    "stack.split",
    "stack.toggle",
    "stack.ungroup",
    "version.create",
    "version.delete",
    "version.rename",
    "version.restore",
    "version.update",
];

/// How deep a path parameter's lists may nest; deeper is refused, not skipped.
const MAX_DEPTH: usize = 8;

/// The policy of command `id`; `None` for a command that isn't classified, which is refused.
pub fn policy(id: &str) -> Option<Policy> {
    if let Some((_, params)) = PATHS.iter().find(|(c, _)| *c == id) {
        return Some(Policy::Paths(params));
    }
    if let Some((_, why)) = REFUSED.iter().find(|(c, _)| *c == id) {
        return Some(Policy::Refused(why));
    }
    NO_PATHS.contains(&id).then_some(Policy::NoPaths)
}

/// May command `id` run with `params` here? Always, without roots in force.
pub fn check_command(id: &str, params: &Value) -> Result<(), String> {
    if current().is_none() {
        return Ok(());
    }
    match policy(id) {
        None => Err(format!("automation command refused: `{id}` is not known to the automation roots")),
        Some(Policy::Refused(why)) => Err(format!("automation command refused: `{id}` {why}")),
        Some(Policy::NoPaths) => Ok(()),
        Some(Policy::Paths(paths)) => {
            for (name, access) in paths {
                let (name, first_cells) = name.strip_suffix("[0]").map_or((*name, false), |n| (n, true));
                let mut at = Some(params);
                for part in name.split('.') {
                    at = at.and_then(|v| v.get(part));
                }
                match (at, first_cells) {
                    // `library.import` ignores `destination` when adding in place (`mode` omitted or `"add"`).
                    (Some(_), false)
                        if id == "library.import"
                            && name == "destination"
                            && params.get("mode").is_none_or(|m| m.is_null() || m.as_str() == Some("add")) => {}
                    // a folder that new files are made in: a link to one is judged by where it leads
                    (Some(Value::String(dir)), false) if CONTAINERS.contains(&(id, name)) => {
                        if !dir.is_empty() {
                            super::check_write_container(dir)?;
                            let trimmed = dir.trim();
                            if trimmed != dir && !trimmed.is_empty() {
                                super::check_write_container(trimmed)?;
                            }
                        }
                    }
                    (Some(rows), true) => check_rows(rows, *access)?,
                    (Some(value), false) => check_value(value, *access, MAX_DEPTH)?,
                    (None, _) => {}
                }
            }
            Ok(())
        }
    }
}

/// Parameters (command, name) that name a folder new files are made in, checked as one rather than as a file to write:
/// a link to a folder is judged by where it leads, so an alias of the write root is the write root.
pub const CONTAINERS: &[(&str, &str)] = &[
    ("library.import", "destination"),
    ("library.import", "backup"),
    ("app.export", "dir"),
    ("folder.create", "parent"),
    ("folder.move", "into"),
    ("photo.moveToFolder", "folder"),
    ("photo.editExternal", "dir"),
];

/// Check the first cell of each row of `rows`, a list of `[path, …]`: the cells after it (a size) are
/// not paths. A row that isn't a list with a path in front is refused, not skipped.
fn check_rows(rows: &Value, access: Access) -> Result<(), String> {
    match rows {
        Value::Null => Ok(()),
        Value::Array(rows) => rows.iter().try_for_each(|row| match row.as_array().and_then(|cells| cells.first()) {
            Some(path) => check_value(path, access, MAX_DEPTH),
            None => Err("automation command refused: a row must start with a path".into()),
        }),
        _ => Err("automation command refused: a path list must be a list".into()),
    }
}

/// Check every string in `value`. Commands trim some of their paths, so the path a command would
/// open is checked as well as the text it was given. An empty string means "none" to the commands;
/// all blanks is a file name to those that don't trim, so only an empty string goes unchecked.
fn check_value(value: &Value, access: Access, depth: usize) -> Result<(), String> {
    match value {
        Value::String(path) if path.is_empty() => Ok(()),
        Value::String(path) => {
            let check = |p: &str| match access {
                Read => check_read(p),
                Write => check_write(p),
            };
            check(path)?;
            let trimmed = path.trim();
            if trimmed != path && !trimmed.is_empty() { check(trimmed) } else { Ok(()) }
        }
        Value::Array(_) | Value::Object(_) if depth == 0 => Err("automation command refused: a path parameter nests too deep".into()),
        Value::Array(items) => items.iter().try_for_each(|v| check_value(v, access, depth - 1)),
        // A path can sit in an object inside the parameter (`[{"path": "..."}]`).
        Value::Object(map) => map.values().try_for_each(|v| check_value(v, access, depth - 1)),
        Value::Null => Ok(()),
        _ => Err("automation command refused: a path must be a string".into()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;
    use std::sync::Arc;

    use serde_json::json;

    use super::super::{AutomationRoots, confine};
    use super::*;
    use crate::cmd::command_specs;

    /// Parameters the documentation calls by a path's name that aren't paths: an album's
    /// `folder?: bool`, a keyword's `into`, the `{folder}` token of a rename template.
    const NOT_PATHS: &[&str] = &[
        "album.create",
        "keyword.merge",
        "photo.rename",
        "photo.renamePreview",
        // `files` is `keep|trash` (trash mode calls `trash_files`, which checks write roots)
        "library.emptyRecentlyDeleted",
        // `folder` is a saved-location folder id, not a filesystem path
        "map.location.add",
        "map.location.update",
        // `folder` is a Template Browser label, not a path
        "print.template.move",
        "print.template.save",
    ];

    /// The input half of a command's parameter text names a path parameter.
    fn documents_a_path(params: &str) -> bool {
        let input = params.split('→').next().unwrap_or_default();
        let input = input.split(" — ").next().unwrap_or_default();
        input.split(['{', ',', '|']).any(|part| {
            let name = part.trim().split([':', '?', '}', ' ']).next().unwrap_or_default();
            matches!(name, "path" | "paths" | "dir" | "dataset" | "previewPath" | "destination" | "folder" | "file" | "files" | "into")
        })
    }

    /// Every registered command is classified once.
    #[test]
    fn every_registered_command_is_classified_once() {
        let unclassified: Vec<&str> = command_specs().iter().map(|c| c.id).filter(|id| policy(id).is_none()).collect();
        assert!(unclassified.is_empty(), "add these to file_access/commands.rs: {unclassified:?}");
        let registered: HashSet<&str> = command_specs().iter().map(|c| c.id).collect();
        let listed = PATHS.iter().map(|(id, _)| *id).chain(REFUSED.iter().map(|(id, _)| *id)).chain(NO_PATHS.iter().copied());
        let mut seen = HashSet::new();
        for id in listed {
            assert!(seen.insert(id), "{id} is listed twice");
            assert!(id == "app.export" || registered.contains(id), "{id} is listed but no such command exists");
        }
    }

    /// Every command documenting a path declares it.
    #[test]
    fn every_command_documenting_a_path_declares_it() {
        let undeclared: Vec<&str> = command_specs()
            .iter()
            .filter(|c| documents_a_path(c.params) && !NOT_PATHS.contains(&c.id) && policy(c.id) == Some(Policy::NoPaths))
            .map(|c| c.id)
            .collect();
        assert!(undeclared.is_empty(), "these document a path parameter: {undeclared:?}");
    }

    /// A temporary folder with `in`, `out` and `outside`, and roots on the first two.
    fn roots(tag: &str) -> (std::path::PathBuf, Arc<AutomationRoots>) {
        let base = std::env::temp_dir().join(format!("lc-file-access-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("in")).unwrap();
        std::fs::create_dir_all(base.join("out")).unwrap();
        std::fs::create_dir_all(base.join("outside")).unwrap();
        let roots = AutomationRoots::new(Some(&base.join("in")), Some(&base.join("out"))).unwrap().unwrap();
        (base, roots)
    }

    /// `params` with the value at the dotted `name` set to `value` (a name ending in `[0]`: the
    /// first cell of the only row, which also holds a size).
    fn with_param(name: &str, value: Value) -> Value {
        let (name, rows) = name.strip_suffix("[0]").map_or((name, false), |n| (n, true));
        let value = if rows { json!([[value, 123]]) } else { value };
        name.rsplit('.').fold(value, |inner, part| json!({ part: inner }))
    }

    /// Every declared path is refused outside and allowed inside.
    #[test]
    fn every_declared_path_is_refused_outside_and_allowed_inside() {
        let (base, roots) = roots("declared");
        let outside = base.join("outside/x").to_string_lossy().into_owned();
        confine(Some(&roots), || {
            for (id, params) in PATHS {
                for (name, access) in *params {
                    let inside = base.join(if *access == Read { "in/x" } else { "out/x" }).to_string_lossy().into_owned();
                    let with_mode = |val: Value| {
                        let mut p = with_param(name, val);
                        if *id == "library.import" {
                            p["mode"] = json!("copy");
                        }
                        p
                    };
                    assert!(check_command(id, &with_mode(json!(inside))).is_ok(), "{id} {name} inside");
                    let refused = with_mode(json!(outside));
                    assert!(check_command(id, &refused).unwrap_err().contains("automation"), "{id} {name}");
                    // also in a list, and with the blanks a command trims away
                    assert!(check_command(id, &with_mode(json!([[outside]]))).is_err(), "{id} {name} in a list");
                    assert!(check_command(id, &with_mode(json!(format!(" {outside}")))).is_err(), "{id} {name} with a blank");
                }
            }
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A listing of `[path, size]` rows is judged by its paths: a valid one passes, an outside path in any row is refused.
    #[test]
    fn a_listing_is_judged_by_its_path_column() {
        let (base, roots) = roots("listing");
        let (inside, outside) = (base.join("in/a.jpg").to_string_lossy().into_owned(), base.join("outside/x.jpg").to_string_lossy().into_owned());
        confine(Some(&roots), || {
            let scan = |listing: Value| check_command("library.autoImportScan", &json!({"listing": listing}));
            assert!(scan(json!([[inside, 123], [inside, 0]])).is_ok());
            assert!(scan(json!([])).is_ok() && scan(Value::Null).is_ok());
            let refused = scan(json!([[inside, 123], [outside, 456]])).unwrap_err();
            assert!(refused.contains("automation"), "{refused}");
            assert!(scan(json!([[]])).unwrap_err().contains("start with a path"));
            assert!(scan(json!([123])).unwrap_err().contains("start with a path"));
            assert!(scan(json!("a path")).unwrap_err().contains("must be a list"));
            assert!(scan(json!([[123, inside]])).is_err(), "a size where the path goes is not a path");
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A folder that new files are made in may be named by a link to the write root, and not by one that leads out of it.
    #[cfg(unix)]
    #[test]
    fn a_destination_folder_may_alias_the_write_root() {
        let (base, roots) = roots("container-alias");
        let (alias, away) = (base.join("outside/alias"), base.join("outside/away"));
        std::os::unix::fs::symlink(base.join("out"), &alias).unwrap();
        std::os::unix::fs::symlink(base.join("outside"), &away).unwrap();
        confine(Some(&roots), || {
            for (id, name) in CONTAINERS {
                let at = |dir: &std::path::Path| {
                    let mut p = with_param(name, json!(dir.to_string_lossy()));
                    if *id == "library.import" {
                        p["mode"] = json!("copy");
                    }
                    p
                };
                assert!(check_command(id, &at(&alias)).is_ok(), "{id}.{name}: an alias of the write root");
                let refused = check_command(id, &at(&away)).unwrap_err();
                assert!(refused.contains("automation"), "{id}.{name}: {refused}");
            }
            assert!(check_command("library.import", &json!({"paths": [], "mode": "add", "destination": away.to_string_lossy()})).is_ok());
            assert!(check_command("library.import", &json!({"paths": [], "destination": away.to_string_lossy()})).is_ok());
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Unknown and refused commands fail closed.
    #[test]
    fn unknown_and_refused_commands_fail_closed() {
        let (base, roots) = roots("closed");
        confine(Some(&roots), || {
            assert!(check_command("no.such.command", &json!({})).unwrap_err().contains("not known"));
            assert!(check_command("library.devices", &json!({})).unwrap_err().contains("refused"));
            assert!(check_command("library.state", &json!({})).is_ok());
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    /// All blanks names a file in the working folder, so it is checked; only an empty string means none.
    #[test]
    fn a_blank_path_is_checked_and_an_empty_one_is_not() {
        let (base, roots) = roots("blank");
        confine(Some(&roots), || {
            for blank in ["   ", "\t", " \n "] {
                let refused = check_command("library.inspectLightroom", &json!({"path": blank})).unwrap_err();
                assert!(refused.contains("automation"), "{blank:?}: {refused}");
            }
            assert!(check_command("library.inspectLightroom", &json!({"path": ""})).is_ok());
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Too deep a list is refused not skipped.
    #[test]
    fn too_deep_a_list_is_refused_not_skipped() {
        let (base, roots) = roots("deep");
        let inside = base.join("in/x").to_string_lossy().into_owned();
        let deep = (0..=MAX_DEPTH).fold(json!(inside), |v, _| json!([v]));
        confine(Some(&roots), || assert!(check_command("library.importPreview", &json!({"paths": deep})).is_err()));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Source files that touch the file system without going through `file_access`, each because all
    /// it opens is the app's own (the library folder, the settings and model folders, the caches)
    /// or a path `PATHS` has already checked. A new file that opens files elsewhere needs a check, not a line here.
    const OWN_FOLDERS: &[&str] = &[
        // app settings folder; no command writes it
        "agent_settings.rs",
        // temp camera staging; `library.fetchCamera` is in `REFUSED`
        "camera_import.rs",
        "camera_profiles.rs",
        "cmd/denoise.rs",
        "cmd/face_detect.rs",
        "cmd/face_models.rs",
        "cmd/geocode.rs",
        // per-user `immich.json` settings and temp staging; all `immich.*` commands are in `REFUSED`
        "cmd/immich.rs",
        // library-owned Smart Preview recovery journal guarded by `OpenedFolder`
        "cmd/previews/recovery.rs",
        "config.rs",
        "denoise/builtin.rs",
        "denoise/gpu.rs",
        "denoise/products.rs",
        "denoise/session.rs",
        "denoise/settings.rs",
        "devices.rs",
        "face_download.rs",
        "faces_index.rs",
        "guard.rs",
        "lens_profiles.rs",
        "lensfun_download.rs",
        "lightroom_archive.rs",
        // test fixtures (`#[cfg(test)]` in lib.rs)
        "lightroom_fixture.rs",
        // the map tile cache, in the app's own cache folder
        "map/cache.rs",
        "model_download.rs",
        "slide_template.rs",
    ];

    /// A call that opens, creates, removes or renames a filesystem entry.
    fn opens_files(code: &str) -> bool {
        const APIS: &[&str] = &[
            "std::fs::read(",
            "std::fs::read_to_string(",
            "std::fs::write(",
            "std::fs::remove_file(",
            "std::fs::remove_dir(",
            "std::fs::remove_dir_all(",
            "std::fs::hard_link(",
            "std::fs::rename(",
            "std::fs::copy(",
            "std::fs::create_dir(",
            "std::fs::create_dir_all(",
            "std::fs::read_dir(",
            "std::fs::OpenOptions",
            "std::fs::File::",
            "fs::read(",
            "fs::read_to_string(",
            "fs::write(",
            "fs::remove_file(",
            "fs::remove_dir(",
            "fs::remove_dir_all(",
            "fs::hard_link(",
            "fs::rename(",
            "fs::copy(",
            "fs::create_dir(",
            "fs::create_dir_all(",
            "fs::read_dir(",
            "fs::OpenOptions",
            "fs::File::",
            "File::open(",
            "File::create(",
            "OpenOptions::new(",
            "safe_file::write",
        ];
        APIS.iter().any(|api| code.contains(api))
    }

    /// A check that holds a path to the automation roots, including the helpers that check first.
    fn holds_a_check(code: &str) -> bool {
        const CHECKS: &[&str] = &[
            "file_access::",
            "check_read(",
            "check_write(",
            "check_command(",
            "check_write_target(",
            "reject_other_names(",
            "merge::read_file(",
            "read_file::read_regular(",
            "read_file::open_for_read(",
            "open_for_read(",
            "read_regular(",
            "read_allowed(",
            "write_allowed(",
            "cube_files(",
            "copy_no_replace(",
            "rename_no_replace(",
        ];
        CHECKS.iter().any(|api| code.contains(api))
    }

    /// Strip trailing test modules (`#[cfg(test)]` or `#[cfg(all(test, ...))]` directly preceding a `mod`).
    fn before_tests(code: &str) -> &str {
        let mut at = 0usize;
        let lines: Vec<&str> = code.split('\n').collect();
        for (i, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            if trimmed == "#[cfg(test)]" || trimmed.starts_with("#[cfg(all(test,") {
                let mut j = i + 1;
                while let Some(next) = lines.get(j).map(|l| l.trim_start()) {
                    if next.is_empty() || next.starts_with("//") || next.starts_with("#[") {
                        j += 1;
                        continue;
                    }
                    if next.starts_with("mod ") || next.starts_with("pub mod ") || next.starts_with("pub(crate) mod ") {
                        return &code[..at];
                    }
                    break;
                }
            }
            at = at.saturating_add(line.len()).saturating_add(1);
        }
        code
    }

    /// Functions in `code`, each as `(name, body)`. One check in a file does not cover another function.
    /// `#[test]` functions and a `#[cfg(test)]` module are left out.
    fn functions(code: &str) -> Vec<(String, String)> {
        let code = before_tests(code);
        let mut marks: Vec<(usize, String)> = Vec::new();
        let mut at = 0usize;
        let mut prev = "";
        for line in code.split('\n') {
            let trimmed = line.trim_start();
            let is_fn = trimmed.starts_with("fn ")
                || trimmed.starts_with("pub fn ")
                || trimmed.starts_with("pub(crate) fn ")
                || trimmed.starts_with("pub(super) fn ");
            let is_test = prev.trim() == "#[test]" || prev.trim().starts_with("#[tokio::test]");
            if is_fn && !is_test {
                let name = trimmed.split("fn ").nth(1).unwrap_or(trimmed).split('(').next().unwrap_or("fn").trim().to_string();
                marks.push((at, name));
            }
            prev = line;
            at = at.saturating_add(line.len()).saturating_add(1);
        }
        marks
            .iter()
            .enumerate()
            .map(|(i, (from, name))| {
                let to = marks.get(i + 1).map(|(n, _)| *n).unwrap_or(code.len());
                (name.clone(), code.get(*from..to).unwrap_or("").to_string())
            })
            .collect()
    }

    /// Every Rust source file under `dir`.
    fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() != "tests" {
                    sources(&path, out);
                }
            } else if path.extension().is_some_and(|e| e == "rs") && !entry.file_name().to_string_lossy().contains("test") {
                out.push(path);
            }
        }
    }

    /// File access outside the checks is accounted for.
    #[test]
    fn file_access_outside_the_checks_is_accounted_for() {
        let src = lightcraft_testkit::manifest_dir(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&src, &mut files);
        let mut unchecked = Vec::new();
        let mut stale_own = Vec::new();
        for file in files {
            // (a Windows checkout may have CRLF line ends)
            let text = std::fs::read_to_string(&file).unwrap().replace("\r\n", "\n");
            let code = before_tests(&text);
            let name = file.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
            if name.starts_with("file_access") {
                continue;
            }
            if OWN_FOLDERS.contains(&name.as_str()) {
                if !opens_files(code) {
                    stale_own.push(name);
                }
                continue;
            }
            for (func, body) in functions(code) {
                let qualified = format!("{name}::{func}");
                // Library smart previews, a private backup unpack (its sweep, and the folder it removes when dropped),
                // a staging file this process created, the link or copy of a source `place` has already checked, and a helper of
                // the face tests' nested module, which the cut at the first test module misses.
                const LIBRARY_OR_PRIVATE: &[&str] = &[
                    "lightroom_catalog.rs::bytes",
                    "lightroom_backup.rs::sweep",
                    "lightroom_backup.rs::extract_inner",
                    // the installed model's folder and this library's correction cache
                    "aidefringe.rs::installed",
                    // the one read behind `read_model_file` and `read_installed_model`, which judge the path first
                    "aidefringe.rs::read_checked_model",
                    "aidefringe.rs::install",
                    "aidefringe.rs::remove",
                    "aidefringe.rs::write",
                    "aidefringe.rs::read",
                    "aidefringe.rs::aidefringe_clear",
                    // the app's own AI mask settings
                    "segment.rs::set_run_on",
                    // smart preview headers and folder markers; a custom folder's proxies are checked by the caller
                    "smart.rs::complete_header",
                    "smart.rs::marker",
                    "smart.rs::mark",
                    "smart.rs::mark_look_checked_with_lens_key",
                    "smart.rs::invalidate_look_check_for_write",
                    "lightroom_backup.rs::drop",
                    "cmd/face_recognize.rs::finished",
                    "slideshow_export.rs::drop",
                    "smart.rs::check_writable",
                    "smart.rs::files",
                    "smart.rs::is_valid",
                    "smart.rs::is_stale_for",
                    "smart.rs::look_checked",
                    "smart.rs::mark_look_checked",
                    "smart.rs::load",
                    "smart.rs::carry_to",
                    "smart.rs::scan",
                    "smart.rs::restore",
                    "smart.rs::recover",
                    "smart.rs::remove_if_second_copy",
                    // library's own `Profiles/` folder guard (checks `profiles_dir_allowed` before `create_dir_all`)
                    "cmd/lut_profiles.rs::ready_profiles_dir",
                    // trusted private-copy openers (used only for extracted backup catalogs and verified hard-link pairs)
                    "read_file.rs::open_for_read_unchecked",
                    "read_file.rs::open_regular_unchecked",
                    "lightroom_sqlite.rs::open_private",
                    // rollback/cleanup helpers gated by `FileId`, `HeldOriginal::open`, `hash_file`, or `open_input_paired`
                    "import_move.rs::remove",
                    "import_move.rs::copy_verified_paired",
                    "import_move.rs::finish_unidentified_copy",
                    // removes retired Immich temp staging folders; all `immich.*` commands are in `REFUSED`
                    "import/leftovers.rs::remove_all",
                    // `#[cfg(test)] impl Scratch` temp-dir helper in `trash.rs`
                    "trash.rs::claim",
                    "trash.rs::drop",
                    // library's own `Interop` import index folder (guarded by `OpenedFolder::check()` + `require_real_directory`)
                    "lightroom_job.rs::require_index_folder",
                    "lightroom_job.rs::finish",
                    // constructs an `OpenOptions` only; opens no path
                    "rename/fs.rs::partial_options",
                    // fsyncs the parent folder after a checked write or rename
                    "rename/fs.rs::sync_parent",
                    // low-level Trash / OS-handle helpers (RealBin::erase and put_back check write roots on user paths)
                    "trash.rs::link_no_replace",
                    "trash.rs::id",
                    "trash.rs::entry_id",
                    "trash.rs::list",
                    "trash.rs::open_folder",
                    "trash.rs::taken_away",
                    "trash_job.rs::open_link",
                    "trash_job.rs::of",
                    "trash_job.rs::disk_of",
                    // Windows handle identity helper used inside `walk`, which checks read roots
                    "walk.rs::same_entry",
                    // internal anti-overwrite safety guard protecting catalogued originals (returns no paths or contents)
                    "originals.rs::resolve_symlinks",
                    // export record journal and folder lock: they work on the export folder that `place` has already checked
                    // (`check_write` / `check_write_container` before any record or lock is touched)
                    "export/place.rs::lock_file",
                    "export/place.rs::replace_untouched",
                    "export/record.rs::read",
                    "export/record.rs::read_up_to",
                    "export/record.rs::make",
                    "export/record.rs::hold",
                    "export/record.rs::replace",
                    "export/record.rs::id_in_library",
                    "export/record.rs::new_id",
                    "export/record.rs::append<'a>",
                ];
                if LIBRARY_OR_PRIVATE.contains(&qualified.as_str()) {
                    continue;
                }
                if opens_files(&body) && !holds_a_check(&body) {
                    unchecked.push(qualified);
                }
            }
        }
        assert!(stale_own.is_empty(), "OWN_FOLDERS lists files that do not open files: {stale_own:?}");
        assert!(unchecked.is_empty(), "these functions open files with no automation root check: {unchecked:?}");
    }

    /// A path inside an object, and a path that is not a string, are both checked.
    #[test]
    fn a_path_inside_an_object_is_checked_and_a_non_string_is_refused() {
        let (base, roots) = roots("object");
        let outside = base.join("outside/x").to_string_lossy().into_owned();
        confine(Some(&roots), || {
            let nested = json!({"paths": [{"path": outside}]});
            // `paths` is the declared parameter; the object inside the list is still a path.
            assert!(check_command("library.import", &nested).unwrap_err().contains("automation"));
            // the backup folder is probed while the import is set up, so it is asked about before that
            let backup = json!({"paths": [], "mode": "copy", "backup": base.join("elsewhere").to_string_lossy()});
            assert!(check_command("library.import", &backup).unwrap_err().contains("automation"));
            assert!(check_command("library.import", &json!({"paths": [1]})).unwrap_err().contains("must be a string"));
        });
        let _ = std::fs::remove_dir_all(&base);
    }
}
