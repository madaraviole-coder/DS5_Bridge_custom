use napi::{Error, Result};
use napi_derive::napi;
use serde_json::{json, Value};

#[napi]
pub async fn write_settings_backup(
    path: String,
    exported_at: String,
    settings: String,
) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let settings: Value = serde_json::from_str(&settings).map_err(json_error)?;
        let text = serde_json::to_string_pretty(&json!({
            "app": "DS5 Companion / Kitsune",
            "version": "1.0.0",
            "exportedAt": exported_at,
            "settings": settings
        }))
        .map_err(json_error)?;
        std::fs::write(path, text).map_err(Error::from)
    })
    .await
    .map_err(|error| Error::from_reason(error.to_string()))?
}

#[napi]
pub async fn read_settings_backup(path: String) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(path).map_err(Error::from)?;
        let parsed: Value = serde_json::from_slice(&bytes).map_err(json_error)?;
        let settings = parsed
            .get("settings")
            .filter(|settings| !settings.is_null())
            .unwrap_or(&parsed);
        Ok(settings.to_string())
    })
    .await
    .map_err(|error| Error::from_reason(error.to_string()))?
}

fn json_error(error: serde_json::Error) -> Error {
    Error::from_reason(error.to_string())
}
