//! The agent settings of Settings › AI Agents, shared by the app and `lightcraft-cli mcp`: the
//! control port agents connect on, the folders they should open from and save to, and what the CLI
//! does while LightCraft is closed. They are kept in [`FILE`] in the settings folder, beside the
//! connection file the app publishes for agents, so the CLI reads them without the app.
//!
//! Only the person changes them, on the Settings page: no command writes this file, so an agent
//! can't change its own folders or port.

use std::io::{self, Read};
use std::path::Path;

pub use craft_control::agents::{AgentSettings, WhenAppClosed};

/// The settings file in the settings folder.
pub const FILE: &str = "agent-settings.json";

/// The largest settings file read; the settings are a few short fields.
const MAX_BYTES: u64 = 64 * 1024;

/// The agent settings saved in the settings folder `dir`; the defaults when none are saved or the
/// file can't be read (the reason is logged), so neither the app nor the CLI fails over them.
pub fn load(dir: &Path) -> AgentSettings {
    let path = dir.join(FILE);
    let read = || -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        std::fs::File::open(&path)?.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::other(format!("larger than {MAX_BYTES} bytes")));
        }
        Ok(bytes)
    };
    match read() {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            log::warn!("agent settings {}: {e}; using the defaults", path.display());
            AgentSettings::default()
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => AgentSettings::default(),
        Err(e) => {
            log::warn!("agent settings {}: {e}; using the defaults", path.display());
            AgentSettings::default()
        }
    }
}

/// Saves `settings` in the settings folder `dir` (made if missing), replacing the file whole.
pub fn save(dir: &Path, settings: &AgentSettings) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(settings).map_err(io::Error::other)?;
    std::fs::create_dir_all(dir)?;
    lightcraft_catalog::safe_file::write_atomic(&dir.join(FILE), &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Settings page saves is what the CLI reads; a damaged file reads as the defaults.
    #[test]
    fn saved_settings_read_back_and_a_damaged_file_is_the_defaults() {
        let root = std::env::temp_dir().join(format!("lightcraft-agent-settings-{}", std::process::id()));
        let dir = root.join("new");
        let _ = std::fs::remove_dir_all(&root);
        let mut settings = AgentSettings::default();
        settings.read_root = "/agents/in".into();
        settings.when_app_closed = WhenAppClosed::Headless;
        save(&dir, &settings).unwrap();
        assert_eq!(load(&dir), settings);
        std::fs::write(dir.join(FILE), b"{not json").unwrap();
        assert_eq!(load(&dir), AgentSettings::default());
        let _ = std::fs::remove_dir_all(root);
    }
}
