//! App-level preview preferences, shared by Settings and the control command.

use serde_json::{Value, json};

use crate::{LightcraftApp, state::AppSettings};

/// Current preferences in command units: -1 means no user pixel limit.
pub fn value(settings: &AppSettings) -> Value {
    json!({"percent": settings.preview_percent, "pixelLimit": pixel_limit(settings)})
}

/// The saved zero sentinel expressed in the units shown in Settings.
pub fn pixel_limit(settings: &AppSettings) -> i64 {
    if settings.preview_limit == 0 { -1 } else { i64::from(settings.preview_limit) }
}

/// Query or atomically update `app.previewSize {percent?, pixelLimit?}`. Malformed,
/// fractional or unknown parameters fail before either preference changes.
pub fn command(app: &mut LightcraftApp, params: &Value) -> Result<Value, String> {
    if !params.is_null() && !params.is_object() {
        return Err("app.previewSize: parameters must be an object".into());
    }
    if let Some(fields) = params.as_object() {
        for key in fields.keys() {
            if !matches!(key.as_str(), "percent" | "pixelLimit") {
                return Err(format!("app.previewSize: unknown parameter `{key}` (percent, pixelLimit)"));
            }
        }
    }
    let percent = match params.get("percent") {
        None => app.ui.settings.preview_percent,
        Some(v) => v.as_u64().filter(|n| *n <= 100).ok_or("app.previewSize: percent must be an integer from 0 to 100")? as u32,
    };
    let limit = match params.get("pixelLimit") {
        None => app.ui.settings.preview_limit,
        Some(v) => match v.as_i64() {
            Some(-1) => 0,
            Some(n) if (1..=i64::from(u32::MAX)).contains(&n) => n as u32,
            _ => return Err("app.previewSize: pixelLimit must be -1 or an integer from 1 to 4294967295".into()),
        },
    };
    app.ui.settings.preview_percent = percent;
    app.ui.settings.preview_limit = limit;
    Ok(value(&app.ui.settings))
}
