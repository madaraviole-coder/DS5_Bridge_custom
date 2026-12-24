use crate::transport::{Report, REPORT_BYTES};
use serde::Serialize;
use serde_json::{json, Value};

pub const STATUS: u8 = 1;
pub const ACK: u8 = 3;
const COMMAND: u8 = 2;
const MAGIC: &[u8; 4] = b"DS5B";
const MAJOR: u8 = 1;
const MINOR: u8 = 25;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolError {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<Value>,
}

fn validate(report: &[u8], id: u8, current_or_older: bool) -> Result<&Report, ProtocolError> {
    let invalid = |code, message| ProtocolError {
        code,
        message,
        version: None,
    };
    let report: &Report = report.try_into().map_err(|_| {
        invalid(
            "bad-length",
            format!("Expected {REPORT_BYTES} bytes, received {}.", report.len()),
        )
    })?;
    if report[0] != id {
        return Err(invalid(
            "bad-report-id",
            format!("Expected report ID 0x{id:x}, received 0x{:x}.", report[0]),
        ));
    }
    if &report[1..5] != MAGIC {
        return Err(invalid(
            "bad-magic",
            "Companion report magic did not match DS5B.".to_owned(),
        ));
    }
    let [major, minor] = [report[5], report[6]];
    if major != MAJOR || minor > MINOR || (!current_or_older && minor != MINOR) {
        return Err(ProtocolError {
            code: "bad-version",
            message: format!("Firmware update required. Expected companion protocol {MAJOR}.{MINOR}, received {major}.{minor}."),
            version: Some(json!({"major": major, "minor": minor})),
        });
    }
    Ok(report)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Command {
    command_id: u8,
    sequence: u8,
    value: u16,
    extra_payload: Vec<u8>,
    protocol_minor: Option<u8>,
}

pub fn encode_command(command: Command) -> Report {
    let mut report = [0; REPORT_BYTES];
    report[0] = COMMAND;
    report[1..5].copy_from_slice(MAGIC);
    report[5] = MAJOR;
    report[6] = command.protocol_minor.unwrap_or(MINOR);
    report[7] = command.command_id;
    report[8] = command.sequence;
    report[9..11].copy_from_slice(&command.value.to_le_bytes());
    for (dest, value) in report[11..].iter_mut().zip(command.extra_payload) {
        *dest = value;
    }
    report
}

fn read_u16(report: &Report, offset: usize) -> u16 {
    u16::from_le_bytes([report[offset], report[offset + 1]])
}

fn read_u32(report: &Report, offset: usize) -> u32 {
    u32::from_le_bytes(report[offset..offset + 4].try_into().unwrap())
}

pub fn parse_ack(report: &[u8], current_or_older: bool) -> Result<Value, ProtocolError> {
    let report = validate(report, ACK, current_or_older)?;
    Ok(json!({
        "commandId": report[7],
        "commandSequence": report[8],
        "resultCode": report[9],
        "detailCode": report[10],
        "settingsRevision": read_u16(report, 11),
        "uptimeSeconds": read_u32(report, 13),
        "protocolVersion": format!("{}.{}", report[5], report[6]),
    }))
}

pub fn parse_status(report: &[u8]) -> Result<Value, ProtocolError> {
    let report = validate(report, STATUS, false)?;
    let flags = report[20];
    let features = report[28];
    let connected = report[7] == 1;
    let mut personas: Vec<_> = [
        (1, "dualsense"),
        (2, "xbox"),
        (4, "ds4"),
        (128, "dualsense-edge"),
    ]
    .into_iter()
    .filter_map(|(mask, persona)| (report[49] & mask != 0).then_some(persona))
    .collect();
    if personas.is_empty() {
        personas.push("dualsense");
    }
    let audio = json!({
        "usbHostSpeakerVolumePercent": report[35],
        "usbHostMicVolumePercent": report[36],
        "usbHostSpeakerMute": report[37] != 0,
        "usbHostMicMute": report[38] != 0,
        "lastHostOutputLength": report[39],
        "lastHostOutputReportId": report[40],
        "lastHostOutputCount": read_u16(report, 41),
    });
    let firmware = json!({
        "companion": features & 1 != 0,
        "dse": features & 2 != 0,
        "speakerVolumeControl": features & 4 != 0,
        "lightbarControl": features & 8 != 0,
        "lightbarOverrideControl": features & 16 != 0,
        "muteButtonActions": features & 32 != 0,
        "hapticsBufferLengthControl": features & 64 != 0,
        "adaptiveTriggersControl": features & 128 != 0,
        "usbSuspendDisconnectControl": flags & 32 != 0,
        "sleepControllerControl": flags & 128 != 0,
        "pollingRateControl": true,
        "hostPersonaControl": report[49] != 0,
        "audioReactiveHapticsControl": report[6] >= 7,
        "wakeOnConnectControl": report[6] >= 19,
    });
    Ok(json!({
        "controllerConnected": connected,
        "controllerType": match report[8] { 1 => "dualsense", 2 => "dualsense-edge", _ => "unknown" },
        "batteryPercent": (report[9] != 255).then_some(report[9]),
        "rawPowerState": report[10],
        "audioRecent": report[11] == 1,
        "hapticsReady": report[12] == 1,
        "hapticsGainPercent": read_u16(report, 13),
        "speakerVolumePercent": read_u16(report, 29),
        "speakerGainLevel": if report[57] == 0 { 4 } else { report[57].clamp(1, 7) },
        "lightbarColor": {
            "red": report[31], "green": report[32], "blue": report[33], "brightnessPercent": report[34],
        },
        "lightbarOverrideEnabled": report[59] == 1,
        "micMuted": report[51] == 1,
        "muteButtonMode": match report[60] { 1 => "keyboard", 2 => "quiet", 3 => "chord", _ => "normal" },
        "muteKeyboardUsage": report[61],
        "muteKeyboardModifiers": report[62] & 15,
        "muteKeyboardBehavior": if report[62] & 128 != 0 { "hold" } else { "tap" },
        "muteKeyboardChordStarterEnabled": report[62] & 16 != 0,
        "quietModeEnabled": report[63] == 1,
        "audioDebug": audio,
        "idleDisconnectTimeoutMinutes": read_u16(report, 43),
        "signalStrengthDbm": (connected && report[46] == 1).then_some(report[45] as i8),
        "ledEnabled": report[15] == 1,
        "idleDisconnectEnabled": report[16] == 1,
        "usbSuspendDisconnectEnabled": flags & 16 != 0,
        "sleepKeybindEnabled": flags & 64 != 0,
        "wakeOnConnectEnabled": report[50] == 1,
        "settingsRevision": read_u16(report, 17),
        "lastCommandResult": report[19],
        "testHapticsBusy": flags & 1 != 0,
        "testHapticsCooldown": flags & 2 != 0,
        "hostOutputRecent": flags & 4 != 0,
        "adaptiveTriggerOutputRecent": report[47] == 1,
        "testAdaptiveTriggersBusy": flags & 8 != 0,
        "uptimeSeconds": read_u32(report, 21),
        "firmwareVersion": format!("{}.{}.{}", report[25], report[26], report[27]),
        "firmwareFlags": firmware,
        "hostPersonaMode": match report[48] { 1 => "xbox", 2 => "ds4", 7 => "dualsense-edge", _ => "dualsense" },
        "supportedHostPersonaModes": personas,
        "protocolVersion": format!("{}.{}", report[5], report[6]),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_signed_signal_personas_and_optional_battery() {
        let mut report = [0; REPORT_BYTES];
        report[..7].copy_from_slice(&[STATUS, b'D', b'S', b'5', b'B', MAJOR, MINOR]);
        report[7] = 1;
        report[9] = 255;
        report[45] = (-52i8) as u8;
        report[46] = 1;
        report[48] = 7;
        report[49] = 0x87;
        report[62] = 0x91;
        let status = parse_status(&report).ok().unwrap();
        assert_eq!(status["batteryPercent"], Value::Null);
        assert_eq!(status["signalStrengthDbm"], -52);
        assert_eq!(status["hostPersonaMode"], "dualsense-edge");
        assert_eq!(
            status["supportedHostPersonaModes"],
            json!(["dualsense", "xbox", "ds4", "dualsense-edge"])
        );
        assert_eq!(status["muteKeyboardModifiers"], 1);
        assert_eq!(status["muteKeyboardChordStarterEnabled"], true);
        assert_eq!(status["muteKeyboardBehavior"], "hold");
        report[6] -= 1;
        let error = parse_status(&report).unwrap_err();
        assert_eq!(error.code, "bad-version");
        assert_eq!(
            error.version,
            Some(json!({"major": MAJOR, "minor": MINOR - 1}))
        );
    }
}
