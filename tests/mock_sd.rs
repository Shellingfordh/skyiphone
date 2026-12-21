use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use skyiphone::adb::Adb;
use skyiphone::auth::{refresh_credentials, save_credentials, AuthCredentials};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard(Vec<(&'static str, Option<String>)>);

impl EnvGuard {
    fn set(vars: &[(&'static str, String)]) -> Self {
        let saved = vars
            .iter()
            .map(|(k, _)| (*k, std::env::var(k).ok()))
            .collect();
        for (k, v) in vars {
            std::env::set_var(k, v);
        }
        Self(saved)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in self.0.drain(..) {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}
use skyiphone::scrcpy::ScrcpyConfig;
use skyiphone::skydive::handshake::{create_session, SkydiveError};
use skyiphone::skydive::{run_session, SessionOptions};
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

#[tokio::test]
async fn mock_sd_error_branches_and_header_contract() {
    let creds = test_creds();
    let app = Router::new()
        .route(
            "/forbidden",
            post(|| async { (StatusCode::FORBIDDEN, "forbidden") }),
        )
        .route(
            "/unauth",
            post(|| async { (StatusCode::UNAUTHORIZED, "unauthorized") }),
        )
        .route(
            "/boom",
            post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
        )
        .route(
            "/ok",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer test-access-token");
                assert_eq!(headers["chatgpt-account-id"], "acct-test");
                assert_eq!(headers["user-agent"], "Skydive/1.0 (macOS) SkydiveEvents/1");
                assert_eq!(headers["oai-client-version"], "26.1212.21740");
                assert_eq!(headers["x-skydive-preview"], "1");
                assert_eq!(body["session"]["type"], "skydive");
                assert_eq!(body["session"]["computer"]["platform"], "macos");
                assert_eq!(body["session"]["computer"]["reasoning_effort"], "low");
                assert_eq!(body["transport"]["type"], "webrtc");
                assert!(body["transport"]["sdp"].as_str().unwrap().contains("v=0"));
                (
                    StatusCode::CREATED,
                    Json(json!({"session":{"id":"sess-mock"},"transport":{"sdp":"v=0\r\n"}})),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let e403 = create_session(
        &client,
        &format!("{base}/forbidden"),
        &creds,
        "v=0",
        "macos",
        "low",
    )
    .await
    .unwrap_err();
    assert!(matches!(e403, SkydiveError::Forbidden(_)));
    assert!(e403.to_string().contains("paid ChatGPT subscription"));
    assert!(e403.to_string().contains("Plus, Pro, or ProMax"));

    let e401 = create_session(
        &client,
        &format!("{base}/unauth"),
        &creds,
        "v=0",
        "macos",
        "low",
    )
    .await
    .unwrap_err();
    assert!(matches!(e401, SkydiveError::Unauthorized));

    let e500 = create_session(
        &client,
        &format!("{base}/boom"),
        &creds,
        "v=0",
        "macos",
        "low",
    )
    .await
    .unwrap_err();
    assert!(matches!(e500, SkydiveError::Http { status: 500, .. }));

    let ok = create_session(
        &client,
        &format!("{base}/ok"),
        &creds,
        "v=0",
        "macos",
        "low",
    )
    .await
    .unwrap();
    assert_eq!(ok.session.id, "sess-mock");
}

const FAKE_ADB_SCRIPT: &str = r#"#!/usr/bin/env python3
import os, sys, time

state_dir = os.environ["FAKE_ADB_STATE_DIR"]
args = sys.argv[1:]
if args[0] == "-s":
    serial = args[1]
    args = args[2:]

def log(line):
    with open(os.path.join(state_dir, "events.log"), "a") as f:
        f.write(line + "\n")

if args[:2] == ["devices", "-l"]:
    print("List of devices attached")
    print("fake-serial\tdevice usb:1 product:test model:PHY110 device:emu")
elif args[0] == "shell" and "__BRAND__" in args[1]:
    print("__BRAND__\nOPPO\n__MODEL__\nPHY110\n__ANDROID__\n16\n__SIZE__\nPhysical size: 1440x3168\n__DENSITY__\nPhysical density: 640")
elif args[0] == "shell" and "getprop ro.product.brand" in args[1]:
    print("OPPO")
elif args[0] == "shell" and "__POWER__" in args[1]:
    print("__POWER__\nmWakefulness=Dozing\nDisplay Power: state=OFF\n__LOCK__\nisKeyguardShowing=false")
elif args[0] == "shell" and "__STAYAWAKE__" in args[1]:
    print("__STAYAWAKE__\n0\n__TIMEOUT__\n60000")
elif args[0] == "shell" and "__SF__" in args[1]:
    print("__SF__\nDisplay 4630946994637926275 (HWC display 0): port=131\n__DISPLAY__\n    mBaseDisplayInfo=DisplayInfo{\"内置屏幕\", displayId 0, displayGroupId 0, real 1440 x 3168, state ON, app 1440 x 3168, density 640 (515.154 x 509.286) dpi, uniqueId \"local:4630946994637926275\"}")
elif args[0] == "shell" and "__K0__" in args[1]:
    print("__K0__\nOPPO\n__K1__\nPHY110\n__K2__\n\n__K3__\n\n__K4__\n16.0\n__K5__\n\n__K6__\n\n__K7__\n\n__K8__")
elif args[0] == "get-state":
    print("device")
elif args[0] == "connect":
    log(f"connect {args[1]}")
    print(f"connected to {args[1]}")
elif args[0] == "pair":
    log(f"pair {args[1]}")
    print(f"Successfully paired to {args[1]}")
elif args[0] == "shell" and "settings put" in args[1]:
    log(f"restore_power {args[1]}")
elif args[0] == "shell" and "input keyevent 223" in args[1]:
    log("sleep_screen")
elif args[0] == "shell" and "wc -c" in args[1]:
    print("734514")
elif args[0] == "push":
    log("push")
elif args[0] == "forward" and args[1].startswith("tcp:"):
    with open(os.path.join(state_dir, "listener_port")) as f:
        port = f.read().strip()
    log(f"forward {port} {args[2]}")
    print(port)
elif args[:2] == ["forward", "--list"]:
    with open(os.path.join(state_dir, "listener_port")) as f:
        port = f.read().strip()
    print(f"fake-serial tcp:{port} localabstract:scrcpy_mock")
elif args[:2] == ["forward", "--remove"]:
    log(f"remove {args[2]}")
elif args[0] == "shell" and "pidof app_process" in args[1]:
    log("kill_remote")
elif args[0] == "shell" and "scid=" in args[1] and "app_process" in args[1]:
    scid = [p for p in args[1].split() if p.startswith("scid=")][0]
    codec = [p for p in args[1].split() if p.startswith("video_codec=")][0]
    log(f"start {scid} {codec}")
    time.sleep(10)
"#;

fn spawn_fake_scrcpy_server(state_dir: &Path) {
    spawn_fake_scrcpy_server_with_drop(state_dir, None);
}

fn spawn_fake_scrcpy_server_with_drop(state_dir: &Path, drop_after_frames: Option<usize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let state_dir = state_dir.to_path_buf();
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let port = std_listener.local_addr().unwrap().port();
    std::fs::write(state_dir.join("listener_port"), port.to_string()).unwrap();
    tokio::spawn(async move {
        let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
        let mut conn_index = 0usize;
        while let Ok(((mut video, _), (mut ctrl, _))) = async {
            let v = listener.accept().await?;
            let c = listener.accept().await?;
            Ok::<_, std::io::Error>((v, c))
        }
        .await
        {
            let this_conn = conn_index;
            conn_index += 1;
            let ctrl_dir = state_dir.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let mut all = std::fs::read(ctrl_dir.join("control.bin")).unwrap_or_default();
                while let Ok(n) = ctrl.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    all.extend_from_slice(&buf[..n]);
                }
                let _ = std::fs::write(ctrl_dir.join("control.bin"), all);
            });
            let mut handshake = vec![0u8];
            let mut name = [0u8; 64];
            name[..9].copy_from_slice(b"FakePixel");
            handshake.extend_from_slice(&name);
            handshake.extend_from_slice(b"h264");
            if video.write_all(&handshake).await.is_err() {
                continue;
            }
            let mut meta = Vec::new();
            meta.extend_from_slice(&((1u64 << 63) | 480).to_be_bytes());
            meta.extend_from_slice(&1056u32.to_be_bytes());
            let _ = video.write_all(&meta).await;
            let cfg = b"\x00\x00\x00\x01\x67\x42\x00\x1f\x00\x00\x00\x01\x68\xce\x06";
            let mut cfg_pkt = Vec::new();
            cfg_pkt.extend_from_slice(&(1u64 << 62).to_be_bytes());
            cfg_pkt.extend_from_slice(&(cfg.len() as u32).to_be_bytes());
            cfg_pkt.extend_from_slice(cfg);
            let _ = video.write_all(&cfg_pkt).await;
            let mut pts = 1000u64;
            let limit = if this_conn == 0 {
                drop_after_frames.unwrap_or(400)
            } else {
                400
            };
            for i in 0..limit {
                let is_idr = i % 10 == 0;
                let flags = if is_idr { (1u64 << 61) | pts } else { pts };
                let mut nal = if is_idr {
                    vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]
                } else {
                    vec![0, 0, 0, 1, 0x41, 0x9a, 0x22]
                };
                nal.resize(2048, 0x55);
                let mut pkt = Vec::new();
                pkt.extend_from_slice(&flags.to_be_bytes());
                pkt.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                pkt.extend_from_slice(&nal);
                if video.write_all(&pkt).await.is_err() {
                    break;
                }
                pts += 50_000;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            drop(video);
        }
    });
}

fn write_fake_adb(dir: &Path) -> (Adb, PathBuf) {
    let state_dir = dir.join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let script = dir.join("adb");
    std::fs::write(&script, FAKE_ADB_SCRIPT).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (Adb::new(script), state_dir)
}

fn write_fake_adb_awake(dir: &Path) -> (Adb, PathBuf) {
    let (adb, state_dir) = write_fake_adb(dir);
    let script_path = adb.path();
    let script = std::fs::read_to_string(script_path).unwrap().replace(
        "mWakefulness=Dozing\\nDisplay Power: state=OFF",
        "mWakefulness=Awake\\nDisplay Power: state=ON",
    );
    std::fs::write(script_path, script).unwrap();
    (adb, state_dir)
}

fn seed_scrcpy_cache(real_home: Option<&str>, dest: &Path) -> bool {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut candidates = Vec::new();
    if let Ok(p) = std::env::var("SKYIPHONE_SCRCPY_SERVER") {
        candidates.push(PathBuf::from(p));
    }
    if let Some(h) = real_home {
        candidates.push(PathBuf::from(h).join(".skyiphone/bin/scrcpy-server-v5.1"));
    }
    for c in candidates {
        if let Ok(bytes) = std::fs::read(&c) {
            if skyiphone::scrcpy::sha256_hex(&bytes) == skyiphone::scrcpy::SCRCPY_SERVER_SHA256 {
                std::fs::write(dest, bytes).unwrap();
                return true;
            }
        }
    }
    false
}

#[tokio::test]
async fn handshake_failure_cleans_up_scrcpy_and_adb_forward() {
    let _serial = ENV_LOCK.lock().await;
    let real_home = std::env::var("HOME").ok();
    let tmp = tempfile::tempdir().unwrap();
    let (adb, state_dir) = write_fake_adb(tmp.path());
    let _env = EnvGuard::set(&[
        (
            "FAKE_ADB_STATE_DIR",
            state_dir.to_string_lossy().into_owned(),
        ),
        (
            "HOME",
            tmp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("NO_PROXY", "127.0.0.1,localhost".to_owned()),
    ]);
    spawn_fake_scrcpy_server(&state_dir);

    let cached = tmp.path().join("home/.skyiphone/bin/scrcpy-server-v5.1");
    if !seed_scrcpy_cache(real_home.as_deref(), &cached) {
        eprintln!("skipping cleanup integration test: no scrcpy-server binary cached");
        return;
    }

    let app = Router::new().route(
        "/realtime/sd",
        post(|| async { (StatusCode::FORBIDDEN, "forbidden") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();

    let err = run_session(SessionOptions {
        text: Some("tap".to_owned()),
        ..SessionOptions::for_device(
            adb,
            "fake-serial",
            ScrcpyConfig::default(),
            auth_file,
            sd_url,
        )
    })
    .await
    .unwrap_err();
    assert!(err.to_string().contains("403"), "unexpected error: {err}");

    tokio::time::sleep(Duration::from_millis(200)).await;
    let events = std::fs::read_to_string(state_dir.join("events.log")).unwrap();
    assert!(events.contains("forward "), "missing forward: {events}");
    assert!(
        events.contains("remove tcp:"),
        "missing forward removal: {events}"
    );
    assert!(
        events.contains("kill_remote"),
        "missing remote app_process kill: {events}"
    );
}

#[derive(Clone)]
struct LoopbackState {
    done: Arc<Notify>,
    received_ack: Arc<Mutex<Option<Value>>>,
    video_rtp_packets: Arc<Mutex<usize>>,
    audio_rtp_packets: Arc<Mutex<usize>>,
}

async fn webrtc_answerer(offer_sdp: String, state: LoopbackState) -> Result<String, String> {
    webrtc_answerer_mode(offer_sdp, state, false).await
}

async fn webrtc_answerer_mode(
    offer_sdp: String,
    state: LoopbackState,
    stop_after_reconnect: bool,
) -> Result<String, String> {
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
        assert_eq!(dc.label(), "skydive_v1");
        let dc_tx = dc_tx.clone();
        Box::pin(async move {
            let _ = dc_tx.send(dc);
        })
    }));

    let video_packets = Arc::clone(&state.video_rtp_packets);
    let audio_packets = Arc::clone(&state.audio_rtp_packets);
    pc.on_track(Box::new(move |track, _, _| {
        let video_packets = Arc::clone(&video_packets);
        let audio_packets = Arc::clone(&audio_packets);
        tokio::spawn(async move {
            let is_video = track.kind() == RTPCodecType::Video;
            let mut buf = vec![0u8; 1500];
            while track.read(&mut buf).await.is_ok() {
                if is_video {
                    *video_packets.lock().await += 1;
                } else {
                    *audio_packets.lock().await += 1;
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
        dc.on_message(Box::new(move |msg| {
            let ack_tx = ack_tx.clone();
            let dc = Arc::clone(&dc_for_cmds);
            Box::pin(async move {
                let v: Value = serde_json::from_slice(&msg.data).unwrap();
                match v["type"].as_str() {
                    Some("input.text.append") => {
                        assert_eq!(v["text"], "Tap the button");
                        assert_eq!(v["source"], "typed");
                        let cmd = json!({
                            "type": "computer.commands",
                            "batch_seq": 7,
                            "updates": [
                                {"op":"ready","command_id":"cmd_move","command":{"type":"computer.move","x":{"absolute":100},"y":{"absolute":200}}},
                                {"op":"ready","command_id":"cmd_click","command":{"type":"computer.click","button":"left"}}
                            ]
                        });
                        let _ = dc.send_text(cmd.to_string()).await;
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
                    json!({"type":"session.created","session":{"id":"sess-loop"}}).to_string(),
                )
                .await;
        }
        if let Some(ack) = tokio::time::timeout(Duration::from_secs(8), ack_rx.recv())
            .await
            .ok()
            .flatten()
        {
            *state.received_ack.lock().await = Some(ack);
            if stop_after_reconnect {
                // Wait for simulated scrcpy drop (at ~0.6s) + 500ms backoff reconnect.
                tokio::time::sleep(Duration::from_millis(1800)).await;
                let batch2 = json!({
                    "type": "computer.commands",
                    "batch_seq": 8,
                    "updates": [
                        {"op":"ready","command_id":"cmd_after_reconnect","command":{"type":"computer.click","x":{"absolute":200},"y":{"absolute":300}}},
                        {"op":"ready","command_id":"cmd_stop","command":{"type":"computer.stop"}}
                    ]
                });
                let _ = dc.send_text(batch2.to_string()).await;
                if let Some(ack2) = tokio::time::timeout(Duration::from_secs(5), ack_rx.recv())
                    .await
                    .ok()
                    .flatten()
                {
                    *state.received_ack.lock().await = Some(ack2);
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
                state.done.notify_waiters();
            } else {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let _ = dc.send_text(json!({"type":"closed"}).to_string()).await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                state.done.notify_waiters();
            }
        }
        let _ = pc.close().await;
    });
    Ok(sdp)
}

#[tokio::test]
async fn full_webrtc_loopback_streams_video_audio_and_acks_commands() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("skyiphone=info,webrtc=warn")
        .with_test_writer()
        .try_init();
    let _serial = ENV_LOCK.lock().await;
    let real_home = std::env::var("HOME").ok();
    let tmp = tempfile::tempdir().unwrap();
    let (adb, state_dir) = write_fake_adb(tmp.path());
    let _env = EnvGuard::set(&[
        (
            "FAKE_ADB_STATE_DIR",
            state_dir.to_string_lossy().into_owned(),
        ),
        (
            "HOME",
            tmp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("NO_PROXY", "127.0.0.1,localhost".to_owned()),
    ]);
    spawn_fake_scrcpy_server(&state_dir);

    let cached = tmp.path().join("home/.skyiphone/bin/scrcpy-server-v5.1");
    if !seed_scrcpy_cache(real_home.as_deref(), &cached) {
        eprintln!("skipping loopback integration test: no scrcpy-server binary cached");
        return;
    }

    let lb = LoopbackState {
        done: Arc::new(Notify::new()),
        received_ack: Arc::new(Mutex::new(None)),
        video_rtp_packets: Arc::new(Mutex::new(0)),
        audio_rtp_packets: Arc::new(Mutex::new(0)),
    };
    let app = Router::new().route(
        "/realtime/sd",
        post({
            let lb = lb.clone();
            move |Json(body): Json<Value>| {
                let lb = lb.clone();
                async move {
                    let offer = body["transport"]["sdp"].as_str().unwrap().to_owned();
                    assert!(offer.contains("H264/90000"));
                    assert!(offer.contains("packetization-mode=1"));
                    assert!(offer.contains("opus/48000/2"));
                    assert!(offer.contains("m=application"));
                    match webrtc_answerer(offer, lb).await {
                        Ok(sdp) => (
                            StatusCode::CREATED,
                            Json(json!({"session":{"id":"sess-loop"},"transport":{"sdp":sdp}})),
                        ),
                        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"err": e}))),
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();

    let summary = tokio::time::timeout(
        Duration::from_secs(15),
        run_session(SessionOptions {
            text: Some("Tap the button".to_owned()),
            ..SessionOptions::for_device(
                adb,
                "fake-serial",
                ScrcpyConfig::default(),
                auth_file,
                sd_url,
            )
        }),
    )
    .await
    .expect("loopback timed out")
    .expect("session failed");

    assert_eq!(summary.stop_reason, "server_closed");
    assert_eq!((summary.video_width, summary.video_height), (480, 1056));
    assert!(summary.actions_executed >= 2);
    let ack = lb
        .received_ack
        .lock()
        .await
        .clone()
        .expect("no ack received");
    assert_eq!(ack["type"], "computer.command.results");
    assert!(ack.get("batch_seq").is_none());
    let results = ack["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert!(results[0]["timestamp"].is_number());
    assert!(results[0].get("timestamp_ms").is_none());
    assert!(
        *lb.video_rtp_packets.lock().await > 0,
        "no H.264 RTP packets received"
    );
    assert!(
        *lb.audio_rtp_packets.lock().await > 0,
        "no Opus RTP packets received"
    );

    let mut ctrl_bytes = Vec::new();
    for _ in 0..20 {
        if let Ok(b) = std::fs::read(state_dir.join("control.bin")) {
            if b.len() >= 64 {
                ctrl_bytes = b;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        ctrl_bytes.len() >= 96,
        "expected wake + touch down/up + power-off packets"
    );
    let down = &ctrl_bytes[ctrl_bytes.len() - 66..ctrl_bytes.len() - 34];
    let up = &ctrl_bytes[ctrl_bytes.len() - 34..ctrl_bytes.len() - 2];
    assert_eq!((down[0], down[1]), (2, 0));
    assert_eq!((up[0], up[1]), (2, 1));

    assert_eq!(
        &ctrl_bytes[..2],
        &[0, 0],
        "first control packet should be KEYCODE_WAKEUP down"
    );
    assert_eq!(&ctrl_bytes[2..6], &224u32.to_be_bytes());
    assert_eq!(
        &ctrl_bytes[ctrl_bytes.len() - 2..],
        &[10, 0],
        "last control packet should restore display power off"
    );

    let events = std::fs::read_to_string(state_dir.join("events.log")).unwrap();
    assert!(events.contains("remove tcp:"));
    assert!(events.contains("kill_remote"));
    assert!(events.contains("restore_power"));
    assert!(events.contains("sleep_screen"));
}

#[tokio::test]
async fn oauth_refresh_against_mock_server() {
    let _serial = ENV_LOCK.lock().await;
    let _env = EnvGuard::set(&[("NO_PROXY", "127.0.0.1,localhost".to_owned())]);
    let app = Router::new().route(
        "/token",
        post(|body: String| async move {
            assert!(body.contains("client_id=app_EMoamEEZ73f0CkXaXp7hrann"));
            assert!(body.contains("grant_type=refresh_token"));
            assert!(body.contains("refresh_token=old-refresh"));
            let header = base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                br#"{"alg":"RS256"}"#,
            );
            let payload = base64::Engine::encode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct-oauth","chatgpt_plan_type":"pro"}}"#,
            );
            Json(json!({
                "access_token": format!("{header}.{payload}.sig"),
                "refresh_token": "new-refresh",
                "expires_in": 3600
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join("skyiphone").join("auth.json");
    let creds = refresh_credentials(
        &auth_file,
        &AuthCredentials {
            access_token: "expired".to_owned(),
            refresh_token: Some("old-refresh".to_owned()),
            account_id: "acct-oauth".to_owned(),
            expires_at: 1,
            plan_type: None,
            email: None,
        },
        &format!("http://{addr}/token"),
    )
    .await
    .unwrap();
    assert_eq!(creds.account_id, "acct-oauth");
    assert_eq!(creds.plan_type.as_deref(), Some("pro"));
    assert_eq!(creds.refresh_token.as_deref(), Some("new-refresh"));
}

#[tokio::test]
async fn scrcpy_drop_reconnects_with_backoff_preserving_webrtc_session() {
    let _serial = ENV_LOCK.lock().await;
    let real_home = std::env::var("HOME").ok();
    let tmp = tempfile::tempdir().unwrap();
    let (adb, state_dir) = write_fake_adb(tmp.path());
    let _env = EnvGuard::set(&[
        (
            "FAKE_ADB_STATE_DIR",
            state_dir.to_string_lossy().into_owned(),
        ),
        (
            "HOME",
            tmp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("NO_PROXY", "127.0.0.1,localhost".to_owned()),
    ]);
    // First connection drops after 12 frames (~600ms), forcing scrcpy EOF + backoff reconnect.
    spawn_fake_scrcpy_server_with_drop(&state_dir, Some(12));

    let cached = tmp.path().join("home/.skyiphone/bin/scrcpy-server-v5.1");
    if !seed_scrcpy_cache(real_home.as_deref(), &cached) {
        eprintln!("skipping reconnect integration test: no scrcpy-server binary cached");
        return;
    }

    let lb = LoopbackState {
        done: Arc::new(Notify::new()),
        received_ack: Arc::new(Mutex::new(None)),
        video_rtp_packets: Arc::new(Mutex::new(0)),
        audio_rtp_packets: Arc::new(Mutex::new(0)),
    };
    let app = Router::new().route(
        "/realtime/sd",
        post({
            let lb = lb.clone();
            move |Json(body): Json<Value>| {
                let lb = lb.clone();
                async move {
                    let offer = body["transport"]["sdp"].as_str().unwrap().to_owned();
                    match webrtc_answerer_mode(offer, lb, true).await {
                        Ok(sdp) => (
                            StatusCode::CREATED,
                            Json(
                                json!({"session":{"id":"sess-reconnect"},"transport":{"sdp":sdp}}),
                            ),
                        ),
                        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"err": e}))),
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();

    let summary = tokio::time::timeout(
        Duration::from_secs(15),
        run_session(SessionOptions {
            text: Some("Tap the button".to_owned()),
            max_duration: Some(3.2),
            reconnect_policy: skyiphone::reconnect::ReconnectPolicy::ScrcpyOnly,
            max_retries: 3,
            adaptive_bitrate: false,
            codec_fallback: false,
            ..SessionOptions::for_device(
                adb,
                "fake-serial",
                ScrcpyConfig::default(),
                auth_file,
                sd_url,
            )
        }),
    )
    .await
    .expect("reconnect test timed out")
    .expect("session failed");

    assert_eq!(summary.session_id.as_deref(), Some("sess-reconnect"));
    assert_eq!(summary.stop_reason, "computer_stop");
    let events = std::fs::read_to_string(state_dir.join("events.log")).unwrap();
    let starts = events
        .lines()
        .filter(|l| l.starts_with("start scid="))
        .count();
    assert!(
        starts >= 2,
        "expected scrcpy to restart after simulated drop, events:\n{events}"
    );
    assert!(
        summary.actions_executed >= 3,
        "expected actions before and after reconnect"
    );
    let ack2 = lb.received_ack.lock().await.clone().unwrap();
    assert_eq!(ack2["results"][0]["command_id"], "cmd_after_reconnect");
    assert_eq!(ack2["results"][0]["status"], "succeeded");
}

#[tokio::test]
async fn actions_execute_normally_on_locked_or_blank_screen() {
    let _serial = ENV_LOCK.lock().await;
    let real_home = std::env::var("HOME").ok();
    let tmp = tempfile::tempdir().unwrap();
    let (adb, state_dir) = write_fake_adb(tmp.path());
    // Simulate a locked device and tiny blank frames; actions must still run and ack succeeded.
    let script_path = adb.path();
    let script = std::fs::read_to_string(script_path)
        .unwrap()
        .replace("isKeyguardShowing=false", "isKeyguardShowing=true");
    std::fs::write(script_path, script).unwrap();
    let _env = EnvGuard::set(&[
        (
            "FAKE_ADB_STATE_DIR",
            state_dir.to_string_lossy().into_owned(),
        ),
        (
            "HOME",
            tmp.path().join("home").to_string_lossy().into_owned(),
        ),
        ("NO_PROXY", "127.0.0.1,localhost".to_owned()),
    ]);

    // Fake scrcpy server emitting tiny 7-byte NAL frames (triggers blank hint, must not block input).
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let port = std_listener.local_addr().unwrap().port();
        std::fs::write(state_dir.join("listener_port"), port.to_string()).unwrap();
        let ctrl_dir = state_dir.clone();
        tokio::spawn(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
            let (mut video, _) = listener.accept().await.unwrap();
            let (mut ctrl, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let mut all = Vec::new();
                while let Ok(n) = ctrl.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    all.extend_from_slice(&buf[..n]);
                }
                let _ = std::fs::write(ctrl_dir.join("control.bin"), all);
            });
            let mut hs = vec![0u8];
            hs.extend_from_slice(&[0u8; 64]);
            hs.extend_from_slice(b"h264");
            let _ = video.write_all(&hs).await;
            let mut meta = Vec::new();
            meta.extend_from_slice(&((1u64 << 63) | 480).to_be_bytes());
            meta.extend_from_slice(&1056u32.to_be_bytes());
            let _ = video.write_all(&meta).await;
            let cfg = b"\x00\x00\x00\x01\x67\x42\x00\x1f\x00\x00\x00\x01\x68\xce\x06";
            let mut cfg_pkt = Vec::new();
            cfg_pkt.extend_from_slice(&(1u64 << 62).to_be_bytes());
            cfg_pkt.extend_from_slice(&(cfg.len() as u32).to_be_bytes());
            cfg_pkt.extend_from_slice(cfg);
            let _ = video.write_all(&cfg_pkt).await;
            let mut i = 0u64;
            loop {
                let flags = if i == 0 {
                    (1u64 << 61) | 1000
                } else {
                    1000 + i * 50000
                };
                let nal: &[u8] = b"\x00\x00\x00\x01\x41\x9a\x22";
                let mut pkt = Vec::new();
                pkt.extend_from_slice(&flags.to_be_bytes());
                pkt.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                pkt.extend_from_slice(nal);
                if video.write_all(&pkt).await.is_err() {
                    break;
                }
                i += 1;
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        });
    }

    let cached = tmp.path().join("home/.skyiphone/bin/scrcpy-server-v5.1");
    if !seed_scrcpy_cache(real_home.as_deref(), &cached) {
        eprintln!("skipping non-blocking regression test: no scrcpy-server binary cached");
        return;
    }

    let received_acks = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new().route(
        "/realtime/sd",
        post({
            let received_acks = Arc::clone(&received_acks);
            move |Json(body): Json<Value>| {
                let received_acks = Arc::clone(&received_acks);
                async move {
                    let offer = body["transport"]["sdp"].as_str().unwrap().to_owned();
                    let mut m = skyiphone::media::webrtc::configure_media_engine().unwrap();
                    let mut reg = Registry::new();
                    reg = register_default_interceptors(reg, &mut m).unwrap();
                    let api = APIBuilder::new()
                        .with_media_engine(m)
                        .with_interceptor_registry(reg)
                        .build();
                    let pc = Arc::new(
                        api.new_peer_connection(RTCConfiguration::default())
                            .await
                            .unwrap(),
                    );
                    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel::<Arc<RTCDataChannel>>();
                    pc.on_data_channel(Box::new(move |dc| {
                        let dc_tx = dc_tx.clone();
                        Box::pin(async move {
                            let _ = dc_tx.send(dc);
                        })
                    }));
                    pc.on_track(Box::new(move |track, _, _| {
                        tokio::spawn(async move {
                            let mut buf = vec![0u8; 1500];
                            while track.read(&mut buf).await.is_ok() {}
                        });
                        Box::pin(async move {})
                    }));
                    pc.set_remote_description(
                        webrtc::peer_connection::sdp::session_description::RTCSessionDescription::offer(offer).unwrap(),
                    )
                    .await
                    .unwrap();
                    let answer = pc.create_answer(None).await.unwrap();
                    let mut gather = pc.gathering_complete_promise().await;
                    pc.set_local_description(answer).await.unwrap();
                    let _ = tokio::time::timeout(Duration::from_secs(3), gather.recv()).await;
                    let sdp = pc.local_description().await.unwrap().sdp;
                    tokio::spawn(async move {
                        let Some(dc) = dc_rx.recv().await else { return };
                        let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<Value>();
                        dc.on_message(Box::new(move |msg| {
                            let ack_tx = ack_tx.clone();
                            Box::pin(async move {
                                if let Ok(v) = serde_json::from_slice::<Value>(&msg.data) {
                                    if v["type"] == "computer.command.results" {
                                        let _ = ack_tx.send(v);
                                    }
                                }
                            })
                        }));
                        let (open_tx, mut open_rx) = mpsc::unbounded_channel::<()>();
                        dc.on_open(Box::new(move || {
                            let open_tx = open_tx.clone();
                            Box::pin(async move {
                                let _ = open_tx.send(());
                            })
                        }));
                        open_rx.recv().await;
                        let _ = dc.send_text(json!({"type":"session.created","session":{"id":"s"}}).to_string()).await;
                        // Let 24+ tiny frames arrive so the blank hint fires before commands.
                        tokio::time::sleep(Duration::from_millis(1000)).await;
                        let cmds = json!({
                            "type": "computer.commands",
                            "batch_seq": 1,
                            "updates": [
                                {"op":"ready","command_id":"c1","command":{"type":"computer.move","x":{"absolute":240},"y":{"absolute":800}}},
                                {"op":"ready","command_id":"c2","command":{"type":"computer.drag"}},
                                {"op":"ready","command_id":"c3","command":{"type":"computer.move","x":{"absolute":240},"y":{"absolute":400}}},
                                {"op":"ready","command_id":"c4","command":{"type":"computer.release"}},
                                {"op":"ready","command_id":"c5","command":{"type":"computer.click","x":{"absolute":100},"y":{"absolute":100}}},
                                {"op":"ready","command_id":"c6","command":{"type":"computer.stop"}}
                            ]
                        });
                        let _ = dc.send_text(cmds.to_string()).await;
                        if let Some(ack) = tokio::time::timeout(Duration::from_secs(5), ack_rx.recv()).await.ok().flatten() {
                            received_acks.lock().await.push(ack);
                        }
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let _ = pc.close().await;
                    });
                    (
                        StatusCode::CREATED,
                        Json(json!({"session":{"id":"s"},"transport":{"sdp":sdp}})),
                    )
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();
    let summary = tokio::time::timeout(
        Duration::from_secs(12),
        run_session(SessionOptions {
            text: Some("swipe up".to_owned()),
            max_duration: Some(10.0),
            max_retries: 0,
            adaptive_bitrate: false,
            codec_fallback: false,
            ..SessionOptions::for_device(
                adb,
                "fake-serial",
                ScrcpyConfig::default(),
                auth_file,
                sd_url,
            )
        }),
    )
    .await
    .expect("timed out")
    .expect("session failed");

    assert_eq!(summary.stop_reason, "computer_stop");
    assert_eq!(summary.actions_executed, 6);
    let acks = received_acks.lock().await;
    let results = acks[0]["results"].as_array().unwrap();
    assert_eq!(results.len(), 6);
    for r in results {
        assert_eq!(
            r["status"], "succeeded",
            "action must not be blocked on lock/blank screen: {r}"
        );
    }
}

fn push_meta_pkt(out: &mut Vec<u8>, w: u32, h: u32) {
    out.extend_from_slice(&((1u64 << 63) | u64::from(w)).to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
}

fn push_cfg_pkt(out: &mut Vec<u8>) {
    let cfg = b"\x00\x00\x00\x01\x67\x42\x00\x1f\x00\x00\x00\x01\x68\xce\x06";
    out.extend_from_slice(&(1u64 << 62).to_be_bytes());
    out.extend_from_slice(&(cfg.len() as u32).to_be_bytes());
    out.extend_from_slice(cfg);
}

fn push_h264_frame_pkt(out: &mut Vec<u8>, keyframe: bool, pts: u64) {
    let flags = if keyframe { (1u64 << 61) | pts } else { pts };
    let nal: &[u8] = if keyframe {
        b"\x00\x00\x00\x01\x65\x88\x84\x21"
    } else {
        b"\x00\x00\x00\x01\x41\x9a\x22"
    };
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
    out.extend_from_slice(nal);
}

async fn write_fake_scrcpy_head(video: &mut tokio::net::TcpStream, w: u32, h: u32) -> bool {
    use tokio::io::AsyncWriteExt;
    let mut hs = vec![0u8];
    let mut name = [0u8; 64];
    name[..11].copy_from_slice(b"OPPO PHY110");
    hs.extend_from_slice(&name);
    hs.extend_from_slice(b"h264");
    if video.write_all(&hs).await.is_err() {
        return false;
    }
    let mut head = Vec::new();
    push_meta_pkt(&mut head, w, h);
    push_cfg_pkt(&mut head);
    video.write_all(&head).await.is_ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EndpointScript {
    RotationStop,
    CloseFirstThenHold,
    Hold,
}

#[derive(Clone)]
struct H264OnlyEndpoint {
    script: EndpointScript,
    offers: Arc<Mutex<Vec<String>>>,
    video_packets: Arc<Mutex<Vec<Arc<std::sync::atomic::AtomicUsize>>>>,
}

impl H264OnlyEndpoint {
    fn new(script: EndpointScript) -> Self {
        Self {
            script,
            offers: Arc::new(Mutex::new(Vec::new())),
            video_packets: Arc::new(Mutex::new(Vec::new())),
        }
    }

    async fn answer(&self, offer_sdp: String) -> Result<String, String> {
        use std::sync::atomic::Ordering;
        assert!(
            offer_sdp.contains("H264/90000"),
            "expected H.264 offer, got:\n{offer_sdp}"
        );
        assert!(
            !offer_sdp.contains("H265/90000"),
            "endpoint must never receive H.265 offer:\n{offer_sdp}"
        );
        let call_idx = {
            let mut offers = self.offers.lock().await;
            offers.push(offer_sdp.clone());
            offers.len() - 1
        };
        let video_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        self.video_packets
            .lock()
            .await
            .push(Arc::clone(&video_count));

        let mut m = skyiphone::media::webrtc::configure_media_engine_for_codec(
            skyiphone::scrcpy::VideoCodec::H264,
        )
        .map_err(|e| e.to_string())?;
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
        pc.on_track(Box::new(move |track, _, _| {
            let video_count = Arc::clone(&video_count);
            tokio::spawn(async move {
                let is_video = track.kind() == RTPCodecType::Video;
                let mut buf = vec![0u8; 1500];
                while track.read(&mut buf).await.is_ok() {
                    if is_video {
                        video_count.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
            Box::pin(async move {})
        }));
        pc.set_remote_description(
            webrtc::peer_connection::sdp::session_description::RTCSessionDescription::offer(
                offer_sdp,
            )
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
        assert!(skyiphone::media::webrtc::answer_supports_codec(
            &sdp,
            skyiphone::scrcpy::VideoCodec::H264
        ));
        assert!(!skyiphone::media::webrtc::answer_supports_codec(
            &sdp,
            skyiphone::scrcpy::VideoCodec::H265
        ));

        let script = self.script;
        tokio::spawn(async move {
            let Some(dc) = dc_rx.recv().await else { return };
            let (open_tx, mut open_rx) = mpsc::unbounded_channel::<()>();
            dc.on_open(Box::new(move || {
                let open_tx = open_tx.clone();
                Box::pin(async move {
                    let _ = open_tx.send(());
                })
            }));
            let (ack_tx, mut ack_rx) = mpsc::unbounded_channel::<()>();
            dc.on_message(Box::new(move |msg| {
                let ack_tx = ack_tx.clone();
                Box::pin(async move {
                    if let Ok(v) = serde_json::from_slice::<Value>(&msg.data) {
                        if v["type"] == "computer.command.results" {
                            let _ = ack_tx.send(());
                        }
                    }
                })
            }));
            if open_rx.recv().await.is_none() {
                return;
            }
            let _ = dc
                .send_text(
                    json!({"type":"session.created","session":{"id":format!("sess-{call_idx}")}})
                        .to_string(),
                )
                .await;
            match (script, call_idx) {
                (EndpointScript::RotationStop, _) => {
                    tokio::time::sleep(Duration::from_millis(6_200)).await;
                    let click = json!({
                        "type": "computer.commands",
                        "batch_seq": 1,
                        "updates": [{"op":"ready","command_id":"click_landscape","command":{"type":"computer.click","button":"left"}}]
                    });
                    let _ = dc.send_text(click.to_string()).await;
                    let _ = tokio::time::timeout(Duration::from_secs(2), ack_rx.recv()).await;
                    tokio::time::sleep(Duration::from_millis(2_200)).await;
                    let stop = json!({
                        "type": "computer.commands",
                        "batch_seq": 2,
                        "updates": [{"op":"ready","command_id":"stop_after_rotation","command":{"type":"computer.stop"}}]
                    });
                    let _ = dc.send_text(stop.to_string()).await;
                    let _ = tokio::time::timeout(Duration::from_secs(3), ack_rx.recv()).await;
                }
                (EndpointScript::CloseFirstThenHold, 0) => {
                    tokio::time::sleep(Duration::from_millis(8_200)).await;
                    let _ = dc.send_text(json!({"type":"closed"}).to_string()).await;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                _ => {
                    tokio::time::sleep(Duration::from_secs(12)).await;
                }
            }
            let _ = pc.close().await;
        });
        Ok(sdp)
    }
}

async fn serve_h264_only_endpoint(endpoint: H264OnlyEndpoint) -> String {
    let app = Router::new().route(
        "/realtime/sd",
        post(move |Json(body): Json<Value>| {
            let endpoint = endpoint.clone();
            async move {
                let offer = body["transport"]["sdp"].as_str().unwrap().to_owned();
                match endpoint.answer(offer).await {
                    Ok(sdp) => (
                        StatusCode::CREATED,
                        Json(json!({"session":{"id":"sess-h264"},"transport":{"sdp":sdp}})),
                    ),
                    Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"err": e}))),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    sd_url
}

fn setup_awake_mock_env(tmp: &Path, real_home: Option<&str>) -> Option<(Adb, PathBuf, EnvGuard)> {
    let (adb, state_dir) = write_fake_adb_awake(tmp);
    let env = EnvGuard::set(&[
        (
            "FAKE_ADB_STATE_DIR",
            state_dir.to_string_lossy().into_owned(),
        ),
        ("HOME", tmp.join("home").to_string_lossy().into_owned()),
        ("NO_PROXY", "127.0.0.1,localhost".to_owned()),
    ]);
    let cached = tmp.join("home/.skyiphone/bin/scrcpy-server-v5.1");
    if !seed_scrcpy_cache(real_home, &cached) {
        return None;
    }
    Some((adb, state_dir, env))
}

#[tokio::test]
async fn landscape_rotation_after_6s_does_not_fall_back_to_h265() {
    let _serial = ENV_LOCK.lock().await;
    let real_home = std::env::var("HOME").ok();
    let tmp = tempfile::tempdir().unwrap();
    let Some((adb, state_dir, _env)) = setup_awake_mock_env(tmp.path(), real_home.as_deref())
    else {
        eprintln!("skipping rotation regression test: no scrcpy-server binary cached");
        return;
    };

    // Portrait 480x1056 for >6s, then rotate to 1056x480 with a 750ms gap (spanning a watchdog tick)
    // and a pre-IDR non-keyframe before the landscape config + IDR.
    {
        use tokio::io::AsyncWriteExt;
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let port = std_listener.local_addr().unwrap().port();
        std::fs::write(state_dir.join("listener_port"), port.to_string()).unwrap();
        tokio::spawn(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
            while let Ok(((mut video, _), (mut ctrl, _))) = async {
                let v = listener.accept().await?;
                let c = listener.accept().await?;
                Ok::<_, std::io::Error>((v, c))
            }
            .await
            {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = tokio::io::AsyncReadExt::read(&mut ctrl, &mut buf).await {
                        if n == 0 {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    if !write_fake_scrcpy_head(&mut video, 480, 1056).await {
                        return;
                    }
                    let mut pts = 1_000u64;
                    for i in 0..150 {
                        let mut pkt = Vec::new();
                        push_h264_frame_pkt(&mut pkt, i % 25 == 0, pts);
                        if video.write_all(&pkt).await.is_err() {
                            return;
                        }
                        pts += 40_000;
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                    let mut rot = Vec::new();
                    push_meta_pkt(&mut rot, 1056, 480);
                    if video.write_all(&rot).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(750)).await;
                    let mut pre_idr = Vec::new();
                    push_h264_frame_pkt(&mut pre_idr, false, pts);
                    push_cfg_pkt(&mut pre_idr);
                    pts += 40_000;
                    push_h264_frame_pkt(&mut pre_idr, true, pts);
                    if video.write_all(&pre_idr).await.is_err() {
                        return;
                    }
                    for _ in 0..150 {
                        pts += 40_000;
                        let mut pkt = Vec::new();
                        push_h264_frame_pkt(&mut pkt, false, pts);
                        if video.write_all(&pkt).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                });
            }
        });
    }

    let endpoint = H264OnlyEndpoint::new(EndpointScript::RotationStop);
    let sd_url = serve_h264_only_endpoint(endpoint.clone()).await;
    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();

    let summary = tokio::time::timeout(
        Duration::from_secs(18),
        run_session(SessionOptions {
            text: Some("Open a landscape app".to_owned()),
            once: true,
            max_duration: Some(14.0),
            adaptive_bitrate: false,
            codec_fallback: true,
            ..SessionOptions::for_device(
                adb,
                "fake-serial",
                ScrcpyConfig::default(),
                auth_file,
                sd_url,
            )
        }),
    )
    .await
    .expect("rotation test timed out")
    .expect("rotation session failed");

    assert_eq!(summary.stop_reason, "computer_stop");
    assert_eq!((summary.video_width, summary.video_height), (1056, 480));
    assert!(
        summary.frames_received >= 160,
        "frames should continue after rotation, got {}",
        summary.frames_received
    );
    assert_eq!(
        endpoint.offers.lock().await.len(),
        1,
        "WebRTC session must not be rebuilt on rotation"
    );
    let events = std::fs::read_to_string(state_dir.join("events.log")).unwrap();
    assert!(
        !events.contains("video_codec=h265"),
        "rotation must never start H.265 scrcpy:\n{events}"
    );
    assert_eq!(
        events
            .lines()
            .filter(|l| l.starts_with("start scid=") && l.ends_with("video_codec=h264"))
            .count(),
        1,
        "events:\n{events}"
    );
}

#[tokio::test]
async fn h264_only_sdp_watchdog_restarts_h264_and_rebuild_stays_h264() {
    let _serial = ENV_LOCK.lock().await;
    let real_home = std::env::var("HOME").ok();
    let tmp = tempfile::tempdir().unwrap();
    let Some((adb, state_dir, _env)) = setup_awake_mock_env(tmp.path(), real_home.as_deref())
    else {
        eprintln!("skipping H.264-only watchdog test: no scrcpy-server binary cached");
        return;
    };

    // Connection 0 stalls with 0 frames; connection 1+ (after watchdog restart) streams H.264 normally.
    {
        use tokio::io::AsyncWriteExt;
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let port = std_listener.local_addr().unwrap().port();
        std::fs::write(state_dir.join("listener_port"), port.to_string()).unwrap();
        tokio::spawn(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
            let mut conn_index = 0usize;
            while let Ok(((mut video, _), (mut ctrl, _))) = async {
                let v = listener.accept().await?;
                let c = listener.accept().await?;
                Ok::<_, std::io::Error>((v, c))
            }
            .await
            {
                let idx = conn_index;
                conn_index += 1;
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = tokio::io::AsyncReadExt::read(&mut ctrl, &mut buf).await {
                        if n == 0 {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    if !write_fake_scrcpy_head(&mut video, 480, 1056).await {
                        return;
                    }
                    if idx == 0 {
                        tokio::time::sleep(Duration::from_secs(15)).await;
                        return;
                    }
                    let mut pts = 1_000u64;
                    for i in 0..300 {
                        let mut pkt = Vec::new();
                        push_h264_frame_pkt(&mut pkt, i % 25 == 0, pts);
                        if video.write_all(&pkt).await.is_err() {
                            return;
                        }
                        pts += 40_000;
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                });
            }
        });
    }

    let endpoint = H264OnlyEndpoint::new(EndpointScript::CloseFirstThenHold);
    let sd_url = serve_h264_only_endpoint(endpoint.clone()).await;
    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();

    let summary = tokio::time::timeout(
        Duration::from_secs(20),
        run_session(SessionOptions {
            text: Some("Wait for video".to_owned()),
            once: false,
            max_duration: Some(10.0),
            reconnect_policy: skyiphone::reconnect::ReconnectPolicy::Always,
            max_retries: 3,
            adaptive_bitrate: false,
            codec_fallback: true,
            ..SessionOptions::for_device(
                adb,
                "fake-serial",
                ScrcpyConfig::default(),
                auth_file,
                sd_url,
            )
        }),
    )
    .await
    .expect("H.264-only watchdog test timed out")
    .expect("H.264-only watchdog session failed");

    assert_eq!(summary.stop_reason, "max_duration");
    assert!(summary.frames_received > 0);
    let events = std::fs::read_to_string(state_dir.join("events.log")).unwrap();
    assert!(
        !events.contains("video_codec=h265"),
        "H.264-only endpoint must never start H.265 scrcpy:\n{events}"
    );
    let h264_starts = events
        .lines()
        .filter(|l| l.starts_with("start scid=") && l.ends_with("video_codec=h264"))
        .count();
    assert!(
        h264_starts >= 2,
        "watchdog should restart H.264 scrcpy in place:\n{events}"
    );
    let offers = endpoint.offers.lock().await;
    assert_eq!(
        offers.len(),
        2,
        "expected initial session + supervisor rebuild"
    );
    let counts = endpoint.video_packets.lock().await;
    assert_eq!(counts.len(), 2);
    assert!(
        counts[0].load(std::sync::atomic::Ordering::SeqCst) > 0,
        "first WebRTC session should receive restarted H.264 video without being torn down"
    );
    assert!(
        counts[1].load(std::sync::atomic::Ordering::SeqCst) > 0,
        "rebuilt WebRTC session should resume H.264 video"
    );
}

#[tokio::test]
async fn no_codec_fallback_preserves_stalled_h264_without_restart() {
    let _serial = ENV_LOCK.lock().await;
    let real_home = std::env::var("HOME").ok();
    let tmp = tempfile::tempdir().unwrap();
    let Some((adb, state_dir, _env)) = setup_awake_mock_env(tmp.path(), real_home.as_deref())
    else {
        eprintln!("skipping --no-codec-fallback test: no scrcpy-server binary cached");
        return;
    };

    {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let port = std_listener.local_addr().unwrap().port();
        std::fs::write(state_dir.join("listener_port"), port.to_string()).unwrap();
        tokio::spawn(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
            while let Ok(((mut video, _), (mut ctrl, _))) = async {
                let v = listener.accept().await?;
                let c = listener.accept().await?;
                Ok::<_, std::io::Error>((v, c))
            }
            .await
            {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = tokio::io::AsyncReadExt::read(&mut ctrl, &mut buf).await {
                        if n == 0 {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    if write_fake_scrcpy_head(&mut video, 480, 1056).await {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                });
            }
        });
    }

    let endpoint = H264OnlyEndpoint::new(EndpointScript::Hold);
    let sd_url = serve_h264_only_endpoint(endpoint.clone()).await;
    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();

    let summary = tokio::time::timeout(
        Duration::from_secs(15),
        run_session(SessionOptions {
            text: Some("No fallback".to_owned()),
            once: false,
            max_duration: Some(6.8),
            reconnect_policy: skyiphone::reconnect::ReconnectPolicy::Always,
            max_retries: 3,
            adaptive_bitrate: false,
            codec_fallback: false,
            ..SessionOptions::for_device(
                adb,
                "fake-serial",
                ScrcpyConfig::default(),
                auth_file,
                sd_url,
            )
        }),
    )
    .await
    .expect("--no-codec-fallback test timed out")
    .expect("--no-codec-fallback session failed");

    assert_eq!(summary.stop_reason, "max_duration");
    assert_eq!(summary.frames_received, 0);
    assert_eq!(endpoint.offers.lock().await.len(), 1);
    let events = std::fs::read_to_string(state_dir.join("events.log")).unwrap();
    assert!(!events.contains("video_codec=h265"));
    assert_eq!(
        events
            .lines()
            .filter(|l| l.starts_with("start scid="))
            .count(),
        1,
        "--no-codec-fallback must not restart or switch codec on 0 frames:\n{events}"
    );
}

#[tokio::test]
async fn streaming_previews_are_not_acked_and_model_is_sent_in_handshake() {
    let _serial = ENV_LOCK.lock().await;
    let real_home = std::env::var("HOME").ok();
    let tmp = tempfile::tempdir().unwrap();
    let Some((adb, state_dir, _env)) = setup_awake_mock_env(tmp.path(), real_home.as_deref())
    else {
        eprintln!("skipping streaming preview test: no scrcpy-server binary cached");
        return;
    };
    spawn_fake_scrcpy_server(&state_dir);

    let seen_models = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let seen_acks = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new().route(
        "/realtime/sd",
        post({
            let seen_models = Arc::clone(&seen_models);
            let seen_acks = Arc::clone(&seen_acks);
            move |Json(body): Json<Value>| {
                let seen_models = Arc::clone(&seen_models);
                let seen_acks = Arc::clone(&seen_acks);
                async move {
                    seen_models
                        .lock()
                        .await
                        .push(body["session"]["model"].as_str().map(str::to_owned));
                    let offer = body["transport"]["sdp"].as_str().unwrap().to_owned();
                    let mut m =
                        skyiphone::media::webrtc::configure_media_engine_for_codec(
                            skyiphone::scrcpy::VideoCodec::H264,
                        )
                        .unwrap();
                    let mut reg = Registry::new();
                    reg = register_default_interceptors(reg, &mut m).unwrap();
                    let api = APIBuilder::new()
                        .with_media_engine(m)
                        .with_interceptor_registry(reg)
                        .build();
                    let pc = Arc::new(
                        api.new_peer_connection(RTCConfiguration::default())
                            .await
                            .unwrap(),
                    );
                    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel::<Arc<RTCDataChannel>>();
                    pc.on_data_channel(Box::new(move |dc| {
                        let dc_tx = dc_tx.clone();
                        Box::pin(async move {
                            let _ = dc_tx.send(dc);
                        })
                    }));
                    pc.on_track(Box::new(move |track, _, _| {
                        tokio::spawn(async move {
                            let mut buf = vec![0u8; 1500];
                            while track.read(&mut buf).await.is_ok() {}
                        });
                        Box::pin(async move {})
                    }));
                    pc.set_remote_description(
                        webrtc::peer_connection::sdp::session_description::RTCSessionDescription::offer(offer).unwrap(),
                    )
                    .await
                    .unwrap();
                    let answer = pc.create_answer(None).await.unwrap();
                    let mut gather = pc.gathering_complete_promise().await;
                    pc.set_local_description(answer).await.unwrap();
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
                        dc.on_message(Box::new(move |msg| {
                            let ack_tx = ack_tx.clone();
                            Box::pin(async move {
                                if let Ok(v) = serde_json::from_slice::<Value>(&msg.data) {
                                    if v["type"] == "computer.command.results" {
                                        let _ = ack_tx.send(v);
                                    }
                                }
                            })
                        }));
                        open_rx.recv().await;
                        let _ = dc
                            .send_text(json!({"type":"session.created","session":{"id":"s-prev"}}).to_string())
                            .await;
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let batch = json!({
                            "type": "computer.commands",
                            "batch_seq": 3,
                            "updates": [
                                {"op":"begin","command_id":"prev_a","field":"search","preview":"适"},
                                {"op":"delta","command_id":"prev_a","append":"乐肤 PM乳"},
                                {"op":"cancelled","command_id":"prev_b","preview":""},
                                {"op":"ready","command_id":"real_text","command":{"type":"computer.text","text":"适乐肤 PM乳"}},
                                {"op":"ready","command_id":"real_stop","command":{"type":"computer.stop"}}
                            ]
                        });
                        let _ = dc.send_text(batch.to_string()).await;
                        if let Ok(Some(ack)) =
                            tokio::time::timeout(Duration::from_secs(5), ack_rx.recv()).await
                        {
                            seen_acks.lock().await.push(ack);
                        }
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        let _ = pc.close().await;
                    });
                    (
                        StatusCode::CREATED,
                        Json(json!({"session":{"id":"s-prev"},"transport":{"sdp":sdp}})),
                    )
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let auth_file = tmp.path().join("auth.json");
    save_credentials(&auth_file, &test_creds()).unwrap();
    let summary = tokio::time::timeout(
        Duration::from_secs(12),
        run_session(SessionOptions {
            text: Some("search".to_owned()),
            model: Some("sd-ultrafast".to_owned()),
            once: true,
            max_duration: Some(8.0),
            adaptive_bitrate: false,
            ..SessionOptions::for_device(
                adb,
                "fake-serial",
                ScrcpyConfig::default(),
                auth_file,
                sd_url,
            )
        }),
    )
    .await
    .expect("preview test timed out")
    .expect("preview session failed");

    assert_eq!(summary.stop_reason, "computer_stop");
    assert_eq!(
        summary.actions_executed, 2,
        "only op=ready commands should execute"
    );
    assert_eq!(
        seen_models.lock().await.as_slice(),
        &[Some("sd-ultrafast".to_owned())]
    );
    let acks = seen_acks.lock().await;
    assert_eq!(acks.len(), 1, "preview ops must not trigger extra ACKs");
    let ids: Vec<&str> = acks[0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["command_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["real_text", "real_stop"]);
}
