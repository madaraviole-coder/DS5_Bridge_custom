use crate::transport::write_line;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, BufRead, Write};
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const BOOTLOADER_WAIT_MS: u64 = 15_000;
const BOOTLOADER_POLL: Duration = Duration::from_millis(250);
const MISSING_BOOTLOADER: &str =
    "Pico UF2 bootloader drive was not found. Hold BOOTSEL while plugging in the Pico, then try again.";
const NUKE_TOOL: &str = "Run tools\\build-pico-universal-flash-nuke.ps1 from the repository root.";

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", tag = "operation")]
enum Request {
    #[serde(rename_all = "camelCase")]
    WakeOnLan {
        mac_address: String,
        broadcast_address: String,
        port: u16,
    },
    #[serde(rename_all = "camelCase")]
    Firmware {
        action: FirmwareAction,
        drive_roots: Option<Vec<PathBuf>>,
        timeout_ms: Option<u64>,
        source_path: Option<PathBuf>,
        sha256_path: Option<PathBuf>,
        embedded_hash: Option<String>,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum FirmwareAction {
    Find,
    Wait,
    Mount,
    Flash,
    Nuke,
}

pub fn serve(input: &mut impl BufRead, output: &mut impl Write) -> io::Result<u8> {
    let result = read_request::<Request>(input).and_then(|request| match request {
        Request::WakeOnLan {
            mac_address,
            broadcast_address,
            port,
        } => Ok(wake_on_lan(&mac_address, &broadcast_address, port)),
        Request::Firmware {
            action,
            drive_roots,
            timeout_ms,
            source_path,
            sha256_path,
            embedded_hash,
        } => {
            let roots = drive_roots.unwrap_or_else(windows_roots);
            let transfer = match action {
                FirmwareAction::Flash => Some(FirmwareFile::Flash(
                    source_path.ok_or("Choose a .uf2 firmware file.")?,
                )),
                FirmwareAction::Nuke => Some(FirmwareFile::prepare_nuke(
                    source_path,
                    sha256_path,
                    embedded_hash,
                )?),
                _ => None,
            };
            process_firmware(input, output, action, &roots, timeout_ms, transfer)
        }
    });
    match result {
        Ok(value) => write_line(output, &json!({"type": "result", "value": value}))?,
        Err(error) => write_line(output, &json!({"type": "error", "error": error}))?,
    }
    Ok(0)
}

fn read_request<T: serde::de::DeserializeOwned>(input: &mut impl BufRead) -> Result<T, String> {
    let mut line = String::new();
    input
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    serde_json::from_str(&line).map_err(|error| error.to_string())
}

fn magic_packet(mac_address: &str) -> Result<[u8; 102], String> {
    let clean: String = mac_address
        .chars()
        .filter(|character| character.is_ascii_hexdigit())
        .collect();
    if clean.len() != 12 {
        return Err(format!(
            "Invalid MAC address format: \"{mac_address}\". Expected 12 hexadecimal characters."
        ));
    }
    let mut mac = [0; 6];
    for (index, byte) in mac.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&clean[2 * index..2 * index + 2], 16).unwrap();
    }
    let mut packet = [255; 102];
    for repeated in packet[6..].as_chunks_mut::<6>().0 {
        *repeated = mac;
    }
    Ok(packet)
}

fn wake_on_lan(mac: &str, address: &str, port: u16) -> Value {
    let result = magic_packet(mac).and_then(|packet| {
        let socket = UdpSocket::bind("0.0.0.0:0")
            .and_then(|socket| {
                socket.set_broadcast(true)?;
                Ok(socket)
            })
            .map_err(|error| format!("WoL socket error: {error}"))?;
        let send = (|| -> io::Result<()> {
            let target = (address, port)
                .to_socket_addrs()?
                .find(SocketAddr::is_ipv4)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::AddrNotAvailable, "No IPv4 address found.")
                })?;
            socket.send_to(&packet, target)?;
            Ok(())
        })();
        send.map_err(|error| format!("Failed to send WoL magic packet: {error}"))
    });
    match result {
        Ok(()) => {
            json!({"ok": true, "message": format!("Magic packet broadcasted to {address}:{port} for MAC {mac}")})
        }
        Err(error) => json!({"ok": false, "message": error}),
    }
}

#[derive(Serialize)]
struct BootloaderDrive {
    root: PathBuf,
    info: String,
}

fn windows_roots() -> Vec<PathBuf> {
    (b'A'..=b'Z')
        .map(|letter| PathBuf::from(format!("{}:\\", char::from(letter))))
        .collect()
}

fn find_drive(roots: &[PathBuf]) -> Option<BootloaderDrive> {
    roots.iter().find_map(|root| {
        let info = String::from_utf8_lossy(&fs::read(root.join("INFO_UF2.TXT")).ok()?).into_owned();
        let lower = info.to_ascii_lowercase();
        let is_bootloader = lower.contains("uf2 bootloader")
            && ["rpi-rp2", "rp2040", "rp2350", "pico", "board-id"]
                .iter()
                .any(|board| lower.contains(board));
        if is_bootloader {
            Some(BootloaderDrive {
                root: std::path::absolute(root).ok()?,
                info,
            })
        } else {
            None
        }
    })
}

fn wait_for_drive(roots: &[PathBuf], timeout_ms: u64) -> Option<BootloaderDrive> {
    let start = Instant::now();
    loop {
        if let Some(drive) = find_drive(roots) {
            return Some(drive);
        }
        thread::sleep(BOOTLOADER_POLL);
        if start.elapsed() >= Duration::from_millis(timeout_ms) {
            return None;
        }
    }
}

#[derive(Deserialize)]
struct Mounted {
    #[serde(rename = "bootloaderRequested")]
    bootloader_requested: bool,
}

fn process_firmware(
    input: &mut impl BufRead,
    output: &mut impl Write,
    action: FirmwareAction,
    roots: &[PathBuf],
    timeout_ms: Option<u64>,
    transfer: Option<FirmwareFile>,
) -> Result<Value, String> {
    let timeout = timeout_ms.unwrap_or(BOOTLOADER_WAIT_MS);
    match action {
        FirmwareAction::Find => return Ok(json!(find_drive(roots))),
        FirmwareAction::Wait => return Ok(json!(wait_for_drive(roots, timeout))),
        _ => {}
    }
    let drive = find_drive(roots);
    let mounted = drive.is_some();
    let drive = match drive {
        Some(drive) => drive,
        None => {
            write_line(output, &json!({"type": "request-bootloader"}))
                .map_err(|error| error.to_string())?;
            let authorized: Mounted = read_request(input)?;
            if !authorized.bootloader_requested {
                return Err(MISSING_BOOTLOADER.to_owned());
            }
            wait_for_drive(roots, timeout).ok_or(MISSING_BOOTLOADER)?
        }
    };
    let root = drive.root.to_string_lossy();
    let result = match transfer {
        Some(transfer) => {
            let (source, target) = transfer.copy_to(&drive.root)?;
            let file = source.file_name().unwrap_or_default().to_string_lossy();
            let message = match action {
                FirmwareAction::Nuke => format!("Copied pico-universal-flash-nuke.uf2 to {root}. Wait for the Pico to remount, then flash firmware."),
                _ => format!("Copied {file} to {root}. The Pico should reboot automatically."),
            };
            json!({"ok": true, "action": action, "driveRoot": drive.root,
                "sourcePath": source, "targetPath": target, "message": message})
        }
        None => {
            let message = if mounted {
                format!("Pico bootloader is already mounted at {root}.")
            } else {
                format!("Pico bootloader mounted at {root}.")
            };
            json!({"ok": true, "action": action, "driveRoot": drive.root, "message": message})
        }
    };
    Ok(result)
}

enum FirmwareFile {
    Flash(PathBuf),
    Nuke(PathBuf, Vec<u8>),
}

impl FirmwareFile {
    fn prepare_nuke(
        path: Option<PathBuf>,
        manifest: Option<PathBuf>,
        embedded_hash: Option<String>,
    ) -> Result<Self, String> {
        let path = path.ok_or_else(|| format!("Pico flash nuke UF2 is missing. {NUKE_TOOL}"))?;
        let manifest = manifest
            .ok_or_else(|| format!("Pico flash nuke SHA-256 manifest is missing. {NUKE_TOOL}"))?;
        let embedded = embedded_hash
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !is_hash(&embedded) {
            return Err("Embedded Pico flash nuke SHA-256 is invalid.".to_owned());
        }
        let contents =
            fs::read_to_string(&manifest).map_err(|error| file_error(&manifest, error))?;
        // Match a standalone 64-digit hash, the format emitted by the nuke build.
        let expected = contents
            .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
            .find(|part| is_hash(part))
            .ok_or("Pico flash nuke SHA-256 manifest is invalid.")?;
        if !expected.eq_ignore_ascii_case(&embedded) {
            return Err(
                "Pico flash nuke SHA-256 manifest does not match the embedded app hash.".to_owned(),
            );
        }
        assert_uf2(&path)?;
        let bytes = fs::read(&path).map_err(|error| file_error(&path, error))?;
        if format!("{:x}", Sha256::digest(&bytes)) != embedded {
            return Err("Pico flash nuke UF2 failed SHA-256 verification.".to_owned());
        }
        Ok(Self::Nuke(path, bytes))
    }

    fn copy_to(self, root: &Path) -> Result<(PathBuf, PathBuf), String> {
        let source = match &self {
            Self::Flash(path) | Self::Nuke(path, _) => path,
        };
        let file_name = source.file_name().ok_or("Choose a .uf2 firmware file.")?;
        let target = root.join(file_name);
        match &self {
            Self::Flash(source) => {
                assert_uf2(source)?;
                fs::copy(source, &target).map_err(|error| {
                    format!("{} -> '{}'", file_error(source, error), target.display())
                })?;
            }
            Self::Nuke(_, bytes) => {
                fs::write(&target, bytes).map_err(|error| file_error(&target, error))?
            }
        }
        Ok((source.clone(), target))
    }
}

fn is_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn assert_uf2(source: &Path) -> Result<(), String> {
    let valid = source
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("uf2"))
        && fs::metadata(source)
            .map_err(|error| file_error(source, error))?
            .is_file();
    if !valid {
        return Err("Choose a .uf2 firmware file.".to_owned());
    }
    Ok(())
}

fn file_error(path: &Path, error: io::Error) -> String {
    format!("{error}: '{}'", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_the_wake_magic_packet_and_errors() {
        let packet = magic_packet("cc:5e:f8:a1-02.03").unwrap();
        assert_eq!(packet[..6], [255; 6]);
        assert!(packet[6..]
            .as_chunks::<6>()
            .0
            .iter()
            .all(|mac| *mac == [0xcc, 0x5e, 0xf8, 0xa1, 2, 3]));
        assert_eq!(
            magic_packet("bad").unwrap_err(),
            "Invalid MAC address format: \"bad\". Expected 12 hexadecimal characters."
        );
    }
}
