//! The desktop dialog's optional handoff. No catalog copies or edits are involved.

use std::collections::HashSet;
use std::path::Path;

use serde_json::Value;

use crate::LightcraftApp;

/// Kept on one draft, then on the export it started. Never an engine option.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenWith {
    pub(crate) application: String,
    pub(crate) folders: bool,
}

/// A program is a single local path, not a command line. In particular, don't pass scripts
/// to Windows' implicit command interpreter, or accept a relative executable found on PATH.
pub(crate) fn check_program(program: &str) -> Result<(), String> {
    let path = Path::new(program);
    let valid = path.is_absolute()
        && !program.starts_with(r"\\")
        && !program.starts_with("//")
        && !program.contains(['\0', '"', '\n', '\r'])
        && if cfg!(target_os = "macos") {
            path.is_dir() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        } else {
            path.is_file() && (!cfg!(windows) || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
        };
    if !valid {
        return Err(crate::i18n::tr("Choose a local application by its full path, without arguments.").to_owned());
    }
    Ok(())
}

impl OpenWith {
    /// A queued job keeps the exact choice, even when another application takes its place in Settings.
    /// Removing an application revokes its pending handoffs.
    pub(crate) fn check(&self, app: &LightcraftApp) -> Result<(), String> {
        if !app.ui.settings.export_applications.contains(&self.application) || app.services.open_all_with.is_none() {
            return Err(crate::i18n::tr("Choose an available application in Settings or turn off opening after export.").to_owned());
        }
        check_program(&self.application)?;
        if let Some(check) = &app.services.check_editor {
            check(&self.application)?;
        }
        Ok(())
    }

    pub(super) fn open(self, app: &mut LightcraftApp, files: &[Value], cancelled: bool) -> Result<(), String> {
        if cancelled {
            return Ok(());
        }
        let paths = targets(files, self.folders)?;
        if paths.is_empty() {
            return Ok(());
        }
        self.check(app)?;
        let open = app.services.open_all_with.as_mut().ok_or("No application launcher")?;
        open(&paths, &self.application)
    }
}

/// Only the final published image owns a `path`. A skipped name, failed write and XMP sidecar
/// never enter this list. A batch can put photos in several folders or overwrite one path twice.
fn targets(files: &[Value], folders: bool) -> Result<Vec<String>, String> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for file in files {
        if file.get("error").is_some() || file.get("skipped").is_some() {
            continue;
        }
        let Some(name) = file.get("path").and_then(Value::as_str).filter(|name| !name.is_empty()) else { continue };
        let absolute = std::path::absolute(name).map_err(|e| e.to_string())?;
        let target = if folders { absolute.parent().ok_or("No export folder")? } else { absolute.as_path() };
        let target = target.to_str().ok_or("Invalid export path")?;
        if seen.insert(target.to_owned()) {
            paths.push(target.to_owned());
        }
    }
    Ok(paths)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "post_export_tests.rs"]
mod tests;
