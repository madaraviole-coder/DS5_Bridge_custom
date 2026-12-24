use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::DELETE;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteTreeW, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    KEY_WRITE, REG_SAM_FLAGS,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::UI::Shell::IsUserAnAdmin;

const USB_FLAGS: PCWSTR = w!("SYSTEM\\CurrentControlSet\\Control\\UsbFlags");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_PASSES: usize = 8;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PnpDevice {
    class: Option<String>,
    status: Option<String>,
    friendly_name: Option<String>,
    instance_id: String,
}

impl PnpDevice {
    fn category(&self) -> Option<&'static str> {
        if self
            .status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("OK"))
        {
            return None;
        }
        let id = self.instance_id.to_ascii_uppercase();
        let name = self
            .friendly_name
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let class = self.class.as_deref().unwrap_or_default();
        let bluetooth = id.starts_with("BTHENUM\\");
        let audio = class.eq_ignore_ascii_case("AudioEndpoint");
        let system = class.eq_ignore_ascii_case("System");
        let controller_name = ["dualsense", "wireless controller"]
            .iter()
            .any(|name_part| name.contains(name_part));
        let bridge_name = [
            "ds5bridge",
            "ds5 bridge",
            "ds5_bridge",
            "ds5-bridge",
            "xbox 360 controller for windows",
        ]
        .iter()
        .any(|name_part| name.contains(name_part));
        let hardware = [
            ("VID_054C&PID_0CE6", "USB/HID bridge stack"),
            ("VID_054C&PID_0DF2", "USB/HID bridge stack"),
            ("VID_054C&PID_09CC", "DS4 persona test identity"),
            ("VID_045E&PID_028E", "Temporary Xbox persona test identity"),
            ("VID_1209&PID_DB05", "Composite Xbox persona test identity"),
            (
                "VID_1209&PID_DB08",
                "Controller-less management bridge identity",
            ),
        ]
        .into_iter()
        .find_map(|(pattern, category)| id.contains(pattern).then_some(category));
        if hardware.is_none()
            && !(audio && (controller_name || bridge_name)
                || system && bridge_name
                || bluetooth && controller_name)
        {
            return None;
        }
        if bluetooth {
            Some("Bluetooth pairing")
        } else if audio {
            Some("Audio endpoint")
        } else if system && bridge_name {
            Some("DS5 Bridge system device")
        } else {
            hardware
        }
    }
}

fn is_usb_flag(key: &str) -> bool {
    if key.len() != 12 || !key.is_ascii() {
        return false;
    }
    let key = key.to_ascii_uppercase();
    let (device, revision) = key.split_at(8);
    match device {
        "054C0CE6" | "054C0DF2" => matches!(
            revision,
            "0100" | "0151" | "0152" | "0153" | "0154" | "0155"
        ),
        "054C09CC" => matches!(revision, "0100" | "0102" | "0103"),
        "045E028E" => matches!(revision, "0114" | "0154"),
        "1209DB05" => matches!(revision, "0155" | "0156"),
        "1209DB08" => matches!(revision, "0105" | "0106"),
        _ => false,
    }
}

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn win_result(status: WIN32_ERROR) -> io::Result<()> {
    status
        .ok()
        .map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))
}

fn open_usb_flags() -> io::Result<Option<RegistryKey>> {
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            USB_FLAGS,
            0,
            KEY_READ | KEY_WRITE | REG_SAM_FLAGS(DELETE.0),
            &mut key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    win_result(status)?;
    Ok(Some(RegistryKey(key)))
}

fn list_usb_flags(root: Option<&RegistryKey>) -> io::Result<Vec<String>> {
    let Some(root) = root else {
        return Ok(Vec::new());
    };
    let mut keys = Vec::new();
    for index in 0.. {
        let mut buffer = [0u16; 256];
        let mut count = buffer.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                root.0,
                index,
                PWSTR(buffer.as_mut_ptr()),
                &mut count,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        win_result(status)?;
        let key = String::from_utf16_lossy(&buffer[..count as usize]);
        if is_usb_flag(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

fn system_directory() -> io::Result<PathBuf> {
    let mut buffer = [0; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(std::ffi::OsString::from_wide(&buffer[..len]).into())
}

fn list_pnp_devices(system: &Path) -> io::Result<Vec<PnpDevice>> {
    // Get-PnpDevice supplies the same status values as the maintenance script.
    let output = Command::new(system.join("WindowsPowerShell/v1.0/powershell.exe"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(
            "$ErrorActionPreference = 'Stop'; ",
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; ",
            "$devices = @(Get-PnpDevice | Select-Object InstanceId, FriendlyName, Class, Status); ",
            "ConvertTo-Json -InputObject $devices -Compress"
        ),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim(),
        ));
    }
    let bytes = output
        .stdout
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(&output.stdout);
    Ok(serde_json::from_slice(bytes)?)
}

fn remove_pnp(system: &Path, id: &str, log: &mut impl Write) -> io::Result<()> {
    let output = Command::new(system.join("pnputil.exe"))
        .args(["/remove-device", id])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    write!(
        log,
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )?;
    if !output.status.success() {
        writeln!(log, "WARNING: pnputil failed for: {id}")?;
    }
    Ok(())
}

fn clean(log: &mut impl Write) -> io::Result<bool> {
    if !unsafe { IsUserAnAdmin() }.as_bool() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Administrator privileges are required for emergency repair.",
        ));
    }
    let system = system_directory()?;
    let root = open_usb_flags()?;
    let mut previous = BTreeSet::new();
    for pass in 1..=MAX_PASSES {
        let mut devices: Vec<_> = list_pnp_devices(&system)?
            .into_iter()
            .filter_map(|device| {
                device
                    .category()
                    .map(|category| (category, device.friendly_name, device.instance_id))
            })
            .collect();
        devices.sort_by(|left, right| {
            left.2
                .to_ascii_uppercase()
                .cmp(&right.2.to_ascii_uppercase())
        });
        devices.dedup_by(|left, right| left.2.eq_ignore_ascii_case(&right.2));
        let mut flags = list_usb_flags(root.as_ref())?;
        flags.sort_unstable();
        let targets: BTreeSet<_> = devices
            .iter()
            .map(|(_, _, id)| id.to_ascii_uppercase())
            .chain(
                flags
                    .iter()
                    .map(|key| format!("HKLM\\USBFLAGS\\{}", key.to_ascii_uppercase())),
            )
            .collect();
        if targets.is_empty() {
            let additional = if pass == 1 { "" } else { " additional" };
            writeln!(log, "No{additional} matching DS5_Bridge/DualSense device or USB descriptor cache entries were found.")?;
            return Ok(true);
        }
        if targets == previous {
            writeln!(log, "WARNING: Stopping repeated cleanup because the remaining device list did not change.")?;
            return Ok(false);
        }
        previous = targets;
        let count = previous.len();
        let noun = if count == 1 { "entry" } else { "entries" };
        writeln!(
            log,
            "Cleanup pass {pass}.\nMatched {count} device/cache {noun}.\n\nFull instance IDs:"
        )?;
        devices.sort();
        for (category, _, id) in &devices {
            writeln!(log, "[{category}] {id}")?;
        }
        for key in &flags {
            writeln!(log, "[USB descriptor cache] HKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Control\\UsbFlags\\{key}")?;
        }
        writeln!(log, "\nRemoving matched device/cache entries...")?;
        for (_, _, id) in &devices {
            remove_pnp(&system, id, log)?;
        }
        if let Some(root) = &root {
            for key in flags {
                let name: Vec<u16> = key.encode_utf16().chain([0]).collect();
                let status = unsafe { RegDeleteTreeW(root.0, PCWSTR(name.as_ptr())) };
                if status != ERROR_FILE_NOT_FOUND {
                    win_result(status)?;
                }
            }
        }
        if pass < MAX_PASSES {
            thread::sleep(Duration::from_millis(250));
        }
    }
    writeln!(
        log,
        "WARNING: Stopping repeated cleanup after {MAX_PASSES} pass(es)."
    )?;
    Ok(false)
}

pub fn run(log_path: &Path) -> io::Result<u8> {
    let mut log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(log_path)?;
    writeln!(log, "DS5 Bridge emergency cleanup started.")?;
    let code = match clean(&mut log) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error) => {
            writeln!(log, "ERROR: {error}")?;
            1
        }
    };
    writeln!(log, "DS5 Bridge emergency cleanup exited: {code}")?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repair_matches_only_supported_usb_cache_revisions() {
        assert!(is_usb_flag("054c0ce60155"));
        assert!(is_usb_flag("1209DB080106"));
        assert!(!is_usb_flag("1209DB080107"));
        assert!(!is_usb_flag("1209DB080106-extra"));
    }

    #[test]
    fn repair_excludes_healthy_devices_even_if_the_identity_matches() {
        let mut device = PnpDevice {
            status: Some("OK".into()),
            class: Some("HIDClass".into()),
            friendly_name: None,
            instance_id: "USB\\vid_054c&pid_0df2\\1".into(),
        };
        assert_eq!(device.category(), None);
        device.status = Some("Unknown".into());
        assert_eq!(device.category(), Some("USB/HID bridge stack"));
        device.instance_id = "BTHENUM\\generic".into();
        assert_eq!(device.category(), None);
        device.friendly_name = Some("DualSense Wireless Controller".into());
        assert_eq!(device.category(), Some("Bluetooth pairing"));
    }
}
