use crate::workflow_host::{Host, HostError};
use napi::{Env, Error, JsFunction, JsObject, JsUnknown, ValueType};
use napi_derive::napi;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

const BEGIN: u8 = 1;
const WRITE: u8 = 2;
const TEST: u8 = 3;
const COMMIT: u8 = 4;
const ABORT: u8 = 5;
const SET_ENABLED: u8 = 6;
const FORGET: u8 = 7;
const CHUNK: usize = 46;
const COMMAND_TIMEOUT: u64 = 3000;
const VALIDATION_TIMEOUT: u64 = 15_000;
const LOST: &str = "The bridge connection was lost. Reconnect it, then try again.";
const DISCOVERY_FAILED: &str = "Couldn’t read this PC’s Ethernet adapters. Refresh to try again.";
const RETIRED_REGION: &str = "The saved Wi-Fi region isn’t available on this bridge’s radio. Choose another country, then test again.";
const CANCELLED: &str = "The wake operation was canceled.";
const TEST_TIMEOUT: &str = "The network test timed out.";
const ABORT_TIMEOUT: &str = "Network test cancellation timed out.";
const ERROR_MESSAGES: &[&str] = &[
    "",
    "Configure a network first.",
    "The bridge is busy.",
    "The network configuration is invalid.",
    "The configuration transaction expired or changed.",
    "The wake operation timed out.",
    "The Wi-Fi network is unavailable.",
    "The Wi-Fi network rejected the password.",
    "The wake packet could not be sent.",
    "Wi-Fi could not be stopped. Reconnect the bridge before playing.",
    "The bridge could not save or erase its network configuration.",
    "The target PC or configuration changed.",
    CANCELLED,
    "The controller is unavailable.",
];

#[derive(Clone, Serialize)]
struct Operation {
    #[serde(skip)]
    id: u64,
    #[serde(skip)]
    bridge: String,
    transaction: u32,
    started: u64,
    stage: &'static str,
    cancelled: bool,
}

#[derive(Default)]
struct State {
    stopped: bool,
    serial: u64,
    active: Option<Operation>,
}

type Shared = Arc<Mutex<State>>;

#[napi]
pub struct WakeConfiguration {
    state: Shared,
}

#[napi]
impl WakeConfiguration {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    #[napi]
    pub fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        if let Some(active) = state.active.as_mut() {
            active.cancelled = true;
        }
    }

    #[napi]
    pub fn status(&self) -> String {
        json!(self.state.lock().unwrap().active).to_string()
    }

    #[napi]
    pub fn configure(
        &self,
        env: Env,
        callback: JsFunction,
        transaction: u32,
        input: JsObject,
        countries: Vec<String>,
    ) -> napi::Result<JsObject> {
        let host = Host::new(callback)?;
        let state = self.state.clone();
        let (record, expected) = encode_configuration(input, &countries)?;
        if transaction == 0 {
            return Err(Error::from_reason(
                "Invalid Wake-on-LAN operation identifier.",
            ));
        }
        env.spawn_future(async move {
            configure(&host, state, transaction, &record[..], &expected)
                .await
                .map(|value| value.to_string())
                .map_err(|error| {
                    error
                        .sanitize(
                            "Could not set up Wake-on-LAN. Reconnect the bridge and try again.",
                        )
                        .into()
                })
        })
    }

    #[napi]
    pub fn mutate(
        &self,
        env: Env,
        callback: JsFunction,
        enabled: Option<bool>,
    ) -> napi::Result<JsObject> {
        let host = Host::new(callback)?;
        let state = self.state.clone();
        env.spawn_future(async move {
            mutate(&host, state, enabled)
                .await
                .map(|value| value.to_string())
                .map_err(|error| {
                    error
                        .sanitize("Could not change the saved wake settings.")
                        .into()
                })
        })
    }

    #[napi]
    pub fn cancel(&self, env: Env, callback: JsFunction) -> napi::Result<JsObject> {
        let host = Host::new(callback)?;
        let operation = self.state.lock().unwrap().active.as_mut().map(|active| {
            active.cancelled = true;
            active.stage = "canceling";
            active.clone()
        });
        env.spawn_future(async move {
            if let Some(operation) = operation {
                abort_and_wait(&host, &operation.bridge, operation.transaction).await;
            }
            Ok(())
        })
    }
}

fn text(input: &JsObject, field: &str) -> napi::Result<Option<String>> {
    let value: JsUnknown = input.get_named_property(field)?;
    if value.get_type()? != ValueType::String {
        return Ok(None);
    }
    Ok(Some(value.coerce_to_string()?.into_utf8()?.into_owned()?))
}

fn encode_configuration(
    input: JsObject,
    countries: &[String],
) -> napi::Result<(Zeroizing<[u8; 112]>, Value)> {
    let ssid = text(&input, "ssid")?
        .filter(|name| !name.contains('\0'))
        .ok_or_else(|| Error::from_reason("The network name must not contain a NUL character."))?;
    if ssid.is_empty() || ssid.len() > 32 || ssid.starts_with('\u{feff}') {
        return Err(Error::from_reason(
            "The network name must contain 1 to 32 valid UTF-8 bytes.",
        ));
    }
    let password = Zeroizing::new(text(&input, "password")?.unwrap_or_default());
    if !(8..=63).contains(&password.len())
        || !password.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    {
        return Err(Error::from_reason(
            "Use a WPA2 password containing 8 to 63 printable ASCII characters.",
        ));
    }
    let country = text(&input, "country")?
        .filter(|country| country.len() == 2 && countries.contains(country))
        .ok_or_else(|| Error::from_reason("Select a supported Wi-Fi country."))?;
    let enabled: JsUnknown = input.get_named_property("enabled")?;
    if enabled.get_type()? != ValueType::Boolean {
        return Err(Error::from_reason("The enabled setting must be a boolean."));
    }
    let enabled = enabled.coerce_to_bool()?.get_value()?;
    let target = text(&input, "targetMac")?.unwrap_or_default();
    let mac = mac_bytes(&target)?;
    let target_mac = mac
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let mut record = Zeroizing::new([0u8; 112]);
    record[..4].copy_from_slice(&[1, 1, ssid.len() as u8, password.len() as u8]);
    record[4..6].copy_from_slice(country.as_bytes());
    record[6] = u8::from(enabled);
    record[8..14].copy_from_slice(&mac);
    record[14..14 + ssid.len()].copy_from_slice(ssid.as_bytes());
    record[46..46 + password.len()].copy_from_slice(password.as_bytes());
    let expected =
        json!({"ssid": ssid, "country": country, "targetMac": target_mac, "enabled": enabled});
    Ok((record, expected))
}

fn mac_bytes(target: &str) -> napi::Result<[u8; 6]> {
    let invalid = || Error::from_reason("Enter a valid Ethernet adapter MAC address.");
    if target.len() != 17 || !target.is_ascii() {
        return Err(invalid());
    }
    let mut mac = [0; 6];
    for (index, byte) in mac.iter_mut().enumerate() {
        let offset = index * 3;
        let hex = &target[offset..offset + 2];
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            || (index < 5 && !matches!(target.as_bytes()[offset + 2], b':' | b'-'))
        {
            return Err(invalid());
        }
        *byte = u8::from_str_radix(hex, 16).map_err(|_| invalid())?;
    }
    if mac[0] & 1 != 0 || mac == [0; 6] {
        return Err(Error::from_reason(
            "The target must be a nonzero unicast Ethernet MAC address.",
        ));
    }
    Ok(mac)
}

struct Active {
    state: Shared,
    id: u64,
    bridge: String,
}

impl Active {
    fn begin(
        state: Shared,
        bridge: String,
        transaction: u32,
        started: u64,
        stage: &'static str,
    ) -> Result<Self, HostError> {
        let mut locked = state.lock().unwrap();
        if locked.active.is_some() {
            return Err(HostError::public(
                "A Wake-on-LAN change is already running.",
            ));
        }
        if locked.stopped {
            return Err(HostError::public("The companion is closing."));
        }
        locked.serial += 1;
        let id = locked.serial;
        locked.active = Some(Operation {
            id,
            bridge: bridge.clone(),
            transaction,
            started,
            stage,
            cancelled: false,
        });
        drop(locked);
        Ok(Self { state, id, bridge })
    }

    fn set_stage(&self, stage: &'static str) {
        if let Some(active) = self.state.lock().unwrap().active.as_mut() {
            if active.id == self.id && !active.cancelled {
                active.stage = stage;
            }
        }
    }

    async fn check(&self, host: &Host) -> Result<(), HostError> {
        capture(host, Some(&self.bridge)).await?;
        let locked = self.state.lock().unwrap();
        if locked.stopped
            || locked
                .active
                .as_ref()
                .is_none_or(|active| active.id != self.id || active.cancelled)
        {
            return Err(HostError::public(CANCELLED));
        }
        Ok(())
    }

    async fn command(&self, host: &Host, opcode: u8, payload: Vec<u8>) -> Result<(), HostError> {
        let payload = Zeroizing::new(payload);
        self.check(host).await?;
        send(
            host,
            &self.bridge,
            opcode,
            &payload,
            "The bridge did not acknowledge the wake operation.",
        )
        .await
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        if state
            .active
            .as_ref()
            .is_some_and(|active| active.id == self.id)
        {
            state.active = None;
        }
    }
}

async fn configure(
    host: &Host,
    state: Shared,
    transaction: u32,
    record: &[u8],
    expected: &Value,
) -> Result<Value, HostError> {
    let session = capture(host, None).await?;
    idle(&session)?;
    let bridge = session["bridgeId"]
        .as_str()
        .ok_or_else(HostError::internal)?
        .to_owned();
    let active = Active::begin(state, bridge, transaction, host.now().await?, "uploading")?;
    let identifier = transaction.to_le_bytes();
    let mut began = false;
    let result = async {
        refresh_ownership(host).await?;
        if host.call("owns", expected["targetMac"].clone()).await? != true {
            return Err(HostError::public(
                "Select a physical Ethernet adapter on this PC.",
            ));
        }
        let prior = read(host, &active.bridge).await?;
        let mut begin = identifier.to_vec();
        begin.extend_from_slice(&(record.len() as u16).to_le_bytes());
        begin.extend_from_slice(&crc32fast::hash(record).to_le_bytes());
        active.command(host, BEGIN, begin).await?;
        began = true;
        for (index, chunk) in record.chunks(CHUNK).enumerate() {
            idle(&capture(host, Some(&active.bridge)).await?)?;
            let mut payload = identifier.to_vec();
            payload.extend_from_slice(&((index * CHUNK) as u16).to_le_bytes());
            payload.push(chunk.len() as u8);
            payload.extend_from_slice(chunk);
            active.command(host, WRITE, payload).await?;
        }
        idle(&capture(host, Some(&active.bridge)).await?)?;
        active.set_stage("validating");
        active.command(host, TEST, identifier.to_vec()).await?;
        wait_validated(host, &active, transaction).await?;
        active.set_stage("saving");
        if let Err(error) = active.command(host, COMMIT, identifier.to_vec()).await {
            let after = read(host, &active.bridge).await?;
            let generation = prior["generation"].as_u64().unwrap_or_default() as u32;
            if after["transactionId"] != transaction
                || after["generation"] != generation.wrapping_add(1)
                || !matches(&after, expected)
            {
                return Err(error);
            }
        }
        let after = read(host, &active.bridge).await?;
        if !matches(&after, expected) || after["transactionId"] != transaction {
            return Err(HostError::public(
                "The bridge did not verify the saved network configuration.",
            ));
        }
        Ok(after)
    }
    .await;
    if result.is_err() && began {
        abort_and_wait(host, &active.bridge, transaction).await;
    }
    result
}

async fn mutate(host: &Host, state: Shared, enabled: Option<bool>) -> Result<Value, HostError> {
    let session = capture(host, None).await?;
    idle(&session)?;
    let bridge = session["bridgeId"]
        .as_str()
        .ok_or_else(HostError::internal)?
        .to_owned();
    let active = Active::begin(state, bridge, 0, host.now().await?, "saving")?;
    let status = read(host, &active.bridge).await?;
    if enabled == Some(true) {
        if matches!(status["country"].as_str(), Some("FI" | "IE")) {
            return Err(HostError::public(RETIRED_REGION));
        }
        refresh_ownership(host).await?;
        if host.call("owns", status["targetMac"].clone()).await? != true {
            return Err(HostError::public(
                "The saved target belongs to another PC or an unavailable Ethernet adapter.",
            ));
        }
    }
    idle(&capture(host, Some(&active.bridge)).await?)?;
    let mut payload = (status["generation"].as_u64().unwrap_or_default() as u32)
        .to_le_bytes()
        .to_vec();
    let opcode = match enabled {
        Some(enabled) => {
            payload.push(u8::from(enabled));
            SET_ENABLED
        }
        None => FORGET,
    };
    active.command(host, opcode, payload).await?;
    let result = read(host, &active.bridge).await?;
    let valid = match enabled {
        Some(enabled) => result["enabled"] == enabled,
        None => result["configured"] == false && result["credentialPresent"] == false,
    };
    if !valid {
        return Err(HostError::public("The bridge could not verify the change."));
    }
    Ok(result)
}

async fn wait_validated(host: &Host, active: &Active, transaction: u32) -> Result<(), HostError> {
    let end = host.now().await? + VALIDATION_TIMEOUT;
    while host.now().await? < end {
        active.check(host).await?;
        let remaining = end.saturating_sub(host.now().await?).max(1);
        let status = bounded(remaining, TEST_TIMEOUT, read(host, &active.bridge)).await?;
        if status["transactionId"] != transaction {
            return Err(HostError::public("The network test was replaced."));
        }
        let error = status["error"].as_u64().unwrap_or_default() as usize;
        match error {
            5 => return Err(HostError::public(TEST_TIMEOUT)),
            0 if status["stage"] != 9 => {}
            _ => {
                let message = ERROR_MESSAGES
                    .get(error)
                    .copied()
                    .filter(|text| !text.is_empty())
                    .unwrap_or("The network test failed.");
                return Err(HostError::public(message));
            }
        }
        if status["validationReady"] == true && status["radioActive"] == false {
            return Ok(());
        }
        host.delay(100).await?;
    }
    Err(HostError::public(TEST_TIMEOUT))
}

async fn abort_and_wait(host: &Host, bridge: &str, transaction: u32) {
    let _ = async {
        capture(host, Some(bridge)).await?;
        let end = host.now().await? + COMMAND_TIMEOUT;
        send(
            host,
            bridge,
            ABORT,
            &transaction.to_le_bytes(),
            ABORT_TIMEOUT,
        )
        .await?;
        while host.now().await? < end {
            let remaining = end.saturating_sub(host.now().await?).max(1);
            let status = bounded(remaining, ABORT_TIMEOUT, read(host, bridge)).await?;
            if status["radioActive"] == false {
                break;
            }
            host.delay(100).await?;
        }
        Ok::<_, HostError>(())
    }
    .await;
}

async fn capture(host: &Host, expected: Option<&str>) -> Result<Value, HostError> {
    let session = host.call("session", Value::Null).await?;
    let bridge = session["bridgeId"]
        .as_str()
        .ok_or_else(|| HostError::public(LOST))?;
    if expected.is_some_and(|expected| expected != bridge) {
        return Err(HostError::public(LOST));
    }
    let version = session["protocolVersion"]
        .as_str()
        .and_then(|version| version.split_once('.'));
    if !version.is_some_and(|(major, minor)| {
        let numeric =
            |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
        numeric(major)
            && numeric(minor)
            && major.parse::<u32>() == Ok(1)
            && minor.parse::<u32>().is_ok_and(|minor| minor >= 24)
    }) {
        return Err(HostError::public(
            "Update this bridge’s firmware to use Wake-on-LAN.",
        ));
    }
    Ok(session)
}

async fn read(host: &Host, bridge: &str) -> Result<Value, HostError> {
    capture(host, Some(bridge)).await?;
    let value = host.call("read", json!(bridge)).await?;
    capture(host, Some(bridge)).await?;
    Ok(value)
}

async fn send(
    host: &Host,
    bridge: &str,
    opcode: u8,
    payload: &[u8],
    message: &str,
) -> Result<(), HostError> {
    bounded(
        COMMAND_TIMEOUT,
        message,
        host.call(
            "send",
            json!({"bridgeId": bridge, "opcode": opcode, "payload": payload}),
        ),
    )
    .await?;
    Ok(())
}

async fn bounded<T>(
    ms: u64,
    message: &str,
    call: impl std::future::Future<Output = Result<T, HostError>>,
) -> Result<T, HostError> {
    tokio::time::timeout(Duration::from_millis(ms), call)
        .await
        .map_err(|_| HostError::public(message))?
}

async fn refresh_ownership(host: &Host) -> Result<(), HostError> {
    host.call("refreshOwnership", Value::Null)
        .await
        .map(|_| ())
        .map_err(|_| HostError::public(DISCOVERY_FAILED))
}

fn idle(session: &Value) -> Result<(), HostError> {
    if session["controllerConnected"] == true {
        return Err(HostError::public(
            "Turn off the controller before changing or testing Wake-on-LAN.",
        ));
    }
    Ok(())
}

fn matches(actual: &Value, expected: &Value) -> bool {
    actual["configured"] == true
        && actual["credentialPresent"] == true
        && actual["radioActive"] == false
        && ["ssid", "country", "targetMac", "enabled"]
            .iter()
            .all(|&key| actual[key] == expected[key])
}

pub fn decode_status(request: &Value) -> napi::Result<Value> {
    let report: Vec<u8> = serde_json::from_value(request["report"].clone())
        .map_err(|_| Error::from_reason("Invalid Wake-on-LAN status report."))?;
    let bad = || Error::from_reason("Invalid Wake-on-LAN status report.");
    if report.len() != 64
        || report[..5] != *b"\x1dDS5B"
        || report[5] != 1
        || report[6] < 24
        || report[7] != 1
        || report[8] & 0xc0 != 0
        || report[9] > 10
        || report[10] > 13
        || report[26] > 32
        || report[62] != 0
        || report[63] != 0
    {
        return Err(bad());
    }
    let flags = report[8];
    let configured = flags & 1 != 0;
    let name_end = 27usize + usize::from(report[26]);
    // TextDecoder removes a leading UTF-8 BOM.
    let raw_ssid = std::str::from_utf8(&report[27..name_end]).map_err(|_| bad())?;
    let ssid = raw_ssid.strip_prefix('\u{feff}').unwrap_or(raw_ssid);
    if ssid.contains('\0') || report[name_end..59].iter().any(|&byte| byte != 0) {
        return Err(bad());
    }
    let generation = u32::from_le_bytes(report[12..16].try_into().unwrap());
    let transaction_id = u32::from_le_bytes(report[16..20].try_into().unwrap());
    let mac = &report[20..26];
    let (target_mac, country) = if configured {
        let country = std::str::from_utf8(&report[59..61]).map_err(|_| bad())?;
        let countries = request["countries"].as_array().ok_or_else(bad)?;
        if mac[0] & 1 != 0
            || mac.iter().all(|&byte| byte == 0)
            || report[26] == 0
            || report[61] != 1
            || generation == 0
            || !matches!(country, "FI" | "IE") && !countries.iter().any(|value| value == country)
        {
            return Err(bad());
        }
        (
            mac.iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(":"),
            country,
        )
    } else {
        if report[26] != 0 || report[59..62].iter().chain(mac).any(|&byte| byte != 0) {
            return Err(bad());
        }
        (String::new(), "")
    };
    Ok(json!({
        "configured": configured,
        "enabled": flags & 2 != 0,
        "credentialPresent": flags & 4 != 0,
        "radioActive": flags & 8 != 0,
        "stagingPresent": flags & 16 != 0,
        "validationReady": flags & 32 != 0,
        "stage": report[9], "error": report[10], "packetCount": report[11],
        "generation": generation, "transactionId": transaction_id,
        "targetMac": target_mac, "ssid": ssid, "country": country
    }))
}

fn resting(wire: &Value) -> &'static str {
    if wire["configured"] != true {
        "not-configured"
    } else if wire["enabled"] == true {
        "waiting-for-sleep"
    } else {
        "disabled"
    }
}

fn stage(wire: &Value) -> &'static str {
    match wire["stage"].as_u64() {
        Some(1) => "preparing",
        Some(2) => "armed",
        Some(3) => "usb-wake",
        Some(4) => "joining",
        Some(5) => "sending",
        Some(6) => "stopping-wifi",
        Some(8)
            if wire["error"] == 12
                && wire["radioActive"] == false
                && wire["stagingPresent"] == false =>
        {
            "canceled"
        }
        Some(8) => "failed",
        Some(9) => "radio-recovery-required",
        Some(10) => "validating",
        _ => resting(wire),
    }
}

fn operation_stage<'a>(operation: Option<&'a str>, bridge: &'a str) -> &'a str {
    match operation {
        None => bridge,
        Some("validating")
            if !matches!(
                bridge,
                "not-configured" | "disabled" | "waiting-for-sleep" | "canceled"
            ) =>
        {
            bridge
        }
        Some(operation) => operation,
    }
}

pub fn present(request: &Value) -> Value {
    if request["action"] == "stage" {
        return json!(operation_stage(
            request["operation"].as_str(),
            request["bridge"].as_str().unwrap_or_default()
        ));
    }
    let operation = &request["operation"];
    let wire = &request["wire"];
    let session = &request["session"];
    let configured = wire["configured"] == true;
    let active = !operation.is_null();
    let supported = !wire.is_null();
    let radio = wire["radioActive"] == true;
    let staging = wire["stagingPresent"] == true;
    let error = wire["error"].as_u64().unwrap_or_default() as usize;
    let history = if !active && wire["stage"] == 8 && !radio && !staging {
        match error {
            5 if configured && wire["credentialPresent"] == true => Some(ERROR_MESSAGES[5]),
            9 => Some("The bridge restarted because Wi-Fi could not stop safely."),
            _ => None,
        }
    } else {
        None
    };
    let bridge_stage = if !supported {
        "unsupported"
    } else if history.is_some() {
        resting(wire)
    } else {
        stage(wire)
    };
    let error = if error != 0 && bridge_stage != "canceled" && history.is_none() {
        Some(
            ERROR_MESSAGES
                .get(error)
                .copied()
                .unwrap_or("The wake operation failed."),
        )
    } else {
        None
    };
    let elapsed = if active {
        request["now"]
            .as_u64()
            .unwrap_or_default()
            .saturating_sub(operation["started"].as_u64().unwrap_or_default())
    } else {
        0
    };
    json!({
        "bridgeId": session["bridgeId"].as_str().unwrap_or_default(),
        "supported": supported,
        "availableCountries": request["countries"],
        "configured": configured,
        "enabled": wire["enabled"] == true,
        "credentialPresent": wire["credentialPresent"] == true,
        "ssid": wire["ssid"].as_str().unwrap_or_default(),
        "country": wire["country"].as_str().unwrap_or_default(),
        "targetMac": wire["targetMac"].as_str().unwrap_or_default(),
        "targetOwnedByThisPc": if configured { request["owned"].clone() } else { json!(false) },
        "generation": wire["generation"].as_u64().unwrap_or_default(),
        "stage": operation_stage(operation["stage"].as_str(), bridge_stage),
        "busy": active || radio || staging,
        "controllerConnected": session["controllerConnected"] == true,
        "error": error, "lastOperationError": history,
        "packetCount": wire["packetCount"].as_u64().unwrap_or_default(),
        "elapsedMs": elapsed,
    })
}
