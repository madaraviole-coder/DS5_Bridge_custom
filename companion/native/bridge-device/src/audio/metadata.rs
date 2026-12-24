use super::process_loopback::{enumerate_processes, executable_of, image_path, open_process};
use base64::{engine::general_purpose::STANDARD, Engine};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::{fs, ptr, slice};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, HINSTANCE, HWND, LPARAM,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::Storage::Packaging::Appx::GetPackageFullName;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows::Win32::UI::Shell::{
    ExtractAssociatedIconW, SHGetFileInfoW, SHLoadIndirectString, SHFILEINFOW, SHGFI_ICON,
    SHGFI_LARGEICON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumWindows, GetWindow, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, GW_OWNER, HICON,
};

#[derive(Default)]
pub struct MetadataCache {
    packages: HashMap<String, Package>,
    icons: HashMap<String, Option<String>>,
    descriptions: HashMap<String, Option<String>>,
}

#[derive(Clone, Default)]
struct Package {
    display_name: Option<String>,
    icon_path: Option<String>,
}

pub struct ProcessInfo {
    pub display_name: String,
    pub executable: String,
    pub path: Option<String>,
    pub package_name: Option<String>,
    pub package_icon: Option<String>,
}

impl MetadataCache {
    pub fn process(
        &mut self,
        pid: u32,
        include_description: bool,
        title: Option<&str>,
        fallback_executable: Option<&str>,
    ) -> Option<ProcessInfo> {
        let path = image_path(pid);
        let executable = path
            .as_deref()
            .and_then(executable_of)
            .or(fallback_executable)
            .map(str::to_owned)
            .or_else(|| {
                enumerate_processes()
                    .into_iter()
                    .find(|(id, _)| *id == pid)
                    .map(|(_, exe)| exe)
            })?;
        let package = path
            .as_deref()
            .and_then(|path| self.package(pid, path, &executable))
            .unwrap_or_default();
        let description = if include_description {
            path.as_ref().and_then(|path| {
                self.descriptions
                    .entry(path.to_lowercase())
                    .or_insert_with(|| file_description(path))
                    .clone()
            })
        } else {
            None
        };
        let display_name = description
            .or_else(|| title.and_then(nonblank).map(str::to_owned))
            .or_else(|| {
                Path::new(&executable)
                    .file_stem()?
                    .to_str()
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| format!("Process {pid}"));
        Some(ProcessInfo {
            display_name,
            executable,
            path,
            package_name: package.display_name,
            package_icon: package.icon_path,
        })
    }

    fn package(&mut self, pid: u32, path: &str, executable: &str) -> Option<Package> {
        let full_name = package_full_name(pid);
        let root = Path::new(path).ancestors().skip(1).find(|root| {
            root.join("AppxManifest.xml").is_file()
                || root
                    .file_name()
                    .and_then(|file| file.to_str())
                    .zip(full_name.as_deref())
                    .is_some_and(|(dir, name)| dir.eq_ignore_ascii_case(name))
        })?;
        let name = full_name
            .as_deref()
            .or_else(|| root.file_name()?.to_str())?;
        let key = format!("{name}|{executable}").to_lowercase();
        Some(
            self.packages
                .entry(key)
                .or_insert_with(|| read_package(root, name, executable).unwrap_or_default())
                .clone(),
        )
    }

    pub fn icon(&mut self, process_path: Option<&str>, icon_path: Option<&str>) -> Option<String> {
        let raw = [process_path, icon_path];
        let candidates = raw
            .iter()
            .flatten()
            .filter_map(|raw| normalize_icon_path(raw))
            .chain(
                raw.into_iter()
                    .flatten()
                    .filter_map(nonblank)
                    .map(str::to_owned),
            );
        for candidate in candidates {
            if let Some(data) = self
                .icons
                .entry(candidate.to_lowercase())
                .or_insert_with(|| icon_data(&candidate))
            {
                return Some(data.clone());
            }
        }
        None
    }
}

fn package_full_name(pid: u32) -> Option<String> {
    let handle = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let handle = HANDLE(handle.as_raw_handle());
    let mut length = 0;
    if unsafe { GetPackageFullName(handle, &mut length, PWSTR::null()) }
        != ERROR_INSUFFICIENT_BUFFER
        || length == 0
    {
        return None;
    }
    let mut buffer = vec![0; length as usize];
    let result = unsafe { GetPackageFullName(handle, &mut length, PWSTR(buffer.as_mut_ptr())) };
    (result == ERROR_SUCCESS).then(|| wide_string(&buffer))
}

fn read_package(root: &Path, name: &str, executable: &str) -> Option<Package> {
    let xml = fs::read_to_string(root.join("AppxManifest.xml")).ok()?;
    let document = Document::parse(xml.trim_start_matches('\u{feff}')).ok()?;
    let root_node = document.root_element();
    let identity = root_node
        .descendants()
        .find(|node| node.has_tag_name("Identity"));
    let properties = child(root_node, "Properties");
    let package_name = properties.and_then(|node| attribute_or_child(node, "DisplayName"));
    let package_logo = properties.and_then(|node| attribute_or_child(node, "Logo"));
    let mut applications = root_node
        .descendants()
        .filter(|node| node.has_tag_name("Application"));
    let first = applications.next();
    let app = first
        .into_iter()
        .chain(applications)
        .find(|node| {
            node.attribute("Executable")
                .and_then(executable_of)
                .is_some_and(|value| value.eq_ignore_ascii_case(executable))
        })
        .or(first);
    let visual = app.and_then(|node| child(node, "VisualElements"));
    let app_name = visual.and_then(|node| node.attribute("DisplayName"));
    let identity_name = identity.and_then(|node| node.attribute("Name"));
    let mut names = [app_name, package_name];
    if visual
        .and_then(|node| node.attribute("AppListEntry"))
        .is_some_and(|entry| entry.eq_ignore_ascii_case("none"))
    {
        names.swap(0, 1);
    }
    let display_name = names
        .into_iter()
        .flatten()
        .find_map(|raw| resolve_display_name(raw, name, identity_name));
    let icon_path = [
        visual.and_then(|node| node.attribute("Square44x44Logo")),
        visual.and_then(|node| node.attribute("Square150x150Logo")),
        package_logo,
    ]
    .into_iter()
    .flatten()
    .find_map(|raw| logo_path(root, raw))
    .map(|path| path.to_string_lossy().into_owned());
    Some(Package {
        display_name,
        icon_path,
    })
}

fn child<'a, 'input>(node: Node<'a, 'input>, tag: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|child| child.has_tag_name(tag))
}

fn attribute_or_child<'a>(node: Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.attribute(key).and_then(nonblank).or_else(|| {
        child(node, key)
            .and_then(|child| child.text())
            .and_then(nonblank)
    })
}

fn resolve_display_name(raw: &str, full: &str, identity: Option<&str>) -> Option<String> {
    let raw = nonblank(raw)?;
    if !raw.to_ascii_lowercase().starts_with("ms-resource:") {
        return Some(raw.to_owned());
    }
    let key = raw["ms-resource:".len()..].trim().trim_start_matches('/');
    let mut sources = Vec::new();
    if raw.to_ascii_lowercase().starts_with("ms-resource://") {
        sources.push(format!("@{{{full}?{raw}}}"));
    } else if !key.is_empty() {
        if let Some(identity) = identity {
            sources.push(format!(
                "@{{{full}?ms-resource://{identity}/resources/{key}}}"
            ));
            sources.push(format!("@{{{full}?ms-resource://{identity}/{key}}}"));
        }
        sources.push(format!("@{{{full}?ms-resource:///resources/{key}}}"));
    }
    sources.into_iter().find_map(|source| {
        let wide = wide_path(&source);
        let mut buffer = [0; 512];
        unsafe { SHLoadIndirectString(PCWSTR(wide.as_ptr()), &mut buffer, None).ok()? };
        let resolved = wide_string(&buffer);
        let resolved = nonblank(&resolved)?;
        (!resolved.to_ascii_lowercase().starts_with("ms-resource:")
            && !resolved.eq_ignore_ascii_case(&source))
        .then(|| resolved.to_owned())
    })
}

fn logo_path(root: &Path, logo: &str) -> Option<PathBuf> {
    let logo = nonblank(logo)?;
    if logo.to_ascii_lowercase().starts_with("ms-resource:") {
        return None;
    }
    let file = std::path::absolute(root.join(logo)).ok()?;
    let extension = file.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(extension.as_str(), "png" | "ico" | "jpg" | "jpeg" | "bmp") {
        return None;
    }
    if file.is_file() {
        return Some(file);
    }
    let stem = file.file_stem()?.to_str()?.to_ascii_lowercase();
    fs::read_dir(file.parent()?)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|candidate| {
            candidate
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(&extension))
                && candidate
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|value| value.to_ascii_lowercase().starts_with(&stem))
                && candidate.is_file()
        })
        .min_by_key(|candidate| {
            logo_score(
                candidate
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref(),
            )
        })
}

fn logo_score(name: &str) -> i32 {
    let name = name.to_ascii_lowercase();
    let qualifier = |prefix: &str| {
        let value = name.split_once(prefix)?.1;
        value[..value
            .bytes()
            .position(|byte| !byte.is_ascii_digit())
            .unwrap_or(value.len())]
            .parse::<i32>()
            .ok()
    };
    let penalty =
        i32::from(name.contains("_contrast-")) * 1000 + i32::from(name.contains("_altform-")) * 100;
    let size = qualifier("targetsize-")
        .map(|size| (size - 32).abs())
        .or_else(|| qualifier("scale-").map(|scale| 200 + (scale - 100).abs()))
        .unwrap_or(500);
    penalty.saturating_add(size)
}

fn file_description(path: &str) -> Option<String> {
    let path = wide_path(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        GetFileVersionInfoW(PCWSTR(path.as_ptr()), 0, size, data.as_mut_ptr().cast()).ok()?;
        let (mut value, mut length) = (ptr::null_mut(), 0);
        let translation = VerQueryValueW(
            data.as_ptr().cast(),
            windows::core::w!(r"\VarFileInfo\Translation"),
            &mut value,
            &mut length,
        );
        let mut translations = Vec::new();
        if translation.as_bool() && length >= 4 {
            for offset in (0..length as usize).step_by(4).take(length as usize / 4) {
                let bytes = value
                    .cast::<u8>()
                    .add(offset)
                    .cast::<[u8; 4]>()
                    .read_unaligned();
                translations.push((
                    u16::from_le_bytes([bytes[0], bytes[1]]),
                    u16::from_le_bytes([bytes[2], bytes[3]]),
                ));
            }
        }
        translations.extend([(0x0409, 0x04b0), (0x0409, 0x04e4), (0, 0x04b0)]);
        for (language, code_page) in translations {
            let key = wide_path(&format!(
                r"\StringFileInfo\{language:04x}{code_page:04x}\FileDescription"
            ));
            if VerQueryValueW(
                data.as_ptr().cast(),
                PCWSTR(key.as_ptr()),
                &mut value,
                &mut length,
            )
            .as_bool()
                && length > 0
            {
                let text = wide_string(slice::from_raw_parts(value.cast::<u16>(), length as usize));
                if let Some(text) = nonblank(&text) {
                    return Some(text.to_owned());
                }
            }
        }
        None
    }
}

fn normalize_icon_path(value: &str) -> Option<String> {
    let value = nonblank(value)?;
    let stripped = value.trim_start_matches('@').trim();
    let resource = stripped
        .strip_prefix('"')
        .and_then(|rest| rest.split_once('"').map(|(path, _)| path))
        .or_else(|| {
            stripped
                .rsplit_once(',')
                .filter(|(_, index)| index.trim().parse::<i32>().is_ok())
                .map(|(path, _)| path)
        })
        .unwrap_or(stripped);
    [value, resource].into_iter().find_map(|path| {
        let wide = wide_path(path.trim().trim_matches('"'));
        let size = unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), None) };
        let mut expanded = vec![0; size as usize];
        if size == 0
            || unsafe { ExpandEnvironmentStringsW(PCWSTR(wide.as_ptr()), Some(&mut expanded)) }
                > size
        {
            return None;
        }
        let text = wide_string(&expanded);
        let text = text.trim_start_matches('@').trim();
        Path::new(text)
            .is_file()
            .then(|| std::path::absolute(text).ok())
            .flatten()
            .map(|path| path.to_string_lossy().into_owned())
    })
}

struct OwnedIcon(HICON);

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

fn icon_data(path: &str) -> Option<String> {
    let path = wide_path(path);
    let mut info = SHFILEINFOW::default();
    let status = unsafe {
        SHGetFileInfoW(
            PCWSTR(path.as_ptr()),
            Default::default(),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    let mut icon = info.hIcon;
    if status == 0 || icon.0.is_null() {
        let mut buffer = [0; 128];
        buffer.get_mut(..path.len())?.copy_from_slice(&path);
        icon = unsafe { ExtractAssociatedIconW(HINSTANCE::default(), &mut buffer, &mut 0) };
    }
    if icon.0.is_null() {
        return None;
    }
    let icon = OwnedIcon(icon);
    let (width, height, rgba) = (unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let bitmap = factory.CreateBitmapFromHICON(icon.0).ok()?;
        let convert = factory.CreateFormatConverter().ok()?;
        convert
            .Initialize(
                &bitmap,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let (mut width, mut height) = (0, 0);
        convert.GetSize(&mut width, &mut height).ok()?;
        if width == 0 || height == 0 || width > 1024 || height > 1024 {
            return None;
        }
        let mut rgba = vec![0; (width * height * 4) as usize];
        convert.CopyPixels(ptr::null(), width * 4, &mut rgba).ok()?;
        Some((width, height, rgba))
    })?;
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().ok()?.write_image_data(&rgba).ok()?;
    Some(format!("data:image/png;base64,{}", STANDARD.encode(&png)))
}

pub fn window_titles() -> HashMap<u32, String> {
    unsafe extern "system" fn collect(window: HWND, param: LPARAM) -> BOOL {
        if unsafe { IsWindowVisible(window) }.as_bool()
            && unsafe { GetWindow(window, GW_OWNER) }.is_err()
        {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(window, Some(&mut pid));
            }
            let titles: &mut HashMap<u32, String> = unsafe { &mut *(param.0 as *mut _) };
            titles.entry(pid).or_insert_with(|| window_title(window));
        }
        BOOL(1)
    }
    let mut titles = HashMap::new();
    unsafe {
        let _ = EnumWindows(
            Some(collect),
            LPARAM((&mut titles as *mut HashMap<u32, String>) as isize),
        );
    }
    titles
}

fn window_title(window: HWND) -> String {
    let size = unsafe { GetWindowTextLengthW(window) }.max(0) as usize + 1;
    let mut text = vec![0; size];
    unsafe {
        GetWindowTextW(window, &mut text);
    }
    wide_string(&text)
}

fn wide_path(path: &str) -> Vec<u16> {
    path.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_string(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

fn nonblank(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}
