#![cfg(any(windows, test))]

use crate::wire;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

pub const REPORT_BYTES: usize = 64;
pub type Report = [u8; REPORT_BYTES];

pub trait BridgeTransport {
    fn path(&self) -> &str;
    fn get_report(&mut self, id: u8) -> Result<Vec<u8>, String>;
    fn set_report(&mut self, report: Report) -> Result<(), String>;
    fn write_report(&mut self, report: Report) -> Result<(), String>;
}

pub fn write_line(output: &mut impl Write, response: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *output, response)?;
    output.write_all(b"\n")?;
    output.flush()
}

pub fn serve(
    input: &mut impl BufRead,
    output: &mut impl Write,
    transport: Result<impl BridgeTransport, String>,
) -> io::Result<u8> {
    let mut transport = match transport {
        Ok(transport) => transport,
        Err(error) => {
            write_line(output, &json!({"id": 0, "ok": false, "error": error}))?;
            return Ok(2);
        }
    };
    write_line(
        output,
        &json!({"id": 0, "ok": true, "path": transport.path()}),
    )?;

    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let mut id = 0;
        match handle_request(&line, &mut transport, &mut id) {
            Ok(RequestResult::Report(report)) => {
                write_line(output, &json!({"id": id, "ok": true, "report": report}))?;
            }
            Ok(RequestResult::Decoded(result)) => match result {
                Ok(value) => write_line(output, &json!({"id": id, "ok": true, "value": value}))?,
                Err(error) => write_line(
                    output,
                    &json!({"id": id, "ok": true, "protocolError": error}),
                )?,
            },
            Ok(RequestResult::Complete) => write_line(output, &json!({"id": id, "ok": true}))?,
            Ok(RequestResult::Close) => {
                write_line(output, &json!({"id": id, "ok": true}))?;
                break;
            }
            Err(error) => {
                write_line(output, &json!({"id": id, "ok": false, "error": error}))?;
            }
        }
    }
    Ok(0)
}

enum RequestResult {
    Close,
    Complete,
    Report(Vec<u8>),
    Decoded(Result<Value, wire::ProtocolError>),
}

fn handle_request(
    line: &str,
    transport: &mut impl BridgeTransport,
    id: &mut i32,
) -> Result<RequestResult, String> {
    let request: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
    *id = serde_json::from_value(request["id"].clone()).map_err(|error| error.to_string())?;
    let op = request["op"]
        .as_str()
        .ok_or("Expected an operation name.")?;
    match op {
        "get" => {
            let report_id = read_byte(&request["reportId"])?;
            transport.get_report(report_id).map(RequestResult::Report)
        }
        "set" => {
            transport.set_report(read_report(&request["report"])?)?;
            Ok(RequestResult::Complete)
        }
        "write" => {
            transport.write_report(read_report(&request["report"])?)?;
            Ok(RequestResult::Complete)
        }
        "status" => {
            let report = transport.get_report(wire::STATUS)?;
            Ok(RequestResult::Decoded(wire::parse_status(&report)))
        }
        "ack" => {
            let report = transport.get_report(wire::ACK)?;
            let current_or_older = request["currentOrOlder"].as_bool().unwrap_or(false);
            Ok(RequestResult::Decoded(wire::parse_ack(
                &report,
                current_or_older,
            )))
        }
        "command" => {
            let command = serde_json::from_value(request["command"].clone())
                .map_err(|error| error.to_string())?;
            transport.set_report(wire::encode_command(command))?;
            Ok(RequestResult::Complete)
        }
        "execute" => {
            let command = serde_json::from_value(request["command"].clone())
                .map_err(|error| error.to_string())?;
            let report = wire::encode_command(command);
            let command_id = report[7];
            let sequence = report[8];
            transport.set_report(report)?;
            let compatible = request["currentOrOlder"] == true;
            let mut ack = wire::parse_ack(&transport.get_report(wire::ACK)?, compatible);
            if let Some(timeout) = request["deferredAckTimeoutMs"].as_u64() {
                let start = Instant::now();
                let timeout = Duration::from_millis(timeout);
                while ack.as_ref().is_ok_and(|ack| {
                    ack["commandId"] != command_id || ack["commandSequence"] != sequence
                }) && start.elapsed() < timeout
                {
                    std::thread::sleep(Duration::from_millis(5));
                    ack = wire::parse_ack(&transport.get_report(wire::ACK)?, compatible);
                }
            }
            Ok(RequestResult::Decoded(ack))
        }
        "close" => Ok(RequestResult::Close),
        _ => Err(format!("Unknown operation '{op}'.")),
    }
}

fn read_byte(value: &Value) -> Result<u8, String> {
    value
        .as_u64()
        .and_then(|number| u8::try_from(number).ok())
        .ok_or_else(|| "Expected an unsigned report byte.".to_owned())
}

fn read_report(value: &Value) -> Result<Report, String> {
    let bytes = value.as_array().ok_or("Expected a report array.")?;
    if bytes.len() < REPORT_BYTES {
        return Err(format!(
            "Expected {REPORT_BYTES} report bytes, received {}.",
            bytes.len()
        ));
    }
    let mut report = [0; REPORT_BYTES];
    for (dest, src) in report.iter_mut().zip(bytes) {
        *dest = read_byte(src)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeBridge;

    impl BridgeTransport for FakeBridge {
        fn path(&self) -> &str {
            "test-bridge"
        }

        fn get_report(&mut self, id: u8) -> Result<Vec<u8>, String> {
            Ok(vec![id, 42])
        }

        fn set_report(&mut self, report: Report) -> Result<(), String> {
            assert_eq!(report, [255; REPORT_BYTES]);
            Ok(())
        }

        fn write_report(&mut self, report: Report) -> Result<(), String> {
            assert_eq!(report, [1; REPORT_BYTES]);
            Err("device disconnected".to_owned())
        }
    }

    #[test]
    fn preserves_request_ids_and_keeps_serving_after_errors() {
        let requests = [
            json!({"id": 1, "op": "get", "reportId": 5}),
            json!({"id": 2, "op": "set", "report": [0]}),
            json!({"id": 3, "op": "set", "report": vec![255; REPORT_BYTES]}),
            json!({"id": 4, "op": "write", "report": vec![1; REPORT_BYTES]}),
            json!({"id": 5, "op": "close"}),
            json!({"id": 6, "op": "get", "reportId": 9}),
        ]
        .map(|value| value.to_string())
        .join("\n");
        let mut output = Vec::new();
        assert_eq!(
            serve(&mut requests.as_bytes(), &mut output, Ok(FakeBridge)).unwrap(),
            0
        );
        let lines: Vec<Value> = output
            .lines()
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        assert_eq!(
            lines,
            [
                json!({"id": 0, "ok": true, "path": "test-bridge"}),
                json!({"id": 1, "ok": true, "report": [5, 42]}),
                json!({"id": 2, "ok": false, "error": "Expected 64 report bytes, received 1."}),
                json!({"id": 3, "ok": true}),
                json!({"id": 4, "ok": false, "error": "device disconnected"}),
                json!({"id": 5, "ok": true}),
            ]
        );
    }

    #[test]
    fn reports_open_failure_before_exiting() {
        let mut output = Vec::new();
        let result: Result<FakeBridge, _> = Err("device missing".to_owned());
        assert_eq!(serve(&mut &b""[..], &mut output, result).unwrap(), 2);
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!({
                "id": 0, "ok": false, "error": "device missing"
            })
        );
    }
}
