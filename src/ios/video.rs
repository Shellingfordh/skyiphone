use std::pin::Pin;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Profile,
    RateControlMode, UsageType,
};
use openh264::formats::{RgbSliceU8, YUVBuffer};
use openh264::OpenH264API;

use crate::adapter::AdapterFrame;
use crate::geometry::compute_stream_size;
use crate::media::h264::{contains_idr, ensure_annexb, H264ConfigCache};
use crate::scrcpy::VideoCodec;

use super::discovery::simulator_screenshot_bytes;
use super::extract_mjpeg_frame;
use super::wda::WdaClient;

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IosStreamMetrics {
    pub frames_captured: u64,
    pub frames_encoded: u64,
    pub total_capture_ms: f64,
    pub total_encode_ms: f64,
    pub last_capture_ms: f64,
    pub last_encode_ms: f64,
    pub source: String,
}

impl IosStreamMetrics {
    pub fn avg_capture_ms(&self) -> f64 {
        if self.frames_captured == 0 {
            0.0
        } else {
            self.total_capture_ms / self.frames_captured as f64
        }
    }

    pub fn avg_encode_ms(&self) -> f64 {
        if self.frames_encoded == 0 {
            0.0
        } else {
            self.total_encode_ms / self.frames_encoded as f64
        }
    }
}

/// Software H.264 encoder wrapping Cisco OpenH264 for iOS PNG/JPEG frame sources.
///
/// Android uses on-device MediaCodec zero-transcode; iOS Simulator / WDA deliver PNG or MJPEG,
/// so we downscale to the 16-aligned WebRTC stream size, convert RGB8 -> I420, and emit
/// Baseline Annex-B NAL units compatible with `packetization-mode=1` (`profile-level-id=42e01f`).
pub struct IosH264Encoder {
    encoder: Encoder,
    max_long_edge: u32,
    frame_duration_us: u64,
    current_size: Option<(u32, u32)>,
    force_keyframe: bool,
    config_cache: H264ConfigCache,
    pts_us: u64,
}

impl IosH264Encoder {
    pub fn new(max_long_edge: u32, fps: u32, bitrate: u32) -> Result<Self> {
        let fps = fps.clamp(1, 60);
        let cfg = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bitrate.max(128_000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .profile(Profile::Baseline)
            .complexity(Complexity::Low)
            .intra_frame_period(IntraFramePeriod::from_num_frames(
                fps.saturating_mul(2).max(1),
            ))
            .num_threads(2)
            .adaptive_quantization(false)
            .background_detection(false)
            .skip_frames(true);
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), cfg)
            .map_err(|e| anyhow::anyhow!("failed to initialize OpenH264 encoder: {e}"))?;
        let mut config_cache = H264ConfigCache::default();
        config_cache.reset();
        Ok(Self {
            encoder,
            max_long_edge: max_long_edge.max(16),
            frame_duration_us: 1_000_000 / fps as u64,
            current_size: None,
            force_keyframe: true,
            config_cache,
            pts_us: 0,
        })
    }

    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    pub fn current_size(&self) -> Option<(u32, u32)> {
        self.current_size
    }

    pub fn encode_image(&mut self, bytes: &[u8]) -> Result<Vec<AdapterFrame>> {
        let img = image::load_from_memory(bytes)
            .context("failed to decode iOS frame (expected PNG or JPEG)")?
            .to_rgb8();
        self.encode_rgb8(img.width(), img.height(), img.as_raw())
    }

    pub fn encode_rgb8(&mut self, src_w: u32, src_h: u32, rgb: &[u8]) -> Result<Vec<AdapterFrame>> {
        let (vw, vh) = compute_stream_size(src_w, src_h, self.max_long_edge);
        let mut events = Vec::new();
        let size_changed = self.current_size != Some((vw, vh));
        if size_changed {
            self.current_size = Some((vw, vh));
            self.config_cache.reset();
            self.force_keyframe = true;
            events.push(AdapterFrame::StreamMeta {
                width: vw,
                height: vh,
            });
        }

        let resized = if (src_w, src_h) == (vw, vh) {
            rgb.to_vec()
        } else {
            let img = image::RgbImage::from_raw(src_w, src_h, rgb.to_vec())
                .ok_or_else(|| anyhow::anyhow!("invalid RGB8 buffer size for {src_w}x{src_h}"))?;
            image::imageops::resize(&img, vw, vh, image::imageops::FilterType::Triangle).into_raw()
        };

        let yuv =
            YUVBuffer::from_rgb8_source(RgbSliceU8::new(&resized, (vw as usize, vh as usize)));
        if self.force_keyframe {
            self.encoder.force_intra_frame();
            self.force_keyframe = false;
        }
        let bitstream = self
            .encoder
            .encode(&yuv)
            .map_err(|e| anyhow::anyhow!("OpenH264 encode failed for {vw}x{vh}: {e}"))?;
        if matches!(bitstream.frame_type(), FrameType::Skip | FrameType::Invalid) {
            return Ok(events);
        }
        let annexb = ensure_annexb(&bitstream.to_vec());
        let keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I)
            || contains_idr(&annexb);
        let had_config = self.config_cache.ready();
        self.config_cache.set_config(annexb.clone());
        if !had_config && self.config_cache.ready() {
            if let Some(prepared) = self.config_cache.prepare_frame(true, &[]) {
                if !prepared.is_empty() {
                    events.push(AdapterFrame::VideoConfig {
                        codec: VideoCodec::H264,
                        data: prepared,
                    });
                }
            }
        }
        if let Some(data) = self.config_cache.prepare_frame(keyframe, &annexb) {
            events.push(AdapterFrame::VideoFrame {
                keyframe,
                pts_us: self.pts_us,
                data,
            });
            self.pts_us += self.frame_duration_us;
        }
        Ok(events)
    }
}

type MjpegByteStream = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

/// Unified screen frame source for iOS simulators and physical iPhones.
///
/// Preference order:
/// 1. WDA MJPEG (`http://<wda_host>:9100`, ~10-24 fps, lowest latency).
/// 2. `xcrun simctl io <udid> screenshot` polling (simulator fallback without MJPEG).
/// 3. WDA `/screenshot` PNG polling (physical device / WDA-only fallback).
pub enum IosFrameSource {
    Auto {
        udid: String,
        is_simulator: bool,
        wda: WdaClient,
        mjpeg: Option<MjpegByteStream>,
        mjpeg_failed: bool,
        buffer: Vec<u8>,
        poll_interval: Duration,
    },
}

impl IosFrameSource {
    pub fn new(udid: impl Into<String>, is_simulator: bool, wda: WdaClient, fps: u32) -> Self {
        let interval = Duration::from_secs_f64(1.0 / fps.clamp(1, 30) as f64);
        Self::Auto {
            udid: udid.into(),
            is_simulator,
            wda,
            mjpeg: None,
            mjpeg_failed: false,
            buffer: Vec::with_capacity(256 * 1024),
            poll_interval: interval,
        }
    }

    /// Captures the next raw PNG or JPEG frame, returning `(bytes, capture_elapsed, source_name)`.
    pub async fn next_image(&mut self) -> Result<Option<(Vec<u8>, Duration, &'static str)>> {
        match self {
            Self::Auto {
                udid,
                is_simulator,
                wda,
                mjpeg,
                mjpeg_failed,
                buffer,
                poll_interval,
            } => {
                if !*mjpeg_failed {
                    if mjpeg.is_none() {
                        match tokio::time::timeout(Duration::from_secs(3), wda.open_mjpeg_stream())
                            .await
                        {
                            Ok(Ok(stream)) => {
                                *mjpeg = Some(Box::pin(stream));
                                buffer.clear();
                            }
                            Ok(Err(e)) => {
                                tracing::debug!(
                                    "WDA MJPEG unavailable ({e}); falling back to polling"
                                );
                                *mjpeg_failed = true;
                            }
                            Err(_) => {
                                tracing::debug!(
                                    "WDA MJPEG connect timed out; falling back to polling"
                                );
                                *mjpeg_failed = true;
                            }
                        }
                    }
                    if let Some(stream) = mjpeg.as_mut() {
                        let t0 = Instant::now();
                        let deadline = Duration::from_secs(5);
                        let read_result = tokio::time::timeout(deadline, async {
                            loop {
                                if let Some((frame, consumed)) = extract_mjpeg_frame(buffer) {
                                    buffer.drain(..consumed);
                                    return Some(Ok((frame, t0.elapsed())));
                                }
                                match stream.next().await {
                                    Some(Ok(chunk)) => buffer.extend_from_slice(&chunk),
                                    Some(Err(e)) => return Some(Err(e)),
                                    None => return None,
                                }
                            }
                        })
                        .await;
                        match read_result {
                            Ok(Some(Ok((frame, elapsed)))) => {
                                return Ok(Some((frame, elapsed, "wda_mjpeg")));
                            }
                            Ok(Some(Err(e))) => {
                                tracing::debug!(
                                    "WDA MJPEG read error ({e}); falling back to polling"
                                );
                                *mjpeg_failed = true;
                                *mjpeg = None;
                            }
                            Ok(None) => {
                                tracing::debug!("WDA MJPEG EOF; falling back to polling");
                                *mjpeg_failed = true;
                                *mjpeg = None;
                            }
                            Err(_) => {
                                tracing::debug!("WDA MJPEG stalled; falling back to polling");
                                *mjpeg_failed = true;
                                *mjpeg = None;
                            }
                        }
                    }
                }

                let t0 = Instant::now();
                if *is_simulator {
                    match simulator_screenshot_bytes(udid).await {
                        Ok(png) => return Ok(Some((png, t0.elapsed(), "simctl_screenshot"))),
                        Err(e) => tracing::debug!("simctl screenshot fallback failed: {e}"),
                    }
                }
                match wda.screenshot_png().await {
                    Ok(png) => Ok(Some((png, t0.elapsed(), "wda_screenshot"))),
                    Err(e) => {
                        tokio::time::sleep(*poll_interval).await;
                        Err(e)
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webrtc::rtp::codecs::h264::H264Payloader;
    use webrtc::rtp::packetizer::Payloader;

    fn sample_png(w: u32, h: u32, shift: u8) -> Vec<u8> {
        let mut img = image::RgbImage::new(w, h);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = image::Rgb([(x % 255) as u8, (y % 255) as u8, shift]);
        }
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn openh264_encodes_ios_png_and_jpeg_to_webrtc_compatible_annexb() {
        let mut enc = IosH264Encoder::new(1056, 15, 2_000_000).unwrap();
        let png = sample_png(1206, 2622, 42);
        let events = enc.encode_image(&png).unwrap();
        assert!(matches!(
            events[0],
            AdapterFrame::StreamMeta {
                width: 480,
                height: 1056
            }
        ));
        let frame = events
            .iter()
            .find_map(|e| match e {
                AdapterFrame::VideoFrame { keyframe, data, .. } => Some((*keyframe, data.clone())),
                _ => None,
            })
            .expect("expected first IDR video frame");
        assert!(frame.0, "first frame must be IDR");
        assert!(contains_idr(&frame.1));

        let mut payloader = H264Payloader::default();
        let pkts = payloader.payload(1200, &frame.1).unwrap();
        assert!(
            pkts.len() >= 2,
            "SPS/PPS STAP-A + FU-A/single NAL RTP packets"
        );

        // Encode a JPEG frame next and ensure delta frame is produced.
        let mut jpeg = Vec::new();
        image::RgbImage::new(1206, 2622)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let events2 = enc.encode_image(&jpeg).unwrap();
        assert!(events2
            .iter()
            .any(|e| matches!(e, AdapterFrame::VideoFrame { .. })));

        // Rotation to landscape swaps stream dimensions and emits fresh StreamMeta + IDR.
        let landscape = sample_png(2622, 1206, 99);
        let events3 = enc.encode_image(&landscape).unwrap();
        assert!(matches!(
            events3[0],
            AdapterFrame::StreamMeta {
                width: 1056,
                height: 480
            }
        ));
        let idr = events3
            .iter()
            .find_map(|e| match e {
                AdapterFrame::VideoFrame { keyframe, .. } => Some(*keyframe),
                _ => None,
            })
            .unwrap();
        assert!(idr, "rotation must reset encoder with an IDR keyframe");
    }
}
