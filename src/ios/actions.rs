use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::geometry::GeometryTracker;
use crate::skydive::events::{ComputerCommand, Coord};

use super::geometry::{IosCoordMapper, IosScreenGeometry};
use super::IosTransport;

/// Builds a WebDriverAgent W3C Actions payload for a single-finger tap.
pub fn build_wda_tap_actions(x: u32, y: u32) -> Value {
    json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": {"pointerType": "touch"},
            "actions": [
                {"type": "pointerMove", "duration": 0, "x": x, "y": y},
                {"type": "pointerDown", "button": 0},
                {"type": "pause", "duration": 60},
                {"type": "pointerUp", "button": 0}
            ]
        }]
    })
}

/// Builds a WebDriverAgent W3C Actions payload for a timed swipe between two UIKit points.
pub fn build_wda_swipe_actions(x0: u32, y0: u32, x1: u32, y1: u32, duration_ms: u64) -> Value {
    json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": {"pointerType": "touch"},
            "actions": [
                {"type": "pointerMove", "duration": 0, "x": x0, "y": y0},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerMove", "duration": duration_ms, "x": x1, "y": y1},
                {"type": "pointerUp", "button": 0}
            ]
        }]
    })
}

/// Builds a multi-waypoint W3C drag payload, interpolating intermediate points so iOS
/// recognizes continuous drags and scrolls smoothly in a single WDA `/actions` call.
pub fn build_wda_drag_path_actions(points: &[(u32, u32)], total_duration_ms: u64) -> Value {
    let Some(&(x0, y0)) = points.first() else {
        return build_wda_tap_actions(0, 0);
    };
    let Some(&(x1, y1)) = points.last() else {
        return build_wda_tap_actions(x0, y0);
    };
    let dist = ((x1 as f64 - x0 as f64).hypot(y1 as f64 - y0 as f64)) as u32;
    if points.len() < 2 || dist < 3 {
        return build_wda_tap_actions(x0, y0);
    }
    let steps = points.len().clamp(4, 24);
    let per_step = (total_duration_ms.clamp(80, 2_000) / steps as u64).max(8);
    let mut items = vec![
        json!({"type": "pointerMove", "duration": 0, "x": x0, "y": y0}),
        json!({"type": "pointerDown", "button": 0}),
    ];
    for (idx, &(px, py)) in points.iter().enumerate().skip(1) {
        if idx + 1 == points.len() {
            break;
        }
        items.push(json!({
            "type": "pointerMove",
            "duration": per_step,
            "x": px,
            "y": py
        }));
    }
    items.push(json!({
        "type": "pointerMove",
        "duration": per_step,
        "x": x1,
        "y": y1
    }));
    items.push(json!({"type": "pointerUp", "button": 0}));
    json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": {"pointerType": "touch"},
            "actions": items
        }]
    })
}

pub fn build_wda_long_press_actions(x: u32, y: u32, hold_ms: u64) -> Value {
    json!({
        "actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": {"pointerType": "touch"},
            "actions": [
                {"type": "pointerMove", "duration": 0, "x": x, "y": y},
                {"type": "pointerDown", "button": 0},
                {"type": "pause", "duration": hold_ms.clamp(100, 10_000)},
                {"type": "pointerUp", "button": 0}
            ]
        }]
    })
}

pub fn build_wda_pinch_actions(
    cx: u32,
    cy: u32,
    start_span: f64,
    end_span: f64,
    duration_ms: u64,
    max_w: u32,
    max_h: u32,
) -> Value {
    let clamp_pt = |x: f64, y: f64| -> (u32, u32) {
        (
            x.clamp(0.0, max_w.saturating_sub(1) as f64).round() as u32,
            y.clamp(0.0, max_h.saturating_sub(1) as f64).round() as u32,
        )
    };
    let (l0x, l0y) = clamp_pt(cx as f64 - start_span / 2.0, cy as f64);
    let (r0x, r0y) = clamp_pt(cx as f64 + start_span / 2.0, cy as f64);
    let (l1x, l1y) = clamp_pt(cx as f64 - end_span / 2.0, cy as f64);
    let (r1x, r1y) = clamp_pt(cx as f64 + end_span / 2.0, cy as f64);
    let dur = duration_ms.clamp(80, 2_000);
    let finger = |id: &str, p0: (u32, u32), p1: (u32, u32)| {
        json!({
            "type": "pointer",
            "id": id,
            "parameters": {"pointerType": "touch"},
            "actions": [
                {"type": "pointerMove", "duration": 0, "x": p0.0, "y": p0.1},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerMove", "duration": dur, "x": p1.0, "y": p1.1},
                {"type": "pointerUp", "button": 0}
            ]
        })
    };
    json!({
        "actions": [
            finger("finger1", (l0x, l0y), (l1x, l1y)),
            finger("finger2", (r0x, r0y), (r1x, r1y))
        ]
    })
}

/// Resolves common app aliases to Apple bundle identifiers (falls back to raw bundle ID).
pub fn resolve_ios_bundle_id(app: &str) -> String {
    let key = app.trim().to_ascii_lowercase();
    let bundle = match key.as_str() {
        "settings" | "设置" | "com.apple.preferences" => "com.apple.Preferences",
        "safari" | "浏览器" | "com.apple.mobilesafari" => "com.apple.mobilesafari",
        "camera" | "相机" | "com.apple.camera" => "com.apple.camera",
        "photos" | "照片" | "相册" | "com.apple.mobileslideshow" => "com.apple.mobileslideshow",
        "messages" | "信息" | "短信" | "com.apple.mobilesms" => "com.apple.MobileSMS",
        "mail" | "邮件" | "com.apple.mobilemail" => "com.apple.mobilemail",
        "maps" | "地图" | "com.apple.maps" => "com.apple.Maps",
        "calendar" | "日历" | "com.apple.mobilecal" => "com.apple.mobilecal",
        "notes" | "备忘录" | "com.apple.mobilenotes" => "com.apple.mobilenotes",
        "clock" | "时钟" | "com.apple.mobiletimer" => "com.apple.mobiletimer",
        "weather" | "天气" | "com.apple.weather" => "com.apple.weather",
        "app store" | "appstore" | "com.apple.appstore" => "com.apple.AppStore",
        "wechat" | "微信" => "com.tencent.xin",
        "alipay" | "支付宝" => "com.alipay.iphoneclient",
        _ => return app.trim().to_owned(),
    };
    bundle.to_owned()
}

#[derive(Debug, Clone, Copy)]
struct CursorState {
    wire_x: f64,
    wire_y: f64,
    dragging: bool,
}

/// Android-consistent `computer.*` command executor backed by WebDriverAgent W3C Actions.
pub struct IosActionExecutor<T: IosTransport> {
    pub udid: String,
    pub transport: Arc<T>,
    pub geometry: Arc<GeometryTracker>,
    pub screen: IosScreenGeometry,
    cursor: CursorState,
    drag_points: Vec<(u32, u32)>,
}

impl<T: IosTransport> IosActionExecutor<T> {
    pub fn new(
        udid: impl Into<String>,
        transport: Arc<T>,
        geometry: Arc<GeometryTracker>,
        screen: IosScreenGeometry,
    ) -> Self {
        let snap = geometry.load();
        Self {
            udid: udid.into(),
            transport,
            geometry,
            screen,
            cursor: CursorState {
                wire_x: snap.wire_w as f64 / 2.0,
                wire_y: snap.wire_h as f64 / 2.0,
                dragging: false,
            },
            drag_points: Vec::new(),
        }
    }

    pub fn set_screen(&mut self, screen: IosScreenGeometry) {
        self.screen = screen;
    }

    fn coord_value(c: &Coord) -> (Option<f64>, bool) {
        match c {
            Coord::Absolute { absolute } => (Some(*absolute), false),
            Coord::Relative { relative } => (Some(*relative), true),
            Coord::Scalar(v) => (Some(*v), false),
        }
    }

    fn apply_opt_coords(&mut self, x: Option<&Coord>, y: Option<&Coord>) {
        if let Some(x) = x {
            if let (Some(v), rel) = Self::coord_value(x) {
                self.cursor.wire_x = if rel { self.cursor.wire_x + v } else { v };
            }
        }
        if let Some(y) = y {
            if let (Some(v), rel) = Self::coord_value(y) {
                self.cursor.wire_y = if rel { self.cursor.wire_y + v } else { v };
            }
        }
    }

    fn mapper(&self) -> IosCoordMapper {
        let snap = self.geometry.load();
        IosCoordMapper::from_snapshot(self.screen, &snap)
    }

    fn clamp_point(&self, x: f64, y: f64) -> (u32, u32) {
        let (pw, ph) = self.screen.oriented_points();
        let x = if x.is_finite() { x } else { 0.0 };
        let y = if y.is_finite() { y } else { 0.0 };
        (
            x.clamp(1.0, (pw - 2.0).max(1.0)).round() as u32,
            y.clamp(1.0, (ph - 2.0).max(1.0)).round() as u32,
        )
    }

    fn edge_swipe(&self, from_left: bool) -> Value {
        let (pw, ph) = self.screen.oriented_points();
        let y = (ph * 0.5).round() as u32;
        let (x0, x1) = if from_left {
            (2, (pw * 0.38).round() as u32)
        } else {
            ((pw - 3.0).round() as u32, (pw * 0.62).round() as u32)
        };
        build_wda_swipe_actions(x0, y, x1, y, 220)
    }

    pub async fn execute(&mut self, cmd: &ComputerCommand) -> Result<(), String> {
        let mapper = self.mapper();
        let snap = self.geometry.load();
        match cmd {
            ComputerCommand::Move { x, y } => {
                self.apply_opt_coords(Some(x), Some(y));
                let (vx, vy) = snap.map_point(self.cursor.wire_x, self.cursor.wire_y);
                self.cursor.wire_x = vx as f64 * snap.wire_w as f64 / snap.video_w as f64;
                self.cursor.wire_y = vy as f64 * snap.wire_h as f64 / snap.video_h as f64;
                if self.cursor.dragging {
                    self.drag_points
                        .push(mapper.video_to_points(vx as f64, vy as f64));
                }
            }
            ComputerCommand::Click { x, y, .. } => {
                self.apply_opt_coords(x.as_ref(), y.as_ref());
                let (px, py) = mapper.model_to_points(self.cursor.wire_x, self.cursor.wire_y);
                self.transport
                    .wda_actions(&self.udid, build_wda_tap_actions(px, py))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            ComputerCommand::Drag { x, y } => {
                self.apply_opt_coords(x.as_ref(), y.as_ref());
                let (px, py) = mapper.model_to_points(self.cursor.wire_x, self.cursor.wire_y);
                self.cursor.dragging = true;
                self.drag_points.clear();
                self.drag_points.push((px, py));
            }
            ComputerCommand::Release => {
                if self.cursor.dragging {
                    let (px, py) = mapper.model_to_points(self.cursor.wire_x, self.cursor.wire_y);
                    self.drag_points.push((px, py));
                    let payload = build_wda_drag_path_actions(&self.drag_points, 280);
                    self.cursor.dragging = false;
                    self.drag_points.clear();
                    self.transport
                        .wda_actions(&self.udid, payload)
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            ComputerCommand::Scroll { dx, dy, x, y } => {
                self.apply_opt_coords(x.as_ref(), y.as_ref());
                let raw_dx = dx
                    .as_ref()
                    .map(Self::coord_value)
                    .and_then(|v| v.0)
                    .unwrap_or(0.0);
                let raw_dy = dy
                    .as_ref()
                    .map(Self::coord_value)
                    .and_then(|v| v.0)
                    .unwrap_or(0.0);
                let (pdx, pdy) = mapper.model_delta_to_points(raw_dx, raw_dy);
                let (sx, sy) = mapper.model_to_points(self.cursor.wire_x, self.cursor.wire_y);
                // Match Android ControlMsg::Scroll: content scroll dy > 0 swipes finger upward (y - dy).
                let (ex, ey) = self.clamp_point(sx as f64 - pdx, sy as f64 - pdy);
                self.transport
                    .wda_actions(&self.udid, build_wda_swipe_actions(sx, sy, ex, ey, 260))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            ComputerCommand::Sleep { ms } => {
                let ms = ms.unwrap_or(0.0).clamp(0.0, 30_000.0);
                if ms > 0.0 {
                    tokio::time::sleep(Duration::from_millis(ms as u64)).await;
                }
            }
            ComputerCommand::Press { key, name } => {
                let k = key.as_deref().or(name.as_deref()).unwrap_or("");
                let lower = k.trim().to_ascii_lowercase();
                match lower.as_str() {
                    "home" => self
                        .transport
                        .homescreen(&self.udid)
                        .await
                        .map_err(|e| e.to_string())?,
                    "back" => self
                        .transport
                        .wda_actions(&self.udid, self.edge_swipe(true))
                        .await
                        .map_err(|e| e.to_string())?,
                    "enter" | "return" => self
                        .transport
                        .send_keys(&self.udid, "\n")
                        .await
                        .map_err(|e| e.to_string())?,
                    "backspace" | "delete" => self
                        .transport
                        .send_keys(&self.udid, "\u{8}")
                        .await
                        .map_err(|e| e.to_string())?,
                    _ if k.chars().count() == 1 => self
                        .transport
                        .send_keys(&self.udid, k)
                        .await
                        .map_err(|e| e.to_string())?,
                    _ => tracing::debug!("ignoring unmapped iOS key '{k}'"),
                }
            }
            ComputerCommand::Text { text } => {
                if !text.is_empty() {
                    self.transport
                        .send_keys(&self.udid, text)
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            ComputerCommand::Fling {
                x,
                y,
                dx,
                dy,
                duration_ms,
            } => {
                self.apply_opt_coords(x.as_ref(), y.as_ref());
                let rdx = dx
                    .as_ref()
                    .map(Self::coord_value)
                    .and_then(|v| v.0)
                    .unwrap_or(0.0);
                let rdy = dy
                    .as_ref()
                    .map(Self::coord_value)
                    .and_then(|v| v.0)
                    .unwrap_or(-(snap.wire_h as f64 * 0.35));
                let (pdx, pdy) = mapper.model_delta_to_points(rdx, rdy);
                let (sx, sy) = mapper.model_to_points(self.cursor.wire_x, self.cursor.wire_y);
                let (ex, ey) = self.clamp_point(sx as f64 + pdx, sy as f64 + pdy);
                self.transport
                    .wda_actions(
                        &self.udid,
                        build_wda_swipe_actions(sx, sy, ex, ey, duration_ms.unwrap_or(180)),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            }
            ComputerCommand::Pinch {
                x,
                y,
                scale,
                span,
                duration_ms,
            } => {
                self.apply_opt_coords(x.as_ref(), y.as_ref());
                let (cx, cy) = mapper.model_to_points(self.cursor.wire_x, self.cursor.wire_y);
                let (pw, ph) = self.screen.oriented_points();
                let base_span = span
                    .map(|s| mapper.model_delta_to_points(s, 0.0).0)
                    .unwrap_or(pw * 0.25)
                    .max(12.0);
                let factor = scale.unwrap_or(1.6).clamp(0.2, 4.0);
                self.transport
                    .wda_actions(
                        &self.udid,
                        build_wda_pinch_actions(
                            cx,
                            cy,
                            base_span,
                            base_span * factor,
                            duration_ms.unwrap_or(240),
                            pw.round() as u32,
                            ph.round() as u32,
                        ),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            }
            ComputerCommand::LongPress { x, y, ms } => {
                self.apply_opt_coords(x.as_ref(), y.as_ref());
                let (px, py) = mapper.model_to_points(self.cursor.wire_x, self.cursor.wire_y);
                self.transport
                    .wda_actions(
                        &self.udid,
                        build_wda_long_press_actions(px, py, ms.unwrap_or(650)),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            }
            ComputerCommand::Gesture { name } => {
                let (pw, ph) = self.screen.oriented_points();
                let lower = name.trim().to_ascii_lowercase();
                match lower.as_str() {
                    "home" => self
                        .transport
                        .homescreen(&self.udid)
                        .await
                        .map_err(|e| e.to_string())?,
                    "back" | "back_left" => self
                        .transport
                        .wda_actions(&self.udid, self.edge_swipe(true))
                        .await
                        .map_err(|e| e.to_string())?,
                    "back_right" => self
                        .transport
                        .wda_actions(&self.udid, self.edge_swipe(false))
                        .await
                        .map_err(|e| e.to_string())?,
                    "notifications" | "notification" | "shade" => {
                        let x = (pw * 0.5).round() as u32;
                        self.transport
                            .wda_actions(
                                &self.udid,
                                build_wda_swipe_actions(x, 2, x, (ph * 0.45).round() as u32, 240),
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    "recents" | "overview" | "multitask" => {
                        let x = (pw * 0.5).round() as u32;
                        let y0 = (ph - 3.0).round() as u32;
                        let y1 = (ph * 0.45).round() as u32;
                        let payload = json!({
                            "actions": [{
                                "type": "pointer",
                                "id": "finger1",
                                "parameters": {"pointerType": "touch"},
                                "actions": [
                                    {"type": "pointerMove", "duration": 0, "x": x, "y": y0},
                                    {"type": "pointerDown", "button": 0},
                                    {"type": "pointerMove", "duration": 220, "x": x, "y": y1},
                                    {"type": "pause", "duration": 550},
                                    {"type": "pointerUp", "button": 0}
                                ]
                            }]
                        });
                        self.transport
                            .wda_actions(&self.udid, payload)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    _ => {}
                }
            }
            ComputerCommand::LaunchApp { app } => {
                let bundle = resolve_ios_bundle_id(app);
                self.transport
                    .launch_app(&self.udid, &bundle)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            ComputerCommand::Stop
            | ComputerCommand::Wait
            | ComputerCommand::TapText { .. }
            | ComputerCommand::Unknown => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use serde_json::json;

    use super::*;
    use crate::geometry::{GeometrySnapshot, DEFAULT_MAX_LONG_EDGE};

    #[derive(Default)]
    struct RecordingTransport {
        actions: Mutex<Vec<Value>>,
        keys: Mutex<Vec<String>>,
        homescreens: Mutex<usize>,
        launches: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl IosTransport for RecordingTransport {
        async fn screenshot_jpeg(&self, _udid: &str) -> anyhow::Result<Vec<u8>> {
            Ok(Vec::new())
        }

        async fn wda_actions(&self, _udid: &str, actions: Value) -> anyhow::Result<()> {
            self.actions.lock().unwrap().push(actions);
            Ok(())
        }

        async fn set_clipboard(&self, _udid: &str, _text: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn get_clipboard(&self, _udid: &str) -> anyhow::Result<Option<String>> {
            Ok(None)
        }

        async fn send_keys(&self, _udid: &str, text: &str) -> anyhow::Result<()> {
            self.keys.lock().unwrap().push(text.to_owned());
            Ok(())
        }

        async fn homescreen(&self, _udid: &str) -> anyhow::Result<()> {
            *self.homescreens.lock().unwrap() += 1;
            Ok(())
        }

        async fn launch_app(&self, _udid: &str, bundle_id: &str) -> anyhow::Result<String> {
            self.launches.lock().unwrap().push(bundle_id.to_owned());
            Ok("ok".to_owned())
        }
    }

    #[tokio::test]
    async fn maps_move_click_drag_release_scroll_key_text_like_android() {
        let transport = Arc::new(RecordingTransport::default());
        let screen = IosScreenGeometry::portrait(1206, 2622, 3.0);
        let (vw, vh) = screen.stream_size(DEFAULT_MAX_LONG_EDGE);
        let geometry = GeometryTracker::new(GeometrySnapshot::passthrough(vw, vh));
        let mut ex = IosActionExecutor::new("sim-1", Arc::clone(&transport), geometry, screen);

        let abs = |v: f64| Coord::Absolute { absolute: v };
        ex.execute(&ComputerCommand::Move {
            x: abs(406.0),
            y: abs(507.0),
        })
        .await
        .unwrap();
        // Hover move without drag must not emit a WDA request.
        assert!(transport.actions.lock().unwrap().is_empty());

        ex.execute(&ComputerCommand::Click {
            button: Some("left".to_owned()),
            x: None,
            y: None,
        })
        .await
        .unwrap();
        {
            let acts = transport.actions.lock().unwrap();
            assert_eq!(acts.len(), 1);
            assert_eq!(acts[0]["actions"][0]["actions"][0]["x"], json!(340));
            assert_eq!(acts[0]["actions"][0]["actions"][0]["y"], json!(420));
        }

        ex.execute(&ComputerCommand::Drag {
            x: Some(abs(100.0)),
            y: Some(abs(800.0)),
        })
        .await
        .unwrap();
        ex.execute(&ComputerCommand::Move {
            x: abs(240.0),
            y: abs(500.0),
        })
        .await
        .unwrap();
        ex.execute(&ComputerCommand::Move {
            x: abs(380.0),
            y: abs(300.0),
        })
        .await
        .unwrap();
        assert_eq!(transport.actions.lock().unwrap().len(), 1);
        ex.execute(&ComputerCommand::Release).await.unwrap();
        {
            let acts = transport.actions.lock().unwrap();
            assert_eq!(acts.len(), 2, "drag path flushes once on release");
            let items = acts[1]["actions"][0]["actions"].as_array().unwrap();
            assert_eq!(items[0]["x"], json!(84));
            assert_eq!(items[0]["y"], json!(662));
            assert_eq!(items.last().unwrap()["type"], json!("pointerUp"));
        }

        ex.execute(&ComputerCommand::Scroll {
            dx: None,
            dy: Some(abs(300.0)),
            x: Some(abs(240.0)),
            y: Some(abs(800.0)),
        })
        .await
        .unwrap();
        {
            let acts = transport.actions.lock().unwrap();
            let items = acts[2]["actions"][0]["actions"].as_array().unwrap();
            assert_eq!(items[0]["y"], json!(662));
            assert!(
                items[2]["y"].as_u64().unwrap() < 662,
                "positive scroll dy must swipe finger upward"
            );
        }

        ex.execute(&ComputerCommand::Press {
            key: Some("home".to_owned()),
            name: None,
        })
        .await
        .unwrap();
        assert_eq!(*transport.homescreens.lock().unwrap(), 1);

        ex.execute(&ComputerCommand::Text {
            text: "hello 你好".to_owned(),
        })
        .await
        .unwrap();
        assert_eq!(transport.keys.lock().unwrap().as_slice(), &["hello 你好"]);

        ex.execute(&ComputerCommand::LaunchApp {
            app: "设置".to_owned(),
        })
        .await
        .unwrap();
        assert_eq!(
            transport.launches.lock().unwrap().as_slice(),
            &["com.apple.Preferences"]
        );
    }

    #[test]
    fn bundle_aliases_cover_system_and_chinese_apps() {
        assert_eq!(resolve_ios_bundle_id("Settings"), "com.apple.Preferences");
        assert_eq!(resolve_ios_bundle_id("设置"), "com.apple.Preferences");
        assert_eq!(resolve_ios_bundle_id("微信"), "com.tencent.xin");
        assert_eq!(
            resolve_ios_bundle_id("com.example.custom"),
            "com.example.custom"
        );
    }
}
