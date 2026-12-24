use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum Step {
    Command {
        id: &'static str,
        value: f64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        payload: Vec<u8>,
        #[serde(rename = "ignoreResult", skip_serializing_if = "std::ops::Not::not")]
        ignore_result: bool,
        #[serde(rename = "skipRevision", skip_serializing_if = "std::ops::Not::not")]
        skip_revision: bool,
    },
    Lightbar,
    BatteryMode,
    HapticsGain,
    ClassicRumbleGain,
    TriggerIntensity,
    AudioHaptics,
    AudioEngine,
    Speaker,
    SpeakerVolume {
        value: f64,
    },
    Remap,
    Touchpad,
    Turbo,
    Chords,
}

fn command(id: &'static str, value: impl Into<f64>) -> Step {
    Step::Command {
        id,
        value: value.into(),
        payload: Vec::new(),
        ignore_result: false,
        skip_revision: false,
    }
}

fn payload(id: &'static str, value: impl Into<f64>, payload: Vec<u8>, ignore_result: bool) -> Step {
    Step::Command {
        id,
        value: value.into(),
        payload,
        ignore_result,
        skip_revision: false,
    }
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or_default()
}

fn bool_value(value: &Value) -> u8 {
    u8::from(value == true)
}

fn rounded(value: &Value, min: u16, max: u16) -> u16 {
    value
        .as_f64()
        .unwrap_or(f64::from(min))
        .round()
        .clamp(f64::from(min), f64::from(max)) as u16
}

pub fn plan(request: &Value) -> Value {
    let settings = &request["settings"];
    let steps = match request["plan"].as_str() {
        Some("apply") => apply(settings),
        Some("feedback") => vec![Step::HapticsGain, Step::ClassicRumbleGain],
        Some("power-saving") => vec![
            Step::HapticsGain,
            Step::ClassicRumbleGain,
            Step::TriggerIntensity,
            Step::AudioHaptics,
            Step::Lightbar,
        ],
        Some("speaker") => speaker(settings),
        Some("lightbar") => lightbar(
            settings,
            request["brightness"].as_f64().unwrap_or_default(),
            request["refresh"] == true,
        ),
        _ => Vec::new(),
    };
    json!(steps)
}

fn apply(s: &Value) -> Vec<Step> {
    let mute = match s["muteButtonMode"].as_str() {
        Some("keyboard") => 1,
        Some("quiet") => 2,
        Some("chord") => 3,
        _ => 0,
    };
    let modifiers = rounded(&s["muteKeyboardModifiers"], 0, 15) as u8
        | if s["muteKeyboardBehavior"] == "hold" {
            0x80
        } else {
            0
        }
        | if mute == 1 && s["muteKeyboardChordStarterEnabled"] == true {
            0x10
        } else {
            0
        };
    let mut steps = vec![
        command(
            "SET_LIGHTBAR_RESTORE_ENABLED",
            bool_value(&s["lightbarRestoreEnabled"]),
        ),
        Step::Lightbar,
        Step::BatteryMode,
        payload(
            "SET_MUTE_BUTTON_ACTION",
            mute,
            vec![number(&s["muteKeyboardUsage"]) as u8, modifiers],
            false,
        ),
        payload(
            "SET_RADIAL_DEADZONES",
            0,
            vec![
                rounded(&s["leftStickRadialDeadzonePercent"], 0, 50) as u8,
                rounded(&s["rightStickRadialDeadzonePercent"], 0, 50) as u8,
            ],
            false,
        ),
        Step::HapticsGain,
        command(
            "SET_HAPTICS_BUFFER_LENGTH",
            number(&s["hapticsBufferLength"]),
        ),
        payload(
            "SET_AUDIO_INTERLEAVE",
            rounded(&s["audioInterleaveMaxConsecutiveAudioSends"], 1, 64),
            rounded(&s["audioInterleaveStateMaxAgeUs"], 250, 60000)
                .to_le_bytes()
                .to_vec(),
            true,
        ),
        Step::AudioHaptics,
        Step::AudioEngine,
        Step::ClassicRumbleGain,
        command(
            "SET_CLASSIC_RUMBLE_V1",
            bool_value(&s["classicRumbleV1Enabled"]),
        ),
        Step::TriggerIntensity,
    ];
    if s["adaptiveTriggersEnabled"] != true {
        steps.push(Step::Command {
            id: "RESET_ADAPTIVE_TRIGGERS",
            value: 0.0,
            payload: Vec::new(),
            ignore_result: true,
            skip_revision: true,
        });
    }
    steps.push(Step::Speaker);
    steps.extend(microphone(s));
    for (id, field) in [
        ("SET_LED_ENABLED", "ledEnabled"),
        ("SET_PLAYER_LED_ENABLED", "playerLedEnabled"),
        ("SET_IDLE_DISCONNECT_ENABLED", "idleDisconnectEnabled"),
        (
            "SET_IDLE_DISCONNECT_TIMEOUT",
            "idleDisconnectTimeoutMinutes",
        ),
        (
            "SET_USB_SUSPEND_DISCONNECT_ENABLED",
            "usbSuspendDisconnectEnabled",
        ),
        ("SET_DOCK_POWER_OFF_ENABLED", "dockPowerOffEnabled"),
        ("SET_WAKE_ON_CONNECT", "wakeOnConnectEnabled"),
        ("SET_SLEEP_KEYBIND_ENABLED", "sleepKeybindEnabled"),
        (
            "SET_SPEAKER_VOLUME_SHORTCUT_ENABLED",
            "speakerVolumeShortcutEnabled",
        ),
    ] {
        let value = match &s[field] {
            Value::Bool(value) => f64::from(u8::from(*value)),
            value => number(value),
        };
        steps.push(command(id, value));
    }
    steps.extend([Step::Remap, Step::Touchpad, Step::Turbo]);
    let block_edge = s["edgeProfileSwitchingBlocked"] == true;
    if block_edge {
        steps.push(command("SET_EDGE_PROFILE_SWITCHING_BLOCKED", 1));
    }
    steps.push(Step::Chords);
    if !block_edge {
        steps.push(command("SET_EDGE_PROFILE_SWITCHING_BLOCKED", 0));
    }
    let polling_rate = match s["pollingRateMode"].as_str() {
        Some("250") => 0,
        Some("500") => 1,
        _ => 2,
    };
    let persona = match s["hostPersonaMode"].as_str() {
        Some("dualsense-edge") => 7,
        Some("xbox") => 1,
        Some("ds4") => 2,
        _ => 0,
    };
    steps.push(command("SET_POLLING_RATE_MODE", polling_rate));
    steps.push(command("SET_HOST_PERSONA", persona));
    steps
}

fn speaker(s: &Value) -> Vec<Step> {
    // The gain command refreshes the Windows route using the current auto-gain setting.
    vec![
        command(
            "SET_SPEAKER_GAIN_AUTO",
            bool_value(&s["speakerGainAutoEnabled"]),
        ),
        command("SET_SPEAKER_GAIN", number(&s["speakerGainLevel"])),
        command(
            "SET_HEADPHONES_ONLY",
            bool_value(&s["headphonesOnlyEnabled"]),
        ),
        Step::SpeakerVolume {
            value: if s["speakerEnabled"] == true {
                number(&s["speakerVolumePercent"])
            } else {
                0.0
            },
        },
    ]
}

fn microphone(s: &Value) -> Vec<Step> {
    // Apply mute before enabling to avoid briefly flashing the mute LED.
    let enabled = s["duplexMicEnabled"] == true;
    let mut steps = Vec::with_capacity(3);
    if !enabled {
        steps.push(command("SET_DUPLEX_ENABLED", 0));
    }
    steps.push(command("SET_MIC_VOLUME", number(&s["micVolumePercent"])));
    steps.push(command("SET_MIC_MUTE", bool_value(&s["micMuted"])));
    if enabled {
        steps.push(command("SET_DUPLEX_ENABLED", 1));
    }
    steps
}

fn lightbar(s: &Value, brightness: f64, refresh: bool) -> Vec<Step> {
    let enabled = s["lightbarEnabled"] == true;
    let color = if enabled {
        s["lightbarColor"]
            .as_str()
            .and_then(|value| value.strip_prefix('#'))
            .filter(|value| value.len() == 6 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|value| u32::from_str_radix(value, 16).ok())
            .unwrap_or(0xff)
    } else {
        0
    };
    let [_, red, green, blue] = color.to_be_bytes();
    vec![
        payload(
            "SET_LIGHTBAR_COLOR",
            brightness,
            vec![red, green, blue, u8::from(refresh)],
            false,
        ),
        command(
            "SET_LIGHTBAR_OVERRIDE",
            u8::from(!enabled || s["lightbarOverrideEnabled"] == true),
        ),
    ]
}

pub fn ack(request: &Value) -> Value {
    let ack = &request["ack"];
    let id = request["commandId"].as_u64().unwrap_or_default() & 255;
    let seq = &request["sequence"];
    let received_id = ack["commandId"].as_u64().unwrap_or_default();
    let received_seq = &ack["commandSequence"];
    if id != received_id || seq != received_seq {
        let message = format!("Stale companion ACK: expected command 0x{id:02x} sequence {seq}, received command 0x{received_id:02x} sequence {received_seq}.");
        return json!({"state": "stale", "message": message});
    }
    if let Some(result) = ack["resultCode"].as_u64().filter(|code| *code != 0) {
        let message = match result {
            1 => "bad magic",
            2 => "Firmware protocol mismatch",
            3 => "bad length",
            4 => "Invalid value",
            5 => "unknown command",
            6 => "Controller not connected",
            7 => "Test is busy",
            8 => "Firmware could not safely update persistent pairing data",
            9 => "unauthorized",
            _ => return json!({"state": "rejected", "message": format!("unknown {result}")}),
        };
        return json!({"state": "rejected", "message": message});
    }
    if request["expectRevision"] == true
        && !request["previousRevision"].is_null()
        && request["previousRevision"] == ack["settingsRevision"]
    {
        return json!({
            "state": "unchanged",
            "message": "Firmware accepted the setting but did not advance settings_revision."
        });
    }
    json!({"state": "ok", "message": null})
}

pub const POLL_DIAGNOSTICS: [&str; 6] = [
    "trigger-trace",
    "feedback-trace",
    "firmware-log",
    "audio-debug",
    "audio-status",
    "device-identity",
];

pub fn connected_poll_effects(
    persona_completed: bool,
    connected: bool,
    transitioning: bool,
) -> Vec<&'static str> {
    let mut effects = vec!["restore-render"];
    effects.push(if persona_completed {
        "restart-audio"
    } else {
        "recover-audio"
    });
    effects.extend(["mic-keepalive", "power-saving"]);
    if connected {
        effects.push("reapply");
    } else {
        effects.push("controller-lost");
        if !transitioning {
            effects.push("speaker-ahead");
        }
    }
    effects.push("shortcuts");
    effects
}

pub fn status_notifications(request: &Value) -> Value {
    let previous = request["previous"].as_bool();
    let mut deadline = request["deadline"].as_u64();
    let mut messages = Vec::new();
    let notify_connection = request["notifyConnection"] == true;
    if request["unavailable"] == true {
        if notify_connection && previous == Some(true) {
            messages.push("Controller disconnected".to_owned());
        }
        return json!({"connected": false, "deadline": null, "low": false, "messages": messages});
    }
    let connected = request["connected"] == true;
    let now = request["now"].as_u64().unwrap_or_default();
    // On the connecting poll, the battery fields can still describe the last controller.
    let mut just_connected = false;
    if notify_connection && previous.is_some_and(|previous| previous != connected) {
        if connected {
            deadline = Some(now + request["batteryWaitMs"].as_u64().unwrap_or_default());
            just_connected = true;
        } else {
            deadline = None;
            messages.push("Controller disconnected".to_owned());
        }
    }
    let battery = request["battery"].as_f64();
    if !just_connected && deadline.is_some_and(|end| battery.is_some() || now >= end) {
        deadline = None;
        if notify_connection && connected {
            messages.push(match battery {
                None => "Controller connected".to_owned(),
                Some(percent) if request["power"] == 1 => {
                    format!("Controller connected — battery {percent}% (charging)")
                }
                Some(percent) => format!("Controller connected — battery {percent}%"),
            });
        }
    }
    let low = connected
        && battery
            .is_some_and(|percent| percent <= request["lowThreshold"].as_f64().unwrap_or_default());
    if request["notifyLow"] == true && low && request["wasLow"] != true {
        if let Some(percent) = battery {
            messages.push(format!("Controller battery low: {percent}%"));
        }
    }
    json!({"connected": connected, "deadline": deadline, "low": low, "messages": messages})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_plan_preserves_order_of_dependent_commands() {
        let plan = plan(&json!({
            "plan": "apply",
            "settings": {"duplexMicEnabled": true, "edgeProfileSwitchingBlocked": true,
                "audioInterleaveMaxConsecutiveAudioSends": 8, "audioInterleaveStateMaxAgeUs": 6000}
        }));
        let steps = plan.as_array().unwrap();
        let index = |key, value| steps.iter().position(|step| step[key] == value).unwrap();
        assert!(index("id", "SET_MIC_MUTE") < index("id", "SET_DUPLEX_ENABLED"));
        assert!(index("id", "SET_EDGE_PROFILE_SWITCHING_BLOCKED") < index("type", "chords"));
        assert_eq!(
            steps[index("id", "SET_AUDIO_INTERLEAVE")]["payload"],
            json!([112, 23])
        );
        assert_eq!(steps.last().unwrap()["id"], "SET_HOST_PERSONA");
    }

    #[test]
    fn ack_prioritizes_identity_and_errors_before_revision() {
        let mut request = json!({
            "commandId": 12, "sequence": 0, "expectRevision": true, "previousRevision": 5,
            "ack": {"commandId": 12, "commandSequence": 255, "settingsRevision": 5, "resultCode": 7}
        });
        assert_eq!(ack(&request)["state"], "stale");
        request["ack"]["commandSequence"] = json!(0);
        assert_eq!(ack(&request)["state"], "rejected");
        request["ack"]["resultCode"] = json!(0);
        assert_eq!(ack(&request)["state"], "unchanged");
        request["ack"]["settingsRevision"] = json!(6);
        assert_eq!(ack(&request)["state"], "ok");
    }
}
