use serde_json::{json, Value};

const STANDARD_GAIN: f64 = 200.0;
const BOOST_GAIN: f64 = 500.0;
const SAVING_LIMIT: f64 = 60.0;

pub fn controls(request: &Value) -> Value {
    let settings = &request["settings"];
    let saving = settings["controllerPowerSavingEnabled"] == true && request["headset"] == true;
    let limit = if settings["feedbackBoostEnabled"] == true {
        BOOST_GAIN
    } else {
        STANDARD_GAIN
    };
    let cap = |number: f64| {
        if saving {
            number.min(SAVING_LIMIT)
        } else {
            number
        }
    };
    let enabled_value = |enabled: &str, amount: &str, maximum: f64| {
        if settings[enabled] == true {
            cap(settings[amount].as_f64().unwrap_or_default().min(maximum))
        } else {
            0.0
        }
    };
    let battery_mode = if settings["lightbarEnabled"] == true {
        match settings["lightbarBatteryMode"].as_str() {
            Some("low-warning") => 1,
            Some("battery-color") => 2,
            _ => 0,
        }
    } else {
        0
    };
    let haptics =
        settings["hapticsEnabled"] == true && settings["audioReactiveHapticsEnabled"] == true;
    let [gain_low, gain_high] = (settings["audioReactiveHapticsGainPercent"]
        .as_f64()
        .unwrap_or_default()
        .round()
        .clamp(0.0, 200.0) as u16)
        .to_le_bytes();
    let mode = if settings["audioReactiveHapticsMode"] == "replace" {
        1 | if haptics { 0x80 } else { 0 }
    } else {
        0
    };
    json!({
        "powerSaving": saving,
        "gainLimit": limit,
        "hapticsGain": enabled_value("hapticsEnabled", "hapticsGainPercent", limit),
        "classicGain": enabled_value("classicRumbleEnabled", "classicRumbleGainPercent", limit),
        "triggerIntensity": enabled_value("adaptiveTriggersEnabled", "triggerEffectIntensityPercent", f64::MAX),
        "brightness": enabled_value("lightbarEnabled", "lightbarBrightnessPercent", f64::MAX),
        "batteryMode": battery_mode,
        "systemHaptics": haptics,
        "firmwareHaptics": u8::from(haptics && request["passthrough"] == true),
        "hapticsPayload": [
            mode, gain_low, gain_high,
            index_of(&settings["audioReactiveHapticsBassFocus"], &["deep", "balanced", "punchy", "wide"]),
            index_of(&settings["audioReactiveHapticsResponse"], &["subtle", "balanced", "strong"]),
            index_of(&settings["audioReactiveHapticsAttack"], &["soft", "balanced", "fast", "sharp"]),
            index_of(&settings["audioReactiveHapticsRelease"], &["tight", "balanced", "smooth", "long"]),
            u8::from(haptics),
        ],
    })
}

fn index_of(value: &Value, choices: &[&str]) -> u8 {
    choices
        .iter()
        .position(|choice| value == *choice)
        .unwrap_or(1) as u8
}

pub fn controller_shortcut(request: &Value) -> Value {
    let settings = &request["settings"];
    let action = request["action"].as_str().unwrap_or_default();
    match action {
        "toggle-audio-haptics" => {
            return json!({"kind": "audio-haptics", "enabled": settings["audioReactiveHapticsEnabled"] != true})
        }
        "toggle-lightbar-override" => {
            return json!({"kind": "lightbar-override", "enabled": settings["lightbarOverrideEnabled"] != true})
        }
        "toggle-mic-mute" => {
            return if settings["duplexMicEnabled"] == true {
                json!({"kind": "mic-mute", "enabled": settings["micMuted"] != true})
            } else {
                Value::Null
            }
        }
        "sleep-controller" => return json!({"kind": "sleep"}),
        "show-battery" => return json!({"kind": "battery"}),
        "persona-dualsense" | "persona-dualsense-edge" | "persona-ds4" | "persona-xbox" => {
            return json!({"kind": "persona", "mode": &action["persona-".len()..]});
        }
        _ => {}
    }
    let Some((kind, direction)) = action.rsplit_once('-') else {
        return Value::Null;
    };
    let direction = match direction {
        "up" => 1.0,
        "down" => -1.0,
        _ => return Value::Null,
    };
    let gain_limit = if settings["feedbackBoostEnabled"] == true {
        BOOST_GAIN
    } else {
        STANDARD_GAIN
    };
    let (enabled, value, limit) = match kind {
        "speaker" => ("speakerEnabled", "speakerVolumePercent", 100.0),
        "mic" => ("duplexMicEnabled", "micVolumePercent", 100.0),
        "haptics" => ("hapticsEnabled", "hapticsGainPercent", gain_limit),
        "rumble" => (
            "classicRumbleEnabled",
            "classicRumbleGainPercent",
            gain_limit,
        ),
        "triggers" => (
            "adaptiveTriggersEnabled",
            "triggerEffectIntensityPercent",
            100.0,
        ),
        "lighting" => ("lightbarEnabled", "lightbarBrightnessPercent", 100.0),
        _ => return Value::Null,
    };
    if settings[enabled] != true {
        return Value::Null;
    }
    let current = settings[value].as_f64().unwrap_or_default();
    let step = request["step"].as_f64().unwrap_or_default();
    let next = (current + direction * step).round().clamp(0.0, limit);
    if next == current {
        Value::Null
    } else {
        json!({"kind": kind, "value": next})
    }
}
