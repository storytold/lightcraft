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
    let by_control = touched_by_control(ui.ctx(), app.synthetic_in_flight);
    let status = app.agents.status();
    let out = craft::automation::ui::agents::AgentsPage::new(PAGE, &mut draft, &status).mcp_flag(true).show(ui);
    if !out.changed {
        return;
    }
    let settings = draft.to::<Value>().and_then(|v| serde_json::from_value(v[PAGE].clone()).ok());
    if let Some(settings) = settings
        && let Err(e) = save(app, settings, by_control)
    {
        log::warn!("{e}");
        let ctx = ui.ctx().clone();
        app.toast_error(&ctx, e);
    }
}

/// Whether control input reached the page since it was shown: this pass's input (`synthetic`), or
/// an earlier pass's while the page stayed on screen. A path an agent typed is committed only when
/// the field loses the focus, which may be the person's own click, so the page stays refused until
/// it is shown anew.
#[cfg(not(target_arch = "wasm32"))]
fn touched_by_control(ctx: &egui::Context, synthetic: bool) -> bool {
    let id = egui::Id::unique("settings.agents.byControl");
    let pass = ctx.cumulative_pass_nr();
    let (touched, last) = ctx.data(|d| d.get_temp::<(bool, u64)>(id)).unwrap_or((false, 0));
    // not drawn on the previous passes: Settings or this page was opened again
    let touched = synthetic || (touched && last.saturating_add(2) >= pass);
    ctx.data_mut(|d| d.insert_temp(id, (touched, pass)));
    touched
}

/// The page changed `settings`: saved for the app and `lightcraft-cli mcp`, unless control input
/// reached the page (an agent or a script, not the person: [`touched_by_control`]).
#[cfg(not(target_arch = "wasm32"))]
fn save(app: &mut LightcraftApp, settings: lightcraft_engine::agent_settings::AgentSettings, by_control: bool) -> Result<(), String> {
    if by_control {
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

        let ctx = egui::Context::default();
        assert!(save(&mut app, wider.clone(), touched_by_control(&ctx, true)).is_err());
        assert_eq!(app.agents.settings().read_root, "", "not taken");
        assert_eq!(lightcraft_engine::agent_settings::load(&dir).read_root, "", "not saved");

        // typed by control input, committed by the person's click on the next pass: still refused
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        assert!(save(&mut app, wider.clone(), touched_by_control(&ctx, false)).is_err());
        // the page shown anew, the person's own change
        let fresh = egui::Context::default();
        save(&mut app, wider, touched_by_control(&fresh, false)).unwrap();
        assert_eq!(lightcraft_engine::agent_settings::load(&dir).read_root, "/everything");
        let _ = std::fs::remove_dir_all(dir);
    }
}
