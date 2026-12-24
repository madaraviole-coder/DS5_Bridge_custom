use serde_json::{json, Value};

pub fn binding(request: &Value) -> Value {
    let Some(mac) = request["mac"].as_str().filter(|mac| !mac.is_empty()) else {
        return Value::Null;
    };
    if request["appliedFor"] == mac {
        return Value::Null;
    }
    let profile = &request["bindings"][mac];
    let selected = profile.as_str().filter(|id| {
        !id.is_empty()
            && request["selected"] != *id
            && request["profileIds"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|candidate| candidate == *id)
    });
    json!({"appliedFor": mac, "profile": selected})
}

pub fn foreground(request: &Value) -> Value {
    let settings = &request["settings"];
    let current = &request["active"];
    let mut base = request["base"].clone();
    let mut base_remap = request["baseRemap"].clone();
    let enabled = settings["gameProfileAutoSwitchEnabled"] == true;
    let executable = request["executable"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let matched = settings["gameProfiles"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|profile| {
            !executable.is_empty()
                && profile["executableName"]
                    .as_str()
                    .is_some_and(|name| name.to_lowercase() == executable)
        });
    let mut controller = Value::Null;
    let mut remap = Value::Null;
    let has_base = base.as_str().is_some_and(|id| !id.is_empty());
    let active = if let Some(profile) = matched {
        if enabled && current["id"] != profile["id"] {
            if !has_base {
                base = settings["selectedControllerProfileId"].clone();
                base_remap = settings["selectedButtonRemappingProfileId"].clone();
            }
            controller = profile["controllerProfileId"].clone();
            remap = profile["buttonRemappingProfileId"].clone();
        }
        json!({
            "id": profile["id"],
            "name": profile["name"],
            "executableName": profile["executableName"],
            "matchedProfileId": profile["controllerProfileId"]
        })
    } else {
        if !current.is_null() && enabled && has_base {
            controller = std::mem::take(&mut base);
            remap = std::mem::take(&mut base_remap);
        }
        Value::Null
    };
    json!({
        "emit": matched.is_some() || !current.is_null(),
        "active": active,
        "base": base,
        "baseRemap": base_remap,
        "controller": controller,
        "remap": remap
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_applies_bound_profiles_and_restores_previous_choices() {
        let settings = json!({
            "gameProfileAutoSwitchEnabled": true,
            "selectedControllerProfileId": "previous",
            "selectedButtonRemappingProfileId": "previous-map",
            "gameProfiles": [{
                "id": "game", "name": "Game", "executableName": "Game.exe",
                "controllerProfileId": "game-controls", "buttonRemappingProfileId": "game-map"
            }]
        });
        let switched = foreground(&json!({
            "settings": settings, "executable": " GAME.EXE "
        }));
        assert_eq!(switched["controller"], "game-controls");
        assert_eq!(switched["remap"], "game-map");
        let reverted = foreground(&json!({
            "settings": settings, "executable": "explorer.exe", "active": switched["active"],
            "base": switched["base"], "baseRemap": switched["baseRemap"]
        }));
        assert_eq!(reverted["controller"], "previous");
        assert_eq!(reverted["remap"], "previous-map");
        assert!(reverted["active"].is_null());
        assert!(reverted["base"].is_null());
    }
}
