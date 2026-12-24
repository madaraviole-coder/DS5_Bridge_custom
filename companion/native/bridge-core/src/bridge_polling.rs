use crate::{
    bridge_session::BridgeSession,
    orchestration, setting_actions,
    workflow_host::{Host, HostError},
};
use napi::{Env, JsFunction, JsObject, Result};
use napi_derive::napi;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, MissedTickBehavior};

const STATUS_INTERVAL: Duration = Duration::from_millis(500);
const SHORTCUT_INTERVAL: Duration = Duration::from_millis(50);
const PERSONA_REDISCOVERY_DELAY: Duration = Duration::from_millis(50);
const SHORTCUT_RETRY_MS: u64 = 250;
const PREVIEW_LEASE_MS: u64 = 1500;

struct QueuedEffect {
    host: Host,
    complete: oneshot::Sender<std::result::Result<(), HostError>>,
}

type EffectQueue = Option<mpsc::UnboundedSender<QueuedEffect>>;

#[napi]
pub struct BridgePolling {
    task: Option<JoinHandle<()>>,
    rediscovery: watch::Sender<Option<Instant>>,
    shortcuts_allowed: Arc<AtomicBool>,
    paused_until: AtomicU64,
    session: Arc<Mutex<BridgeSession>>,
    command_sequence: u8,
    commands: EffectQueue,
    shortcut_actions: EffectQueue,
    shortcut_retry_at: u64,
    preview_expires_at: u64,
    transport_gate: Arc<tokio::sync::Mutex<()>>,
}

#[napi]
impl BridgePolling {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self {
            task: None,
            rediscovery: watch::channel(None).0,
            shortcuts_allowed: Arc::new(AtomicBool::new(true)),
            paused_until: AtomicU64::new(0),
            session: Arc::default(),
            command_sequence: 0,
            commands: None,
            shortcut_actions: None,
            shortcut_retry_at: 0,
            preview_expires_at: 0,
            transport_gate: Arc::default(),
        }
    }

    #[napi]
    pub fn start(&mut self, callback: JsFunction) -> Result<()> {
        if self.task.is_none() {
            let host = Arc::new(Host::new(callback)?);
            let allowed = Arc::clone(&self.shortcuts_allowed);
            let deadlines = self.rediscovery.subscribe();
            let sender = self.rediscovery.clone();
            self.task = Some(napi::tokio::spawn(schedule(
                host, allowed, deadlines, sender,
            )));
        }
        Ok(())
    }

    #[napi]
    pub fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.clear_rediscovery();
    }

    #[napi]
    pub fn schedule_rediscovery(&self) {
        if self.task.is_some() {
            self.rediscovery.send_if_modified(|deadline| {
                if deadline.is_some() {
                    return false;
                }
                *deadline = Some(Instant::now() + PERSONA_REDISCOVERY_DELAY);
                true
            });
        }
    }

    #[napi]
    pub fn clear_rediscovery(&self) {
        self.rediscovery.send_replace(None);
    }

    #[napi]
    pub fn set_controller_connected(&self, connected: Option<bool>) {
        self.shortcuts_allowed
            .store(connected != Some(false), Relaxed);
    }

    #[napi]
    pub fn shortcuts_allowed(&self) -> bool {
        self.shortcuts_allowed.load(Relaxed)
    }

    #[napi]
    pub fn pause_until(&self, until_ms: f64) {
        self.paused_until.fetch_max(until_ms as u64, Relaxed);
    }

    #[napi]
    pub fn reset_session(&self, disconnected: bool) {
        self.session.lock().unwrap().reset(disconnected);
    }

    #[napi]
    pub fn next_command_sequence(&mut self) -> u32 {
        self.command_sequence = self.command_sequence.wrapping_add(1);
        self.command_sequence.into()
    }

    #[napi]
    pub fn enqueue_effect(
        &mut self,
        env: Env,
        name: String,
        callback: JsFunction,
    ) -> Result<JsObject> {
        let queue = match name.as_str() {
            "command" => &mut self.commands,
            "shortcut" => &mut self.shortcut_actions,
            _ => return Err(napi::Error::from_reason("Unknown bridge effect queue.")),
        };
        let host = Host::new(callback)?;
        let (complete, finished) = oneshot::channel();
        queue
            .get_or_insert_with(effect_queue)
            .send(QueuedEffect { host, complete })
            .map_err(|_| napi::Error::from_reason("The bridge effect queue closed."))?;
        env.spawn_future(async move {
            finished
                .await
                .map_err(|_| napi::Error::from_reason("The bridge effect queue closed."))?
                .map_err(Into::into)
        })
    }

    #[napi]
    pub fn renew_preview(&mut self, now_ms: f64) {
        self.preview_expires_at = (now_ms as u64).saturating_add(PREVIEW_LEASE_MS);
    }

    #[napi]
    pub fn release_preview(&mut self) {
        self.preview_expires_at = 0;
    }

    #[napi]
    pub fn preview_active(&self, now_ms: f64) -> bool {
        self.preview_expires_at > now_ms as u64
    }

    #[napi]
    pub fn expire_preview(&mut self, now_ms: f64) -> bool {
        if self.preview_expires_at != 0 && !self.preview_active(now_ms) {
            self.release_preview();
            true
        } else {
            false
        }
    }

    #[napi]
    pub fn shortcut_read_due(&self, now_ms: f64) -> bool {
        now_ms as u64 >= self.shortcut_retry_at
    }

    #[napi]
    pub fn shortcut_read_completed(&mut self, failure_at: Option<f64>) {
        self.shortcut_retry_at =
            failure_at.map_or(0, |now| (now as u64).saturating_add(SHORTCUT_RETRY_MS));
    }

    #[napi]
    pub fn session_key(&self) -> Option<String> {
        self.session.lock().unwrap().key().map(str::to_owned)
    }

    #[napi]
    pub fn applied_session_key(&self) -> Option<String> {
        let session = self.session.lock().unwrap();
        session
            .applied()
            .then(|| session.key())
            .flatten()
            .map(str::to_owned)
    }

    #[napi]
    pub fn reapply_active(&self) -> bool {
        self.session.lock().unwrap().applying()
    }

    #[napi]
    pub fn begin_reapply(&self, now_ms: f64) -> String {
        self.session
            .lock()
            .unwrap()
            .start_reapply(now_ms as u64)
            .to_string()
    }

    #[napi]
    pub fn finish_reapply(&self, generation: u32, success: bool, now_ms: f64) -> bool {
        self.session
            .lock()
            .unwrap()
            .finish_reapply(generation, success, now_ms as u64)
    }

    #[napi]
    pub fn begin_speaker_preload(&self) -> Option<u32> {
        self.session.lock().unwrap().start_speaker()
    }

    #[napi]
    pub fn speaker_preloaded(&self, generation: u32) {
        self.session.lock().unwrap().speaker_sent(generation);
    }

    #[napi]
    pub fn poll_once(&self, env: Env, callback: JsFunction, context: String) -> Result<JsObject> {
        let context: Value = serde_json::from_str(&context)
            .map_err(|error| napi::Error::from_reason(error.to_string()))?;
        let host = Host::new(callback)?;
        let paused_until = self.paused_until.load(Relaxed);
        let session = Arc::clone(&self.session);
        env.spawn_future(async move {
            poll(&host, &context, paused_until, &session)
                .await
                .map_err(Into::into)
        })
    }

    #[napi]
    pub fn run_bridge_plan(
        &self,
        env: Env,
        callback: JsFunction,
        request: String,
    ) -> Result<JsObject> {
        let request: Value = serde_json::from_str(&request)
            .map_err(|error| napi::Error::from_reason(error.to_string()))?;
        let host = Host::new(callback)?;
        let session = Arc::clone(&self.session);
        env.spawn_future(async move {
            let settings_action = request["action"].is_string();
            let (steps, effect_key) = if settings_action {
                (
                    setting_actions::plan(&request).map_err(napi::Error::from_reason)?,
                    "kind",
                )
            } else {
                (orchestration::plan(&request), "type")
            };
            let Value::Array(steps) = steps else {
                return Err(napi::Error::from_reason("Invalid firmware settings plan."));
            };
            let generation = request["reapplyGeneration"]
                .as_u64()
                .map(|value| value as u32);
            for step in steps {
                if generation.is_some_and(|generation| {
                    !session.lock().unwrap().reapply_is_current(generation)
                }) {
                    return Ok(());
                }
                let operation = step[effect_key].as_str().unwrap_or_default();
                if operation == "audio-engine" && session.lock().unwrap().applying() {
                    continue;
                }
                host.call(operation, step.clone()).await?;
            }
            Ok(())
        })
    }

    #[napi]
    pub fn read_bridge_status(&self, env: Env, callback: JsFunction) -> Result<JsObject> {
        let host = Host::new(callback)?;
        let gate = Arc::clone(&self.transport_gate);
        env.spawn_future(async move {
            let _guard = gate.lock().await;
            read_bridge_status(&host).await.map_err(Into::into)
        })
    }
}

fn effect_queue() -> mpsc::UnboundedSender<QueuedEffect> {
    let (send, mut receive) = mpsc::unbounded_channel::<QueuedEffect>();
    napi::tokio::spawn(async move {
        while let Some(work) = receive.recv().await {
            let result = work.host.call("execute", Value::Null).await.map(|_| ());
            let _ = work.complete.send(result);
        }
    });
    send
}

impl Drop for BridgePolling {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn schedule(
    host: Arc<Host>,
    allowed: Arc<AtomicBool>,
    mut rediscovery: watch::Receiver<Option<Instant>>,
    sender: watch::Sender<Option<Instant>>,
) {
    let mut status = tokio::time::interval(STATUS_INTERVAL);
    let mut shortcut = tokio::time::interval(SHORTCUT_INTERVAL);
    status.set_missed_tick_behavior(MissedTickBehavior::Skip);
    shortcut.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut status_work = JoinSet::new();
    let mut shortcut_work = JoinSet::new();
    let mut pending = false;
    loop {
        let deadline = *rediscovery.borrow_and_update();
        let request_status = tokio::select! {
            _ = status.tick() => true,
            _ = shortcut.tick() => {
                // With no controller the regular status cycle already reads input.
                if shortcut_work.is_empty() && allowed.load(Relaxed) {
                    spawn_poll(&mut shortcut_work, &host, "shortcut");
                }
                false
            }
            _ = status_work.join_next(), if !status_work.is_empty() => std::mem::take(&mut pending),
            _ = shortcut_work.join_next(), if !shortcut_work.is_empty() => false,
            _ = wait_for_rediscovery(deadline) => {
                sender.send_if_modified(|current| {
                    if *current != deadline { return false; }
                    *current = None;
                    true
                })
            }
            result = rediscovery.changed() => {
                if result.is_err() { return; }
                false
            }
        };
        if request_status {
            if status_work.is_empty() {
                spawn_poll(&mut status_work, &host, "status");
            } else {
                pending = true;
            }
        }
    }
}

async fn wait_for_rediscovery(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn spawn_poll(work: &mut JoinSet<()>, host: &Arc<Host>, operation: &'static str) {
    let host = Arc::clone(host);
    work.spawn(async move {
        if let Err(error) = host.call(operation, Value::Null).await {
            let _ = host.call("error", json!(error.message)).await;
        }
    });
}

fn integer(value: &Value) -> u64 {
    value.as_u64().unwrap_or_default()
}

async fn read_bridge_status(host: &Host) -> std::result::Result<(), HostError> {
    let state = host.call("transport-state", Value::Null).await?;
    if state["stopping"] == true {
        return Ok(());
    }
    if state["attached"] != true {
        let retry_ms = if state["transitioning"] == true {
            integer(&state["retryMs"])
        } else {
            0
        };
        if retry_ms > 0
            && state["resident"] == true
            && integer(&state["now"]).saturating_sub(integer(&state["lastCensus"])) >= retry_ms
        {
            host.call("refresh-census", Value::Null).await?;
        }
        if host.call("select-path", Value::Null).await? != true {
            return Ok(());
        }
        if host.call("open", json!(retry_ms)).await.is_err() {
            host.call("close", Value::Null).await?;
            return Ok(());
        }
    }
    if host.call("read", Value::Null).await.is_err() {
        host.call("close", Value::Null).await?;
    }
    Ok(())
}

fn firmware_version(version: &str) -> Option<[i64; 3]> {
    let mut result = [0; 3];
    for (part, target) in version.split('.').zip(&mut result) {
        let part = part.trim_start();
        let sign = usize::from(part.starts_with(['-', '+']));
        let digits = part[sign..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        *target = part[..sign + digits].parse().ok()?;
    }
    Some(result)
}

async fn poll(
    host: &Host,
    context: &Value,
    paused_until: u64,
    session: &Mutex<BridgeSession>,
) -> std::result::Result<(), HostError> {
    let now = integer(&context["now"]);
    if now < paused_until {
        return Ok(());
    }
    let census = host.call("census-state", Value::Null).await?;
    if integer(&census["now"]).saturating_sub(integer(&census["lastAt"]))
        >= integer(&census["interval"])
    {
        host.call("refresh-census", Value::Null).await?;
    }
    host.call("discover", Value::Null).await?;
    let response = host.call("read-status", Value::Null).await?;
    if response["protocolError"].is_string() {
        host.call("publish-protocol-error", response["protocolError"].clone())
            .await?;
        return Ok(());
    }
    let status = &response["status"];
    if status.is_null() {
        host.call("close-device", Value::Null).await?;
        host.call("publish-missing", Value::Null).await?;
        return Ok(());
    }
    if host.call("probe-identity", Value::Null).await? != true {
        return Ok(());
    }
    let attached = host.call("take-attach-census", Value::Null).await?;
    if attached["path"].is_string() && attached["listed"] != true {
        host.call("refresh-census", Value::Null).await?;
    }
    let version = status["firmwareVersion"].as_str().unwrap_or_default();
    let parsed = firmware_version(version);
    let minimum = context["minimumFirmware"].as_str().unwrap_or_default();
    if parsed.is_none() || parsed < firmware_version(minimum) {
        host.call("publish-old-firmware", json!(format!(
            "Firmware {version} is too old for this companion app. Update the bridge firmware to {minimum} or newer."
        ))).await?;
        return Ok(());
    }
    let persona = host.call("advance-persona", json!(now)).await?;
    if persona["completed"].is_string() && persona["notify"] == true {
        host.call("notify-persona", persona["completed"].clone())
            .await?;
    }
    let connected = status["controllerConnected"] == true;
    if !connected {
        host.call("stop-controller-audio", Value::Null).await?;
    }
    for step in orchestration::POLL_DIAGNOSTICS {
        host.call(step, Value::Null).await?;
    }
    host.call("update-identity-and-notify", Value::Null).await?;
    let path = host.call("device-path", Value::Null).await?;
    let now = host.now().await?;
    let new_session = session.lock().unwrap().observe(
        path.as_str().map(str::to_owned),
        integer(&status["uptimeSeconds"]),
        now,
    );
    if new_session {
        host.call("read-reset-evidence", Value::Null).await?;
    }
    let settings = host.call("prepare-settings", Value::Null).await?;
    let applied = session.lock().unwrap().applied();
    if applied && settings["duplex"] == true && settings["micMuted"] != status["micMuted"] {
        host.call("sync-mute", status["micMuted"].clone()).await?;
    }
    let bundled = context["bundledFirmware"].as_str().unwrap_or_default();
    let update = if firmware_version(bundled)
        .is_some_and(|bundled| parsed.is_some_and(|version| version < bundled))
    {
        json!({"currentVersion": version, "availableVersion": bundled})
    } else {
        Value::Null
    };
    host.call("publish-connected", update).await?;
    let transitioning = persona["transitioning"] == true;
    if transitioning {
        host.call("schedule-rediscovery", Value::Null).await?;
    }
    for step in orchestration::connected_poll_effects(
        persona["completed"].is_string(),
        connected,
        transitioning,
    ) {
        if step == "controller-lost" {
            session.lock().unwrap().controller_lost();
        } else {
            host.call(step, Value::Null).await?;
        }
    }
    Ok(())
}
