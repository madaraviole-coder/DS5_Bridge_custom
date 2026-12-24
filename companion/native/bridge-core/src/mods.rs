use serde_json::{json, Value};

pub fn route(request: &Value) -> Value {
    let method = request["method"].as_str().unwrap_or_default();
    let path = request["path"].as_str().unwrap_or("/");
    let allow_mcp = request["allowMcp"] == true;
    json!(match (method, path) {
        ("OPTIONS", _) => "preflight",
        ("GET", "/status" | "/api/status") => "status",
        ("POST", "/" | "/mcp" | "/rpc") if allow_mcp => "rpc",
        _ => "missing",
    })
}

pub fn respond(request: &Value) -> Value {
    let snapshot = &request["snapshot"];
    match route(request).as_str() {
        Some("preflight") => json!({"status": 204}),
        Some("status") => {
            let status = &snapshot["status"];
            let battery = &status["batteryPercent"];
            json!({
                "status": 200,
                "body": {
                    "ok": true,
                    "connected": status["controllerConnected"] == true,
                    "controllerType": status["controllerType"].as_str().unwrap_or("unknown"),
                    "batteryPercent": battery,
                    "charging": battery.as_f64().is_some_and(|percent| percent > 100.0),
                    "hostPersonaMode": status["hostPersonaMode"].as_str()
                        .or(snapshot["settings"]["hostPersonaMode"].as_str()),
                    "gyro": snapshot["settings"]["gyroSettings"],
                    "activeGame": snapshot["activeGame"],
                }
            })
        }
        Some("rpc") => {
            let body = request["body"].as_str().unwrap_or_default();
            match serde_json::from_str::<Value>(body) {
                Ok(rpc) if !rpc.is_null() => respond_rpc(&rpc, snapshot),
                _ => json!({
                    "status": 400,
                    "body": {"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}
                }),
            }
        }
        _ => json!({"status": 404, "body": {"error": "Not found", "path": request["path"]}}),
    }
}

fn respond_rpc(rpc: &Value, snapshot: &Value) -> Value {
    let method = rpc["method"].as_str();
    let mut body = json!({"jsonrpc": "2.0"});
    if let Some(id) = rpc.get("id") {
        body["id"] = id.clone();
    }
    let mut rumble = false;
    match method {
        Some("initialize") => {
            body["result"] = json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "kitsune-mods-mcp", "version": "1.0.0"}
            });
        }
        Some("tools/list") => {
            body["result"] = json!({"tools": [
                {"name": "get_controller_status",
                 "description": "Get current DS5 controller connection, battery status, and active profile",
                 "inputSchema": {"type": "object", "properties": {}}},
                {"name": "trigger_haptics_test",
                 "description": "Trigger a brief haptic rumble pulse on the controller",
                 "inputSchema": {"type": "object", "properties": {}}}
            ]});
        }
        Some("tools/call") => {
            let name = rpc["params"].get("name");
            match name.and_then(Value::as_str) {
                Some("get_controller_status") => {
                    let status = &snapshot["status"];
                    let text = json!({
                        "connected": status["controllerConnected"] == true,
                        "controllerType": status["controllerType"].as_str().unwrap_or("unknown"),
                        "batteryPercent": status["batteryPercent"],
                        "charging": false,
                        "activeGame": snapshot["activeGame"]["name"],
                    })
                    .to_string();
                    body["result"] = json!({"content": [{"type": "text", "text": text}]});
                }
                Some("trigger_haptics_test") => {
                    rumble = true;
                    body["result"] = json!({"content": [{
                        "type": "text", "text": "Classic rumble test triggered successfully."
                    }]});
                }
                _ => {
                    body["error"] = json!({"code": -32601, "message": format!("Tool not found: {}", js_text(name))});
                }
            }
        }
        _ => {
            body["error"] = json!({"code": -32601, "message": format!("Method not found: {}", js_text(rpc.get("method")))});
        }
    }
    json!({"status": 200, "body": body, "rumble": rumble})
}

fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_text(Some(item))
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(value) => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_routing_and_tool_payload() {
        assert_eq!(route(&json!({"path": "/mcp", "method": "POST"})), "missing");
        assert_eq!(
            respond(&json!({"path": "/missing", "method": "OPTIONS"}))["status"],
            204
        );
        let output = respond(&json!({"path": "/mcp", "method": "POST", "allowMcp": true,
            "body": "{\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"trigger_haptics_test\"}}"}));
        assert_eq!(output["body"]["id"], 4);
        assert_eq!(output["rumble"], true);
    }
}
