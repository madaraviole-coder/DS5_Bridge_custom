use serde_json::{json, Value};

pub fn retry(request: &Value) -> Value {
    let failures = request["failures"].as_u64().unwrap_or_default();
    let base = request["baseMs"].as_u64().unwrap_or_default();
    let max = request["maxMs"].as_u64().unwrap_or_default();
    let delay = base.saturating_mul(1 << failures.min(6)).min(max);
    let now = request["now"].as_u64().unwrap_or_default();
    json!({"delay": delay, "failures": failures + 1, "retryAt": now + delay})
}

pub fn helper_exit(request: &Value) -> Value {
    let Some(started) = request["started"].as_u64() else {
        return json!("ignore");
    };
    let uptime = request["now"]
        .as_u64()
        .unwrap_or_default()
        .saturating_sub(started);
    if uptime >= request["stableMs"].as_u64().unwrap_or_default() {
        json!("reset")
    } else {
        json!("retry")
    }
}

pub fn action(request: &Value) -> Value {
    if request["operation"] == "update" {
        let action = if request["testing"] == true {
            "test"
        } else if !ready(request) || request["supported"] != true {
            "disable"
        } else if !retry_due(request) {
            "backoff"
        } else {
            "start"
        };
        return json!(action);
    }
    let due = ready(request)
        && retry_due(request)
        && request["active"] != true
        && request["reapplying"] != true
        && request["transitioning"] != true
        && !request["appliedSession"].is_null()
        && request["appliedSession"] == request["session"];
    json!(due)
}

fn ready(request: &Value) -> bool {
    request["desired"] == true && request["attached"] == true && request["controllerReady"] == true
}

fn retry_due(request: &Value) -> bool {
    request["now"].as_u64().unwrap_or_default() >= request["retryAt"].as_u64().unwrap_or_default()
}

pub fn available(request: &Value) -> Value {
    let source = &request["source"];
    let path = normalized(&source["processPath"]);
    let name = normalized(&source["executableName"]);
    let sessions = request["sessions"].as_array().into_iter().flatten();
    json!(sessions.into_iter().any(|session| {
        let pid = &session["processId"];
        if pid.as_u64().unwrap_or_default() == 0
            || session["state"] == "expired"
            || pid == &request["exitedPid"]
        {
            return false;
        }
        if path.is_some() {
            return normalized(&session["processPath"]) == path;
        }
        if name.is_some() {
            return normalized(&session["executableName"]) == name;
        }
        *pid == source["processId"]
    }))
}

fn normalized(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_lowercase)
}

pub fn helper_event(request: &Value) -> Value {
    let line = request["line"].as_str().unwrap_or_default();
    let desired = request["desired"] == true;
    let passthrough = request["passthrough"] == true;
    if line.starts_with("system audio haptics helper exited") {
        json!({"kind": "exit"})
    } else if desired && line.contains("route-changed") {
        let exited_pid = line
            .split_once("reason=app-session-exited processId=")
            .and_then(|(_, tail)| {
                let end = tail.bytes().take_while(u8::is_ascii_digit).count();
                tail[..end].parse::<u32>().ok()
            });
        json!({"kind": "route", "exitedPid": exited_pid})
    } else if desired
        && line.contains("system-haptics-bypassed")
        && line.contains("reason=source-is-bridge")
    {
        json!({"kind": if passthrough { "ignore" } else { "enable-passthrough" }})
    } else if passthrough
        && (line.contains("source=system-haptics-mirror")
            || line.contains("status: recording-started"))
    {
        json!({"kind": "disable-passthrough"})
    } else {
        json!({"kind": "ignore"})
    }
}
