use super::{adapters, take, worker};
use crate::transport::write_line;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, Write};
use std::mem::size_of;
use std::slice;
use std::time::{Duration, Instant};
use windows::core::{w, HRESULT};
use windows::Win32::Foundation::{
    GetLastError, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, FILETIME,
    SYSTEMTIME,
};
use windows::Win32::System::EventLog::{
    EvtClose, EvtCreateRenderContext, EvtNext, EvtQuery, EvtQueryChannelPath,
    EvtQueryReverseDirection, EvtRender, EvtRenderContextValues, EvtRenderEventValues,
    EvtVarTypeFileTime, EvtVarTypeHexInt32, EvtVarTypeString, EvtVarTypeUInt16, EvtVarTypeUInt32,
    EVT_HANDLE, EVT_VARIANT, EVT_VARIANT_TYPE,
};
use windows::Win32::System::Power::{
    DevicePowerClose, DevicePowerEnumDevices, DevicePowerOpen, GetPwrCapabilities,
    DEVICEPOWER_FILTER_DEVICES_PRESENT, DEVICEPOWER_FILTER_WAKEENABLED, DEVICEPOWER_HARDWAREID,
    SYSTEM_POWER_CAPABILITIES,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, REG_DWORD, RRF_SUBKEY_WOW6464KEY};
use windows::Win32::System::Time::FileTimeToSystemTime;

pub fn print_readiness(output: &mut impl Write, args: Vec<String>) -> io::Result<u8> {
    let mac = args
        .windows(2)
        .find(|pair| pair[0].eq_ignore_ascii_case("--target-mac"))
        .and_then(|pair| parse_mac(&pair[1]));
    let Some(mac) = mac else {
        eprintln!("The --wake-on-lan-readiness option requires --target-mac AA-BB-CC-DD-EE-FF.");
        return Ok(2);
    };
    write_line(output, &readiness(mac))?;
    Ok(0)
}

fn parse_mac(value: &str) -> Option<[u8; 6]> {
    let value = value.trim();
    let delim = if value.contains(':') { ':' } else { '-' };
    let bytes: Vec<_> = value
        .split(delim)
        .map(|byte| {
            (byte.len() == 2 && byte.bytes().all(|digit| digit.is_ascii_hexdigit()))
                .then(|| u8::from_str_radix(byte, 16).ok())
                .flatten()
        })
        .collect::<Option<_>>()?;
    bytes.try_into().ok()
}

fn readiness(mac: [u8; 6]) -> Value {
    let deadline = Instant::now() + Duration::from_millis(2800);
    let power_read = worker(capabilities);
    let fast_read = worker(hiberboot_settings);
    let routes_read = worker(adapters::best_routes);
    let armed_read = worker(armed_ids);
    let boot_read = worker(|| event(true, 2700));
    let wake_read = worker(|| event(false, 2700));
    let adapter_read = worker(move || {
        adapters::list().map(|list| {
            let valid = mac[0] & 1 == 0 && mac != [0; 6];
            list.into_iter()
                .find(|row| valid && row.mac == mac)
                .map(|row| {
                    let guid = row.guid.clone();
                    let device = worker(move || {
                        adapters::devices(HashSet::from([guid.clone()])).remove(&guid)
                    });
                    (row, device)
                })
        })
    });
    let adapter_result = take(adapter_read, deadline).and_then(Result::ok);
    let adapter_status = match &adapter_result {
        Some(Some(_)) => "present",
        Some(None) => "absent",
        None => "unknown",
    };
    let (adapter, device) = match adapter_result.flatten() {
        Some((adapter, device)) => (Some(adapter), take(device, deadline).flatten()),
        None => (None, None),
    };
    let caps = take(power_read, deadline).flatten();
    let fast = take(fast_read, deadline).flatten();
    let routes = take(routes_read, deadline).and_then(Result::ok);
    let armed = take(armed_read, deadline).flatten();
    let wake = take(wake_read, deadline).flatten();
    let boot = take(boot_read, deadline).flatten().flatten();
    let names = [
        adapter.as_ref().map(|row| row.description.as_str()),
        device
            .as_ref()
            .and_then(|device| device.friendly_name.as_deref()),
        device
            .as_ref()
            .and_then(|device| device.description.as_deref()),
    ];
    let source = wake_source(wake.as_ref().map(Option::as_ref), names);
    let adapter = adapter.map(|row| {
        let dev = device.as_ref();
        json!({
            "connected": row.status() == "Up",
            "bus": bus(dev.and_then(|device| device.enumerator.as_deref())),
            "internal": dev.and_then(|device| device.internal),
            "defaultRoute": routes.as_ref().map(|routes| routes.contains(&row.index)),
            "magicPacket": dev.map_or("unknown", |device| device.magic),
            "shutdownWake": dev.map_or("unknown", |device| device.shutdown),
            "modernStandbyMagicPacket": dev.map_or("unknown", |device| device.standby),
            "energyEfficientEthernet": dev.map_or("unknown", |device| device.efficient),
            "windowsWakeArmed": dev.zip(armed.as_ref()).and_then(|(device, armed)| wake_armed(device, armed)),
            "driverProvider": dev.and_then(|device| device.provider.as_deref()),
            "driverVersion": dev.and_then(|device| device.driver_version.as_deref()),
        })
    });
    json!({
        "version": 1,
        "power": {
            "modernStandby": caps.map(|power| power.AoAc.as_bool()),
            "sleepS3": caps.map(|power| power.SystemS3.as_bool()),
            "hibernate": caps.map(|power| power.SystemS4.as_bool() && power.HiberFilePresent.as_bool()),
            "fastStartup": caps.zip(fast).map_or("unknown", |(power, enabled)| {
                if power.HiberFilePresent.as_bool() && power.Hiberboot.as_bool() && enabled { "on" } else { "off" }
            }),
        },
        "adapterStatus": adapter_status,
        "adapter": adapter,
        "lastWake": {
            "source": source,
            "bootType": match boot.as_ref().map(|event| event.code) { Some(0) => "full", Some(1) => "fast-startup", Some(2) => "hibernate-resume", _ => "unknown" },
            "at": wake.flatten().and_then(|event| iso_date(event.filetime)),
            "bootAt": boot.and_then(|event| iso_date(event.filetime)),
        }
    })
}

fn bus(value: Option<&str>) -> &'static str {
    match value
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "" => "unknown",
        "PCI" => "pci",
        "USB" => "usb",
        _ => "other",
    }
}

fn wake_armed(device: &adapters::Device, armed: &[Vec<String>]) -> Option<bool> {
    let id = device.hardware_ids.first().filter(|id| !id.is_empty())?;
    let count = armed
        .iter()
        .filter(|list| {
            list.first()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(id))
        })
        .count();
    if count == 0 {
        Some(false)
    } else if device.twins <= 1 || count >= device.twins {
        Some(true)
    } else {
        None
    }
}

fn capabilities() -> Option<SYSTEM_POWER_CAPABILITIES> {
    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    unsafe { GetPwrCapabilities(&mut caps) }
        .as_bool()
        .then_some(caps)
}

fn hiberboot_settings() -> Option<bool> {
    let read = |path| match adapters::registry(
        HKEY_LOCAL_MACHINE,
        Some(path),
        "HiberbootEnabled",
        RRF_SUBKEY_WOW6464KEY,
    )
    .ok()?
    {
        None => Some(false),
        Some((REG_DWORD, bytes)) => match adapters::number(REG_DWORD, &bytes)? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        _ => None,
    };
    let preference = read(r"SYSTEM\CurrentControlSet\Control\Session Manager\Power")?;
    let policy = read(r"SOFTWARE\Policies\Microsoft\Windows\System")?;
    Some(preference || policy)
}

struct PowerRead;

impl Drop for PowerRead {
    fn drop(&mut self) {
        unsafe {
            let _ = DevicePowerClose();
        }
    }
}

fn armed_ids() -> Option<Vec<Vec<String>>> {
    if !unsafe { DevicePowerOpen(0) }.as_bool() {
        return None;
    }
    let _power = PowerRead;
    let mut devices = Vec::new();
    let mut buffer = vec![0u16; 2048];
    let flags = DEVICEPOWER_FILTER_DEVICES_PRESENT
        | DEVICEPOWER_FILTER_WAKEENABLED
        | DEVICEPOWER_HARDWAREID;
    let mut index = 0;
    for _ in 0..4096 {
        let mut bytes = (buffer.len() * 2) as u32;
        if unsafe {
            DevicePowerEnumDevices(
                index,
                flags,
                0,
                Some(buffer.as_mut_ptr().cast()),
                &mut bytes,
            )
        }
        .as_bool()
        {
            devices.push(adapters::multi_string(&buffer));
            buffer.fill(0);
            index += 1;
            continue;
        }
        match unsafe { GetLastError() } {
            ERROR_NO_MORE_ITEMS => return Some(devices),
            ERROR_INSUFFICIENT_BUFFER | ERROR_MORE_DATA
                if bytes as usize > buffer.len() * 2 && bytes <= 256 * 1024 =>
            {
                buffer = vec![0; (bytes as usize).div_ceil(2)];
            }
            _ => return None,
        }
    }
    None
}

struct EventHandle(EVT_HANDLE);

impl Drop for EventHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = EvtClose(self.0);
        }
    }
}

struct Event {
    filetime: u64,
    code: u32,
    text: String,
}

fn event(boot: bool, timeout: u32) -> Option<Option<Event>> {
    let (query, code_field) = if boot {
        (
            w!("*[System[Provider[@Name='Microsoft-Windows-Kernel-Boot'] and EventID=27]]"),
            w!("Event/EventData/Data[@Name='BootType']"),
        )
    } else {
        (
            w!("*[System[Provider[@Name='Microsoft-Windows-Power-Troubleshooter'] and EventID=1]]"),
            w!("Event/EventData/Data[@Name='WakeSourceType']"),
        )
    };
    let fields = [
        w!("Event/System/TimeCreated/@SystemTime"),
        code_field,
        w!("Event/EventData/Data[@Name='WakeSourceText']"),
    ];
    let fields = &fields[..if boot { 2 } else { 3 }];
    unsafe {
        let results = EventHandle(
            EvtQuery(
                EVT_HANDLE(0),
                w!("System"),
                query,
                EvtQueryChannelPath.0 | EvtQueryReverseDirection.0,
            )
            .ok()?,
        );
        let mut raw = [0];
        let mut returned = 0;
        match EvtNext(results.0, &mut raw, timeout, 0, &mut returned) {
            Ok(()) if returned == 1 && raw[0] != 0 => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0) => {
                return Some(None)
            }
            _ => return None,
        }
        let handle = EventHandle(EVT_HANDLE(raw[0]));
        let context =
            EventHandle(EvtCreateRenderContext(Some(fields), EvtRenderContextValues.0).ok()?);
        let (mut used, mut count) = (0, 0);
        let _ = EvtRender(
            context.0,
            handle.0,
            EvtRenderEventValues.0,
            0,
            None,
            &mut used,
            &mut count,
        );
        if (used as usize) < fields.len() * size_of::<EVT_VARIANT>() || used > 64 * 1024 {
            return None;
        }
        let mut buffer = vec![0u64; (used as usize).div_ceil(8)];
        EvtRender(
            context.0,
            handle.0,
            EvtRenderEventValues.0,
            used,
            Some(buffer.as_mut_ptr().cast()),
            &mut used,
            &mut count,
        )
        .ok()?;
        if count as usize != fields.len() {
            return None;
        }
        let values = slice::from_raw_parts::<EVT_VARIANT>(buffer.as_ptr().cast(), count as usize);
        if EVT_VARIANT_TYPE(values[0].Type as i32) != EvtVarTypeFileTime {
            return None;
        }
        let filetime = values[0].Anonymous.FileTimeVal;
        let code = match EVT_VARIANT_TYPE(values[1].Type as i32) {
            kind if kind == EvtVarTypeUInt16 => u32::from(values[1].Anonymous.UInt16Val),
            kind if kind == EvtVarTypeUInt32 || kind == EvtVarTypeHexInt32 => {
                values[1].Anonymous.UInt32Val
            }
            _ => return None,
        };
        let text = if !boot && EVT_VARIANT_TYPE(values[2].Type as i32) == EvtVarTypeString {
            let text = values[2].Anonymous.StringVal;
            if text.0.is_null() {
                String::new()
            } else {
                text.to_string().unwrap_or_default()
            }
        } else {
            String::new()
        };
        Some(Some(Event {
            filetime,
            code,
            text,
        }))
    }
}

fn wake_source(wake: Option<Option<&Event>>, names: [Option<&str>; 3]) -> &'static str {
    let wake = match wake {
        Some(Some(wake)) => wake,
        Some(None) => return "none",
        None => return "unknown",
    };
    match wake.code {
        0 => "unknown",
        1 => "power-button",
        5 => {
            let text = wake.text.trim();
            if !text.is_empty()
                && names
                    .into_iter()
                    .flatten()
                    .any(|name| name.trim().to_lowercase() == text.to_lowercase())
            {
                "network-adapter"
            } else if text.to_ascii_uppercase().contains("USB") {
                "usb"
            } else {
                "other"
            }
        }
        _ => "other",
    }
}

fn iso_date(timestamp: u64) -> Option<String> {
    if timestamp < 116_444_736_000_000_000 {
        return None;
    }
    let filetime = FILETIME {
        dwLowDateTime: timestamp as u32,
        dwHighDateTime: (timestamp >> 32) as u32,
    };
    let mut date = SYSTEMTIME::default();
    unsafe { FileTimeToSystemTime(&filetime, &mut date).ok()? };
    if date.wYear > 9999 {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        date.wYear,
        date.wMonth,
        date.wDay,
        date.wHour,
        date.wMinute,
        date.wSecond,
        date.wMilliseconds
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_missing_readiness_evidence_and_preferred_wake_source() {
        assert_eq!(wake_source(None, [None; 3]), "unknown");
        assert_eq!(wake_source(Some(None), [None; 3]), "none");
        let event = Event {
            filetime: 116_444_736_000_000_000,
            code: 5,
            text: "USB Ethernet Adapter".to_owned(),
        };
        assert_eq!(
            wake_source(
                Some(Some(&event)),
                [Some("usb ethernet adapter"), None, None]
            ),
            "network-adapter"
        );
        assert_eq!(wake_source(Some(Some(&event)), [None; 3]), "usb");
        assert_eq!(
            iso_date(event.filetime).as_deref(),
            Some("1970-01-01T00:00:00.000Z")
        );
        assert_eq!(
            parse_mac("aa:bb:cc:dd:ee:ff"),
            Some([0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff])
        );
        assert_eq!(parse_mac("aa-bb:cc:dd:ee:ff"), None);
    }
}
