//! iOS `DeviceAdapter` implementation (`--features ios`).
//!
//! Discovery supports physical iPhones (`devicectl` / `cfgutil` / `idevice_id`) and booted
//! iOS Simulators (`xcrun simctl list devices booted -j`). Screen frames come from WebDriverAgent
//! MJPEG, WDA `/screenshot`, or `simctl io screenshot` and are encoded to Annex-B H.264 via
//! OpenH264 for WebRTC uplink. Touch injection uses WebDriverAgent W3C Actions with three-layer
//! coordinate mapping (model wire -> encoded video pixels -> UIKit points).

pub mod actions;
pub mod discovery;
pub mod geometry;
pub mod session;
pub mod video;
pub mod wda;

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use actions::{build_wda_swipe_actions, build_wda_tap_actions, IosActionExecutor};
pub use discovery::{discover_all_devices, parse_devicectl_json, parse_simctl_booted_json};
pub use geometry::{IosCoordMapper, IosOrientation, IosScreenGeometry};
pub use video::{IosFrameSource, IosH264Encoder, IosStreamMetrics};
pub use wda::WdaClient;

use crate::adapt::{ScreenState, Wakefulness};
use crate::adapter::{AdapterFrame, AdapterStream, DeviceAdapter, DeviceCapabilities, InputAction};
use crate::adb::DisplayInfo;
use crate::geometry::{GeometrySnapshot, GeometryTracker};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IosDevice {
    pub udid: String,
    pub name: String,
    pub model: String,
    pub ios_version: String,
    pub connection: String,
    #[serde(default)]
    pub is_simulator: bool,
    #[serde(default = "default_ios_width")]
    pub width: u32,
    #[serde(default = "default_ios_height")]
    pub height: u32,
    #[serde(default = "default_ios_scale")]
    pub scale: f64,
    #[serde(default)]
    pub pairing_state: Option<String>,
}

const fn default_ios_width() -> u32 {
    1179
}

const fn default_ios_height() -> u32 {
    2556
}

const fn default_ios_scale() -> f64 {
    3.0
}

impl IosDevice {
    pub fn screen_geometry(&self) -> IosScreenGeometry {
        IosScreenGeometry::portrait(self.width, self.height, self.scale)
    }

    pub fn stream_size(&self, max_long_edge: u32) -> (u32, u32) {
        self.screen_geometry().stream_size(max_long_edge)
    }
}

#[async_trait]
pub trait IosTransport: Send + Sync {
    async fn screenshot_jpeg(&self, udid: &str) -> anyhow::Result<Vec<u8>>;

    /// Returns a PNG or JPEG screen capture (WDA `/screenshot` returns PNG).
    async fn screenshot_image(&self, udid: &str) -> anyhow::Result<Vec<u8>> {
        self.screenshot_jpeg(udid).await
    }

    async fn wda_actions(&self, udid: &str, actions: Value) -> anyhow::Result<()>;
    async fn set_clipboard(&self, udid: &str, text: &str) -> anyhow::Result<()>;
    async fn get_clipboard(&self, udid: &str) -> anyhow::Result<Option<String>>;

    async fn screen_metrics(&self, _udid: &str) -> anyhow::Result<Option<IosScreenGeometry>> {
        Ok(None)
    }

    async fn homescreen(&self, _udid: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn send_keys(&self, udid: &str, text: &str) -> anyhow::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let items: Vec<Value> = text
            .chars()
            .flat_map(|c| {
                let s = c.to_string();
                [
                    json!({"type": "keyDown", "value": s}),
                    json!({"type": "keyUp", "value": s}),
                ]
            })
            .collect();
        self.wda_actions(
            udid,
            json!({"actions": [{"type": "key", "id": "keyboard", "actions": items}]}),
        )
        .await
    }

    async fn launch_app(&self, udid: &str, bundle_id: &str) -> anyhow::Result<String> {
        Ok(format!("Requested launch {bundle_id} on iOS device {udid}"))
    }
}

pub fn parse_idevice_id_output(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("List of") && !l.contains("ERROR"))
        .map(str::to_owned)
        .collect()
}

pub fn parse_cfgutil_json(output: &str) -> Vec<IosDevice> {
    let Ok(v) = serde_json::from_str::<Value>(output) else {
        return Vec::new();
    };
    v.get("Devices")
        .or_else(|| v.get("devices"))
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|d| {
                    let udid = d
                        .get("UDID")
                        .or_else(|| d.get("udid"))
                        .or_else(|| d.get("ECID"))
                        .and_then(|x| x.as_str())
                        .map(str::to_owned)?;
                    let name = d
                        .get("name")
                        .or_else(|| d.get("deviceName"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("iPhone");
                    let model = d
                        .get("deviceType")
                        .or_else(|| d.get("productType"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("iPhone");
                    let (w, h, scale) = discovery::model_display_spec(&format!("{name} {model}"))
                        .unwrap_or((1179, 2556, 3.0));
                    Some(IosDevice {
                        name: name.to_owned(),
                        model: model.to_owned(),
                        ios_version: d
                            .get("firmwareVersion")
                            .or_else(|| d.get("productVersion"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("unknown")
                            .to_owned(),
                        connection: d
                            .get("connectionType")
                            .and_then(|x| x.as_str())
                            .unwrap_or("USB")
                            .to_owned(),
                        udid,
                        is_simulator: false,
                        width: w,
                        height: h,
                        scale,
                        pairing_state: Some("paired".to_owned()),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Extracts one JPEG frame from a multipart/x-mixed-replace WDA MJPEG stream chunk.
pub fn extract_mjpeg_frame(buffer: &[u8]) -> Option<(Vec<u8>, usize)> {
    let start = buffer.windows(2).position(|w| w == [0xFF, 0xD8])?;
    let end_rel = buffer[start + 2..]
        .windows(2)
        .position(|w| w == [0xFF, 0xD9])?;
    let end = start + 2 + end_rel + 2;
    let mut consumed = end;
    while consumed < buffer.len() && (buffer[consumed] == b'\r' || buffer[consumed] == b'\n') {
        consumed += 1;
    }
    Some((buffer[start..end].to_vec(), consumed))
}

pub struct IosAdapter<T: IosTransport> {
    pub device: IosDevice,
    pub transport: Arc<T>,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

impl<T: IosTransport + 'static> IosAdapter<T> {
    pub fn new(device: IosDevice, transport: Arc<T>, width: u32, height: u32) -> Self {
        let scale = device.scale;
        Self {
            device,
            transport,
            width,
            height,
            scale,
        }
    }

    pub fn for_device(device: IosDevice, transport: Arc<T>) -> Self {
        let (width, height) = (device.width, device.height);
        Self::new(device, transport, width, height)
    }

    pub fn screen_geometry(&self) -> IosScreenGeometry {
        IosScreenGeometry::portrait(self.width, self.height, self.scale)
    }

    pub async fn tap(&self, x: u32, y: u32) -> anyhow::Result<()> {
        self.transport
            .wda_actions(&self.device.udid, build_wda_tap_actions(x, y))
            .await
    }

    pub async fn swipe(
        &self,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        duration_ms: u64,
    ) -> anyhow::Result<()> {
        self.transport
            .wda_actions(
                &self.device.udid,
                build_wda_swipe_actions(x0, y0, x1, y1, duration_ms),
            )
            .await
    }

    /// Taps using model wire coordinates, applying the full 3-layer conversion to UIKit points.
    pub async fn tap_model(&self, mx: f64, my: f64, max_long_edge: u32) -> anyhow::Result<()> {
        let mapper = IosCoordMapper::for_stream(self.screen_geometry(), max_long_edge);
        let (px, py) = mapper.model_to_points(mx, my);
        self.tap(px, py).await
    }

    pub fn start_stream(
        &self,
        wda: WdaClient,
        max_long_edge: u32,
        fps: u32,
        bitrate: u32,
    ) -> anyhow::Result<IosStream<T>> {
        let screen = self.screen_geometry();
        let (vw, vh) = screen.stream_size(max_long_edge);
        let geometry = GeometryTracker::new(GeometrySnapshot::passthrough(vw, vh));
        Ok(IosStream {
            source: IosFrameSource::new(&self.device.udid, self.device.is_simulator, wda, fps),
            encoder: IosH264Encoder::new(max_long_edge, fps, bitrate)?,
            pending: std::collections::VecDeque::new(),
            executor: IosActionExecutor::new(
                &self.device.udid,
                Arc::clone(&self.transport),
                geometry,
                screen,
            ),
        })
    }
}

#[async_trait]
impl<T: IosTransport + 'static> DeviceAdapter for IosAdapter<T> {
    fn id(&self) -> &str {
        &self.device.udid
    }

    fn capabilities(&self) -> DeviceCapabilities {
        DeviceCapabilities::ios()
    }

    async fn list_displays(&self) -> anyhow::Result<Vec<DisplayInfo>> {
        Ok(vec![DisplayInfo {
            id: 0,
            name: self.device.name.clone(),
            width: self.width,
            height: self.height,
            density: (self.scale * 160.0).round() as u32,
            state: "ON".to_owned(),
            is_default: true,
            physical_id: Some(self.device.udid.clone()),
        }])
    }

    async fn screen_state(&self) -> anyhow::Result<ScreenState> {
        Ok(ScreenState {
            wakefulness: Wakefulness::Awake,
            display_on: true,
            locked: false,
        })
    }

    async fn screenshot_png(&self) -> anyhow::Result<Vec<u8>> {
        self.transport.screenshot_image(&self.device.udid).await
    }

    async fn launch_app(&self, app: &str) -> anyhow::Result<String> {
        let bundle = actions::resolve_ios_bundle_id(app);
        self.transport.launch_app(&self.device.udid, &bundle).await
    }

    async fn clipboard_get(&self) -> anyhow::Result<Option<String>> {
        self.transport.get_clipboard(&self.device.udid).await
    }

    async fn clipboard_set(&self, text: &str) -> anyhow::Result<()> {
        self.transport.set_clipboard(&self.device.udid, text).await
    }
}

/// `AdapterStream` implementation for iOS frame capture, OpenH264 encoding, and WDA input.
pub struct IosStream<T: IosTransport> {
    source: IosFrameSource,
    encoder: IosH264Encoder,
    pending: std::collections::VecDeque<AdapterFrame>,
    executor: IosActionExecutor<T>,
}

#[async_trait]
impl<T: IosTransport + Send + 'static> AdapterStream for IosStream<T> {
    async fn next_frame(&mut self) -> anyhow::Result<Option<AdapterFrame>> {
        if let Some(ev) = self.pending.pop_front() {
            return Ok(Some(ev));
        }
        let Some((img, _, _)) = self.source.next_image().await? else {
            return Ok(None);
        };
        let encoder = &mut self.encoder;
        let events = tokio::task::block_in_place(|| encoder.encode_image(&img))?;
        self.pending.extend(events);
        Ok(self.pending.pop_front())
    }

    async fn send_input(&mut self, action: InputAction) -> anyhow::Result<()> {
        use crate::skydive::events::{ComputerCommand, Coord};
        let abs = |v: f64| Coord::Absolute { absolute: v };
        let cmd = match action {
            InputAction::Tap { x, y } => ComputerCommand::Click {
                button: Some("left".to_owned()),
                x: Some(abs(x as f64)),
                y: Some(abs(y as f64)),
            },
            InputAction::Swipe {
                x0,
                y0,
                x1,
                y1,
                duration_ms,
            } => {
                self.executor
                    .execute(&ComputerCommand::Drag {
                        x: Some(abs(x0 as f64)),
                        y: Some(abs(y0 as f64)),
                    })
                    .await
                    .map_err(anyhow::Error::msg)?;
                let steps = (duration_ms.clamp(80, 2_000) / 32).clamp(2, 16) as usize;
                for i in 1..steps {
                    let t = i as f64 / steps as f64;
                    self.executor
                        .execute(&ComputerCommand::Move {
                            x: abs(x0 as f64 + (x1 as f64 - x0 as f64) * t),
                            y: abs(y0 as f64 + (y1 as f64 - y0 as f64) * t),
                        })
                        .await
                        .map_err(anyhow::Error::msg)?;
                }
                self.executor
                    .execute(&ComputerCommand::Move {
                        x: abs(x1 as f64),
                        y: abs(y1 as f64),
                    })
                    .await
                    .map_err(anyhow::Error::msg)?;
                ComputerCommand::Release
            }
            InputAction::Key { name } => ComputerCommand::Press {
                key: Some(name),
                name: None,
            },
            InputAction::Text { text } => ComputerCommand::Text { text },
            InputAction::Gesture { name } => ComputerCommand::Gesture { name },
            InputAction::Wake => return Ok(()),
            InputAction::Sleep => return Ok(()),
        };
        self.executor
            .execute(&cmd)
            .await
            .map_err(anyhow::Error::msg)
    }

    async fn close(&mut self) {}
}

/// Real CLI/HTTP transport backed by WebDriverAgent (`WdaClient`) plus `simctl` fallbacks.
#[derive(Debug, Clone)]
pub struct CliIosTransport {
    pub wda: WdaClient,
}

impl CliIosTransport {
    pub fn new(wda_base_url: impl Into<String>, wda_session_id: impl Into<String>) -> Self {
        Self {
            wda: WdaClient::new(wda_base_url, None).with_session_id(wda_session_id),
        }
    }

    pub fn from_env() -> Self {
        Self {
            wda: WdaClient::from_env(),
        }
    }

    pub fn discover_devices() -> Vec<IosDevice> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            tokio::task::block_in_place(|| handle.block_on(discovery::discover_all_devices()))
        } else if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(discovery::discover_all_devices())
        } else {
            Vec::new()
        }
    }
}

#[async_trait]
impl IosTransport for CliIosTransport {
    async fn screenshot_jpeg(&self, udid: &str) -> anyhow::Result<Vec<u8>> {
        self.screenshot_image(udid).await
    }

    async fn screenshot_image(&self, udid: &str) -> anyhow::Result<Vec<u8>> {
        if discovery::is_xcrun_available() {
            if let Ok(png) = discovery::simulator_screenshot_bytes(udid).await {
                return Ok(png);
            }
        }
        self.wda.screenshot_png().await
    }

    async fn wda_actions(&self, _udid: &str, actions: Value) -> anyhow::Result<()> {
        self.wda.perform_actions(actions).await
    }

    async fn set_clipboard(&self, _udid: &str, text: &str) -> anyhow::Result<()> {
        self.wda.set_clipboard(text).await
    }

    async fn get_clipboard(&self, _udid: &str) -> anyhow::Result<Option<String>> {
        self.wda.get_clipboard().await
    }

    async fn screen_metrics(&self, _udid: &str) -> anyhow::Result<Option<IosScreenGeometry>> {
        self.wda.screen_metrics().await.map(Some)
    }

    async fn homescreen(&self, _udid: &str) -> anyhow::Result<()> {
        self.wda.homescreen().await
    }

    async fn send_keys(&self, _udid: &str, text: &str) -> anyhow::Result<()> {
        self.wda.send_keys(text).await
    }

    async fn launch_app(&self, udid: &str, bundle_id: &str) -> anyhow::Result<String> {
        if discovery::is_xcrun_available() {
            if let Ok(msg) = discovery::simulator_launch_app(udid, bundle_id).await {
                return Ok(msg);
            }
        }
        self.wda.launch_app(bundle_id).await?;
        Ok(format!(
            "Activated {bundle_id} via WebDriverAgent on {udid}"
        ))
    }
}

/// `DeviceProvider` discovering physical iPhones and booted iOS simulators.
#[derive(Debug, Clone, Default)]
pub struct IosProvider;

#[async_trait]
impl crate::adapter::DeviceProvider for IosProvider {
    async fn discover(&self) -> anyhow::Result<Vec<crate::adb::DeviceInfo>> {
        let devices = discovery::discover_all_devices().await;
        Ok(devices
            .into_iter()
            .map(|d| {
                let (sw, sh) = d.stream_size(crate::geometry::DEFAULT_MAX_LONG_EDGE);
                crate::adb::DeviceInfo {
                    serial: d.udid,
                    brand: "Apple".to_owned(),
                    model: format!("{} (iOS)", d.model),
                    android_version: d.ios_version,
                    size: crate::adb::WindowSize {
                        physical: Some((d.width, d.height)),
                        override_size: None,
                    },
                    density: crate::adb::WindowDensity {
                        physical: Some((d.scale * 160.0).round() as u32),
                        override_density: None,
                    },
                    stream_width: sw,
                    stream_height: sh,
                }
            })
            .collect())
    }

    async fn connect(&self, id: &str) -> anyhow::Result<Box<dyn DeviceAdapter>> {
        let devices = discovery::discover_all_devices().await;
        let dev = devices
            .into_iter()
            .find(|d| d.udid == id)
            .ok_or_else(|| anyhow::anyhow!("iOS device '{id}' not found"))?;
        Ok(Box::new(IosAdapter::for_device(
            dev,
            Arc::new(CliIosTransport::from_env()),
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct MockIosTransport {
        actions: Mutex<Vec<Value>>,
        clipboard: Mutex<Option<String>>,
    }

    #[async_trait]
    impl IosTransport for MockIosTransport {
        async fn screenshot_jpeg(&self, _udid: &str) -> anyhow::Result<Vec<u8>> {
            Ok(vec![0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9])
        }

        async fn wda_actions(&self, _udid: &str, actions: Value) -> anyhow::Result<()> {
            self.actions.lock().unwrap().push(actions);
            Ok(())
        }

        async fn set_clipboard(&self, _udid: &str, text: &str) -> anyhow::Result<()> {
            *self.clipboard.lock().unwrap() = Some(text.to_owned());
            Ok(())
        }

        async fn get_clipboard(&self, _udid: &str) -> anyhow::Result<Option<String>> {
            Ok(self.clipboard.lock().unwrap().clone())
        }
    }

    #[tokio::test]
    async fn ios_mock_adapter_discovery_actions_and_clipboard() {
        let parsed = parse_cfgutil_json(
            r#"{"Devices":[{"UDID":"00008110-001122334455","name":"Test iPhone","deviceType":"iPhone15,2","firmwareVersion":"17.4"}]}"#,
        );
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].udid, "00008110-001122334455");
        assert_eq!(
            parse_idevice_id_output("00008110-AAA\n\n"),
            vec!["00008110-AAA"]
        );

        let mock = Arc::new(MockIosTransport::default());
        let adapter = IosAdapter::new(parsed[0].clone(), Arc::clone(&mock), 1179, 2556);
        assert_eq!(adapter.id(), "00008110-001122334455");
        assert_eq!(adapter.capabilities().platform, "ios");

        adapter.tap(300, 600).await.unwrap();
        adapter.swipe(590, 2400, 590, 1200, 250).await.unwrap();
        {
            let actions = mock.actions.lock().unwrap();
            assert_eq!(actions.len(), 2);
            assert_eq!(
                actions[0]["actions"][0]["actions"][1]["type"],
                "pointerDown"
            );
            assert_eq!(actions[1]["actions"][0]["actions"][2]["duration"], 250);
        }

        adapter.clipboard_set("hello iOS").await.unwrap();
        assert_eq!(
            adapter.clipboard_get().await.unwrap().as_deref(),
            Some("hello iOS")
        );

        let mjpeg =
            b"--boundary\r\nContent-Type: image/jpeg\r\n\r\n\xFF\xD8\xAA\xBB\xFF\xD9\r\n--boundary";
        let (frame, consumed) = extract_mjpeg_frame(mjpeg).unwrap();
        assert_eq!(frame, vec![0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9]);
        assert_eq!(&mjpeg[consumed..], b"--boundary");
    }
}
