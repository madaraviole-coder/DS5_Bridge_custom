use super::endpoints::{Endpoint, TaskMemory};
use std::collections::VecDeque;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{ptr, slice};
use windows::core::{w, Error, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_FAILED};
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVE_FORMAT_PCM,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority,
    CreateEventW, WaitForSingleObject, AVRT_PRIORITY_HIGH,
};

const IEEE_FLOAT: u16 = 3;
const EXTENSIBLE: u16 = 0xfffe;
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

pub struct AudioScheduling {
    task: Option<HANDLE>,
    high_resolution: bool,
}

impl AudioScheduling {
    pub fn start() -> Self {
        let high_resolution = unsafe { timeBeginPeriod(1) } == 0;
        let task = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0) }.ok();
        if let Some(task) = task {
            unsafe {
                let _ = AvSetMmThreadPriority(task, AVRT_PRIORITY_HIGH);
            }
        }
        Self {
            task,
            high_resolution,
        }
    }
}

impl Drop for AudioScheduling {
    fn drop(&mut self) {
        unsafe {
            if let Some(task) = self.task {
                let _ = AvRevertMmThreadCharacteristics(task);
            }
            if self.high_resolution {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct Format {
    pub rate: u32,
    pub channels: usize,
    pub bits: u16,
    pub frame_bytes: usize,
    float: bool,
}

impl Format {
    // The pointer comes from WASAPI's GetMixFormat or an initialized WAVEFORMATEX.
    unsafe fn from_wave(wave: *const WAVEFORMATEX) -> windows::core::Result<Self> {
        let header = unsafe { wave.read_unaligned() };
        let tag = header.wFormatTag;
        let float = match tag {
            IEEE_FLOAT => true,
            EXTENSIBLE if header.cbSize >= 22 => {
                let format = unsafe { wave.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
                let subtype = format.SubFormat;
                if subtype != SUBTYPE_FLOAT && subtype != SUBTYPE_PCM {
                    return Err(AUDCLNT_E_UNSUPPORTED_FORMAT.into());
                }
                subtype == SUBTYPE_FLOAT
            }
            value if value == WAVE_FORMAT_PCM as u16 => false,
            _ => return Err(AUDCLNT_E_UNSUPPORTED_FORMAT.into()),
        };
        let format = Self {
            rate: header.nSamplesPerSec,
            channels: usize::from(header.nChannels),
            bits: header.wBitsPerSample,
            frame_bytes: usize::from(header.nBlockAlign),
            float,
        };
        if format.rate == 0
            || format.channels == 0
            || !matches!(
                (format.float, format.bits),
                (true, 32) | (false, 16 | 24 | 32)
            )
            || format.frame_bytes < format.channels * format.sample_bytes()
        {
            return Err(AUDCLNT_E_UNSUPPORTED_FORMAT.into());
        }
        Ok(format)
    }

    fn sample_bytes(self) -> usize {
        usize::from(self.bits) / 8
    }

    pub fn encoding(self) -> &'static str {
        if self.float {
            "IeeeFloat"
        } else {
            "Pcm"
        }
    }

    pub fn stereo(self, frame: &[u8]) -> [f32; 2] {
        let width = self.sample_bytes();
        let left = self.sample(&frame[..width]);
        let right = if self.channels > 1 {
            self.sample(&frame[width..width * 2])
        } else {
            left
        };
        [left, right]
    }

    fn sample(self, bytes: &[u8]) -> f32 {
        match (self.float, self.bits) {
            (true, 32) => {
                let value = f32::from_le_bytes(bytes.try_into().unwrap());
                if value.is_finite() {
                    value.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            }
            (_, 16) => i16::from_le_bytes(bytes.try_into().unwrap()) as f32 / 32768.0,
            (_, 24) => i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) as f32 / 2147483648.0,
            (_, 32) => i32::from_le_bytes(bytes.try_into().unwrap()) as f32 / 2147483648.0,
            _ => unreachable!("validated WASAPI sample format"),
        }
    }

    pub fn write_sample(self, frame: &mut [u8], channel: usize, sample: f32) {
        let sample = sample.clamp(-1.0, 1.0);
        let width = self.sample_bytes();
        let bytes = &mut frame[channel * width..][..width];
        match (self.float, self.bits) {
            (true, 32) => bytes.copy_from_slice(&sample.to_le_bytes()),
            (_, 16) => {
                bytes.copy_from_slice(&((sample * 32767.0).round_ties_even() as i16).to_le_bytes())
            }
            (_, 24) => bytes.copy_from_slice(
                &((sample * 8388607.0).round_ties_even() as i32).to_le_bytes()[..3],
            ),
            (_, 32) => bytes
                .copy_from_slice(&((sample * 2147483647.0).round_ties_even() as i32).to_le_bytes()),
            _ => unreachable!("validated WASAPI sample format"),
        }
    }
}

pub struct Capture {
    reader: IAudioCaptureClient,
    client: IAudioClient,
    event: OwnedHandle,
    pub format: Format,
    pub buffer_frames: u32,
}

impl Capture {
    pub fn open(endpoint: &Endpoint, loopback: bool) -> windows::core::Result<Self> {
        let client: IAudioClient = unsafe { endpoint.device.Activate(CLSCTX_ALL, None)? };
        let wave = TaskMemory(unsafe { client.GetMixFormat()? });
        Self::open_client(client, wave.0, loopback)
    }

    pub fn open_client(
        client: IAudioClient,
        wave: *const WAVEFORMATEX,
        loopback: bool,
    ) -> windows::core::Result<Self> {
        let format = unsafe { Format::from_wave(wave)? };
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null())? };
        let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
        let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        if loopback {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        unsafe {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 100_000, 0, wave, None)?;
            client.SetEventHandle(HANDLE(event.as_raw_handle()))?;
            let reader = client.GetService()?;
            let buffer_frames = client.GetBufferSize()?;
            Ok(Self {
                reader,
                client,
                event,
                format,
                buffer_frames,
            })
        }
    }

    pub fn start(&self) -> windows::core::Result<()> {
        unsafe { self.client.Start() }
    }

    pub fn wait(&self, milliseconds: u32) -> windows::core::Result<()> {
        if unsafe { WaitForSingleObject(HANDLE(self.event.as_raw_handle()), milliseconds) }
            == WAIT_FAILED
        {
            return Err(Error::from_win32());
        }
        Ok(())
    }

    pub fn drain(
        &mut self,
        mut consume: impl FnMut(Option<&[u8]>, usize),
    ) -> windows::core::Result<()> {
        // Bound each wake so control messages can run even when the endpoint stays busy.
        for _ in 0..32 {
            if unsafe { self.reader.GetNextPacketSize()? } == 0 {
                break;
            }
            let mut data = ptr::null_mut();
            let (mut frames, mut flags) = (0, 0);
            unsafe {
                self.reader
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?
            };
            let packet = CapturePacket {
                reader: &self.reader,
                frames,
            };
            let audio = if frames == 0
                || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0
                || data.is_null()
            {
                None
            } else {
                Some(unsafe {
                    slice::from_raw_parts(data, frames as usize * self.format.frame_bytes)
                })
            };
            consume(audio, frames as usize);
            packet.release()?;
        }
        Ok(())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct CapturePacket<'a> {
    reader: &'a IAudioCaptureClient,
    frames: u32,
}

impl CapturePacket<'_> {
    fn release(self) -> windows::core::Result<()> {
        let result = unsafe { self.reader.ReleaseBuffer(self.frames) };
        // ReleaseBuffer must be called only once, including on failure.
        std::mem::forget(self);
        result
    }
}

impl Drop for CapturePacket<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.reader.ReleaseBuffer(self.frames);
        }
    }
}

pub struct Render {
    writer: IAudioRenderClient,
    client: IAudioClient,
    pub format: Format,
    buffer_frames: u32,
}

impl Render {
    pub fn open(endpoint: &Endpoint, buffer_ms: i64) -> windows::core::Result<Self> {
        let client: IAudioClient = unsafe { endpoint.device.Activate(CLSCTX_ALL, None)? };
        let wave = TaskMemory(unsafe { client.GetMixFormat()? });
        Self::open_client(client, wave.0, buffer_ms, 0)
    }

    pub fn open_float_pcm(
        endpoint: &Endpoint,
        channels: u16,
        rate: u32,
        buffer_ms: i64,
    ) -> windows::core::Result<Self> {
        let client: IAudioClient = unsafe { endpoint.device.Activate(CLSCTX_ALL, None)? };
        let wave = WAVEFORMATEX {
            wFormatTag: IEEE_FLOAT,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(channels) * 4,
            nBlockAlign: channels * 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        Self::open_client(
            client,
            &wave,
            buffer_ms,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        )
    }

    fn open_client(
        client: IAudioClient,
        wave: *const WAVEFORMATEX,
        buffer_ms: i64,
        flags: u32,
    ) -> windows::core::Result<Self> {
        let format = unsafe { Format::from_wave(wave)? };
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                buffer_ms * 10_000,
                0,
                wave,
                None,
            )?;
            let writer = client.GetService()?;
            let buffer_frames = client.GetBufferSize()?;
            Ok(Self {
                writer,
                client,
                format,
                buffer_frames,
            })
        }
    }

    pub fn start(&self) -> windows::core::Result<()> {
        unsafe { self.client.Start() }
    }

    pub fn write(
        &self,
        queue: &mut VecDeque<u8>,
        fill_silence: bool,
    ) -> windows::core::Result<u32> {
        let mut frames = self
            .buffer_frames
            .saturating_sub(unsafe { self.client.GetCurrentPadding()? });
        if !fill_silence {
            frames = frames.min((queue.len() / self.format.frame_bytes) as u32);
        }
        if frames == 0 {
            return Ok(0);
        }
        let queued_frames = (queue.len() / self.format.frame_bytes).min(frames as usize) as u32;
        let buffer = unsafe { self.writer.GetBuffer(frames)? };
        let bytes = frames as usize * self.format.frame_bytes;
        let buffer = unsafe { slice::from_raw_parts_mut(buffer, bytes) };
        for sample in buffer {
            *sample = queue.pop_front().unwrap_or(0);
        }
        unsafe { self.writer.ReleaseBuffer(frames, 0)? };
        Ok(queued_frames)
    }

    pub fn is_drained(&self) -> windows::core::Result<bool> {
        Ok(unsafe { self.client.GetCurrentPadding()? } == 0)
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

pub fn error_reason(code: HRESULT) -> &'static str {
    match code.0 as u32 {
        0x88890004 => "device-invalidated",
        0x88890008 => "unsupported-format",
        0x8889000a => "device-in-use",
        _ => "helper-exit",
    }
}
