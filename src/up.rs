use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use futures_util::future::join_all;

use crate::adb::{emulator_hint_text, Adb};
use crate::auth::{
    default_codex_auth_file, ensure_valid_credentials, import_codex, load_credentials,
    now_unix_secs, plan_warning, AuthCredentials, DEFAULT_TOKEN_URL,
};
use crate::cli::{validate_audio_sources, validate_run_args, MicSource, RunArgs, UpArgs};
use crate::daemon::DaemonRegistry;
use crate::doctor::{
    cleanup_device_residue, is_remote_session, login_fix_command, print_human_report,
    probe_emulator_ports, run_doctor, DoctorOptions,
};
use crate::reconnect::{ConnectionKind, ReconnectPolicy, StreamTier};
use crate::scrcpy::{ensure_server_binary, ScrcpyConfig, VideoCodec};
use crate::skydive::{dry_run_device, run_session, SessionOptions};
use crate::wireless::connect_target;

#[allow(clippy::too_many_arguments)]
pub fn scrcpy_config_for_serial(
    serial: &str,
    max_long_edge: u32,
    fps: Option<u32>,
    bitrate: Option<u32>,
    display_id: Option<u32>,
    video_codec: VideoCodec,
    phone_audio: bool,
    mic: MicSource,
) -> ScrcpyConfig {
    let tier = StreamTier::default_for(ConnectionKind::from_serial(serial));
    ScrcpyConfig {
        max_long_edge,
        fps: fps.unwrap_or(tier.fps),
        bitrate: bitrate.unwrap_or(tier.bitrate),
        display_id,
        video_codec,
        phone_audio,
        phone_mic: mic == MicSource::Phone,
    }
}

pub async fn ensure_logged_in(
    auth_file: &Path,
    codex_file: &Path,
    import_codex_flag: bool,
    non_interactive: bool,
    remote: bool,
) -> Result<AuthCredentials> {
    match load_credentials(auth_file) {
        Ok(creds) if !creds.is_expired(now_unix_secs()) => {
            if let Some(warn) = plan_warning(&creds) {
                eprintln!("Warning: {warn}");
            }
            return Ok(creds);
        }
        Ok(creds) if creds.refresh_token.is_some() => {
            return ensure_valid_credentials(auth_file, DEFAULT_TOKEN_URL).await;
        }
        _ => {}
    }

    if (import_codex_flag || non_interactive) && codex_file.is_file() {
        let creds = import_codex(Some(codex_file), auth_file).await?;
        eprintln!(
            "Imported Codex CLI credentials (account_id={}, plan={}).",
            creds.account_id,
            creds.plan_type.as_deref().unwrap_or("unknown")
        );
        if let Some(warn) = plan_warning(&creds) {
            eprintln!("Warning: {warn}");
        }
        return Ok(creds);
    }

    let fix = login_fix_command(codex_file.is_file(), remote);
    bail!(
        "not signed in (or credentials expired without a refresh token).\n\
         Run `{fix}` to sign in, then retry `skyiphone up`.\n\
         Tip: pass `--import-codex` to reuse Codex CLI credentials automatically."
    )
}

pub async fn resolve_up_device(adb: &Adb, requested: Option<&str>) -> Result<String> {
    adb.output(&["start-server"])
        .await
        .context("adb start-server failed; try `adb kill-server && adb start-server`")?;

    if let Some(want) = requested {
        match adb.select_serial(Some(want)).await {
            Ok(s) => return Ok(s),
            Err(e) if want.contains(':') => {
                tracing::info!("device {want} not online yet; attempting adb connect");
                adb.connect(want).await?;
                return adb.select_serial(Some(want)).await.map_err(|_| e);
            }
            Err(e) => return Err(e),
        }
    }

    let serials = adb.online_serials().await?;
    match serials.len() {
        1 => return Ok(serials.into_iter().next().expect("one serial")),
        n if n > 1 => {
            bail!(
                "multiple Android devices online: {}. Pass `--device <serial>` to choose one.",
                serials.join(", ")
            );
        }
        _ => {}
    }

    if let Ok(preset) = std::env::var("SKYIPHONE_EMULATOR") {
        let preset = preset.trim();
        if !preset.is_empty() {
            tracing::info!("no online devices; trying SKYIPHONE_EMULATOR={preset}");
            if connect_target(adb, preset).await.is_ok() {
                if let Ok(s) = adb.select_serial(None).await {
                    return Ok(s);
                }
            }
        }
    }

    let hits = probe_emulator_ports().await;
    let mut tried = std::collections::HashSet::new();
    for hit in hits {
        if !tried.insert(hit.preset) {
            continue;
        }
        tracing::info!(
            "no online devices; trying {} emulator at {}",
            hit.preset,
            hit.endpoint
        );
        if connect_target(adb, hit.preset).await.is_ok() {
            if let Ok(s) = adb.select_serial(None).await {
                return Ok(s);
            }
        }
    }

    bail!(
        "no online Android devices found. Enable USB debugging on your phone, pair wirelessly with \
         `skyiphone pair <ip:pair_port> --connect <ip:port>`, or start an emulator.\n{}",
        emulator_hint_text()
    )
}

pub fn up_to_run_args(args: &UpArgs, serial: &str) -> RunArgs {
    let voice = args.voice || (args.text.is_none() && !args.once);
    RunArgs {
        device: Some(vec![serial.to_owned()]),
        ios: false,
        wda_url: None,
        text: args.text.clone(),
        voice,
        mic: args.mic,
        max_long_edge: 1056,
        fps: None,
        bitrate: None,
        display: None,
        video_codec: VideoCodec::H264,
        no_codec_fallback: args.no_codec_fallback,
        reasoning: args.reasoning,
        speed: args.speed,
        model: args.model.clone(),
        platform: "macos".to_owned(),
        once: args.once,
        max_duration: args.max_duration,
        reconnect_policy: None,
        max_retries: 6,
        no_adaptive_bitrate: false,
        dry_run: false,
        dry_run_secs: 3.0,
        secure_hint: true,
        no_clipboard_restore: false,
        uiautomator: args.uiautomator,
        phone_audio: args.phone_audio,
    }
}

pub async fn run_up(
    args: &UpArgs,
    auth_file: &Path,
    adb_override: Option<&Path>,
    sd_url: &str,
) -> Result<()> {
    validate_audio_sources(args.mic, args.phone_audio).map_err(anyhow::Error::msg)?;
    let non_interactive = args.daemon || !std::io::stdin().is_terminal();
    let codex_file = default_codex_auth_file();
    ensure_logged_in(
        auth_file,
        &codex_file,
        args.import_codex,
        non_interactive,
        is_remote_session(),
    )
    .await?;

    let adb = Adb::discover(adb_override)?;
    let serial = resolve_up_device(&adb, args.device.as_deref()).await?;

    if args.fix {
        let opts = DoctorOptions::from_env(
            auth_file.to_path_buf(),
            adb_override.map(Path::to_path_buf),
            Some(serial.clone()),
            true,
            true,
        )?;
        let report = run_doctor(&opts).await;
        print_human_report(&report);
        if report.has_failures() {
            bail!(
                "preflight checks failed; apply the `fix` commands above (or inspect `skyiphone doctor --json`) and retry"
            );
        }
    } else {
        ensure_server_binary().await?;
        let daemon = DaemonRegistry::default_dir()?;
        if daemon.is_running(&serial).is_none() {
            cleanup_device_residue(&adb, &serial).await;
        }
    }

    if args.daemon {
        let daemon = DaemonRegistry::default_dir()?;
        let status = daemon.start_daemon(args, &serial, auth_file, adb_override, sd_url)?;
        let mic_info = if status.voice {
            format!(" mic={}", status.mic)
        } else {
            String::new()
        };
        println!(
            "Started background skyiphone session for {} (pid {}{mic_info}).",
            status.serial, status.pid
        );
        println!("  log:    {}", status.log_path.display());
        println!("  status: skyiphone status --device {}", status.serial);
        println!("  stop:   skyiphone stop --device {}", status.serial);
        return Ok(());
    }

    let run_args = up_to_run_args(args, &serial);
    run_foreground_sessions(adb, &run_args, auth_file.to_path_buf(), sd_url.to_owned()).await
}

pub async fn run_foreground_sessions(
    adb: Adb,
    args: &RunArgs,
    auth_file: PathBuf,
    sd_url: String,
) -> Result<()> {
    validate_run_args(args).map_err(anyhow::Error::msg)?;
    let serials = match &args.device {
        Some(list) if !list.is_empty() => {
            for s in list {
                adb.select_serial(Some(s)).await?;
            }
            list.clone()
        }
        _ => vec![adb.select_serial(None).await?],
    };
    if args.dry_run {
        let results = join_all(serials.iter().map(|serial| {
            let cfg = scrcpy_config_for_serial(
                serial,
                args.max_long_edge,
                args.fps,
                args.bitrate,
                args.display,
                args.video_codec,
                args.phone_audio,
                args.mic,
            );
            dry_run_device(&adb, serial, cfg, args.dry_run_secs)
        }))
        .await;
        for res in results {
            let report = res?;
            println!("{}", serde_json::to_string(&report)?);
        }
        return Ok(());
    }
    let has_text = args.text.is_some();
    let voice = args.voice || (!has_text && !args.once && serials.len() == 1);
    if serials.len() > 1 && args.voice {
        eprintln!(
            "Note: microphone voice is enabled only on the first device in multi-device mode."
        );
    }
    let policy = args.reconnect_policy.unwrap_or(if args.once {
        ReconnectPolicy::Never
    } else {
        ReconnectPolicy::Always
    });
    let tasks = serials.iter().enumerate().map(|(idx, serial)| {
        let scrcpy = scrcpy_config_for_serial(
            serial,
            args.max_long_edge,
            args.fps,
            args.bitrate,
            args.display,
            args.video_codec,
            args.phone_audio,
            args.mic,
        );
        let text = if serials.len() > 1 {
            args.text.clone().map(|t| format!("[Device {serial}] {t}"))
        } else {
            args.text.clone()
        };
        run_session(SessionOptions {
            adb: adb.clone(),
            serial: serial.clone(),
            scrcpy,
            platform: args.platform.clone(),
            reasoning: args.reasoning.as_str().to_owned(),
            speed: args.speed,
            model: args.model.clone(),
            text,
            voice: voice && idx == 0,
            mic: args.mic,
            interactive_stdin: !args.once && serials.len() == 1,
            sd_url: sd_url.clone(),
            auth_file: auth_file.clone(),
            action_log: None,
            secure_hint: args.secure_hint,
            restore_clipboard: !args.no_clipboard_restore,
            once: args.once,
            max_duration: args.max_duration,
            reconnect_policy: policy,
            max_retries: args.max_retries,
            adaptive_bitrate: !args.no_adaptive_bitrate,
            codec_fallback: !args.no_codec_fallback,
            uiautomator: args.uiautomator,
            phone_audio: args.phone_audio,
            instruction_rx: None,
            stop_rx: None,
            voice_rx: None,
            shared_control: None,
            shared_geometry: None,
            observer: None,
        })
    });
    let summaries = join_all(tasks).await;
    for summary in summaries {
        let summary = summary?;
        println!(
            "Session ended ({}): {} frames, {} actions.",
            summary.stop_reason, summary.frames_received, summary.actions_executed
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::ReasoningEffort;
    use base64::Engine;

    #[test]
    fn up_maps_voice_and_text_defaults() {
        let base = UpArgs {
            device: None,
            text: None,
            voice: false,
            daemon: false,
            fix: false,
            import_codex: false,
            once: false,
            max_duration: None,
            no_codec_fallback: false,
            uiautomator: false,
            phone_audio: false,
            mic: MicSource::Computer,
            reasoning: ReasoningEffort::Low,
            speed: crate::cli::SpeedTier::Default,
            model: None,
        };
        let r = up_to_run_args(&base, "cd198c0");
        assert!(r.voice);
        assert!(!r.once);

        let mut text_task = base;
        text_task.text = Some("open settings".into());
        text_task.once = true;
        text_task.max_duration = Some(60.0);
        let r = up_to_run_args(&text_task, "cd198c0");
        assert!(!r.voice);
        assert!(r.once);
        assert_eq!(r.max_duration, Some(60.0));
        assert_eq!(r.device, Some(vec!["cd198c0".to_owned()]));

        let mut fast = up_to_run_args(&text_task, "cd198c0");
        fast.speed = crate::cli::SpeedTier::Ultrafast;
        fast.model = Some("sd-ultrafast".into());
        assert_eq!(fast.speed, crate::cli::SpeedTier::Ultrafast);
        assert_eq!(fast.model.as_deref(), Some("sd-ultrafast"));
    }

    #[tokio::test]
    async fn ensure_logged_in_auto_imports_codex_in_non_interactive_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let auth_file = tmp.path().join("skyiphone").join("auth.json");
        let codex_file = tmp.path().join(".codex").join("auth.json");
        std::fs::create_dir_all(codex_file.parent().unwrap()).unwrap();
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&serde_json::json!({
                "exp": now_unix_secs() + 7200,
                "https://api.openai.com/auth": {
                    "chatgpt_account_id": "acct-codex",
                    "chatgpt_plan_type": "pro"
                }
            }))
            .unwrap(),
        );
        std::fs::write(
            &codex_file,
            format!(r#"{{"tokens":{{"access_token":"{header}.{payload}.sig"}}}}"#),
        )
        .unwrap();

        let err = ensure_logged_in(&auth_file, &codex_file, false, false, false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("skyiphone login --import-codex"));
        assert!(!auth_file.exists());

        let creds = ensure_logged_in(&auth_file, &codex_file, false, true, false)
            .await
            .unwrap();
        assert_eq!(creds.account_id, "acct-codex");
        assert!(auth_file.is_file());
    }
}
