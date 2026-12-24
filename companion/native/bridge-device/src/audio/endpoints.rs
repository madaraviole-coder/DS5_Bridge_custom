use crate::windows_device::{
    audio_endpoint_container_id, bridge_container_ids, interface_container_id,
};
use std::collections::HashSet;
use std::ffi::c_void;
use windows::core::{IUnknown_Vtbl, Interface, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, EDataFlow, ERole, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE, DEVICE_STATE_ACTIVE,
    DEVICE_STATE_DISABLED,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

const ALIASES: &[&str] = &[
    "DS5 Bridge",
    "DualSense Edge Wireless Controller",
    "DualSense Wireless Controller",
    "Wireless Controller",
    "Xbox 360 Controller for Windows",
];

pub struct ComApartment;

impl ComApartment {
    pub fn start() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub struct TaskMemory<T>(pub *mut T);

impl<T> Drop for TaskMemory<T> {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

pub(super) unsafe fn take_wide_string(value: PWSTR) -> windows::core::Result<String> {
    if value.0.is_null() {
        return Ok(String::new());
    }
    let value = TaskMemory(value.0);
    unsafe { PWSTR(value.0).to_string() }.map_err(Into::into)
}

pub struct Endpoint {
    pub device: IMMDevice,
    pub id: String,
    pub name: String,
    pub container: Option<GUID>,
}

impl Endpoint {
    fn from_device(device: IMMDevice) -> windows::core::Result<Self> {
        let id = unsafe { take_wide_string(device.GetId()?)? };
        let store = unsafe { device.OpenPropertyStore(STGM_READ)? };
        let property = unsafe { store.GetValue(&PKEY_Device_FriendlyName)? };
        let name = unsafe { take_wide_string(PropVariantToStringAlloc(&property)?)? };
        let container = audio_endpoint_container_id(&id);
        Ok(Self {
            device,
            id,
            name,
            container,
        })
    }
}

pub struct Endpoints {
    pub enumerator: IMMDeviceEnumerator,
    target: Option<GUID>,
    bridge_containers: HashSet<GUID>,
}

impl Endpoints {
    pub fn new(container: Option<&str>, path: Option<&str>) -> windows::core::Result<Self> {
        let target = container
            .and_then(parse_guid)
            .or_else(|| path.and_then(interface_container_id));
        let bridge_containers = target.map_or_else(bridge_container_ids, |id| HashSet::from([id]));
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        Ok(Self {
            enumerator,
            target,
            bridge_containers,
        })
    }

    pub fn devices(
        &self,
        flow: EDataFlow,
        state: DEVICE_STATE,
    ) -> windows::core::Result<Vec<Endpoint>> {
        let devices = unsafe { self.enumerator.EnumAudioEndpoints(flow, state)? };
        let count = unsafe { devices.GetCount()? };
        (0..count)
            .map(|index| unsafe { Endpoint::from_device(devices.Item(index)?) })
            .collect()
    }

    pub fn default_render(&self) -> windows::core::Result<Endpoint> {
        self.default_device(eRender, eMultimedia)
    }

    pub fn named_render(&self, name: &str) -> Result<Endpoint, String> {
        let devices = self
            .devices(eRender, DEVICE_STATE_ACTIVE)
            .map_err(|error| error.message())?;
        let index = devices
            .iter()
            .position(|device| device.name.eq_ignore_ascii_case(name))
            .or_else(|| {
                devices
                    .iter()
                    .position(|device| contains_name(&device.name, name))
            });
        index
            .and_then(|index| devices.into_iter().nth(index))
            .ok_or_else(|| format!("Render endpoint matching '{name}' was not found."))
    }

    fn default_device(&self, flow: EDataFlow, role: ERole) -> windows::core::Result<Endpoint> {
        unsafe { Endpoint::from_device(self.enumerator.GetDefaultAudioEndpoint(flow, role)?) }
    }

    fn matches_container(&self, endpoint: &Endpoint) -> bool {
        endpoint
            .container
            .is_some_and(|container| self.bridge_containers.contains(&container))
    }

    pub fn is_bridge(&self, endpoint: &Endpoint) -> bool {
        self.matches_container(endpoint)
            || (self.target.is_none()
                && ALIASES
                    .iter()
                    .any(|alias| matches_alias(&endpoint.name, alias)))
    }

    pub fn bridge_render(&self, persona: Option<&str>) -> Result<Endpoint, String> {
        let devices = self
            .devices(eRender, DEVICE_STATE_ACTIVE)
            .map_err(|error| error.message())?;
        let aliases = persona_aliases(persona);
        let index = devices
            .iter()
            .position(|device| self.matches_container(device))
            .or_else(|| {
                self.target
                    .is_none()
                    .then(|| {
                        aliases.iter().find_map(|alias| {
                            devices
                                .iter()
                                .position(|device| matches_alias(&device.name, alias))
                        })
                    })
                    .flatten()
            });
        if let Some(index) = index {
            return Ok(devices.into_iter().nth(index).unwrap());
        }
        Err(self.disabled_message(eRender, "render").unwrap_or_else(|| {
            let expected = aliases.join("' or '");
            let available = available_names(&devices);
            let persona = persona.unwrap_or("dualsense");
            format!("Render endpoint matching persona '{persona}' ('{expected}') was not found. Available endpoints: {available}")
        }))
    }

    pub fn microphone(&self, name: Option<&str>) -> Result<Endpoint, String> {
        let devices = self
            .devices(eCapture, DEVICE_STATE_ACTIVE)
            .map_err(|error| error.message())?;
        let preferred = |device: &Endpoint| matches_mic(&device.name);
        let by_container = |device: &Endpoint| self.matches_container(device);
        let mut index = preferred_index(&devices, by_container, preferred);
        if index.is_none() && self.target.is_none() {
            index = ALIASES.iter().find_map(|alias| {
                preferred_index(
                    &devices,
                    |device| contains_name(&device.name, alias),
                    preferred,
                )
            });
        }
        if index.is_none() && self.target.is_some() {
            return Err(self.disabled_message(eCapture, "microphone capture").unwrap_or_else(|| {
                format!("The selected bridge's microphone capture endpoint was not found. Available endpoints: {}", available_names(&devices))
            }));
        }
        if index.is_none() {
            if let Some(name) = name.filter(|name| !name.trim().is_empty()) {
                index = preferred_index(
                    &devices,
                    |device| contains_name(&device.name, name),
                    preferred,
                );
                if index.is_none() {
                    return Err(format!(
                        "Capture endpoint matching '{name}' was not found. Available endpoints: {}",
                        available_names(&devices)
                    ));
                }
            }
        }
        match index {
            Some(index) => Ok(devices.into_iter().nth(index).unwrap()),
            None => self
                .default_device(eCapture, eCommunications)
                .map_err(|error| error.message()),
        }
    }

    fn disabled_message(&self, flow: EDataFlow, role: &str) -> Option<String> {
        let device = self
            .devices(flow, DEVICE_STATE_DISABLED)
            .ok()?
            .into_iter()
            .find(|device| self.matches_container(device))?;
        Some(format!(
            "The bridge's {role} endpoint '{}' is disabled in Windows Sound settings.",
            device.name
        ))
    }

    pub fn set_default_render(&self, persona: Option<&str>) -> Result<Endpoint, String> {
        let device = self.bridge_render(persona)?;
        let policy: PolicyConfig =
            unsafe { CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) }
                .map_err(|error| error.message())?;
        let id: Vec<u16> = device.id.encode_utf16().chain(std::iter::once(0)).collect();
        for role in [eConsole, eMultimedia] {
            // Same Windows IPolicyConfig ABI used by the legacy helper.
            let call = Interface::vtable(&policy).set_default_endpoint;
            unsafe { call(Interface::as_raw(&policy), PCWSTR(id.as_ptr()), role).ok() }
                .map_err(|error| error.message())?;
        }
        Ok(device)
    }
}

fn preferred_index(
    devices: &[Endpoint],
    matches_group: impl Fn(&Endpoint) -> bool,
    preferred: impl Fn(&Endpoint) -> bool,
) -> Option<usize> {
    devices
        .iter()
        .position(|device| matches_group(device) && preferred(device))
        .or_else(|| devices.iter().position(matches_group))
}

fn persona_aliases(persona: Option<&str>) -> &'static [&'static str] {
    match persona
        .filter(|persona| !persona.trim().is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("dualsense-edge") => &["DualSense Edge Wireless Controller"],
        Some("ds4") => &["Wireless Controller"],
        Some("xbox") => &["Xbox 360 Controller for Windows"],
        Some(_) => &["DualSense Wireless Controller", "DS5 Bridge"],
        None => &[
            "DualSense Wireless Controller",
            "DS5 Bridge",
            "DualSense Edge Wireless Controller",
            "Wireless Controller",
            "Xbox 360 Controller for Windows",
        ],
    }
}

pub fn contains_name(value: &str, name: &str) -> bool {
    value.to_lowercase().contains(&name.to_lowercase())
}

fn matches_alias(value: &str, name: &str) -> bool {
    contains_name(value, name)
        && (name != "Wireless Controller" || !contains_name(value, "DualSense Wireless Controller"))
}

fn matches_mic(name: &str) -> bool {
    contains_name(name, "microphone") || contains_name(name, "headset")
}

fn available_names(devices: &[Endpoint]) -> String {
    devices
        .iter()
        .map(|device| format!("'{}'", device.name))
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_guid(value: &str) -> Option<GUID> {
    let parts: String = value
        .trim()
        .trim_matches(['{', '}'])
        .chars()
        .filter(|c| *c != '-')
        .collect();
    if parts.len() != 32 || !parts.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(&parts, 16).ok().map(GUID::from_u128)
}

const POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

windows::core::imp::define_interface!(
    PolicyConfig,
    PolicyConfigVtbl,
    0xf8679f50_850a_41cf_9c72_430f290290c8
);

#[repr(C)]
pub struct PolicyConfigVtbl {
    base: IUnknown_Vtbl,
    // IPolicyConfig methods up to SetDefaultEndpoint, which is the only one we call.
    unused_methods: [unsafe extern "system" fn(); 10],
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_persona_aliases_and_container_ids() {
        assert!(!matches_alias(
            "Speakers (DualSense Wireless Controller)",
            persona_aliases(Some("ds4"))[0]
        ));
        assert!(matches_alias(
            "Speakers (Wireless Controller)",
            persona_aliases(Some("ds4"))[0]
        ));
        assert_eq!(
            parse_guid("{870af99c-171d-4f9e-af0d-e63df40c2bc9}"),
            Some(POLICY_CONFIG_CLIENT)
        );
    }
}
