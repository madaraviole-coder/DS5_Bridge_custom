use crate::settings::{bounded, extend, list, normalize_games, selected_fields, trimmed};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

pub fn settings(request: &Value) -> Value {
    normalize(
        &request["value"],
        request,
        request["trustedWorkspaces"] == true,
    )
}

pub(super) fn normalize(value: &Value, schema: &Value, trusted: bool) -> Value {
    let defaults = &schema["defaults"];
    let mut result = shared(value, defaults);
    result["selectedPresetId"] = allowed(
        &value["selectedPresetId"],
        list(&schema["presetIds"]),
        &defaults["selectedPresetId"],
    );
    result["uiScalePercent"] = allowed(
        &value["uiScalePercent"],
        list(&schema["uiScales"]),
        &defaults["uiScalePercent"],
    );
    result["uiTextScalePercent"] = allowed(
        &value["uiTextScalePercent"],
        list(&schema["textScales"]),
        &defaults["uiTextScalePercent"],
    );
    result["uiThemePreset"] = allowed(
        &value["uiThemePreset"],
        list(&schema["themes"]),
        &defaults["uiThemePreset"],
    );
    result["uiLocale"] = schema["locale"].clone();
    result["kitsuneInputLaunchOfferShown"] = json!(value["kitsuneInputLaunchOfferShown"] == true);
    result["firmwareLogDirectory"] = trimmed(&value["firmwareLogDirectory"]).map_or_else(
        || defaults["firmwareLogDirectory"].clone(),
        |path| json!(path),
    );
    result["selectedBridgePath"] = value["selectedBridgePath"]
        .as_str()
        .filter(|path| !path.trim().is_empty() && path.encode_utf16().count() <= 4096)
        .map_or(Value::Null, |path| json!(path));
    result["selectedBridgeUniqueId"] = value["selectedBridgeUniqueId"]
        .as_str()
        .filter(|id| hex(id, 16))
        .map_or(Value::Null, |id| json!(id.to_ascii_lowercase()));
    result["bridgeIdentities"] = bridge_identities(&value["bridgeIdentities"]);
    result["bridgeWorkspaces"] = if trusted {
        value["bridgeWorkspaces"].clone()
    } else {
        let mut workspaces = Map::new();
        for (key, workspace) in entries(&value["bridgeWorkspaces"]) {
            let key = key.trim().to_lowercase();
            let valid = hex(&key, 16)
                || key
                    .strip_prefix("path:")
                    .is_some_and(|path| !path.is_empty());
            if !valid || !workspace.is_object() {
                continue;
            }
            let mut input = defaults.clone();
            extend(&mut input, workspace);
            input["bridgeWorkspaces"] = json!({});
            workspaces.insert(
                key,
                selected_fields(
                    &normalize(&input, schema, true),
                    list(&schema["workspaceKeys"]),
                ),
            );
        }
        Value::Object(workspaces)
    };

    let controllers = profiles(
        &value["controllerProfiles"],
        &schema["defaultController"],
        "settings",
        |raw| shared(raw, &schema["defaultController"]["settings"]),
    );
    let remap = |raw: &Value| remap_map(raw, list(&schema["buttons"]));
    let remaps = profiles(
        &value["buttonRemappingProfiles"],
        &schema["defaultRemap"],
        "mappings",
        remap,
    );
    result["selectedControllerProfileId"] =
        selected_profile(&value["selectedControllerProfileId"], &controllers);
    result["selectedButtonRemappingProfileId"] =
        selected_profile(&value["selectedButtonRemappingProfileId"], &remaps);
    result["controllerBindings"] = bindings(&value["controllerBindings"], &controllers);
    result["gameProfiles"] = normalize_games(&json!({
        "profiles": value["gameProfiles"], "controllerProfiles": controllers, "remapProfiles": remaps
    }));
    result["controllerProfiles"] = controllers;
    result["buttonRemappingProfiles"] = remaps;
    result["buttonRemappingDraft"] = remap(&value["buttonRemappingDraft"]);

    let functions = chord_functions(&value["chordFunctions"]);
    result["chordAssignments"] = chord_assignments(&value["chordAssignments"], &functions, schema);
    result["chordFunctions"] = functions;
    if !value["touchpadSettings"].is_null() {
        result["touchpadSettings"] = value["touchpadSettings"].clone();
    }
    if truthy(&value["turboSettings"]) {
        let default = &defaults["turboSettings"];
        let raw = &value["turboSettings"];
        result["turboSettings"] = json!({
            "enabled": raw["enabled"].as_bool().unwrap_or(default["enabled"].as_bool().unwrap_or(false)),
            "speedCps": rounded(&raw["speedCps"], &default["speedCps"], 2, 30),
            "humanize": raw["humanize"].as_bool().unwrap_or(default["humanize"].as_bool().unwrap_or(false)),
            "buttonsMask": raw["buttonsMask"].as_f64().map(|number| number.trunc().rem_euclid(256.0) as u8).map_or_else(|| default["buttonsMask"].clone(), |mask| json!(mask)),
        });
    }
    if truthy(&value["gyroSettings"]) {
        extend(&mut result["gyroSettings"], &value["gyroSettings"]);
        for key in ["sensitivityYaw", "sensitivityPitch"] {
            result["gyroSettings"][key] = clamped(
                &value["gyroSettings"][key],
                &defaults["gyroSettings"][key],
                0.1,
                10.0,
            );
        }
    }
    if truthy(&value["stickCurveSettings"]) {
        for side in ["left", "right"] {
            extend(
                &mut result["stickCurveSettings"][side],
                &value["stickCurveSettings"][side],
            );
        }
    }
    if truthy(&value["multiActionsSettings"]) {
        let actions = &value["multiActionsSettings"];
        result["multiActionsSettings"] = json!({"enabled": truthy(&actions["enabled"]), "sequences": list(&actions["sequences"])});
    }
    for key in [
        "virtualCursorSettings",
        "pcWakeSettings",
        "modsServerSettings",
    ] {
        if truthy(&value[key]) {
            extend(&mut result[key], &value[key]);
        }
    }
    if truthy(&value["modsServerSettings"]) {
        result["modsServerSettings"]["port"] = clamped(
            &value["modsServerSettings"]["port"],
            &defaults["modsServerSettings"]["port"],
            1024.0,
            65535.0,
        );
    }
    result
}

fn shared(value: &Value, defaults: &Value) -> Value {
    let mut normalized = defaults.clone();
    for (key, fallback) in entries(defaults) {
        let input = &value[key];
        let integer_limits = match key.as_str() {
            "leftStickRadialDeadzonePercent" | "rightStickRadialDeadzonePercent" => {
                let fallback = if input.is_null() {
                    fallback.clone()
                } else {
                    json!(0)
                };
                normalized[key] = rounded(input, &fallback, 0, 50);
                continue;
            }
            "hapticsGainPercent" | "classicRumbleGainPercent" => Some((0, 500)),
            "hapticsBufferLength" => Some((16, 128)),
            "audioInterleaveMaxConsecutiveAudioSends" => Some((1, 64)),
            "audioInterleaveStateMaxAgeUs" => Some((250, 60000)),
            "triggerEffectIntensityPercent"
            | "speakerVolumePercent"
            | "micVolumePercent"
            | "lightbarBrightnessPercent" => Some((0, 100)),
            "speakerGainLevel" => Some((1, 7)),
            "audioReactiveHapticsGainPercent" => Some((0, 200)),
            "muteKeyboardUsage" => Some((1, 0x73)),
            "muteKeyboardModifiers" => Some((0, 15)),
            "idleDisconnectTimeoutMinutes" => Some((1, 120)),
            _ => None,
        };
        if let Some((min, max)) = integer_limits {
            normalized[key] = rounded(input, fallback, min, max);
            continue;
        }
        let choices: &[&str] = match key.as_str() {
            "triggerTestMode" => &["weapon", "vibration", "feedback"],
            "audioReactiveHapticsMode" => &["replace"],
            "audioReactiveHapticsBassFocus" => &["deep", "punchy", "wide"],
            "audioReactiveHapticsResponse" => &["subtle", "strong"],
            "audioReactiveHapticsAttack" => &["soft", "fast", "sharp"],
            "audioReactiveHapticsRelease" => &["tight", "smooth", "long"],
            "lightbarBatteryMode" => &["off", "low-warning", "battery-color"],
            "muteButtonMode" => &["normal", "keyboard", "quiet", "chord"],
            "muteKeyboardBehavior" => &["tap", "hold"],
            "pollingRateMode" => &["250", "500", "1000"],
            "hostPersonaMode" => &["dualsense", "dualsense-edge", "xbox", "ds4"],
            _ => &[],
        };
        if !choices.is_empty() {
            if input.as_str().is_some_and(|text| choices.contains(&text)) {
                normalized[key] = input.clone();
            }
        } else if key == "audioReactiveHapticsSource" {
            normalized[key] = audio_source(input, fallback);
        } else if key == "lightbarColor" {
            if let Some(color) = input
                .as_str()
                .filter(|color| color.strip_prefix('#').is_some_and(|digits| hex(digits, 6)))
            {
                normalized[key] = json!(color.to_ascii_lowercase());
            }
        } else if fallback.is_boolean() && input.is_boolean() {
            normalized[key] = input.clone();
        }
    }
    normalized
}

pub(super) fn audio_source(input: &Value, fallback: &Value) -> Value {
    if input == "system-audio" || input == "controller-audio" {
        return input.clone();
    }
    if input["kind"] != "app-session" {
        return fallback.clone();
    }
    let pid = input["processId"].as_f64().unwrap_or(0.0).max(0.0).round();
    let mut source = json!({"kind": "app-session", "processId": pid});
    for property in [
        "displayName",
        "executableName",
        "processPath",
        "sessionIdentifier",
        "sessionInstanceIdentifier",
    ] {
        if let Some(value) = trimmed(&input[property]) {
            source[property] = json!(value);
        }
    }
    if pid == 0.0 && source["processPath"].is_null() && source["executableName"].is_null() {
        fallback.clone()
    } else {
        source
    }
}

fn profiles(
    input: &Value,
    default: &Value,
    key: &str,
    normalize: impl Fn(&Value) -> Value,
) -> Value {
    let mut profiles = Map::new();
    profiles.insert("default".into(), default.clone());
    for value in list(input) {
        let Some(id) = bounded(&value["id"], 64).filter(|id| id != "default") else {
            continue;
        };
        let name = bounded(&value["name"], 48).unwrap_or_else(|| "Custom Profile".into());
        profiles.insert(
            id.clone(),
            json!({"id": id, "name": name, key: normalize(&value[key])}),
        );
    }
    json!(profiles.into_values().collect::<Vec<_>>())
}

fn remap_map(value: &Value, buttons: &[Value]) -> Value {
    Value::Object(
        buttons
            .iter()
            .filter_map(|button| {
                let key = button.as_str()?;
                Some((key.to_owned(), allowed(&value[key], buttons, button)))
            })
            .collect(),
    )
}

fn selected_profile(value: &Value, profiles: &Value) -> Value {
    if value.is_string() && list(profiles).iter().any(|row| row["id"] == *value) {
        value.clone()
    } else {
        json!("default")
    }
}

fn bridge_identities(value: &Value) -> Value {
    let mut identities = Map::new();
    for (id, identity) in entries(value) {
        if !hex(id, 16) || !identity.is_object() {
            continue;
        }
        let name = bounded(&identity["label"], 32);
        let primary = container_id(&identity["containerId"]);
        let mut seen = HashSet::new();
        let containers: Vec<_> = primary
            .iter()
            .cloned()
            .chain(
                list(&identity["containerIds"])
                    .iter()
                    .filter_map(container_id),
            )
            .filter(|container| seen.insert(container.clone()))
            .collect();
        let mut row = json!({"label": name, "containerId": primary});
        if containers.len() > usize::from(primary.is_some()) {
            row["containerIds"] = json!(containers);
        }
        identities.insert(id.to_ascii_lowercase(), row);
    }
    Value::Object(identities)
}

fn container_id(value: &Value) -> Option<String> {
    let value = value.as_str()?;
    let parts: Vec<_> = value.split('-').collect();
    (parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(part, size)| hex(part, size)))
    .then(|| value.to_ascii_lowercase())
}

fn bindings(value: &Value, profiles: &Value) -> Value {
    let ids: HashSet<_> = list(profiles)
        .iter()
        .filter_map(|profile| profile["id"].as_str())
        .collect();
    Value::Object(
        entries(value)
            .filter(|(address, value)| {
                hex(address, 12) && value.as_str().is_some_and(|id| ids.contains(id))
            })
            .map(|(address, value)| (address.to_ascii_lowercase(), value.clone()))
            .collect(),
    )
}

fn chord_functions(value: &Value) -> Value {
    const MEDIA: &[&str] = &[
        "play-pause",
        "next-track",
        "previous-track",
        "mute",
        "volume-up",
        "volume-down",
    ];
    const SETTINGS: &[&str] = &[
        "toggle-audio-haptics",
        "toggle-lightbar-override",
        "toggle-mic-mute",
        "sleep-controller",
        "show-battery",
        "persona-dualsense",
        "persona-dualsense-edge",
        "persona-ds4",
        "persona-xbox",
        "speaker-down",
        "speaker-up",
        "mic-down",
        "mic-up",
        "haptics-down",
        "haptics-up",
        "rumble-down",
        "rumble-up",
        "triggers-down",
        "triggers-up",
        "lighting-down",
        "lighting-up",
    ];
    let mut unique = Map::new();
    for (index, candidate) in list(value).iter().enumerate() {
        let id = bounded(&candidate["id"], 64).unwrap_or_else(|| format!("function-{}", index + 1));
        let kind = candidate["type"].as_str();
        let action = candidate["action"].as_str().unwrap_or_default();
        let name =
            |fallback: &str| bounded(&candidate["name"], 16).unwrap_or_else(|| fallback.to_owned());
        let row = match kind {
            Some("keyboard") => {
                let keys: Vec<_> = list(&candidate["keys"])
                    .iter()
                    .filter_map(|key| bounded(key, 24))
                    .take(4)
                    .collect();
                if keys.is_empty() {
                    continue;
                }
                json!({"id": id, "name": name("Shortcut"), "type": "keyboard", "keys": keys})
            }
            Some("media") => {
                let action = if MEDIA.contains(&action) {
                    action
                } else {
                    "play-pause"
                };
                json!({"id": id, "name": name("Media"), "type": "media", "action": action})
            }
            Some("controller-setting") if action != "toggle-kitsune-bar" => {
                let action = if SETTINGS.contains(&action) {
                    action
                } else {
                    "sleep-controller"
                };
                let fallback = if matches!(
                    action,
                    "haptics-down" | "haptics-up" | "rumble-down" | "rumble-up"
                ) {
                    20.0
                } else {
                    10.0
                };
                let step = js_number(candidate.get("stepPercent"))
                    .unwrap_or(fallback)
                    .clamp(1.0, 100.0)
                    .round() as u64;
                json!({"id": id, "name": name("Setting"), "type": "controller-setting", "action": action, "stepPercent": step})
            }
            _ => continue,
        };
        unique.insert(id, row);
    }
    json!(unique.into_values().take(64).collect::<Vec<_>>())
}

fn chord_assignments(input: &Value, functions: &Value, schema: &Value) -> Value {
    let ids: HashSet<_> = list(functions)
        .iter()
        .filter_map(|func| func["id"].as_str())
        .collect();
    json!(list(input).iter().enumerate().filter_map(|(index, row)| {
        let function_id = row["functionId"].as_str()?;
        if row["kind"] != "chord" || !ids.contains(function_id)
            || !list(&schema["chordStarters"]).contains(&row["starter"])
            || !list(&schema["chordButtons"]).contains(&row["button"])
        {
            return None;
        }
        let id = bounded(&row["id"], 64).unwrap_or_else(|| format!("assignment-{}", index + 1));
        Some(json!({"id": id, "kind": "chord", "starter": row["starter"], "button": row["button"], "functionId": function_id}))
    }).take(16).collect::<Vec<_>>())
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flat_map(Map::iter)
}

fn clamped(value: &Value, default: &Value, min: f64, max: f64) -> Value {
    value
        .as_f64()
        .map_or_else(|| default.clone(), |value| json!(value.clamp(min, max)))
}

fn rounded(value: &Value, default: &Value, min: u64, max: u64) -> Value {
    value.as_f64().map_or_else(
        || default.clone(),
        |value| json!(value.clamp(min as f64, max as f64).round() as u64),
    )
}

fn allowed(value: &Value, choices: &[Value], fallback: &Value) -> Value {
    if choices.contains(value) {
        value.clone()
    } else {
        fallback.clone()
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

fn js_number(value: Option<&Value>) -> Option<f64> {
    let number = match value? {
        Value::Number(value) => value.as_f64()?,
        Value::Null => 0.0,
        Value::Bool(value) => f64::from(u8::from(*value)),
        Value::String(value) => {
            let value = value.trim();
            if value.is_empty() {
                return Some(0.0);
            }
            if let Some((digits, radix)) = [
                ("0x", 16),
                ("0X", 16),
                ("0b", 2),
                ("0B", 2),
                ("0o", 8),
                ("0O", 8),
            ]
            .into_iter()
            .find_map(|(prefix, radix)| value.strip_prefix(prefix).map(|digits| (digits, radix)))
            {
                u64::from_str_radix(digits, radix).ok()? as f64
            } else {
                value.parse::<f64>().ok()?
            }
        }
        Value::Array(values) if values.is_empty() => 0.0,
        Value::Array(values) if values.len() == 1 && !values[0].is_boolean() => {
            return js_number(values.first())
        }
        _ => return None,
    };
    number.is_finite().then_some(number)
}
