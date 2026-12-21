use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::discovery::{default_wda_mjpeg_url, default_wda_url};
use super::geometry::{IosOrientation, IosScreenGeometry};

fn wda_http_client() -> Result<reqwest::Client> {
    // WebDriverAgent runs on loopback (simulator / iproxy / CoreDevice tunnel) or LAN;
    // never route local device control traffic through HTTP_PROXY/HTTPS_PROXY.
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("skyiphone/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build WDA HTTP client")
}

/// Live HTTP client for a running WebDriverAgent (`WebDriverAgentRunner`) instance.
#[derive(Debug, Clone)]
pub struct WdaClient {
    pub base_url: String,
    pub mjpeg_url: String,
    session_id: Arc<Mutex<Option<String>>>,
    fps: u32,
    scaling_percent: u32,
}

impl WdaClient {
    pub fn new(base_url: impl Into<String>, mjpeg_url: Option<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let mjpeg_url = mjpeg_url
            .map(|s| s.trim_end_matches('/').to_owned())
            .unwrap_or_else(|| default_wda_mjpeg_url(&base_url));
        Self {
            base_url,
            mjpeg_url,
            session_id: Arc::new(Mutex::new(None)),
            fps: 15,
            scaling_percent: 40,
        }
    }

    pub fn from_env() -> Self {
        Self::new(default_wda_url(), None)
    }

    pub fn with_session_id(self, id: impl Into<String>) -> Self {
        let id = id.into();
        if !id.is_empty() {
            if let Ok(mut guard) = self.session_id.try_lock() {
                *guard = Some(id);
            }
        }
        self
    }

    pub fn with_video_tuning(mut self, fps: u32, scaling_percent: u32) -> Self {
        self.fps = fps.clamp(1, 30);
        self.scaling_percent = scaling_percent.clamp(10, 100);
        self
    }

    pub async fn status(&self) -> Result<Value> {
        let client = wda_http_client()?;
        let resp = client
            .get(format!("{}/status", self.base_url))
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .with_context(|| {
                format!(
                    "WebDriverAgent unreachable at {} (start WebDriverAgentRunner or set SKYIPHONE_WDA_URL)",
                    self.base_url
                )
            })?;
        let v: Value = resp.json().await?;
        Ok(v.get("value").cloned().unwrap_or(v))
    }

    pub async fn is_ready(&self) -> bool {
        self.status()
            .await
            .ok()
            .and_then(|v| v.get("ready").and_then(|r| r.as_bool()))
            .unwrap_or(false)
    }

    /// Returns a live WDA session ID, creating and tuning one for whole-device control if needed.
    pub async fn ensure_session(&self) -> Result<String> {
        let mut guard = self.session_id.lock().await;
        if let Some(existing) = guard.clone() {
            let client = wda_http_client()?;
            if let Ok(resp) = client
                .get(format!("{}/session/{existing}", self.base_url))
                .timeout(Duration::from_secs(3))
                .send()
                .await
            {
                if resp.status().is_success() {
                    return Ok(existing);
                }
            }
        }
        let client = wda_http_client()?;
        let resp = client
            .post(format!("{}/session", self.base_url))
            .timeout(Duration::from_secs(20))
            .json(&json!({"capabilities": {"alwaysMatch": {}}}))
            .send()
            .await
            .context("failed to create WebDriverAgent session")?;
        let v = Self::decode_wda_response(resp).await?;
        let sid = v
            .pointer("/value/sessionId")
            .or_else(|| v.get("sessionId"))
            .and_then(|s| s.as_str())
            .ok_or_else(|| anyhow::anyhow!("WDA /session response missing sessionId: {v}"))?
            .to_owned();
        let _ = client
            .post(format!("{}/session/{sid}/appium/settings", self.base_url))
            .timeout(Duration::from_secs(5))
            .json(&json!({
                "settings": {
                    "waitForIdleTimeout": 0,
                    "animationCoolOffTimeout": 0,
                    "mjpegServerFramerate": self.fps,
                    "mjpegScalingFactor": self.scaling_percent as f64,
                    "mjpegServerScreenshotQuality": 60,
                    "maxTypingFrequency": 60
                }
            }))
            .send()
            .await;
        *guard = Some(sid.clone());
        Ok(sid)
    }

    async fn decode_wda_response(resp: reqwest::Response) -> Result<Value> {
        let status = resp.status();
        let v: Value = resp
            .json()
            .await
            .with_context(|| format!("WDA returned non-JSON HTTP {status}"))?;
        if !status.is_success() {
            let msg = v
                .pointer("/value/message")
                .or_else(|| v.pointer("/value/error"))
                .and_then(|s| s.as_str())
                .unwrap_or("unknown WDA error");
            anyhow::bail!("WDA HTTP {status}: {msg}");
        }
        if let Some(err) = v.pointer("/value/error").and_then(|e| e.as_str()) {
            let msg = v
                .pointer("/value/message")
                .and_then(|s| s.as_str())
                .unwrap_or(err);
            anyhow::bail!("WDA error ({err}): {msg}");
        }
        Ok(v)
    }

    async fn session_get(&self, path: &str) -> Result<Value> {
        let sid = self.ensure_session().await?;
        let client = wda_http_client()?;
        let resp = client
            .get(format!("{}/session/{sid}{path}", self.base_url))
            .timeout(Duration::from_secs(15))
            .send()
            .await?;
        Self::decode_wda_response(resp).await
    }

    async fn session_post(&self, path: &str, body: &Value) -> Result<Value> {
        let sid = self.ensure_session().await?;
        let client = wda_http_client()?;
        let resp = client
            .post(format!("{}/session/{sid}{path}", self.base_url))
            .timeout(Duration::from_secs(30))
            .json(body)
            .send()
            .await?;
        Self::decode_wda_response(resp).await
    }

    /// Queries `/wda/screen` (scale + UIKit point size) and `/orientation`, converting to physical pixels.
    pub async fn screen_metrics(&self) -> Result<IosScreenGeometry> {
        let screen = self.session_get("/wda/screen").await?;
        let orientation_raw = self
            .session_get("/orientation")
            .await
            .ok()
            .and_then(|v| v.get("value").and_then(|s| s.as_str()).map(str::to_owned))
            .unwrap_or_else(|| "PORTRAIT".to_owned());
        let orientation = IosOrientation::from_wda(&orientation_raw);
        let val = &screen["value"];
        let scale = val
            .get("scale")
            .and_then(|s| s.as_f64())
            .unwrap_or(3.0)
            .max(1.0);
        let pt_w = val
            .pointer("/screenSize/width")
            .and_then(|v| v.as_f64())
            .unwrap_or(402.0);
        let pt_h = val
            .pointer("/screenSize/height")
            .and_then(|v| v.as_f64())
            .unwrap_or(874.0);
        let px_w = (pt_w * scale).round() as u32;
        let px_h = (pt_h * scale).round() as u32;
        let (portrait_w, portrait_h) = if orientation.is_landscape() {
            (px_h, px_w)
        } else {
            (px_w, px_h)
        };
        Ok(IosScreenGeometry::new(
            portrait_w,
            portrait_h,
            scale,
            orientation,
        ))
    }

    /// Captures a PNG screenshot from WDA `/screenshot`.
    pub async fn screenshot_png(&self) -> Result<Vec<u8>> {
        let v = self.session_get("/screenshot").await?;
        let b64 = v
            .get("value")
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow::anyhow!("WDA /screenshot missing base64 value"))?;
        Ok(base64::engine::general_purpose::STANDARD.decode(b64)?)
    }

    /// Submits a WebDriver W3C Actions payload to `/session/:id/actions`.
    pub async fn perform_actions(&self, actions: Value) -> Result<()> {
        self.session_post("/actions", &actions).await?;
        Ok(())
    }

    /// Types UTF-8 text via `/session/:id/wda/keys` (array of single-character strings).
    pub async fn send_keys(&self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let values: Vec<String> = text.chars().map(|c| c.to_string()).collect();
        self.session_post("/wda/keys", &json!({"value": values}))
            .await?;
        Ok(())
    }

    /// Returns to SpringBoard via sessionless `POST /wda/homescreen`.
    pub async fn homescreen(&self) -> Result<()> {
        let _ = self.ensure_session().await?;
        let client = wda_http_client()?;
        let resp = client
            .post(format!("{}/wda/homescreen", self.base_url))
            .timeout(Duration::from_secs(10))
            .json(&json!({}))
            .send()
            .await?;
        Self::decode_wda_response(resp).await?;
        Ok(())
    }

    pub async fn press_button(&self, name: &str) -> Result<()> {
        self.session_post("/wda/pressButton", &json!({"name": name}))
            .await?;
        Ok(())
    }

    pub async fn launch_app(&self, bundle_id: &str) -> Result<()> {
        self.session_post("/wda/apps/activate", &json!({"bundleId": bundle_id}))
            .await?;
        Ok(())
    }

    /// Returns the foreground app's bundle identifier via `/session/:id/wda/activeAppInfo`.
    pub async fn active_bundle_id(&self) -> Result<String> {
        let v = self.session_get("/wda/activeAppInfo").await?;
        v.pointer("/value/bundleId")
            .and_then(|s| s.as_str())
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("WDA activeAppInfo missing bundleId: {v}"))
    }

    pub async fn set_clipboard(&self, text: &str) -> Result<()> {
        let content = base64::engine::general_purpose::STANDARD.encode(text);
        self.session_post(
            "/wda/setPasteboard",
            &json!({"content": content, "contentType": "plaintext"}),
        )
        .await?;
        Ok(())
    }

    pub async fn get_clipboard(&self) -> Result<Option<String>> {
        let v = self
            .session_post("/wda/getPasteboard", &json!({"contentType": "plaintext"}))
            .await?;
        let Some(b64) = v.get("value").and_then(|x| x.as_str()) else {
            return Ok(None);
        };
        if b64.is_empty() {
            return Ok(None);
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Opens the multipart/x-mixed-replace MJPEG stream (default port 9100).
    pub async fn open_mjpeg_stream(
        &self,
    ) -> Result<impl futures_util::Stream<Item = reqwest::Result<bytes::Bytes>>> {
        use futures_util::StreamExt;
        let _ = self.ensure_session().await?;
        let client = wda_http_client()?;
        let resp = client
            .get(&self.mjpeg_url)
            .timeout(Duration::from_secs(3600))
            .send()
            .await
            .with_context(|| format!("failed to connect WDA MJPEG stream at {}", self.mjpeg_url))?;
        if !resp.status().is_success() {
            anyhow::bail!("WDA MJPEG stream HTTP {}", resp.status());
        }
        Ok(resp.bytes_stream().boxed())
    }
}
