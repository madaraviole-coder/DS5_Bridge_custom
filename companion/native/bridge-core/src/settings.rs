use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;

const DEFAULT_ID: &str = "default";
const CUSTOM_ID: &str = "custom";
const SCHEMA_VERSION: u64 = 5;
const BRIDGE_BOOKKEEPING: &[&str] = &[
    "selectedBridgePath",
    "selectedBridgeUniqueId",
    "bridgeIdentities",
    "bridgeWorkspaces",
];

pub fn preset(request: &Value) -> Value {
    let settings = &request["settings"];
    let mut next = settings.clone();
    let mut custom = request["custom"].clone();
    if settings["selectedPresetId"] == CUSTOM_ID {
        custom = settings.clone();
    }
    let preset = request["preset"]
        .as_str()
        .filter(|id| list(&request["presetIds"]).iter().any(|value| value == *id))
        .unwrap_or_else(|| request["fallbackPreset"].as_str().unwrap_or(CUSTOM_ID));
    if preset == CUSTOM_ID {
        next = custom.clone();
        next["kitsuneInputLaunchOfferShown"] = settings["kitsuneInputLaunchOfferShown"].clone();
        copy_bookkeeping(&mut next, settings);
    } else {
        extend(&mut next, &request["patch"]);
    }
    next["selectedPresetId"] = json!(preset);
    json!({"settings": next, "custom": custom, "normalize": preset != CUSTOM_ID})
}

pub fn defaults(request: &Value) -> Value {
    let settings = &request["settings"];
    let mut next = request["defaults"].clone();
    copy_bookkeeping(&mut next, settings);
    for key in [
        "firmwareLogDirectory",
        "kitsuneInputPromotionDismissed",
        "kitsuneInputLaunchOfferShown",
    ] {
        next[key] = settings[key].clone();
    }
    let mut profiles = list(&settings["controllerProfiles"]).to_vec();
    let default = request["defaultController"].clone();
    if let Some(index) = profiles
        .iter()
        .position(|profile| profile["id"] == DEFAULT_ID)
    {
        profiles[index] = default;
    } else {
        profiles.insert(0, default);
    }
    next["selectedControllerProfileId"] = json!(DEFAULT_ID);
    next["controllerProfiles"] = json!(profiles);
    next
}

pub fn update(request: &Value) -> Value {
    let workspace_keys = list(&request["workspaceKeys"]);
    let default_workspace = selected_fields(&request["defaults"], workspace_keys);
    let normalized = crate::normalize::settings(request);
    let mut settings = transition_workspace(
        &request["previous"],
        &normalized,
        workspace_keys,
        &default_workspace,
    );
    let controller_keys = list(&request["controllerKeys"]);
    let changed = list(&request["changed"]);
    if request["selectedControllerChanged"] != true
        && changed.iter().any(|key| controller_keys.contains(key))
    {
        sync_profile(&mut settings, request, "controller", "defaultController");
    }
    let custom = if settings["selectedPresetId"] == CUSTOM_ID {
        &settings
    } else {
        &request["custom"]
    };
    json!({"settings": settings, "custom": custom})
}

pub fn remap_button(request: &Value) -> Value {
    let current = &request["value"];
    let buttons = list(&request["buttons"]);
    let button = &request["button"];
    let target = &request["target"];
    if !buttons.contains(button) || !buttons.contains(target) {
        return Value::Null;
    }
    let Some(button) = button.as_str() else {
        return Value::Null;
    };
    if current["buttonRemappingDraft"][button] == *target {
        return Value::Null;
    }
    let mut raw = current.clone();
    raw["buttonRemappingDraft"][button] = target.clone();
    let mut settings =
        crate::normalize::normalize(&raw, request, request["trustedWorkspaces"] == true);
    sync_profile(&mut settings, request, "remap", "defaultRemap");
    let custom = if settings["selectedPresetId"] == CUSTOM_ID {
        &settings
    } else {
        &request["custom"]
    };
    json!({"settings": settings, "custom": custom})
}

fn sync_profile(settings: &mut Value, schema: &Value, kind: &str, default_key: &str) {
    let patch = profile(&json!({
        "settings": settings, "kind": kind, "action": "sync",
        "keys": schema["controllerKeys"], "defaultProfile": schema[default_key]
    }));
    extend(settings, &patch);
    *settings = crate::normalize::normalize(settings, schema, true);
}

fn copy_bookkeeping(next: &mut Value, settings: &Value) {
    for key in BRIDGE_BOOKKEEPING {
        next[*key] = settings[*key].clone();
    }
}

pub fn read(request: &Value) -> io::Result<Value> {
    let path = input_path(request)?;
    let bytes = fs::read(path)?;
    let value = serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes))?;
    Ok(migrate(value))
}

fn migrate(mut value: Value) -> Value {
    let Some(settings) = value.as_object_mut() else {
        return value;
    };
    if settings
        .get("settingsSchemaVersion")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .floor()
        >= SCHEMA_VERSION as f64
    {
        return value;
    }
    settings.insert("settingsSchemaVersion".into(), json!(SCHEMA_VERSION));
    let zoom = legacy_zoom(settings.get("uiScalePercent"));
    settings.insert("uiScalePercent".into(), json!(zoom));
    if let Some(profile) = settings
        .get_mut("customProfile")
        .and_then(Value::as_object_mut)
    {
        let zoom = legacy_zoom(profile.get("uiScalePercent"));
        profile.insert("uiScalePercent".into(), json!(zoom));
    }
    value
}

fn legacy_zoom(value: Option<&Value>) -> u32 {
    match value.and_then(Value::as_f64) {
        Some(75.0) => 60,
        Some(125.0) => 100,
        Some(150.0) => 120,
        _ => 80,
    }
}

pub fn write(request: &Value) -> io::Result<Value> {
    let path = input_path(request)?;
    let mut data = json!({"settingsSchemaVersion": SCHEMA_VERSION});
    extend(&mut data, &request["settings"]);
    let mut custom = request["custom"].clone();
    custom["bridgeWorkspaces"] = json!({});
    data["customProfile"] = custom;
    let text = serde_json::to_string_pretty(&data)? + "\n";
    if request["lastWritten"] == text {
        return Ok(json!(text));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(".tmp");
    if fs::write(&temporary, &text)
        .and_then(|()| fs::rename(&temporary, path))
        .is_err()
    {
        fs::write(path, &text)?;
        let _ = fs::remove_file(temporary);
    }
    Ok(json!(text))
}

fn input_path(request: &Value) -> io::Result<&Path> {
    request["path"]
        .as_str()
        .map(Path::new)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing settings file path."))
}

pub fn workspace(request: &Value) -> Value {
    let settings = &request["settings"];
    let keys = list(&request["keys"]);
    match request["action"].as_str() {
        Some("key") => json!(workspace_key(settings)),
        Some("capture") => selected_fields(settings, keys),
        Some("save") => {
            let mut next = settings.clone();
            if let Some(key) = workspace_key(settings) {
                next["bridgeWorkspaces"][key] = selected_fields(settings, keys);
            }
            next
        }
        Some("transition") => {
            transition_workspace(&request["previous"], settings, keys, &request["defaults"])
        }
        _ => Value::Null,
    }
}

fn transition_workspace(
    previous: &Value,
    settings: &Value,
    keys: &[Value],
    defaults: &Value,
) -> Value {
    let previous_key = workspace_key(previous);
    let next_key = workspace_key(settings);
    if previous_key == next_key {
        return settings.clone();
    }
    let mut next = settings.clone();
    if let Some(key) = &previous_key {
        next["bridgeWorkspaces"][key] = selected_fields(previous, keys);
    }
    let Some(key) = next_key else { return next };
    let same_path = previous["selectedBridgePath"]
        .as_str()
        .zip(settings["selectedBridgePath"].as_str())
        .is_some_and(|(a, b)| {
            !a.is_empty() && !b.is_empty() && a.to_lowercase() == b.to_lowercase()
        });
    let incoming = next["bridgeWorkspaces"]
        .get(&key)
        .cloned()
        .unwrap_or_else(|| {
            if previous_key.is_none() || same_path {
                selected_fields(settings, keys)
            } else {
                defaults.clone()
            }
        });
    extend(&mut next, &incoming);
    next["bridgeWorkspaces"][&key] = incoming;
    next
}

pub fn workspace_key_valid(key: &Value) -> Value {
    json!(key.as_str().is_some_and(|key| {
        (key.len() == 16
            && key
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
            || key
                .strip_prefix("path:")
                .is_some_and(|path| !path.is_empty())
    }))
}

fn workspace_key(settings: &Value) -> Option<String> {
    let id = trimmed(&settings["selectedBridgeUniqueId"])
        .unwrap_or_default()
        .to_ascii_lowercase();
    if id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Some(id);
    }
    let path = trimmed(&settings["selectedBridgePath"])?;
    Some(format!("path:{}", path.to_lowercase()))
}

pub fn profile(request: &Value) -> Value {
    let settings = &request["settings"];
    let action = request["action"].as_str().unwrap_or_default();
    if action.starts_with("game-") {
        return game_patch(request, settings, action);
    }
    let (collection, selected, profile_key, draft) = if request["kind"] == "remap" {
        (
            "buttonRemappingProfiles",
            "selectedButtonRemappingProfileId",
            "mappings",
            Some("buttonRemappingDraft"),
        )
    } else {
        (
            "controllerProfiles",
            "selectedControllerProfileId",
            "settings",
            None,
        )
    };
    let profiles = list(&settings[collection]);
    let default = &request["defaultProfile"];
    let mappings = draft.map_or_else(
        || selected_fields(settings, list(&request["keys"])),
        |draft| settings[draft].clone(),
    );
    let current_profile = settings[selected].as_str().unwrap_or(DEFAULT_ID);
    let id = request["id"].as_str().unwrap_or_default();
    let existing = profiles.iter().find(|profile| profile["id"] == id);
    let make_selection = |result: &Value| {
        let mut patch = json!({selected: result["id"]});
        if let Some(draft) = draft {
            patch[draft] = result[profile_key].clone();
        } else {
            extend(&mut patch, &result[profile_key]);
        }
        patch
    };
    match action {
        "select" => make_selection(existing.or_else(|| profiles.first()).unwrap_or(default)),
        "save" => {
            let name = bounded(&request["name"], 48)
                .unwrap_or_else(|| profile_name(profiles, draft.is_none()));
            let mut next = profiles.to_vec();
            next.push(json!({"id": id, "name": name, profile_key: mappings}));
            let mut patch = json!({selected: id, collection: next});
            if let Some(draft) = draft {
                patch[draft] = mappings;
            }
            patch
        }
        "update" if id != DEFAULT_ID && existing.is_some() => {
            let mut patch =
                json!({collection: replace_profiles(profiles, id, profile_key, &mappings)});
            if let Some(draft) = draft {
                patch[draft] = mappings;
            }
            patch
        }
        "rename" if id != DEFAULT_ID => bounded(&request["name"], 48).map_or(
            Value::Null,
            |name| json!({collection: replace_profiles(profiles, id, "name", &json!(name))}),
        ),
        "delete" if id != DEFAULT_ID => {
            let next: Vec<_> = profiles
                .iter()
                .filter(|item| item["id"] != id)
                .cloned()
                .collect();
            let fallback = if draft.is_some() {
                next.iter().find(|item| item["id"] == DEFAULT_ID)
            } else {
                next.first()
            };
            let mut patch = make_selection(fallback.unwrap_or(default));
            // The controller fallback is applied after the collection field in the old store.
            patch[collection] = json!(next);
            patch
        }
        "restore" if draft.is_some() => make_selection(default),
        "sync" => {
            let chosen = if current_profile == DEFAULT_ID {
                CUSTOM_ID
            } else {
                current_profile
            };
            let mut next = replace_profiles(profiles, chosen, profile_key, &mappings);
            if current_profile == DEFAULT_ID
                && !profiles.iter().any(|profile| profile["id"] == CUSTOM_ID)
            {
                next.push(json!({"id": CUSTOM_ID, "name": "Custom", profile_key: mappings}));
            }
            let mut patch = json!({collection: next});
            if current_profile == DEFAULT_ID {
                patch[selected] = json!(CUSTOM_ID);
            }
            if let Some(draft) = draft {
                patch[draft] = mappings;
            }
            patch
        }
        _ => Value::Null,
    }
}

fn replace_profiles(profiles: &[Value], id: &str, field: &str, value: &Value) -> Vec<Value> {
    profiles
        .iter()
        .map(|profile| {
            let mut profile = profile.clone();
            if profile["id"] == id {
                profile[field] = value.clone();
            }
            profile
        })
        .collect()
}

fn game_patch(request: &Value, settings: &Value, action: &str) -> Value {
    let mut profiles = list(&settings["gameProfiles"]).to_vec();
    if action == "game-delete" {
        profiles.retain(|profile| profile["id"] != request["id"]);
    } else {
        let candidate = &request["candidate"];
        let (Some(name), Some(exe)) = (
            bounded(&candidate["name"], 64),
            bounded(&candidate["executableName"], 128),
        ) else {
            return Value::Null;
        };
        let id = trimmed(&candidate["id"])
            .unwrap_or_else(|| request["id"].as_str().unwrap_or_default().to_owned());
        let next = json!({
            "id": id, "name": name, "executableName": exe,
            "controllerProfileId": trimmed(&candidate["controllerProfileId"]).unwrap_or_else(|| DEFAULT_ID.to_owned()),
            "buttonRemappingProfileId": trimmed(&candidate["buttonRemappingProfileId"])
        });
        if let Some(entry) = profiles.iter_mut().find(|entry| entry["id"] == id) {
            *entry = next;
        } else {
            profiles.push(next);
        }
    }
    json!({"gameProfiles": profiles})
}

pub fn normalize_games(request: &Value) -> Value {
    let controllers = list(&request["controllerProfiles"]);
    let remaps = list(&request["remapProfiles"]);
    let fallback = controllers
        .first()
        .and_then(|profile| profile["id"].as_str())
        .unwrap_or(DEFAULT_ID);
    let mut seen = HashSet::new();
    let rows: Vec<_> = list(&request["profiles"]).iter().filter_map(|profile| {
        let id = trimmed(&profile["id"])?;
        let name = bounded(&profile["name"], 64)?;
        let executable = bounded(&profile["executableName"], 128)?;
        if !seen.insert(id.clone()) { return None }
        let controller = trimmed(&profile["controllerProfileId"]).filter(|id| controllers.iter().any(|profile| profile["id"] == *id));
        let remap = trimmed(&profile["buttonRemappingProfileId"]).filter(|id| remaps.iter().any(|profile| profile["id"] == *id));
        let mut game = json!({
            "id": id, "name": name, "executableName": executable, "controllerProfileId": controller.as_deref().unwrap_or(fallback)
        });
        if let Some(remap) = remap {
            game["buttonRemappingProfileId"] = json!(remap);
        }
        Some(game)
    }).collect();
    json!(rows)
}

fn profile_name(profiles: &[Value], first_custom: bool) -> String {
    if first_custom && !profiles.iter().any(|profile| profile["name"] == "Custom") {
        return "Custom".into();
    }
    let mut index = 1;
    loop {
        let candidate = format!("Custom Profile {index}");
        if !profiles.iter().any(|profile| profile["name"] == candidate) {
            return candidate;
        }
        index += 1;
    }
}

pub(super) fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

pub(super) fn trimmed(value: &Value) -> Option<String> {
    let trimmed = value.as_str()?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) fn bounded(value: &Value, limit: usize) -> Option<String> {
    let text = trimmed(value)?;
    Some(String::from_utf16_lossy(
        &text.encode_utf16().take(limit).collect::<Vec<_>>(),
    ))
}

pub(super) fn selected_fields(settings: &Value, keys: &[Value]) -> Value {
    let fields: Map<String, Value> = keys
        .iter()
        .filter_map(|key| {
            let key = key.as_str()?;
            Some((key.to_owned(), settings.get(key)?.clone()))
        })
        .collect();
    Value::Object(fields)
}

pub(super) fn extend(target: &mut Value, source: &Value) {
    if let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object()) {
        target.extend(source.clone());
    }
}
