//! Changes to a creator rule stay in the form until the whole entry is valid.
use lightcraft_engine::import::{CreatorRule, ImportDefaults};

use super::{LightcraftApp, Tokens, auto_import_button, auto_import_measuring, check, field, heading, hint, json, row};
use crate::i18n::{tr, tr_format};
use crate::text_field::TextField;

#[derive(Clone, Default)]
struct Draft {
    original: Option<CreatorRule>,
    rule: CreatorRule,
    error: Option<String>,
}

fn edit(ui: &mut egui::Ui, t: &Tokens, draft: &mut Draft) -> bool {
    let rule = &mut draft.rule;
    for (name, label, value) in [
        ("Make", "Camera make", &mut rule.make),
        ("Model", "Camera model", &mut rule.model),
        ("Serial", "Serial number (optional)", &mut rule.serial_number),
        ("Name", "Creator", &mut rule.creator),
    ] {
        row(ui, t, label, |ui| {
            let id = format!("field:creatorRule{name}");
            let width = ui.available_width();
            let shown = field(ui, TextField::singleline(&id, value).label(tr(label)).width(width));
            if shown.editing {
                draft.error = None;
            }
        });
    }
    if let Some(message) = &draft.error {
        crate::widgets::announce_live(&ui.label(message));
    }
    [&rule.make, &rule.model, &rule.creator].iter().all(|v| !v.trim().is_empty())
}

pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, d: &ImportDefaults) {
    heading(ui, t, "Camera creator rules");
    let mut enabled = d.use_creator_rules;
    if check(ui, "settings.useCreatorRules", &mut enabled, "Fill missing creators from camera rules") {
        let _ = app.run("library.preferences", json!({"import":{"useCreatorRules":enabled}}));
    }
    hint(
        ui,
        t,
        "Applies to new imports, Auto Import and folder synchronization. A matching serial number takes priority over a model rule. The general creator is the fallback.",
    );
    let id = egui::Id::unique(("camera-creator-rule", app.session.library_generation()));
    let mut draft: Option<Draft> = ui.data(|m| m.get_temp(id));
    for (index, rule) in d.creator_rules.iter().enumerate() {
        let name = if rule.serial_number.is_empty() {
            tr_format!("{} {} (all bodies)", rule.make, rule.model)
        } else {
            tr_format!("{} {} (serial {})", rule.make, rule.model, rule.serial_number)
        };
        ui.label(tr_format!("{} — {}", name, rule.creator));
        if draft.is_none() {
            ui.horizontal_wrapped(|ui| {
                let edit = tr_format!("Edit {}", name);
                if auto_import_button(ui, &format!("button:creatorRuleEdit{index}"), &edit, true) {
                    draft = Some(Draft { original: Some(rule.clone()), rule: rule.clone(), error: None });
                }
                let remove = tr_format!("Remove {}", name);
                if auto_import_button(ui, &format!("button:creatorRuleRemove{index}"), &remove, true) {
                    let mut rules = d.creator_rules.clone();
                    rules.remove(index);
                    let _ = app.run("library.preferences", json!({"import":{"creatorRules":rules}}));
                }
            });
        }
    }
    if let Some(form) = &mut draft {
        hint(ui, t, "Enter the make and model as recorded in Exif. Leave the serial number blank for all cameras of this model.");
        let valid = edit(ui, t, form);
        let mut close = false;
        ui.horizontal_wrapped(|ui| {
            if auto_import_button(ui, "button:creatorRuleSave", "Save Rule", valid) {
                let mut rules = d.creator_rules.clone();
                if let Some(original) = &form.original {
                    let Some(old) = rules.iter_mut().find(|r| *r == original) else {
                        form.error = Some(tr("This rule changed. Cancel and reopen it.").to_owned());
                        return;
                    };
                    *old = form.rule.clone();
                } else {
                    rules.push(form.rule.clone());
                }
                match app.run("library.preferences", json!({"import":{"creatorRules":rules}})) {
                    Ok(_) => close = true,
                    Err(message) => form.error = Some(message.to_string()),
                }
            }
            close |= auto_import_button(ui, "button:creatorRuleCancel", "Cancel", true);
        });
        if close {
            draft = None;
        }
    } else if auto_import_button(ui, "button:creatorRuleAdd", "Add Camera Rule…", true) {
        draft = Some(Draft::default());
    }
    if !auto_import_measuring(ui) {
        ui.data_mut(|m| match draft {
            Some(data) => {
                m.insert_temp(id, data);
            }
            None => m.remove::<Draft>(id),
        });
    }
}
