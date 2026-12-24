use napi::bindgen_prelude::Promise;
use napi::threadsafe_function::{
    ErrorStrategy, ThreadSafeCallContext, ThreadsafeFunction, ThreadsafeFunctionCallMode,
};
use napi::{Env, Error, JsFunction, JsObject, Result, Status};
use napi_derive::napi;
use serde_json::{json, Value};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;

type Confirm = ThreadsafeFunction<(), ErrorStrategy::Fatal>;

#[napi]
pub fn request_bridge_host(
    env: Env,
    executable: String,
    payload: String,
    confirm: Option<JsFunction>,
) -> Result<JsObject> {
    let confirm = confirm
        .map(|callback| {
            callback.create_threadsafe_function(1, |_: ThreadSafeCallContext<()>| {
                Ok(Vec::<napi::JsUnknown>::new())
            })
        })
        .transpose()?;
    env.spawn_future(async move { request(executable, payload, confirm).await })
}

async fn request(
    executable: String,
    payload: String,
    mut confirm: Option<Confirm>,
) -> Result<String> {
    let mut command = Command::new(executable);
    command
        .arg("--host-request")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command.spawn().map_err(Error::from)?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut stderr = child.stderr.take().unwrap();
    let diagnostics = tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let count = match stderr.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            tail.extend_from_slice(&buffer[..count]);
            if tail.len() > 8192 {
                tail.drain(..tail.len() - 8192);
            }
        }
        tail
    });
    stdin
        .write_all(format!("{payload}\n").as_bytes())
        .await
        .map_err(Error::from)?;
    while let Some(line) = stdout.next_line().await.map_err(Error::from)? {
        let reply: Value =
            serde_json::from_str(&line).map_err(|error| Error::from_reason(error.to_string()))?;
        match reply["type"].as_str() {
            Some("result") => {
                let _ = stdin.shutdown().await;
                return Ok(reply["value"].to_string());
            }
            Some("error") => {
                return Err(Error::from_reason(
                    reply["error"]
                        .as_str()
                        .unwrap_or("The Rust host returned an error."),
                ))
            }
            Some("request-bootloader") if confirm.is_some() => {
                let callback = confirm.take().unwrap();
                confirm_bootloader(callback).await?;
                let message = json!({"bootloaderRequested": true});
                stdin
                    .write_all(format!("{message}\n").as_bytes())
                    .await
                    .map_err(Error::from)?;
            }
            _ => {
                return Err(Error::from_reason(
                    "The Rust host returned an unexpected response.",
                ))
            }
        }
    }
    let _ = child.wait().await;
    let tail = diagnostics.await.unwrap_or_default();
    let message = String::from_utf8_lossy(&tail);
    let message = message.trim();
    Err(Error::from_reason(if message.is_empty() {
        "The Rust host exited without a response."
    } else {
        message
    }))
}

async fn confirm_bootloader(callback: Confirm) -> Result<()> {
    let (send, receive) = oneshot::channel();
    let status = callback.call_with_return_value(
        (),
        ThreadsafeFunctionCallMode::NonBlocking,
        |promise: Promise<String>| {
            let _ = send.send(promise);
            Ok(())
        },
    );
    if status != Status::Ok {
        return Err(Error::from_reason(
            "The companion could not request bootloader confirmation.",
        ));
    }
    let promise = receive
        .await
        .map_err(|_| Error::from_reason("The companion closed before bootloader confirmation."))?;
    promise.await?;
    Ok(())
}
