use super::{Deserialize, Serialize};

/// Settings group ids (`SettingsGroup` serde names) a new preset includes by default: everything
/// but crop, masks, spots, red eye and lens blur.
pub fn default_preset_groups() -> Vec<String> {
    lightcraft_develop::SettingsGroup::default_copy().iter().filter_map(|g| serde_json::to_value(g).ok()?.as_str().map(str::to_string)).collect()
}

/// Inputs and warnings for a confirmation after a refused direct paste.
#[derive(Clone, Debug, PartialEq)]
pub struct PasteRetry {
    key: u64,
    pub(crate) tasks: Vec<u64>,
    /// Only present when this paste could invalidate a pending batch.
    pub(crate) allow_discard: Option<bool>,
}

impl PasteRetry {
    pub(crate) fn update_groups(&mut self, session: &mut lightcraft_engine::Session, groups: &[String]) {
        let chosen = groups.iter().filter_map(|g| serde_json::from_value(serde_json::Value::String(g.clone())).ok()).collect::<Vec<_>>();
        self.tasks = session.paste_discard_tasks(&chosen);
        self.allow_discard = (!self.tasks.is_empty()).then_some(false);
    }
}

/// A number no other smart album dialog has had in this run ([`Dialog::SmartRules`]'s `instance`).
fn new_smart_rules_instance() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Saved conditions explicitly cleared in the smart album editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Hash)]
pub struct ClearedAlbumFilters {
    pub missing: bool,
    pub jpeg: bool,
    pub kind: bool,
}

impl Dialog {
    pub(crate) fn paste_settings(session: &mut lightcraft_engine::Session, retry_groups: Option<&[lightcraft_develop::SettingsGroup]>) -> Self {
        // Both entry points require an explicit choice before sending mask inputs to a remote worker.
        let remote = session.segmenter.remote_endpoint().is_some();
        let groups: Vec<_> = retry_groups
            .unwrap_or(&session.copy_groups)
            .iter()
            .filter(|&&group| !remote || group != lightcraft_develop::SettingsGroup::Masks)
            .filter_map(|g| serde_json::to_value(g).ok()?.as_str().map(str::to_string))
            .collect();
        let retry = retry_groups.map(|_| {
            let mut r = PasteRetry { key: Self::paste_inputs(session), tasks: Vec::new(), allow_discard: None };
            r.update_groups(session, &groups);
            r
        });
        Self::PasteSettings { groups, retry }
    }

    // The dialog is cloned every frame. Hash the inputs only when offering or confirming
    // a retry, without copying potentially large mask data into the dialog.
    fn paste_inputs(s: &lightcraft_engine::Session) -> u64 {
        let targets = s.selected();
        // A relink can retain the catalog ID, and an unprobed file can retain its old hash.
        // Use the catalog's source and content facts without reading files on the UI thread.
        let destinations: Vec<_> =
            targets.iter().filter_map(|&id| s.catalog.photo(id)).map(|p| (p.id, &p.source, &p.content_hash, p.file_size, p.deleted)).collect();
        // Keep the original queue snapshot even when changing groups narrows the approval.
        let tasks: Vec<_> = s.overlapping_ai_pastes(&targets).collect();
        crate::key_of((s.library_generation(), destinations, &s.clipboard, &s.copy_groups, s.segmenter.remote_endpoint(), tasks))
    }

    pub(crate) fn stale_paste_retry(&self, session: &lightcraft_engine::Session) -> bool {
        let Self::PasteSettings { retry: Some(original), .. } = self else { return false };
        original.key != Self::paste_inputs(session)
    }

    pub(crate) fn needs_paste_acknowledgment(&self) -> bool {
        matches!(self, Self::PasteSettings { retry: Some(r), .. } if r.allow_discard == Some(false))
    }

    pub(crate) fn waits_for_path_copy(&self) -> bool {
        matches!(self, Dialog::EmptyRecentlyDeleted { copy_result: Some(_), .. })
    }

    /// A fresh Create Preset dialog.
    pub fn create_preset() -> Dialog {
        Dialog::CreatePreset { name: String::new(), group: "User Presets".into(), groups: default_preset_groups() }
    }

    /// A new smart album rules dialog: a fresh one, whatever rules it holds.
    pub fn smart_rules(id: Option<u64>, name: String, rules: lightcraft_catalog::RuleSet, parent: Option<u64>) -> Dialog {
        Self::smart_rules_from(id, name, rules, parent, None)
    }

    pub(crate) fn smart_rules_from(
        id: Option<u64>,
        name: String,
        rules: lightcraft_catalog::RuleSet,
        parent: Option<u64>,
        original: Option<(u64, lightcraft_catalog::Album)>,
    ) -> Dialog {
        Dialog::SmartRules {
            id,
            name,
            rules,
            parent,
            library: None,
            original: original.map(|(library, album)| (library, std::sync::Arc::new(album))),
            pending_edit: None,
            allow_matching: false,
            cleared: ClearedAlbumFilters::default(),
            instance: new_smart_rules_instance(),
        }
    }

    /// The smart album dialog, recording the library it was opened in (`Session::library_generation`).
    pub(crate) fn asked_in(mut self, asked: u64) -> Dialog {
        if let Dialog::SmartRules { library, .. } = &mut self {
            *library = Some(asked);
        }
        self
    }
}

/// Regions have no stable IDs. A later removal leaves this slot intact, unless
/// an identical region could have shifted into it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RegionTarget {
    photo: u64,
    pub index: usize,
    region: lightcraft_meta::Region,
    later_copies: usize,
}

impl RegionTarget {
    pub fn capture(photo: &lightcraft_catalog::Photo, index: usize) -> Option<Self> {
        let all = &photo.meta.regions;
        let region = all.get(index)?;
        let later_copies = all[index + 1..].iter().filter(|r| *r == region).count();
        Some(Self { photo: photo.id.0, index, region: region.clone(), later_copies })
    }

    pub fn matches(&self, photo: &lightcraft_catalog::Photo, index: usize) -> bool {
        let all = &photo.meta.regions;
        // Removal can move an identical successor into this slot. Undo can
        // also put a predecessor back and shift the original to the right.
        self.photo == photo.id.0
            && self.index == index
            && all.get(index) == Some(&self.region)
            && all[index + 1..].iter().filter(|r| *r == &self.region).count() == self.later_copies
    }
}

/// A face's name being typed in the loupe: which face, and what has been typed so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NameEdit {
    pub photo: u64,
    pub index: usize,
    pub text: String,
    /// Only a name opened from a keyboard-focused box returns focus to it.
    pub(crate) return_to_box: bool,
    /// The original slot and its contents while the text field owns focus.
    pub(crate) original: Option<RegionTarget>,
    /// Just opened: the text box takes the keyboard focus once.
    pub fresh: bool,
}

impl NameEdit {
    /// Once the slot changes, even Undo or an identical replacement cannot
    /// prove it holds the face whose name the user began typing.
    pub(crate) fn check_target(&mut self, photo: Option<&lightcraft_catalog::Photo>) -> bool {
        if self.original.as_ref().is_some_and(|target| photo.is_some_and(|p| target.matches(p, self.index))) {
            return true;
        }
        self.original = None;
        false
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Dialog {
    /// A Lightroom import result stays readable after its activity row disappears.
    LightroomResult {
        summary: String,
        library: Option<String>,
        details: Vec<String>,
        first: Option<u64>,
    },
    /// A finished panorama that left photos out: its message and the omitted files' paths, taken from the final
    /// result (the preview registered smaller copies and can leave out other photos).
    MergeResult {
        summary: String,
        omitted: Vec<String>,
    },
    /// File ▸ Print…: the Print module. Its state is the session's (`print.*`); the page on show
    /// and the selected cell are [`UiState::print`].
    Print,
    ContactSheet {
        options: lightcraft_engine::contact_sheet::Options,
    },
    /// View ▸ Slideshow ▸ Export Slideshow…: format, size, quality, frame rate, container.
    SlideshowExport {
        settings: lightcraft_engine::slideshow_export::ExportSettings,
    },
    /// `parent`: the folder to create it in (none: the top level). `include_selected`: the new album
    /// holds the selected photos (Lightroom's "Include selected photos"; folders hold none).
    NewAlbum {
        name: String,
        folder: bool,
        #[serde(default)]
        parent: Option<u64>,
        #[serde(default = "yes")]
        include_selected: bool,
        /// Photos the new album takes instead of the selection (a map pin's, from Create Album…).
        /// `None` when the dialog was not given a list, so the selection decides; `Some([])` is an empty album.
        #[serde(default)]
        ids: Option<Vec<u64>>,
    },
    RenameAlbum {
        id: u64,
        name: String,
        /// The library it was opened in (`Session::library_generation`): albums are numbered per
        /// library, so in another one `id` is another album. `None`: not recorded, so not checked.
        #[serde(default)]
        library: Option<u64>,
    },
    /// One text field; OK runs `command` with `params` plus `{key: value}` (rename a preset or a
    /// version, move a preset to a new group…).
    TextPrompt {
        title: String,
        hint: String,
        value: String,
        command: String,
        params: serde_json::Value,
        key: String,
    },
    /// Edit Capture Time: `mode` "set" (`time`; the others shift along, or with `each` every photo gets
    /// `time`), "shift" (by `days`, `hours`, `minutes`) or "zone" (time-zone shift by `zone` hours).
    CaptureTime {
        mode: String,
        time: String,
        days: i32,
        hours: i32,
        minutes: i32,
        zone: f32,
        /// "set" with several photos: every one gets `time` instead of moving by the active photo's change
        /// (issue #4205).
        #[serde(default)]
        each: bool,
    },
    /// The import review (File → Import Photos…).
    Import {
        opts: Box<crate::import::ImportDialog>,
    },
    /// Edit the colour label names (red, yellow, green, blue, purple; empty = the colour's name).
    LabelNames {
        names: Vec<String>,
        /// Also save the names as a label set of this name (empty = don't).
        save_as: String,
    },
    /// Batch rename the selected photos with a file-name template.
    Rename {
        template: String,
        start: u32,
    },
    /// Rename a keyword on every photo (children included).
    RenameKeyword {
        from: String,
        to: String,
    },
    /// Rename every face of `from` to `to`. `merge` is the user's yes to combining with the person
    /// `to` already names.
    RenamePerson {
        from: String,
        to: String,
        merge: bool,
    },
    /// Create a keyword, or edit one (`editing`): Lightroom Classic's Create / Edit Keyword Tag.
    KeywordTag {
        /// The keyword being edited; `None`: a new one.
        editing: Option<String>,
        name: String,
        /// A new keyword goes inside this one when `inside` is on (the keyword picked in the
        /// list, or the default parent).
        parent: Option<String>,
        inside: bool,
        /// Comma-separated.
        synonyms: String,
        include_on_export: bool,
        export_containing: bool,
        export_synonyms: bool,
        person: bool,
        /// A new keyword is given to the selected photos.
        add_to_selected: bool,
        /// Opened from the sidebar's Keywords header: the new keyword is shown there once made.
        #[serde(default)]
        reveal: bool,
    },
    /// Edit Keyword Set: a set's name and its nine slots (an empty one is an empty slot). `replaces`:
    /// the set being edited (renamed when the name changes); `None` saves a new set (from Recent
    /// Keywords).
    KeywordSet {
        replaces: Option<String>,
        name: String,
        slots: Vec<String>,
        /// Save as a new set, leaving the edited one (Lightroom Classic's Save as New Preset).
        #[serde(default)]
        as_new: bool,
    },
    /// Move a keyword inside `parent` (`None`: the top level) where one of its name is already:
    /// asks before merging the two.
    MoveKeyword {
        keyword: String,
        parent: Option<String>,
    },
    /// Delete a keyword from every photo and the keyword list, after asking.
    DeleteKeyword {
        keyword: String,
        /// Photos that have it (or one below it).
        count: usize,
    },
    /// Merge keywords into another one on every photo.
    MergeKeywords {
        from: Vec<String>,
        into: String,
    },
    /// Auto-stack by capture time: the largest gap between consecutive shots, in seconds.
    AutoStack {
        gap: f32,
    },
    /// Save the current view (source + filter) as a smart album.
    NewSmartAlbum {
        name: String,
        #[serde(default)]
        parent: Option<u64>,
    },
    /// Help ▸ What's New.
    WhatsNew,
    /// First launch: a short tour of the main views, one page at a time.
    Welcome {
        /// The page on show (0-based; clamped when rendered).
        #[serde(default)]
        page: usize,
    },
    /// Photo ▸ Assisted Culling: reject photos below this focus score (0 = none), pick the best
    /// of each burst (and stack each burst, best on top, with `stack_groups`); shots at most
    /// `burst_gap` seconds apart and at least `similarity` alike are a burst. Bursts arranged by
    /// hand (Window ▸ Bursts) are kept unless `reset_bursts`.
    Cull {
        reject_below: f32,
        pick_best: bool,
        #[serde(default)]
        stack_groups: bool,
        burst_gap: f32,
        similarity: f32,
        #[serde(default)]
        reset_bursts: bool,
    },
    /// Help ▸ System Info: (label, value) rows.
    DenoiseModel {
        info: serde_json::Value,
        accepted: bool,
    },
    /// A face model file the user chose: what it is, its licence terms, and the "I accept" box.
    FaceModel {
        path: String,
        /// The engine's `faces.models.inspect` answer.
        info: serde_json::Value,
        accepted: bool,
    },
    SystemInfo {
        rows: Vec<(String, String)>,
    },
    /// Help ▸ Report a Bug… (#1015): the choices, and the logs found when it opened.
    ReportBug {
        opts: crate::bug_report::ReportOptions,
        /// The System Info rows when it opened: what the preview shows is what the report holds.
        rows: Vec<(String, String)>,
        logs: Vec<crate::bug_report::LogInfo>,
    },
    /// Every metadata field of a photo's file (`photo.allMetadata`), filtered by `search`.
    AllMetadata {
        title: String,
        rows: serde_json::Value,
        search: String,
    },
    /// Create (`id` None) or edit a smart album's rules.
    SmartRules {
        id: Option<u64>,
        name: String,
        rules: lightcraft_catalog::RuleSet,
        /// A clear or rename applies only to this library generation and album definition.
        #[serde(skip)]
        original: Option<(u64, std::sync::Arc<lightcraft_catalog::Album>)>,
        /// The draft already applied in memory when the journal write failed.
        #[serde(skip)]
        pending_edit: Option<std::sync::Arc<(String, lightcraft_catalog::RuleSet)>>,
        /// For an explicit no-match album, allow its original saved criteria to match again.
        #[serde(skip)]
        allow_matching: bool,
        /// These conditions are independent of the editable rule group.
        #[serde(skip)]
        cleared: ClearedAlbumFilters,
        /// The folder a new smart album is created in (ignored when editing).
        #[serde(default)]
        parent: Option<u64>,
        /// The library it was opened in (`Session::library_generation`): albums are numbered per
        /// library, so in another one `id`, `parent` and the albums the rules name are other albums.
        /// `None`: not recorded, so not checked.
        #[serde(default)]
        library: Option<u64>,
        /// Which dialog this is: two dialogs holding the same rules can't be told apart by them, and a drag
        /// in the editor belongs to the dialog it began in. Made with the dialog ([`Dialog::smart_rules`]),
        /// never saved.
        #[serde(skip, default = "new_smart_rules_instance")]
        instance: u64,
    },
    /// `groups`: the settings groups the preset includes (`SettingsGroup` ids).
    CreatePreset {
        name: String,
        group: String,
        #[serde(default = "default_preset_groups")]
        groups: Vec<String>,
    },
    CopySettings {
        groups: Vec<String>,
    },
    /// Paste Selected Settings: which of the copied groups to paste.
    PasteSettings {
        groups: Vec<String>,
        #[serde(skip)]
        retry: Option<PasteRetry>,
    },
    /// `resize` is used unless `full_size`; `limit_kb` 0 = no limit; `dir` empty = default export folder.
    Export {
        opts: lightcraft_engine::export::ExportOptions,
        full_size: bool,
        resize: lightcraft_engine::export::Resize,
        /// Name typed for "Save as Preset".
        #[serde(default)]
        preset_name: String,
        limit_kb: u32,
        dir: String,
        /// Library and selected photos captured before checking a previous export folder.
        #[serde(skip)]
        photos: Option<(u64, Vec<lightcraft_catalog::PhotoId>)>,
    },
    /// Photo Merge (HDR / Panorama / HDR Panorama) options; the preview lives in the app.
    Merge {
        opts: crate::merge::MergeDialog,
    },
    /// Settings (preferences): `tab` = general | import | performance | interface.
    Settings {
        tab: String,
    },
    /// Object and Describe masks need the SAM 3 model, which isn't installed: offer to download
    /// it (size, licence, progress). `then`: the AI mask to start once it is there (`kind`
    /// object|prompt, `op` new|add|subtract|intersect).
    SamModel {
        then: Option<(String, String)>,
        /// Why the download couldn't start (shown in the dialog).
        #[serde(default)]
        error: Option<String>,
    },
    /// The first launch offers the lens database (`crate::lens_db`): its size, Download or Not Now. `dir`: where it
    /// goes; `mirrors`: where it comes from.
    LensDatabase {
        dir: String,
        mirrors: Vec<String>,
    },
    /// Open Library was given a Lightroom Classic catalog (issue #891): offer File ▸ Import
    /// Lightroom Catalog… with `catalog` (the `.lrcat` found; `None`: ask for it) instead.
    /// `folder`: what was chosen.
    LightroomCatalog {
        folder: String,
        catalog: Option<String>,
    },
    /// File ▸ Import Lightroom Catalog…: where the catalog at `catalog` goes (issue #2672, see
    /// [`crate::lightroom_destination`]). Merge into the open library `library` (`photos` in it), or
    /// (`new_library`) create the library `name` in the folder `location`, switch to it and import
    /// there. `dont_ask`: merge from now on without asking. `generation`: the library the window
    /// was opened for (`Session::library_generation`): another one opened meanwhile isn't merged into.
    LightroomDestination {
        /// The `.lrcat` file.
        catalog: String,
        /// The open library's name (its folder's name).
        library: String,
        /// The photos in the open library.
        photos: usize,
        /// "Create a new library" is chosen (else "Merge into the open library").
        new_library: bool,
        /// The new library's name (prefilled from the catalog's file name).
        name: String,
        /// The folder the new library goes in (prefilled with the open library's parent folder).
        location: String,
        /// "Don't ask again (always merge into the open library)".
        dont_ask: bool,
        /// Counts and original formats chosen in the file type picker.
        #[serde(default)]
        file_types: Box<crate::lightroom_destination::FileTypePicker>,
        /// `Session::library_generation` when the window opened.
        generation: u64,
        /// The other catalogs chosen with this one, imported after it into the same library once the window
        /// is confirmed (closed without importing, they are dropped with it).
        then: Vec<String>,
    },
    /// Save the selected mask's sliders as a mask effect preset: which sliders (`FIELDS` names,
    /// the colour as `color_sat`), whether it carries Amount and the brush settings.
    SaveEffect {
        name: String,
        group: String,
        fields: Vec<String>,
        amount: bool,
        brush: bool,
    },
    /// Manage Effect Presets: search, the selected effects, an inline rename (old, new),
    /// a delete waiting for confirmation, a new group's name being typed.
    ManageEffects {
        search: String,
        selected: Vec<String>,
        rename: Option<(String, String)>,
        confirm_delete: bool,
        new_group: String,
    },
    /// Confirm deleting mask effect presets.
    DeleteEffects {
        names: Vec<String>,
    },
    /// Confirm deleting every imported LUT profile of a group (the profile browser's group menu).
    DeleteProfileGroup {
        group: String,
        /// The profiles it held when the question was asked: if it holds others by the time it is
        /// answered, nothing is deleted.
        ids: Vec<String>,
        /// The library the question was asked in (`Session::library_generation`): in another one the
        /// name is another group.
        library: u64,
    },
    /// Confirm deleting a preset group and the user presets in it.
    DeletePresetGroup {
        name: String,
        /// The presets it holds as asked: the deletion is refused if they changed meanwhile, a swap too.
        ids: Vec<String>,
        /// The library it was asked in (`Session::library_generation`): another one opened
        /// meanwhile can have a group of that name.
        library: u64,
    },
    /// Ask before photos' files go to the Trash or are erased.
    TrashFiles(crate::panels::trash_files::TrashAsk),
    /// Confirm moving photos to Recently Deleted.
    ConfirmDelete {
        count: usize,
    },
    /// Confirm Empty Recently Deleted: the photos leave the library, their files stay on disk.
    EmptyRecentlyDeleted {
        /// What Recently Deleted held when the question was asked: if it holds anything else by
        /// the time it is answered, nothing is removed.
        ids: Vec<u64>,
        files: usize,
        /// Snapshot behind the displayed count, shared by cloned dialog frames.
        #[serde(default)]
        paths: std::sync::Arc<[String]>,
        /// The browser's pending reply belongs to this open dialog only.
        #[serde(skip)]
        copy_result: Option<std::sync::Arc<std::sync::OnceLock<bool>>>,
        /// The library the question was asked in (`Session::library_generation`): ids are
        /// numbered per library, so in another one they name other photos.
        library: u64,
    },
    /// Confirm moving photos dropped on a Folders row into that folder on disk
    /// (`photo.moveToFolder`). `name`: the folder's name, as the question says it.
    MovePhotos {
        ids: Vec<u64>,
        folder: String,
        name: String,
        /// How many files the move touches (the drag label's count, `files_moved`): photos
        /// already in the folder stay, and virtual copies of one file move it once.
        files: usize,
        dont_ask: bool,
        /// The library the photos were dropped in (`Session::library_generation`): ids are
        /// numbered per library, so in another one they name other photos.
        library: u64,
    },
    /// Confirm taking a folder's photos out of the library (`library.removeFolder`).
    RemoveFolder {
        path: String,
        /// What the question calls it (a folder's last two names, a disk's name).
        name: String,
        count: usize,
        /// A whole disk or share (`library.removeFolder` takes it only on request).
        disk: bool,
    },
    /// Synchronize Folder: what changed in a library folder on disk, and what to do about it
    /// (`folder.synchronize`; the scan runs in [`crate::sync`]).
    SynchronizeFolder {
        path: String,
        /// What the dialog calls it (a folder's last two names).
        name: String,
        /// A whole disk, or a folder holding disks (`folder.synchronize` `disk`).
        #[serde(default)]
        disk: bool,
        /// What the scan found (`None` while it runs).
        counts: Option<SyncCounts>,
        import_new: bool,
        #[serde(default = "yes")]
        relink_moved: bool,
        remove_missing: bool,
        read_metadata: bool,
    },
    About,
    Shortcuts,
    /// View ▸ Loupe Overlay ▸ View Options… (⌘J): the info overlay and the lines of Info 1 and Info 2. Changes apply
    /// as they are made.
    ViewOptions,
}

fn yes() -> bool {
    true
}

/// How many changes a Synchronize Folder scan found, by kind.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyncCounts {
    #[serde(default)]
    pub mode: lightcraft_engine::sync::SyncMode,
    #[serde(default)]
    pub sidecars: usize,
    /// The folder isn't there (moved, renamed, or on a disk that isn't connected).
    #[serde(default)]
    pub offline: bool,
    pub new: usize,
    #[serde(default)]
    pub changed: usize,
    /// Snapshot of the paths behind this count, shared by cloned dialog frames.
    #[serde(default)]
    pub changed_paths: std::sync::Arc<[String]>,
    pub duplicates: usize,
    pub unreadable: usize,
    pub missing: usize,
    pub metadata: usize,
    #[serde(default)]
    pub moved: usize,
}

impl SyncCounts {
    /// The folder is there and the scan found nothing to bring in, relink, remove or read: the
    /// dialog only says so (files it skipped are not changes).
    pub fn up_to_date(&self) -> bool {
        !self.offline && self.new + self.moved + self.missing + self.metadata == 0
    }
}
