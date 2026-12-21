//! Opt-in safe real-device test (ignored by default in CI):
//! `SKYIPHONE_TEST_SERIAL=cd198c0 cargo test --test real_device -- --ignored --nocapture`
//!
//! Uses a local mock `/realtime/sd` WebRTC answerer and synthetic credentials only.
//! Simulates a stream drop by removing `adb forward` (never unplugs USB).

#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use skyiphone::adb::Adb;
use skyiphone::auth::AuthCredentials;
use skyiphone::reconnect::ReconnectPolicy;
use skyiphone::scrcpy::ScrcpyConfig;
use skyiphone::skydive::{run_session, SessionOptions};
use tokio::sync::{mpsc, Mutex};
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::APIBuilder;
use webrtc::data_channel::RTCDataChannel;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::rtp_transceiver::rtp_codec::RTPCodecType;

#[tokio::test]
#[ignore = "requires SKYIPHONE_TEST_SERIAL and a connected test device"]
async fn real_device_scrcpy_reconnects_after_forward_removal() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("skyiphone=debug")
        .with_test_writer()
        .try_init();
    let Ok(serial) = std::env::var("SKYIPHONE_TEST_SERIAL") else {
        eprintln!("SKYIPHONE_TEST_SERIAL not set; skipping");
        return;
    };
    let adb = Adb::discover(None).expect("adb discovery");
    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join("auth.json");
    skyiphone::auth::save_credentials(
        &auth_file,
        &AuthCredentials {
            access_token: "synthetic-local-test-token".to_owned(),
            refresh_token: None,
            account_id: "local-test-account".to_owned(),
            expires_at: 4_102_444_800,
            plan_type: None,
            email: None,
        },
    )
    .unwrap();

    let forwards_before_drop = Arc::new(Mutex::new(Vec::<String>::new()));
    let forwards_snapshot = Arc::clone(&forwards_before_drop);

    let app = Router::new().route(
        "/realtime/sd",
        post(move |Json(body): Json<Value>| {
            let forwards_snapshot = Arc::clone(&forwards_snapshot);
            async move {
                let offer = body["transport"]["sdp"].as_str().unwrap().to_owned();
                match answer_once(offer, forwards_snapshot).await {
                    Ok(sdp) => (
                        StatusCode::CREATED,
                        Json(json!({"session":{"id":"real-local-mock"},"transport":{"sdp":sdp}})),
                    ),
                    Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"err": e}))),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // Remove all skyiphone adb forwards once at t=1.5s to force scrcpy video EOF safely.
    let adb_killer = adb.clone();
    let serial_killer = serial.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        if let Ok(list) = adb_killer
            .output(&["-s", &serial_killer, "forward", "--list"])
            .await
        {
            for line in list.lines() {
                let mut cols = line.split_whitespace();
                let _s = cols.next();
                if let Some(local) = cols.next() {
                    if local.starts_with("tcp:") {
                        println!("[test] removing {local} to simulate stream drop");
                        let _ = adb_killer
                            .output(&["-s", &serial_killer, "forward", "--remove", local])
                            .await;
                    }
                }
            }
        }
    });

    let summary = tokio::time::timeout(
        Duration::from_secs(20),
        run_session(SessionOptions {
            text: Some("test reconnect".to_owned()),
            max_duration: Some(5.5),
            reconnect_policy: ReconnectPolicy::ScrcpyOnly,
            max_retries: 3,
            adaptive_bitrate: false,
            ..SessionOptions::for_device(
                adb.clone(),
                serial.clone(),
                ScrcpyConfig::default(),
                auth_file,
                sd_url,
            )
        }),
    )
    .await
    .expect("timed out")
    .expect("session failed");

    println!("[test] summary: {summary:?}");
    assert_eq!(summary.stop_reason, "max_duration");
    let forwards_after = adb
        .output(&["-s", &serial, "forward", "--list"])
        .await
        .unwrap();
    assert!(
        forwards_after.trim().is_empty(),
        "leftover forwards: {forwards_after}"
    );
    let procs = adb
        .shell(
            &serial,
            "for p in $(pidof app_process app_process32 app_process64 2>/dev/null); do grep -a -q 'scrcpy' /proc/$p/cmdline 2>/dev/null && echo $p; done",
        )
        .await
        .unwrap();
    assert!(
        procs.trim().is_empty(),
        "leftover scrcpy processes: {procs}"
    );
}

async fn answer_once(
    offer_sdp: String,
    forwards: Arc<Mutex<Vec<String>>>,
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
        let dc_tx = dc_tx.clone();
        Box::pin(async move {
            let _ = dc_tx.send(dc);
        })
    }));
    pc.on_track(Box::new(move |track, _, _| {
        tokio::spawn(async move {
            let is_video = track.kind() == RTPCodecType::Video;
            let mut count = 0u64;
            let mut buf = vec![0u8; 1500];
            while track.read(&mut buf).await.is_ok() {
                if is_video {
                    count += 1;
                }
            }
            println!("[test] remote track ended (video_packets={count})");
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
        let _ = &forwards;
        if let Some(dc) = dc_rx.recv().await {
            let (tx, mut rx) = mpsc::unbounded_channel::<()>();
            dc.on_open(Box::new(move || {
                let tx = tx.clone();
                Box::pin(async move {
                    let _ = tx.send(());
                })
            }));
            if rx.recv().await.is_some() {
                let _ = dc
                    .send_text(
                        json!({"type":"session.created","session":{"id":"real-local-mock"}})
                            .to_string(),
                    )
                    .await;
            }
        }
    });
    Ok(sdp)
}

#[tokio::test]
#[ignore = "requires SKYIPHONE_TEST_SERIAL and a connected test device"]
async fn real_device_uiautomator_dumps_launcher_and_enriches_instruction() {
    let Ok(serial) = std::env::var("SKYIPHONE_TEST_SERIAL") else {
        eprintln!("SKYIPHONE_TEST_SERIAL not set; skipping");
        return;
    };
    let adb = Adb::discover(None).expect("adb discovery");
    let els = skyiphone::uiautomator::dump_elements(&adb, &serial, 1440, 3168)
        .await
        .expect("uiautomator dump");
    assert!(!els.is_empty(), "expected launcher UI elements");
    println!("[test] parsed {} launcher elements", els.len());

    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join("auth.json");
    skyiphone::auth::save_credentials(
        &auth_file,
        &AuthCredentials {
            access_token: "synthetic-local-test-token".to_owned(),
            refresh_token: None,
            account_id: "local-test-account".to_owned(),
            expires_at: 4_102_444_800,
            plan_type: None,
            email: None,
        },
    )
    .unwrap();

    let captured_text = Arc::new(Mutex::new(String::new()));
    let captured_clone = Arc::clone(&captured_text);
    let app = Router::new().route(
        "/realtime/sd",
        post(move |Json(body): Json<Value>| {
            let captured = Arc::clone(&captured_clone);
            async move {
                let offer = body["transport"]["sdp"].as_str().unwrap().to_owned();
                let mut m = skyiphone::media::webrtc::configure_media_engine().unwrap();
                let mut reg = Registry::new();
                reg = register_default_interceptors(reg, &mut m).unwrap();
                let api = APIBuilder::new()
                    .with_media_engine(m)
                    .with_interceptor_registry(reg)
                    .build();
                let pc = Arc::new(api.new_peer_connection(RTCConfiguration::default()).await.unwrap());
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
                    let dc_cb = Arc::clone(&dc);
                    let captured_for_msg = Arc::clone(&captured);
                    dc.on_message(Box::new(move |msg| {
                        let captured = Arc::clone(&captured_for_msg);
                        let dc = Arc::clone(&dc_cb);
                        Box::pin(async move {
                            if let Ok(v) = serde_json::from_slice::<Value>(&msg.data) {
                                if v["type"] == "input.text.append" {
                                    *captured.lock().await = v["text"].as_str().unwrap_or("").to_owned();
                                    let stop = json!({
                                        "type": "computer.commands",
                                        "batch_seq": 1,
                                        "updates": [{"op":"ready","command_id":"stop1","command":{"type":"computer.stop"}}]
                                    });
                                    let _ = dc.send_text(stop.to_string()).await;
                                }
                            }
                        })
                    }));
                    open_rx.recv().await;
                    let _ = dc.send_text(json!({"type":"session.created","session":{"id":"uia"}}).to_string()).await;
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                    while tokio::time::Instant::now() < deadline {
                        if captured.lock().await.is_empty() {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        } else {
                            break;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let _ = pc.close().await;
                });
                (
                    StatusCode::CREATED,
                    Json(json!({"session":{"id":"uia"},"transport":{"sdp":sdp}})),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sd_url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let summary = tokio::time::timeout(
        Duration::from_secs(15),
        run_session(SessionOptions {
            text: Some("inspect screen".to_owned()),
            uiautomator: true,
            ..SessionOptions::for_device(
                adb.clone(),
                serial.clone(),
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
    let text = captured_text.lock().await.clone();
    assert!(
        text.contains("[UIAutomator clickable elements"),
        "missing UIAutomator context: {text}"
    );
    println!(
        "[test] enriched instruction preview:\n{}",
        text.chars().take(400).collect::<String>()
    );
}
