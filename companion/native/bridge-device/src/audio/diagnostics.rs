use std::ffi::c_void;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::ptr::NonNull;
use std::time::Instant;

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 512;
const OPUS_FRAMES: usize = 480;
const OPUS_BYTES: usize = 200;
const REPORT_BYTES: usize = 264;

unsafe extern "C" {
    fn opus_encoder_create(
        rate: i32,
        channels: i32,
        application: i32,
        error: *mut i32,
    ) -> *mut c_void;
    fn opus_encoder_destroy(encoder: *mut c_void);
    fn opus_encoder_ctl(encoder: *mut c_void, request: i32, ...) -> i32;
    fn opus_encode_float(
        encoder: *mut c_void,
        pcm: *const f32,
        frames: i32,
        packet: *mut u8,
        capacity: i32,
    ) -> i32;
}

struct Encoder(NonNull<c_void>);

impl Encoder {
    fn new() -> Result<Self, String> {
        const APPLICATION_AUDIO: i32 = 2049;
        const SET_BITRATE: i32 = 4002;
        const SET_VBR: i32 = 4006;
        const SET_COMPLEXITY: i32 = 4010;
        let mut error = 0;
        let raw =
            unsafe { opus_encoder_create(SAMPLE_RATE as i32, 2, APPLICATION_AUDIO, &mut error) };
        let encoder = Self(
            NonNull::new(raw).ok_or_else(|| format!("Opus initialization failed ({error})."))?,
        );
        for (request, value) in [(SET_BITRATE, 160_000), (SET_VBR, 0), (SET_COMPLEXITY, 0)] {
            let error = unsafe { opus_encoder_ctl(encoder.0.as_ptr(), request, value) };
            if error != 0 {
                return Err(format!("Opus configuration failed ({error})."));
            }
        }
        Ok(encoder)
    }

    fn silence(&mut self, packet: &mut [u8]) -> io::Result<()> {
        let silence = [0.0; OPUS_FRAMES * 2];
        let bytes = unsafe {
            opus_encode_float(
                self.0.as_ptr(),
                silence.as_ptr(),
                OPUS_FRAMES as i32,
                packet.as_mut_ptr(),
                OPUS_BYTES as i32,
            )
        };
        if bytes < 0 {
            return Err(io::Error::other(format!("Opus encoding failed ({bytes}).")));
        }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { opus_encoder_destroy(self.0.as_ptr()) };
    }
}

pub(super) struct Diagnostics {
    encoder: Encoder,
    block: [[f32; 2]; BLOCK_FRAMES],
    used: usize,
    credit: u32,
    stdout: bool,
    dump: Option<BufWriter<File>>,
    dump_limit: usize,
    stats: bool,
    callbacks: u64,
    captured_frames: u64,
    rendered_frames: u64,
    reports: usize,
    started: Instant,
    last_callback: Option<Instant>,
    max_gap_us: u128,
    gaps_over_ms: [u64; 3],
    next_stats: Instant,
}

impl Diagnostics {
    pub(super) fn open(
        stdout: bool,
        path: Option<&str>,
        limit: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let path = path
            .map(str::to_owned)
            .or_else(|| std::env::var("DS5_BRIDGE_AUDIO_HELPER_FRAME_DUMP").ok());
        let stats = std::env::var("DS5_BRIDGE_AUDIO_HELPER_DIAGNOSTICS").as_deref() == Ok("1");
        if !stdout && path.is_none() && !stats {
            return Ok(None);
        }
        let limit = limit
            .map(str::to_owned)
            .or_else(|| std::env::var("DS5_BRIDGE_AUDIO_HELPER_FRAME_DUMP_LIMIT").ok());
        let dump = path
            .map(File::create)
            .transpose()
            .map_err(|error| error.to_string())?
            .map(BufWriter::new);
        let started = Instant::now();
        Ok(Some(Self {
            encoder: Encoder::new()?,
            block: [[0.0; 2]; BLOCK_FRAMES],
            used: 0,
            credit: 0,
            stdout,
            dump,
            dump_limit: limit
                .and_then(|limit| limit.parse::<i32>().ok())
                .map_or(18_000, |limit| limit.max(0) as usize),
            stats,
            callbacks: 0,
            captured_frames: 0,
            rendered_frames: 0,
            reports: 0,
            started,
            last_callback: None,
            max_gap_us: 0,
            gaps_over_ms: [0; 3],
            next_stats: started + std::time::Duration::from_secs(1),
        }))
    }

    pub(super) fn callback(&mut self, frames: usize) {
        self.callbacks += 1;
        self.captured_frames += frames as u64;
        if self.stats {
            let now = Instant::now();
            if let Some(last) = self.last_callback.replace(now) {
                let gap = now.duration_since(last).as_micros();
                self.max_gap_us = self.max_gap_us.max(gap);
                for (count, cutoff) in self.gaps_over_ms.iter_mut().zip([12_000, 16_000, 20_000]) {
                    *count += u64::from(gap > cutoff);
                }
            }
            if now >= self.next_stats {
                self.print_stats();
                self.next_stats = now + std::time::Duration::from_secs(1);
            }
        }
    }

    pub(super) fn rendered(&mut self, frames: u32) {
        self.rendered_frames += u64::from(frames);
    }

    pub(super) fn sample(&mut self, sample: [f32; 2], rate: u32) -> io::Result<()> {
        self.credit += SAMPLE_RATE;
        while self.credit >= rate {
            self.credit -= rate;
            self.block[self.used] = sample;
            self.used += 1;
            if self.used == BLOCK_FRAMES {
                self.used = 0;
                self.write_report()?;
            }
        }
        Ok(())
    }

    fn write_report(&mut self) -> io::Result<()> {
        let report = Self::encode(&self.block, &mut self.encoder)?;
        if self.stdout {
            let mut output = io::stdout().lock();
            output.write_all(&report)?;
            output.flush()?;
        }
        if let Some(dump) = &mut self.dump {
            if self.reports < self.dump_limit {
                dump.write_all(&report)?;
            }
        }
        self.reports += 1;
        Ok(())
    }

    fn encode(
        block: &[[f32; 2]; BLOCK_FRAMES],
        encoder: &mut Encoder,
    ) -> io::Result<[u8; REPORT_BYTES + 2]> {
        let mut report = [0; REPORT_BYTES + 2];
        report[..2].copy_from_slice(&(REPORT_BYTES as u16).to_le_bytes());
        for (bucket, stereo) in report[2..66].as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let start = bucket * 16 + 7;
            for (channel, byte) in stereo.iter_mut().enumerate() {
                let value = (block[start][channel] + block[start + 1][channel]) * 0.5;
                *byte = (value.clamp(-1.0, 1.0) * 127.0).round_ties_even() as i8 as u8;
            }
        }
        encoder.silence(&mut report[66..])?;
        Ok(report)
    }

    pub(super) fn finish(&mut self) -> io::Result<()> {
        if let Some(dump) = &mut self.dump {
            dump.flush()?;
        }
        if self.stats {
            self.print_stats();
        }
        Ok(())
    }

    fn print_stats(&self) {
        let transport = if self.stdout { "stdout" } else { "mirror" };
        let [gap12, gap16, gap20] = self.gaps_over_ms;
        eprintln!(
            "stage=helper transport={transport} intervalMs={} callbacks={} capturedFrames={} renderedFrames={} encodedReports={} writtenReports={} droppedReports=0 captureGapMaxUs={} captureGapOver12ms={gap12} captureGapOver16ms={gap16} captureGapOver20ms={gap20}",
            self.started.elapsed().as_millis(), self.callbacks, self.captured_frames, self.rendered_frames, self.reports, self.reports, self.max_gap_us,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn opus_packet_get_nb_samples(packet: *const u8, len: i32, rate: i32) -> i32;
    }

    #[test]
    fn writes_legacy_haptics_frame_with_silent_opus_speaker_packet() {
        let mut block = [[0.0, 0.0]; BLOCK_FRAMES];
        block[7] = [1.0, -1.0];
        let mut encoder = Encoder::new().unwrap();
        let frame = Diagnostics::encode(&block, &mut encoder).unwrap();
        assert_eq!(&frame[..4], &[8, 1, 64, 192]);
        assert!(frame[4..66].iter().all(|sample| *sample == 0));
        let samples = unsafe {
            opus_packet_get_nb_samples(frame[66..].as_ptr(), OPUS_BYTES as i32, SAMPLE_RATE as i32)
        };
        assert_eq!(samples, OPUS_FRAMES as i32);
    }
}
