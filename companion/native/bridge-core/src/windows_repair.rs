use napi::{Error, Result};
use napi_derive::napi;
use serde_json::json;
use std::path::{Path, PathBuf};

const PACKAGED_HELPER: &str = "native/bridge-device/ds5-bridge-device.exe";
const DEVELOPMENT_HELPER: &str =
    "native/bridge-device/target/x86_64-pc-windows-msvc/release/ds5-bridge-device.exe";

#[napi]
pub async fn repair_windows_devices(
    connected: bool,
    resources: Option<String>,
    app_root: String,
    stamp: String,
) -> Result<String> {
    if connected {
        return Err(Error::from_reason(
            "Disconnect the controller from the bridge before running emergency device repair.",
        ));
    }
    if !cfg!(windows) {
        return Err(Error::from_reason(
            "Windows device repair is only available on Windows.",
        ));
    }
    let helper = locate_helper(resources.as_deref().map(Path::new), Path::new(&app_root))?;
    let stamp = stamp.replace([':', '.'], "-");
    if stamp.is_empty()
        || !stamp
            .bytes()
            .all(|byte| byte.is_ascii_digit() || b"-TZ".contains(&byte))
    {
        return Err(Error::from_reason(
            "Invalid Windows device cleanup log timestamp.",
        ));
    }
    let pid = std::process::id();
    let log = std::env::temp_dir().join(format!("ds5-bridge-device-cleanup-{pid}-{stamp}.log"));
    let (launch_helper, launch_log) = (helper.clone(), log.clone());
    let result = tokio::task::spawn_blocking(move || elevate_and_wait(&launch_helper, &launch_log))
        .await
        .map_err(|error| Error::from_reason(error.to_string()))?;
    if !matches!(result, Ok(0)) {
        let details = std::fs::read_to_string(&log)
            .ok()
            .map(|text| text.trim().chars().rev().take(3000).collect::<Vec<_>>())
            .filter(|text| !text.is_empty())
            .map(|text| text.into_iter().rev().collect::<String>())
            .or_else(|| result.err());
        let suffix = match details {
            Some(details) => format!("\n\n{details}"),
            None => format!(" See log: {}.", log.display()),
        };
        return Err(Error::from_reason(format!(
            "Windows device cleanup failed.{suffix}"
        )));
    }
    Ok(json!({
        "scriptPath": helper,
        "logPath": log,
        "includedBluetooth": true,
        "message": "Emergency device repair completed. Reconnect the bridge after Windows settles; pair DualSense controllers to Windows again if you use them directly over Bluetooth."
    }).to_string())
}

fn locate_helper(resources: Option<&Path>, app_root: &Path) -> Result<PathBuf> {
    let cwd = std::env::current_dir().map_err(Error::from)?;
    let packaged = resources.map(|root| root.join(PACKAGED_HELPER));
    packaged
        .into_iter()
        .chain([
            app_root.join(DEVELOPMENT_HELPER),
            cwd.join(DEVELOPMENT_HELPER),
        ])
        .find(|path| path.is_file())
        .ok_or_else(|| {
            Error::from_reason(
                "Bridge device helper is missing. Run npm run build:bridge-device from companion/.",
            )
        })
}

#[cfg(not(windows))]
fn elevate_and_wait(_helper: &Path, _log: &Path) -> std::result::Result<u32, String> {
    unreachable!("Windows repair requires Windows")
}

#[cfg(windows)]
fn elevate_and_wait(helper: &Path, log: &Path) -> std::result::Result<u32, String> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
        SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let file: Vec<u16> = helper.as_os_str().encode_wide().chain([0]).collect();
    // Windows paths cannot contain quotes, and the log argument ends in .log.
    let mut args: Vec<u16> = "--repair-windows-devices \"".encode_utf16().collect();
    args.extend(log.as_os_str().encode_wide());
    args.extend([u16::from(b'"'), 0]);
    let mut execution = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(|error| error.to_string())?;
        let launched = ShellExecuteExW(&mut execution);
        CoUninitialize();
        launched.map_err(|error| error.to_string())?;
        if execution.hProcess.is_invalid() {
            return Err("Windows did not return a cleanup process handle.".into());
        }
        let _handle = OwnedHandle::from_raw_handle(execution.hProcess.0);
        if WaitForSingleObject(execution.hProcess, INFINITE) != WAIT_OBJECT_0 {
            return Err(windows::core::Error::from_win32().to_string());
        }
        let mut code = 0;
        GetExitCodeProcess(execution.hProcess, &mut code).map_err(|error| error.to_string())?;
        Ok(code)
    }
}
