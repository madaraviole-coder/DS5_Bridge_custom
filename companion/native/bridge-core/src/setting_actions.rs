use crate::{audio_controls, normalize};
use serde_json::{json, Value};

fn command(id: &str, value: f64) -> Value {
    json!({"kind": "command", "id": id, "value": value})
}

fn setting(id: &str, value: f64, patch: Value) -> Value {
    json!({"kind": "setting", "id": id, "value": value, "patch": patch})
}

fn bytes(mut effect: Value, payload: impl serde::Serialize) -> Value {
    effect["payload"] = json!(payload);
    effect
}

fn save(patch: Value) -> Value {
    json!({"kind": "save", "patch": patch})
}

fn status(patch: Value, emit: bool) -> Value {
    json!({"kind": "status", "patch": patch, "emit": emit})
}

fn hook(name: &str) -> Value {
    json!({"kind": name})
}

fn preset(mut patch: Value) -> Value {
    patch["selectedPresetId"] = json!("custom");
    patch
}

fn clamp(value: &Value, low: f64, high: f64) -> f64 {
    let value = value.as_f64().unwrap_or_else(|| match value.as_str() {
        Some("+Infinity") => high,
        Some("-Infinity") => low,
        _ => low,
    });
    value.round().clamp(low, high)
}

fn bit(enabled: bool) -> f64 {
    f64::from(u8::from(enabled))
}

fn numeric(value: &Value) -> f64 {
    value.as_f64().unwrap_or_default()
}

fn audio_reactive_patch(input: &Value, settings: &Value) -> Value {
    let field = |key: &str, setting: &str| {
        if input[key].is_null() {
            &settings[setting]
        } else {
            &input[key]
        }
    };
    let choice = |key, setting, choices: &[&str], fallback| {
        let value = field(key, setting);
        if value.as_str().is_some_and(|value| choices.contains(&value)) {
            value.clone()
        } else {
            json!(fallback)
        }
    };
    json!({
        "audioReactiveHapticsEnabled": input["enabled"].as_bool().unwrap_or(settings["audioReactiveHapticsEnabled"] == true),
        "audioReactiveHapticsSource": normalize::audio_source(
            field("source", "audioReactiveHapticsSource"), &json!("system-audio")
        ),
        "audioReactiveHapticsMode": choice("mode", "audioReactiveHapticsMode", &["replace"], "mix"),
        "audioReactiveHapticsGainPercent": field("gainPercent", "audioReactiveHapticsGainPercent")
            .as_f64().unwrap_or(100.0).round().clamp(0.0, 200.0),
        "audioReactiveHapticsBassFocus": choice("bassFocus", "audioReactiveHapticsBassFocus", &["deep", "punchy", "wide"], "balanced"),
        "audioReactiveHapticsResponse": choice("response", "audioReactiveHapticsResponse", &["subtle", "strong"], "balanced"),
        "audioReactiveHapticsAttack": choice("attack", "audioReactiveHapticsAttack", &["soft", "fast", "sharp"], "balanced"),
        "audioReactiveHapticsRelease": choice("release", "audioReactiveHapticsRelease", &["tight", "smooth", "long"], "balanced"),
    })
}

fn setting_flag(action: &str) -> Option<(&'static str, &'static str, bool, bool)> {
    Some(match action {
        "speakerGainAuto" => (
            "SET_SPEAKER_GAIN_AUTO",
            "speakerGainAutoEnabled",
            false,
            false,
        ),
        "headphonesOnly" => ("SET_HEADPHONES_ONLY", "headphonesOnlyEnabled", false, false),
        "classicV1" => (
            "SET_CLASSIC_RUMBLE_V1",
            "classicRumbleV1Enabled",
            true,
            false,
        ),
        "led" => ("SET_LED_ENABLED", "ledEnabled", false, false),
        "playerLed" => ("SET_PLAYER_LED_ENABLED", "playerLedEnabled", false, false),
        "lightbarRestore" => (
            "SET_LIGHTBAR_RESTORE_ENABLED",
            "lightbarRestoreEnabled",
            false,
            false,
        ),
        "idleDisconnect" => (
            "SET_IDLE_DISCONNECT_ENABLED",
            "idleDisconnectEnabled",
            false,
            false,
        ),
        "usbSuspendDisconnect" => (
            "SET_USB_SUSPEND_DISCONNECT_ENABLED",
            "usbSuspendDisconnectEnabled",
            false,
            true,
        ),
        "dockPowerOff" => (
            "SET_DOCK_POWER_OFF_ENABLED",
            "dockPowerOffEnabled",
            false,
            false,
        ),
        "wakeOnConnect" => ("SET_WAKE_ON_CONNECT", "wakeOnConnectEnabled", false, true),
        "sleepKeybind" => (
            "SET_SLEEP_KEYBIND_ENABLED",
            "sleepKeybindEnabled",
            false,
            true,
        ),
        "speakerVolumeShortcut" => (
            "SET_SPEAKER_VOLUME_SHORTCUT_ENABLED",
            "speakerVolumeShortcutEnabled",
            false,
            false,
        ),
        _ => return None,
    })
}

fn with_patch(settings: &Value, patch: &Value) -> Value {
    let mut next = settings.clone();
    if let (Some(next), Some(patch)) = (next.as_object_mut(), patch.as_object()) {
        next.extend(patch.clone());
    }
    next
}

pub fn plan(request: &Value) -> Result<Value, &'static str> {
    let action = request["action"].as_str().unwrap_or_default();
    let input = &request["input"];
    let first = &input[0];
    let settings = &request["settings"];
    let enabled = first == true;
    let switch = bit(enabled);
    let audio = |patch: &Value| {
        audio_controls::controls(&json!({
            "headset": request["headset"], "passthrough": request["passthrough"],
            "settings": with_patch(settings, patch),
        }))
    };
    let emit = || hook("emit");
    if let Some((command, field, custom, update_status)) = setting_flag(action) {
        let patch = json!({field: enabled});
        let changes = if custom {
            preset(patch.clone())
        } else {
            patch.clone()
        };
        let mut steps = vec![setting(command, switch, changes)];
        if update_status {
            steps.push(status(patch, true));
        }
        return Ok(json!(steps));
    }
    let steps = match action {
        "hapticsGain" | "classicGain" | "triggerIntensity" => {
            let limit = if action == "triggerIntensity" {
                100.0
            } else {
                numeric(&audio(&Value::Null)["gainLimit"])
            };
            let gain = clamp(first, 0.0, limit);
            let (id, field) = match action {
                "hapticsGain" => ("SET_HAPTICS_GAIN", "hapticsGainPercent"),
                "classicGain" => ("SET_CLASSIC_RUMBLE_GAIN", "classicRumbleGainPercent"),
                _ => (
                    "SET_TRIGGER_EFFECT_INTENSITY",
                    "triggerEffectIntensityPercent",
                ),
            };
            let mut patch = json!({field: gain});
            if action == "hapticsGain" && gain > 0.0 && settings["hapticsEnabled"] != true {
                patch["hapticsEnabled"] = json!(true);
            }
            vec![setting(id, numeric(&audio(&patch)[action]), preset(patch))]
        }
        "hapticsEnabled" | "classicEnabled" | "adaptiveTriggers" => {
            let (id, field, effective) = match action {
                "hapticsEnabled" => ("SET_HAPTICS_GAIN", "hapticsEnabled", "hapticsGain"),
                "classicEnabled" => (
                    "SET_CLASSIC_RUMBLE_GAIN",
                    "classicRumbleEnabled",
                    "classicGain",
                ),
                _ => (
                    "SET_TRIGGER_EFFECT_INTENSITY",
                    "adaptiveTriggersEnabled",
                    "triggerIntensity",
                ),
            };
            let patch = json!({field: enabled});
            let mut steps = vec![setting(
                id,
                numeric(&audio(&patch)[effective]),
                preset(patch),
            )];
            if action == "hapticsEnabled" {
                steps.extend([hook("audioHapticsIfConnected"), hook("audioEngine")]);
            } else if action == "adaptiveTriggers" && !enabled {
                steps.push(hook("resetTriggersIfConnected"));
            }
            steps
        }
        "feedbackBoost" => {
            let mut patch = json!({"feedbackBoostEnabled": enabled});
            if !enabled {
                for field in ["hapticsGainPercent", "classicRumbleGainPercent"] {
                    patch[field] = json!(numeric(&settings[field]).min(200.0));
                }
            }
            vec![save(patch), hook("feedbackIfConnected"), emit()]
        }
        "triggerTestMode" => vec![save(preset(json!({"triggerTestMode": first}))), emit()],
        "hapticsBuffer" => {
            let length = clamp(first, 16.0, 128.0);
            vec![setting(
                "SET_HAPTICS_BUFFER_LENGTH",
                length,
                json!({"hapticsBufferLength": length}),
            )]
        }
        "speakerVolume" => {
            let volume = clamp(first, 0.0, 100.0);
            let patch = json!({"speakerVolumePercent": volume});
            let mut steps = Vec::with_capacity(4);
            if settings["speakerEnabled"] == true {
                steps.push(json!({"kind": "firmwareSpeakerVolume", "value": volume}));
            }
            steps.extend([save(preset(patch.clone())), status(patch, false), emit()]);
            steps
        }
        "speakerGain" => {
            let gain = clamp(first, 1.0, 7.0);
            let patch = json!({"speakerGainLevel": gain});
            vec![
                command("SET_SPEAKER_GAIN", gain),
                save(patch.clone()),
                status(patch, false),
                emit(),
            ]
        }
        "speakerEnabled" => vec![
            json!({"kind": "firmwareSpeakerVolume", "value": if enabled { numeric(&settings["speakerVolumePercent"]) } else { 0.0 }}),
            save(preset(json!({"speakerEnabled": enabled}))),
            emit(),
        ],
        "micVolume" => {
            let volume = clamp(first, 0.0, 100.0);
            vec![
                command("SET_MIC_VOLUME", volume),
                save(preset(json!({"micVolumePercent": volume}))),
                emit(),
            ]
        }
        "micMute" => vec![
            command("SET_MIC_MUTE", switch),
            save(preset(json!({"micMuted": enabled}))),
            emit(),
            hook("micKeepalive"),
        ],
        "duplexMic" => {
            let mut steps = Vec::with_capacity(6);
            let mute = command("SET_MIC_MUTE", bit(!enabled));
            let duplex = command("SET_DUPLEX_ENABLED", switch);
            // Never briefly enable a muted microphone and flash the mute LED.
            steps.extend(if enabled {
                [mute, duplex]
            } else {
                [duplex, mute]
            });
            steps.extend([
                save(preset(
                    json!({"duplexMicEnabled": enabled, "micMuted": !enabled}),
                )),
                hook(if enabled {
                    "micKeepalive"
                } else {
                    "stopMicKeepalive"
                }),
                hook("readAudioStatus"),
                emit(),
            ]);
            steps
        }
        "audioReactive" => {
            if request["audioSupported"] != true {
                return Err("Audio reactive haptics require updated bridge firmware.");
            }
            let patch = audio_reactive_patch(first, settings);
            let effective = audio(&patch);
            vec![
                bytes(
                    command(
                        "SET_AUDIO_REACTIVE_HAPTICS",
                        numeric(&effective["firmwareHaptics"]),
                    ),
                    &effective["hapticsPayload"],
                ),
                save(preset(patch)),
                hook("audioEngine"),
                emit(),
            ]
        }
        "lightbarColor" => {
            let hex = first
                .as_str()
                .and_then(|text| text.strip_prefix('#'))
                .filter(|hex| hex.len() == 6 && hex.bytes().all(|digit| digit.is_ascii_hexdigit()))
                .unwrap_or("0000ff");
            let [_, red, green, blue] = u32::from_str_radix(hex, 16).unwrap().to_be_bytes();
            let patch = json!({
                "lightbarColor": format!("#{}", hex.to_ascii_lowercase()),
                "lightbarBrightnessPercent": clamp(&input[1], 0.0, 100.0),
            });
            let brightness = numeric(&audio(&patch)["brightness"]);
            vec![
                bytes(
                    command("SET_LIGHTBAR_COLOR", brightness),
                    [red, green, blue],
                ),
                save(preset(patch)),
                status(
                    json!({"lightbarColor": {"red": red, "green": green, "blue": blue, "brightnessPercent": brightness}}),
                    false,
                ),
                emit(),
            ]
        }
        "lightbarOverride" => {
            let patch = json!({"lightbarOverrideEnabled": enabled});
            vec![
                command("SET_LIGHTBAR_OVERRIDE", switch),
                save(preset(patch.clone())),
                status(patch, false),
                emit(),
            ]
        }
        "lightbarEnabled" => vec![
            save(preset(json!({"lightbarEnabled": enabled}))),
            hook("lightbarIfConnected"),
            emit(),
        ],
        "lightbarBatteryMode" => {
            let patch = json!({"lightbarBatteryMode": first});
            vec![setting(
                "SET_LIGHTBAR_BATTERY_MODE",
                numeric(&audio(&patch)["batteryMode"]),
                patch,
            )]
        }
        "muteButton" => {
            let mode = match first.as_str() {
                Some("keyboard") => 1,
                Some("quiet") => 2,
                Some("chord") => 3,
                _ => 0,
            };
            let usage = clamp(&input[1], 1.0, 115.0) as u8;
            let modifiers = clamp(&input[2], 0.0, 15.0) as u8;
            let chord = mode == 1 && input[4] == true;
            let flags = modifiers
                | (if input[3] == "hold" { 0x80 } else { 0 })
                | (if chord { 0x10 } else { 0 });
            let patch = json!({"muteButtonMode": first, "muteKeyboardUsage": usage, "muteKeyboardModifiers": modifiers,
                "muteKeyboardBehavior": input[3], "muteKeyboardChordStarterEnabled": chord});
            vec![
                bytes(
                    command("SET_MUTE_BUTTON_ACTION", f64::from(mode)),
                    [usage, flags],
                ),
                save(preset(patch.clone())),
                status(patch, false),
                emit(),
            ]
        }
        "radialDeadzones" => {
            let left = numeric(first).round().clamp(0.0, 50.0) as u8;
            let right = numeric(&input[1]).round().clamp(0.0, 50.0) as u8;
            let patch = preset(
                json!({"leftStickRadialDeadzonePercent": left, "rightStickRadialDeadzonePercent": right}),
            );
            vec![bytes(
                setting("SET_RADIAL_DEADZONES", 0.0, patch),
                [left, right],
            )]
        }
        "audioInterleave" => {
            let run = numeric(first).round().clamp(1.0, 64.0);
            let age = numeric(&input[1]).round().clamp(250.0, 60000.0) as u16;
            let patch = json!({"audioInterleaveMaxConsecutiveAudioSends": run, "audioInterleaveStateMaxAgeUs": age});
            vec![bytes(
                setting("SET_AUDIO_INTERLEAVE", run, patch),
                age.to_le_bytes(),
            )]
        }
        "idleTimeout" => {
            let minutes = clamp(first, 1.0, 120.0);
            vec![setting(
                "SET_IDLE_DISCONNECT_TIMEOUT",
                minutes,
                json!({"idleDisconnectTimeoutMinutes": minutes}),
            )]
        }
        "pollingRate" => {
            let (mode, value) = match first.as_str() {
                Some("250") => ("250", 0.0),
                Some("500") => ("500", 1.0),
                _ => ("1000", 2.0),
            };
            vec![setting(
                "SET_POLLING_RATE_MODE",
                value,
                json!({"pollingRateMode": mode}),
            )]
        }
        "hostPersona" => {
            let (mode, value) = match first.as_str() {
                Some("dualsense-edge") => ("dualsense-edge", 7.0),
                Some("xbox") => ("xbox", 1.0),
                Some("ds4") => ("ds4", 2.0),
                _ => ("dualsense", 0.0),
            };
            let previous = request["hostPersonaMode"]
                .as_str()
                .or_else(|| settings["hostPersonaMode"].as_str())
                .unwrap_or("dualsense");
            let mut steps = Vec::with_capacity(5);
            if previous != mode {
                steps.push(hook("readDefaultRender"));
            }
            steps.extend([
                command("SET_HOST_PERSONA", value),
                save(json!({"hostPersonaMode": mode})),
            ]);
            if previous != mode {
                steps.push(json!({"kind": "hostPersonaTransition", "mode": mode, "previousMode": previous}));
            }
            steps.push(emit());
            steps
        }
        "powerSaving" => vec![
            save(json!({"controllerPowerSavingEnabled": enabled})),
            hook("updatePowerSaving"),
            emit(),
        ],
        "edgeProfile" => {
            let connected = request["connected"] == true;
            let mut steps = Vec::with_capacity(3);
            if connected && !enabled {
                steps.push(hook("chordsUnblocked"));
            }
            steps.push(setting(
                "SET_EDGE_PROFILE_SWITCHING_BLOCKED",
                switch,
                json!({"edgeProfileSwitchingBlocked": enabled}),
            ));
            if connected {
                steps.push(hook("chords"));
            }
            steps
        }
        "chordConfiguration" => vec![
            save(json!({"chordFunctions": first, "chordAssignments": input[1]})),
            hook("chordsIfConnected"),
            emit(),
        ],
        "chordFunctions" => vec![
            save(
                json!({"chordFunctions": first, "chordAssignments": settings["chordAssignments"]}),
            ),
            hook("chordsIfConnected"),
            emit(),
        ],
        "chordAssignments" => vec![
            save(json!({"chordFunctions": settings["chordFunctions"], "chordAssignments": first})),
            hook("chordsIfConnected"),
            emit(),
        ],
        "touchpad" => vec![
            save(json!({"touchpadSettings": first})),
            hook("touchpadIfConnected"),
            emit(),
        ],
        "turbo" => vec![
            save(json!({"turboSettings": first})),
            hook("turboIfConnected"),
            emit(),
        ],
        "restoreDefaults" => vec![
            command("RESTORE_DEFAULTS", 0.0),
            hook("restoreDefaults"),
            hook("audioEngine"),
            emit(),
        ],
        _ => return Err("Unknown bridge setting action."),
    };
    Ok(json!(steps))
}
