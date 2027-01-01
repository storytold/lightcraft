//! The menu bar model: File, Edit, View, Photo, Window, Help, generated from the command registry
//! (engine commands with menu paths + [`crate::menus::ui_commands`]) with live labels, shortcuts,
//! enabled and checked state.
//!
//! One model drives every menu surface: the native macOS menu bar (built by the desktop host), the
//! in-window menu bar (web, Windows, Linux — [`show_in_window`]) and the control channel
//! (`ui.menu.tree`). Items are a command id plus parameters, run through [`run_item`] so they
//! behave exactly like their keyboard shortcuts.

use craft::theme::TypeRole;
use serde::Serialize;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::menus::MenuEntry;
use crate::panels::trash_files;
use crate::state::{Dialog, RightPanel, ViewMode};

mod album_destinations;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MenuNode {
    Item {
        id: String,
        #[serde(skip_serializing_if = "Value::is_null")]
        params: Value,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        shortcut: Option<String>,
        enabled: bool,
        /// `Some` for toggles and radio-style choices.
        #[serde(skip_serializing_if = "Option::is_none")]
        checked: Option<bool>,
    },
    Separator,
    Submenu {
        /// A stable identity for a user-named submenu. Its label is data, not a translation key.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        label: String,
        children: Vec<MenuNode>,
    },
}

impl MenuNode {
    /// `id|params` — a stable key for one item (native menu ids).
    pub fn key(id: &str, params: &Value) -> String {
        if params.is_null() { id.to_string() } else { format!("{id}|{params}") }
    }
}

/// User-named submenus keep their names in every UI language, including native menus.
pub fn display_submenu_label<'a>(id: Option<&str>, label: &'a str) -> &'a str {
    if id.and_then(|id| id.strip_prefix("albumFolder:")).is_some_and(|id| id.parse::<u64>().is_ok() && id.bytes().all(|b| b.is_ascii_digit())) {
        label
    } else {
        crate::i18n::tr(label)
    }
}

/// User-defined names in parameterized menus are data, not message keys.
pub fn display_item_label<'a>(id: &str, params: &Value, label: &'a str) -> &'a str {
    if matches!(id, "metadata.applyPreset" | "album.addPhotos" | "label.applySet")
        || (id == "app.export" && params.get("preset").is_some())
        || (id == "app.openLibrary" && params.get("path").is_some())
        || (id == "app.recentLibraries" && params.get("remove").is_some())
    {
        label
    } else {
        crate::i18n::command_label(id, label)
    }
}

/// Whether AppKit offers a shortcut to its menu instead of the window. Plain letters stay
/// with egui even when the native menu displays them as key equivalents.
pub fn native_menu_delivers(sc: &str) -> bool {
    sc.split('+').any(|part| matches!(part, "Cmd" | "Ctrl") || part.strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok()))
}

/// Native label and accelerator for a menu row. A grid row may borrow the cycle key as a
/// hint, but must not consume a modified key and turn cycling into direct grid selection.
/// Delete Permanently borrows Delete's key the same way: as an accelerator it would bypass
/// what egui checks before the key deletes anything.
/// AppKit has no separate shortcut-hint column: borrowed native-owned keys are appended to
/// the translated label instead, leaving their dispatch with egui. Ordinary G stays in the
/// native key-equivalent column because AppKit never hands it to the menu.
pub fn native_item_presentation<'a>(
    keymap: &crate::shortcuts::Keymap,
    id: &str,
    params: &Value,
    label: &str,
    shortcut: Option<&'a str>,
) -> (String, Option<&'a str>) {
    let label = display_item_label(id, params, label);
    let borrowed =
        matches!(id, "view.photoGrid" | "view.squareGrid" | "photo.deletePermanently") && shortcut != crate::shortcuts::shortcut_of(keymap, id);
    match shortcut.filter(|sc| borrowed && native_menu_delivers(sc)) {
        Some(sc) => (format!("{label} ({})", shortcut_text(sc, true)), None),
        None => (label.to_string(), shortcut),
    }
}

/// Cache key for native menu structure and effective accelerator ownership. A transfer from
/// a direct grid binding to a borrowed cycle hint must rebuild native handles and republish
/// their owned shortcuts even when the visible menu model is identical.
pub fn native_menu_structure(bar: &[(String, Vec<MenuNode>)], keymap: &crate::shortcuts::Keymap) -> String {
    /// Prefix variable-sized fields with their byte length or element count.
    fn size(out: &mut String, value: usize) {
        out.push_str(&value.to_string());
        out.push(':');
    }
    /// User text may contain any structural marker, so delimiters alone cannot frame it.
    fn text(out: &mut String, value: &str) {
        size(out, value.len());
        out.push_str(value);
    }
    /// Preserve the distinction between an absent value and an explicitly empty value.
    fn optional_text(out: &mut String, value: Option<&str>) {
        match value {
            Some(value) => {
                out.push('1');
                text(out, value);
            }
            None => out.push('0'),
        }
    }
    /// Add stable identities and effective native keys. The native host syncs live item labels,
    /// enabled state and checked values in place, so those do not trigger a rebuild.
    fn walk(n: &[MenuNode], out: &mut String, keymap: &crate::shortcuts::Keymap) {
        size(out, n.len());
        for x in n {
            match x {
                MenuNode::Item { id, params, label, checked, shortcut, .. } => {
                    out.push('i');
                    text(out, id);
                    text(out, &params.to_string());
                    out.push(if checked.is_some() { 'c' } else { 'i' });
                    optional_text(out, shortcut.as_deref());
                    // A key can change owners while both visible hints stay identical.
                    optional_text(out, native_item_presentation(keymap, id, params, label, shortcut.as_deref()).1);
                }
                MenuNode::Separator => out.push('-'),
                MenuNode::Submenu { id, label, children } => {
                    out.push('s');
                    optional_text(out, id.as_deref());
                    text(out, label);
                    walk(children, out, keymap);
                }
            }
        }
    }
    let mut s = String::new();
    text(&mut s, crate::i18n::language().code());
    size(&mut s, bar.len());
    for (t, items) in bar {
        text(&mut s, t);
        walk(items, &mut s, keymap);
    }
    s
}

/// Top-level menus in order (the macOS app menu is added by the host).
pub const MENUS: &[&str] = &["File", "Edit", "View", "Photo", "Window", "Help"];

/// Order and grouping per menu: command ids, `---` separators and `@Submenu` placeholders. Every
/// command with a menu path has a slot here, or its submenu does (a test checks it); an entry left
/// out would still be appended at the end of its menu, before any [`LAST`] item.
const LAYOUT: &[(&str, &[&str])] = &[
    (
        "File",
        &[
            "file.addPhotos",
            "file.addFolder",
            "@Import from Device",
            "file.importImmich",
            "file.importLightroom",
            "---",
            "app.newLibrary",
            "app.openLibrary",
            "@Open Recent Library",
            "file.backupLibrary",
            "file.restoreLibrary",
            "file.findMissing",
            "file.findMissingOnOtherDrives",
            "library.compact",
            "---",
            "dialog.newAlbum",
            "dialog.newFolder",
            "dialog.smartAlbum",
            "dialog.newSmartAlbum",
            "---",
            "file.importPresets",
            "file.exportPresets",
            "file.importKeywords",
            "file.exportKeywords",
            "---",
            "dialog.export",
            "app.copyPhoto",
            "app.exportPrevious",
            "@Export with Preset",
            "---",
            "dialog.print",
            "dialog.contactSheet",
            "---",
            "library.toggleAutoWriteXmp",
            "@Previews",
            "---",
            "app.quit",
        ],
    ),
    (
        "Edit",
        &[
            "edit.undo",
            "edit.redo",
            "---",
            "develop.copy",
            "dialog.copySettings",
            "develop.paste",
            "dialog.pasteSettings",
            "develop.pastePrevious",
            "develop.sync",
            "develop.autoSync",
            "---",
            "library.selectAll",
            "library.selectNone",
            "library.selectOnlyActive",
            "@Select by",
            "---",
            "view.focusSearch",
            "---",
            "app.settings",
            "@Language",
        ],
    ),
    (
        "View",
        &[
            "view.photoGrid",
            "view.squareGrid",
            "view.detail",
            "view.compare",
            "view.survey",
            "view.reference",
            "view.people",
            "---",
            "@Grid Info",
            "view.thumbSizeUp",
            "view.thumbSizeDown",
            "@Sort",
            "@Stacks",
            "view.filterBar",
            "library.toggleFilters",
            "library.clearFilter",
            "library.showHidden",
            "---",
            "view.zoomIn",
            "view.zoomOut",
            "view.zoomToggle",
            "view.zoomFit",
            "view.zoom100",
            "---",
            "view.clipping",
            "view.visualizeHdr",
            "view.softProof",
            "view.visualizeSpots",
            "---",
            "@Loupe Overlay",
            "@Before/After",
            "@Mask Overlay",
            "@Tool Overlay",
            "@Crop Overlay",
            "---",
            "@Compare Options",
            "---",
            "view.fullScreenPreview",
            "view.lightsOut",
            "view.enterFullScreen",
            "@Slideshow",
            "---",
            "@Appearance",
        ],
    ),
    (
        "Photo",
        &[
            "@Edit In",
            "@Add to Album",
            "photo.addToLibrary",
            "---",
            "@Set Rating",
            "@Set Flag",
            "@Set Color Label",
            "view.autoAdvance",
            "dialog.cull",
            "library.findSimilar",
            "---",
            "photo.rotateLeft",
            "photo.rotateRight",
            "photo.flipHorizontal",
            "photo.flipVertical",
            "---",
            "version.create",
            "photo.virtualCopy",
            "photo.duplicate",
            "@Stack",
            "@Photo Merge",
            "photo.convertToDng",
            "---",
            "develop.auto",
            "develop.autoFix",
            "develop.treatment",
            "photo.convertNegative",
            "develop.reset",
            "develop.matchExposure",
            "develop.updateProcess",
            "dialog.createPreset",
            "---",
            "@Metadata",
            "app.showInFinder",
            "app.showInFolders",
            "photo.showInMap",
            "dialog.rename",
            "photo.reload",
            "tool.enablePainting",
            "---",
            "photo.hide",
            "album.removePhotos",
            "photo.delete",
            "photo.restore",
            "photo.deletePermanently",
            "library.emptyRecentlyDeleted",
            "dialog.trashFiles",
        ],
    ),
    (
        "Window",
        &[
            "panel.edit",
            "panel.profiles",
            "panel.crop",
            "panel.remove",
            "panel.masking",
            "panel.redeye",
            "---",
            "panel.presets",
            "panel.versions",
            "panel.activity",
            "panel.info",
            "panel.keywords",
            "panel.bursts",
            "---",
            "@Edit Sections",
            "@Tools",
            "@Map",
            "---",
            "view.leftPanel",
            "view.rightPanel",
            "view.allPanels",
            "@Sidebar Sections",
            "view.photoCounts",
            "view.filmstrip",
            "view.histogram",
            "view.pixelValues",
            "view.vectorscope",
            "view.waveform",
            "view.navigator",
            "---",
            "view.secondWindow",
            "ui.dock.reset",
        ],
    ),
    (
        "Help",
        &[
            "app.discord",
            "app.feedback",
            "app.reportBug",
            "---",
            "app.website",
            "app.github",
            "app.artcraft",
            "---",
            "app.help",
            "app.whatsNew",
            "app.shortcuts",
            "app.systemInfo",
            "app.openLogFolder",
            "@Debug",
            "---",
            "app.checkForUpdates",
            "app.about",
        ],
    ),
];

/// Order and grouping inside submenus: (menu, submenu, slots). Slots are as in [`LAYOUT`] (ids of
/// entries with that submenu path, `---`, `@Nested` submenus), plus `*` for the parameterized
/// items [`expanded`] builds. A submenu without a row here lists those first, then its entries.
const SUBMENUS: &[(&str, &str, &[&str])] = &[
    ("View", "Sort", &["*", "---", "library.refresh", "library.holdView"]),
    ("View", "Appearance", &["*", "---", "@Loupe Background"]),
    ("View", "Loupe Overlay", &["view.infoOverlay", "view.viewOptions", "view.focusPoint", "view.zoomToFocus", "view.faceBoxes", "---", "*"]),
    (
        "View",
        "Before/After",
        &[
            "view.showOriginal",
            "view.beforeAfter",
            "view.beforeAfterSplit",
            "view.beforeAfterTopBottom",
            "view.beforeAfterSplitTopBottom",
            "---",
            "beforeAfter.copyAfterToBefore",
            "beforeAfter.copyBeforeToAfter",
            "beforeAfter.swap",
            "beforeAfter.resetBefore",
        ],
    ),
    ("View", "Mask Overlay", &["view.maskEffects", "---", "view.maskOverlay", "view.maskOverlayAll", "view.maskPins", "---", "*"]),
    (
        "Photo",
        "Metadata",
        &[
            "dialog.allMetadata",
            "photo.copyMetadata",
            "photo.pasteMetadata",
            "@Metadata Preset",
            "---",
            "photo.saveMetadataToFile",
            "photo.readMetadataFromFile",
            "photo.readFocusPoints",
            "---",
            "dialog.captureTime",
            "photo.tagFromTracklog",
            "map.copyCoordinates",
            "map.pasteCoordinates",
            "photo.removeGps",
            "metadata.reverseGeocode",
            "metadata.fillLocations",
            "metadata.downloadPlaceNames",
            "---",
            "faces.detect",
        ],
    ),
];

/// Items that always end their menu in their own separator group (Quit is the last item of the
/// in-window File menu).
const LAST: &[&str] = &["app.quit"];

/// Registry entries that are reached another way: parameterized commands and the items of
/// hand-built submenus are made by [`expanded`]; the others duplicate a dialog command.
const HIDDEN: &[&str] = &[
    "photo.rate",
    "photo.flag",
    "photo.pick",
    "photo.reject",
    "photo.unflag",
    "photo.label",
    "photo.clearLabel",
    "library.sort",
    "library.shuffle",
    // View ▸ Sort: built by hand there, after Custom Order
    "album.moveEarlier",
    "album.moveLater",
    "album.addPhotos",
    "album.create",
    "library.import",
    "preset.create",
    // File ▸ Previews ▸ Discard Preview Cache
    "library.clearPreviews",
    // View ▸ Loupe Overlay
    "view.chooseLayoutImage",
    "view.layoutImage",
    // View ▸ Mask Overlay (each mode and colour, then the cycle item)
    "view.maskOverlayMode",
    "view.maskOverlayColor",
    // Window ▸ Map: `map_menu` builds Lock Markers and the filter bar; `view.map` is Map View
    // there (⌘⌥3), and `map.lock` is Lock Markers' older name (View has no room: 40 rows)
    "map.lockMarkers",
    "map.lock",
    "map.filterBar",
    "view.toggleMapFilter",
    "view.map",
];

/// The selection includes a photo in Recently Deleted.
pub(crate) fn selection_deleted(app: &LightcraftApp) -> bool {
    let s = &app.session;
    s.selection.ids.iter().copied().chain(s.selection.active).any(|id| s.catalog.photo(id).is_some_and(|p| p.deleted))
}

/// Items only some hosts have are left out of the others' menus (the web build's library backup);
/// Restore and Delete Permanently replace Delete for photos in Recently Deleted.
fn host_supports(app: &LightcraftApp, id: &str) -> bool {
    match id {
        // Nightly is updated by the ArtCraft Launcher: the Help item would query the stable feed.
        "app.checkForUpdates" => !crate::channel::is_nightly(),
        "app.newLibrary" | "app.openLibrary" => app.services.picker.is_some() || app.services.pick_folder.is_some(),
        "file.importLightroom" => app.services.picker.is_some() || app.services.pick_lightroom_catalog.is_some(),
        "file.backupLibrary" => app.services.backup_library.is_some(),
        "file.restoreLibrary" => app.services.restore_library.is_some(),
        "photo.restore" | "photo.deletePermanently" => selection_deleted(app),
        "photo.delete" => trash_files::local_delete(app) || !selection_deleted(app),
        "photo.deletePairJpegs" => !trash_files::local_delete(app) && !selection_deleted(app),
        // only in an album that holds its photos (not a smart one)
        "album.removePhotos" => in_normal_album(app) && !selection_deleted(app),
        // only where the trash is on screen
        "library.emptyRecentlyDeleted" => app.session.source == lightcraft_engine::LibrarySource::RecentlyDeleted,
        // (not where there is no Trash to move files to: Windows and the browser)
        "dialog.trashFiles" => trash_files::available() && !trash_files::in_local_folder(app),
        _ => true,
    }
}

/// The library shows an album that holds its photos (not a smart album, not a folder of albums).
pub(crate) fn in_normal_album(app: &LightcraftApp) -> bool {
    match app.session.source {
        lightcraft_engine::LibrarySource::Album(a) => app.session.catalog.album(a).is_some_and(|a| !a.folder && !a.is_smart()),
        _ => false,
    }
}

/// The Map view's commands, under Window ▸ Map's panel toggles (Lightroom Classic has a Map module
/// with its own menus; LightCraft has one menu bar for every view, so they gather there, greyed
/// outside the Map view; View has no room left under the 40-row limit). Each item runs its
/// command, as its key does (the keys shown are the Map view's: ⌘K, H, O, `\`, `=` / `-`).
/// (After PR #921's map menu, Jason Baldwin.)
fn map_menu(app: &LightcraftApp) -> Vec<MenuNode> {
    use crate::panels::map::LocationFilterChoice;
    let u = &app.ui;
    let in_map = u.view == ViewMode::Map;
    let entry = |id: &str, label: &str, key: Option<&str>, enabled: bool| {
        let checked = checked(app, id);
        item(id, Value::Null, label, key, enabled, checked)
    };
    let filter = LocationFilterChoice::ALL
        .into_iter()
        .map(|(mode, label)| item("map.locationFilter", json!({"mode": mode.id()}), label, None, in_map, Some(u.map.filter == mode)))
        .collect();
    let track = app.session.map.track.is_some();
    vec![
        entry("map.fit", "Fit to Photos", Some("Cmd+0"), in_map),
        entry("map.zoomIn", "Zoom In on Map", Some("="), in_map),
        entry("map.zoomOut", "Zoom Out on Map", Some("-"), in_map),
        MenuNode::Separator,
        entry("map.showPins", "Map Pins", Some("H"), in_map),
        entry("map.lockMarkers", "Lock Markers", Some("Cmd+K"), in_map),
        item("map.filterBar", Value::Null, "Location Filter Bar", Some("\\"), in_map, Some(u.map.show_filter_bar)),
        MenuNode::Submenu { id: None, label: "Location Filter".into(), children: filter },
        MenuNode::Separator,
        MenuNode::Submenu {
            id: None,
            label: "Saved Locations".into(),
            children: vec![
                entry("map.location.new", "New Location…", None, in_map),
                entry("map.showLocations", "Saved Locations List", Some("O"), in_map),
            ],
        },
        MenuNode::Submenu {
            id: None,
            label: "Tracklog".into(),
            children: vec![
                entry("map.loadTrackLog", "Load Tracklog…", None, true),
                entry("map.trackLog.autoTag", "Auto-Tag Photos from Map Tracklog", None, in_map && track),
                entry("map.trackLog.setOffset", "Set Time Zone Offset…", None, track),
                entry("map.trackLog.fit", "Fit Map to Tracklog", None, in_map && track),
                item("map.trackLog", json!({"clear": true}), "Clear Tracklog", None, track, None),
            ],
        },
        MenuNode::Separator,
        entry("map.settings", "Map Tiles…", None, true),
    ]
}

fn item(id: &str, params: Value, label: impl Into<String>, shortcut: Option<&str>, enabled: bool, checked: Option<bool>) -> MenuNode {
    MenuNode::Item { id: id.into(), params, label: label.into(), shortcut: shortcut.map(str::to_string), enabled, checked }
}

/// Checked state of toggles and radio items.
pub fn checked(app: &LightcraftApp, id: &str) -> Option<bool> {
    let u = &app.ui;
    let panel = |p: RightPanel| Some(u.right == p);
    match id {
        "develop.autoSync" => Some(app.session.auto_sync),
        "view.photoCounts" => Some(u.show_counts),
        "view.secondWindow" => Some(u.second_window),
        "view.photoGrid" => Some(u.view == ViewMode::PhotoGrid),
        "view.squareGrid" => Some(u.view == ViewMode::SquareGrid),
        "view.detail" => Some(u.view == ViewMode::Detail),
        "view.compare" => Some(u.view == ViewMode::Compare),
        "compare.topBottom" => Some(u.compare_top_bottom),
        "view.survey" => Some(u.view == ViewMode::Survey),
        "view.people" => Some(u.view == ViewMode::People),
        "view.map" | "panel.map" => Some(u.view == ViewMode::Map),
        "map.navigator" => Some(u.map.navigator_open),
        "map.filterBar" | "view.toggleMapFilter" => Some(u.map.show_filter_bar),
        "map.legend" => Some(u.map.legend_open),
        "map.lock" | "map.toggleLock" | "map.lockMarkers" => Some(u.map.locked),
        "map.showPins" => Some(u.map.show_pins),
        "map.showLocations" => Some(u.map.navigator_open),
        "view.reference" => Some(u.view == ViewMode::Reference),
        "view.leftPanel" => Some(u.left_panel),
        "view.rightPanel" => Some(u.right != RightPanel::None),
        "view.allPanels" => Some(u.all_panels_hidden()),
        "view.faceBoxes" => Some(u.face_boxes),
        "view.focusPoint" => Some(u.settings.focus_point),
        "view.zoomToFocus" => Some(u.settings.zoom_to_focus),
        "view.filmstrip" => Some(u.filmstrip),
        "view.frameRate" => Some(u.frame_rate),
        "view.histogram" => Some(u.histogram),
        "view.pixelValues" => Some(u.pixel_values),
        c if crate::panels::scopes::command_checked(u, c).is_some() => crate::panels::scopes::command_checked(u, c),
        "view.clipping" => Some(u.show_clipping.any()),
        "view.compositionGrid" => Some(u.composition_grid),
        "view.visualizeHdr" => Some(u.hdr_visualize),
        "view.softProof" => Some(u.soft_proof),
        "view.maskOverlay" => Some(u.mask_overlay),
        "view.maskEffects" => Some(!app.mask_effects_hidden()),
        "view.maskOverlayAll" => Some(u.mask_overlay_all),
        "view.maskPins" => Some(u.mask_pins),
        "view.showOriginal" => Some(u.before_after == crate::state::BeforeAfter::Original),
        "view.beforeAfter" => Some(u.before_after == crate::state::BeforeAfter::SideBySide),
        "view.beforeAfterSplit" => Some(u.before_after == crate::state::BeforeAfter::Split),
        "view.beforeAfterTopBottom" => Some(u.before_after == crate::state::BeforeAfter::TopBottom),
        "view.beforeAfterSplitTopBottom" => Some(u.before_after == crate::state::BeforeAfter::SplitTopBottom),
        "view.autoAdvance" => Some(u.auto_advance),
        "view.filterBar" => Some(u.filter_bar),
        "view.timeline" => Some(u.filter_bar && u.timeline.is_some()),
        "library.toggleFilters" => Some(!app.session.filters_off()),
        "view.soloSections" => Some(u.single_panel),
        "view.navigator" => Some(u.navigator),
        "view.layoutImage" => Some(u.layout_image.show && !u.layout_image.path.trim().is_empty()),
        "library.holdView" => Some(app.session.hold_view),
        "stack.keepRawJpegPairs" => Some(app.session.import_defaults.pair_raw_jpeg),
        "view.fullScreenPreview" => Some(u.fullscreen),
        "view.lightsOut" => Some(u.lights_out != crate::state::LightsOut::On),
        // macOS says it in the label instead (`live_label`), as AppKit's own row does
        "view.enterFullScreen" => (!cfg!(target_os = "macos")).then_some(app.window_is_fullscreen),
        "panel.edit" => panel(RightPanel::Edit),
        "panel.profiles" => panel(RightPanel::Profiles),
        "panel.crop" => panel(RightPanel::Crop),
        "panel.remove" => panel(RightPanel::Remove),
        "panel.masking" => panel(RightPanel::Masking),
        "panel.redeye" => panel(RightPanel::RedEye),
        "panel.negative" => panel(RightPanel::Negative),
        "panel.versions" => panel(RightPanel::Versions),
        "panel.activity" => panel(RightPanel::Activity),
        "panel.info" => panel(RightPanel::Info),
        "panel.keywords" => panel(RightPanel::Keywords),
        "panel.bursts" => panel(RightPanel::Bursts),
        "panel.presets" => Some(u.presets),
        "library.toggleAutoWriteXmp" => Some(app.session.xmp.auto_write),
        _ => None,
    }
}

/// The macOS window full-screen row's label while the window is full screen: a message key that
/// [`live_label`] returns untranslated, like the row's own label, and [`display_item_label`]
/// translates. No `tr("…")` literal names it, so the translation-gaps report lists it from here.
pub(crate) const EXIT_FULL_SCREEN: &str = "Exit Full Screen";

/// Labels that follow the state ("Undo Exposure", "Delete 3 Photos").
fn live_label(app: &LightcraftApp, id: &str, label: &str) -> String {
    let n = app.session.selection.ids.len();
    match id {
        "edit.undo" => app
            .session
            .undo
            .last()
            .map(|e| crate::i18n::tr_format!("Undo {}", crate::i18n::tr(crate::undo_label_text(&e.label))))
            .unwrap_or_else(|| "Undo".into()),
        "edit.redo" => app
            .session
            .redo
            .last()
            .map(|e| crate::i18n::tr_format!("Redo {}", crate::i18n::tr(crate::undo_label_text(&e.label))))
            .unwrap_or_else(|| "Redo".into()),
        "photo.delete" if trash_files::local_delete(app) => trash_files::MENU_LABEL.into(),
        "photo.delete" if n > 1 => crate::i18n::tr_format!("Delete {n} Photos", n = n),
        "photo.hide" if n > 1 => crate::i18n::tr_format!("Hide {n} Photos Until Restart", n = n),
        "photo.virtualCopy" if n > 1 => crate::i18n::tr_format!("Create {n} Virtual Copies", n = n),
        "dialog.rename" if n > 1 => crate::i18n::tr_format!("Rename {n} Photos…", n = n),
        "app.showInFinder" => crate::i18n::tr(crate::menus::reveal_label()).to_string(),
        "view.enterFullScreen" if cfg!(target_os = "macos") && app.window_is_fullscreen => EXIT_FULL_SCREEN.into(),
        _ => label.to_string(),
    }
}

/// The parameterized submenus.
/// The params of Build Standard-Sized Previews: automatic builds at the standard 2560 px (not the engine's
/// 2048 px minimum, so a typical fit view needn't render again), or as big as the loupe on this screen shows
/// photos when that is more; a chosen limit is used as is. The background preparation builds at least at the same
/// size ([`crate::state::AppSettings::standard_build_edge`], on Automatic rounded up to the next 512 px step so a
/// resize finds its previews), so this build skips what it made (#3947).
pub(crate) fn standard_build_params(settings: &crate::state::AppSettings, loupe_edge: usize) -> Value {
    json!({"size": "standard", "edge": settings.standard_build_edge(loupe_edge)})
}

pub(crate) fn expanded(app: &LightcraftApp, name: &str) -> Option<Vec<MenuNode>> {
    let active = app.session.active().and_then(|id| app.session.catalog.photo(id).cloned());
    let has = active.is_some();
    Some(match name {
        "Previews" => {
            // (the background preparation's build gives way to one asked for here)
            let running = app.session.preview_build.as_ref().is_some_and(|b| b.running() && !b.background);
            let stoppable = app.session.preview_build.as_ref().is_some_and(|b| b.running());
            let standard = standard_build_params(&app.ui.settings, app.session.loupe_edge);
            let scope = if app.session.selection.ids.len() > 1 { "Selected" } else { "Visible" };
            vec![
                item(
                    "library.buildPreviews",
                    standard,
                    crate::i18n::tr_format!("Build Standard-Sized Previews ({scope})", scope = crate::i18n::tr(scope)),
                    None,
                    !running,
                    None,
                ),
                item(
                    "library.buildPreviews",
                    json!({"size": "full"}),
                    crate::i18n::tr_format!("Build 1:1 Previews ({scope})", scope = crate::i18n::tr(scope)),
                    None,
                    !running,
                    None,
                ),
                item("library.cancelPreviews", Value::Null, "Stop Building Previews", None, stoppable, None),
                MenuNode::Separator,
                // (read and written on a worker thread: the originals may be on a slow drive)
                item(
                    "library.smartPreviews",
                    json!({"background": true}),
                    crate::i18n::tr_format!("Build Smart Previews ({scope})", scope = crate::i18n::tr(scope)),
                    None,
                    app.session.media.smart_dir.is_some() && !running,
                    None,
                ),
                item(
                    "library.smartPreviews",
                    json!({"discard": true, "background": true}),
                    crate::i18n::tr_format!("Discard Smart Previews ({scope})", scope = crate::i18n::tr(scope)),
                    None,
                    app.session.media.smart_dir.is_some() && !running,
                    None,
                ),
                MenuNode::Separator,
                item(
                    "library.clearPreviews",
                    Value::Null,
                    "Discard Preview Cache",
                    crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "library.clearPreviews"),
                    true,
                    None,
                ),
            ]
        }
        "Set Rating" => (0..=5u8)
            .map(|r| {
                let label = if r == 0 { "None".to_string() } else { "★".repeat(r as usize) };
                let sc = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, &format!("photo.rate{r}"));
                item("photo.rate", json!({"rating": r}), label, sc, has, Some(active.as_ref().is_some_and(|p| p.rating == r)))
            })
            .collect(),
        "Set Flag" => [
            ("pick", "Pick", "P", lightcraft_catalog::Flag::Pick),
            ("reject", "Reject", "X", lightcraft_catalog::Flag::Reject),
            ("none", "Unflagged", "U", lightcraft_catalog::Flag::None),
        ]
        .into_iter()
        .map(|(f, label, sc, flag)| {
            item("photo.flag", json!({"flag": f}), label, Some(sc), has, Some(active.as_ref().is_some_and(|p| p.flag == flag)))
        })
        .collect(),
        "Set Color Label" => {
            let mut v: Vec<MenuNode> = lightcraft_catalog::ColorLabel::ALL
                .iter()
                .zip([Some("photo.labelRed"), Some("photo.labelYellow"), Some("photo.labelGreen"), Some("photo.labelBlue"), None])
                .map(|(l, key)| {
                    let sc = key.and_then(|id| crate::shortcuts::shortcut_of(&app.ui.settings.keymap, id));
                    let name = format!("{l:?}");
                    let label = match app.session.catalog.custom_label_name(*l) {
                        Some(custom) => format!("{custom} ({})", crate::i18n::tr(&name)),
                        None => name.clone(),
                    };
                    // (`toggle`: the menu's own, taken off in `run_item`)
                    item(
                        "photo.label",
                        json!({"label": name.to_lowercase(), "toggle": true}),
                        label,
                        sc,
                        has,
                        Some(active.as_ref().is_some_and(|p| p.label == Some(*l))),
                    )
                })
                .collect();
            v.push(MenuNode::Separator);
            let clear_key = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "photo.clearLabel");
            v.push(item("photo.clearLabel", Value::Null, "None", clear_key, has, Some(active.as_ref().is_some_and(|p| p.label.is_none()))));
            v.push(MenuNode::Separator);
            // label sets: each a checkable item; Edit… names them
            let sets = lightcraft_engine::cmd::manage::label_sets_json(&app.session);
            let current = sets["current"].as_str().map(str::to_string);
            for set in sets["sets"].as_array().into_iter().flatten() {
                let name = set["name"].as_str().unwrap_or_default();
                v.push(item(
                    "label.applySet",
                    json!({"name": name}),
                    format!("{}: {name}", crate::i18n::tr("Label Set")),
                    None,
                    true,
                    Some(current.as_deref() == Some(name)),
                ));
            }
            v.push(item("dialog.labelNames", Value::Null, "Edit Label Names…", None, true, None));
            v
        }
        "Sidebar Sections" => {
            // one checkable item per section, in the order the sidebar lists them
            let layout = &app.ui.sidebar;
            let mut v: Vec<MenuNode> = layout
                .sections()
                .iter()
                .filter(|s| s.id.available())
                .map(|s| item("view.sidebarSection", json!({"section": s.id.id()}), s.id.title(), None, true, Some(!s.hidden)))
                .collect();
            v.push(MenuNode::Separator);
            v.push(item("view.sidebarReset", Value::Null, "Reset Sidebar Sections", None, !layout.is_default(), None));
            v
        }
        "Appearance" => {
            use crate::state::AppearanceMode;
            use crate::theme::ThemeKind;
            let s = &app.ui.settings;
            let mut v: Vec<MenuNode> = [
                ("auto", "Sync with System", AppearanceMode::Auto),
                ("light", "Light Mode", AppearanceMode::Light),
                ("dark", "Dark Mode", AppearanceMode::Dark),
            ]
            .into_iter()
            .map(|(mode, label, m)| item("view.appearance", json!({"mode": mode}), label, None, true, Some(s.appearance_mode == m)))
            .collect();
            v.push(item("view.appearance", Value::Null, "Next Appearance Mode", None, true, None));
            // the saved theme of each family is checked
            for group in [[ThemeKind::Charcoal, ThemeKind::Midnight], [ThemeKind::Silver, ThemeKind::Paper]] {
                v.push(MenuNode::Separator);
                for k in group {
                    let on = if k.is_dark() { s.dark_theme.kind() == k } else { s.light_theme.kind() == k };
                    v.push(item("view.theme", json!({"theme": k.id()}), k.label(), None, true, Some(on)));
                }
            }
            v
        }
        "Loupe Background" => loupe_background_items(app.ui.settings.loupe_background),
        "Loupe Overlay" => {
            // Lightroom Classic's View ▸ Loupe Overlay ▸ Layout Image: choose the graphic, show it,
            // and how opaque it is and how dark the photo is outside it
            let li = &app.ui.layout_image;
            let chosen = !li.path.trim().is_empty();
            let mut v = vec![
                item("view.chooseLayoutImage", Value::Null, "Choose Layout Image…", None, true, None),
                item(
                    "view.layoutImage",
                    Value::Null,
                    "Layout Image",
                    crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "view.layoutImage"),
                    chosen,
                    Some(li.show && chosen),
                ),
                MenuNode::Separator,
            ];
            let near = |a: f32, b: f32| (a - b).abs() < 0.005;
            for step in crate::state::LayoutImage::OPACITY_STEPS {
                let label = format!("{} {:.0}%", crate::i18n::tr("Opacity"), step * 100.0);
                v.push(item("view.layoutImageOpacity", json!({"opacity": step}), label, None, chosen, Some(near(li.opacity, step))));
            }
            v.push(MenuNode::Separator);
            for step in crate::state::LayoutImage::MATTE_STEPS {
                let label =
                    if step == 0.0 { crate::i18n::tr("No Matte").to_string() } else { format!("{} {:.0}%", crate::i18n::tr("Matte"), step * 100.0) };
                v.push(item("view.layoutImageMatte", json!({"matte": step}), label, None, chosen, Some(near(li.matte, step))));
            }
            v
        }
        "Mask Overlay" => {
            // each mode and colour of the Masking panel's overlay, then the item that steps on
            use lightcraft_engine::pipeline::MaskView;
            let mode = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
            let mut v: Vec<MenuNode> = MaskView::ALL
                .into_iter()
                .map(|m| item("view.maskOverlayMode", json!({"mode": m.name()}), m.label(), None, true, Some(m == mode)))
                .collect();
            let keymap = &app.ui.settings.keymap;
            v.push(item(
                "view.maskOverlayMode",
                Value::Null,
                "Cycle Mask Overlay Mode",
                crate::shortcuts::shortcut_of(keymap, "view.maskOverlayMode"),
                true,
                None,
            ));
            v.push(MenuNode::Separator);
            let colors = crate::panels::masking::OVERLAY_COLORS.into_iter().zip(crate::panels::masking::OVERLAY_COLOR_NAMES);
            let custom = app.ui.overlay_custom_color().map(|c| (c, "Custom"));
            v.extend(colors.chain(custom).map(|(c, name)| {
                let hex = format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
                item("view.maskOverlayColor", json!({"color": hex}), name, None, true, Some(app.ui.mask_overlay_color == c))
            }));
            v.push(item(
                "view.maskOverlayColor",
                Value::Null,
                "Cycle Mask Overlay Color",
                crate::shortcuts::shortcut_of(keymap, "view.maskOverlayColor"),
                true,
                None,
            ));
            v
        }
        "Tool Overlay" => {
            // when the spot and mask pins show; the last item steps to the next mode (Shift+H)
            use crate::state::ToolOverlay;
            let mut v: Vec<MenuNode> = ToolOverlay::ALL
                .into_iter()
                .map(|m| item("view.toolOverlay", json!({"mode": m.name()}), m.label(), None, true, Some(app.ui.tool_overlay == m)))
                .collect();
            v.push(MenuNode::Separator);
            let shortcut = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "view.toolOverlay");
            v.push(item("view.toolOverlay", Value::Null, "Cycle Tool Overlay", shortcut, true, None));
            v
        }
        "Grid Info" => ["none", "filename", "exposure", "date"]
            .into_iter()
            .zip(["None", "File Name", "Exposure (shutter · aperture · ISO)", "Capture Date"])
            .map(|(k, label)| item("view.gridInfo", json!({"info": k}), label, None, true, Some(app.ui.grid_caption() == k)))
            // Capture Date Timeline follows: a switch of its own, not a caption
            .chain([MenuNode::Separator])
            .collect(),
        "Sort" => {
            use lightcraft_catalog::SortKey::*;
            let cur = app.session.view_sort();
            // Custom Order outside a regular album sorts by capture date (`SortKey::Custom`): that row shows as on
            let in_album = crate::panels::grid::custom_order_album(app).is_some();
            let shown_key = cur.key;
            // only Recently Deleted has deletion dates to sort by
            let by_deletion =
                (app.session.source == lightcraft_engine::LibrarySource::RecentlyDeleted).then_some(("Date Deleted", DeleteDate, "deleteDate"));
            let mut v: Vec<MenuNode> = by_deletion
                .into_iter()
                .chain([
                    ("Capture Date", CaptureDate, "captureDate"),
                    ("Import Date", ImportDate, "importDate"),
                    ("Modified Date", EditDate, "editDate"),
                    ("File Name", FileName, "fileName"),
                    ("Rating", Rating, "rating"),
                    ("Flag", Flag, "flag"),
                    ("File Size", FileSize, "fileSize"),
                    ("Random", Random, "random"),
                ])
                .map(|(label, key, k)| item("library.sort", json!({"key": k}), label, None, true, Some(shown_key == key)))
                .collect();
            v.push(item("library.sort", json!({"key": "custom"}), "Custom Order", None, in_album, Some(shown_key == Custom)));
            // the drag's keyboard alternative: the selection one place earlier or later in the album's order
            // as the commands' own check (`in_custom_album`): an album shown and photos selected
            let sel = &app.session.selection;
            let can_move = in_album && !(sel.ids.is_empty() && sel.active.is_none());
            let keymap = &app.ui.settings.keymap;
            for (id, label) in [("album.moveEarlier", "Move Earlier in Album"), ("album.moveLater", "Move Later in Album")] {
                v.push(item(id, json!({}), label, crate::shortcuts::shortcut_of(keymap, id), can_move, None));
            }
            v.push(item("library.shuffle", json!({}), "Reshuffle", None, cur.key == Random, None));
            v.push(MenuNode::Separator);
            // a shuffle has no direction worth choosing
            v.push(item(
                "library.sort",
                json!({"ascending": true}),
                "Ascending",
                None,
                cur.key != Random,
                (cur.key != Random).then_some(cur.ascending),
            ));
            v.push(item(
                "library.sort",
                json!({"ascending": false}),
                "Descending",
                None,
                cur.key != Random,
                (cur.key != Random).then_some(!cur.ascending),
            ));
            v.push(MenuNode::Separator);
            use lightcraft_catalog::GroupBy;
            let groups = [
                ("Group by Date: Automatic", GroupBy::Auto, "auto"),
                ("Group by Day", GroupBy::Day, "day"),
                ("Group by Month", GroupBy::Month, "month"),
                ("Group by Year", GroupBy::Year, "year"),
                ("No Date Groups", GroupBy::None, "none"),
            ];
            v.extend(groups.into_iter().map(|(label, g, k)| item("library.sort", json!({"group": k}), label, None, true, Some(cur.group == g))));
            v
        }
        "Open Recent Library" => {
            let can = crate::panels::settings::can_switch_library(app).is_ok();
            let open = app.session.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
            let recent = &app.ui.settings.recent_libraries;
            // names, and folders only where two share a name (issue #4000)
            let home = lightcraft_engine::library::home_folder().map(|h| h.to_string_lossy().into_owned());
            let labels = crate::panels::settings::recent_library_labels(recent, home.as_deref());
            let mut v: Vec<MenuNode> = recent
                .iter()
                .zip(&labels)
                .map(|(r, label)| {
                    let d = std::path::Path::new(r);
                    // a library a check found missing (moved, drive disconnected) is greyed out; the
                    // check runs on a worker (`RecentChecks`), never here: the menu is rebuilt every frame
                    let gone = app.recent_checks.exists(r) == Some(false);
                    item("app.openLibrary", json!({"path": r}), label.clone(), None, can && !gone, Some(open.as_deref() == Some(d)))
                })
                .collect();
            if v.is_empty() {
                v.push(item("app.clearRecentLibraries", Value::Null, "No Recent Libraries", None, false, None));
            } else {
                v.push(MenuNode::Separator);
                // one entry at a time, missing ones too: only the list forgets it (issue #1290)
                let forget =
                    recent.iter().zip(labels).map(|(r, label)| item("app.recentLibraries", json!({"remove": r}), label, None, true, None)).collect();
                v.push(MenuNode::Submenu { id: None, label: "Remove from List".into(), children: forget });
                v.push(item("app.clearRecentLibraries", Value::Null, "Clear Recent Libraries", None, true, None));
            }
            v
        }
        "Import from Device" => {
            let devices = lightcraft_engine::devices::devices();
            if devices.is_empty() {
                vec![item("file.addFromDevice", Value::Null, "No Camera or Card Found", None, false, None)]
            } else {
                devices
                    .into_iter()
                    .map(|d| item("file.addFromDevice", crate::camera_import::device_params(&d), format!("{}…", d.name), None, true, None))
                    .collect()
            }
        }
        "Metadata Preset" => {
            let sel = !app.session.selection.ids.is_empty() || has;
            let mut v: Vec<MenuNode> = app
                .session
                .metadata_presets
                .iter()
                .map(|m| item("metadata.applyPreset", json!({"name": m.name}), m.name.clone(), None, sel, None))
                .collect();
            if !v.is_empty() {
                v.push(MenuNode::Separator);
            }
            v.push(item("dialog.saveMetadataPreset", Value::Null, "Save Metadata Preset…", None, has, None));
            v
        }
        "Select by" => {
            let mut v: Vec<MenuNode> = [("pick", "Picks"), ("reject", "Rejects"), ("none", "Unflagged")]
                .into_iter()
                .map(|(f, label)| item("library.selectBy", json!({"flag": f}), label, None, true, None))
                .collect();
            v.push(MenuNode::Separator);
            v.extend((1..=5u8).map(|r| {
                item("library.selectBy", json!({"rating": r}), crate::i18n::tr_format!("{} and higher", "★".repeat(r as usize)), None, true, None)
            }));
            // each rating on its own (#3311), with Unrated as the zero row
            v.push(MenuNode::Separator);
            v.extend((1..=5u8).map(|r| {
                item(
                    "library.selectBy",
                    json!({"rating": r, "ratingOp": "eq"}),
                    crate::i18n::tr_format!("{} only", "★".repeat(r as usize)),
                    None,
                    true,
                    None,
                )
            }));
            v.push(item("library.selectBy", json!({"rating": 0, "ratingOp": "eq"}), "Unrated", None, true, None));
            v.push(MenuNode::Separator);
            v.extend(lightcraft_catalog::ColorLabel::ALL.iter().map(|l| {
                let name = format!("{l:?}");
                item(
                    "library.selectBy",
                    json!({"label": name.to_lowercase()}),
                    crate::i18n::tr_format!("{name} Label", name = name),
                    None,
                    true,
                    None,
                )
            }));
            v
        }
        "Export with Preset" => {
            let sel = !app.session.selection.ids.is_empty() || has;
            let mut v: Vec<MenuNode> = Vec::new();
            let mut builtin = true;
            for (p, b) in app.session.all_export_presets() {
                if builtin && !b {
                    v.push(MenuNode::Separator);
                }
                builtin = b;
                v.push(item("app.export", json!({"preset": p.name, "background": true}), p.name, None, sel, None));
            }
            v.push(MenuNode::Separator);
            v.push(item("dialog.export", Value::Null, "Export Custom…", None, sel, None));
            v
        }
        "Add to Album" => {
            let targets = app.session.selected_with_stacks();
            let sel = !targets.is_empty();
            // albums hold library photos (issue #684): a Local-only selection finds them off, and Add to My
            // Photos is the Photo menu's own item right below this submenu (not repeated in it: one command,
            // one row)
            let local_only = crate::panels::grid::local_only(app, &targets);
            let mut v: Vec<MenuNode> = vec![];
            let albums = album_destinations::nodes(&app.session.catalog, sel && !local_only);
            let any = !albums.is_empty();
            v.extend(albums);
            if any {
                v.push(MenuNode::Separator);
            }
            v.push(item("dialog.newAlbum", Value::Null, "New Album…", None, !local_only, None));
            v
        }
        _ => return None,
    })
}

/// Resolve a live menu row, including contextual keys and borrowed grid-cycle hints.
fn node(app: &LightcraftApp, e: &MenuEntry) -> MenuNode {
    // Shift+P picks and advances in Library; don't advertise it on Presets in those views.
    let shortcut = if e.id == "panel.presets" && crate::shortcuts::library_grid(app) { None } else { e.shortcut.as_deref() };
    // in an album the Delete key removes from the album (issue #1805), and in Recently Deleted it deletes
    // permanently (issue #4425): the menus say so
    let delete_key = crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "photo.delete");
    let shortcut = match e.id.as_str() {
        "view.photoGrid" | "view.squareGrid" => shortcut.or_else(|| crate::shortcuts::shortcut_of(&app.ui.settings.keymap, "view.gridToggle")),
        "album.removePhotos" => delete_key,
        "photo.deletePermanently" if crate::shortcuts::delete_key_deletes_permanently(app) => shortcut.or(delete_key),
        "photo.delete" if matches!(app.session.source, lightcraft_engine::LibrarySource::Album(_)) => None,
        // a key the Map view uses for its own command (Cmd+1: a map style) isn't this item's there
        _ if shortcut.is_some_and(|sc| crate::shortcuts::map_view_takes(app, &e.id, sc)) => None,
        _ => shortcut,
    };
    let enabled = if e.id == "photo.delete" && trash_files::local_delete(app) { trash_files::local_delete_enabled(app) } else { e.enabled };
    item(&e.id, Value::Null, live_label(app, &e.id, &e.label), shortcut, enabled, checked(app, &e.id))
}

/// Drop leading, trailing and doubled separators (also inside submenus) and empty submenus.
fn tidy(v: Vec<MenuNode>) -> Vec<MenuNode> {
    let mut out: Vec<MenuNode> = Vec::with_capacity(v.len());
    for n in v {
        let n = match n {
            MenuNode::Submenu { id, label, children } => {
                let children = tidy(children);
                if children.is_empty() {
                    continue;
                }
                MenuNode::Submenu { id, label, children }
            }
            n => n,
        };
        if n == MenuNode::Separator && out.last().is_none_or(|l| *l == MenuNode::Separator) {
            continue;
        }
        out.push(n);
    }
    while out.last() == Some(&MenuNode::Separator) {
        out.pop();
    }
    out
}

/// How deep `@Nested` submenus in [`SUBMENUS`] may go (a slot naming its own submenu stops here).
const MAX_SUBMENU_DEPTH: usize = 3;

/// The items of submenu `name` in menu `title`: its [`SUBMENUS`] slots when it has a row there
/// (else the parameterized items of [`expanded`]), then the entries with this submenu path that
/// no slot names, the ones opening a dialog last after a separator.
fn submenu_items(app: &LightcraftApp, entries: &[MenuEntry], used: &mut [bool], title: &str, name: &str, depth: usize) -> Vec<MenuNode> {
    let here = |e: &MenuEntry| e.menu.len() == 2 && e.menu[0] == title && e.menu[1] == name;
    let slots = SUBMENUS.iter().find(|(t, s, _)| *t == title && *s == name).map_or(&["*"][..], |(_, _, l)| *l);
    let mut children = Vec::new();
    for slot in slots {
        if *slot == "---" {
            children.push(MenuNode::Separator);
        } else if *slot == "*" {
            children.extend(expanded(app, name).unwrap_or_default());
        } else if let Some(nested) = slot.strip_prefix('@') {
            if depth < MAX_SUBMENU_DEPTH {
                let items = submenu_items(app, entries, used, title, nested, depth + 1);
                children.push(MenuNode::Submenu { id: None, label: nested.to_string(), children: items });
            }
        } else if let Some(i) = entries.iter().position(|e| e.id == *slot && here(e)) {
            if let Some(u) = used.get_mut(i) {
                *u = true;
            }
            children.push(node(app, &entries[i]));
        }
    }
    let mut dialogs = Vec::new();
    for (e, u) in entries.iter().zip(used.iter_mut()) {
        if !*u && here(e) {
            *u = true;
            // commands that open a dialog go last, after a separator
            if e.label.ends_with('…') { dialogs.push(node(app, e)) } else { children.push(node(app, e)) }
        }
    }
    if !dialogs.is_empty() {
        children.push(MenuNode::Separator);
        children.extend(dialogs);
    }
    if title == "Window" && name == "Map" {
        children.push(MenuNode::Separator);
        children.extend(map_menu(app));
    }
    children
}

/// The whole menu bar: (title, items) per menu in [`MENUS`] order.
pub fn menu_bar(app: &LightcraftApp) -> Vec<(String, Vec<MenuNode>)> {
    let entries: Vec<MenuEntry> =
        crate::menus::menu_entries(app).into_iter().filter(|e| !HIDDEN.contains(&e.id.as_str()) && host_supports(app, &e.id)).collect();
    let mut used = vec![false; entries.len()];
    let mut bar = Vec::new();
    for title in MENUS {
        let layout = LAYOUT.iter().find(|(t, _)| t == title).map(|(_, l)| *l).unwrap_or(&[]);
        let mut items = Vec::new();
        let mut last = Vec::new();
        for slot in layout {
            if *slot == "---" {
                items.push(MenuNode::Separator);
            } else if let Some(name) = slot.strip_prefix('@') {
                let children = submenu_items(app, &entries, &mut used, title, name, 1);
                items.push(MenuNode::Submenu { id: None, label: name.to_string(), children });
            } else if let Some(i) = entries.iter().position(|e| e.id == *slot && e.menu.first().map(String::as_str) == Some(title)) {
                used[i] = true;
                if LAST.contains(slot) { last.push(node(app, &entries[i])) } else { items.push(node(app, &entries[i])) }
            }
        }
        // anything the layout doesn't place yet (a test keeps this empty)
        items.push(MenuNode::Separator);
        let mut extra_subs: Vec<String> = Vec::new();
        for (i, e) in entries.iter().enumerate() {
            if used[i] || e.menu.first().map(String::as_str) != Some(title) {
                continue;
            }
            if e.menu.len() == 1 {
                used[i] = true;
                items.push(node(app, e));
            } else if !extra_subs.contains(&e.menu[1]) {
                extra_subs.push(e.menu[1].clone());
            }
        }
        for name in extra_subs {
            let children = submenu_items(app, &entries, &mut used, title, &name, 1);
            items.push(MenuNode::Submenu { id: None, label: name, children });
        }
        if !last.is_empty() {
            items.push(MenuNode::Separator);
            items.extend(last);
        }
        bar.push((title.to_string(), tidy(items)));
    }
    bar
}

/// Run a menu item. Rating, flag and label items behave like their keys (the active photo only in
/// Compare/Survey; Auto Advance moves on).
pub fn run_item(app: &mut LightcraftApp, id: &str, params: Value) -> Result<Value, String> {
    let mut params = if params.is_null() { json!({}) } else { params };
    let culling_cmd = matches!(
        id,
        "photo.rate"
            | "photo.flag"
            | "photo.label"
            | "photo.clearLabel"
            | "photo.pick"
            | "photo.reject"
            | "photo.unflag"
            | "photo.cycleFlag"
            | "photo.increaseFlag"
            | "photo.decreaseFlag"
    );
    if culling_cmd {
        crate::panels::compare::target_active(app, &mut params);
    }
    if id == "photo.delete" {
        if trash_files::local_delete(app) {
            return trash_files::open_local(app, &params);
        }
        if crate::menus::confirm_delete(app) {
            return Ok(Value::Null);
        }
    }
    if id == "photo.deletePairJpegs" && params.get("ids").is_none() && crate::menus::confirm_delete_jpegs(app) {
        return Ok(Value::Null);
    }
    // Open Recent Library: the window says which library is opening before it does (#2718)
    if let Some(r) = crate::library_open::later(app, id, &params) {
        return r;
    }
    // Empty Recently Deleted always asks: the photos leave the library and their files stay on disk
    if id == "library.emptyRecentlyDeleted" {
        let (ids, paths) = lightcraft_engine::cmd::library::recently_deleted_files(&app.session.catalog);
        if !ids.is_empty() {
            let ids = ids.into_iter().map(|p| p.0).collect();
            let library = app.session.library_generation();
            app.ui.dialog = Some(Dialog::EmptyRecentlyDeleted { ids, files: paths.len(), paths: paths.into(), copy_result: None, library });
            return Ok(Value::Null);
        }
    }
    // a Set Color Label item takes the label off the active photo's colour, as its key does (#3081)
    if id == "photo.label"
        && let Some(o) = params.as_object_mut()
        && o.remove("toggle").and_then(|t| t.as_bool()) == Some(true)
        && let Some(l) = o.get("label").and_then(Value::as_str).map(str::to_owned)
    {
        o.insert("label".into(), Value::String(crate::shortcuts::toggled_label(app, &l)));
    }
    let was = app.session.active();
    let r = app.run(id, params);
    if culling_cmd && r.is_ok() && app.ui.auto_advance {
        crate::panels::compare::advance(app, was);
    }
    r
}

/// What the native menu bar may do with one command it queued.
///
/// AppKit delivers menu accelerators and clicks straight to the host, so they never pass through
/// [`crate::shortcuts::handle`]. The explicit policy below is the equivalent guard for that path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeCommand {
    /// Run the command through the ordinary menu path.
    Run,
    /// Quit stays available: the host still runs the existing tasks/unsaved-changes confirmation.
    Quit,
    /// A quit/settings notice, the blocking library window or a library waiting to open owns
    /// input: drop the command.
    Blocked,
}

/// The safety policy for commands queued by the native menu bar.
///
/// While a prompt or the blocking library window owns input, no queued command may act on the
/// library behind it — including Settings… and About, which would otherwise open their dialog
/// behind the blocking window. Quit is the one exception: the window itself offers Quit, and the
/// host's existing confirmation ([`crate::panels::notices::may_close`]) still decides whether the
/// process may end.
pub fn native_command_policy(app: &LightcraftApp, id: &str) -> NativeCommand {
    if id == "app.quit" {
        return NativeCommand::Quit;
    }
    if crate::panels::notices::blocks_input(app) || crate::panels::library_problem::blocks_dialog_input(app) || crate::library_open::blocks_input(app)
    {
        return NativeCommand::Blocked;
    }
    NativeCommand::Run
}

/// Menu commands that can refuse after the click (no folder to export to, unsaved changes before a
/// restore, a photo that can't be copied, a Locate Missing File… while another photo's file dialog is open): their
/// refusal is shown instead of doing nothing.
fn says_why_it_refused(app: &LightcraftApp, id: &str) -> bool {
    matches!(
        id,
        "app.export"
            | "app.exportPrevious"
            | "app.copyPhoto"
            | "photo.locate"
            | "file.backupLibrary"
            | "file.restoreLibrary"
            | "dialog.trashFiles"
            | "photo.restore"
    ) || id == "photo.delete" && trash_files::local_delete(app)
}

/// Run one command resolved from a native menu event under [`native_command_policy`].
///
/// The host calls this for every queued native command, so a macOS accelerator, click or About/
/// Settings item respects the notice and blocking-library barriers. Ordinary dialogs retain
/// their existing native-menu behavior.
pub fn run_native_command(app: &mut LightcraftApp, id: &str, params: Value) -> NativeCommand {
    let policy = native_command_policy(app, id);
    match policy {
        NativeCommand::Run => {
            if let Err(e) = run_item(app, id, params)
                && says_why_it_refused(app, id)
            {
                app.toast_error_now(e);
            }
        }
        NativeCommand::Blocked => log::debug!("native menu: {id} is blocked while another window owns input"),
        NativeCommand::Quit => {}
    }
    policy
}

/// Human-readable shortcut text for menus: `Cmd+Shift+Z` → `⇧⌘Z` on macOS, `Ctrl+Shift+Z` elsewhere.
/// On macOS the modifiers come in AppKit's and Apple's HIG order, ⌃⌥⇧⌘, however the binding spells them.
pub fn shortcut_text(sc: &str, mac: bool) -> String {
    if mac {
        let (mut ctrl, mut alt, mut shift, mut cmd) = (false, false, false, false);
        let mut key = "";
        for part in sc.split('+') {
            match part {
                "Ctrl" => ctrl = true,
                "Alt" => alt = true,
                "Shift" => shift = true,
                "Cmd" => cmd = true,
                k => key = k,
            }
        }
        let mods: String = [(ctrl, '⌃'), (alt, '⌥'), (shift, '⇧'), (cmd, '⌘')].into_iter().filter_map(|(on, glyph)| on.then_some(glyph)).collect();
        let key = match key {
            "Delete" => "⌫",
            "Escape" => "⎋",
            "Left" => "←",
            "Right" => "→",
            "Up" => "↑",
            "Down" => "↓",
            k => k,
        };
        format!("{mods}{key}")
    } else {
        sc.replace("Cmd", "Ctrl")
    }
}

/// Room reserved per in-window menu title beyond its caption: the framework's title face pads its
/// caption on both sides, and [`bar_width`] keeps the top bar's search field clear of the titles.
const TITLE_GAP: f32 = 24.0;

/// The room the in-window bar is given when its titles do not fit: enough for its collapsed "Menu" title and too
/// little for a title beside the "…" one, as the old bar showed one "Menu" button whatever the room.
const MENU_MIN: f32 = 48.0;

/// Width of the in-window menu bar's titles.
pub fn bar_width(ui: &egui::Ui) -> f32 {
    let t = crate::theme::Tokens::get(ui.ctx());
    MENUS
        .iter()
        .map(|m| {
            ui.painter().layout_no_wrap(crate::i18n::tr(m).to_string(), crate::theme::Tokens::role(ui, TypeRole::Body), t.text).size().x + TITLE_GAP
        })
        .sum::<f32>()
}

/// The command a clicked menu row asked for: its id and parameters.
type Clicked = std::cell::RefCell<Option<(String, Value)>>;

/// Escape a caption for the framework's menu rows, which read `&` as a mnemonic marker. Every
/// caption here is literal text (translations and user-defined names), never a marked one.
fn literal(caption: &str) -> String {
    caption.replace('&', "&&")
}

/// Whether this pass draws nothing the user can reach: a sizing or measuring run publishes no
/// automation names and runs no command.
fn measuring(ui: &egui::Ui) -> bool {
    ui.is_sizing_pass() || craft::ui::runtime::measure::active(ui.ctx())
}

/// The in-window menu bar (hosts without a native one): the framework's menu bar, one menu per
/// title, collapsing into "…" or a single "Menu" when the space is too narrow. Returns the width
/// used. Titles are published as `menu:<title>` (`menu:all` for the collapsed one), every row as
/// `menuitem:<command id>`, every submenu row as `menusub:<label>` and every level of rows as
/// `menu-level:<depth>`.
pub fn show_in_window(app: &mut LightcraftApp, ui: &mut egui::Ui, max_width: f32) -> f32 {
    use craft::ui::contract::{Props as _, Show as _};
    use craft::ui::menu::{MenuBar, MenuTitle};

    let bar = menu_bar(app);
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let clicked: Clicked = Default::default();
    // The bar's own keys (F10, a lone Alt, Alt+letter or digit) are off: the app binds Alt+digit and holds Alt for
    // its tools, and the old bar had none. Tab and the arrow keys still reach and move through the titles.
    let keys = false;
    // (the panel's own height: not the row's, which this bar helps to size)
    let height = ui.max_rect().height().min(48.0);
    let width = if max_width >= bar_width(ui) { max_width } else { MENU_MIN };
    let room = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(width, height));
    let (shown, record) = craft::ui::runtime::inspect::record(ui, egui::Id::unique("lc-menubar-inspect"), |ui| {
        let titles: Vec<MenuTitle<'_>> = bar
            .iter()
            .map(|(title, items)| {
                let clicked = &clicked;
                MenuTitle::new(literal(crate::i18n::tr(title)), move |ui: &mut egui::Ui| nodes_ui(ui, items, mac, clicked, 1))
            })
            .collect();
        // The bar is placed in its room, so the titles that do not fit go into its "…" or "Menu" title. A measuring
        // or sizing run must never open a menu: disabled, its titles sense nothing.
        MenuBar::new(crate::i18n::tr("Main menu").to_owned(), titles)
            .id_salt("in-window-menu-bar")
            .keyboard(keys)
            .enabled(!measuring(ui))
            .show_at(ui, room)
    });
    // the titles' own width is what the bar takes of the row
    let used = shown.titles.width().max(0.0);
    ui.allocate_exact_size(egui::vec2(used, height), egui::Sense::hover());
    // The titles are parts of the bar: their automation names come from the bar's own recorded
    // parts and hit areas, never from guessed rectangles or substitute widgets.
    if let Some(record) = record.filter(|_| !measuring(ui)) {
        let mut shown_titles = 0;
        let mut overflow = None;
        for element in &record.elements {
            if element.part.is_none() || element.component != "MenuBar" {
                continue;
            }
            let Some(name) = element.facts.as_ref().and_then(|facts| facts.name.as_deref()) else { continue };
            let hit = record.hits.iter().find(|hit| hit.owner == element.id && hit.part == element.part).map_or(element.rect, |hit| hit.rect);
            let mut response = shown.response.clone();
            response.id = element.id;
            response.rect = element.rect;
            response.interact_rect = hit;
            match MENUS.iter().find(|title| crate::i18n::tr(title) == name) {
                Some(title) => {
                    shown_titles += 1;
                    crate::widgets::register_response(format!("menu:{title}"), element.rect, &response);
                }
                None => overflow = Some((element.rect, response)),
            }
        }
        if let Some((rect, response)) = overflow {
            crate::widgets::register_response(if shown_titles == 0 { "menu:all" } else { "menu:more" }, rect, &response);
        }
    }
    if let Some((id, params)) = clicked.into_inner() {
        let r = run_item(app, &id, params);
        // an export that can't start (e.g. no folder), or a backup / restore the host refuses
        // (changes still unsaved, nothing stored in this browser), says why instead of doing nothing
        if let Err(e) = r
            && says_why_it_refused(app, &id)
        {
            app.toast(ui.ctx(), e);
        }
    }
    used
}

/// View ▸ Appearance ▸ Loupe Background (also the right-click menu around the photo): one checkable item per colour.
fn loupe_background_items(current: crate::state::LoupeBackground) -> Vec<MenuNode> {
    use crate::state::LoupeBackground;
    let mut v = vec![item(
        "view.loupeBackground",
        json!({"color": LoupeBackground::Theme.id()}),
        LoupeBackground::Theme.label(),
        None,
        true,
        Some(current == LoupeBackground::Theme),
    )];
    v.push(MenuNode::Separator);
    for b in LoupeBackground::ALL.into_iter().skip(1) {
        v.push(item("view.loupeBackground", json!({"color": b.id()}), b.label(), None, true, Some(current == b)));
    }
    v
}

/// One level of a menu: its rows, separators and submenu rows. `depth` is 1 for a top-level
/// menu's rows. The level's visible rect is published as `menu-level:<depth>`.
fn nodes_ui(ui: &mut egui::Ui, nodes: &[MenuNode], mac: bool, clicked: &Clicked, depth: usize) {
    use craft::ui::contract::{Props as _, Show as _};
    use craft::ui::display::Divider;
    use craft::ui::menu::{Menu, MenuItem};

    for n in nodes {
        match n {
            MenuNode::Separator => {
                Divider::horizontal().show(ui);
            }
            MenuNode::Submenu { id, label, children } => {
                let caption = display_submenu_label(id.as_deref(), label);
                let head = Menu::submenu_row(ui, literal(caption), |ui, _| nodes_ui(ui, children, mac, clicked, depth + 1));
                if !measuring(ui) {
                    let key = id.as_deref().unwrap_or(label);
                    crate::widgets::register_response(format!("menusub:{key}"), head.response.rect, &head.response);
                }
            }
            MenuNode::Item { id, params, label, shortcut, enabled, checked } => {
                let key = MenuNode::key(id, params);
                let mut row = MenuItem::new(literal(display_item_label(id, params, label))).id_salt(&key).enabled(*enabled);
                if let Some(on) = checked {
                    row = row.check(*on);
                }
                if let Some(sc) = shortcut {
                    row = row.shortcut(shortcut_text(sc, mac));
                }
                let out = row.show(ui);
                if measuring(ui) {
                    continue;
                }
                crate::widgets::register_response(format!("menuitem:{id}"), out.response.rect, &out.response);
                register_album_item(id, params, &out.response);
                if *enabled && out.ran {
                    *clicked.borrow_mut() = Some((id.clone(), params.clone()));
                }
            }
        }
    }
    if !measuring(ui) {
        // The level the user can reach: its rows, less what a menu taller than the window scrolled out of sight. The
        // scroll strips above and below the viewport belong to the level, so a row half under one is inside it.
        let strip = egui::vec2(0.0, 16.0);
        crate::widgets::register(ui, format!("menu-level:{depth}"), ui.min_rect().intersect(ui.clip_rect().expand2(strip)));
    }
}

/// Parameter-qualified destination IDs, plus the photo context menu's existing aliases.
fn register_album_item(id: &str, params: &Value, response: &egui::Response) {
    if id == "album.addPhotos" {
        crate::widgets::register_response(format!("menuitem:{}", MenuNode::key(id, params)), response.rect, response);
        if let Some(album) = params.get("id").and_then(Value::as_u64) {
            crate::widgets::register_response(format!("button:contextAlbum:{album}"), response.rect, response);
        }
    } else if id == "dialog.newAlbum" {
        crate::widgets::register_response("button:contextNewAlbum", response.rect, response);
    }
}

/// Draw the same album destinations as the Photo menu, inside a photo's context menu.
pub(crate) fn album_destinations_menu(app: &LightcraftApp, ui: &mut egui::Ui) -> Option<(String, Value)> {
    let nodes = expanded(app, "Add to Album").unwrap_or_default();
    let clicked = Clicked::default();
    nodes_ui(ui, &nodes, cfg!(target_os = "macos"), &clicked, 1);
    clicked.into_inner()
}

#[cfg(test)]
#[path = "menubar/in_window_title_flow_tests.rs"]
mod in_window_title_flow_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod album_destinations_tests;
