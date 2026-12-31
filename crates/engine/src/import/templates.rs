//! Import templates: the import review's choices (transfer, folders, names, presets, keywords) saved
//! by name. Kept in the library's folder in a file of their own, so whoever opens the library has
//! them and a build without templates leaves them alone.
use serde::{Deserialize, Serialize};

use super::{MissingDate, Organize};
use crate::Session;

/// The templates' file, inside the library's folder.
pub const FILE: &str = "import-templates.json";

/// One saved set of choices. The event name is never part of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportTemplate {
    pub name: String,
    pub copy: bool,
    pub move_files: bool,
    pub destination: String,
    pub backup: String,
    pub organize: String,
    pub folder_template: String,
    pub missing_date: MissingDate,
    pub rename: String,
    pub dng: bool,
    pub preset: String,
    pub metadata_preset: String,
    pub keywords: String,
    pub recipe: std::collections::BTreeMap<String, f64>,
}

impl ImportTemplate {
    /// A template given to a command: unlike one read from the file, which a newer build may have
    /// written, a field this build doesn't know is an error.
    pub fn parse(value: &serde_json::Value) -> Result<Self, String> {
        let known = serde_json::to_value(Self::default()).map_err(|e| e.to_string())?;
        if let Some(field) = value.as_object().and_then(|o| o.keys().find(|k| known.get(k.as_str()).is_none())) {
            return Err(format!("unknown import template field `{field}`"));
        }
        serde_json::from_value(value.clone()).map_err(|e| e.to_string())
    }

    /// The template as the review can use it. `organize` takes what `library.import` takes, but the review
    /// keeps a folder template in a field of its own, so one given there moves to it. An organization or a
    /// recipe no import would accept is an error.
    pub fn checked(mut self) -> Result<Self, String> {
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            return Err("an import template needs a name".into());
        }
        if !matches!(self.organize.as_str(), "" | "custom") {
            let known = match Organize::parse(&self.organize) {
                Some(Organize::ByDay) => "date",
                Some(Organize::ByMonth) => "month",
                Some(Organize::YearMonth) => "yearMonth",
                Some(Organize::Flat) => "flat",
                Some(Organize::Template(t)) => {
                    if !self.folder_template.trim().is_empty() && self.folder_template.trim() != t {
                        return Err("organize and folderTemplate name two folder templates: give one".into());
                    }
                    if let Some(e) = crate::rename::folder_template_error(&t) {
                        return Err(e);
                    }
                    self.folder_template = t;
                    "custom"
                }
                None => return Err("organize must be date, month, yearMonth, flat, custom or a folder template".into()),
            };
            self.organize = known.into();
        }
        let recipe: Vec<(String, f64)> = self.recipe.iter().map(|(id, value)| (id.clone(), *value)).collect();
        crate::cmd::check_recipe(&recipe)?;
        Ok(self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportTemplates {
    pub templates: Vec<ImportTemplate>,
    /// The one the next import review starts with ("" = none).
    pub current: String,
}

impl ImportTemplates {
    pub fn find(&self, name: &str) -> Option<&ImportTemplate> {
        self.templates.iter().find(|t| same(&t.name, name))
    }
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

impl Session {
    /// The open library's templates (none without a library).
    pub fn import_templates(&mut self) -> Result<ImportTemplates, String> {
        let Some(lib) = self.library.as_mut() else { return Ok(Default::default()) };
        match lib.files.read(FILE).map_err(|e| format!("{FILE}: {e}"))? {
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{FILE}: {e}")),
            None => Ok(Default::default()),
        }
    }

    /// Read the file again and write it changed, so nothing saved since the review opened is lost; a
    /// damaged file is an error, never replaced.
    fn change_import_templates(&mut self, change: impl FnOnce(&mut ImportTemplates)) -> Result<ImportTemplates, String> {
        let before = self.import_templates()?;
        let mut all = before.clone();
        change(&mut all);
        let lib = self.library.as_mut().ok_or("open a library to save import templates")?;
        if all != before {
            let bytes = serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?;
            lib.files.write_atomic(FILE, &bytes).map_err(|e| format!("{FILE}: {e}"))?;
        }
        Ok(all)
    }

    /// Save `template` under its name, replacing the one of that name, and start the next review with it.
    pub fn save_import_template(&mut self, template: ImportTemplate) -> Result<ImportTemplates, String> {
        let template = template.checked()?;
        self.change_import_templates(|all| {
            all.current.clone_from(&template.name);
            match all.templates.iter_mut().find(|t| same(&t.name, &template.name)) {
                Some(old) => *old = template,
                None => all.templates.push(template),
            }
            all.templates.sort_by_key(|t| t.name.to_lowercase());
        })
    }

    pub fn delete_import_template(&mut self, name: &str) -> Result<ImportTemplates, String> {
        if self.import_templates()?.find(name).is_none() {
            return Err(format!("no import template `{name}`"));
        }
        self.change_import_templates(|all| {
            all.templates.retain(|t| !same(&t.name, name));
            if same(&all.current, name) {
                all.current.clear();
            }
        })
    }

    /// The template the next review starts with ("" = none).
    pub fn choose_import_template(&mut self, name: &str) -> Result<ImportTemplates, String> {
        let name = name.trim();
        if !name.is_empty() {
            let all = self.import_templates()?;
            all.find(name).cloned().ok_or_else(|| format!("no import template `{name}`"))?.checked()?;
        }
        self.change_import_templates(|all| all.current = name.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_kept_with_the_library_and_a_damaged_file_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("lc-import-templates-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let open = || {
            let mut s = Session::new();
            s.open_library(&dir, false).unwrap();
            s
        };
        let mut s = open();
        assert_eq!(s.import_templates().unwrap(), ImportTemplates::default());
        let events = ImportTemplate { name: " Events ".into(), copy: true, folder_template: "{date:%Y}/{event}".into(), ..Default::default() };
        s.save_import_template(events.clone()).unwrap();
        s.save_import_template(ImportTemplate { name: "Cards".into(), ..Default::default() }).unwrap();
        // the same name in any case is the same template
        s.save_import_template(ImportTemplate { name: "EVENTS".into(), move_files: true, ..events }).unwrap();
        assert!(s.save_import_template(ImportTemplate::default()).is_err(), "a name is needed");
        s.close_library().unwrap();
        drop(s);

        let mut s = open();
        let all = s.import_templates().unwrap();
        assert_eq!(all.templates.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Cards", "EVENTS"]);
        assert_eq!(all.current, "EVENTS");
        assert!(all.find("events").unwrap().move_files);
        let all = s.delete_import_template("Events").unwrap();
        assert_eq!((all.templates.len(), all.current.as_str()), (1, ""));

        // a folder template given as `organize` goes where the review shows it and asks for its event
        let raw = ImportTemplate { name: "Raw".into(), copy: true, organize: "Events/{event}".into(), ..Default::default() };
        let all = s.save_import_template(raw).unwrap();
        let raw = all.find("raw").unwrap().clone();
        assert_eq!((raw.organize.as_str(), raw.folder_template.as_str()), ("custom", "Events/{event}"));
        // what no import would accept neither replaces a template nor becomes the current one
        for bad in [
            ImportTemplate { recipe: [("bogus".to_string(), 1.0)].into(), ..raw.clone() },
            ImportTemplate { organize: "sideways".into(), ..raw.clone() },
        ] {
            assert!(s.save_import_template(bad).is_err());
            assert_eq!(s.import_templates().unwrap(), all);
        }

        std::fs::write(dir.join(FILE), b"{damaged").unwrap();
        assert!(s.save_import_template(ImportTemplate { name: "New".into(), ..Default::default() }).is_err());
        assert_eq!(std::fs::read(dir.join(FILE)).unwrap(), b"{damaged");
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
