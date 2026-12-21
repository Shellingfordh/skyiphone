use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use tokio::sync::mpsc;

pub const OPUS_SAMPLE_RATE: u32 = 48_000;
pub const OPUS_FRAME_SAMPLES: usize = 960;

pub struct OpusVoipEncoder {
    inner: opus::Encoder,
}

impl OpusVoipEncoder {
    pub fn new() -> Result<Self> {
        let inner = opus::Encoder::new(
            OPUS_SAMPLE_RATE,
            opus::Channels::Mono,
            opus::Application::Voip,
        )
        .context("failed to initialize Opus encoder (is libopus installed?)")?;
        Ok(Self { inner })
    }

    pub fn encode_frame(&mut self, pcm: &[i16]) -> Result<Bytes> {
        if pcm.len() != OPUS_FRAME_SAMPLES {
            bail!("Opus frame must contain {OPUS_FRAME_SAMPLES} samples");
        }
        let mut out = vec![0u8; 1500];
        let len = self
            .inner
            .encode(pcm, &mut out)
            .context("Opus encode failed")?;
        out.truncate(len);
        Ok(Bytes::from(out))
    }

    pub fn encode_silence(&mut self) -> Result<Bytes> {
        self.encode_frame(&[0i16; OPUS_FRAME_SAMPLES])
    }
}

/// Linear-interpolation streaming resampler to 48 kHz mono i16 PCM.
pub struct MonoResampler {
    step: f64,
    pos: f64,
    tail: Vec<f64>,
}

impl MonoResampler {
    pub fn new(src_rate: u32, _channels: usize) -> Self {
        Self {
            step: src_rate.max(1) as f64 / OPUS_SAMPLE_RATE as f64,
            pos: 0.0,
            tail: Vec::with_capacity(4096),
        }
    }

    pub fn process(&mut self, mono_samples: &[f64], out: &mut VecDeque<i16>) {
        if mono_samples.is_empty() {
            return;
        }
        self.tail.extend_from_slice(mono_samples);
        while (self.pos.floor() as usize) + 1 < self.tail.len() {
            let i = self.pos.floor() as usize;
            let frac = self.pos - i as f64;
            let v = self.tail[i] + (self.tail[i + 1] - self.tail[i]) * frac;
            out.push_back(float_to_i16(v));
            self.pos += self.step;
        }
        let consumed = self.pos.floor() as usize;
        if consumed > 0 {
            let keep_from = consumed.min(self.tail.len().saturating_sub(1));
            self.tail.drain(..keep_from);
            self.pos -= keep_from as f64;
        }
    }
}

fn float_to_i16(v: f64) -> i16 {
    (v.clamp(-1.0, 1.0) * i16::MAX as f64).round() as i16
}

pub struct MicrophoneCapture {
    _stream: cpal::Stream,
}

impl MicrophoneCapture {
    /// Starts mic capture and sends 20 ms (960-sample) 48 kHz mono PCM frames for mixing/encoding.
    pub fn start_pcm(tx: mpsc::UnboundedSender<Vec<i16>>) -> Result<Self> {
        let host = cpal::default_host();
        let device = host.default_input_device().ok_or_else(|| {
            anyhow!(
                "No microphone input device found. On macOS, terminal CLIs without an app bundle \
                 may lack microphone permission; grant access in System Settings > Privacy & Security \
                 > Microphone, or run with `--text`."
            )
        })?;
        let supported = device.default_input_config().map_err(|e| {
            anyhow!(
                "Could not open default microphone ({e}). On macOS, check microphone permission \
                 for your terminal app, or use `--text`."
            )
        })?;
        let sample_rate = supported.sample_rate();
        let channels = supported.channels() as usize;
        let config: cpal::StreamConfig = supported.into();

        let queue: Arc<Mutex<VecDeque<i16>>> = Arc::new(Mutex::new(VecDeque::new()));
        let mut resampler = MonoResampler::new(sample_rate, channels);
        let queue_cb = Arc::clone(&queue);
        let ch = channels.max(1);

        let mut handle_samples = move |mono: Vec<f64>| {
            let mut local_q = VecDeque::new();
            resampler.process(&mono, &mut local_q);
            let mut guard = queue_cb.lock().unwrap_or_else(|e| e.into_inner());
            guard.extend(local_q);
            while guard.len() >= OPUS_FRAME_SAMPLES {
                let frame: Vec<i16> = guard.drain(..OPUS_FRAME_SAMPLES).collect();
                let _ = tx.send(frame);
            }
        };

        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => device.build_input_stream(
                config,
                move |data: &[f32], _| {
                    let mono = data
                        .chunks(ch)
                        .map(|c| c.iter().map(|&v| v as f64).sum::<f64>() / ch as f64)
                        .collect();
                    handle_samples(mono);
                },
                |e| tracing::warn!("microphone stream error: {e}"),
                None,
            ),
            cpal::SampleFormat::I16 => device.build_input_stream(
                config,
                move |data: &[i16], _| {
                    let mono = data
                        .chunks(ch)
                        .map(|c| {
                            c.iter().map(|&v| v as f64 / i16::MAX as f64).sum::<f64>() / ch as f64
                        })
                        .collect();
                    handle_samples(mono);
                },
                |e| tracing::warn!("microphone stream error: {e}"),
                None,
            ),
            cpal::SampleFormat::U16 => device.build_input_stream(
                config,
                move |data: &[u16], _| {
                    let mono = data
                        .chunks(ch)
                        .map(|c| {
                            c.iter()
                                .map(|&v| (v as f64 - 32768.0) / 32768.0)
                                .sum::<f64>()
                                / ch as f64
                        })
                        .collect();
                    handle_samples(mono);
                },
                |e| tracing::warn!("microphone stream error: {e}"),
                None,
            ),
            other => bail!("unsupported microphone sample format: {other}"),
        }
        .map_err(|e| {
            anyhow!(
                "Failed to start microphone capture ({e}). On macOS, a bare CLI binary without \
                 Info.plist cannot request microphone access in some terminals; grant permission \
                 to your terminal app or use `--text`."
            )
        })?;

        stream
            .play()
            .context("failed to start audio input stream")?;
        tracing::info!(
            "microphone capture started ({sample_rate} Hz, {channels} ch -> 48 kHz mono Opus)"
        );
        Ok(Self { _stream: stream })
    }
}

/// Decodes scrcpy phone Opus audio (48 kHz stereo) into 20 ms mono PCM frames.
pub struct PhoneAudioDecoder {
    decoder: opus::Decoder,
}

impl PhoneAudioDecoder {
    pub fn new() -> Result<Self> {
        let decoder = opus::Decoder::new(OPUS_SAMPLE_RATE, opus::Channels::Stereo)
            .context("failed to initialize phone Opus stereo decoder")?;
        Ok(Self { decoder })
    }

    /// Decodes one Opus packet into 20 ms mono i16 frames (Android MediaCodec emits 20 ms Opus frames).
    pub fn decode_to_mono_frames(&mut self, packet: &[u8]) -> Result<Vec<Vec<i16>>> {
        let mut stereo = vec![0i16; OPUS_FRAME_SAMPLES * 2 * 6]; // up to 120 ms
        let samples = self
            .decoder
            .decode(packet, &mut stereo, false)
            .context("phone Opus decode failed")?;
        let mut frames = Vec::new();
        let mut offset = 0usize;
        while offset + OPUS_FRAME_SAMPLES <= samples {
            let mut mono = Vec::with_capacity(OPUS_FRAME_SAMPLES);
            for i in 0..OPUS_FRAME_SAMPLES {
                let l = stereo[(offset + i) * 2] as i32;
                let r = stereo[(offset + i) * 2 + 1] as i32;
                mono.push(((l + r) / 2) as i16);
            }
            frames.push(mono);
            offset += OPUS_FRAME_SAMPLES;
        }
        Ok(frames)
    }
}

/// Saturating mix of microphone and phone mono PCM at 48 kHz.
pub fn mix_pcm_i16(mic: Option<&[i16]>, phone: Option<&[i16]>) -> Vec<i16> {
    let len = OPUS_FRAME_SAMPLES;
    let mut out = vec![0i16; len];
    for (i, slot) in out.iter_mut().enumerate() {
        let m = mic.and_then(|s| s.get(i)).copied().unwrap_or(0) as i32;
        let p = phone.and_then(|s| s.get(i)).copied().unwrap_or(0) as i32;
        // Half-scale each source when both are active to preserve headroom, else pass through.
        let mixed = match (mic.is_some(), phone.is_some()) {
            (true, true) => (m + p) / 2,
            _ => m + p,
        };
        *slot = mixed.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    }
    out
}

/// Decides which 48 kHz mono PCM frames go to the WebRTC uplink for `--mic computer|phone`.
///
/// scrcpy opens at most one phone audio socket per session: `output` (`--phone-audio`) or a
/// microphone source (`--mic phone`). With `--mic computer`, cpal mic frames drive the clock and
/// phone playback (if any) is mixed in; with `--mic phone`, decoded phone mic frames go straight
/// to the uplink whenever voice is enabled (or in non-toggleable CLI/serve sessions).
pub struct AudioUplinkMixer {
    mic_source: crate::cli::MicSource,
    voice_mutable: bool,
    voice_enabled: bool,
    phone_connected: bool,
    latest_phone: Option<Vec<i16>>,
}

impl AudioUplinkMixer {
    pub fn new(mic_source: crate::cli::MicSource, voice_mutable: bool) -> Self {
        Self {
            mic_source,
            voice_mutable,
            voice_enabled: false,
            phone_connected: false,
            latest_phone: None,
        }
    }

    pub fn set_voice_enabled(&mut self, enabled: bool) {
        if self.voice_enabled != enabled {
            self.latest_phone = None;
        }
        self.voice_enabled = enabled;
    }

    pub fn set_phone_connected(&mut self, connected: bool) {
        if !connected {
            self.latest_phone = None;
        }
        self.phone_connected = connected;
    }

    pub fn phone_uplink_enabled(&self) -> bool {
        match self.mic_source {
            crate::cli::MicSource::Computer => self.phone_connected,
            crate::cli::MicSource::Phone => {
                self.phone_connected && (self.voice_enabled || !self.voice_mutable)
            }
        }
    }

    pub fn wants_silence_tick(&self) -> bool {
        let computer_active =
            self.mic_source == crate::cli::MicSource::Computer && self.voice_enabled;
        !computer_active && !self.phone_uplink_enabled()
    }

    pub fn on_computer_mic_frame(&mut self, frame: &[i16]) -> Option<Vec<i16>> {
        if self.mic_source != crate::cli::MicSource::Computer || !self.voice_enabled {
            return None;
        }
        Some(mix_pcm_i16(Some(frame), self.latest_phone.as_deref()))
    }

    pub fn on_phone_frame(&mut self, frame: Vec<i16>) -> Option<Vec<i16>> {
        match self.mic_source {
            crate::cli::MicSource::Computer => {
                self.latest_phone = Some(frame);
                if self.voice_enabled {
                    None
                } else {
                    self.latest_phone.clone()
                }
            }
            crate::cli::MicSource::Phone => {
                if self.phone_uplink_enabled() {
                    Some(frame)
                } else {
                    None
                }
            }
        }
    }

    pub fn silence_frame(&self) -> Vec<i16> {
        vec![0i16; OPUS_FRAME_SAMPLES]
    }
}

#[cfg(test)]
mod audio_mix_tests {
    use super::*;

    #[test]
    fn decodes_phone_stereo_opus_and_mixes_with_mic() {
        let mut stereo_enc = opus::Encoder::new(
            OPUS_SAMPLE_RATE,
            opus::Channels::Stereo,
            opus::Application::Audio,
        )
        .unwrap();
        let mut stereo_pcm = vec![0i16; OPUS_FRAME_SAMPLES * 2];
        for i in 0..OPUS_FRAME_SAMPLES {
            let v =
                ((i as f64 * 220.0 * 2.0 * std::f64::consts::PI / 48_000.0).sin() * 6000.0) as i16;
            stereo_pcm[i * 2] = v;
            stereo_pcm[i * 2 + 1] = v;
        }
        let mut buf = vec![0u8; 1500];
        let n = stereo_enc.encode(&stereo_pcm, &mut buf).unwrap();
        let mut dec = PhoneAudioDecoder::new().unwrap();
        let frames = dec.decode_to_mono_frames(&buf[..n]).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].len(), OPUS_FRAME_SAMPLES);
        assert!(frames[0].iter().any(|&s| s.abs() > 1000));

        let mic = vec![1000i16; OPUS_FRAME_SAMPLES];
        let mixed = mix_pcm_i16(Some(&mic), Some(&frames[0]));
        assert_eq!(mixed.len(), OPUS_FRAME_SAMPLES);
        let clamped = mix_pcm_i16(Some(&vec![30000; OPUS_FRAME_SAMPLES]), None);
        assert_eq!(clamped[0], 30000);
    }

    #[test]
    fn uplink_mixer_routes_phone_mic_directly_and_respects_mute() {
        use crate::cli::MicSource;

        let phone_frame = vec![4000i16; OPUS_FRAME_SAMPLES];
        let computer_frame = vec![9000i16; OPUS_FRAME_SAMPLES];

        let mut cli_phone = AudioUplinkMixer::new(MicSource::Phone, false);
        cli_phone.set_phone_connected(true);
        cli_phone.set_voice_enabled(true);
        assert!(cli_phone.phone_uplink_enabled());
        assert!(!cli_phone.wants_silence_tick());
        assert!(cli_phone.on_computer_mic_frame(&computer_frame).is_none());
        assert_eq!(
            cli_phone.on_phone_frame(phone_frame.clone()),
            Some(phone_frame.clone())
        );

        let mut app_phone = AudioUplinkMixer::new(MicSource::Phone, true);
        app_phone.set_phone_connected(true);
        app_phone.set_voice_enabled(false);
        assert!(!app_phone.phone_uplink_enabled());
        assert!(app_phone.wants_silence_tick());
        assert!(app_phone.on_phone_frame(phone_frame.clone()).is_none());
        assert_eq!(app_phone.silence_frame(), vec![0i16; OPUS_FRAME_SAMPLES]);

        app_phone.set_voice_enabled(true);
        assert!(app_phone.phone_uplink_enabled());
        assert!(!app_phone.wants_silence_tick());
        assert_eq!(
            app_phone.on_phone_frame(phone_frame.clone()),
            Some(phone_frame.clone())
        );

        let mut computer_with_playback = AudioUplinkMixer::new(MicSource::Computer, true);
        computer_with_playback.set_phone_connected(true);
        computer_with_playback.set_voice_enabled(true);
        assert!(computer_with_playback
            .on_phone_frame(phone_frame.clone())
            .is_none());
        let mixed = computer_with_playback
            .on_computer_mic_frame(&computer_frame)
            .unwrap();
        assert_eq!(mixed[0], (9000 + 4000) / 2);

        computer_with_playback.set_voice_enabled(false);
        assert_eq!(
            computer_with_playback.on_phone_frame(phone_frame.clone()),
            Some(phone_frame)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_44100_to_48000_mono() {
        let mut rs = MonoResampler::new(44_100, 2);
        let input: Vec<f64> = (0..44_100)
            .map(|i| (i as f64 / 100.0).sin() * 0.25)
            .collect();
        let mut out = VecDeque::new();
        for chunk in input.chunks(441) {
            rs.process(chunk, &mut out);
        }
        assert!(
            (out.len() as i64 - 48_000).abs() <= 4,
            "got {} samples",
            out.len()
        );
    }

    #[test]
    fn opus_encodes_and_decodes_20ms_frame() {
        let mut enc = OpusVoipEncoder::new().unwrap();
        let silence = enc.encode_silence().unwrap();
        assert!(!silence.is_empty());
        let pcm: Vec<i16> = (0..OPUS_FRAME_SAMPLES)
            .map(|i| {
                ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / 48_000.0).sin() * 8000.0) as i16
            })
            .collect();
        let pkt = enc.encode_frame(&pcm).unwrap();
        let mut dec = opus::Decoder::new(OPUS_SAMPLE_RATE, opus::Channels::Mono).unwrap();
        let mut decoded = vec![0i16; OPUS_FRAME_SAMPLES];
        let n = dec.decode(&pkt, &mut decoded, false).unwrap();
        assert_eq!(n, OPUS_FRAME_SAMPLES);
        assert!(decoded.iter().any(|&s| s.abs() > 1000));
    }
}
