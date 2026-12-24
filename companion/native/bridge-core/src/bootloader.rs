use crate::workflow_host::{Host, HostError};
use hmac::{Hmac, Mac};
use napi::bindgen_prelude::Buffer;
use napi::{Env, Error, JsFunction, JsObject};
use napi_derive::napi;
use serde_json::{json, Value};
use sha2::Sha256;

const AUTH_MINOR: u64 = 24;
const OK: u64 = 0;
const BAD_VALUE: u64 = 4;
const DISCONNECTED: u64 = 6;
const BUSY: u64 = 7;
const UNAUTHORIZED: u64 = 9;

#[napi]
pub fn enter_bridge_bootloader(env: Env, callback: JsFunction) -> napi::Result<JsObject> {
    let host = Host::new(callback)?;
    env.spawn_future(async move { enter(&host).await.map_err(Into::into) })
}

async fn enter(host: &Host) -> Result<(), HostError> {
    let version = host.call("version", Value::Null).await?;
    let legacy = if version.is_null() {
        true
    } else {
        let (Some(major), Some(minor)) = (version["major"].as_u64(), version["minor"].as_u64())
        else {
            return Err(HostError::public(
                "The Pico did not provide a usable companion protocol version.",
            ));
        };
        major != 1 || minor < AUTH_MINOR
    };
    if legacy {
        host.call("enterLegacy", Value::Null).await?;
        return Ok(());
    }
    let mut authorization = host.call("selectAuthorization", Value::Null).await?;
    if authorization["authorizedForHost"] != true {
        require_confirmation(code(&host.call("enrollBegin", Value::Null).await?)?)?;
        confirm(host, Purpose::Enrollment).await?;
        let result = code(&host.call("enrollCommit", Value::Null).await?)?;
        if result != OK {
            let _ = host.call("cancel", Value::Null).await;
            let reason = if result == UNAUTHORIZED {
                "the confirmation window expired"
            } else {
                "the Pico could not save it"
            };
            return Err(HostError::public(format!(
                "Pico bootloader authorization failed: {reason}."
            )));
        }
        host.call("saveKey", Value::Null).await?;
        authorization = host.call("readAuthorization", Value::Null).await?;
        if authorization["authorizedForHost"] != true {
            return Err(HostError::public(
                "The Pico did not retain the new bootloader authorization.",
            ));
        }
    }
    if authorization["bootloaderEntryPhysicallyConfirmed"] != true {
        require_confirmation(code(&signed_command(host, "entryBegin").await?)?)?;
        confirm(host, Purpose::Entry).await?;
    }
    if code(&signed_command(host, "enterAuthenticated").await?)? != OK {
        return Err(HostError::public("The Pico refused UF2 mode. Start again and enter the displayed sequence on the controller."));
    }
    Ok(())
}

async fn signed_command(host: &Host, operation: &str) -> Result<Value, HostError> {
    let acknowledgment = host.call("requestChallenge", Value::Null).await?;
    if code(&acknowledgment)? == BUSY {
        return Err(HostError::public("The Pico paused bootloader authorization after repeated failures. Wait 30 seconds, then try again."));
    }
    let challenge = host.call("selectChallenge", Value::Null).await?;
    if challenge["active"] != true
        || challenge["remainingMs"].as_u64().unwrap_or_default() == 0
        || challenge["keyMatches"] != true
    {
        return Err(HostError::public(
            "The Pico did not issue a usable bootloader authorization challenge.",
        ));
    }
    host.call(operation, Value::Null).await
}

#[napi]
pub fn bridge_bootloader_payload(
    secret: Buffer,
    board: Buffer,
    nonce: Buffer,
    key_id: Buffer,
    challenge_id: u32,
    command_id: u8,
) -> napi::Result<Buffer> {
    if secret.len() != 32 || board.len() != 8 || nonce.len() != 16 || key_id.len() != 4 {
        return Err(Error::from_reason("Invalid bootloader authorization data."));
    }
    // Match the firmware's authenticated message and wire payload.
    let mut authenticator = Hmac::<Sha256>::new_from_slice(&secret)
        .map_err(|_| Error::from_reason("Invalid bootloader authorization key."))?;
    let challenge = challenge_id.to_le_bytes();
    authenticator.update(b"DS5BRIDGE-BOOT1\0");
    authenticator.update(&board);
    authenticator.update(&nonce);
    authenticator.update(&challenge);
    authenticator.update(&[command_id]);
    authenticator.update(&key_id);
    let mut payload = Vec::with_capacity(40);
    payload.extend_from_slice(&key_id);
    payload.extend_from_slice(&challenge);
    payload.extend_from_slice(&authenticator.finalize().into_bytes());
    Ok(payload.into())
}

fn code(reply: &Value) -> Result<u64, HostError> {
    reply["resultCode"].as_u64().ok_or_else(HostError::internal)
}

fn require_confirmation(result: u64) -> Result<(), HostError> {
    match result {
        OK => Ok(()),
        DISCONNECTED | BAD_VALUE => Err(HostError::public("Connect a controller to this Pico to confirm UF2 mode, or hold BOOTSEL while plugging the Pico in.")),
        BUSY => Err(HostError::public("Pico bootloader authorization is busy. Try again in a moment.")),
        _ => Err(HostError::public("The Pico refused to start the controller confirmation.")),
    }
}

#[derive(Clone, Copy)]
enum Purpose {
    Enrollment,
    Entry,
}

impl Purpose {
    fn name(self) -> &'static str {
        match self {
            Self::Enrollment => "enrollment",
            Self::Entry => "bootloader-entry",
        }
    }
    fn state(self, report: &Value) -> (bool, bool) {
        match self {
            Self::Enrollment => (
                report["enrollmentPending"] == true,
                report["enrollmentPhysicallyConfirmed"] == true,
            ),
            Self::Entry => (
                report["bootloaderEntryConfirmationPending"] == true,
                report["bootloaderEntryPhysicallyConfirmed"] == true,
            ),
        }
    }
}

async fn confirm(host: &Host, purpose: Purpose) -> Result<(), HostError> {
    let result = wait_for_confirmation(host, purpose).await;
    let hidden = host.call("hide", Value::Null).await;
    if result.is_err() {
        let _ = host.call("cancel", Value::Null).await;
    }
    result.and(hidden.map(|_| ()))
}

async fn wait_for_confirmation(host: &Host, purpose: Purpose) -> Result<(), HostError> {
    let mut report = host.call("readAuthorization", Value::Null).await?;
    let remaining = report["confirmationRemainingMs"]
        .as_u64()
        .unwrap_or_default();
    if !purpose.state(&report).0 || remaining == 0 {
        return Err(HostError::public(
            "The Pico did not start the controller confirmation.",
        ));
    }
    let end = host.now().await? + remaining;
    show(host, purpose, &report, end).await?;
    while host.now().await? < end {
        if host.call("isCancelled", Value::Null).await? == true {
            return Err(HostError::public("Pico UF2 mode was cancelled."));
        }
        if purpose.state(&report).1 {
            return Ok(());
        }
        host.delay(200).await?;
        report = host.call("readAuthorization", Value::Null).await?;
        if purpose.state(&report) == (false, false) {
            return Err(HostError::public(
                "The confirmation stopped because the controller disconnected or the time ran out.",
            ));
        }
        show(host, purpose, &report, end).await?;
    }
    Err(HostError::public("The confirmation timed out. Start again and enter the displayed eight-button sequence on the controller."))
}

async fn show(host: &Host, purpose: Purpose, report: &Value, end: u64) -> Result<(), HostError> {
    host.call(
        "show",
        json!({
            "purpose": purpose.name(), "sequence": report["confirmationSequence"],
            "progress": report["confirmationProgress"], "mistakes": report["confirmationMistakes"],
            "expiresAtUnixMs": end,
        }),
    )
    .await?;
    Ok(())
}
