use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bytes::Bytes;
use serde::Serialize;
use tokio::sync::{mpsc, Mutex, Notify};
use webrtc::media::Sample;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::rtp_transceiver::rtp_codec::RTPCodecType;

use crate::adapter::AdapterFrame;
use crate::auth::{ensure_valid_credentials, DEFAULT_TOKEN_URL};
use crate::geometry::{GeometrySnapshot, GeometryTracker};
use crate::media::audio::{MicrophoneCapture, OpusVoipEncoder};
use crate::media::webrtc::{create_peer_and_offer_with_codec, RtcpStats};
use crate::scrcpy::VideoCodec;
use crate::skydive::events::{
    build_command_results, build_input_text_append, unix_millis_f64, CommandResult, ServerEvent,
};
use crate::skydive::handshake::{create_session_with_config, SessionConfig};
use crate::skydive::{ActionLogEntry, SessionSummary};

use super::actions::IosActionExecutor;
use super::discovery::{infer_scale, png_dimensions, simulator_screenshot_bytes};
use super::geometry::IosScreenGeometry;
use super::video::{IosFrameSource, IosH264Encoder, IosStreamMetrics};
use super::wda::WdaClient;

pub struct IosSessionOptions {
    pub udid: String,
    pub is_simulator: bool,
    pub device_name: String,
    pub wda_url: String,
    pub mjpeg_url: Option<String>,
    pub max_long_edge: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub platform: String,
    pub reasoning: String,
    pub speed: crate::cli::SpeedTier,
    pub model: Option<String>,
    pub text: Option<String>,
    pub voice: bool,
    pub interactive_stdin: bool,
    pub sd_url: String,
    pub auth_file: PathBuf,
    pub action_log: Option<Arc<Mutex<Vec<ActionLogEntry>>>>,
    pub once: bool,
    pub max_duration: Option<f64>,
    pub instruction_rx: Option<mpsc::UnboundedReceiver<String>>,
    pub stop_rx: Option<tokio::sync::watch::Receiver<bool>>,
    pub voice_rx: Option<tokio::sync::watch::Receiver<bool>>,
    pub observer: Option<Arc<dyn crate::skydive::SessionObserver>>,
}

impl IosSessionOptions {
    pub fn for_device(
        udid: impl Into<String>,
        is_simulator: bool,
        auth_file: PathBuf,
        sd_url: impl Into<String>,
    ) -> Self {
        Self {
            udid: udid.into(),
            is_simulator,
            device_name: "iPhone".to_owned(),
            wda_url: super::discovery::default_wda_url(),
            mjpeg_url: None,
            max_long_edge: 1056,
            fps: 15,
            bitrate: 2_000_000,
            platform: "macos".to_owned(),
            reasoning: "low".to_owned(),
            speed: crate::cli::SpeedTier::Default,
            model: None,
            text: None,
            voice: false,
            interactive_stdin: false,
            sd_url: sd_url.into(),
            auth_file,
            action_log: None,
            once: true,
            max_duration: Some(15.0),
            instruction_rx: None,
            stop_rx: None,
            voice_rx: None,
            observer: None,
        }
    }
}

impl Clone for IosSessionOptions {
    fn clone(&self) -> Self {
        Self {
            udid: self.udid.clone(),
            is_simulator: self.is_simulator,
            device_name: self.device_name.clone(),
            wda_url: self.wda_url.clone(),
            mjpeg_url: self.mjpeg_url.clone(),
            max_long_edge: self.max_long_edge,
            fps: self.fps,
            bitrate: self.bitrate,
            platform: self.platform.clone(),
            reasoning: self.reasoning.clone(),
            speed: self.speed,
            model: self.model.clone(),
            text: self.text.clone(),
            voice: self.voice,
            interactive_stdin: self.interactive_stdin,
            sd_url: self.sd_url.clone(),
            auth_file: self.auth_file.clone(),
            action_log: self.action_log.clone(),
            once: self.once,
            max_duration: self.max_duration,
            instruction_rx: None,
            stop_rx: self.stop_rx.clone(),
            voice_rx: self.voice_rx.clone(),
            observer: self.observer.clone(),
        }
    }
}

impl std::fmt::Debug for IosSessionOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IosSessionOptions")
            .field("udid", &self.udid)
            .field("is_simulator", &self.is_simulator)
            .field("device_name", &self.device_name)
            .field("wda_url", &self.wda_url)
            .field("max_long_edge", &self.max_long_edge)
            .field("fps", &self.fps)
            .field("bitrate", &self.bitrate)
            .field("speed", &self.speed)
            .field("once", &self.once)
            .field("max_duration", &self.max_duration)
            .field("has_observer", &self.observer.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct IosSessionSummary {
    #[serde(flatten)]
    pub base: SessionSummary,
    pub metrics: IosStreamMetrics,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct IosDryRunReport {
    pub udid: String,
    pub device_name: String,
    pub video_width: u32,
    pub video_height: u32,
    pub points_width: f64,
    pub points_height: f64,
    pub scale: f64,
    pub frames: u64,
    pub elapsed_secs: f64,
    pub fps: f64,
    pub avg_capture_ms: f64,
    pub avg_encode_ms: f64,
    pub source: String,
}

struct IosVideoFeed {
    latest: Option<(Bytes, Duration)>,
    last_idr: Option<Bytes>,
    seq: u64,
    frames: u64,
}

struct IosSharedVideo {
    feed: Mutex<IosVideoFeed>,
    notify: Notify,
    force_seq: AtomicU64,
    keyframe_requested: AtomicBool,
    stop: AtomicBool,
}

impl IosSharedVideo {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            feed: Mutex::new(IosVideoFeed {
                latest: None,
                last_idr: None,
                seq: 0,
                frames: 0,
            }),
            notify: Notify::new(),
            force_seq: AtomicU64::new(0),
            keyframe_requested: AtomicBool::new(true),
            stop: AtomicBool::new(false),
        })
    }
}

/// Resolves current screen geometry from WDA when reachable, otherwise from `simctl` PNG headers.
pub async fn probe_screen_geometry(
    wda: &WdaClient,
    udid: &str,
    is_simulator: bool,
) -> Result<IosScreenGeometry> {
    let wda_err = match wda.screen_metrics().await {
        Ok(geo) => return Ok(geo),
        Err(e) => e,
    };
    if is_simulator {
        let png = simulator_screenshot_bytes(udid).await?;
        if let Some((w, h)) = png_dimensions(&png) {
            let (pw, ph) = if w > h { (h, w) } else { (w, h) };
            let scale = infer_scale(pw, ph, "");
            return Ok(IosScreenGeometry::portrait(pw, ph, scale));
        }
    }
    anyhow::bail!(
        "unable to determine iOS screen geometry for {udid}: WebDriverAgent at {} failed ({wda_err:#}) and simctl fallback failed",
        wda.base_url
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_ios_video_pipeline(
    shared: Arc<IosSharedVideo>,
    geometry: Arc<GeometryTracker>,
    screen: Arc<Mutex<IosScreenGeometry>>,
    mut source: IosFrameSource,
    wda: WdaClient,
    max_long_edge: u32,
    fps: u32,
    bitrate: u32,
    metrics: Arc<Mutex<IosStreamMetrics>>,
    observer: Option<Arc<dyn crate::skydive::SessionObserver>>,
    mut stop_rx: Option<tokio::sync::watch::Receiver<bool>>,
) -> tokio::task::JoinHandle<Result<()>> {
    tokio::spawn(async move {
        let encode_cfg = (max_long_edge, fps, bitrate);
        let mut encoder = tokio::task::spawn_blocking(move || {
            IosH264Encoder::new(encode_cfg.0, encode_cfg.1, encode_cfg.2)
        })
        .await??;

        while !shared.stop.load(Ordering::SeqCst) {
            if stop_rx.as_mut().is_some_and(|rx| *rx.borrow_and_update()) {
                break;
            }
            let next = source.next_image();
            tokio::pin!(next);
            let stopped = stop_rx.as_mut().is_some_and(|rx| *rx.borrow_and_update());
            let image = async {
                if stopped {
                    return Ok(None);
                }
                match stop_rx.as_mut() {
                    Some(rx) => {
                        tokio::select! {
                            res = &mut next => res,
                            _ = rx.changed() => Ok(None),
                        }
                    }
                    None => next.await,
                }
            };
            let Some((img_bytes, capture_dur, source_name)) = image.await? else {
                break;
            };
            if let Some(obs) = &observer {
                obs.on_preview_image(&img_bytes, img_bytes.starts_with(&[0xFF, 0xD8]));
            }
            let force_idr = shared.keyframe_requested.swap(false, Ordering::SeqCst);
            let t_enc = Instant::now();
            let (returned_encoder, encode_res) = tokio::task::spawn_blocking(move || {
                if force_idr {
                    encoder.request_keyframe();
                }
                let res = encoder.encode_image(&img_bytes);
                (encoder, res)
            })
            .await?;
            encoder = returned_encoder;
            let events = match encode_res {
                Ok(events) => events,
                Err(e) => {
                    tracing::warn!("iOS frame encode failed: {e}");
                    continue;
                }
            };
            let encode_dur = t_enc.elapsed();
            let frame_dur = Duration::from_secs_f64(1.0 / fps.max(1) as f64);

            for ev in events {
                match ev {
                    AdapterFrame::StreamMeta { width, height } => {
                        geometry.update_video_size(width, height);
                        if let Ok(next_geo) = wda.screen_metrics().await {
                            *screen.lock().await = next_geo;
                        }
                    }
                    AdapterFrame::VideoConfig { .. } => {}
                    AdapterFrame::VideoFrame { keyframe, data, .. } => {
                        let mut feed = shared.feed.lock().await;
                        if keyframe {
                            feed.last_idr = Some(data.clone());
                        }
                        feed.latest = Some((data, frame_dur));
                        feed.seq += 1;
                        feed.frames += 1;
                    }
                    _ => {}
                }
            }
            {
                let mut m = metrics.lock().await;
                m.frames_captured += 1;
                m.frames_encoded += 1;
                m.total_capture_ms += capture_dur.as_secs_f64() * 1000.0;
                m.total_encode_ms += encode_dur.as_secs_f64() * 1000.0;
                m.last_capture_ms = capture_dur.as_secs_f64() * 1000.0;
                m.last_encode_ms = encode_dur.as_secs_f64() * 1000.0;
                m.source = source_name.to_owned();
            }
            shared.notify.notify_waiters();
        }
        Ok(())
    })
}

/// Measures live iOS capture + H.264 encode FPS and latency without contacting Skydive.
pub async fn dry_run_ios(opts: &IosSessionOptions, duration_secs: f64) -> Result<IosDryRunReport> {
    let wda = WdaClient::new(&opts.wda_url, opts.mjpeg_url.clone()).with_video_tuning(opts.fps, 40);
    let screen = probe_screen_geometry(&wda, &opts.udid, opts.is_simulator).await?;
    let (vw, vh) = screen.stream_size(opts.max_long_edge);
    let geometry = GeometryTracker::new(GeometrySnapshot::passthrough(vw, vh));
    let shared = IosSharedVideo::new();
    let metrics = Arc::new(Mutex::new(IosStreamMetrics::default()));
    let source = IosFrameSource::new(&opts.udid, opts.is_simulator, wda.clone(), opts.fps);
    let pipeline = spawn_ios_video_pipeline(
        Arc::clone(&shared),
        geometry,
        Arc::new(Mutex::new(screen)),
        source,
        wda,
        opts.max_long_edge,
        opts.fps,
        opts.bitrate,
        Arc::clone(&metrics),
        None,
        None,
    );
    let secs = duration_secs.clamp(1.0, 30.0);
    let t0 = Instant::now();
    tokio::time::sleep(Duration::from_secs_f64(secs)).await;
    shared.stop.store(true, Ordering::SeqCst);
    pipeline.abort();
    let elapsed = t0.elapsed().as_secs_f64();
    let m = metrics.lock().await.clone();
    let (pt_w, pt_h) = screen.oriented_points();
    Ok(IosDryRunReport {
        udid: opts.udid.clone(),
        device_name: opts.device_name.clone(),
        video_width: vw,
        video_height: vh,
        points_width: pt_w,
        points_height: pt_h,
        scale: screen.scale,
        frames: m.frames_encoded,
        elapsed_secs: elapsed,
        fps: m.frames_encoded as f64 / elapsed.max(0.001),
        avg_capture_ms: m.avg_capture_ms(),
        avg_encode_ms: m.avg_encode_ms(),
        source: m.source,
    })
}

/// Runs a full Skydive WebRTC + `skydive_v1` DataChannel session against an iOS simulator or iPhone.
pub async fn run_ios_session(mut opts: IosSessionOptions) -> Result<IosSessionSummary> {
    if let Some(obs) = &opts.observer {
        obs.on_phase(crate::skydive::SessionPhase::Connecting);
    }
    let wda = WdaClient::new(&opts.wda_url, opts.mjpeg_url.clone()).with_video_tuning(opts.fps, 40);
    let screen_geo = probe_screen_geometry(&wda, &opts.udid, opts.is_simulator).await?;
    let (vw, vh) = screen_geo.stream_size(opts.max_long_edge);
    let (pt_w, pt_h) = screen_geo.oriented_points();
    let geometry = GeometryTracker::new(GeometrySnapshot::passthrough(vw, vh));
    println!(
        "Connected to iOS device {} ({}): screen {}x{} px ({}x{} pt @{}x), stream {}x{}",
        opts.udid,
        opts.device_name,
        screen_geo.oriented_physical().0,
        screen_geo.oriented_physical().1,
        pt_w,
        pt_h,
        screen_geo.scale,
        vw,
        vh
    );

    let creds = ensure_valid_credentials(&opts.auth_file, DEFAULT_TOKEN_URL).await?;
    let shared = IosSharedVideo::new();
    let metrics = Arc::new(Mutex::new(IosStreamMetrics::default()));
    let screen = Arc::new(Mutex::new(screen_geo));
    let source = IosFrameSource::new(&opts.udid, opts.is_simulator, wda.clone(), opts.fps);
    let pipeline = spawn_ios_video_pipeline(
        Arc::clone(&shared),
        Arc::clone(&geometry),
        Arc::clone(&screen),
        source,
        wda.clone(),
        opts.max_long_edge,
        opts.fps,
        opts.bitrate,
        Arc::clone(&metrics),
        opts.observer.clone(),
        opts.stop_rx.clone(),
    );

    let result = run_ios_bridge(
        &mut opts, &creds, &wda, &geometry, &screen, &shared, &metrics,
    )
    .await;
    shared.stop.store(true, Ordering::SeqCst);
    pipeline.abort();

    let mut summary = result?;
    summary.metrics = metrics.lock().await.clone();
    summary.base.frames_received = summary.metrics.frames_encoded;
    Ok(summary)
}

async fn run_ios_bridge(
    opts: &mut IosSessionOptions,
    creds: &crate::auth::AuthCredentials,
    wda: &WdaClient,
    geometry: &Arc<GeometryTracker>,
    screen: &Arc<Mutex<IosScreenGeometry>>,
    shared: &Arc<IosSharedVideo>,
    metrics: &Arc<Mutex<IosStreamMetrics>>,
) -> Result<IosSessionSummary> {
    let transport = Arc::new(SessionTransport {
        udid: opts.udid.clone(),
        is_simulator: opts.is_simulator,
        wda: wda.clone(),
    });
    let executor = Arc::new(Mutex::new(IosActionExecutor::new(
        &opts.udid,
        transport,
        Arc::clone(geometry),
        *screen.lock().await,
    )));
    let sigterm = crate::signal::sigterm_future()
        .await
        .context("failed to install SIGTERM handler")?;
    tokio::pin!(sigterm);
    let mut instruction_rx = opts.instruction_rx.take();
    let mut stop_rx = opts.stop_rx.take();
    let mut voice_rx = opts.voice_rx.take();
    let mut current_phase = crate::skydive::SessionPhase::Connecting;
    let set_phase = |phase: crate::skydive::SessionPhase,
                     current: &mut crate::skydive::SessionPhase| {
        if *current != phase {
            *current = phase;
            if let Some(obs) = &opts.observer {
                obs.on_phase(phase);
            }
        }
    };
    let http_client = crate::http::build_http_client()?;
    let actions_executed = AtomicU64::new(0);

    let (peer, offer_sdp) = create_peer_and_offer_with_codec(VideoCodec::H264).await?;
    let stop_notify = Arc::new(Notify::new());
    let (dc_msg_tx, mut dc_msg_rx) = mpsc::unbounded_channel::<String>();

    peer.data_channel.on_message(Box::new(move |msg| {
        let dc_msg_tx = dc_msg_tx.clone();
        Box::pin(async move {
            if msg.is_string {
                if let Ok(text) = String::from_utf8(msg.data.to_vec()) {
                    let _ = dc_msg_tx.send(text);
                }
            }
        })
    }));
    peer.pc.on_peer_connection_state_change(Box::new({
        let stop_notify = Arc::clone(&stop_notify);
        move |state| {
            let stop_notify = Arc::clone(&stop_notify);
            Box::pin(async move {
                tracing::info!("iOS WebRTC peer state: {state}");
                if matches!(
                    state,
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
                ) {
                    stop_notify.notify_waiters();
                }
            })
        }
    }));
    peer.pc
        .on_track(Box::new(move |track, _receiver, _transceiver| {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 1500];
                while track.read(&mut buf).await.is_ok() {}
            });
            Box::pin(async move {})
        }));

    let session_model = crate::cli::resolve_model(opts.speed, opts.model.as_deref());
    let hs = match create_session_with_config(
        &http_client,
        &opts.sd_url,
        creds,
        &offer_sdp,
        &SessionConfig {
            platform: opts.platform.clone(),
            reasoning_effort: opts.reasoning.clone(),
            model: Some(session_model.clone()),
        },
    )
    .await
    {
        Ok(hs) => hs,
        Err(e) => {
            let _ = peer.pc.close().await;
            return Err(anyhow::anyhow!("{e}"));
        }
    };
    let session_id = hs.session.id.clone();
    println!(
        "Connected iOS session {session_id} (model={}, reasoning={}, codec=h264, {}kbps@{}fps)",
        session_model,
        opts.reasoning,
        opts.bitrate / 1000,
        opts.fps
    );
    peer.apply_answer_with_codec(&hs.transport.sdp, VideoCodec::H264)
        .await?;

    let rtcp_stats = Arc::new(Mutex::new(RtcpStats::default()));
    for sender in peer.pc.get_senders().await {
        if let Some(track) = sender.track().await {
            if track.kind() == RTPCodecType::Video {
                let kf_shared = Arc::clone(shared);
                peer.spawn_rtcp_keyframe_listener(
                    sender,
                    move || {
                        kf_shared.keyframe_requested.store(true, Ordering::SeqCst);
                    },
                    Arc::clone(&rtcp_stats),
                );
            }
        }
    }

    let video_track = Arc::clone(&peer.video_track);
    let pc_for_video = Arc::clone(&peer.pc);
    let sv = Arc::clone(shared);
    let video_task = tokio::spawn(async move {
        let mut last_sent_seq = 0u64;
        let mut last_force = 0u64;
        loop {
            if pc_for_video.connection_state() != RTCPeerConnectionState::Connected {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            let notified = sv.notify.notified();
            let force = sv.force_seq.load(Ordering::SeqCst);
            let next = {
                let feed = sv.feed.lock().await;
                if feed.seq != last_sent_seq {
                    feed.latest.clone().map(|(data, dur)| (data, dur, feed.seq))
                } else if last_sent_seq > 0 && force != last_force {
                    feed.latest
                        .clone()
                        .map(|(data, _)| (data, Duration::from_millis(50), last_sent_seq))
                } else if last_sent_seq > 0 {
                    feed.last_idr
                        .clone()
                        .or_else(|| feed.latest.clone().map(|(d, _)| d))
                        .map(|data| (data, Duration::from_millis(200), last_sent_seq))
                } else {
                    None
                }
            };
            if let Some((data, dur, seq)) = next {
                let sample = Sample {
                    data,
                    duration: dur,
                    ..Default::default()
                };
                if video_track.write_sample(&sample).await.is_ok() {
                    last_sent_seq = seq;
                    last_force = force;
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), notified).await;
        }
    });

    let (mic_pcm_tx, mic_pcm_rx) = mpsc::unbounded_channel::<Vec<i16>>();
    let mic_pcm_rx = Arc::new(Mutex::new(mic_pcm_rx));
    let voice_active = Arc::new(AtomicBool::new(false));
    let mut _mic = None;
    let want_voice = opts.voice || voice_rx.as_ref().is_some_and(|rx| *rx.borrow());
    if want_voice {
        match MicrophoneCapture::start_pcm(mic_pcm_tx.clone()) {
            Ok(mic) => {
                voice_active.store(true, Ordering::SeqCst);
                _mic = Some(mic);
            }
            Err(e) => tracing::warn!("microphone unavailable for iOS session: {e}"),
        }
    }
    let audio_track = Arc::clone(&peer.audio_track);
    let voice_flag = Arc::clone(&voice_active);
    let mic_rx_for_task = Arc::clone(&mic_pcm_rx);
    let audio_task = tokio::spawn(async move {
        let mut encoder = OpusVoipEncoder::new().ok();
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        loop {
            let voice_enabled = voice_flag.load(Ordering::SeqCst);
            tokio::select! {
                Some(pcm) = async { mic_rx_for_task.lock().await.recv().await }, if voice_enabled => {
                    if let Some(enc) = encoder.as_mut() {
                        if let Ok(pkt) = enc.encode_frame(&pcm) {
                            let _ = audio_track.write_sample(&Sample {
                                data: pkt,
                                duration: Duration::from_millis(20),
                                ..Default::default()
                            }).await;
                        }
                    }
                }
                _ = tick.tick(), if !voice_enabled => {
                    if let Some(enc) = encoder.as_mut() {
                        if let Ok(pkt) = enc.encode_silence() {
                            let _ = audio_track.write_sample(&Sample {
                                data: pkt,
                                duration: Duration::from_millis(20),
                                ..Default::default()
                            }).await;
                        }
                    }
                }
            }
        }
    });

    let stdin_task = if opts.interactive_stdin && !opts.once && std::io::stdin().is_terminal() {
        let dc_stdin = Arc::clone(&peer.data_channel);
        let rt_handle = tokio::runtime::Handle::current();
        Some(tokio::task::spawn_blocking(move || {
            use std::io::BufRead;
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let payload = build_input_text_append(trimmed).to_string();
                let dc = Arc::clone(&dc_stdin);
                if rt_handle.block_on(dc.send_text(payload)).is_err() {
                    break;
                }
            }
        }))
    } else {
        None
    };

    let deadline_sleep = tokio::time::sleep(
        opts.max_duration
            .map(|s| Duration::from_secs_f64(s.max(0.1)))
            .unwrap_or(Duration::from_secs(365 * 24 * 3600)),
    );
    tokio::pin!(deadline_sleep);
    let mut initial_prompt_sent = false;
    let mut telemetry_tick = tokio::time::interval(Duration::from_secs(1));
    telemetry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    telemetry_tick.tick().await;

    let stop_reason: String = 'bridge: loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                break 'bridge "sigint".to_owned();
            }
            _ = &mut sigterm => {
                break 'bridge "sigterm".to_owned();
            }
            _ = &mut deadline_sleep => {
                break 'bridge "max_duration".to_owned();
            }
            _ = stop_notify.notified() => {
                break 'bridge "peer_closed".to_owned();
            }
            _ = async {
                match stop_rx.as_mut() {
                    Some(rx) => {
                        loop {
                            if *rx.borrow_and_update() {
                                return;
                            }
                            if rx.changed().await.is_err() {
                                std::future::pending::<()>().await;
                            }
                        }
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                break 'bridge "stopped".to_owned();
            }
            _ = async {
                match voice_rx.as_mut() {
                    Some(rx) => {
                        if rx.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                let want = voice_rx.as_mut().is_some_and(|rx| *rx.borrow_and_update());
                if want && _mic.is_none() {
                    if let Ok(mic) = MicrophoneCapture::start_pcm(mic_pcm_tx.clone()) {
                        voice_active.store(true, Ordering::SeqCst);
                        _mic = Some(mic);
                    }
                } else if !want && _mic.is_some() {
                    _mic = None;
                    voice_active.store(false, Ordering::SeqCst);
                    let mut drained = mic_pcm_rx.lock().await;
                    while drained.try_recv().is_ok() {}
                }
            }
            maybe_instruction = async {
                match instruction_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match maybe_instruction {
                    Some(text) => {
                        peer.data_channel
                            .send_text(build_input_text_append(&text).to_string())
                            .await?;
                        set_phase(crate::skydive::SessionPhase::Controlling, &mut current_phase);
                    }
                    None => instruction_rx = None,
                }
            }
            _ = telemetry_tick.tick() => {
                if let Some(obs) = &opts.observer {
                    let m = metrics.lock().await.clone();
                    let snap = geometry.load();
                    let rtt_ms = rtcp_stats.lock().await.sample.rtt_ms;
                    obs.on_telemetry(&crate::skydive::SessionTelemetry {
                        phase: current_phase,
                        device_name: opts.device_name.clone(),
                        fps: if m.last_capture_ms > 0.0 { 1000.0 / m.last_capture_ms.max(1.0) } else { 0.0 },
                        bitrate_kbps: opts.bitrate / 1000,
                        rtt_ms,
                        width: snap.video_w,
                        height: snap.video_h,
                        actions_executed: actions_executed.load(Ordering::SeqCst),
                        frames_received: m.frames_encoded,
                    });
                }
            }
            maybe_msg = dc_msg_rx.recv() => {
                let Some(raw) = maybe_msg else {
                    break 'bridge "channel_closed".to_owned();
                };
                let event = ServerEvent::parse(&raw)?;
                match event {
                    ServerEvent::SessionCreated(_) => {
                        set_phase(crate::skydive::SessionPhase::Streaming, &mut current_phase);
                        shared.keyframe_requested.store(true, Ordering::SeqCst);
                        shared.force_seq.fetch_add(1, Ordering::SeqCst);
                        shared.notify.notify_waiters();
                        if !initial_prompt_sent {
                            if let Some(prompt) = &opts.text {
                                peer.data_channel
                                    .send_text(build_input_text_append(prompt).to_string())
                                    .await?;
                                initial_prompt_sent = true;
                                set_phase(crate::skydive::SessionPhase::Controlling, &mut current_phase);
                                println!("Sent instruction: {prompt}");
                            }
                        }
                    }
                    ServerEvent::ComputerCommands { updates, .. } => {
                        let had_updates = !updates.is_empty();
                        if had_updates {
                            set_phase(crate::skydive::SessionPhase::Controlling, &mut current_phase);
                        }
                        let mut results = Vec::with_capacity(updates.len());
                        let mut stop_after_batch = false;
                        if let Ok(latest_geo) = wda.screen_metrics().await {
                            let mut ex = executor.lock().await;
                            ex.set_screen(latest_geo);
                        }
                        for u in updates {
                            let ts = unix_millis_f64();
                            let outcome = {
                                let mut ex = executor.lock().await;
                                ex.execute(&u.command).await
                            };
                            let entry = match outcome {
                                Ok(()) => {
                                    actions_executed.fetch_add(1, Ordering::SeqCst);
                                    if matches!(u.command, crate::skydive::events::ComputerCommand::Stop)
                                        && opts.once
                                    {
                                        stop_after_batch = true;
                                    }
                                    CommandResult::succeeded(&u.command_id, ts)
                                }
                                Err(code) => CommandResult::failed(&u.command_id, ts, code),
                            };
                            let log_entry = ActionLogEntry {
                                command_id: u.command_id.clone(),
                                command_type: format!("{:?}", u.command)
                                    .split(' ')
                                    .next()
                                    .unwrap_or("command")
                                    .trim_end_matches('{')
                                    .to_owned(),
                                status: entry.status.clone(),
                                timestamp_ms: ts,
                            };
                            if let Some(log) = &opts.action_log {
                                log.lock().await.push(log_entry.clone());
                            }
                            if let Some(obs) = &opts.observer {
                                obs.on_action(&log_entry);
                            }
                            results.push(entry);
                        }
                        if !results.is_empty() {
                            peer.data_channel
                                .send_text(build_command_results(results).to_string())
                                .await?;
                        }
                        shared.force_seq.fetch_add(1, Ordering::SeqCst);
                        shared.notify.notify_waiters();
                        if stop_after_batch {
                            tokio::time::sleep(Duration::from_millis(150)).await;
                            break 'bridge "computer_stop".to_owned();
                        }
                        if had_updates {
                            set_phase(crate::skydive::SessionPhase::Streaming, &mut current_phase);
                        }
                    }
                    ServerEvent::Closed(_) => {
                        break 'bridge "server_closed".to_owned();
                    }
                    ServerEvent::Error { code, message, .. } => {
                        if code.as_deref() == Some("rate_limit_exceeded") {
                            break 'bridge "rate_limit_exceeded".to_owned();
                        }
                        tracing::warn!("Skydive error: {code:?} {message:?}");
                    }
                    _ => {}
                }
            }
        }
    };

    video_task.abort();
    audio_task.abort();
    if let Some(t) = stdin_task {
        t.abort();
    }
    let _ = peer.pc.close().await;
    let frames = shared.feed.lock().await.frames;
    Ok(IosSessionSummary {
        base: SessionSummary {
            session_id: Some(session_id),
            video_width: geometry.load().video_w,
            video_height: geometry.load().video_h,
            frames_received: frames,
            actions_executed: actions_executed.load(Ordering::SeqCst),
            stop_reason,
        },
        metrics: IosStreamMetrics::default(),
    })
}

struct SessionTransport {
    udid: String,
    is_simulator: bool,
    wda: WdaClient,
}

#[async_trait::async_trait]
impl super::IosTransport for SessionTransport {
    async fn screenshot_jpeg(&self, udid: &str) -> anyhow::Result<Vec<u8>> {
        self.screenshot_image(udid).await
    }

    async fn screenshot_image(&self, _udid: &str) -> anyhow::Result<Vec<u8>> {
        if self.is_simulator {
            if let Ok(png) = simulator_screenshot_bytes(&self.udid).await {
                return Ok(png);
            }
        }
        self.wda.screenshot_png().await
    }

    async fn wda_actions(&self, _udid: &str, actions: serde_json::Value) -> anyhow::Result<()> {
        self.wda.perform_actions(actions).await
    }

    async fn set_clipboard(&self, _udid: &str, text: &str) -> anyhow::Result<()> {
        self.wda.set_clipboard(text).await
    }

    async fn get_clipboard(&self, _udid: &str) -> anyhow::Result<Option<String>> {
        self.wda.get_clipboard().await
    }

    async fn send_keys(&self, _udid: &str, text: &str) -> anyhow::Result<()> {
        self.wda.send_keys(text).await
    }

    async fn homescreen(&self, _udid: &str) -> anyhow::Result<()> {
        self.wda.homescreen().await
    }

    async fn launch_app(&self, _udid: &str, bundle_id: &str) -> anyhow::Result<String> {
        if self.is_simulator {
            if let Ok(msg) = super::discovery::simulator_launch_app(&self.udid, bundle_id).await {
                return Ok(msg);
            }
        }
        self.wda.launch_app(bundle_id).await?;
        Ok(format!("Activated {bundle_id} on {}", self.udid))
    }
}
