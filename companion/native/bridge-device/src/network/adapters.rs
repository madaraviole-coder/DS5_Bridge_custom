use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::{ptr, slice};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDevicePropertyW, SetupDiOpenDevRegKey, DICS_FLAG_GLOBAL, DIREG_DRV, HDEVINFO,
    SETUP_DI_GET_CLASS_DEVS_FLAGS, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_DriverProvider, DEVPKEY_Device_DriverVersion,
    DEVPKEY_Device_EnumeratorName, DEVPKEY_Device_FriendlyName, DEVPKEY_Device_HardwareIds,
    DEVPKEY_Device_InLocalMachineContainer, DEVPKEY_Device_IsPresent, DEVPROPKEY, DEVPROPTYPE,
    DEVPROP_TYPE_BOOLEAN, DEVPROP_TYPE_STRING, DEVPROP_TYPE_STRING_LIST,
};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, GetIpForwardTable2, GetIpInterfaceTable, IF_TYPE_ETHERNET_CSMACD,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};
use windows::Win32::System::Registry::{
    RegCloseKey, RegGetValueW, HKEY, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_ROUTINE_FLAGS, REG_SZ,
    REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_ANY,
};

pub struct Adapter {
    pub guid: String,
    pub name: String,
    pub mac: [u8; 6],
    pub index: u32,
    pub description: String,
    status: i32,
}

impl Adapter {
    pub fn status(&self) -> &'static str {
        match self.status {
            1 => "Up",
            3 => "Testing",
            5 => "Dormant",
            6 => "Not Present",
            2 | 7 => "Disconnected",
            _ => "Unknown",
        }
    }
}

struct Mib<T>(*mut T);

impl<T> Drop for Mib<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { FreeMibTable(self.0.cast()) };
        }
    }
}

pub fn list() -> windows::core::Result<Vec<Adapter>> {
    let mut table = Mib(ptr::null_mut());
    unsafe { GetIfTable2(&mut table.0).ok()? };
    if table.0.is_null() || unsafe { (*table.0).NumEntries } > 4096 {
        return Err(windows::core::Error::from_win32());
    }
    let rows = unsafe {
        slice::from_raw_parts(
            ptr::addr_of!((*table.0).Table).cast(),
            (*table.0).NumEntries as usize,
        )
    };
    Ok(rows
        .iter()
        .filter_map(
            |row: &windows::Win32::NetworkManagement::IpHelper::MIB_IF_ROW2| {
                if row.Type != IF_TYPE_ETHERNET_CSMACD
                    || row.InterfaceAndOperStatusFlags._bitfield & 3 != 1
                    || row.PhysicalAddressLength != 6
                {
                    return None;
                }
                Some(Adapter {
                    guid: format!("{{{:?}}}", row.InterfaceGuid).to_ascii_uppercase(),
                    name: wide_string(&row.Alias).unwrap_or_default(),
                    mac: row.PhysicalAddress[..6].try_into().ok()?,
                    index: row.InterfaceIndex,
                    description: wide_string(&row.Description).unwrap_or_default(),
                    status: row.OperStatus.0,
                })
            },
        )
        .collect())
}

pub fn best_routes() -> windows::core::Result<HashSet<u32>> {
    let mut interfaces = Mib(ptr::null_mut());
    let mut routes = Mib(ptr::null_mut());
    unsafe {
        GetIpInterfaceTable(AF_UNSPEC, &mut interfaces.0).ok()?;
        GetIpForwardTable2(AF_UNSPEC, &mut routes.0).ok()?;
        if interfaces.0.is_null()
            || routes.0.is_null()
            || (*interfaces.0).NumEntries > 65536
            || (*routes.0).NumEntries > 65536
        {
            return Err(windows::core::Error::from_win32());
        }
        let interfaces = slice::from_raw_parts::<
            windows::Win32::NetworkManagement::IpHelper::MIB_IPINTERFACE_ROW,
        >(
            ptr::addr_of!((*interfaces.0).Table).cast(),
            (*interfaces.0).NumEntries as usize,
        );
        let metrics: HashMap<_, _> = interfaces
            .iter()
            .filter(|row| row.Connected.as_bool())
            .map(|row| ((row.Family.0, row.InterfaceIndex), u64::from(row.Metric)))
            .collect();
        let routes = slice::from_raw_parts::<
            windows::Win32::NetworkManagement::IpHelper::MIB_IPFORWARD_ROW2,
        >(
            ptr::addr_of!((*routes.0).Table).cast(),
            (*routes.0).NumEntries as usize,
        );
        let candidates = routes.iter().filter_map(|row| {
            let family = row.DestinationPrefix.Prefix.si_family;
            if row.DestinationPrefix.PrefixLength != 0 || (family != AF_INET && family != AF_INET6)
            {
                return None;
            }
            let metric = u64::from(row.Metric) + metrics.get(&(family.0, row.InterfaceIndex))?;
            Some(((family != AF_INET, metric), row.InterfaceIndex))
        });
        let best = candidates.clone().map(|(cost, _)| cost).min();
        Ok(candidates
            .filter_map(|(cost, index)| (Some(cost) == best).then_some(index))
            .collect())
    }
}

#[derive(Default)]
pub struct Device {
    pub enumerator: Option<String>,
    pub internal: Option<bool>,
    pub provider: Option<String>,
    pub driver_version: Option<String>,
    pub friendly_name: Option<String>,
    pub description: Option<String>,
    pub hardware_ids: Vec<String>,
    pub twins: usize,
    pub magic: &'static str,
    pub shutdown: &'static str,
    pub standby: &'static str,
    pub efficient: &'static str,
}

struct DeviceSet(HDEVINFO);

impl Drop for DeviceSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

struct DriverKey(HKEY);

impl Drop for DriverKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

pub fn devices(ids: HashSet<String>) -> HashMap<String, Device> {
    if ids.is_empty() {
        return HashMap::new();
    }
    let class = GUID::from_u128(0x4d36e972_e325_11ce_bfc1_08002be10318);
    let Ok(set) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&class),
            PCWSTR::null(),
            None,
            SETUP_DI_GET_CLASS_DEVS_FLAGS(0),
        )
    }) else {
        return HashMap::new();
    };
    let set = DeviceSet(set);
    let mut result = HashMap::new();
    let mut present = HashMap::<String, usize>::new();
    for index in 0..4096 {
        let mut info = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut info) }.is_err() {
            break;
        }
        let properties = Properties {
            set: set.0,
            info: &info,
        };
        let hardware_ids = properties.list(&DEVPKEY_Device_HardwareIds);
        if let Some(id) = hardware_ids
            .first()
            .filter(|_| properties.flag(&DEVPKEY_Device_IsPresent) == Some(true))
        {
            *present.entry(id.to_ascii_uppercase()).or_default() += 1;
        }
        let Ok(key) = (unsafe {
            SetupDiOpenDevRegKey(set.0, &info, DICS_FLAG_GLOBAL.0, 0, DIREG_DRV, KEY_READ.0)
        }) else {
            continue;
        };
        let key = DriverKey(key);
        let Some(id) = registry(key.0, None, "NetCfgInstanceId", REG_ROUTINE_FLAGS(0))
            .ok()
            .flatten()
            .and_then(|(_, value)| decode_utf16(&value))
            .map(|id| id.trim().to_ascii_uppercase())
            .filter(|id| ids.contains(id) && !result.contains_key(id))
        else {
            continue;
        };
        result.insert(
            id,
            Device {
                enumerator: properties.text(&DEVPKEY_Device_EnumeratorName),
                internal: properties.flag(&DEVPKEY_Device_InLocalMachineContainer),
                provider: properties.text(&DEVPKEY_Device_DriverProvider),
                driver_version: properties.text(&DEVPKEY_Device_DriverVersion),
                friendly_name: properties.text(&DEVPKEY_Device_FriendlyName),
                description: properties.text(&DEVPKEY_Device_DeviceDesc),
                hardware_ids,
                twins: 0,
                magic: keyword(key.0, "*WakeOnMagicPacket"),
                shutdown: keyword(key.0, "S5WakeOnLan"),
                standby: keyword(key.0, "*ModernStandbyWoLMagicPacket"),
                efficient: keyword(key.0, "*EEE"),
            },
        );
    }
    for device in result.values_mut() {
        device.twins = device
            .hardware_ids
            .first()
            .and_then(|id| present.get(&id.to_ascii_uppercase()))
            .copied()
            .unwrap_or(0);
    }
    result
}

struct Properties<'a> {
    set: HDEVINFO,
    info: &'a SP_DEVINFO_DATA,
}

impl Properties<'_> {
    fn read(&self, key: &DEVPROPKEY, kind: DEVPROPTYPE) -> Option<Vec<u8>> {
        let mut data = vec![0; 4096];
        let mut actual = DEVPROPTYPE(0);
        let mut len = 0;
        unsafe {
            SetupDiGetDevicePropertyW(
                self.set,
                self.info,
                key,
                &mut actual,
                Some(&mut data),
                Some(&mut len),
                0,
            )
            .ok()?
        };
        data.truncate(len as usize);
        (kind == actual).then_some(data)
    }

    fn text(&self, key: &DEVPROPKEY) -> Option<String> {
        decode_utf16(&self.read(key, DEVPROP_TYPE_STRING)?).filter(|text| !text.is_empty())
    }

    fn flag(&self, key: &DEVPROPKEY) -> Option<bool> {
        let bytes = self.read(key, DEVPROP_TYPE_BOOLEAN)?;
        (bytes.len() == 1).then(|| bytes[0] != 0)
    }

    fn list(&self, key: &DEVPROPKEY) -> Vec<String> {
        self.read(key, DEVPROP_TYPE_STRING_LIST)
            .map_or_else(Vec::new, |data| {
                let words: Vec<_> = data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect();
                multi_string(&words)
            })
    }
}

fn keyword(key: HKEY, name: &str) -> &'static str {
    let read = registry(key, None, name, REG_ROUTINE_FLAGS(0)).and_then(|stored| match stored {
        Some(value) => Ok(Some(value)),
        None => registry(
            key,
            Some(&format!(r"Ndi\Params\{name}")),
            "default",
            REG_ROUTINE_FLAGS(0),
        ),
    });
    match read {
        Ok(Some((kind, data))) => match number(kind, &data) {
            Some(1) => "on",
            Some(0) => "off",
            _ => "unknown",
        },
        Ok(None) => "not-exposed",
        Err(_) => "unknown",
    }
}

pub fn number(kind: REG_VALUE_TYPE, data: &[u8]) -> Option<u32> {
    match kind {
        REG_DWORD => Some(u32::from_le_bytes(data.try_into().ok()?)),
        REG_SZ | REG_EXPAND_SZ => decode_utf16(data)?.trim().parse().ok(),
        _ => None,
    }
}

pub fn registry(
    key: HKEY,
    subkey: Option<&str>,
    name: &str,
    extra: REG_ROUTINE_FLAGS,
) -> windows::core::Result<Option<(REG_VALUE_TYPE, Vec<u8>)>> {
    let subkey = subkey.map(wide_path);
    let subkey = subkey
        .as_ref()
        .map_or(PCWSTR::null(), |path| PCWSTR(path.as_ptr()));
    let name = wide_path(name);
    let mut data = vec![0; 4096];
    let mut length = data.len() as u32;
    let mut kind = REG_VALUE_TYPE(0);
    let status = unsafe {
        RegGetValueW(
            key,
            subkey,
            PCWSTR(name.as_ptr()),
            RRF_RT_ANY | RRF_NOEXPAND | extra,
            Some(&mut kind),
            Some(data.as_mut_ptr().cast()),
            Some(&mut length),
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
        ERROR_SUCCESS => {
            data.truncate(length as usize);
            Ok(Some((kind, data)))
        }
        other => {
            other.ok()?;
            Ok(None)
        }
    }
}

pub fn multi_string(words: &[u16]) -> Vec<String> {
    words
        .split(|word| *word == 0)
        .take_while(|part| !part.is_empty())
        .filter_map(|part| String::from_utf16(part).ok())
        .collect()
}

fn decode_utf16(data: &[u8]) -> Option<String> {
    let (pairs, remainder) = data.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let words: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
    wide_string(&words)
}

fn wide_string(words: &[u16]) -> Option<String> {
    let end = words
        .iter()
        .position(|word| *word == 0)
        .unwrap_or(words.len());
    String::from_utf16(&words[..end]).ok()
}

pub fn wide_path(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
