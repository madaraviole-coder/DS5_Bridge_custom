#![cfg_attr(test, allow(dead_code))]

mod audio_controls;
mod audio_recovery;
#[cfg(not(test))]
mod backup;
#[cfg(not(test))]
mod bootloader;
#[cfg(not(test))]
mod bridge_polling;
mod bridge_session;
mod connection;
#[cfg(not(test))]
mod helper_process;
#[cfg(not(test))]
mod host_client;
#[cfg(not(test))]
mod ipc;
mod mods;
#[cfg(not(test))]
mod mods_server;
mod normalize;
mod orchestration;
mod profiles;
mod setting_actions;
mod settings;
#[cfg(not(test))]
mod wake_configuration;
#[cfg(not(test))]
mod windows_repair;
#[cfg(not(test))]
mod winusb_client;
#[cfg(not(test))]
mod workflow_host;

#[cfg(not(test))]
use napi::{Error, Result, Status};
#[cfg(not(test))]
use napi_derive::napi;
#[cfg(not(test))]
use serde_json::Value;

#[cfg(not(test))]
#[napi]
pub fn invoke(operation: String, request_json: String) -> Result<String> {
    let request: Value = serde_json::from_str(&request_json).map_err(bad_request)?;
    let response = match operation.as_str() {
        "mods.route" => mods::route(&request),
        "mods.respond" => mods::respond(&request),
        "connection.containers" => connection::containers(&request),
        "connection.lookup" => connection::lookup(&request),
        "connection.claim" => connection::claim(&request),
        "connection.order" => connection::order(&request),
        "connection.deduplicate" => connection::deduplicate(&request),
        "connection.rowIdentity" => connection::row_identity(&request),
        "connection.project" => connection::project(&request),
        "connection.follow" => connection::follow(&request),
        "connection.open" => connection::open(&request),
        "connection.persona" => connection::persona(&request),
        "audio.retry" => audio_recovery::retry(&request),
        "audio.exit" => audio_recovery::helper_exit(&request),
        "audio.action" => audio_recovery::action(&request),
        "audio.available" => audio_recovery::available(&request),
        "audio.event" => audio_recovery::helper_event(&request),
        "audio.controls" => audio_controls::controls(&request),
        "audio.controllerShortcut" => audio_controls::controller_shortcut(&request),
        "orchestration.ack" => orchestration::ack(&request),
        "orchestration.statusNotifications" => orchestration::status_notifications(&request),
        "profiles.foreground" => profiles::foreground(&request),
        "profiles.binding" => profiles::binding(&request),
        "settings.read" => settings::read(&request).map_err(bad_request)?,
        "settings.write" => settings::write(&request).map_err(bad_request)?,
        "settings.workspace" => settings::workspace(&request),
        "settings.workspaceKeyValid" => settings::workspace_key_valid(&request["key"]),
        "settings.profile" => settings::profile(&request),
        "settings.normalizeGames" => settings::normalize_games(&request),
        "settings.normalize" => normalize::settings(&request),
        "settings.update" => settings::update(&request),
        "settings.remapButton" => settings::remap_button(&request),
        "settings.preset" => settings::preset(&request),
        "settings.defaults" => settings::defaults(&request),
        "wake.decodeStatus" => wake_configuration::decode_status(&request)?,
        "wake.present" => wake_configuration::present(&request),
        _ => {
            return Err(bad_request(format!(
                "Unknown Rust core operation '{operation}'."
            )))
        }
    };
    serde_json::to_string(&response).map_err(bad_request)
}

#[cfg(not(test))]
fn bad_request(error: impl std::fmt::Display) -> Error {
    Error::new(Status::InvalidArg, error.to_string())
}
