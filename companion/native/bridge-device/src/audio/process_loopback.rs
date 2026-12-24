use super::endpoints::{take_wide_string, Endpoints};
use super::wasapi::Capture;
use std::mem::{size_of, ManuallyDrop};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::time::Duration;
use windows::core::{implement, Interface, HRESULT, PROPVARIANT, PWSTR};
use windows::Win32::Foundation::{E_NOINTERFACE, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eRender, ActivateAudioInterfaceAsync, AudioSessionStateActive,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioClient, IAudioSessionControl2,
    IAudioSessionManager2, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    DEVICE_STATE_ACTIVE, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_ACCESS_RIGHTS,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows_core::imp::{BLOB, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};

pub struct ProcessSource {
    pub pid: u32,
    pub name: String,
    pub path: Option<String>,
    monitor: Option<OwnedHandle>,
}

impl ProcessSource {
    fn new(pid: u32, fallback_name: Option<&str>, path: Option<String>) -> Self {
        let name = fallback_name
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                path.as_deref()
                    .and_then(|path| Path::new(path).file_stem()?.to_str().map(str::to_owned))
            })
            .unwrap_or_else(|| format!("Process {pid}"));
        Self {
            pid,
            name,
            path,
            monitor: open_process(pid, PROCESS_SYNCHRONIZE),
        }
    }

    pub fn exited(&self) -> bool {
        self.monitor.as_ref().is_some_and(|handle| {
            (unsafe { WaitForSingleObject(HANDLE(handle.as_raw_handle()), 0) }) == WAIT_OBJECT_0
        })
    }
}

pub fn resolve(
    endpoints: &Endpoints,
    pid: Option<u32>,
    path: Option<&str>,
    executable: Option<&str>,
) -> Option<ProcessSource> {
    if let Some(pid) = pid.filter(|pid| *pid > 0) {
        if let Some(actual) = image_path(pid) {
            let exe = executable_of(&actual);
            if matches_process(path, executable, Some(&actual), exe) {
                return Some(ProcessSource::new(pid, None, Some(actual)));
            }
        }
    }
    if path.is_none() && executable.is_none() {
        return None;
    }
    if let Ok(devices) = endpoints.devices(eRender, DEVICE_STATE_ACTIVE) {
        let mut matches = Vec::new();
        for endpoint in devices {
            // Sessions may disappear as their processes close, so continue across endpoints.
            let Ok(manager) = (unsafe {
                endpoint
                    .device
                    .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
            }) else {
                continue;
            };
            let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else {
                continue;
            };
            let count = unsafe { sessions.GetCount() }.unwrap_or(0);
            for index in 0..count {
                let Ok(session) = (unsafe { sessions.GetSession(index) }) else {
                    continue;
                };
                let Ok(info) = session.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                let Some(pid) = (unsafe { info.GetProcessId().ok() }).filter(|pid| *pid != 0)
                else {
                    continue;
                };
                let actual = image_path(pid);
                let file = actual.as_deref().and_then(executable_of);
                if !matches_name(path, actual.as_deref()) && !matches_name(executable, file) {
                    continue;
                }
                let label = unsafe {
                    session
                        .GetDisplayName()
                        .and_then(|value| take_wide_string(value))
                }
                .ok();
                let active = unsafe { session.GetState() }
                    .is_ok_and(|state| state == AudioSessionStateActive);
                matches.push((!active, ProcessSource::new(pid, label.as_deref(), actual)));
            }
        }
        if let Some((_, source)) = matches
            .into_iter()
            .min_by_key(|(inactive, source)| (*inactive, source.name.to_lowercase()))
        {
            return Some(source);
        }
    }
    enumerate_processes().into_iter().find_map(|(pid, name)| {
        let actual = image_path(pid);
        let exe = actual.as_deref().and_then(executable_of).unwrap_or(&name);
        if matches_process(path, executable, actual.as_deref(), Some(exe))
            && (path.is_none() || actual.is_some())
        {
            Some(ProcessSource::new(pid, None, actual))
        } else {
            None
        }
    })
}

fn matches_name(request: Option<&str>, actual: Option<&str>) -> bool {
    request
        .zip(actual)
        .is_some_and(|(request, actual)| request.to_lowercase() == actual.to_lowercase())
}

fn matches_process(
    path: Option<&str>,
    exe: Option<&str>,
    actual_path: Option<&str>,
    actual_exe: Option<&str>,
) -> bool {
    (path.is_none() || actual_path.is_none() || matches_name(path, actual_path))
        && (exe.is_none() || actual_exe.is_none() || matches_name(exe, actual_exe))
}

pub(super) fn executable_of(path: &str) -> Option<&str> {
    Path::new(path).file_name()?.to_str()
}

pub(super) fn open_process(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Option<OwnedHandle> {
    let handle = unsafe { OpenProcess(access, false, pid) }.ok()?;
    Some(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

pub(super) fn image_path(pid: u32) -> Option<String> {
    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buffer = vec![0; 32768];
    let mut len = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            HANDLE(process.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

pub(super) fn enumerate_processes() -> Vec<(u32, String)> {
    let Ok(handle) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let raw = HANDLE(handle.as_raw_handle());
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut entries = Vec::new();
    let mut status = unsafe { Process32FirstW(raw, &mut entry) };
    while status.is_ok() {
        let n = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        if entry.th32ProcessID > 4 {
            entries.push((
                entry.th32ProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..n]),
            ));
        }
        status = unsafe { Process32NextW(raw, &mut entry) };
    }
    entries
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationCompleted {
    signal: SyncSender<()>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationCompleted_Impl {
    fn ActivateCompleted(
        &self,
        _: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.signal.try_send(());
        Ok(())
    }
}

pub enum ActivationError {
    Windows(windows::core::Error),
    Timeout,
}

impl From<windows::core::Error> for ActivationError {
    fn from(error: windows::core::Error) -> Self {
        Self::Windows(error)
    }
}

pub fn capture(pid: u32) -> Result<Capture, ActivationError> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // This PROPVARIANT borrows the activation parameters, so it must not free its BLOB.
    let prop = ManuallyDrop::new(unsafe {
        PROPVARIANT::from_raw(windows_core::imp::PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: PROPVARIANT_0_0 {
                    vt: VT_BLOB.0,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
                        },
                    },
                },
            },
        })
    });
    let (signal, result) = sync_channel(1);
    let callback: IActivateAudioInterfaceCompletionHandler = ActivationCompleted { signal }.into();
    let activation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &callback,
        )?
    };
    result
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| ActivationError::Timeout)?;
    let (mut hr, mut client) = (HRESULT(0), None);
    unsafe { activation.GetActivateResult(&mut hr, &mut client)? };
    hr.ok()?;
    let client = client
        .ok_or_else(|| windows::core::Error::from(E_NOINTERFACE))?
        .cast::<IAudioClient>()?;
    let wave = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: 44_100,
        nAvgBytesPerSec: 176_400,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    Ok(Capture::open_client(client, &wave, true)?)
}
