mod diagnostics;
mod dsp;
mod endpoints;
mod metadata;
mod playback;
mod process_loopback;
mod raw_dump;
mod sessions;
mod tone;
mod wasapi;

use crate::transport::write_line;
use dsp::{HapticsConfig, HapticsDsp};
use endpoints::{ComApartment, Endpoints};
use serde_json::json;
use std::collections::VecDeque;
use std::io::{self, BufRead};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use wasapi::{AudioScheduling, Capture, Render};
use windows::core::{implement, PCWSTR};
use windows::Win32::Media::Audio::{
    eCapture, eMultimedia, eRender, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, DEVICE_STATE, DEVICE_STATE_ACTIVE,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

pub fn run(command: &str, args: Vec<String>) -> u8 {
    match dispatch(command, &args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

fn dispatch(command: &str, args: &[String]) -> Result<(), String> {
    let _com = ComApartment::start().map_err(|error| error.message())?;
    let endpoints = Endpoints::new(
        option(args, "--bridge-container"),
        option(args, "--device-path"),
    )
    .map_err(|error| error.message())?;
    match command {
        "--default-render-status" => {
            let device = endpoints
                .default_render()
                .map_err(|error| error.message())?;
            write_line(
                &mut io::stdout().lock(),
                &json!({
                    "deviceName": device.name,
                    "isBridgeEndpoint": endpoints.is_bridge(&device)
                }),
            )
            .map_err(|error| error.to_string())
        }
        "--set-default-render-bridge" => {
            let persona = option(args, "--bridge-persona");
            let target = endpoints.set_default_render(persona)?;
            eprintln!(
                "status: default-render-set device='{}' persona='{}'",
                target.name,
                persona.unwrap_or("auto")
            );
            Ok(())
        }
        "--list-audio-devices" => {
            for (flow, kind) in [(eRender, "render"), (eCapture, "capture")] {
                for device in endpoints
                    .devices(flow, DEVICE_STATE_ACTIVE)
                    .map_err(|error| error.message())?
                {
                    eprintln!(
                        "{kind}-device: {} container={:?}",
                        device.name, device.container
                    );
                }
            }
            Ok(())
        }
        "--mic-keepalive-only" => mic_keepalive(&endpoints, args),
        "--monitor-audio-sessions" => {
            sessions::monitor(&endpoints).map_err(|error| error.to_string())
        }
        "--list-running-processes" => {
            sessions::list_running_processes().map_err(|error| error.to_string())
        }
        "--monitor-foreground-process" => {
            sessions::monitor_foreground().map_err(|error| error.to_string())
        }
        "--play-test-haptics" => playback::test_haptics(
            &endpoints,
            option(args, "--device-path"),
            option(args, "--bridge-persona"),
            option(args, "--haptics-gain")
                .and_then(|gain| gain.parse().ok())
                .unwrap_or(100),
        ),
        "--play-test-tone" => tone::play(
            &endpoints,
            option(args, "--bridge-persona"),
            option(args, "--device-name"),
            args.iter().any(|arg| arg == "--default-output"),
            option(args, "--test-audio-path"),
            option(args, "--speaker-volume")
                .and_then(|volume| volume.parse().ok())
                .unwrap_or(100),
        ),
        "--audio-haptics" => {
            match mirror_audio(&endpoints, args) {
                Ok(()) => {}
                Err(MirrorError::Windows(error)) => {
                    let reason = wasapi::error_reason(error.code());
                    eprintln!(
                        "status: capture-unavailable reason={reason} hr=0x{:08X} error='{}'",
                        error.code().0 as u32,
                        escape_status(&error.message())
                    );
                }
                Err(MirrorError::Endpoint(error)) => {
                    eprintln!(
                        "status: capture-unavailable reason=helper-exit error='{}'",
                        escape_status(&error)
                    );
                }
            }
            Ok(())
        }
        _ => Err(format!("Unknown audio command '{command}'.")),
    }
}

fn option<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.windows(2)
        .rev()
        .find(|pair| pair[0] == key)
        .map(|pair| pair[1].as_str())
}

fn escape_status(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\'', "\\'")
        .replace(['\r', '\n'], " ")
}

#[derive(Default)]
struct Control {
    stopped: AtomicBool,
    config: Mutex<Option<HapticsConfig>>,
}

impl Control {
    fn listen() -> Arc<Self> {
        let control = Arc::new(Self::default());
        let reader = control.clone();
        thread::spawn(move || {
            for line in io::stdin().lock().lines().map_while(Result::ok) {
                if line.trim().eq_ignore_ascii_case("stop") {
                    break;
                }
                if let Some(config) = HapticsConfig::control_line(&line) {
                    *reader.config.lock().unwrap() = Some(config);
                }
            }
            reader.stopped.store(true, Ordering::Release);
        });
        control
    }
}

fn mic_keepalive(endpoints: &Endpoints, args: &[String]) -> Result<(), String> {
    let mic = endpoints
        .microphone(option(args, "--mic-device-name").or(option(args, "--device-name")))?;
    let control = Control::listen();
    let mut capture = Capture::open(&mic, false).map_err(|error| error.message())?;
    let _scheduling = AudioScheduling::start();
    let format = capture.format;
    let diagnostics = std::env::var("DS5_BRIDGE_AUDIO_HELPER_DIAGNOSTICS").as_deref() == Ok("1");
    if diagnostics {
        eprintln!(
            "status: mic keepalive opening '{}' {}Hz {}ch {}bit {}",
            mic.name,
            format.rate,
            format.channels,
            format.bits,
            format.encoding()
        );
    }
    capture.start().map_err(|error| error.message())?;
    if diagnostics {
        eprintln!("status: mic keepalive started");
    }
    while !control.stopped.load(Ordering::Acquire) {
        capture
            .wait(10)
            .and_then(|_| capture.drain(|_, _| {}))
            .map_err(|error| format!("error: mic keepalive stopped: {}", error.message()))?;
    }
    Ok(())
}

enum MirrorError {
    Windows(windows::core::Error),
    Endpoint(String),
}

impl From<windows::core::Error> for MirrorError {
    fn from(error: windows::core::Error) -> Self {
        Self::Windows(error)
    }
}

fn mirror_audio(endpoints: &Endpoints, args: &[String]) -> Result<(), MirrorError> {
    let control = Control::listen();
    let stdout = args.iter().any(|arg| arg == "--stdout-only");
    let dump_only = args.iter().any(|arg| arg == "--capture-dump-only");
    let diagnostics = diagnostics::Diagnostics::open(
        stdout,
        option(args, "--frame-dump-path"),
        option(args, "--frame-dump-limit"),
    )
    .map_err(MirrorError::Endpoint)?;
    let pid = option(args, "--haptics-app-process-id").and_then(|id| id.parse().ok());
    let path = option(args, "--haptics-app-process-path");
    let executable = option(args, "--haptics-app-executable");
    let process = if pid.is_some() || path.is_some() || executable.is_some() {
        match process_loopback::resolve(endpoints, pid, path, executable) {
            Some(source) => Some(source),
            None => {
                let pid = pid.map_or_else(|| "none".to_owned(), |pid: u32| pid.to_string());
                eprintln!("status: capture-unavailable reason=app-session-unavailable processId={pid} processPath='{}' executable='{}'",
                    escape_status(path.unwrap_or_default()), escape_status(executable.unwrap_or_default()));
                return Ok(());
            }
        }
    } else {
        None
    };
    let route = process
        .is_none()
        .then(|| RouteChange::register(&endpoints.enumerator))
        .transpose()?;
    let source = process
        .is_none()
        .then(|| endpoints.default_render())
        .transpose()?;
    let target = if stdout || dump_only {
        None
    } else {
        Some(
            match option(args, "--device-name") {
                Some(name) => endpoints.named_render(name),
                None => endpoints.bridge_render(option(args, "--bridge-persona")),
            }
            .map_err(MirrorError::Endpoint)?,
        )
    };
    if let (Some(source), Some(target)) = (&source, &target) {
        if source.id.eq_ignore_ascii_case(&target.id) || endpoints.is_bridge(source) {
            eprintln!(
                "status: system-haptics-bypassed reason=source-is-bridge device='{}'",
                escape_status(&source.name)
            );
            return Ok(());
        }
    }
    let render = target
        .as_ref()
        .map(|target| Render::open(target, 20))
        .transpose()?;
    if let (Some(target), Some(render)) = (&target, &render) {
        if render.format.channels < 4 {
            eprintln!(
            "status: capture-unavailable reason=unsupported-format device='{}' targetChannels={}",
            escape_status(&target.name),
            render.format.channels
        );
            return Ok(());
        }
    }
    let (mut capture, capture_label) = match (&process, &source) {
        (Some(process), _) => match process_loopback::capture(process.pid) {
            Ok(capture) => (
                capture,
                format!(
                    "source=app-session device='{}' processId={} processPath='{}'",
                    escape_status(&process.name),
                    process.pid,
                    escape_status(process.path.as_deref().unwrap_or_default())
                ),
            ),
            Err(process_loopback::ActivationError::Timeout) => {
                eprintln!(
                    "status: capture-unavailable reason=app-loopback-timeout processId={}",
                    process.pid
                );
                return Ok(());
            }
            Err(process_loopback::ActivationError::Windows(error)) => {
                let reason = wasapi::error_reason(error.code());
                let reason = if reason == "helper-exit" {
                    "app-loopback-unavailable"
                } else {
                    reason
                };
                eprintln!("status: capture-unavailable reason={reason} hr=0x{:08X} processId={} device='{}'",
                    error.code().0 as u32, process.pid, escape_status(&process.name));
                return Ok(());
            }
        },
        (_, Some(source)) => (
            Capture::open(source, true)?,
            format!(
                "source=system-haptics-mirror device='{}'",
                escape_status(&source.name)
            ),
        ),
        _ => unreachable!("a render endpoint or process is selected"),
    };
    let input = capture.format;
    let mut raw_dump = match raw_dump::RawDump::open(args, input, dump_only) {
        Ok(dump) => dump,
        Err(error) => {
            eprintln!(
                "status: raw-capture-dump-unavailable error='{}'",
                escape_status(&error.to_string())
            );
            None
        }
    };
    if dump_only && raw_dump.is_none() {
        return Err(MirrorError::Endpoint(
            "No raw capture dump could be opened.".to_owned(),
        ));
    }
    let _scheduling = AudioScheduling::start();
    let output = render.as_ref().map_or(input, |render| render.format);
    let mut mirror = Mirror::new(input, output, initial_haptics(args), diagnostics);
    if let Some(render) = &render {
        render.write(&mut mirror.queue, true)?;
        render.start()?;
    }
    capture.start()?;
    eprintln!("status: audio-capture-format {capture_label} target='{}' sampleRate={} channels={} bits={} encoding={} targetRate={} targetChannels={} targetBits={} targetEncoding={} bufferMs=10 engineBufferFrames={}",
        target.as_ref().map_or_else(|| "stdout".to_owned(), |target| escape_status(&target.name)),
        input.rate, input.channels, input.bits,
        input.encoding(), output.rate, output.channels, output.bits, output.encoding(), capture.buffer_frames);
    eprintln!("status: recording-started");
    while !control.stopped.load(Ordering::Acquire) {
        if route
            .as_ref()
            .is_some_and(|route| route.changed.load(Ordering::Acquire))
        {
            eprintln!("status: route-changed reason=default-render-changed");
            break;
        }
        if let Some(process) = process.as_ref().filter(|process| process.exited()) {
            eprintln!(
                "status: route-changed reason=app-session-exited processId={}",
                process.pid
            );
            break;
        }
        if let Some(config) = control.config.lock().unwrap().take() {
            mirror.dsp = HapticsDsp::new(config);
        }
        capture.wait(5)?;
        let mut result = Ok(());
        capture.drain(|bytes, frames| {
            if result.is_ok() {
                result = (|| {
                    if let Some(raw_dump) = &mut raw_dump {
                        raw_dump.capture(bytes, frames)?;
                    }
                    if !dump_only {
                        mirror.capture(bytes, frames, render.is_some())?;
                    }
                    Ok::<_, io::Error>(())
                })();
            }
        })?;
        result.map_err(|error| MirrorError::Endpoint(error.to_string()))?;
        if let Some(render) = &render {
            let frames = render.write(&mut mirror.queue, true)?;
            if let Some(diagnostics) = &mut mirror.diagnostics {
                diagnostics.rendered(frames);
            }
        }
        if dump_only && raw_dump.as_ref().is_some_and(raw_dump::RawDump::complete) {
            break;
        }
    }
    if let Some(diagnostics) = &mut mirror.diagnostics {
        diagnostics
            .finish()
            .map_err(|error| MirrorError::Endpoint(error.to_string()))?;
    }
    Ok(())
}

fn initial_haptics(args: &[String]) -> HapticsConfig {
    let preference = |name| option(args, name).unwrap_or("balanced");
    HapticsConfig::new(
        option(args, "--haptics-gain")
            .and_then(|gain| gain.parse().ok())
            .unwrap_or(100),
        preference("--haptics-bass-focus"),
        preference("--haptics-response"),
        preference("--haptics-attack"),
        preference("--haptics-release"),
    )
}

struct Mirror {
    input: wasapi::Format,
    output: wasapi::Format,
    dsp: HapticsDsp,
    queue: VecDeque<u8>,
    limit: usize,
    frame: Vec<u8>,
    credit: f64,
    diagnostics: Option<diagnostics::Diagnostics>,
}

impl Mirror {
    fn new(
        input: wasapi::Format,
        output: wasapi::Format,
        config: HapticsConfig,
        diagnostics: Option<diagnostics::Diagnostics>,
    ) -> Self {
        let limit = (output.rate as usize * 80 / 1000) * output.frame_bytes;
        Self {
            input,
            output,
            dsp: HapticsDsp::new(config),
            queue: VecDeque::with_capacity(limit),
            limit,
            frame: vec![0; output.frame_bytes],
            credit: 0.0,
            diagnostics,
        }
    }

    fn capture(&mut self, bytes: Option<&[u8]>, frames: usize, render: bool) -> io::Result<()> {
        if let Some(diagnostics) = &mut self.diagnostics {
            diagnostics.callback(frames);
        }
        let ratio = f64::from(self.output.rate) / f64::from(self.input.rate);
        for frame_index in 0..frames {
            let stereo = bytes.map_or([0.0; 2], |bytes| {
                let offset = frame_index * self.input.frame_bytes;
                self.input
                    .stereo(&bytes[offset..offset + self.input.frame_bytes])
            });
            self.credit += ratio;
            while self.credit >= 1.0 {
                let [left, right] = self.dsp.process(stereo);
                if let Some(diagnostics) = &mut self.diagnostics {
                    diagnostics.sample([left, right], self.output.rate)?;
                }
                if render && self.queue.len() + self.frame.len() <= self.limit {
                    self.output.write_sample(&mut self.frame, 2, left);
                    self.output.write_sample(&mut self.frame, 3, right);
                    self.queue.extend(self.frame.iter().copied());
                }
                self.credit -= 1.0;
            }
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DefaultRenderObserver {
    changed: Arc<AtomicBool>,
}

impl IMMNotificationClient_Impl for DefaultRenderObserver_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && role == eMultimedia {
            self.changed.store(true, Ordering::Release);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

struct RouteChange {
    enumerator: IMMDeviceEnumerator,
    observer: IMMNotificationClient,
    changed: Arc<AtomicBool>,
}

impl RouteChange {
    fn register(enumerator: &IMMDeviceEnumerator) -> windows::core::Result<Self> {
        let changed = Arc::new(AtomicBool::new(false));
        let observer: IMMNotificationClient = DefaultRenderObserver {
            changed: changed.clone(),
        }
        .into();
        unsafe { enumerator.RegisterEndpointNotificationCallback(&observer)? };
        Ok(Self {
            enumerator: enumerator.clone(),
            observer,
            changed,
        })
    }
}

impl Drop for RouteChange {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .enumerator
                .UnregisterEndpointNotificationCallback(&self.observer);
        }
    }
}
