//! The options of an import as a value of their own: kept from one import to the next.

use serde::{Deserialize, Serialize};

use super::super::ImportDialog;
use crate::LightcraftApp;

/// How many folders "Recent" remembers.
const RECENT: usize = 6;

/// Everything an import can be asked for apart from which photos.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportSettings {
    pub copy: bool,
    pub move_files: bool,
    pub dng: bool,
    pub destination: String,
    pub subfolder: String,
    pub organize: String,
    pub missing_date: lightcraft_engine::import::MissingDate,
    pub folder_template: String,
    pub rename: String,
    pub rename_start: usize,
    pub backup: String,
    pub subfolders: Option<bool>,
    pub preset: String,
    pub metadata_preset: String,
    pub keywords: String,
    pub recipe: std::collections::BTreeMap<String, f64>,
}

impl ImportSettings {
    pub fn of(d: &ImportDialog) -> Self {
        ImportSettings {
            copy: d.copy,
            move_files: d.move_files,
            dng: d.dng,
            destination: d.destination.clone(),
            subfolder: d.subfolder.clone(),
            organize: d.organize.clone(),
            missing_date: d.missing_date,
            folder_template: d.folder_template.clone(),
            rename: d.rename.clone(),
            rename_start: d.rename_start,
            backup: d.backup.clone(),
            subfolders: d.subfolders,
            preset: d.preset.clone(),
            metadata_preset: d.metadata_preset.clone(),
            keywords: d.keywords.clone(),
            recipe: d.recipe.clone(),
        }
    }

    /// Set `d` as these options say; the photos it lists keep their check marks where the options let them.
    pub fn apply(&self, d: &mut ImportDialog) {
        d.set_transfer(self.copy, self.move_files);
        let s = self.clone();
        d.dng = s.dng;
        d.destination = s.destination;
        d.subfolder = s.subfolder;
        d.organize = s.organize;
        d.missing_date = s.missing_date;
        d.folder_template = s.folder_template;
        d.rename = s.rename;
        d.rename_start = s.rename_start;
        d.backup = s.backup;
        d.subfolders = s.subfolders;
        d.preset = s.preset;
        d.metadata_preset = s.metadata_preset;
        d.keywords = s.keywords;
        d.recipe = s.recipe;
    }
}

/// An import was started from the full-window screen: the next one starts with its options, less what describes these
/// photos alone (the keywords and the subfolder), and its folders lead the recent ones.
pub(in super::super) fn remember(app: &mut LightcraftApp, d: &ImportDialog) {
    let mut kept = ImportSettings { keywords: String::new(), subfolder: String::new(), ..ImportSettings::of(d) };
    if d.staged {
        // a camera's staged photos are moved without anyone choosing it, out of a folder that is temporary: neither is
        // for the next import
        (kept.copy, kept.move_files) = app.ui.import_last.as_ref().map_or((true, false), |last| (last.copy, last.move_files));
        app.ui.import_last = Some(kept);
        return;
    }
    app.ui.import_last = Some(kept);
    for source in d.sources.iter().rev().filter(|s| !d.candidates.iter().any(|c| c.path == **s)) {
        app.ui.import_recent.retain(|r| r != source);
        app.ui.import_recent.insert(0, source.clone());
    }
    app.ui.import_recent.truncate(RECENT);
}
