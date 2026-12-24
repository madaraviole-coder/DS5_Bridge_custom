use super::endpoints::{Endpoint, Endpoints, TaskMemory};
use super::wasapi::{AudioScheduling, Render};
use crate::transport::{BridgeTransport, Report};
use crate::windows_device::WinUsbTransport;
use std::collections::VecDeque;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, IAudioClient, IAudioSessionControl2, IAudioSessionManager2,
};
use windows::Win32::System::Com::CLSCTX_ALL;

const PULSE_PACKETS: usize = 36;
const PREROLL_PACKETS: usize = 3;
const NEUTRAL_PACKETS: usize = 5;
const TOTAL_PACKETS: usize = PREROLL_PACKETS + PULSE_PACKETS + NEUTRAL_PACKETS;
const FRAME_BYTES: usize = 264;
const FRAGMENT_BYTES: usize = 57;
const FRAMES_PER_PACKET: u64 = 512;
const SAMPLE_RATE: u64 = 48_000;

pub fn test_haptics(
    endpoints: &Endpoints,
    path: Option<&str>,
    persona: Option<&str>,
    gain: i32,
) -> Result<(), String> {
    let endpoint = endpoints.bridge_render(persona);
    let amplitude = ((72 * gain.clamp(0, 200)) / 100).min(127) as i8;
    if let Ok(device) = &endpoint {
        if has_active_quad_session(device).unwrap_or(false) {
            return play_haptics_render(device, amplitude);
        }
    }
    if let Ok(mut bridge) = WinUsbTransport::open(path) {
        match play_haptics_bridge(&mut bridge, amplitude) {
            Ok(()) => {
                eprintln!("status: test-haptics-played transport=winusb");
                return Ok(());
            }
            Err(error) => eprintln!("status: test-haptics-winusb-failed error='{error}'"),
        }
    }
    play_haptics_render(&endpoint?, amplitude)
}

fn has_active_quad_session(device: &Endpoint) -> windows::core::Result<bool> {
    unsafe {
        let client: IAudioClient = device.device.Activate(CLSCTX_ALL, None)?;
        let mix = TaskMemory(client.GetMixFormat()?);
        if mix.0.read_unaligned().nChannels < 4 {
            return Ok(false);
        }
        let manager: IAudioSessionManager2 = device.device.Activate(CLSCTX_ALL, None)?;
        let sessions = manager.GetSessionEnumerator()?;
        for index in 0..sessions.GetCount()? {
            let session = sessions.GetSession(index)?;
            if session.GetState()? == AudioSessionStateActive
                && session.cast::<IAudioSessionControl2>()?.GetProcessId()? != std::process::id()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn pulse(packet: usize, gain: i8) -> [i8; 2] {
    if !(PREROLL_PACKETS..PREROLL_PACKETS + PULSE_PACKETS).contains(&packet) {
        return [0; 2];
    }
    let remaining = PULSE_PACKETS + PREROLL_PACKETS - packet;
    if remaining & 1 == 1 {
        [gain, -gain]
    } else {
        [-gain, gain]
    }
}

fn compact_frame(packet: usize, amplitude: i8) -> [u8; FRAME_BYTES] {
    let mut frame = [0; FRAME_BYTES];
    let [left, right] = pulse(packet, amplitude).map(|sample| sample as u8);
    for bucket in frame[..64].as_chunks_mut::<2>().0 {
        bucket.copy_from_slice(&[left, right]);
    }
    frame
}

fn fragments(frame: &[u8; FRAME_BYTES], sequence: u16) -> impl Iterator<Item = Report> + '_ {
    let count = FRAME_BYTES.div_ceil(FRAGMENT_BYTES) as u8;
    frame
        .chunks(FRAGMENT_BYTES)
        .enumerate()
        .map(move |(index, payload)| {
            let mut report = [0; 64];
            let [lo, hi] = sequence.to_le_bytes();
            report[..7].copy_from_slice(&[
                0x07,
                0x08,
                lo,
                hi,
                index as u8,
                count,
                payload.len() as u8,
            ]);
            report[7..7 + payload.len()].copy_from_slice(payload);
            report
        })
}

fn play_haptics_bridge(bridge: &mut impl BridgeTransport, amplitude: i8) -> Result<(), String> {
    let _scheduling = AudioScheduling::start();
    let start = Instant::now();
    for packet in 0..TOTAL_PACKETS {
        let deadline = start
            + Duration::from_nanos(
                packet as u64 * (1_000_000_000 * FRAMES_PER_PACKET / SAMPLE_RATE),
            );
        wait_for_packet(deadline);
        for report in fragments(&compact_frame(packet, amplitude), packet as u16) {
            bridge.write_report(report)?;
        }
    }
    Ok(())
}

fn wait_for_packet(deadline: Instant) {
    let spin = Duration::from_micros(700);
    if let Some(sleep) = deadline
        .saturating_duration_since(Instant::now())
        .checked_sub(spin)
    {
        thread::sleep(sleep);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

fn play_haptics_render(endpoint: &Endpoint, amplitude: i8) -> Result<(), String> {
    let render = Render::open(endpoint, 80).map_err(|error| error.message())?;
    let format = render.format;
    if format.channels < 4 {
        return Err(format!(
            "Test haptics requires a 4-channel bridge audio endpoint; '{}' exposes {} channel(s).",
            endpoint.name, format.channels,
        ));
    }
    let packet_frames = ((f64::from(format.rate) * FRAMES_PER_PACKET as f64 / SAMPLE_RATE as f64)
        .round_ties_even() as usize)
        .max(1);
    let mut pcm = VecDeque::with_capacity(TOTAL_PACKETS * packet_frames * format.frame_bytes);
    let mut frame = vec![0; format.frame_bytes];
    for packet in 0..TOTAL_PACKETS {
        let [left, right] = pulse(packet, amplitude).map(|sample| f32::from(sample) / 127.0);
        format.write_sample(&mut frame, 2, left);
        format.write_sample(&mut frame, 3, right);
        for _ in 0..packet_frames {
            pcm.extend(frame.iter().copied());
        }
    }
    play_buffer(&render, &mut pcm, Duration::from_secs(2)).map_err(|error| error.message())?;
    thread::sleep(Duration::from_millis(120));
    eprintln!("status: test-haptics-played '{}'", endpoint.name);
    Ok(())
}

pub(super) fn play_buffer(
    render: &Render,
    queue: &mut VecDeque<u8>,
    timeout: Duration,
) -> windows::core::Result<()> {
    let _scheduling = AudioScheduling::start();
    render.write(queue, false)?;
    render.start()?;
    let deadline = Instant::now() + timeout;
    while !queue.is_empty() || !render.is_drained()? {
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(5));
        render.write(queue, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_preroll_stereo_pulse_tail_and_fragment_headers() {
        assert_eq!(compact_frame(0, 72), [0; 264]);
        assert_eq!(compact_frame(42, 72), [0; 264]);
        assert_eq!(compact_frame(3, 72)[..4], [184, 72, 184, 72]);
        assert_eq!(compact_frame(4, 72)[..4], [72, 184, 72, 184]);
        let sample = compact_frame(3, 72);
        let reports: Vec<_> = fragments(&sample, 0x302).collect();
        assert_eq!(reports.len(), 5);
        assert_eq!(&reports[0][..7], &[7, 8, 2, 3, 0, 5, 57]);
        assert_eq!(&reports[4][..7], &[7, 8, 2, 3, 4, 5, 36]);
        let reconstructed: Vec<u8> = reports
            .iter()
            .flat_map(|report| report[7..7 + usize::from(report[6])].iter().copied())
            .collect();
        assert_eq!(reconstructed, sample);
    }
}
