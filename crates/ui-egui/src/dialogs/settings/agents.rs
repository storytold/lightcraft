//! Settings › AI Agents: the shared Agents page (`craft::automation::ui::agents`) over the agent
//! settings that `lightcraft-cli mcp` reads too ([`crate::agents::Agents`]). Unlike the other pages
//! no command reaches these settings, and control input (an agent's `ui.click`, `ui.type`,
//! `ui.key`) can't change them either: an agent in the window must not change its own folders or
//! port. A change applies at once, as on every Settings page.

use super::widgets::hint;
use super::{LightcraftApp, Tokens};

/// The section of the page's draft that holds the agent settings.
#[cfg(not(target_arch = "wasm32"))]
const PAGE: &str = "integrations";

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn agents_tab(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    use craft::ui::patterns::preferences::SettingsDraft;
    use serde_json::{Value, json};
    if !app.agents.mcp_flag() {
        // LightCraft had no agent consent of its own before the launcher's switch, so without the
        // flag there is nothing to set here.
        hint(
            ui,
            t,
            "AI apps reach the open LightCraft window once ArtCraft Launcher › Settings › AI agents is available on this computer. Until then they work with LightCraft without a window.",
        );
        return;
    }
    let mut draft = SettingsDraft::default();
    if let Err(e) = draft.replace(&json!({ PAGE: app.agents.settings() })) {
        hint(ui, t, &e);
        return;
    }
    // A path an agent typed is committed only when its field loses the focus, which may be the
    // person's own click later: once control input reached the page, it saves nothing until
    // Settings closes.
    if app.synthetic_in_flight {
        app.agents.page_by_control = true;
    }
    let status = app.agents.status();
    let out = craft::automation::ui::agents::AgentsPage::new(PAGE, &mut draft, &status).mcp_flag(true).show(ui);
    if !out.changed {
        return;
    }
    let settings = draft.to::<Value>().and_then(|v| serde_json::from_value(v[PAGE].clone()).ok());
    if let Some(settings) = settings
        && let Err(e) = save(app, settings)
    {
        log::warn!("{e}");
        let ctx = ui.ctx().clone();
        app.toast_error(&ctx, e);
    }
}

/// The page changed `settings`: saved for the app and `lightcraft-cli mcp`, unless control input
/// reached the page while Settings is open (an agent or a script, not the person).
#[cfg(not(target_arch = "wasm32"))]
fn save(app: &mut LightcraftApp, settings: lightcraft_engine::agent_settings::AgentSettings) -> Result<(), String> {
    if app.synthetic_in_flight {
        app.agents.page_by_control = true;
    }
    if app.agents.page_by_control {
        return Err(crate::i18n::tr("Only you can change Settings › AI Agents: a change made by an agent or a script was not saved.").to_string());
    }
    app.agents.set_settings(settings)
}

/// The browser build has no connection for agents.
#[cfg(target_arch = "wasm32")]
pub(super) fn agents_tab(_: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens) {
    hint(ui, t, "AI apps work with the desktop app; the web version has no connection for them.");
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use craft::automation::agents::{AgentLink, AgentSwitch};

    /// A change control input made on the page is not saved; the person's own change is, for
    /// `lightcraft-cli mcp` too.
    #[test]
    fn control_input_does_not_change_the_agent_settings() {
        let dir = std::env::temp_dir().join(format!("lightcraft-agents-page-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
        app.agents =
            crate::agents::Agents::new(AgentLink::new(Some(dir.clone()), "LightCraft test"), AgentSwitch::fixed(true, false), Some(dir.clone()));
        let mut wider = app.agents.settings().clone();
        wider.read_root = "/everything".into();

        app.synthetic_in_flight = true;
        assert!(save(&mut app, wider.clone()).is_err());
        assert_eq!(app.agents.settings().read_root, "", "not taken");
        assert_eq!(lightcraft_engine::agent_settings::load(&dir).read_root, "", "not saved");

        // typed by control input, committed by the person's click on a later pass: still refused
        app.synthetic_in_flight = false;
        assert!(save(&mut app, wider.clone()).is_err());
        // Settings closed and opened again: the person's own change is saved
        app.ui.dialog = None;
        app.end_agents_page_refusal();
        save(&mut app, wider).unwrap();
        assert_eq!(lightcraft_engine::agent_settings::load(&dir).read_root, "/everything");
        let _ = std::fs::remove_dir_all(dir);
    }
}
