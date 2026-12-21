use std::process::ExitCode;

use anyhow::{bail, Context};
use clap::Parser;
#[cfg(feature = "ios")]
use futures_util::future::join_all;
use serde_json::json;
use skyiphone::adb::{emulator_hint_text, Adb};
use skyiphone::auth::{
    default_auth_file, default_codex_auth_file, existing_codex_auth_file, format_login_success,
    format_status, import_codex, inspect_status, login_browser, login_manual, logout_credentials,
    now_unix_secs, require_sign_in, skyiphone_auth_dir, LogoutOutcome, OAuthConfig,
};
use skyiphone::cli::{
    validate_audio_sources, validate_run_args, Cli, Command, McpCommand, MicSource, SkillCommand,
};
use skyiphone::daemon::DaemonRegistry;
use skyiphone::doctor::{print_human_report, run_doctor, DoctorOptions};
use skyiphone::mcp::{serve_stdio, McpContext};
use skyiphone::mcp_install::{install_mcp, render_snippet, McpInstallOutcome};
use skyiphone::scrcpy::ScrcpyConfig;
use skyiphone::session::SessionRegistry;
use skyiphone::skill::{install_skill, print_install_entries, SKILL_MD};
use skyiphone::skydive::run_nav_action;
use skyiphone::up::{run_foreground_sessions, run_up};
use skyiphone::wireless::{connect_target, pair_and_optionally_connect};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "skyiphone=info,webrtc=error,webrtc_ice=error,webrtc_sctp=error,webrtc_srtp=error,\
             webrtc_dtls=error,webrtc_mdns=error,webrtc_data=error,rtp=error,rtcp=error,\
             srtp=error,dtls=error,ice=error,stun=error,turn=error,interceptor=error,warn",
        )
    });
    // MCP stdio and machine-readable --json/--print outputs must keep stdout free of log lines.
    let machine_stdout = std::env::args().any(|a| a == "mcp" || a == "--json" || a == "--print");
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact();
    if machine_stdout {
        subscriber.with_writer(std::io::stderr).init();
    } else {
        subscriber.init();
    }

    let cli = Cli::parse();
    match dispatch(cli).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(cli: Cli) -> anyhow::Result<ExitCode> {
    let auth_file = match cli.auth_file {
        Some(p) => p,
        None => default_auth_file()?,
    };
    match cli.command {
        Command::Login(args) => {
            let now = now_unix_secs();
            if args.status {
                let status = inspect_status(&auth_file, now);
                let codex = existing_codex_auth_file();
                println!(
                    "{}",
                    format_status(&auth_file, &status, now, codex.as_deref())
                );
                return Ok(if status.is_active() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                });
            }
            if let Some(src) = args.import_codex {
                let explicit = (!src.as_os_str().is_empty() && src.as_os_str() != "-")
                    .then_some(src.as_path());
                let src_display = explicit
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(default_codex_auth_file);
                let creds = import_codex(explicit, &auth_file).await?;
                println!(
                    "{}",
                    format_login_success(
                        &auth_file,
                        &creds,
                        now_unix_secs(),
                        &format!("Imported Codex credentials from {}.", src_display.display()),
                    )
                );
                return Ok(ExitCode::SUCCESS);
            }
            if !args.force {
                let status = inspect_status(&auth_file, now);
                if status.is_fresh() {
                    let codex = existing_codex_auth_file();
                    println!(
                        "{}",
                        format_status(&auth_file, &status, now, codex.as_deref())
                    );
                    println!(
                        "\nAlready signed in. Pass `--force` to sign in again (or run `skyiphone logout` first)."
                    );
                    return Ok(ExitCode::SUCCESS);
                }
            }
            let cfg = OAuthConfig {
                authorize_url: args.authorize_url,
                token_url: args.token_url,
                callback_port: args.callback_port,
            };
            let creds = if args.manual {
                login_manual(&auth_file, &cfg).await?
            } else {
                login_browser(&auth_file, &cfg).await?
            };
            println!(
                "{}",
                format_login_success(
                    &auth_file,
                    &creds,
                    now_unix_secs(),
                    "Signed in to skyiphone."
                )
            );
        }
        Command::Logout => {
            let skyiphone_dir = skyiphone_auth_dir()?;
            match logout_credentials(&auth_file, &skyiphone_dir)? {
                LogoutOutcome::Removed(path) => {
                    println!("Signed out. Removed {}.", path.display());
                }
                LogoutOutcome::NotLoggedIn(path) => {
                    println!("Not signed in (no credentials at {}).", path.display());
                }
                LogoutOutcome::RefusedExternal(path) => {
                    anyhow::bail!(
                        "Refusing to delete external auth file {}. `skyiphone logout` only removes files inside {}; delete it manually if you no longer need it.",
                        path.display(),
                        skyiphone_dir.display()
                    );
                }
            }
        }
        Command::Mcp(args) => {
            if let Some(McpCommand::Install(install)) = args.command {
                if install.print {
                    print!("{}", render_snippet(install.agent));
                    return Ok(ExitCode::SUCCESS);
                }
                let home = std::env::home_dir().context("could not determine home directory")?;
                let res = install_mcp(install.agent, &home, install.dir.as_deref())?;
                match res.outcome {
                    McpInstallOutcome::Installed => {
                        println!("Installed skyiphone MCP config: {}", res.target.display());
                    }
                    McpInstallOutcome::Updated => {
                        println!("Updated skyiphone MCP config: {}", res.target.display());
                        if let Some(bak) = res.backup {
                            println!("Backup saved to: {}", bak.display());
                        }
                    }
                    McpInstallOutcome::SkippedExists => {
                        println!(
                            "skyiphone MCP server already configured in {} (skipped).",
                            res.target.display()
                        );
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            validate_audio_sources(args.mic, args.phone_audio).map_err(anyhow::Error::msg)?;
            if let Err(err) = require_sign_in(&auth_file) {
                eprintln!("{err:#}");
                return Ok(ExitCode::SUCCESS);
            }
            let adb = Adb::discover(cli.adb.as_deref())?;
            let ctx = McpContext {
                adb,
                registry: SessionRegistry::new(),
                auth_file,
                sd_url: cli.sd_url,
                default_scrcpy: ScrcpyConfig {
                    phone_audio: args.phone_audio,
                    phone_mic: args.mic == MicSource::Phone,
                    ..Default::default()
                },
                default_uiautomator: args.uiautomator,
                default_mic: args.mic,
            };
            serve_stdio(ctx).await?;
        }
        Command::Open(args) => {
            #[cfg(feature = "ios")]
            if let Some(want) = args.device.as_deref() {
                let ios_devices = skyiphone::ios::discover_all_devices().await;
                if let Some(dev) = ios_devices.into_iter().find(|d| d.udid == want) {
                    let adapter = skyiphone::ios::IosAdapter::for_device(
                        dev,
                        std::sync::Arc::new(skyiphone::ios::CliIosTransport::from_env()),
                    );
                    let msg =
                        skyiphone::adapter::DeviceAdapter::launch_app(&adapter, &args.app).await?;
                    println!("{msg}");
                    return Ok(ExitCode::SUCCESS);
                }
            }
            let adb = Adb::discover(cli.adb.as_deref())?;
            let serial = adb.select_serial(args.device.as_deref()).await?;
            let msg = skyiphone::apps::launch_app(&adb, &serial, &args.app).await?;
            println!("{msg}");
        }
        Command::Pair(args) => {
            let adb = Adb::discover(cli.adb.as_deref())?;
            pair_and_optionally_connect(&adb, &args.endpoint, args.code, args.connect.as_deref())
                .await?;
        }
        Command::Connect(args) => {
            let adb = Adb::discover(cli.adb.as_deref())?;
            connect_target(&adb, &args.target).await?;
        }
        Command::Nav(args) => {
            let adb = Adb::discover(cli.adb.as_deref())?;
            let serial = adb.select_serial(args.device.as_deref()).await?;
            run_nav_action(&adb, &serial, args.display, args.action, args.gesture).await?;
        }
        Command::Devices(args) => {
            let want_android = !matches!(args.platform, skyiphone::cli::DevicePlatform::Ios);
            let want_ios = !matches!(args.platform, skyiphone::cli::DevicePlatform::Android);
            let mut devices = Vec::new();
            let mut displays_json = Vec::new();
            let mut adb_error = None;
            if want_android {
                match Adb::discover(cli.adb.as_deref()) {
                    Ok(adb) => match adb.list_devices(args.max_long_edge).await {
                        Ok(list) => {
                            if args.displays {
                                for d in &list {
                                    let displays = adb.list_displays(&d.serial).await?;
                                    displays_json.push(json!({
                                        "serial": d.serial,
                                        "displays": displays,
                                    }));
                                }
                            }
                            devices = list;
                        }
                        Err(e) => adb_error = Some(e),
                    },
                    Err(e) => adb_error = Some(e),
                }
            }

            #[cfg(feature = "ios")]
            let ios_devices = if want_ios {
                skyiphone::ios::discover_all_devices().await
            } else {
                Vec::new()
            };
            #[cfg(not(feature = "ios"))]
            let ios_devices: Vec<()> = if want_ios {
                let _ = args.max_long_edge;
                Vec::new()
            } else {
                Vec::new()
            };

            if args.json {
                let mut out = Vec::new();
                if args.displays {
                    out.extend(displays_json);
                } else {
                    for d in &devices {
                        out.push(serde_json::to_value(d)?);
                    }
                }
                #[cfg(feature = "ios")]
                for d in &ios_devices {
                    let (sw, sh) = d.stream_size(args.max_long_edge);
                    let (pt_w, pt_h) = d.screen_geometry().oriented_points();
                    out.push(json!({
                        "serial": d.udid,
                        "platform": "ios",
                        "brand": "Apple",
                        "name": d.name,
                        "model": d.model,
                        "ios_version": d.ios_version,
                        "connection": d.connection,
                        "is_simulator": d.is_simulator,
                        "pairing_state": d.pairing_state,
                        "physical_width": d.width,
                        "physical_height": d.height,
                        "points_width": pt_w,
                        "points_height": pt_h,
                        "scale": d.scale,
                        "stream_width": sw,
                        "stream_height": sh,
                    }));
                }
                #[cfg(not(feature = "ios"))]
                let _ = &ios_devices;
                println!("{}", serde_json::to_string_pretty(&out)?);
                return Ok(ExitCode::SUCCESS);
            }

            if devices.is_empty() && ios_devices.is_empty() {
                if let Some(e) = adb_error {
                    if !want_ios {
                        return Err(e);
                    }
                    #[cfg(not(feature = "ios"))]
                    return Err(e);
                }
                if want_android {
                    println!(
                        "No online Android devices found. Connect a device and check `adb devices -l`."
                    );
                    println!("{}", emulator_hint_text());
                }
                if want_ios {
                    println!(
                        "No booted iOS simulators or paired physical iPhones found. \
                         Boot one with `xcrun simctl boot <udid>` or pair an iPhone in Xcode."
                    );
                }
                return Ok(ExitCode::SUCCESS);
            }

            for (idx, d) in devices.iter().enumerate() {
                let phys = d
                    .size
                    .physical
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_else(|| "unknown".into());
                let over = d
                    .size
                    .override_size
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_else(|| "none".into());
                let dpi = d
                    .density
                    .effective()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "unknown".into());
                println!(
                    "{}  {} {} (Android {})",
                    d.serial, d.brand, d.model, d.android_version
                );
                println!(
                    "  physical={}  override={}  dpi={}  stream={}x{}",
                    phys, over, dpi, d.stream_width, d.stream_height
                );
                if args.displays {
                    if let Some(entry) = displays_json.get(idx) {
                        if let Some(arr) = entry["displays"].as_array() {
                            for disp in arr {
                                println!(
                                    "  display id={} \"{}\" {}x{} dpi={} state={} default={} physical={}",
                                    disp["id"].as_u64().unwrap_or(0),
                                    disp["name"].as_str().unwrap_or(""),
                                    disp["width"].as_u64().unwrap_or(0),
                                    disp["height"].as_u64().unwrap_or(0),
                                    disp["density"].as_u64().unwrap_or(0),
                                    disp["state"].as_str().unwrap_or("UNKNOWN"),
                                    disp["is_default"].as_bool().unwrap_or(false),
                                    disp["physical_id"].as_str().unwrap_or("-"),
                                );
                            }
                        }
                    }
                }
            }
            #[cfg(feature = "ios")]
            for d in &ios_devices {
                let (sw, sh) = d.stream_size(args.max_long_edge);
                let (pt_w, pt_h) = d.screen_geometry().oriented_points();
                println!(
                    "{}  Apple {} \"{}\" (iOS {}) [{}]",
                    d.udid, d.model, d.name, d.ios_version, d.connection
                );
                println!(
                    "  physical={}x{}  points={}x{}  scale={}x  stream={}x{}  pairing={}",
                    d.width,
                    d.height,
                    pt_w,
                    pt_h,
                    d.scale,
                    sw,
                    sh,
                    d.pairing_state.as_deref().unwrap_or("unknown")
                );
            }
        }
        Command::Run(args) => {
            validate_run_args(&args).map_err(anyhow::Error::msg)?;
            if !args.dry_run {
                require_sign_in(&auth_file)?;
            }
            #[cfg(feature = "ios")]
            {
                if args.ios {
                    run_ios_cli(args, auth_file, &cli.sd_url, None).await?;
                    return Ok(ExitCode::SUCCESS);
                }
                let requested = args.device.as_ref().and_then(|l| l.first());
                if let Some(want) = requested {
                    let ios_devices = skyiphone::ios::discover_all_devices().await;
                    if ios_devices.iter().any(|d| d.udid == *want) {
                        run_ios_cli(args, auth_file, &cli.sd_url, Some(ios_devices)).await?;
                        return Ok(ExitCode::SUCCESS);
                    }
                } else if Adb::discover(cli.adb.as_deref()).is_err() {
                    let ios_devices = skyiphone::ios::discover_all_devices().await;
                    if !ios_devices.is_empty() {
                        run_ios_cli(args, auth_file, &cli.sd_url, Some(ios_devices)).await?;
                        return Ok(ExitCode::SUCCESS);
                    }
                }
            }
            #[cfg(not(feature = "ios"))]
            if args.ios {
                anyhow::bail!("iOS support requires building skyiphone with `--features ios`");
            }
            let adb = Adb::discover(cli.adb.as_deref())?;
            run_foreground_sessions(adb, &args, auth_file, cli.sd_url).await?;
        }
        Command::Serve(args) => {
            validate_audio_sources(args.mic, args.phone_audio).map_err(anyhow::Error::msg)?;
            require_sign_in(&auth_file)?;
            let adb = Adb::discover(cli.adb.as_deref())?;
            skyiphone::serve::serve(adb, args, auth_file, cli.sd_url).await?;
        }
        Command::Doctor(args) => {
            let opts =
                DoctorOptions::from_env(auth_file, cli.adb, args.device, args.prefetch, args.fix)?;
            let report = run_doctor(&opts).await;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_human_report(&report);
            }
            return Ok(if report.has_failures() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            });
        }
        Command::Up(args) => {
            run_up(&args, &auth_file, cli.adb.as_deref(), &cli.sd_url).await?;
        }
        Command::Status(args) => {
            let reg = DaemonRegistry::default_dir()?;
            let sessions = reg.list(args.device.as_deref());
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "sessions": sessions }))?
                );
                return Ok(ExitCode::SUCCESS);
            }
            if sessions.is_empty() {
                println!("No background skyiphone sessions running.");
                return Ok(ExitCode::SUCCESS);
            }
            for s in sessions {
                let state = if s.running { "running" } else { "exited" };
                let mode = if s.voice {
                    format!("voice mic={}", s.mic)
                } else if s.text.is_some() {
                    "text".to_owned()
                } else {
                    "idle".to_owned()
                };
                println!("{}  pid={}  {}  mode={}", s.serial, s.pid, state, mode);
                println!("  log: {}", s.log_path.display());
                if let Some(tail) = s.log_tail.as_deref().filter(|t| !t.is_empty()) {
                    for line in tail
                        .lines()
                        .rev()
                        .take(2)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                    {
                        println!("  | {line}");
                    }
                }
            }
        }
        Command::Stop(args) => {
            let reg = DaemonRegistry::default_dir()?;
            let report = reg.stop(args.device.as_deref(), args.all);
            if args.device.is_some()
                && report.stopped.is_empty()
                && report.stale_cleaned.is_empty()
                && report.still_running.is_empty()
            {
                bail!(
                    "no background skyiphone session found for device '{}'",
                    args.device.as_deref().unwrap_or_default()
                );
            }
            for serial in &report.stopped {
                println!("Stopped background session for {serial}");
            }
            for serial in &report.stale_cleaned {
                println!("Cleaned up stale pid file for {serial} (process already exited)");
            }
            for serial in &report.still_running {
                eprintln!("Session for {serial} is still shutting down; check `skyiphone status`");
            }
            if report.stopped.is_empty()
                && report.stale_cleaned.is_empty()
                && report.still_running.is_empty()
            {
                println!("No background skyiphone sessions to stop.");
            }
        }
        Command::Skill(args) => match args.command {
            SkillCommand::Install(install) => {
                if install.print {
                    print!("{SKILL_MD}");
                    return Ok(ExitCode::SUCCESS);
                }
                let home = std::env::home_dir().context("could not determine home directory")?;
                let entries =
                    install_skill(install.agent, &home, install.dir.as_deref(), install.force)?;
                print_install_entries(&entries);
            }
        },
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(feature = "ios")]
async fn run_ios_cli(
    args: skyiphone::cli::RunArgs,
    auth_file: std::path::PathBuf,
    sd_url: &str,
    pre_discovered: Option<Vec<skyiphone::ios::IosDevice>>,
) -> anyhow::Result<()> {
    use skyiphone::ios::session::{dry_run_ios, run_ios_session, IosSessionOptions};

    if args.mic == MicSource::Phone {
        anyhow::bail!(skyiphone::cli::IOS_PHONE_MIC_ERROR);
    }
    let devices = match pre_discovered {
        Some(list) => list,
        None => skyiphone::ios::discover_all_devices().await,
    };
    if devices.is_empty() {
        anyhow::bail!(
            "no booted iOS simulators or paired physical iPhones found \
             (`xcrun simctl boot <udid>` or pair in Xcode Devices and Simulators)"
        );
    }
    let requested: Vec<String> = match &args.device {
        Some(list) if !list.is_empty() => list.clone(),
        _ if devices.len() == 1 => vec![devices[0].udid.clone()],
        _ => anyhow::bail!(
            "multiple iOS devices online: {}. Pass `--device <udid>` to choose one.",
            devices
                .iter()
                .map(|d| d.udid.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let wda_url = args
        .wda_url
        .unwrap_or_else(skyiphone::ios::discovery::default_wda_url);
    let has_text = args.text.is_some();
    let tasks = requested.into_iter().map(|udid| {
        let dev = devices
            .iter()
            .find(|d| d.udid == udid)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("iOS device '{udid}' is not online"));
        let dev = dev?;
        let opts = IosSessionOptions {
            udid: dev.udid,
            is_simulator: dev.is_simulator,
            device_name: format!("{} ({})", dev.name, dev.model),
            wda_url: wda_url.clone(),
            mjpeg_url: None,
            max_long_edge: args.max_long_edge,
            fps: args.fps.unwrap_or(15),
            bitrate: args.bitrate.unwrap_or(2_000_000),
            platform: args.platform.clone(),
            reasoning: args.reasoning.as_str().to_owned(),
            speed: args.speed,
            model: args.model.clone(),
            text: args.text.clone(),
            voice: args.voice || (!has_text && !args.once && !args.dry_run),
            interactive_stdin: !args.once && !args.dry_run,
            sd_url: sd_url.to_owned(),
            auth_file: auth_file.clone(),
            action_log: None,
            once: args.once,
            max_duration: args.max_duration,
            instruction_rx: None,
            stop_rx: None,
            voice_rx: None,
            observer: None,
        };
        Ok::<_, anyhow::Error>(opts)
    });
    let opts_list: Vec<IosSessionOptions> = tasks.collect::<anyhow::Result<_>>()?;
    if args.dry_run {
        let results = join_all(opts_list.iter().map(|o| dry_run_ios(o, args.dry_run_secs))).await;
        for res in results {
            println!("{}", serde_json::to_string(&res?)?);
        }
        return Ok(());
    }
    let summaries = join_all(opts_list.into_iter().map(run_ios_session)).await;
    for summary in summaries {
        let s = summary?;
        println!(
            "iOS session ended ({}): {} frames, {} actions, source={}, avg_capture={:.1}ms, avg_encode={:.1}ms.",
            s.base.stop_reason,
            s.base.frames_received,
            s.base.actions_executed,
            s.metrics.source,
            s.metrics.avg_capture_ms(),
            s.metrics.avg_encode_ms()
        );
    }
    Ok(())
}
