use super::endpoints::{take_wide_string, Endpoints};
use super::metadata::{window_titles, MetadataCache};
use super::process_loopback::enumerate_processes;
use crate::transport::write_line;
use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{implement, Interface, GUID, PCWSTR};
use windows::Win32::Foundation::{BOOL, S_OK};
use windows::Win32::Media::Audio::{
    eRender, AudioSessionDisconnectReason, AudioSessionState, EDataFlow, ERole,
    IAudioSessionControl, IAudioSessionControl2, IAudioSessionEvents, IAudioSessionEvents_Impl,
    IAudioSessionManager2, IAudioSessionNotification, IAudioSessionNotification_Impl,
    IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, DEVICE_STATE,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive as AUDIO_SESSION_ACTIVE,
    AudioSessionStateExpired as AUDIO_SESSION_EXPIRED,
    AudioSessionStateInactive as AUDIO_SESSION_INACTIVE,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const DEBOUNCE: Duration = Duration::from_millis(200);
const RECONCILE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
enum Notice {
    Refresh,
    Session,
    Stop,
}

fn read_controls(send: Sender<Notice>) {
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if line.eq_ignore_ascii_case("refresh") {
                if send.send(Notice::Refresh).is_err() {
                    return;
                }
            } else if line.eq_ignore_ascii_case("stop") {
                break;
            }
        }
        let _ = send.send(Notice::Stop);
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionRow {
    process_id: u32,
    display_name: String,
    executable_name: Option<String>,
    process_path: Option<String>,
    icon_path: Option<String>,
    icon_data_url: Option<String>,
    session_identifier: Option<String>,
    session_instance_identifier: Option<String>,
    state: &'static str,
    endpoint_name: String,
    is_selected: bool,
}

impl SessionRow {
    fn stable_key(&self) -> String {
        if let Some(path) = &self.process_path {
            format!("path:{}", path.to_lowercase())
        } else if let Some(exe) = &self.executable_name {
            format!("exe:{}", exe.to_lowercase())
        } else {
            format!("pid:{}", self.process_id)
        }
    }

    fn rank(&self) -> u8 {
        u8::from(self.state == "active") * 4
            + u8::from(self.process_path.is_some()) * 2
            + u8::from(self.icon_path.is_some())
    }
}

fn optional_text(value: windows::core::Result<windows::core::PWSTR>) -> Option<String> {
    value
        .ok()
        .and_then(|value| unsafe { take_wide_string(value).ok() })
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn state_name(state: AudioSessionState) -> &'static str {
    match state {
        AUDIO_SESSION_ACTIVE => "active",
        AUDIO_SESSION_INACTIVE => "inactive",
        AUDIO_SESSION_EXPIRED => "expired",
        _ => "unknown",
    }
}

fn list(
    endpoints: &Endpoints,
    metadata: &mut MetadataCache,
) -> windows::core::Result<Vec<SessionRow>> {
    let titles = window_titles();
    let mut rows = HashMap::<String, SessionRow>::new();
    for endpoint in endpoints.devices(eRender, DEVICE_STATE_ACTIVE)? {
        let Ok(manager) = (unsafe {
            endpoint
                .device
                .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
        }) else {
            continue;
        };
        for session in audio_sessions(&manager) {
            let Ok(info) = session.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Some(pid) = session_pid(&info) else {
                continue;
            };
            let name = optional_text(unsafe { session.GetDisplayName() });
            let process = metadata.process(
                pid,
                name.is_none(),
                titles.get(&pid).map(String::as_str),
                None,
            );
            let display_name = process
                .as_ref()
                .and_then(|info| info.package_name.clone())
                .or(name)
                .or_else(|| process.as_ref().map(|info| info.display_name.clone()))
                .unwrap_or_else(|| format!("Process {pid}"));
            let icon_path = process
                .as_ref()
                .and_then(|info| info.package_icon.clone())
                .or_else(|| optional_text(unsafe { session.GetIconPath() }));
            let process_path = process.as_ref().and_then(|info| info.path.clone());
            let row = SessionRow {
                process_id: pid,
                display_name,
                executable_name: process.map(|info| info.executable),
                icon_data_url: metadata.icon(process_path.as_deref(), icon_path.as_deref()),
                process_path,
                icon_path,
                session_identifier: optional_text(unsafe { info.GetSessionIdentifier() }),
                session_instance_identifier: optional_text(unsafe {
                    info.GetSessionInstanceIdentifier()
                }),
                state: unsafe { session.GetState() }
                    .map(state_name)
                    .unwrap_or("unknown"),
                endpoint_name: endpoint.name.clone(),
                is_selected: false,
            };
            let key = row.stable_key();
            if rows.get(&key).is_none_or(|old| row.rank() > old.rank()) {
                rows.insert(key, row);
            }
        }
    }
    let mut rows: Vec<_> = rows.into_values().collect();
    rows.sort_by_cached_key(|row| {
        (
            row.state != "active",
            row.display_name.to_lowercase(),
            row.process_id,
        )
    });
    Ok(rows)
}

fn audio_sessions(manager: &IAudioSessionManager2) -> Vec<IAudioSessionControl> {
    let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else {
        return Vec::new();
    };
    let count = unsafe { sessions.GetCount() }.unwrap_or(0);
    (0..count)
        .filter_map(|index| unsafe { sessions.GetSession(index).ok() })
        .collect()
}

fn session_pid(session: &IAudioSessionControl2) -> Option<u32> {
    if unsafe { session.IsSystemSoundsSession() } == S_OK {
        return None;
    }
    unsafe { session.GetProcessId() }
        .ok()
        .filter(|pid| *pid != 0)
}

pub(super) fn monitor(endpoints: &Endpoints) -> io::Result<()> {
    let (send, notices) = mpsc::channel();
    read_controls(send.clone());
    let _topology = TopologyRegistration::new(&endpoints.enumerator, send.clone()).ok();
    let mut watchers = watch_endpoints(endpoints, &send);
    let mut last_snapshot = String::new();
    let mut metadata = MetadataCache::default();
    eprintln!("status: audio-session-monitor-started");
    emit(endpoints, &mut metadata, &mut last_snapshot)?;
    let mut reconcile = Instant::now() + RECONCILE;
    let mut snapshot = None;
    let mut rebuild = false;
    loop {
        let now = Instant::now();
        match notices.recv_timeout(
            snapshot
                .map_or(reconcile, |snapshot: Instant| snapshot.min(reconcile))
                .saturating_duration_since(now),
        ) {
            Ok(Notice::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Notice::Refresh) => {
                rebuild = true;
                snapshot = Some(Instant::now() + DEBOUNCE);
            }
            Ok(Notice::Session) => snapshot = Some(Instant::now() + DEBOUNCE),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        if now >= reconcile {
            reconcile = now + RECONCILE;
            rebuild = true;
            snapshot = Some(now);
        }
        if snapshot.is_some_and(|deadline| now >= deadline) {
            if rebuild {
                let next = watch_endpoints(endpoints, &send);
                watchers = next;
                rebuild = false;
            }
            emit(endpoints, &mut metadata, &mut last_snapshot)?;
            snapshot = None;
        }
    }
    drop(watchers);
    eprintln!("status: audio-session-monitor-stopped");
    Ok(())
}

fn emit(endpoints: &Endpoints, metadata: &mut MetadataCache, last: &mut String) -> io::Result<()> {
    let sessions = match list(endpoints, metadata) {
        Ok(sessions) => sessions,
        Err(error) => {
            eprintln!(
                "status: audio-session-monitor-snapshot-unavailable error='{}'",
                error.message()
            );
            if !last.is_empty() {
                return Ok(());
            }
            Vec::new()
        }
    };
    let snapshot = serde_json::to_string(&json!({"type": "snapshot", "sessions": sessions}))?;
    if &snapshot != last {
        use std::io::Write;
        let mut out = io::stdout().lock();
        writeln!(out, "{snapshot}")?;
        out.flush()?;
        *last = snapshot;
    }
    Ok(())
}

fn watch_endpoints(endpoints: &Endpoints, send: &Sender<Notice>) -> Vec<EndpointWatcher> {
    endpoints
        .devices(eRender, DEVICE_STATE_ACTIVE)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|endpoint| {
            let manager = unsafe {
                endpoint
                    .device
                    .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
            }
            .ok()?;
            EndpointWatcher::new(manager, send.clone()).ok()
        })
        .collect()
}

#[implement(IAudioSessionEvents, IAudioSessionNotification, IMMNotificationClient)]
struct EventSink {
    send: Sender<Notice>,
}

impl EventSink {
    fn schedule(&self, notice: Notice) -> windows::core::Result<()> {
        let _ = self.send.send(notice);
        Ok(())
    }
}

impl IAudioSessionEvents_Impl for EventSink_Impl {
    fn OnDisplayNameChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        self.schedule(Notice::Session)
    }
    fn OnIconPathChanged(&self, _: &PCWSTR, _: *const GUID) -> windows::core::Result<()> {
        self.schedule(Notice::Session)
    }
    fn OnSimpleVolumeChanged(&self, _: f32, _: BOOL, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnChannelVolumeChanged(
        &self,
        _: u32,
        _: *const f32,
        _: u32,
        _: *const GUID,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnGroupingParamChanged(&self, _: *const GUID, _: *const GUID) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnStateChanged(&self, _: AudioSessionState) -> windows::core::Result<()> {
        self.schedule(Notice::Session)
    }
    fn OnSessionDisconnected(&self, _: AudioSessionDisconnectReason) -> windows::core::Result<()> {
        self.schedule(Notice::Session)
    }
}

impl IAudioSessionNotification_Impl for EventSink_Impl {
    fn OnSessionCreated(&self, _: Option<&IAudioSessionControl>) -> windows::core::Result<()> {
        self.schedule(Notice::Refresh)
    }
}

impl IMMNotificationClient_Impl for EventSink_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        self.schedule(Notice::Refresh)
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.schedule(Notice::Refresh)
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.schedule(Notice::Refresh)
    }
    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        _: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender {
            self.schedule(Notice::Refresh)
        } else {
            Ok(())
        }
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        self.schedule(Notice::Refresh)
    }
}

struct EndpointWatcher {
    manager: IAudioSessionManager2,
    created: IAudioSessionNotification,
    changed: IAudioSessionEvents,
    sessions: Vec<IAudioSessionControl>,
}

impl EndpointWatcher {
    fn new(manager: IAudioSessionManager2, send: Sender<Notice>) -> windows::core::Result<Self> {
        let changed = EventSink { send: send.clone() }.into();
        let created = EventSink { send }.into();
        unsafe { manager.RegisterSessionNotification(&created)? };
        let mut watcher = Self {
            manager,
            created,
            changed,
            sessions: Vec::new(),
        };
        let mut keys = HashSet::new();
        for session in audio_sessions(&watcher.manager) {
            let Ok(info) = session.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Some(pid) = session_pid(&info) else {
                continue;
            };
            let key = optional_text(unsafe { info.GetSessionInstanceIdentifier() })
                .map(|id| format!("instance:{id}"))
                .or_else(|| {
                    optional_text(unsafe { info.GetSessionIdentifier() })
                        .map(|id| format!("identifier:{id}"))
                })
                .unwrap_or_else(|| format!("pid:{pid}"));
            if keys.insert(key.to_lowercase())
                && unsafe { session.RegisterAudioSessionNotification(&watcher.changed) }.is_ok()
            {
                watcher.sessions.push(session);
            }
        }
        Ok(watcher)
    }
}

impl Drop for EndpointWatcher {
    fn drop(&mut self) {
        unsafe {
            let _ = self.manager.UnregisterSessionNotification(&self.created);
            for session in &self.sessions {
                let _ = session.UnregisterAudioSessionNotification(&self.changed);
            }
        }
    }
}

struct TopologyRegistration {
    enumerator: IMMDeviceEnumerator,
    callback: IMMNotificationClient,
}

impl TopologyRegistration {
    fn new(enumerator: &IMMDeviceEnumerator, send: Sender<Notice>) -> windows::core::Result<Self> {
        let callback = EventSink { send }.into();
        unsafe { enumerator.RegisterEndpointNotificationCallback(&callback)? };
        Ok(Self {
            enumerator: enumerator.clone(),
            callback,
        })
    }
}

impl Drop for TopologyRegistration {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .enumerator
                .UnregisterEndpointNotificationCallback(&self.callback);
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProcessRow {
    process_id: u32,
    name: String,
    executable_name: String,
    window_title: Option<String>,
    process_path: Option<String>,
}

pub(super) fn list_running_processes() -> io::Result<()> {
    let mut metadata = MetadataCache::default();
    let mut titles = window_titles();
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for (pid, executable) in enumerate_processes() {
        let Some(title) = titles.remove(&pid) else {
            continue;
        };
        let Some(info) = metadata.process(pid, true, Some(&title), Some(&executable)) else {
            continue;
        };
        if seen.insert(info.executable.to_lowercase()) {
            list.push(ProcessRow {
                process_id: pid,
                name: info.display_name,
                executable_name: info.executable,
                window_title: Some(title),
                process_path: info.path,
            });
        }
    }
    write_line(&mut io::stdout().lock(), &list)
}

pub(super) fn monitor_foreground() -> io::Result<()> {
    let (send, notices) = mpsc::channel();
    read_controls(send);
    let mut metadata = MetadataCache::default();
    let mut previous = None;
    eprintln!("status: foreground-process-monitor-started");
    while let Some(refresh) = foreground_tick(&notices) {
        let window = unsafe { GetForegroundWindow() };
        let mut pid = 0;
        if !window.0.is_null() {
            unsafe {
                GetWindowThreadProcessId(window, Some(&mut pid));
            }
        }
        if !refresh && previous == Some(pid) {
            continue;
        }
        let titles = window_titles();
        let info = metadata.process(pid, true, titles.get(&pid).map(String::as_str), None);
        let row = match info {
            Some(info) => ProcessRow {
                process_id: pid,
                name: info.display_name,
                executable_name: info.executable,
                window_title: None,
                process_path: info.path,
            },
            None => ProcessRow {
                process_id: pid,
                name: if pid == 0 {
                    String::new()
                } else {
                    format!("Process {pid}")
                },
                executable_name: if pid == 0 {
                    String::new()
                } else {
                    format!("{pid}.exe")
                },
                window_title: None,
                process_path: None,
            },
        };
        write_line(&mut io::stdout().lock(), &row)?;
        previous = Some(pid);
    }
    eprintln!("status: foreground-process-monitor-stopped");
    Ok(())
}

fn foreground_tick(notices: &Receiver<Notice>) -> Option<bool> {
    match notices.recv_timeout(Duration::from_millis(250)) {
        Ok(Notice::Refresh) => Some(true),
        Ok(Notice::Session) | Err(mpsc::RecvTimeoutError::Timeout) => Some(false),
        Ok(Notice::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => None,
    }
}
