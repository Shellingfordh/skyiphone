#![cfg(feature = "ios")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value};
use skyiphone::auth::{save_credentials, AuthCredentials};
use skyiphone::ios::session::{run_ios_session, IosSessionOptions};
use tokio::sync::{mpsc, Mutex, Notify};
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::APIBuilder;
use webrtc::data_channel::RTCDataChannel;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::rtp_transceiver::rtp_codec::RTPCodecType;

fn test_creds() -> AuthCredentials {
    AuthCredentials {
        access_token: "test-access-token".to_owned(),
        refresh_token: Some("test-refresh-token".to_owned()),
        account_id: "acct-test".to_owned(),
        expires_at: 4_102_444_800,
        plan_type: Some("promax".to_owned()),
        email: None,
    }
}

fn sample_png(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([
            ((x * 3 + y) % 255) as u8,
            ((y * 5 + seed as u32) % 255) as u8,
            seed.wrapping_add((x % 97) as u8),
        ]);
    }
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn sample_jpeg(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([(x % 251) as u8, (y % 241) as u8, seed]);
    }
    let mut out = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut out),
        image::ImageFormat::Jpeg,
    )
    .unwrap();
    out
}

#[derive(Clone, Default)]
struct MockWdaState {
    actions: Arc<Mutex<Vec<Value>>>,
    homescreens: Arc<Mutex<usize>>,
}

async fn spawn_mock_wda() -> (String, String, MockWdaState) {
    let state = MockWdaState::default();
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(sample_png(1206, 2622, 17));
    let app = Router::new()
        .route(
            "/status",
            get(|| async { Json(json!({"value": {"ready": true}})) }),
        )
        .route(
            "/session",
            post(|| async {
                Json(json!({
                    "value": {"sessionId": "mock-wda-sess", "capabilities": {"device": "iphone"}},
                    "sessionId": "mock-wda-sess"
                }))
            }),
        )
        .route(
            "/session/:sid",
            get(|| async { Json(json!({"value": {"sessionId": "mock-wda-sess"}})) }),
        )
        .route(
            "/session/:sid/appium/settings",
            post(|| async { Json(json!({"value": {}})) }),
        )
        .route(
            "/session/:sid/wda/screen",
            get(|| async {
                Json(json!({
                    "value": {
                        "scale": 3,
                        "screenSize": {"width": 402, "height": 874},
                        "statusBarSize": {"width": 402, "height": 54}
                    }
                }))
            }),
        )
        .route(
            "/session/:sid/orientation",
            get(|| async { Json(json!({"value": "PORTRAIT"})) }),
        )
        .route(
            "/session/:sid/screenshot",
            get({
                let png_b64 = png_b64.clone();
                move || {
                    let png_b64 = png_b64.clone();
                    async move { Json(json!({"value": png_b64})) }
                }
            }),
        )
        .route(
            "/session/:sid/actions",
            post(
                |State(st): State<MockWdaState>, Json(body): Json<Value>| async move {
                    st.actions.lock().await.push(body);
                    Json(json!({"value": null}))
                },
            ),
        )
        .route(
            "/wda/homescreen",
            post(|State(st): State<MockWdaState>| async move {
                *st.homescreens.lock().await += 1;
                Json(json!({"value": null}))
            }),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mjpeg_frames = tokio::task::spawn_blocking(|| {
        [0u8, 7, 14]
            .into_iter()
            .map(|seed| {
                let jpeg = sample_jpeg(1206, 2622, seed);
                let mut chunk = format!(
                    "--BoundaryString\r\nContent-type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                    jpeg.len()
                )
                .into_bytes();
                chunk.extend_from_slice(&jpeg);
                chunk.extend_from_slice(b"\r\n\r\n");
                bytes::Bytes::from(chunk)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap();

    let mjpeg_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mjpeg_url = format!("http://{}", mjpeg_listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mjpeg_app = Router::new().route(
            "/",
            get(move || {
                let frames = mjpeg_frames.clone();
                async move {
                    let stream = async_stream_mjpeg(frames);
                    Body::from_stream(stream)
                }
            }),
        );
        axum::serve(mjpeg_listener, mjpeg_app).await.unwrap();
    });
    (base, mjpeg_url, state)
}

fn async_stream_mjpeg(
    frames: Vec<bytes::Bytes>,
) -> impl futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> {
    let (tx, rx) = mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        for i in 0..60usize {
            if tx.send(Ok(frames[i % frames.len()].clone())).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    });
    tokio_stream_from_rx(rx)
}

fn tokio_stream_from_rx(
    mut rx: mpsc::Receiver<Result<bytes::Bytes, std::io::Error>>,
) -> impl futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> {
    futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

struct SkydiveLoopback {
    done: Arc<Notify>,
    acks: Arc<Mutex<Vec<Value>>>,
    video_rtp_packets: Arc<Mutex<usize>>,
    commands: Value,
}

async fn start_mock_skydive(lb: Arc<SkydiveLoopback>) -> String {
    let app = Router::new().route(
        "/realtime/sd",
        post({
            let lb = Arc::clone(&lb);
            move |Json(body): Json<Value>| {
                let lb = Arc::clone(&lb);
                async move {
                    let offer = body["transport"]["sdp"].as_str().unwrap().to_owned();
                    assert!(offer.contains("H264/90000"));
                    assert!(offer.contains("packetization-mode=1"));
                    match answer_webrtc(offer, lb).await {
                        Ok(sdp) => (
                            StatusCode::CREATED,
                            Json(json!({"session":{"id":"ios-mock-sd"},"transport":{"sdp":sdp}})),
                        ),
                        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"err": e}))),
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn answer_webrtc(offer_sdp: String, lb: Arc<SkydiveLoopback>) -> Result<String, String> {
    let mut m = skyiphone::media::webrtc::configure_media_engine().map_err(|e| e.to_string())?;
    let mut reg = Registry::new();
    reg = register_default_interceptors(reg, &mut m).map_err(|e| e.to_string())?;
    let api = APIBuilder::new()
        .with_media_engine(m)
        .with_interceptor_registry(reg)
        .build();
    let pc = Arc::new(
        api.new_peer_connection(RTCConfiguration::default())
            .await
            .map_err(|e| e.to_string())?,
    );
    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel::<Arc<RTCDataChannel>>();
    pc.on_data_channel(Box::new(move |dc| {
        let dc_tx = dc_tx.clone();
        Box::pin(async move {
            let _ = dc_tx.send(dc);
        })
    }));
    let video_packets = Arc::clone(&lb.video_rtp_packets);
    pc.on_track(Box::new(move |track, _, _| {
        let video_packets = Arc::clone(&video_packets);
        tokio::spawn(async move {
            let is_video = track.kind() == RTPCodecType::Video;
            let mut buf = vec![0u8; 1500];
            while track.read(&mut buf).await.is_ok() {
                if is_video {
                    *video_packets.lock().await += 1;
                }
            }
        });
        Box::pin(async move {})
    }));
    pc.set_remote_description(
        webrtc::peer_connection::sdp::session_description::RTCSessionDescription::offer(offer_sdp)
            .map_err(|e| e.to_string())?,
    )
    .await
    .map_err(|e| e.to_string())?;
    let answer = pc.create_answer(None).await.map_err(|e| e.to_string())?;
    let mut gather = pc.gathering_complete_promise().await;
    pc.set_local_description(answer)
        .await
        .map_err(|e| e.to_string())?;
    let _ = tokio::time::timeout(Duration::from_secs(3), gather.recv()).await;
    let sdp = pc.local_description().await.unwrap().sdp;

    tokio::spawn(async move {
        let Some(dc) = dc_rx.recv().await else { return };
        let (open_tx, mut open_rx) = mpsc::unbounded_channel::<()>();
        dc.on_open(Box::new(move || {
            let open_tx = open_tx.clone();
            Box::pin(async move {
                let _ = open_tx.send(());
            })
        }));
        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<Value>();
        let dc_for_cmds = Arc::clone(&dc);
        let mut cmds = lb.commands.clone();
        let stop_cmd = cmds["updates"]
            .as_array_mut()
            .and_then(|u| u.pop())
            .filter(|u| u["command"]["type"] == "computer.stop");
        dc.on_message(Box::new(move |msg| {
            let ack_tx = ack_tx.clone();
            let dc = Arc::clone(&dc_for_cmds);
            let cmds = cmds.clone();
            Box::pin(async move {
                let v: Value = serde_json::from_slice(&msg.data).unwrap();
                match v["type"].as_str() {
                    Some("input.text.append") => {
                        let _ = dc.send_text(cmds.to_string()).await;
                    }
                    Some("computer.command.results") => {
                        let _ = ack_tx.send(v);
                    }
                    _ => {}
                }
            })
        }));
        if open_rx.recv().await.is_some() {
            let _ = dc
                .send_text(
                    json!({"type":"session.created","session":{"id":"ios-mock-sd"}}).to_string(),
                )
                .await;
        }
        if let Some(ack) = tokio::time::timeout(Duration::from_secs(25), ack_rx.recv())
            .await
            .ok()
            .flatten()
        {
            lb.acks.lock().await.push(ack);
            if let Some(stop_cmd) = stop_cmd {
                let wait_video = tokio::time::timeout(Duration::from_secs(15), async {
                    loop {
                        if *lb.video_rtp_packets.lock().await >= 2 {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await;
                if wait_video.is_ok() {
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                }
                let _ = dc
                    .send_text(
                        json!({
                            "type": "computer.commands",
                            "batch_seq": 2,
                            "updates": [stop_cmd]
                        })
                        .to_string(),
                    )
                    .await;
                if let Some(ack2) = tokio::time::timeout(Duration::from_secs(5), ack_rx.recv())
                    .await
                    .ok()
                    .flatten()
                {
                    lb.acks.lock().await.push(ack2);
                }
            } else {
                tokio::time::sleep(Duration::from_millis(400)).await;
                let _ = dc.send_text(json!({"type":"closed"}).to_string()).await;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            lb.done.notify_waiters();
        }
        let _ = pc.close().await;
    });
    Ok(sdp)
}

#[tokio::test]
async fn ios_mock_wda_skydive_webrtc_loopback_executes_commands_and_streams_h264() {
    std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
    let _ = tracing_subscriber::fmt()
        .with_env_filter("skyiphone=info,webrtc=warn")
        .with_test_writer()
        .try_init();
    let (wda_url, mjpeg_url, wda_state) = spawn_mock_wda().await;
    let commands = json!({
        "type": "computer.commands",
        "batch_seq": 1,
        "updates": [
            {"op":"ready","command_id":"c_move","command":{"type":"computer.move","x":{"absolute":406},"y":{"absolute":507}}},
            {"op":"ready","command_id":"c_click","command":{"type":"computer.click","button":"left"}},
            {"op":"ready","command_id":"c_home","command":{"type":"computer.press","key":"home"}},
            {"op":"ready","command_id":"c_stop","command":{"type":"computer.stop"}}
        ]
    });
    let lb = Arc::new(SkydiveLoopback {
        done: Arc::new(Notify::new()),
        acks: Arc::new(Mutex::new(Vec::new())),
        video_rtp_packets: Arc::new(Mutex::new(0)),
        commands,
    });
    let sd_url = start_mock_skydive(Arc::clone(&lb)).await;
    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();

    let opts = IosSessionOptions {
        udid: "mock-sim-udid".to_owned(),
        is_simulator: false,
        device_name: "Mock iPhone 17".to_owned(),
        wda_url,
        mjpeg_url: Some(mjpeg_url),
        text: Some("Tap Settings and go home".to_owned()),
        max_duration: Some(20.0),
        ..IosSessionOptions::for_device("mock-sim-udid", false, auth_file, sd_url)
    };
    let summary = tokio::time::timeout(Duration::from_secs(25), run_ios_session(opts))
        .await
        .expect("iOS mock session timed out")
        .expect("iOS mock session failed");

    assert_eq!(summary.base.stop_reason, "computer_stop");
    assert_eq!(
        (summary.base.video_width, summary.base.video_height),
        (480, 1056)
    );
    assert_eq!(summary.base.actions_executed, 4);
    assert!(
        summary.base.frames_received >= 2,
        "expected encoded frames, got summary={summary:?}, rtp={}",
        *lb.video_rtp_packets.lock().await
    );
    assert!(
        *lb.video_rtp_packets.lock().await > 0,
        "expected H.264 RTP packets from iOS encoder"
    );
    let acks = lb.acks.lock().await;
    let results: Vec<&Value> = acks
        .iter()
        .flat_map(|a| a["results"].as_array().unwrap().iter())
        .collect();
    assert_eq!(results.len(), 4);
    for r in results {
        assert_eq!(r["status"], "succeeded", "command failed: {r}");
    }
    let actions = wda_state.actions.lock().await;
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["actions"][0]["actions"][0]["x"], json!(340));
    assert_eq!(actions[0]["actions"][0]["actions"][0]["y"], json!(420));
    assert_eq!(*wda_state.homescreens.lock().await, 1);
}

/// Real iOS Simulator end-to-end verification against a local mock Skydive server.
/// Enable by setting `SKYIPHONE_IOS_SIM_UDID=<booted-simulator-udid>` (WebDriverAgent on :8100).
#[tokio::test]
async fn ios_real_simulator_settings_tap_scroll_and_home_e2e() {
    std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
    let Ok(udid) = std::env::var("SKYIPHONE_IOS_SIM_UDID") else {
        eprintln!("skipping real iOS simulator E2E: set SKYIPHONE_IOS_SIM_UDID to run");
        return;
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter("skyiphone=info,webrtc=warn")
        .with_test_writer()
        .try_init();

    let devices = skyiphone::ios::discover_all_devices().await;
    let dev = devices
        .iter()
        .find(|d| d.udid == udid)
        .expect("target iOS simulator is not booted")
        .clone();
    assert!(dev.is_simulator);
    assert!(dev.scale >= 2.0);

    let wda = skyiphone::ios::WdaClient::from_env();
    assert!(
        wda.is_ready().await,
        "WebDriverAgent must be running on :8100"
    );

    let out_dir = std::env::var("SKYIPHONE_IOS_ARTIFACT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/skydive-mumu"));
    std::fs::create_dir_all(&out_dir).unwrap();
    let before_path = out_dir.join("ios_before.png");
    let after_path = out_dir.join("ios_after.png");

    // 1. Start clean on SpringBoard home screen and capture the "before" frame.
    wda.homescreen().await.unwrap();
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let before_png = skyiphone::ios::discovery::simulator_screenshot_bytes(&udid)
        .await
        .unwrap();
    std::fs::write(&before_path, &before_png).unwrap();

    // 2. Drive the simulator through a real WebRTC + skydive_v1 mock Skydive session.
    // Settings icon sits at model wire (406, 507) on the 480x1056 encoded frame -> WDA (340, 420).
    let (vw, vh) = dev.stream_size(1056);
    let settings_x = (406.0 * vw as f64 / 480.0).round() as u32;
    let settings_y = (507.0 * vh as f64 / 1056.0).round() as u32;
    let commands = json!({
        "type": "computer.commands",
        "batch_seq": 1,
        "updates": [
            {"op":"ready","command_id":"e2e_move","command":{"type":"computer.move","x":{"absolute":settings_x},"y":{"absolute":settings_y}}},
            {"op":"ready","command_id":"e2e_click","command":{"type":"computer.click","button":"left"}},
            {"op":"ready","command_id":"e2e_wait_open","command":{"type":"computer.sleep","ms":1800}},
            {"op":"ready","command_id":"e2e_scroll","command":{"type":"computer.scroll","x":{"absolute":vw / 2},"y":{"absolute":(vh as f64 * 0.78) as u32},"dy":{"absolute":(vh as f64 * 0.28) as u32}}},
            {"op":"ready","command_id":"e2e_wait_scroll","command":{"type":"computer.sleep","ms":900}},
            {"op":"ready","command_id":"e2e_stop","command":{"type":"computer.stop"}}
        ]
    });
    let lb = Arc::new(SkydiveLoopback {
        done: Arc::new(Notify::new()),
        acks: Arc::new(Mutex::new(Vec::new())),
        video_rtp_packets: Arc::new(Mutex::new(0)),
        commands,
    });
    let sd_url = start_mock_skydive(Arc::clone(&lb)).await;
    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();

    let opts = IosSessionOptions {
        udid: udid.clone(),
        is_simulator: true,
        device_name: format!("{} ({})", dev.name, dev.model),
        text: Some("Open Settings and scroll down".to_owned()),
        fps: 15,
        max_duration: Some(30.0),
        ..IosSessionOptions::for_device(&udid, true, auth_file, sd_url)
    };
    let summary = tokio::time::timeout(Duration::from_secs(35), run_ios_session(opts))
        .await
        .expect("real iOS simulator session timed out")
        .expect("real iOS simulator session failed");

    // 3. Capture the "after" frame (Settings opened and scrolled) before returning home.
    let active_app = wda.active_bundle_id().await.unwrap_or_default();
    let after_png = skyiphone::ios::discovery::simulator_screenshot_bytes(&udid)
        .await
        .unwrap();
    std::fs::write(&after_path, &after_png).unwrap();

    // Reversible cleanup: return simulator to SpringBoard.
    let _ = wda.homescreen().await;

    let report = json!({
        "udid": udid,
        "model": dev.model,
        "ios_version": dev.ios_version,
        "physical": [dev.width, dev.height],
        "points": dev.screen_geometry().oriented_points(),
        "scale": dev.scale,
        "stream": [summary.base.video_width, summary.base.video_height],
        "frames_encoded": summary.base.frames_received,
        "webrtc_video_rtp_packets": *lb.video_rtp_packets.lock().await,
        "actions_executed": summary.base.actions_executed,
        "active_app_after_click": active_app,
        "avg_capture_ms": summary.metrics.avg_capture_ms(),
        "avg_encode_ms": summary.metrics.avg_encode_ms(),
        "frame_source": summary.metrics.source,
        "before_png": before_path,
        "after_png": after_path,
    });
    std::fs::write(
        out_dir.join("ios_e2e_report.json"),
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .unwrap();
    println!(
        "iOS E2E report: {}",
        serde_json::to_string_pretty(&report).unwrap()
    );

    assert_eq!(summary.base.stop_reason, "computer_stop");
    assert_eq!(summary.base.actions_executed, 6);
    assert!(summary.base.frames_received >= 2);
    assert!(*lb.video_rtp_packets.lock().await > 0);
    assert_eq!(active_app, "com.apple.Preferences");
    assert_ne!(
        before_png, after_png,
        "screen must visibly change after WDA control"
    );
}
