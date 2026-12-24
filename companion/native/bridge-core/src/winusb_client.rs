use napi::{Env, Error, JsObject, Result};
use napi_derive::napi;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::time::{sleep, timeout, Instant};

const START_TIMEOUT: Duration = Duration::from_millis(2500);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(1500);
const NOT_RUNNING: &str = "WinUSB bridge helper is not running.";
const CLOSED: &str = "WinUSB bridge helper closed.";

type Reply = oneshot::Sender<std::result::Result<Value, String>>;
enum Operation {
    Request(u32, Value, Reply),
    Cancel(u32),
    Close(u32),
}

#[napi]
pub struct NativeWinUsb {
    path: String,
    operations: mpsc::UnboundedSender<Operation>,
    events: Mutex<mpsc::UnboundedReceiver<String>>,
    next_id: AtomicU32,
    closed: AtomicBool,
}

#[napi]
impl NativeWinUsb {
    #[napi(getter)]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[napi]
    pub fn request(&self, env: Env, payload: String) -> Result<JsObject> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::from_reason(NOT_RUNNING));
        }
        let payload: Value = serde_json::from_str(&payload)
            .map_err(|error| Error::from_reason(error.to_string()))?;
        let budget = if payload["op"] == "execute" {
            2 * REQUEST_TIMEOUT
                + Duration::from_millis(
                    payload["deferredAckTimeoutMs"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(60_000),
                )
        } else {
            REQUEST_TIMEOUT
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = oneshot::channel();
        self.operations
            .send(Operation::Request(id, payload, send))
            .map_err(|_| Error::from_reason(NOT_RUNNING))?;
        let operations = self.operations.clone();
        let deadline = Instant::now() + budget;
        env.spawn_future(async move {
            match tokio::time::timeout_at(deadline, receive).await {
                Ok(Ok(Ok(response))) => Ok(response.to_string()),
                Ok(Ok(Err(error))) => Err(Error::from_reason(error)),
                Ok(Err(_)) => Err(Error::from_reason(NOT_RUNNING)),
                Err(_) => {
                    let _ = operations.send(Operation::Cancel(id));
                    Err(Error::from_reason(
                        "WinUSB bridge helper request timed out.",
                    ))
                }
            }
        })
    }

    #[napi]
    pub async fn next_event(&self) -> Option<String> {
        self.events.lock().await.recv().await
    }

    #[napi]
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let _ = self.operations.send(Operation::Close(id));
        }
    }
}

#[napi]
pub async fn open_win_usb(
    executable: String,
    arguments: Vec<String>,
    retry_ms: u32,
    delay_ms: u32,
) -> Result<NativeWinUsb> {
    let retry = Duration::from_millis(u64::from(retry_ms));
    let delay = Duration::from_millis(u64::from(delay_ms.max(1)));
    let start = Instant::now();
    loop {
        match open_once(&executable, &arguments).await {
            Ok(transport) => return Ok(transport),
            Err(error) if start.elapsed() >= retry => return Err(Error::from_reason(error)),
            Err(_) => sleep(delay.min(retry.saturating_sub(start.elapsed()))).await,
        }
    }
}

struct Pipes {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    errors: Lines<BufReader<ChildStderr>>,
}

async fn open_once(
    executable: &str,
    arguments: &[String],
) -> std::result::Result<NativeWinUsb, String> {
    let mut command = Command::new(executable);
    command
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let mut pipes = Pipes {
        input: child.stdin.take().unwrap(),
        output: BufReader::new(child.stdout.take().unwrap()).lines(),
        errors: BufReader::new(child.stderr.take().unwrap()).lines(),
        child,
    };
    let mut startup_errors = String::new();
    let ready = match timeout(START_TIMEOUT, wait_ready(&mut pipes, &mut startup_errors)).await {
        Ok(ready) => ready?,
        Err(_) => {
            return Err(format!(
                "WinUSB bridge helper did not become ready within {}ms.{}",
                START_TIMEOUT.as_millis(),
                suffix(&startup_errors)
            ))
        }
    };
    let (operations, receiver) = mpsc::unbounded_channel();
    let (events, event_receiver) = mpsc::unbounded_channel();
    for line in startup_errors
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let _ = events.send(json!({"type": "status", "text": line.trim()}).to_string());
    }
    tokio::spawn(run(pipes, receiver, events));
    Ok(NativeWinUsb {
        path: ready,
        operations,
        events: Mutex::new(event_receiver),
        next_id: AtomicU32::new(1),
        closed: AtomicBool::new(false),
    })
}

async fn wait_ready(pipes: &mut Pipes, errors: &mut String) -> std::result::Result<String, String> {
    let mut stderr_open = true;
    loop {
        tokio::select! {
            line = pipes.output.next_line() => match line {
                Ok(Some(line)) => return parse_ready(&line),
                Ok(None) => {
                    let status = exit_code(pipes.child.wait().await);
                    return Err(format!("WinUSB bridge helper exited before ready ({status}).{}", suffix(errors)));
                }
                Err(error) => return Err(error.to_string()),
            },
            line = pipes.errors.next_line(), if stderr_open => match line {
                Ok(Some(line)) => {
                    errors.push_str(&line);
                    errors.push('\n');
                    if errors.len() > 2048 {
                        let mut start = errors.len() - 2048;
                        while !errors.is_char_boundary(start) { start += 1; }
                        errors.drain(..start);
                    }
                }
                _ => stderr_open = false,
            },
        }
    }
}

fn parse_ready(line: &str) -> std::result::Result<String, String> {
    let ready: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
    if ready["id"] == 0 {
        if ready["ok"] == true {
            if let Some(path) = ready["path"].as_str().filter(|path| !path.is_empty()) {
                return Ok(path.to_owned());
            }
        } else if ready["ok"] == false {
            if let Some(error) = ready["error"].as_str().filter(|error| !error.is_empty()) {
                return Err(error.to_owned());
            }
        }
    }
    Err("WinUSB bridge helper returned an invalid ready response.".to_owned())
}

fn suffix(errors: &str) -> String {
    if errors.is_empty() {
        String::new()
    } else {
        format!(" {errors}")
    }
}

fn exit_code(status: std::io::Result<ExitStatus>) -> String {
    status
        .ok()
        .and_then(|status| status.code())
        .map_or_else(|| "unknown".to_owned(), |code| code.to_string())
}

async fn run(
    mut pipes: Pipes,
    mut operations: mpsc::UnboundedReceiver<Operation>,
    events: mpsc::UnboundedSender<String>,
) {
    let (write, mut writes) = mpsc::unbounded_channel::<String>();
    let mut writer = tokio::spawn(async move {
        while let Some(message) = writes.recv().await {
            pipes.input.write_all(message.as_bytes()).await?;
        }
        pipes.input.shutdown().await
    });
    let mut pending: HashMap<u32, Reply> = HashMap::new();
    let mut stderr_open = true;
    let error = loop {
        tokio::select! {
            line = pipes.output.next_line() => match line {
                Ok(Some(line)) => dispatch_line(&line, &mut pending, &events),
                Ok(None) => {
                    let code = timeout(Duration::from_millis(100), pipes.child.wait()).await.map_or_else(|_| "unknown".to_owned(), exit_code);
                    break format!("WinUSB bridge helper exited ({code})");
                }
                Err(error) => break error.to_string(),
            },
            line = pipes.errors.next_line(), if stderr_open => match line {
                Ok(Some(line)) if !line.trim().is_empty() => {
                    let _ = events.send(json!({"type": "status", "text": line.trim()}).to_string());
                }
                Ok(Some(_)) => {}
                _ => stderr_open = false,
            },
            result = &mut writer => {
                let fallback = result.ok().and_then(|result| result.err()).map_or_else(|| NOT_RUNNING.to_owned(), |error| error.to_string());
                let result = timeout(Duration::from_millis(100), pipes.child.wait()).await;
                break result.map_or(fallback, |status| format!("WinUSB bridge helper exited ({})", exit_code(status)));
            }
            operation = operations.recv() => match operation {
                Some(Operation::Request(id, mut payload, reply)) => {
                    if !payload.is_object() {
                        let _ = reply.send(Err("Invalid WinUSB request.".to_owned()));
                        continue;
                    }
                    payload["id"] = json!(id);
                    pending.insert(id, reply);
                    if write.send(format!("{payload}\n")).is_err() { break NOT_RUNNING.to_owned() }
                }
                Some(Operation::Cancel(id)) => { pending.remove(&id); }
                Some(Operation::Close(id)) => {
                    let _ = write.send(format!("{}\n", json!({"id":id,"op":"close"})));
                    break CLOSED.to_owned();
                }
                None => break CLOSED.to_owned(),
            },
        }
    };
    operations.close();
    for (_, reply) in pending {
        let _ = reply.send(Err(error.clone()));
    }
    while let Ok(operation) = operations.try_recv() {
        if let Operation::Request(_, _, reply) = operation {
            let _ = reply.send(Err(error.clone()));
        }
    }
    drop(write);
    if error == CLOSED {
        let _ = timeout(Duration::from_millis(150), pipes.child.wait()).await;
    }
    writer.abort();
}

fn dispatch_line(
    line: &str,
    pending: &mut HashMap<u32, Reply>,
    events: &mpsc::UnboundedSender<String>,
) {
    if line.trim().is_empty() {
        return;
    }
    match serde_json::from_str::<Value>(line) {
        Ok(response) => {
            if let Some(id) = response["id"]
                .as_u64()
                .and_then(|number| u32::try_from(number).ok())
            {
                if let Some(reply) = pending.remove(&id) {
                    let _ = reply.send(Ok(response));
                }
            }
        }
        Err(error) => {
            let _ = events.send(json!({"type":"error","text":error.to_string()}).to_string());
        }
    }
}
