//! Cross-platform 16 kHz / 16-bit / mono PCM audio capture (mic + system loopback) via `cpal`,
//! streaming WAV writer, VAD helpers, and WAV validation.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

pub const SAMPLE_RATE: u32 = 16_000;
pub const CHANNELS: u16 = 1;
pub const BITS_PER_SAMPLE: u16 = 16;
pub const SAMPLE_WIDTH: u16 = BITS_PER_SAMPLE / 8;
pub const BLOCK_ALIGN: u16 = CHANNELS * SAMPLE_WIDTH;
pub const AVG_BYTES_PER_SEC: u32 = SAMPLE_RATE * (BLOCK_ALIGN as u32);
pub const CHUNK_MS: usize = 50;
pub const CHUNK_BYTES: usize = (AVG_BYTES_PER_SEC as usize * CHUNK_MS) / 1000; // 1600 bytes (50 ms)

/// Real-time normalized microphone level & recent energy history for waveform rendering.
pub struct AudioMeter {
    latest_rms_bits: AtomicU32,
    history: Mutex<[f32; 16]>,
}

impl Default for AudioMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioMeter {
    pub fn new() -> Self {
        Self {
            latest_rms_bits: AtomicU32::new(0.0f32.to_bits()),
            history: Mutex::new([0.0; 16]),
        }
    }

    pub fn reset(&self) {
        self.latest_rms_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        if let Ok(mut h) = self.history.lock() {
            *h = [0.0; 16];
        }
    }

    pub fn push_pcm(&self, pcm_le: &[u8]) {
        // Slice into ~10ms (320-byte) sub-windows so the waveform reacts fluidly.
        let sub_bytes = 320usize;
        let mut latest = 0.0f32;
        if let Ok(mut hist) = self.history.lock() {
            for sub in pcm_le.chunks(sub_bytes) {
                let level = pcm_perceptual_level(sub);
                hist.rotate_left(1);
                hist[15] = level;
                latest = level;
            }
        } else {
            latest = pcm_perceptual_level(pcm_le);
        }
        self.latest_rms_bits.store(latest.to_bits(), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> (f32, [f32; 16]) {
        let rms = f32::from_bits(self.latest_rms_bits.load(Ordering::Relaxed));
        let hist = self.history.lock().map(|h| *h).unwrap_or([rms; 16]);
        (rms, hist)
    }
}

/// Raw normalized RMS (0.0..1.0) of 16-bit little-endian PCM bytes.
pub fn pcm_rms(pcm_le: &[u8]) -> f32 {
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    for pair in pcm_le.chunks_exact(2) {
        let sample = i16::from_le_bytes([pair[0], pair[1]]) as f64 / 32768.0;
        sum_sq += sample * sample;
        count += 1;
    }
    if count == 0 {
        return 0.0;
    }
    (sum_sq / count as f64).sqrt() as f32
}

pub fn pcm_has_speech(pcm_le: &[u8], threshold: f32) -> bool {
    pcm_rms(pcm_le) >= threshold
}

fn pcm_perceptual_level(pcm_le: &[u8]) -> f32 {
    let rms = pcm_rms(pcm_le);
    let gated = (rms - 0.004).max(0.0);
    (gated * 10.0).powf(0.58).clamp(0.0, 1.0)
}

/// Streaming linear resampler + mono downmixer outputting 16 kHz / 16-bit mono PCM in `CHUNK_BYTES`.
pub struct StreamingPcmResampler {
    src_rate: u32,
    channels: usize,
    step: f64,
    phase: f64,
    prev_mono: f32,
    has_prev: bool,
    pending: Vec<u8>,
}

impl StreamingPcmResampler {
    pub fn new(src_rate: u32, channels: u16) -> Self {
        let ch = (channels as usize).max(1);
        let rate = src_rate.max(1);
        Self {
            src_rate: rate,
            channels: ch,
            step: rate as f64 / SAMPLE_RATE as f64,
            phase: 0.0,
            prev_mono: 0.0,
            has_prev: false,
            pending: Vec::with_capacity(CHUNK_BYTES * 2),
        }
    }

    #[inline]
    fn push_output_sample(&mut self, mono: f32) {
        let clamped = mono.clamp(-1.0, 1.0);
        let s = (clamped * 32767.0).round() as i16;
        self.pending.extend_from_slice(&s.to_le_bytes());
    }

    pub fn push_f32(&mut self, interleaved: &[f32], mut on_chunk: impl FnMut(Vec<u8>)) {
        if interleaved.is_empty() {
            return;
        }
        if self.src_rate == SAMPLE_RATE && self.channels == 1 {
            for &s in interleaved {
                self.push_output_sample(s);
            }
            self.drain_chunks(&mut on_chunk);
            return;
        }

        let inv_ch = 1.0 / self.channels as f32;
        for frame in interleaved.chunks_exact(self.channels) {
            let mut sum = 0.0f32;
            for &s in frame {
                sum += s;
            }
            let cur = sum * inv_ch;

            if !self.has_prev {
                self.prev_mono = cur;
                self.has_prev = true;
                self.push_output_sample(cur);
                self.phase = self.step;
                continue;
            }

            while self.phase <= 1.0 {
                let t = self.phase as f32;
                let interp = self.prev_mono + (cur - self.prev_mono) * t;
                self.push_output_sample(interp);
                self.phase += self.step;
            }
            self.phase -= 1.0;
            self.prev_mono = cur;
        }
        self.drain_chunks(&mut on_chunk);
    }

    pub fn push_i16(&mut self, interleaved: &[i16], mut on_chunk: impl FnMut(Vec<u8>)) {
        if interleaved.is_empty() {
            return;
        }
        if self.src_rate == SAMPLE_RATE && self.channels == 1 {
            for &s in interleaved {
                self.pending.extend_from_slice(&s.to_le_bytes());
            }
            self.drain_chunks(&mut on_chunk);
            return;
        }
        let inv_ch = 1.0 / (self.channels as f32 * 32768.0);
        for frame in interleaved.chunks_exact(self.channels) {
            let mut sum = 0.0f32;
            for &s in frame {
                sum += s as f32;
            }
            let cur = sum * inv_ch;
            if !self.has_prev {
                self.prev_mono = cur;
                self.has_prev = true;
                self.push_output_sample(cur);
                self.phase = self.step;
                continue;
            }
            while self.phase <= 1.0 {
                let t = self.phase as f32;
                let interp = self.prev_mono + (cur - self.prev_mono) * t;
                self.push_output_sample(interp);
                self.phase += self.step;
            }
            self.phase -= 1.0;
            self.prev_mono = cur;
        }
        self.drain_chunks(&mut on_chunk);
    }

    pub fn push_u16(&mut self, interleaved: &[u16], on_chunk: impl FnMut(Vec<u8>)) {
        let mut buf = Vec::with_capacity(interleaved.len());
        for &s in interleaved {
            buf.push((s as f32 - 32768.0) / 32768.0);
        }
        self.push_f32(&buf, on_chunk);
    }

    fn drain_chunks(&mut self, on_chunk: &mut impl FnMut(Vec<u8>)) {
        while self.pending.len() >= CHUNK_BYTES {
            let tail = self.pending.split_off(CHUNK_BYTES);
            let chunk = std::mem::replace(&mut self.pending, tail);
            on_chunk(chunk);
        }
    }

    pub fn flush_tail(&mut self, mut on_chunk: impl FnMut(Vec<u8>)) {
        self.drain_chunks(&mut on_chunk);
        if !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            on_chunk(chunk);
        }
    }
}

fn pick_stream_config(device: &cpal::Device, is_loopback: bool) -> Result<(StreamConfig, SampleFormat), String> {
    if is_loopback {
        if let Ok(def) = device.default_output_config() {
            return Ok((def.config(), def.sample_format()));
        }
    }
    if let Ok(configs) = device.supported_input_configs() {
        let mut best: Option<(StreamConfig, SampleFormat, u32)> = None;
        for range in configs {
            let fmt = range.sample_format();
            let min_r = range.min_sample_rate().0;
            let max_r = range.max_sample_rate().0;
            let rate = if min_r <= SAMPLE_RATE && SAMPLE_RATE <= max_r {
                SAMPLE_RATE
            } else {
                max_r.min(48_000).max(min_r)
            };
            let cfg = range.with_sample_rate(cpal::SampleRate(rate)).config();
            let score = if rate == SAMPLE_RATE && cfg.channels == 1 {
                3
            } else if rate == SAMPLE_RATE {
                2
            } else if fmt == SampleFormat::F32 {
                1
            } else {
                0
            };
            if best.as_ref().is_none_or(|b| score > b.2) {
                best = Some((cfg, fmt, score));
            }
        }
        if let Some((cfg, fmt, _)) = best {
            return Ok((cfg, fmt));
        }
    }
    let def = device
        .default_input_config()
        .map_err(|e| format!("Failed to get default audio config: {e}"))?;
    Ok((def.config(), def.sample_format()))
}

fn run_cpal_capture(
    device: cpal::Device,
    is_loopback: bool,
    stop_flag: Arc<AtomicBool>,
    chunk_tx: mpsc::UnboundedSender<Vec<u8>>,
    meter: Option<Arc<AudioMeter>>,
    collect_all: bool,
) -> Result<Vec<u8>, String> {
    let (config, sample_format) = pick_stream_config(&device, is_loopback)?;
    let resampler = Arc::new(Mutex::new(StreamingPcmResampler::new(
        config.sample_rate.0,
        config.channels,
    )));
    let collected = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stream_err = Arc::new(Mutex::new(None::<String>));

    let emit_chunk = {
        let chunk_tx = chunk_tx.clone();
        let meter = meter.clone();
        let collected = collected.clone();
        move |chunk: Vec<u8>| {
            if let Some(ref m) = meter {
                m.push_pcm(&chunk);
            }
            if collect_all {
                if let Ok(mut all) = collected.lock() {
                    all.extend_from_slice(&chunk);
                }
            }
            let _ = chunk_tx.send(chunk);
        }
    };

    let err_slot = stream_err.clone();
    let err_cb = move |err: cpal::StreamError| {
        if let Ok(mut guard) = err_slot.lock() {
            *guard = Some(format!("Audio stream error: {err}"));
        }
    };

    let stream = match sample_format {
        SampleFormat::F32 => {
            let r = resampler.clone();
            let mut emit = emit_chunk.clone();
            device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    if let Ok(mut guard) = r.lock() {
                        guard.push_f32(data, &mut emit);
                    }
                },
                err_cb,
                None,
            )
        }
        SampleFormat::I16 => {
            let r = resampler.clone();
            let mut emit = emit_chunk.clone();
            device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    if let Ok(mut guard) = r.lock() {
                        guard.push_i16(data, &mut emit);
                    }
                },
                err_cb,
                None,
            )
        }
        SampleFormat::U16 => {
            let r = resampler.clone();
            let mut emit = emit_chunk.clone();
            device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    if let Ok(mut guard) = r.lock() {
                        guard.push_u16(data, &mut emit);
                    }
                },
                err_cb,
                None,
            )
        }
        other => return Err(format!("Unsupported audio sample format: {other:?}")),
    }
    .map_err(|e| format!("Failed to build audio input stream: {e}"))?;

    stream
        .play()
        .map_err(|e| format!("Failed to start audio stream: {e}"))?;

    while !stop_flag.load(Ordering::Relaxed) {
        if let Ok(guard) = stream_err.lock() {
            if let Some(ref e) = *guard {
                return Err(e.clone());
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    drop(stream);
    if let Ok(mut guard) = resampler.lock() {
        let mut emit = emit_chunk;
        guard.flush_tail(&mut emit);
    }

    if collect_all {
        let all = collected.lock().map(|g| g.clone()).unwrap_or_default();
        if all.is_empty() {
            return Err("No audio captured from microphone.".to_string());
        }
        Ok(all)
    } else {
        Ok(Vec::new())
    }
}

/// Record 16 kHz / 16-bit / mono PCM audio until `stop_flag` becomes true,
/// streaming raw PCM chunks into `chunk_tx` and returning all PCM bytes.
#[allow(dead_code)]
pub fn capture_pcm_streaming(
    stop_flag: Arc<AtomicBool>,
    chunk_tx: mpsc::UnboundedSender<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    capture_pcm_streaming_metered(stop_flag, chunk_tx, None)
}

/// List available microphone input device names.
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.input_devices()
        .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// List available loopback/monitor candidate device names.
pub fn list_loopback_devices() -> Vec<String> {
    let host = cpal::default_host();
    let mut names = Vec::new();
    #[cfg(windows)]
    if let Some(out) = host.default_output_device() {
        if let Ok(n) = out.name() {
            names.push(format!("{n} (WASAPI Loopback)"));
        }
    }
    if let Ok(inputs) = host.input_devices() {
        for d in inputs {
            if let Ok(n) = d.name() {
                let lower = n.to_ascii_lowercase();
                if lower.contains("monitor")
                    || lower.contains("loopback")
                    || lower.contains("blackhole")
                    || lower.contains("soundflower")
                    || lower.contains("stereo mix")
                {
                    names.push(n);
                }
            }
        }
    }
    names
}

fn find_input_device_by_name(host: &cpal::Host, preferred: Option<&str>) -> Result<cpal::Device, String> {
    if let Some(needle) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        let lower_n = needle.to_ascii_lowercase();
        if let Ok(devs) = host.input_devices() {
            for d in devs {
                if d.name().is_ok_and(|n| n.to_ascii_lowercase().contains(&lower_n)) {
                    return Ok(d);
                }
            }
        }
    }
    host.default_input_device()
        .ok_or_else(|| "No default microphone input device found.".to_string())
}

/// Cross-platform microphone capture updating an optional [`AudioMeter`] in real time.
pub fn capture_pcm_streaming_metered(
    stop_flag: Arc<AtomicBool>,
    chunk_tx: mpsc::UnboundedSender<Vec<u8>>,
    meter: Option<Arc<AudioMeter>>,
) -> Result<Vec<u8>, String> {
    capture_pcm_streaming_metered_with_device(stop_flag, chunk_tx, meter, None)
}

pub fn capture_pcm_streaming_metered_with_device(
    stop_flag: Arc<AtomicBool>,
    chunk_tx: mpsc::UnboundedSender<Vec<u8>>,
    meter: Option<Arc<AudioMeter>>,
    preferred_device: Option<&str>,
) -> Result<Vec<u8>, String> {
    let host = cpal::default_host();
    let device = find_input_device_by_name(&host, preferred_device)?;
    run_cpal_capture(device, false, stop_flag, chunk_tx, meter, true)
}

/// Stream microphone audio without keeping `all_pcm` in RAM (for long meetings).
#[allow(dead_code)]
pub fn capture_mic_stream_unlimited(
    stop_flag: Arc<AtomicBool>,
    chunk_tx: mpsc::UnboundedSender<Vec<u8>>,
    meter: Option<Arc<AudioMeter>>,
) -> Result<(), String> {
    capture_mic_stream_unlimited_with_device(stop_flag, chunk_tx, meter, None)
}

pub fn capture_mic_stream_unlimited_with_device(
    stop_flag: Arc<AtomicBool>,
    chunk_tx: mpsc::UnboundedSender<Vec<u8>>,
    meter: Option<Arc<AudioMeter>>,
    preferred_device: Option<&str>,
) -> Result<(), String> {
    let host = cpal::default_host();
    let device = find_input_device_by_name(&host, preferred_device)?;
    run_cpal_capture(device, false, stop_flag, chunk_tx, meter, false).map(|_| ())
}

/// Find a system loopback audio device (WASAPI output loopback on Windows, monitor/loopback on Unix).
fn find_loopback_device(
    host: &cpal::Host,
    preferred: Option<&str>,
) -> Result<(cpal::Device, bool), String> {
    if let Some(needle) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        let lower_n = needle.to_ascii_lowercase();
        #[cfg(windows)]
        if let Ok(outs) = host.output_devices() {
            for d in outs {
                if d.name().is_ok_and(|n| n.to_ascii_lowercase().contains(&lower_n)) {
                    return Ok((d, true));
                }
            }
        }
        if let Ok(inputs) = host.input_devices() {
            for d in inputs {
                if d.name().is_ok_and(|n| n.to_ascii_lowercase().contains(&lower_n)) {
                    return Ok((d, false));
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(out) = host.default_output_device() {
            return Ok((out, true));
        }
    }
    if let Ok(inputs) = host.input_devices() {
        for dev in inputs {
            if let Ok(name) = dev.name() {
                let lower = name.to_ascii_lowercase();
                if lower.contains("monitor")
                    || lower.contains("loopback")
                    || lower.contains("blackhole")
                    || lower.contains("soundflower")
                    || lower.contains("stereo mix")
                {
                    return Ok((dev, false));
                }
            }
        }
    }
    Err("No system loopback audio device found (install BlackHole on macOS or enable PipeWire/Pulse monitor on Linux for remote audio capture).".to_string())
}

/// Stream system/loopback audio without keeping `all_pcm` in RAM (for remote meeting participants).
#[allow(dead_code)]
pub fn capture_loopback_stream_unlimited(
    stop_flag: Arc<AtomicBool>,
    chunk_tx: mpsc::UnboundedSender<Vec<u8>>,
) -> Result<(), String> {
    capture_loopback_stream_unlimited_with_device(stop_flag, chunk_tx, None)
}

pub fn capture_loopback_stream_unlimited_with_device(
    stop_flag: Arc<AtomicBool>,
    chunk_tx: mpsc::UnboundedSender<Vec<u8>>,
    preferred_device: Option<&str>,
) -> Result<(), String> {
    let host = cpal::default_host();
    let (device, is_output_loopback) = find_loopback_device(&host, preferred_device)?;
    run_cpal_capture(device, is_output_loopback, stop_flag, chunk_tx, None, false).map(|_| ())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChimeKind {
    Start,
    Stop,
    Bookmark,
}

fn synthesize_chime_pcm(kind: ChimeKind) -> Vec<u8> {
    let (f1, f2, ms) = match kind {
        ChimeKind::Start => (587.33f32, 880.0f32, 55usize),
        ChimeKind::Stop => (783.99f32, 523.25f32, 50usize),
        ChimeKind::Bookmark => (987.77f32, 1318.51f32, 65usize),
    };
    let total_samples = (SAMPLE_RATE as usize * ms) / 1000;
    let half = total_samples / 2;
    let mut pcm = Vec::with_capacity(total_samples * 2);
    for i in 0..total_samples {
        let freq = if i < half { f1 } else { f2 };
        let t = i as f32 / SAMPLE_RATE as f32;
        let env = (i as f32 / (total_samples as f32 * 0.15)).min(1.0)
            * (((total_samples - i) as f32) / (total_samples as f32 * 0.25)).min(1.0);
        let sample = ((2.0 * std::f32::consts::PI * freq * t).sin() * env * 0.16 * 32767.0)
            .round() as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    pcm
}

/// Play a tiny non-blocking synthesized audio chime (zero embedded audio assets).
pub fn play_feedback_chime(kind: ChimeKind) {
    let pcm = synthesize_chime_pcm(kind);
    #[cfg(windows)]
    {
        #[link(name = "winmm")]
        extern "system" {
            fn PlaySoundW(psz_sound: *const u8, hmod: *mut std::ffi::c_void, fdw_sound: u32) -> i32;
        }
        const SND_ASYNC: u32 = 0x0001;
        const SND_NODEFAULT: u32 = 0x0002;
        const SND_MEMORY: u32 = 0x0004;
        std::thread::spawn(move || {
            let wav = build_wav_bytes(&pcm);
            unsafe {
                PlaySoundW(
                    wav.as_ptr(),
                    std::ptr::null_mut(),
                    SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
                );
            }
            // Keep buffer alive briefly while PlaySoundW copies/streams asynchronously.
            std::thread::sleep(std::time::Duration::from_millis(120));
        });
    }
    #[cfg(not(windows))]
    {
        std::thread::spawn(move || {
            let host = cpal::default_host();
            let Some(dev) = host.default_output_device() else {
                return;
            };
            let Ok(def) = dev.default_output_config() else {
                return;
            };
            let cfg = def.config();
            let src_samples: Vec<f32> = pcm
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                .collect();
            let out_rate = cfg.sample_rate.0 as f32;
            let ch = cfg.channels as usize;
            let idx = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let idx_cb = idx.clone();
            let stream = match def.sample_format() {
                SampleFormat::F32 => dev.build_output_stream(
                    &cfg,
                    move |data: &mut [f32], _| {
                        for frame in data.chunks_exact_mut(ch) {
                            let pos = idx_cb.fetch_add(1, Ordering::Relaxed);
                            let src_i = ((pos as f32 * SAMPLE_RATE as f32) / out_rate) as usize;
                            let val = src_samples.get(src_i).copied().unwrap_or(0.0);
                            frame.fill(val);
                        }
                    },
                    |_| {},
                    None,
                ),
                _ => return,
            };
            if let Ok(s) = stream {
                let _ = s.play();
                std::thread::sleep(std::time::Duration::from_millis(90));
            }
        });
    }
}

/// Zero-RAM-bloat streaming WAV writer that patches RIFF/data sizes on finish.
pub struct StreamingWavWriter {
    writer: BufWriter<File>,
    data_bytes: u32,
}

impl StreamingWavWriter {
    pub fn create(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
            }
        }
        let file = File::create(path)
            .map_err(|e| format!("Failed to create {}: {e}", path.display()))?;
        let mut writer = BufWriter::with_capacity(16 * 1024, file);
        let header = build_wav_bytes(&[]);
        writer
            .write_all(&header)
            .map_err(|e| format!("Failed writing WAV header: {e}"))?;
        Ok(Self {
            writer,
            data_bytes: 0,
        })
    }

    pub fn write_pcm(&mut self, pcm: &[u8]) -> Result<(), String> {
        if pcm.is_empty() {
            return Ok(());
        }
        self.writer
            .write_all(pcm)
            .map_err(|e| format!("Failed writing WAV samples: {e}"))?;
        self.data_bytes = self.data_bytes.saturating_add(pcm.len() as u32);
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), String> {
        self.writer
            .flush()
            .map_err(|e| format!("Failed flushing WAV writer: {e}"))?;
        let mut file = self
            .writer
            .into_inner()
            .map_err(|e| format!("Failed finalizing WAV file: {e}"))?;
        let riff_len = 36u32.saturating_add(self.data_bytes);
        file.seek(SeekFrom::Start(4))
            .map_err(|e| format!("WAV seek failed: {e}"))?;
        file.write_all(&riff_len.to_le_bytes())
            .map_err(|e| format!("WAV size patch failed: {e}"))?;
        file.seek(SeekFrom::Start(40))
            .map_err(|e| format!("WAV data seek failed: {e}"))?;
        file.write_all(&self.data_bytes.to_le_bytes())
            .map_err(|e| format!("WAV data patch failed: {e}"))?;
        Ok(())
    }
}

/// Build a complete 16 kHz / 16-bit / mono PCM WAV byte buffer from raw PCM samples.
pub fn build_wav_bytes(pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let riff_len = 36u32.saturating_add(data_len);
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&AVG_BYTES_PER_SEC.to_le_bytes());
    out.extend_from_slice(&BLOCK_ALIGN.to_le_bytes());
    out.extend_from_slice(&BITS_PER_SAMPLE.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

pub fn save_wav(path: &Path, pcm: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }
    let wav = build_wav_bytes(pcm);
    fs::write(path, wav).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

/// Validate a WAV file is 16 kHz / 16-bit / mono PCM and return `(pcm_bytes, full_wav_bytes)`.
pub fn read_validated_wav(path: &Path) -> Result<(Vec<u8>, Vec<u8>), String> {
    let wav = fs::read(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err(format!("{} is not a valid RIFF/WAVE file.", path.display()));
    }

    let mut pos = 12usize;
    let mut fmt_ok = false;
    let mut pcm_data: Option<Vec<u8>> = None;

    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size = u32::from_le_bytes(wav[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        if pos + size > wav.len() {
            break;
        }
        if id == b"fmt " && size >= 16 {
            let fmt_tag = u16::from_le_bytes(wav[pos..pos + 2].try_into().unwrap());
            let ch = u16::from_le_bytes(wav[pos + 2..pos + 4].try_into().unwrap());
            let sr = u32::from_le_bytes(wav[pos + 4..pos + 8].try_into().unwrap());
            let bps = u16::from_le_bytes(wav[pos + 14..pos + 16].try_into().unwrap());
            if fmt_tag != 1 || ch != CHANNELS || sr != SAMPLE_RATE || bps != BITS_PER_SAMPLE {
                return Err(format!(
                    "Invalid WAV format (tag={fmt_tag}, {sr} Hz, {ch} ch, {bps}-bit). Required: PCM 16000 Hz, 1 ch, 16-bit."
                ));
            }
            fmt_ok = true;
        } else if id == b"data" {
            pcm_data = Some(wav[pos..pos + size].to_vec());
        }
        pos += size + (size % 2);
    }

    if !fmt_ok {
        return Err("Missing fmt chunk in WAV file.".to_string());
    }
    let pcm = pcm_data.ok_or_else(|| "Missing data chunk in WAV file.".to_string())?;
    Ok((pcm, wav))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_roundtrip_and_validation() {
        let pcm = vec![0x11u8, 0x22, 0x33, 0x44];
        let tmp = std::env::temp_dir().join("wispr_cli_unit_test.wav");
        save_wav(&tmp, &pcm).expect("save_wav failed");
        let (parsed_pcm, wav_bytes) = read_validated_wav(&tmp).expect("read_validated_wav failed");
        let _ = fs::remove_file(&tmp);
        assert_eq!(parsed_pcm, pcm);
        assert_eq!(wav_bytes.len(), 44 + pcm.len());
    }

    #[test]
    fn streaming_wav_writer_patches_header_correctly() {
        let tmp = std::env::temp_dir().join("wispr_cli_stream_wav_test.wav");
        let _ = fs::remove_file(&tmp);
        let mut w = StreamingWavWriter::create(&tmp).unwrap();
        w.write_pcm(&[0x01, 0x02, 0x03, 0x04]).unwrap();
        w.write_pcm(&[0x05, 0x06]).unwrap();
        w.finish().unwrap();
        let (parsed, wav) = read_validated_wav(&tmp).unwrap();
        let _ = fs::remove_file(&tmp);
        assert_eq!(parsed, vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06]);
        assert_eq!(wav.len(), 50);
    }

    #[test]
    fn resampler_downsamples_48khz_stereo_to_16khz_mono() {
        let mut r = StreamingPcmResampler::new(48_000, 2);
        // 4800 stereo frames = 100 ms at 48 kHz -> should produce ~3200 bytes (1600 mono samples at 16 kHz)
        let input = vec![0.25f32; 4800 * 2];
        let mut chunks = Vec::new();
        r.push_f32(&input, |c| chunks.push(c));
        r.flush_tail(|c| chunks.push(c));
        let total_bytes: usize = chunks.iter().map(|c| c.len()).sum();
        assert!(
            (3190..=3210).contains(&total_bytes),
            "unexpected resampled byte count: {total_bytes}"
        );
    }

    #[test]
    fn rejects_wrong_sample_rate() {
        let mut wav = build_wav_bytes(&[0u8; 320]);
        wav[24..28].copy_from_slice(&44100u32.to_le_bytes());
        let tmp = std::env::temp_dir().join("wispr_cli_bad_sr_test.wav");
        fs::write(&tmp, &wav).expect("write failed");
        let err = read_validated_wav(&tmp).unwrap_err();
        let _ = fs::remove_file(&tmp);
        assert!(err.contains("Invalid WAV format"), "unexpected error: {err}");
    }

    #[test]
    fn audio_meter_tracks_silence_and_speech_levels() {
        let meter = AudioMeter::new();
        meter.push_pcm(&[0u8; 640]);
        let (silent_rms, _) = meter.snapshot();
        assert_eq!(silent_rms, 0.0);

        let mut loud = Vec::with_capacity(640);
        for i in 0..320 {
            let val: i16 = if i % 2 == 0 { 8000 } else { -8000 };
            loud.extend_from_slice(&val.to_le_bytes());
        }
        meter.push_pcm(&loud);
        let (loud_rms, hist) = meter.snapshot();
        assert!(loud_rms > 0.3 && loud_rms <= 1.0, "unexpected rms: {loud_rms}");
        assert!(hist[15] > 0.3);
        meter.reset();
        let (reset_rms, _) = meter.snapshot();
        assert_eq!(reset_rms, 0.0);
    }
}
