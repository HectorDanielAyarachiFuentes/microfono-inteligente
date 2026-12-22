//! On-demand microphone capture using `cpal` (Bluetooth headset friendly).

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};
use std::sync::{Arc, Mutex};

pub struct AudioRecorder {
    pub sample_rate: u32,
    pub min_duration: f64,
    pub device: String,
    on_level: Option<Arc<dyn Fn(f32) + Send + Sync>>,
    state: Arc<Mutex<RecorderState>>,
}

struct RecorderState {
    stream: Option<Stream>,
    chunks: Vec<f32>,
    native_sample_rate: u32,
}

impl AudioRecorder {
    pub fn new(
        sample_rate: u32,
        min_duration: f64,
        device: String,
        on_level: Option<Arc<dyn Fn(f32) + Send + Sync>>,
    ) -> Self {
        Self {
            sample_rate,
            min_duration,
            device,
            on_level,
            state: Arc::new(Mutex::new(RecorderState {
                stream: None,
                chunks: Vec::new(),
                native_sample_rate: sample_rate,
            })),
        }
    }

    pub fn start(&self) -> Result<(), String> {
        let mut guard = self.state.lock().unwrap();
        // Close any previous stream first.
        guard.stream.take();
        guard.chunks.clear();

        let host = cpal::default_host();
        let device = find_input_device(&host, &self.device)?;

        let default_cfg = device
            .default_input_config()
            .map_err(|e| format!("Failed to query input config: {e}"))?;
        let sample_format = default_cfg.sample_format();

        // Prefer target sample_rate if supported by device, else use device default and resample on stop().
        let chosen_rate = device
            .supported_input_configs()
            .ok()
            .and_then(|mut ranges| {
                ranges.find(|r| {
                    r.min_sample_rate() <= self.sample_rate
                        && r.max_sample_rate() >= self.sample_rate
                })
            })
            .map(|_| self.sample_rate)
            .unwrap_or_else(|| default_cfg.sample_rate());

        let channels = default_cfg.channels().max(1);
        let config = StreamConfig {
            channels,
            sample_rate: chosen_rate,
            buffer_size: cpal::BufferSize::Default,
        };

        guard.native_sample_rate = chosen_rate;
        let state_ref = Arc::clone(&self.state);
        let on_level = self.on_level.clone();
        let ch_count = channels as usize;

        let push_mono = move |mono: Vec<f32>| {
            if mono.is_empty() {
                return;
            }
            let sum_sq: f32 = mono.iter().map(|s| s * s).sum();
            let rms = (sum_sq / mono.len() as f32).sqrt();
            {
                let mut st = state_ref.lock().unwrap();
                if st.stream.is_none() {
                    return;
                }
                st.chunks.extend_from_slice(&mono);
            }
            if let Some(cb) = &on_level {
                let level = (rms * 6.0).min(1.0);
                cb(level);
            }
        };

        let err_fn = |err| {
            eprintln!("cpal audio stream error: {err}");
        };

        let stream = match sample_format {
            SampleFormat::F32 => device
                .build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        let mono = downmix_f32(data, ch_count);
                        push_mono(mono);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to open f32 input stream: {e}"))?,
            SampleFormat::I16 => device
                .build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        let mono = downmix_i16(data, ch_count);
                        push_mono(mono);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to open i16 input stream: {e}"))?,
            SampleFormat::U16 => device
                .build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        let mono = downmix_u16(data, ch_count);
                        push_mono(mono);
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to open u16 input stream: {e}"))?,
            other => {
                return Err(format!("Unsupported microphone sample format: {other:?}"));
            }
        };

        stream
            .play()
            .map_err(|e| format!("Failed to start audio stream: {e}"))?;
        guard.stream = Some(stream);
        Ok(())
    }

    pub fn stop(&self) -> Option<Vec<f32>> {
        let (chunks, native_rate) = {
            let mut guard = self.state.lock().unwrap();
            guard.stream.take();
            let data = std::mem::take(&mut guard.chunks);
            (data, guard.native_sample_rate)
        };
        finalize_audio(chunks, native_rate, self.sample_rate, self.min_duration)
    }

    pub fn cancel(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.stream.take();
        guard.chunks.clear();
    }
}

pub fn find_input_device(host: &cpal::Host, selector: &str) -> Result<Device, String> {
    let sel = selector.trim();
    if sel.is_empty() {
        return host
            .default_input_device()
            .ok_or_else(|| "No default input audio device found".to_string());
    }
    let devices: Vec<Device> = host
        .input_devices()
        .map_err(|e| format!("Failed to list input devices: {e}"))?
        .collect();
    if let Ok(idx) = sel.parse::<usize>() {
        if let Some(dev) = devices.into_iter().nth(idx) {
            return Ok(dev);
        }
        return Err(format!("No input audio device at index {idx}"));
    }
    let needle = sel.to_lowercase();
    for dev in devices {
        if let Ok(desc) = dev.description() {
            if desc.name().to_lowercase().contains(&needle) {
                return Ok(dev);
            }
        }
    }
    Err(format!("No input audio device matching {selector:?}"))
}

fn downmix_f32(data: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return data.to_vec();
    }
    data.chunks_exact(channels).map(|f| f[0]).collect()
}

fn downmix_i16(data: &[i16], channels: usize) -> Vec<f32> {
    data.chunks_exact(channels)
        .map(|f| f[0] as f32 / 32768.0)
        .collect()
}

fn downmix_u16(data: &[u16], channels: usize) -> Vec<f32> {
    data.chunks_exact(channels)
        .map(|f| (f[0] as f32 - 32768.0) / 32768.0)
        .collect()
}

pub fn resample_linear(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate || samples.is_empty() || from_rate == 0 {
        return samples.to_vec();
    }
    let out_len = ((samples.len() as f64) * (to_rate as f64) / (from_rate as f64)).round() as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let ratio = (from_rate as f64) / (to_rate as f64);
    let last_idx = samples.len() - 1;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = (i as f64) * ratio;
        let idx = (pos.floor() as usize).min(last_idx);
        let frac = (pos - idx as f64) as f32;
        let s0 = samples[idx];
        let s1 = samples[(idx + 1).min(last_idx)];
        out.push(s0 + (s1 - s0) * frac);
    }
    out
}

/// Resample if needed, discard too-short or silent clips, and boost quiet Bluetooth HFP audio.
pub fn finalize_audio(
    raw: Vec<f32>,
    native_rate: u32,
    target_rate: u32,
    min_duration: f64,
) -> Option<Vec<f32>> {
    if raw.is_empty() {
        return None;
    }
    let mut audio = if native_rate != target_rate {
        resample_linear(&raw, native_rate, target_rate)
    } else {
        raw
    };
    let duration = audio.len() as f64 / target_rate as f64;
    if duration < min_duration {
        return None;
    }
    let peak = audio
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
    let mean_sq = audio.iter().map(|&s| s * s).sum::<f32>() / audio.len() as f32;
    let rms = mean_sq.sqrt();
    if peak < 1e-5 || rms < 1e-4 {
        return None;
    }
    // Boost quiet microphone input (common on Bluetooth HFP) so Silero VAD catches soft speech.
    if peak > 0.003 && peak < 0.25 {
        let gain = (0.4 / peak).min(4.0);
        for s in &mut audio {
            *s = (*s * gain).clamp(-1.0, 1.0);
        }
    }
    Some(audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discards_short_or_silent_and_boosts_quiet() {
        // 0.1s < 0.25s -> None
        assert!(finalize_audio(vec![0.1; 1600], 16000, 16000, 0.25).is_none());
        // Silent -> None
        assert!(finalize_audio(vec![0.0; 8000], 16000, 16000, 0.25).is_none());
        // Valid quiet 0.5s -> boosted
        let out = finalize_audio(vec![0.05; 8000], 16000, 16000, 0.25).unwrap();
        assert_eq!(out.len(), 8000);
        let peak = out.iter().fold(0.0f32, |a, &s| a.max(s.abs()));
        assert!(peak > 0.15);
    }

    #[test]
    fn resamples_48k_to_16k() {
        let input = vec![0.25; 48000];
        let out = resample_linear(&input, 48000, 16000);
        assert_eq!(out.len(), 16000);
        assert!((out[100] - 0.25).abs() < 1e-5);
    }
}
