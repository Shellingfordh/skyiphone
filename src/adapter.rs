use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::adapt::ScreenState;
use crate::adb::{DeviceInfo, DisplayInfo};
use crate::scrcpy::VideoCodec;

/// Unified capability descriptor across Android phones, emulators, and iOS devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCapabilities {
    pub platform: String,
    pub video_h264: bool,
    pub video_h265: bool,
    pub phone_audio: bool,
    pub touch: bool,
    pub multi_touch: bool,
    pub key_events: bool,
    pub text_input: bool,
    pub clipboard: bool,
    pub uiautomator: bool,
    pub app_launch: bool,
    pub power_control: bool,
}

impl DeviceCapabilities {
    pub fn android() -> Self {
        Self {
            platform: "android".to_owned(),
            video_h264: true,
            video_h265: true,
            phone_audio: true,
            touch: true,
            multi_touch: true,
            key_events: true,
            text_input: true,
            clipboard: true,
            uiautomator: true,
            app_launch: true,
            power_control: true,
        }
    }

    pub fn ios() -> Self {
        Self {
            platform: "ios".to_owned(),
            video_h264: true,
            video_h265: false,
            phone_audio: false,
            touch: true,
            multi_touch: false,
            key_events: false,
            text_input: true,
            clipboard: true,
            uiautomator: false,
            app_launch: true,
            power_control: false,
        }
    }
}

/// Transport-agnostic media/control stream event produced by any `DeviceAdapter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterFrame {
    StreamMeta {
        width: u32,
        height: u32,
    },
    VideoConfig {
        codec: VideoCodec,
        data: Bytes,
    },
    VideoFrame {
        keyframe: bool,
        pts_us: u64,
        data: Bytes,
    },
    AudioConfig {
        codec_id: [u8; 4],
        data: Bytes,
    },
    AudioFrame {
        pts_us: u64,
        data: Bytes,
    },
}

/// Normalized touch/gesture/key/text input primitives shared across adapters.
#[derive(Debug, Clone, PartialEq)]
pub enum InputAction {
    Tap {
        x: u32,
        y: u32,
    },
    Swipe {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        duration_ms: u64,
    },
    Key {
        name: String,
    },
    Text {
        text: String,
    },
    Gesture {
        name: String,
    },
    Wake,
    Sleep,
}

#[async_trait]
pub trait AdapterStream: Send {
    async fn next_frame(&mut self) -> anyhow::Result<Option<AdapterFrame>>;
    async fn send_input(&mut self, action: InputAction) -> anyhow::Result<()>;
    async fn close(&mut self);
}

#[async_trait]
pub trait DeviceAdapter: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> DeviceCapabilities;
    async fn list_displays(&self) -> anyhow::Result<Vec<DisplayInfo>>;
    async fn screen_state(&self) -> anyhow::Result<ScreenState>;
    async fn screenshot_png(&self) -> anyhow::Result<Vec<u8>>;
    async fn launch_app(&self, app: &str) -> anyhow::Result<String>;
    async fn clipboard_get(&self) -> anyhow::Result<Option<String>>;
    async fn clipboard_set(&self, text: &str) -> anyhow::Result<()>;
}

#[async_trait]
pub trait DeviceProvider: Send + Sync {
    async fn discover(&self) -> anyhow::Result<Vec<DeviceInfo>>;
    async fn connect(&self, id: &str) -> anyhow::Result<Box<dyn DeviceAdapter>>;
}

/// Production Android `DeviceAdapter` backed by ADB + scrcpy-server v5.1.
#[derive(Debug, Clone)]
pub struct AndroidAdapter {
    pub adb: crate::adb::Adb,
    pub serial: String,
}

impl AndroidAdapter {
    pub fn new(adb: crate::adb::Adb, serial: impl Into<String>) -> Self {
        Self {
            adb,
            serial: serial.into(),
        }
    }

    pub async fn start_stream(
        &self,
        cfg: crate::scrcpy::ScrcpyConfig,
    ) -> anyhow::Result<AndroidStream> {
        let session = crate::scrcpy::start_scrcpy(&self.adb, &self.serial, cfg).await?;
        let (video_rd, _video_wr) = session.video.into_split();
        Ok(AndroidStream {
            guard: session.guard,
            control: session.control,
            video: Box::new(video_rd),
            audio: session.audio.map(|a| {
                Box::new(a.into_split().0) as Box<dyn tokio::io::AsyncRead + Send + Unpin>
            }),
            codec: cfg.video_codec,
        })
    }
}

pub struct AndroidStream {
    pub guard: crate::scrcpy::ScrcpyGuard,
    pub control: crate::scrcpy::control::ControlHandle,
    video: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    audio: Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>,
    codec: VideoCodec,
}

#[async_trait]
impl AdapterStream for AndroidStream {
    async fn next_frame(&mut self) -> anyhow::Result<Option<AdapterFrame>> {
        use crate::scrcpy::audio::{read_audio_packet, AudioPacket};
        use crate::scrcpy::protocol::{read_video_packet, VideoPacket};

        if let Some(audio) = self.audio.as_mut() {
            tokio::select! {
                v = read_video_packet(&mut self.video) => {
                    return Ok(v?.map(|pkt| match pkt {
                        VideoPacket::StreamMeta { width, height } => AdapterFrame::StreamMeta { width, height },
                        VideoPacket::CodecConfig { data } => AdapterFrame::VideoConfig { codec: self.codec, data },
                        VideoPacket::Frame { keyframe, pts_us, data } => AdapterFrame::VideoFrame { keyframe, pts_us, data },
                    }));
                }
                a = read_audio_packet(audio) => {
                    return Ok(a?.map(|pkt| match pkt {
                        AudioPacket::Config { data } => AdapterFrame::AudioConfig { codec_id: *b"opus", data },
                        AudioPacket::Frame { pts_us, data } => AdapterFrame::AudioFrame { pts_us, data },
                    }));
                }
            }
        }
        let pkt = read_video_packet(&mut self.video).await?;
        Ok(pkt.map(|pkt| match pkt {
            VideoPacket::StreamMeta { width, height } => AdapterFrame::StreamMeta { width, height },
            VideoPacket::CodecConfig { data } => AdapterFrame::VideoConfig {
                codec: self.codec,
                data,
            },
            VideoPacket::Frame {
                keyframe,
                pts_us,
                data,
            } => AdapterFrame::VideoFrame {
                keyframe,
                pts_us,
                data,
            },
        }))
    }

    async fn send_input(&mut self, action: InputAction) -> anyhow::Result<()> {
        use crate::scrcpy::control::{map_keycode, parse_system_gesture};
        match action {
            InputAction::Tap { x, y } => {
                self.control.tap_pixel(x, y, 1_000_000, 1_000_000).await?;
            }
            InputAction::Swipe {
                x0,
                y0,
                x1,
                y1,
                duration_ms,
            } => {
                let steps = (duration_ms.clamp(80, 2_000) / 16).max(2) as usize;
                let mut seq = Vec::with_capacity(steps + 2);
                seq.push(crate::gestures::GestureStep {
                    pointer_id: crate::gestures::POINTER_FINGER_0,
                    phase: crate::gestures::TouchPhase::Down,
                    x: x0,
                    y: y0,
                    delay_after_ms: 16,
                });
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    seq.push(crate::gestures::GestureStep {
                        pointer_id: crate::gestures::POINTER_FINGER_0,
                        phase: crate::gestures::TouchPhase::Move,
                        x: (x0 as f64 + (x1 as f64 - x0 as f64) * t).round() as u32,
                        y: (y0 as f64 + (y1 as f64 - y0 as f64) * t).round() as u32,
                        delay_after_ms: duration_ms / steps as u64,
                    });
                }
                seq.push(crate::gestures::GestureStep {
                    pointer_id: crate::gestures::POINTER_FINGER_0,
                    phase: crate::gestures::TouchPhase::Up,
                    x: x1,
                    y: y1,
                    delay_after_ms: 0,
                });
                self.control
                    .run_gesture_sequence(seq, x0.max(x1).max(1), y0.max(y1).max(1))
                    .await?;
            }
            InputAction::Key { name } => {
                if let Some(kc) = map_keycode(&name) {
                    self.control.press_key_sync(kc).await?;
                }
            }
            InputAction::Wake => self.control.wake_screen()?,
            InputAction::Sleep => {
                self.control
                    .press_key_sync(crate::scrcpy::control::KEYCODE_SLEEP)
                    .await?;
            }
            InputAction::Gesture { name } => {
                if let Some(g) = parse_system_gesture(&name) {
                    let _ = g;
                }
            }
            InputAction::Text { .. } => {}
        }
        Ok(())
    }

    async fn close(&mut self) {
        self.guard.cleanup().await;
    }
}

#[async_trait]
impl DeviceAdapter for AndroidAdapter {
    fn id(&self) -> &str {
        &self.serial
    }

    fn capabilities(&self) -> DeviceCapabilities {
        DeviceCapabilities::android()
    }

    async fn list_displays(&self) -> anyhow::Result<Vec<DisplayInfo>> {
        self.adb.list_displays(&self.serial).await
    }

    async fn screen_state(&self) -> anyhow::Result<ScreenState> {
        self.adb.screen_state(&self.serial).await
    }

    async fn screenshot_png(&self) -> anyhow::Result<Vec<u8>> {
        self.adb.screenshot_png(&self.serial).await
    }

    async fn launch_app(&self, app: &str) -> anyhow::Result<String> {
        crate::apps::launch_app(&self.adb, &self.serial, app).await
    }

    async fn clipboard_get(&self) -> anyhow::Result<Option<String>> {
        let mut stream = self
            .start_stream(crate::scrcpy::ScrcpyConfig::default())
            .await?;
        let res = stream.control.get_clipboard().await;
        stream.close().await;
        res
    }

    async fn clipboard_set(&self, text: &str) -> anyhow::Result<()> {
        let mut stream = self
            .start_stream(crate::scrcpy::ScrcpyConfig::default())
            .await?;
        let res = stream.control.set_clipboard(text).await;
        stream.close().await;
        res
    }
}

#[derive(Debug, Clone)]
pub struct AndroidProvider {
    pub adb: crate::adb::Adb,
}

#[async_trait]
impl DeviceProvider for AndroidProvider {
    async fn discover(&self) -> anyhow::Result<Vec<DeviceInfo>> {
        self.adb.list_devices(1056).await
    }

    async fn connect(&self, id: &str) -> anyhow::Result<Box<dyn DeviceAdapter>> {
        Ok(Box::new(AndroidAdapter::new(self.adb.clone(), id)))
    }
}
