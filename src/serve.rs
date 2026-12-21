use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::adb::Adb;
use crate::cli::{parse_model_slug, validate_audio_sources, MicSource, ServeArgs, SpeedTier};
use crate::reconnect::{ConnectionKind, ReconnectPolicy, StreamTier};
use crate::scrcpy::ScrcpyConfig;
use crate::session::SessionRegistry;
use crate::skydive::{run_session, ActionLogEntry, SessionOptions, SessionSummary};

#[derive(Clone)]
struct AppState {
    adb: Adb,
    default_serial: Option<String>,
    scrcpy: ScrcpyConfig,
    reasoning: String,
    speed: SpeedTier,
    model: Option<String>,
    sd_url: String,
    auth_file: PathBuf,
    secure_hint: bool,
    restore_clipboard: bool,
    uiautomator: bool,
    phone_audio: bool,
    mic: MicSource,
    registry: SessionRegistry,
    device_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
}

#[derive(Debug, Deserialize)]
struct TaskRequest {
    text: String,
    #[serde(default)]
    serial: Option<String>,
    #[serde(default = "default_wait_ms")]
    wait_ms: u64,
    #[serde(default)]
    speed: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    mic: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StopRequest {
    #[serde(default)]
    serial: Option<String>,
}

fn default_wait_ms() -> u64 {
    30_000
}

#[derive(Debug, Serialize)]
struct TaskResponse {
    serial: String,
    summary: Option<SessionSummary>,
    actions: Vec<ActionLogEntry>,
}

pub async fn serve(adb: Adb, args: ServeArgs, auth_file: PathBuf, sd_url: String) -> Result<()> {
    let tier = StreamTier::default_for(
        args.device
            .as_deref()
            .map(ConnectionKind::from_serial)
            .unwrap_or(ConnectionKind::Usb),
    );
    let state = AppState {
        adb,
        default_serial: args.device,
        scrcpy: ScrcpyConfig {
            max_long_edge: args.max_long_edge,
            fps: args.fps.unwrap_or(tier.fps),
            bitrate: args.bitrate.unwrap_or(tier.bitrate),
            display_id: args.display,
            video_codec: args.video_codec,
            phone_audio: args.phone_audio,
            phone_mic: args.mic == MicSource::Phone,
        },
        reasoning: args.reasoning.as_str().to_owned(),
        speed: args.speed,
        model: args.model,
        sd_url,
        auth_file,
        secure_hint: args.secure_hint,
        restore_clipboard: !args.no_clipboard_restore,
        uiautomator: args.uiautomator,
        phone_audio: args.phone_audio,
        mic: args.mic,
        registry: SessionRegistry::new(),
        device_locks: Arc::new(Mutex::new(HashMap::new())),
    };
    let app = Router::new()
        .route(
            "/healthz",
            get(|| async { Json(serde_json::json!({"ok": true})) }),
        )
        .route("/v1/sessions", get(list_sessions))
        .route("/v1/tasks", post(handle_task))
        .route("/stop", post(handle_stop))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(args.addr).await?;
    println!(
        "skyiphone serve listening on http://{}",
        listener.local_addr()?
    );
    axum::serve(listener, app).await?;
    Ok(())
}

async fn list_sessions(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({"sessions": state.registry.list().await}))
}

async fn handle_stop(
    State(state): State<AppState>,
    body: Option<Json<StopRequest>>,
) -> Json<serde_json::Value> {
    let serial = body.and_then(|b| b.0.serial);
    let stopped = state.registry.stop(serial.as_deref()).await;
    Json(serde_json::json!({"stopped": stopped}))
}

async fn handle_task(
    State(state): State<AppState>,
    Json(req): Json<TaskRequest>,
) -> std::result::Result<Json<TaskResponse>, (StatusCode, String)> {
    if req.text.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "`text` must not be empty".to_owned(),
        ));
    }
    let speed = match req.speed.as_deref() {
        Some(raw) => SpeedTier::parse_opt(raw).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid speed '{raw}' (expected 'default' or 'ultrafast')"),
            )
        })?,
        None => state.speed,
    };
    let model = match req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(parse_model_slug(raw).map_err(|e| (StatusCode::BAD_REQUEST, e))?),
        None => state.model.clone(),
    };
    let mic = resolve_task_mic(req.mic.as_deref(), state.mic, state.phone_audio)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    crate::auth::ensure_valid_credentials(&state.auth_file, crate::auth::DEFAULT_TOKEN_URL)
        .await
        .map_err(|e| (StatusCode::UNAUTHORIZED, format!("{e:#}")))?;
    let serial = state
        .adb
        .select_serial(req.serial.as_deref().or(state.default_serial.as_deref()))
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    // Per-serial mutex allows concurrent sessions across different devices while serializing per device.
    let dev_lock = {
        let mut locks = state.device_locks.lock().await;
        locks
            .entry(serial.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    };
    let _guard = dev_lock.lock().await;

    let mut scrcpy = state.scrcpy;
    let tier = StreamTier::default_for(ConnectionKind::from_serial(&serial));
    scrcpy.fps = tier.fps;
    scrcpy.bitrate = tier.bitrate;
    scrcpy.phone_mic = mic == MicSource::Phone;
    let log = Arc::new(Mutex::new(Vec::new()));
    let (stx, srx) = tokio::sync::watch::channel(false);
    let (ctx, crx) = tokio::sync::watch::channel(None);
    let (itx, _irx) = tokio::sync::mpsc::unbounded_channel();
    let summary_slot = Arc::new(Mutex::new(SessionSummary::default()));
    state
        .registry
        .insert(
            &serial,
            Arc::new(crate::session::ActiveSession {
                serial: serial.clone(),
                instruction_tx: itx,
                control_rx: crx,
                geometry: crate::geometry::GeometryTracker::new(
                    crate::geometry::GeometrySnapshot::passthrough(480, 1056),
                ),
                stop_tx: stx,
                summary: Arc::clone(&summary_slot),
            }),
        )
        .await;

    let opts = SessionOptions {
        adb: state.adb.clone(),
        serial: serial.clone(),
        scrcpy,
        platform: "macos".to_owned(),
        reasoning: state.reasoning.clone(),
        speed,
        model,
        text: Some(req.text),
        voice: false,
        mic,
        interactive_stdin: false,
        sd_url: state.sd_url.clone(),
        auth_file: state.auth_file.clone(),
        action_log: Some(Arc::clone(&log)),
        secure_hint: state.secure_hint,
        restore_clipboard: state.restore_clipboard,
        once: true,
        max_duration: Some(req.wait_ms as f64 / 1000.0),
        reconnect_policy: ReconnectPolicy::ScrcpyOnly,
        max_retries: 3,
        adaptive_bitrate: true,
        codec_fallback: true,
        uiautomator: state.uiautomator,
        phone_audio: state.phone_audio,
        instruction_rx: None,
        stop_rx: Some(srx),
        voice_rx: None,
        shared_control: Some(ctx),
        shared_geometry: None,
        observer: None,
    };
    let wait = Duration::from_millis(req.wait_ms.clamp(1_000, 300_000));
    let summary = tokio::time::timeout(wait, run_session(opts))
        .await
        .ok()
        .and_then(|r| r.ok());
    let actions = log.lock().await.clone();
    Ok(Json(TaskResponse {
        serial,
        summary,
        actions,
    }))
}

pub fn resolve_task_mic(
    raw: Option<&str>,
    default: MicSource,
    phone_audio: bool,
) -> std::result::Result<MicSource, String> {
    let mic = match raw {
        Some(value) => MicSource::parse_opt(value)
            .ok_or_else(|| format!("invalid mic '{value}' (expected 'computer' or 'phone')"))?,
        None => default,
    };
    validate_audio_sources(mic, phone_audio)?;
    Ok(mic)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_mic_uses_server_default_and_validates_override() {
        assert_eq!(
            resolve_task_mic(None, MicSource::Phone, false).unwrap(),
            MicSource::Phone
        );
        assert_eq!(
            resolve_task_mic(Some("computer"), MicSource::Phone, true).unwrap(),
            MicSource::Computer
        );
        assert_eq!(
            resolve_task_mic(Some("phone"), MicSource::Computer, false).unwrap(),
            MicSource::Phone
        );
        let bad = resolve_task_mic(Some("usb"), MicSource::Computer, false).unwrap_err();
        assert!(bad.contains("invalid mic 'usb'"));
        let conflict = resolve_task_mic(Some("phone"), MicSource::Computer, true).unwrap_err();
        assert!(conflict.contains("cannot be used together"));

        let req: TaskRequest =
            serde_json::from_str(r#"{"text":"open settings","mic":"phone","wait_ms":1000}"#)
                .unwrap();
        assert_eq!(req.mic.as_deref(), Some("phone"));
    }
}
