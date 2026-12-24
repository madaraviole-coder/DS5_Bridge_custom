use super::wasapi::Format;
use super::{escape_status, option};
use std::fs::{self, File};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

pub(super) struct RawDump {
    output: BufWriter<File>,
    frame_bytes: usize,
    frames: u32,
    limit: u32,
}

impl RawDump {
    pub(super) fn open(args: &[String], format: Format, only: bool) -> io::Result<Option<Self>> {
        let path = option(args, "--raw-capture-dump-path")
            .map(str::to_owned)
            .or_else(|| std::env::var("DS5_BRIDGE_AUDIO_HELPER_RAW_CAPTURE_DUMP").ok())
            .filter(|path| !path.trim().is_empty());
        let Some(path) = path else { return Ok(None) };
        let seconds = option(args, "--raw-capture-dump-seconds")
            .map(str::to_owned)
            .or_else(|| std::env::var("DS5_BRIDGE_AUDIO_HELPER_RAW_CAPTURE_DUMP_SECONDS").ok())
            .and_then(|seconds| seconds.parse::<u32>().ok())
            .filter(|seconds| *seconds > 0)
            .unwrap_or(20);
        let path = std::path::absolute(Path::new(&path))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = BufWriter::new(File::create(&path)?);
        // Classic WAVEFORMATEX with no extension. Preserve the captured frame bytes.
        let tag: u16 = if format.encoding() == "IeeeFloat" {
            3
        } else {
            1
        };
        let block = format.frame_bytes as u16;
        output.write_all(b"RIFF\0\0\0\0WAVEfmt ")?;
        output.write_all(&16u32.to_le_bytes())?;
        output.write_all(&tag.to_le_bytes())?;
        output.write_all(&(format.channels as u16).to_le_bytes())?;
        output.write_all(&format.rate.to_le_bytes())?;
        output.write_all(&(format.rate * u32::from(block)).to_le_bytes())?;
        output.write_all(&block.to_le_bytes())?;
        output.write_all(&format.bits.to_le_bytes())?;
        output.write_all(b"data\0\0\0\0")?;
        eprintln!(
            "status: raw-capture-dump-started path='{}' seconds={seconds} dumpOnly={}",
            escape_status(&path.display().to_string()),
            u8::from(only)
        );
        let max_frames = (u32::MAX - 37) / u32::from(block);
        let limit = seconds.saturating_mul(format.rate).min(max_frames);
        Ok(Some(Self {
            output,
            frame_bytes: format.frame_bytes,
            frames: 0,
            limit,
        }))
    }

    pub(super) fn complete(&self) -> bool {
        self.frames >= self.limit
    }

    pub(super) fn capture(&mut self, bytes: Option<&[u8]>, frames: usize) -> io::Result<()> {
        let frames = frames.min((self.limit - self.frames) as usize);
        if frames == 0 {
            return Ok(());
        }
        let count = frames * self.frame_bytes;
        if let Some(bytes) = bytes {
            self.output.write_all(&bytes[..count])?;
        } else {
            let silence = [0; 4096];
            let mut remaining = count;
            while remaining > 0 {
                let chunk = remaining.min(silence.len());
                self.output.write_all(&silence[..chunk])?;
                remaining -= chunk;
            }
        }
        self.frames += frames as u32;
        if self.complete() {
            self.finish()?;
            eprintln!(
                "status: raw-capture-dump-limit-reached frames={}",
                self.frames
            );
        }
        Ok(())
    }

    pub(super) fn finish(&mut self) -> io::Result<()> {
        let data_bytes = self.frames * self.frame_bytes as u32;
        if data_bytes % 2 != 0 {
            self.output
                .seek(SeekFrom::Start(44 + u64::from(data_bytes)))?;
            self.output.write_all(&[0])?;
        }
        self.output.seek(SeekFrom::Start(4))?;
        self.output
            .write_all(&(36 + data_bytes + data_bytes % 2).to_le_bytes())?;
        self.output.seek(SeekFrom::Start(40))?;
        self.output.write_all(&data_bytes.to_le_bytes())?;
        self.output.flush()
    }
}

impl Drop for RawDump {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}
