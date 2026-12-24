#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod device_repair;
#[cfg(windows)]
mod keyboard;
#[cfg(windows)]
mod network;
#[cfg(windows)]
mod requests;
mod transport;
#[cfg(windows)]
mod windows_device;
#[cfg(any(windows, test))]
mod wire;

#[cfg(windows)]
fn run() -> std::io::Result<u8> {
    use std::io::{self, BufRead};

    let mut args = std::env::args().skip(1);
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    match args.next().as_deref() {
        Some("--companion-transport") => {
            let device_path = match args.next().as_deref() {
                None => None,
                Some("--device-path") => match args.next() {
                    Some(path) if args.next().is_none() => Some(path),
                    _ => return Ok(usage()),
                },
                _ => return Ok(usage()),
            };
            transport::serve(
                &mut input,
                &mut output,
                windows_device::WinUsbTransport::open(device_path.as_deref()),
            )
        }
        Some("--list-bridges") => {
            transport::write_line(&mut output, &windows_device::census())?;
            Ok(0)
        }
        Some("--list-hid-devices") => {
            transport::write_line(&mut output, &windows_device::list_hid_devices())?;
            Ok(0)
        }
        Some("--bridge-device-server") => {
            for line in input.lines() {
                let line = line?;
                if line.trim().eq_ignore_ascii_case("stop") {
                    break;
                }
                if !line.trim().is_empty() {
                    transport::write_line(&mut output, &windows_device::census())?;
                }
            }
            Ok(0)
        }
        Some("--keyboard-input-server") => {
            keyboard::serve(&mut input)?;
            Ok(0)
        }
        Some("--host-request") => requests::serve(&mut input, &mut output),
        Some("--repair-windows-devices") => match args.next() {
            Some(log_path) if args.next().is_none() => {
                device_repair::run(std::path::Path::new(&log_path))
            }
            _ => Ok(usage()),
        },
        Some("--list-physical-ethernet-adapters") => network::print_adapters(&mut output),
        Some("--wake-on-lan-readiness") => network::print_readiness(&mut output, args.collect()),
        Some(
            command @ ("--default-render-status"
            | "--set-default-render-bridge"
            | "--mic-keepalive-only"
            | "--audio-haptics"
            | "--play-test-haptics"
            | "--play-test-tone"
            | "--monitor-audio-sessions"
            | "--list-running-processes"
            | "--monitor-foreground-process"
            | "--list-audio-devices"),
        ) => {
            drop(input);
            drop(output);
            Ok(audio::run(command, args.collect()))
        }
        _ => Ok(usage()),
    }
}

#[cfg(windows)]
fn usage() -> u8 {
    eprintln!("Usage: ds5-bridge-device --companion-transport [--device-path PATH] | --list-bridges | --bridge-device-server | --keyboard-input-server");
    2
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match run() {
        Ok(code) => code.into(),
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("The DS5 Bridge device helper requires Windows.");
    std::process::ExitCode::FAILURE
}
