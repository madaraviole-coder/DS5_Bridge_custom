use super::endpoints::Endpoints;
use super::playback::play_buffer;
use super::wasapi::Render;
use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;
use std::{ptr, slice};
use windows::core::PCWSTR;
use windows::Win32::Media::MediaFoundation::{
    MFAudioFormat_Float, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Audio,
    MFShutdown, MFStartup, MFSTARTUP_FULL, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_VERSION,
};

pub(super) fn play(
    endpoints: &Endpoints,
    persona: Option<&str>,
    name: Option<&str>,
    default_output: bool,
    path: Option<&str>,
    volume: i32,
) -> Result<(), String> {
    let endpoint = match name {
        Some(name) => endpoints.named_render(name)?,
        None if default_output => endpoints
            .default_render()
            .map_err(|error| error.message())?,
        None => endpoints.bridge_render(persona)?,
    };
    let path = path
        .filter(|path| !path.trim().is_empty())
        .ok_or("Test audio path was not provided.")?;
    if !Path::new(path).is_file() {
        return Err("Test audio file was not found.".to_owned());
    }
    let (channels, rate, mut pcm) = decode(path, volume).map_err(|error| error.message())?;
    let render =
        Render::open_float_pcm(&endpoint, channels, rate, 120).map_err(|error| error.message())?;
    play_buffer(&render, &mut pcm, Duration::from_secs(8)).map_err(|error| error.message())?;
    eprintln!("status: test-tone-played '{}'", endpoint.name);
    Ok(())
}

struct MediaFoundation;

impl MediaFoundation {
    fn start() -> windows::core::Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

fn decode(path: &str, volume: i32) -> windows::core::Result<(u16, u32, VecDeque<u8>)> {
    let _media = MediaFoundation::start()?;
    let path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let gain = volume.clamp(0, 100) as f32 / 100.0;
    let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    unsafe {
        let reader = MFCreateSourceReaderFromURL(PCWSTR(path.as_ptr()), None)?;
        let media_type = MFCreateMediaType()?;
        media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        media_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
        reader.SetCurrentMediaType(stream, None, &media_type)?;
        let format = reader.GetCurrentMediaType(stream)?;
        let channels = format.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as u16;
        let rate = format.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
        let mut pcm = VecDeque::new();
        // The speaker test stops playback after eight seconds.
        let max_bytes = usize::from(channels) * rate as usize * 8 * 4;
        while pcm.len() < max_bytes {
            let (mut flags, mut sample) = (0, None);
            reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if let Some(sample) = sample {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut data, mut length) = (ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut length))?;
                if length > 0 {
                    let bytes = (max_bytes - pcm.len()).min(length as usize);
                    for raw in slice::from_raw_parts(data, bytes).as_chunks::<4>().0 {
                        pcm.extend((f32::from_le_bytes(*raw) * gain).to_le_bytes());
                    }
                }
                buffer.Unlock()?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        Ok((channels, rate, pcm))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_original_speaker_stimulus_without_playback() {
        let _com = super::super::endpoints::ComApartment::start().unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../src/renderer/assets/test-speaker-tone-silence-tail.mp3");
        let (_, rate, tone) = decode(path.to_str().unwrap(), 65).unwrap();
        assert!(rate > 0);
        assert!(tone.iter().any(|sample| *sample != 0));
        let (_, _, muted) = decode(path.to_str().unwrap(), 0).unwrap();
        assert_eq!(tone.len(), muted.len());
        assert!(muted
            .iter()
            .enumerate()
            .all(|(index, sample)| *sample == 0 || (index % 4 == 3 && *sample == 0x80)));
    }
}
