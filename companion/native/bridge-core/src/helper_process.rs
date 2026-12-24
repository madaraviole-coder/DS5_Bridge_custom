use napi::bindgen_prelude::Buffer;
use napi::{Error, Result};
use napi_derive::napi;
use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::time::timeout;

#[napi(object)]
pub struct HelperOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
    pub error: Option<String>,
    pub not_found: bool,
}

#[napi]
pub async fn run_bridge_helper(
    executable: String,
    args: Vec<String>,
    timeout_ms: u32,
    max_buffer: u32,
) -> HelperOutput {
    let mut command = Command::new(executable);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let result = async {
        let mut child = command.spawn()?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        tokio::try_join!(
            child.wait(),
            read_output(stdout, max_buffer, "stdout"),
            read_output(stderr, max_buffer, "stderr")
        )
    };
    match timeout(Duration::from_millis(u64::from(timeout_ms)), result).await {
        Ok(Ok((status, stdout, stderr))) => HelperOutput {
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            code: status.code(),
            error: None,
            not_found: false,
        },
        Ok(Err(error)) => failed_output(
            error.to_string(),
            error.kind() == std::io::ErrorKind::NotFound,
        ),
        Err(_) => failed_output(
            format!("Audio helper command timed out after {timeout_ms}ms."),
            false,
        ),
    }
}

async fn read_output(
    reader: impl tokio::io::AsyncRead + Unpin,
    max: u32,
    stream: &str,
) -> std::io::Result<Vec<u8>> {
    let mut output = Vec::new();
    reader
        .take(u64::from(max) + 1)
        .read_to_end(&mut output)
        .await?;
    if output.len() > max as usize {
        return Err(std::io::Error::other(format!(
            "{stream} maxBuffer length exceeded"
        )));
    }
    Ok(output)
}

fn failed_output(error: String, not_found: bool) -> HelperOutput {
    HelperOutput {
        stdout: String::new(),
        stderr: String::new(),
        code: None,
        error: Some(error),
        not_found,
    }
}

#[napi]
pub struct NativeHelperQuery {
    task: Mutex<Option<tokio::task::JoinHandle<HelperOutput>>>,
    abort: tokio::task::AbortHandle,
}

#[napi]
impl NativeHelperQuery {
    #[napi]
    pub fn cancel(&self) {
        self.abort.abort();
    }

    #[napi]
    pub async fn result(&self) -> Result<HelperOutput> {
        let task = self
            .task
            .lock()
            .await
            .take()
            .ok_or_else(|| Error::from_reason("The helper query result was already read."))?;
        task.await.map_err(|error| {
            if error.is_cancelled() {
                Error::from_reason("The operation was aborted.")
            } else {
                Error::from_reason(error.to_string())
            }
        })
    }
}

#[napi]
pub async fn begin_bridge_query(
    executable: String,
    args: Vec<String>,
    timeout_ms: u32,
    max_buffer: u32,
) -> NativeHelperQuery {
    let task = tokio::spawn(run_bridge_helper(executable, args, timeout_ms, max_buffer));
    NativeHelperQuery {
        abort: task.abort_handle(),
        task: Mutex::new(Some(task)),
    }
}

#[napi(object)]
pub struct HelperEvent {
    pub kind: String,
    pub bytes: Option<Buffer>,
    pub code: Option<i32>,
    pub signal: Option<String>,
    pub error: Option<String>,
}

impl HelperEvent {
    fn event(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            bytes: None,
            code: None,
            signal: None,
            error: None,
        }
    }
    fn data(kind: &str, bytes: &[u8]) -> Self {
        Self {
            bytes: Some(bytes.to_vec().into()),
            ..Self::event(kind)
        }
    }
}

enum Control {
    Write(Vec<u8>, oneshot::Sender<std::io::Result<()>>),
    End(oneshot::Sender<std::io::Result<()>>),
    Kill(String),
}

#[napi]
pub struct NativeHelperProcess {
    send: mpsc::UnboundedSender<Control>,
    events: Mutex<mpsc::UnboundedReceiver<HelperEvent>>,
}

#[napi]
impl NativeHelperProcess {
    #[napi]
    pub async fn write(&self, bytes: Buffer) -> Result<()> {
        let owned = bytes.to_vec();
        drop(bytes);
        self.input(move |reply| Control::Write(owned, reply)).await
    }

    #[napi]
    pub async fn end(&self) -> Result<()> {
        self.input(Control::End).await
    }

    #[napi]
    pub fn kill(&self, signal: String) -> bool {
        self.send.send(Control::Kill(signal)).is_ok()
    }

    #[napi]
    pub async fn next_event(&self) -> Option<HelperEvent> {
        self.events.lock().await.recv().await
    }
}

impl NativeHelperProcess {
    async fn input(
        &self,
        operation: impl FnOnce(oneshot::Sender<std::io::Result<()>>) -> Control,
    ) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.send
            .send(operation(reply))
            .map_err(|_| Error::from_reason("The Rust helper pipe is closed."))?;
        result
            .await
            .map_err(|_| Error::from_reason("The Rust helper pipe is closed."))?
            .map_err(Error::from)
    }
}

#[napi]
pub async fn start_bridge_helper(
    executable: String,
    args: Vec<String>,
    env: Option<HashMap<String, String>>,
    pipes: Vec<bool>,
) -> Result<NativeHelperProcess> {
    let mut command = Command::new(executable);
    command.args(args).kill_on_drop(true);
    if let Some(env) = env {
        command.env_clear().envs(env);
    }
    let pipe = |index| {
        if pipes.get(index) == Some(&true) {
            Stdio::piped()
        } else {
            Stdio::null()
        }
    };
    command.stdin(pipe(0)).stdout(pipe(1)).stderr(pipe(2));
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let child = command.spawn().map_err(Error::from)?;
    let (send, receive) = mpsc::unbounded_channel();
    let (events, event_receiver) = mpsc::unbounded_channel();
    tokio::spawn(run(child, receive, events));
    Ok(NativeHelperProcess {
        send,
        events: Mutex::new(event_receiver),
    })
}

async fn run(
    mut child: Child,
    mut controls: mpsc::UnboundedReceiver<Control>,
    events: mpsc::UnboundedSender<HelperEvent>,
) {
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let (write, writes) = mpsc::unbounded_channel();
    let writer = tokio::spawn(write_input(child.stdin.take(), writes));
    let mut out = [0; 4096];
    let mut err = [0; 4096];
    let mut status = None;
    let mut signal = None;
    let mut controlling = true;
    while status.is_none() || stdout.is_some() || stderr.is_some() {
        tokio::select! {
            bytes = async { stdout.as_mut().unwrap().read(&mut out).await }, if stdout.is_some() => {
                match bytes {
                    Ok(n) if n > 0 => { let _ = events.send(HelperEvent::data("stdout", &out[..n])); }
                    _ => stdout = None,
                }
            }
            bytes = async { stderr.as_mut().unwrap().read(&mut err).await }, if stderr.is_some() => {
                match bytes {
                    Ok(n) if n > 0 => { let _ = events.send(HelperEvent::data("stderr", &err[..n])); }
                    _ => stderr = None,
                }
            }
            result = child.wait(), if status.is_none() => {
                status = Some(result);
                controls.close();
                controlling = false;
                writer.abort();
            }
            message = controls.recv(), if controlling => match message {
                Some(Control::Kill(name)) => {
                    if status.is_none() && child.start_kill().is_ok() { signal = Some(name); }
                }
                Some(message) => {
                    let _ = write.send(message);
                }
                None => {
                    controlling = false;
                    let _ = child.start_kill();
                }
            }
        }
    }
    let reply = match status.unwrap() {
        Ok(status) => HelperEvent {
            code: if signal.is_none() {
                status.code()
            } else {
                None
            },
            signal,
            ..HelperEvent::event("exit")
        },
        Err(error) => HelperEvent {
            error: Some(error.to_string()),
            ..HelperEvent::event("exit")
        },
    };
    let _ = events.send(reply);
}

async fn write_input(
    mut stdin: Option<ChildStdin>,
    mut controls: mpsc::UnboundedReceiver<Control>,
) {
    while let Some(message) = controls.recv().await {
        match message {
            Control::Write(bytes, reply) => {
                let result = match stdin.as_mut() {
                    Some(stdin) => stdin.write_all(&bytes).await,
                    None => Err(std::io::ErrorKind::BrokenPipe.into()),
                };
                let _ = reply.send(result);
            }
            Control::End(reply) => {
                let result = match stdin.take() {
                    Some(mut stdin) => stdin.shutdown().await,
                    None => Ok(()),
                };
                let _ = reply.send(result);
            }
            Control::Kill(_) => unreachable!("kill is handled by the process supervisor"),
        }
    }
}
