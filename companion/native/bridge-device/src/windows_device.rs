use crate::transport::{BridgeTransport, Report, REPORT_BYTES};
use serde::Serialize;
use std::collections::HashSet;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
    CM_Get_Device_Interface_PropertyW, CM_Get_Parent, CM_Locate_DevNodeW,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_LOCATE_DEVNODE_PHANTOM, CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetManufacturerString,
    HidD_GetPreparsedData, HidD_GetProductString, HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS,
    HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_BusReportedDeviceDesc, DEVPKEY_Device_ContainerId, DEVPKEY_Device_InstanceId,
    DEVPKEY_Device_Manufacturer, DEVPROPKEY, DEVPROPTYPE, DEVPROP_TYPE_GUID, DEVPROP_TYPE_STRING,
};
use windows::Win32::Devices::Usb::{
    UsbdPipeTypeBulk, WinUsb_ControlTransfer, WinUsb_Free, WinUsb_Initialize,
    WinUsb_QueryInterfaceSettings, WinUsb_QueryPipe, WinUsb_SetPipePolicy, WinUsb_WritePipe,
    PIPE_TRANSFER_TIMEOUT, WINUSB_INTERFACE_HANDLE, WINUSB_PIPE_INFORMATION, WINUSB_SETUP_PACKET,
};
use windows::Win32::Foundation::{BOOLEAN, ERROR_SEM_TIMEOUT, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::CancelIoEx;

const BRIDGE_GUIDS: [GUID; 2] = [
    GUID::from_u128(0xe4c8b2a9_87f5_4c4c_9e52_2b4c1b8b4f62),
    GUID::from_u128(0xd5b7c5f4_8a68_4a86_9e31_1e5fa7b1d5b0),
];
const NULL_CONTAINER: GUID = GUID::from_u128(0x00000000_0000_0000_ffff_ffffffffffff);
const BULK_TIMEOUT_MS: u32 = 35;

struct WinUsbHandle(WINUSB_INTERFACE_HANDLE);

impl Drop for WinUsbHandle {
    fn drop(&mut self) {
        // The handle was initialized by WinUsb_Initialize and has one owner.
        let _ = unsafe { WinUsb_Free(self.0) };
    }
}

pub struct WinUsbTransport {
    interface: WinUsbHandle,
    device: OwnedHandle,
    path: String,
    interface_number: u16,
    out_pipe_id: u8,
}

impl WinUsbTransport {
    pub fn open(selected_path: Option<&str>) -> Result<Self, String> {
        let mut last_error = None;
        for path in bridge_paths() {
            let Some(interface_number) = hex_marker(&path, "mi_", 2) else {
                continue;
            };
            if selected_path.is_some_and(|selected| !path.eq_ignore_ascii_case(selected)) {
                continue;
            }
            match Self::open_path(path, interface_number) {
                Ok(transport) => return Ok(transport),
                Err(error) => last_error = Some(error),
            }
        }
        Err(match last_error {
            Some(error) => {
                format!("IOException: DS5 Bridge WinUSB interface could not be opened: {error}")
            }
            None => "IOException: DS5 Bridge WinUSB interface was not found.".to_owned(),
        })
    }

    fn open_path(path: String, interface_number: u16) -> Result<Self, String> {
        let device = open_device(
            &path,
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
        )
        .map_err(|error| error.message())?;
        let mut interface = WINUSB_INTERFACE_HANDLE::default();
        // The file stays open until after WinUsb_Free.
        unsafe { WinUsb_Initialize(HANDLE(device.as_raw_handle()), &mut interface) }
            .map_err(|error| error.message())?;
        let interface = WinUsbHandle(interface);
        let out_pipe_id = bulk_out_pipe(interface.0)
            .ok_or("WinUSB bridge interface does not expose a bulk OUT pipe.")?;
        unsafe {
            let _ = WinUsb_SetPipePolicy(
                interface.0,
                out_pipe_id,
                PIPE_TRANSFER_TIMEOUT,
                size_of::<u32>() as u32,
                (&BULK_TIMEOUT_MS as *const u32).cast(),
            );
        }
        Ok(Self {
            interface,
            device,
            path,
            interface_number,
            out_pipe_id,
        })
    }

    fn control_transfer(
        &self,
        request_type: u8,
        request: u8,
        id: u8,
        report: &mut Report,
    ) -> windows::core::Result<usize> {
        let setup = WINUSB_SETUP_PACKET {
            RequestType: request_type,
            Request: request,
            Value: id.into(),
            Index: self.interface_number,
            Length: REPORT_BYTES as u16,
        };
        let mut transferred = 0;
        unsafe {
            WinUsb_ControlTransfer(
                self.interface.0,
                setup,
                Some(report),
                Some(&mut transferred),
                None,
            )?;
        }
        Ok(transferred as usize)
    }

    fn bulk_write(&self, report: &Report) -> windows::core::Result<u32> {
        let mut transferred = 0;
        unsafe {
            WinUsb_WritePipe(
                self.interface.0,
                self.out_pipe_id,
                report,
                Some(&mut transferred),
                None,
            )?;
        }
        Ok(transferred)
    }
}

impl BridgeTransport for WinUsbTransport {
    fn path(&self) -> &str {
        &self.path
    }

    fn get_report(&mut self, id: u8) -> Result<Vec<u8>, String> {
        let mut report = [0; REPORT_BYTES];
        let transferred = self
            .control_transfer(0xc1, 0x31, id, &mut report)
            .map_err(|error| {
                format!(
                    "IOException: WinUSB bridge GET_REPORT failed: {}",
                    error.message()
                )
            })?;
        report
            .get(..transferred)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| {
                format!("IOException: WinUSB bridge returned {transferred} report bytes.")
            })
    }

    fn set_report(&mut self, mut report: Report) -> Result<(), String> {
        self.control_transfer(0x41, 0x32, report[0], &mut report)
            .map(|_| ())
            .map_err(|error| {
                format!(
                    "IOException: WinUSB bridge SET_REPORT failed: {}",
                    error.message()
                )
            })
    }

    fn write_report(&mut self, report: Report) -> Result<(), String> {
        let first = self.bulk_write(&report);
        let result = match first {
            Err(error) if error.code() == HRESULT::from_win32(ERROR_SEM_TIMEOUT.0) => {
                self.bulk_write(&report)
            }
            other => other,
        };
        let transferred = result.map_err(|error| {
            format!(
                "IOException: WinUSB bridge write failed: {}",
                error.message()
            )
        })?;
        if transferred != REPORT_BYTES as u32 {
            return Err(format!(
                "IOException: WinUSB bridge write was short: {transferred}/{REPORT_BYTES} bytes."
            ));
        }
        Ok(())
    }
}

impl Drop for WinUsbTransport {
    fn drop(&mut self) {
        let _ = unsafe { CancelIoEx(HANDLE(self.device.as_raw_handle()), None) };
    }
}

fn bulk_out_pipe(interface: WINUSB_INTERFACE_HANDLE) -> Option<u8> {
    let mut descriptor = Default::default();
    unsafe { WinUsb_QueryInterfaceSettings(interface, 0, &mut descriptor) }.ok()?;
    (0..descriptor.bNumEndpoints).find_map(|index| {
        let mut pipe = WINUSB_PIPE_INFORMATION::default();
        unsafe { WinUsb_QueryPipe(interface, 0, index, &mut pipe) }.ok()?;
        (pipe.PipeType == UsbdPipeTypeBulk && pipe.PipeId & 0x80 == 0).then_some(pipe.PipeId)
    })
}

fn open_device(
    path: &str,
    access: u32,
    flags: FILE_FLAGS_AND_ATTRIBUTES,
) -> windows::core::Result<OwnedHandle> {
    let path = wide_path(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )?
    };
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

fn wide_path(path: &str) -> Vec<u16> {
    path.encode_utf16().chain(std::iter::once(0)).collect()
}

fn bridge_paths() -> impl Iterator<Item = String> {
    // Match the casing of the SetupAPI paths saved by earlier Companion versions.
    BRIDGE_GUIDS
        .iter()
        .flat_map(interface_paths)
        .map(|path| path.to_ascii_lowercase())
}

fn interface_paths(guid: &GUID) -> Vec<String> {
    // A hot-plug between the size and list calls can require a larger buffer.
    for _ in 0..3 {
        let mut size = 0;
        let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
        if unsafe { CM_Get_Device_Interface_List_SizeW(&mut size, guid, PCWSTR::null(), flags) }
            != CR_SUCCESS
        {
            break;
        }
        let mut paths = vec![0; size as usize];
        match unsafe { CM_Get_Device_Interface_ListW(guid, PCWSTR::null(), &mut paths, flags) } {
            CR_SUCCESS => {
                return paths
                    .split(|unit| *unit == 0)
                    .take_while(|path| !path.is_empty())
                    .map(String::from_utf16_lossy)
                    .collect()
            }
            CR_BUFFER_SMALL => continue,
            _ => break,
        }
    }
    Vec::new()
}

fn hex_marker(path: &str, marker: &str, digits: usize) -> Option<u16> {
    let lower = path.to_ascii_lowercase();
    lower.match_indices(marker).find_map(|(offset, _)| {
        let start = offset + marker.len();
        let value = lower.get(start..start + digits)?;
        if value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            u16::from_str_radix(value, 16).ok()
        } else {
            None
        }
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Census {
    bridges: Vec<Bridge>,
    hid_devices: Vec<HidDevice>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Bridge {
    path: String,
    container_id: Option<String>,
    unique_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HidDevice {
    path: String,
    product_id: u16,
    product: Option<String>,
    container_id: Option<String>,
    is_bridge: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HidSummary {
    path: String,
    vendor_id: u16,
    product_id: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage_page: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    manufacturer: Option<String>,
    interface: i32,
}

pub fn list_hid_devices() -> Vec<HidSummary> {
    interface_paths(&unsafe { HidD_GetHidGuid() })
        .into_iter()
        .filter_map(|path| {
            let path = path.to_ascii_lowercase();
            let file = open_device(&path, 0, FILE_ATTRIBUTE_NORMAL).ok()?;
            let handle = HANDLE(file.as_raw_handle());
            let attributes = hid_attributes(handle)?;
            let caps = hid_caps(handle).unwrap_or_default();
            let identity = DeviceIdentity::for_path(&path);
            let property = |key| {
                identity
                    .as_ref()
                    .and_then(|identity| device_text(identity.node, key))
            };
            let product = hid_product(handle)
                .filter(|text| !text.trim().is_empty())
                .or_else(|| property(&DEVPKEY_Device_BusReportedDeviceDesc));
            let manufacturer =
                hid_string(|data, size| unsafe { HidD_GetManufacturerString(handle, data, size) })
                    .filter(|text| !text.trim().is_empty())
                    .or_else(|| property(&DEVPKEY_Device_Manufacturer));
            let interface = hex_marker(&path, "mi_", 2)
                .map(i32::from)
                .unwrap_or(if path.contains("hid#vid_") { 0 } else { -1 });
            Some(HidSummary {
                path,
                vendor_id: attributes.VendorID,
                product_id: attributes.ProductID,
                usage_page: (caps.UsagePage != 0).then_some(caps.UsagePage),
                usage: (caps.Usage != 0).then_some(caps.Usage),
                product,
                manufacturer,
                interface,
            })
        })
        .collect()
}

pub fn census() -> Census {
    let mut seen_paths = HashSet::new();
    let mut bridge_containers = HashSet::new();
    let bridges = bridge_paths()
        .filter_map(|path| {
            if hex_marker(&path, "mi_", 2).is_none()
                || !seen_paths.insert(path.to_ascii_lowercase())
            {
                return None;
            }
            let identity = DeviceIdentity::for_path(&path);
            let container_id = identity.as_ref().and_then(DeviceIdentity::container_id);
            if container_id.is_some_and(|id| !bridge_containers.insert(id)) {
                return None;
            }
            Some(Bridge {
                path,
                container_id: container_id.map(format_guid),
                unique_id: identity.and_then(|identity| identity.serial_unique_id()),
            })
        })
        .collect();

    let hid_devices = interface_paths(&unsafe { HidD_GetHidGuid() })
        .into_iter()
        .filter_map(|path| {
            // Bluetooth paths can encode the vendor and product differently from USB paths.
            let file = open_device(&path, 0, FILE_ATTRIBUTE_NORMAL).ok()?;
            let handle = HANDLE(file.as_raw_handle());
            let attributes = hid_attributes(handle)?;
            if attributes.VendorID != 0x054c {
                return None;
            }
            let product_id = attributes.ProductID;
            if !matches!(product_id, 0x0ce6 | 0x0df2 | 0x05c4 | 0x09cc) {
                return None;
            }
            let container_id =
                DeviceIdentity::for_path(&path).and_then(|identity| identity.container_id());
            Some(HidDevice {
                product: hid_product(handle),
                path,
                product_id,
                is_bridge: container_id.is_some_and(|id| bridge_containers.contains(&id)),
                container_id: container_id.map(format_guid),
            })
        })
        .collect();
    Census {
        bridges,
        hid_devices,
    }
}

fn hid_attributes(handle: HANDLE) -> Option<HIDD_ATTRIBUTES> {
    let mut attributes = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    unsafe { HidD_GetAttributes(handle, &mut attributes) }
        .as_bool()
        .then_some(attributes)
}

fn hid_caps(handle: HANDLE) -> Option<HIDP_CAPS> {
    let mut data = PHIDP_PREPARSED_DATA::default();
    if !unsafe { HidD_GetPreparsedData(handle, &mut data) }.as_bool() {
        return None;
    }
    let mut caps = HIDP_CAPS::default();
    let status = unsafe { HidP_GetCaps(data, &mut caps) };
    unsafe {
        let _ = HidD_FreePreparsedData(data);
    }
    (status == HIDP_STATUS_SUCCESS).then_some(caps)
}

fn hid_product(handle: HANDLE) -> Option<String> {
    hid_string(|data, size| unsafe { HidD_GetProductString(handle, data, size) })
}

fn hid_string(read: impl FnOnce(*mut std::ffi::c_void, u32) -> BOOLEAN) -> Option<String> {
    let mut product = [0u16; 126];
    let read = read(product.as_mut_ptr().cast(), size_of::<[u16; 126]>() as u32);
    read.as_bool().then(|| {
        let len = product
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(product.len());
        String::from_utf16_lossy(&product[..len])
    })
}

struct DeviceIdentity {
    instance: String,
    node: u32,
}

impl DeviceIdentity {
    fn for_path(path: &str) -> Option<Self> {
        let mut kind = DEVPROPTYPE::default();
        let mut size = 0;
        let wide = wide_path(path);
        let path = PCWSTR(wide.as_ptr());
        let status = unsafe {
            CM_Get_Device_Interface_PropertyW(
                path,
                &DEVPKEY_Device_InstanceId,
                &mut kind,
                None,
                &mut size,
                0,
            )
        };
        if status != CR_BUFFER_SMALL || size == 0 || size > 64 * 1024 {
            return None;
        }
        let mut buffer = vec![0; size as usize];
        let status = unsafe {
            CM_Get_Device_Interface_PropertyW(
                path,
                &DEVPKEY_Device_InstanceId,
                &mut kind,
                Some(buffer.as_mut_ptr()),
                &mut size,
                0,
            )
        };
        if status != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
            return None;
        }
        let instance = decode_property_string(buffer.get(..size as usize)?);
        Self::for_instance(instance)
    }

    fn for_instance(instance: String) -> Option<Self> {
        let mut node = 0;
        let wide = wide_path(&instance);
        let status = unsafe {
            CM_Locate_DevNodeW(&mut node, PCWSTR(wide.as_ptr()), CM_LOCATE_DEVNODE_PHANTOM)
        };
        (status == CR_SUCCESS).then_some(Self { instance, node })
    }

    fn container_id(&self) -> Option<GUID> {
        let mut buffer = [0; 16];
        let mut size = buffer.len() as u32;
        let mut kind = DEVPROPTYPE::default();
        let status = unsafe {
            CM_Get_DevNode_PropertyW(
                self.node,
                &DEVPKEY_Device_ContainerId,
                &mut kind,
                Some(buffer.as_mut_ptr()),
                &mut size,
                0,
            )
        };
        if status != CR_SUCCESS || kind != DEVPROP_TYPE_GUID || size != 16 {
            return None;
        }
        let id = GUID::from_values(
            u32::from_le_bytes(buffer[..4].try_into().ok()?),
            u16::from_le_bytes(buffer[4..6].try_into().ok()?),
            u16::from_le_bytes(buffer[6..8].try_into().ok()?),
            buffer[8..].try_into().ok()?,
        );
        (id != GUID::default() && id != NULL_CONTAINER).then_some(id)
    }

    fn serial_unique_id(&self) -> Option<String> {
        let mut parent = 0;
        let parent = if unsafe { CM_Get_Parent(&mut parent, self.node, 0) } == CR_SUCCESS {
            let mut buffer = [0; 1024];
            let mut size = buffer.len() as u32;
            let mut kind = DEVPROPTYPE::default();
            let status = unsafe {
                CM_Get_DevNode_PropertyW(
                    parent,
                    &DEVPKEY_Device_InstanceId,
                    &mut kind,
                    Some(buffer.as_mut_ptr()),
                    &mut size,
                    0,
                )
            };
            if status == CR_SUCCESS && kind == DEVPROP_TYPE_STRING {
                Some(decode_property_string(buffer.get(..size as usize)?))
            } else {
                None
            }
        } else {
            None
        };
        serial_unique_id(&self.instance, parent.as_deref())
    }
}

pub fn bridge_container_ids() -> HashSet<GUID> {
    bridge_paths()
        .filter(|path| hex_marker(path, "mi_", 2).is_some())
        .filter_map(|path| interface_container_id(&path))
        .collect()
}

pub fn interface_container_id(path: &str) -> Option<GUID> {
    DeviceIdentity::for_path(path)?.container_id()
}

pub fn audio_endpoint_container_id(id: &str) -> Option<GUID> {
    DeviceIdentity::for_instance(format!(r"SWD\MMDEVAPI\{id}"))?.container_id()
}

fn device_text(node: u32, key: &DEVPROPKEY) -> Option<String> {
    let mut buffer = [0; 1024];
    let mut size = buffer.len() as u32;
    let mut kind = DEVPROPTYPE::default();
    let result = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            key,
            &mut kind,
            Some(buffer.as_mut_ptr()),
            &mut size,
            0,
        )
    };
    if result != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
        return None;
    }
    let value = decode_property_string(buffer.get(..size as usize)?);
    (!value.trim().is_empty()).then_some(value)
}

fn format_guid(id: GUID) -> String {
    format!("{id:?}")
        .trim_matches(['{', '}'])
        .to_ascii_lowercase()
}

fn decode_property_string(buffer: &[u8]) -> String {
    let wide: Vec<u16> = buffer
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16_lossy(&wide)
}

fn serial_unique_id(instance: &str, parent: Option<&str>) -> Option<String> {
    let (hardware, serial) = instance.rsplit_once('\\')?;
    let hardware = hardware.to_ascii_lowercase();
    let serial = if let Some(function) = hardware.find("&mi_") {
        let (parent_hardware, parent_serial) = parent?.rsplit_once('\\')?;
        if !hardware[..function].eq_ignore_ascii_case(parent_hardware) {
            return None;
        }
        parent_serial
    } else {
        serial
    };
    (serial.len() == 16 && serial.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| serial.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_usb_identity_rules() {
        let parent = r"USB\VID_CAFE&PID_0001\A1234567890BCDEF";
        let function = r"USB\VID_CAFE&PID_0001&MI_02\5&F57832&0&0002";
        let expected = Some("a1234567890bcdef".to_owned());
        assert_eq!(serial_unique_id(parent, None), expected);
        assert_eq!(serial_unique_id(function, Some(parent)), expected);
        assert_eq!(serial_unique_id(function, None), None);
        assert_eq!(
            serial_unique_id(function, Some(r"USB\VID_CAFE&PID_0002\A1234567890BCDEF")),
            None
        );
        assert_eq!(
            hex_marker(r"\\?\usb#vid_cafe&pid_0001&MI_02#rest", "mi_", 2),
            Some(2)
        );
        assert_eq!(hex_marker("mi_", "mi_", 2), None);
        assert_eq!(
            format_guid(BRIDGE_GUIDS[0]),
            "e4c8b2a9-87f5-4c4c-9e52-2b4c1b8b4f62"
        );
    }
}
