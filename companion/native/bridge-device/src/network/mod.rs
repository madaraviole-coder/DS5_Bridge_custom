mod adapters;
mod readiness;

pub use readiness::print_readiness;

use crate::transport::write_line;
use serde_json::json;
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

pub fn print_adapters(output: &mut impl Write) -> io::Result<u8> {
    let adapters = match adapters::list() {
        Ok(adapters) => adapters,
        Err(error) => {
            eprintln!("Failed to read physical Ethernet adapters: {error}");
            return Ok(1);
        }
    };
    let deadline = Instant::now() + Duration::from_millis(1500);
    let ids = adapters
        .iter()
        .map(|adapter| adapter.guid.clone())
        .collect();
    let devices = worker(move || adapters::devices(ids));
    let routes = worker(adapters::best_routes);
    let devices = take(devices, deadline).unwrap_or_default();
    let routes = take(routes, deadline).and_then(Result::ok);
    let rows: Vec<_> = adapters.iter().map(|adapter| {
        let device = devices.get(&adapter.guid);
        json!({
            "InterfaceGuid": adapter.guid,
            "Name": adapter.name,
            "MacAddress": adapter.mac.iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join("-"),
            "Status": adapter.status(),
            "EnumeratorName": device.and_then(|device| device.enumerator.as_deref()),
            "InLocalMachineContainer": device.and_then(|device| device.internal),
            "DefaultRoute": routes.as_ref().map(|routes| routes.contains(&adapter.index)),
        })
    }).collect();
    write_line(output, &rows)?;
    Ok(0)
}

fn worker<T: Send + 'static>(read: impl FnOnce() -> T + Send + 'static) -> Option<Receiver<T>> {
    let (send, result) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let _ = send.send(read());
        })
        .ok()?;
    Some(result)
}

fn take<T>(read: Option<Receiver<T>>, deadline: Instant) -> Option<T> {
    read?
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}
