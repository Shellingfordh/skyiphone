use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value};

use crate::adapt::{ScreenState, Wakefulness};
use crate::adb::{Adb, DeviceInfo};
use crate::auth::{
    default_codex_auth_file, is_paid_plan, load_credentials, now_unix_secs, AuthCredentials,
};
use crate::daemon::DaemonRegistry;
use crate::scrcpy::{
    cached_server_path_for_home, ensure_server_binary, server_binary_path, verify_server_at,
    SCRCPY_VERSION,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub id: &'static str,
    pub status: CheckStatus,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

impl DoctorCheck {
    fn new(id: &'static str, status: CheckStatus, message: impl Into<String>) -> Self {
        Self {
            id,
            status,
            message: message.into(),
            detail: None,
            fix: None,
        }
    }

    fn detail(mut self, detail: Value) -> Self {
        self.detail = Some(detail);
        self
    }

    fn fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DoctorSummary {
    pub ok: usize,
    pub warn: usize,
    pub fail: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub version: String,
    pub features: Vec<String>,
    pub summary: DoctorSummary,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn from_checks(checks: Vec<DoctorCheck>) -> Self {
        let mut summary = DoctorSummary::default();
        for c in &checks {
            match c.status {
                CheckStatus::Ok => summary.ok += 1,
                CheckStatus::Warn => summary.warn += 1,
                CheckStatus::Fail => summary.fail += 1,
            }
        }
        Self {
            ok: summary.fail == 0,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            features: build_features(),
            summary,
            checks,
        }
    }

    pub fn has_failures(&self) -> bool {
        !self.ok
    }
}

#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub auth_file: PathBuf,
    pub codex_auth_file: PathBuf,
    pub scrcpy_server_path: PathBuf,
    pub allow_download: bool,
    pub adb_override: Option<PathBuf>,
    pub device: Option<String>,
    pub prefetch: bool,
    pub fix: bool,
    pub run_dir: PathBuf,
    pub probe_emulators: bool,
    pub remote: bool,
    pub proxy: Option<String>,
}

impl DoctorOptions {
    pub fn from_env(
        auth_file: PathBuf,
        adb_override: Option<PathBuf>,
        device: Option<String>,
        prefetch: bool,
        fix: bool,
    ) -> Result<Self> {
        Ok(Self {
            auth_file,
            codex_auth_file: default_codex_auth_file(),
            scrcpy_server_path: server_binary_path()?,
            allow_download: true,
            adb_override,
            device,
            prefetch,
            fix,
            run_dir: crate::daemon::default_run_dir()?,
            probe_emulators: true,
            remote: is_remote_session(),
            proxy: crate::http::proxy_from_env(),
        })
    }

    pub fn isolated_for_home(home: &Path) -> Self {
        Self {
            auth_file: home.join(".skyiphone").join("auth.json"),
            codex_auth_file: default_codex_auth_for(home),
            scrcpy_server_path: cached_server_path_for_home(home),
            allow_download: false,
            adb_override: None,
            device: None,
            prefetch: false,
            fix: false,
            run_dir: home.join(".skyiphone").join("run"),
            probe_emulators: false,
            remote: false,
            proxy: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardEntry {
    pub serial: String,
    pub local: String,
    pub remote: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmulatorHit {
    pub preset: &'static str,
    pub endpoint: String,
}

pub fn build_features() -> Vec<String> {
    let mut out = Vec::new();
    if cfg!(feature = "ios") {
        out.push("ios".to_owned());
    }
    out
}

pub fn is_remote_session() -> bool {
    let ssh = env::var_os("SSH_CONNECTION").is_some()
        || env::var_os("SSH_TTY").is_some()
        || env::var_os("SSH_CLIENT").is_some();
    #[cfg(target_os = "linux")]
    {
        ssh || (env::var_os("DISPLAY").is_none() && env::var_os("WAYLAND_DISPLAY").is_none())
    }
    #[cfg(not(target_os = "linux"))]
    {
        ssh
    }
}

pub fn login_fix_command(codex_available: bool, remote: bool) -> String {
    if codex_available {
        "skyiphone login --import-codex".to_owned()
    } else if remote {
        "skyiphone login --manual".to_owned()
    } else {
        "skyiphone login".to_owned()
    }
}

pub fn adb_install_command() -> &'static str {
    if cfg!(target_os = "macos") {
        "brew install android-platform-tools"
    } else if cfg!(target_os = "windows") {
        "winget install Google.PlatformTools"
    } else {
        "sudo apt-get install adb"
    }
}

pub fn sanitize_proxy_url(raw: &str) -> String {
    if let Some((scheme, rest)) = raw.split_once("://") {
        if let Some((_, host)) = rest.rsplit_once('@') {
            return format!("{scheme}://[redacted]@{host}");
        }
    }
    raw.to_owned()
}

pub fn binary_check() -> DoctorCheck {
    let features = build_features();
    let feat_label = if features.is_empty() {
        "none".to_owned()
    } else {
        features.join(",")
    };
    DoctorCheck::new(
        "binary",
        CheckStatus::Ok,
        format!(
            "skyiphone {} (features: {feat_label})",
            env!("CARGO_PKG_VERSION")
        ),
    )
    .detail(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "features": features,
        "ios_enabled": cfg!(feature = "ios"),
    }))
}

pub fn classify_auth_check(
    creds: std::result::Result<AuthCredentials, String>,
    codex_available: bool,
    remote: bool,
    now_unix: i64,
) -> DoctorCheck {
    let fix = login_fix_command(codex_available, remote);
    let creds = match creds {
        Ok(c) => c,
        Err(reason) => {
            let hint = if codex_available {
                "Codex credentials detected; import them non-interactively."
            } else if remote {
                "Remote/headless session detected; use --manual to paste the OAuth callback."
            } else {
                "Sign in with ChatGPT via browser OAuth, or pass --import-codex."
            };
            return DoctorCheck::new(
                "auth",
                CheckStatus::Fail,
                format!("not signed in ({reason}). {hint}"),
            )
            .fix(fix)
            .detail(json!({
                "logged_in": false,
                "codex_auth_detected": codex_available,
                "remote": remote,
            }));
        }
    };

    let expired = creds.is_expired(now_unix);
    let plan_norm = creds
        .plan_type
        .as_deref()
        .map(|p| p.trim().to_ascii_lowercase());
    let plan_label = creds.plan_type.as_deref().unwrap_or("unknown");
    let detail = json!({
        "logged_in": true,
        "account_id": creds.account_id,
        "plan_type": creds.plan_type,
        "expired": expired,
        "has_refresh_token": creds.refresh_token.is_some(),
    });

    if expired && creds.refresh_token.is_none() {
        return DoctorCheck::new(
            "auth",
            CheckStatus::Fail,
            format!(
                "credentials for {} expired and no refresh_token is stored; sign in again",
                creds.account_id
            ),
        )
        .detail(detail)
        .fix(fix);
    }
    if expired {
        return DoctorCheck::new(
            "auth",
            CheckStatus::Warn,
            format!(
                "signed in as {} (plan: {plan_label}); access token expired or near expiry and will auto-refresh on next run",
                creds.account_id
            ),
        )
        .detail(detail)
        .fix(fix);
    }
    if is_paid_plan(plan_norm.as_deref()) {
        DoctorCheck::new(
            "auth",
            CheckStatus::Ok,
            format!("signed in as {} (plan: {plan_label})", creds.account_id),
        )
        .detail(detail)
    } else if plan_norm.is_some() {
        DoctorCheck::new(
            "auth",
            CheckStatus::Warn,
            format!(
                "signed in as {} (plan: {plan_label}); live Skydive control requires an active paid ChatGPT subscription (Plus, Pro, or ProMax)",
                creds.account_id
            ),
        )
        .detail(detail)
    } else {
        DoctorCheck::new(
            "auth",
            CheckStatus::Warn,
            format!(
                "signed in as {} (plan: unknown); live Skydive control requires an active paid ChatGPT subscription (Plus, Pro, or ProMax)",
                creds.account_id
            ),
        )
        .detail(detail)
    }
}

pub fn classify_network_check(proxy: Option<&str>, is_macos: bool) -> DoctorCheck {
    match proxy.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => DoctorCheck::new(
            "network",
            CheckStatus::Ok,
            format!("HTTPS proxy configured ({})", sanitize_proxy_url(p)),
        )
        .detail(json!({
            "proxy_configured": true,
            "proxy": sanitize_proxy_url(p),
        })),
        None if is_macos => DoctorCheck::new(
            "network",
            CheckStatus::Warn,
            "No HTTPS_PROXY/HTTP_PROXY set. Direct connections on macOS can hit IPv6 TLS resets \
             against chatgpt.com; configure a local proxy if handshake or GitHub downloads fail.",
        )
        .fix("export HTTPS_PROXY=http://127.0.0.1:7890")
        .detail(json!({
            "proxy_configured": false,
            "ipv6_tls_reset_risk": true,
        })),
        None => DoctorCheck::new(
            "network",
            CheckStatus::Ok,
            "No HTTPS_PROXY/HTTP_PROXY set (direct connection)",
        )
        .detail(json!({
            "proxy_configured": false,
            "ipv6_tls_reset_risk": false,
        })),
    }
}

pub fn classify_scrcpy_check(
    res: std::result::Result<(PathBuf, u64), String>,
    prefetched: bool,
) -> DoctorCheck {
    match res {
        Ok((path, len)) => {
            let verb = if prefetched {
                "downloaded and verified"
            } else {
                "cached and verified"
            };
            DoctorCheck::new(
                "scrcpy_server",
                CheckStatus::Ok,
                format!(
                    "scrcpy-server v{SCRCPY_VERSION} {verb} at {} ({len} bytes)",
                    path.display()
                ),
            )
            .detail(json!({
                "path": path,
                "bytes": len,
                "sha256": crate::scrcpy::SCRCPY_SERVER_SHA256,
            }))
        }
        Err(err) if prefetched => DoctorCheck::new(
            "scrcpy_server",
            CheckStatus::Fail,
            format!("scrcpy-server v{SCRCPY_VERSION} prefetch failed: {err}"),
        )
        .fix("skyiphone doctor --prefetch"),
        Err(_) => DoctorCheck::new(
            "scrcpy_server",
            CheckStatus::Warn,
            format!(
                "scrcpy-server v{SCRCPY_VERSION} is not cached yet (or SHA-256 mismatch). \
                 The first `skyiphone run` downloads it automatically, or prefetch it now."
            ),
        )
        .fix("skyiphone doctor --prefetch"),
    }
}

pub fn parse_forward_list(output: &str) -> Vec<ForwardEntry> {
    output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let serial = cols.next()?.to_owned();
            let local = cols.next()?.to_owned();
            let remote = cols.next()?.to_owned();
            Some(ForwardEntry {
                serial,
                local,
                remote,
            })
        })
        .collect()
}

pub fn parse_non_ready_devices(output: &str) -> Vec<(String, String)> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("List of devices"))
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let serial = cols.next()?;
            let state = cols.next()?;
            (state != "device").then(|| (serial.to_owned(), state.to_owned()))
        })
        .collect()
}

pub fn scrcpy_forward_entries(entries: &[ForwardEntry]) -> Vec<ForwardEntry> {
    entries
        .iter()
        .filter(|e| e.remote.starts_with("localabstract:scrcpy_"))
        .cloned()
        .collect()
}

pub async fn probe_emulator_ports() -> Vec<EmulatorHit> {
    const CANDIDATES: &[(&str, u16)] = &[
        ("mumu", 16384),
        ("mumu", 7555),
        ("ldplayer", 5555),
        ("ldplayer", 5557),
        ("nox", 62001),
        ("nox", 62025),
    ];
    let tasks = CANDIDATES.iter().map(|(preset, port)| async move {
        let addr = format!("127.0.0.1:{port}");
        let reachable = tokio::time::timeout(
            Duration::from_millis(80),
            tokio::net::TcpStream::connect(&addr),
        )
        .await
        .is_ok_and(|r| r.is_ok());
        reachable.then_some(EmulatorHit {
            preset,
            endpoint: addr,
        })
    });
    futures_util::future::join_all(tasks)
        .await
        .into_iter()
        .flatten()
        .collect()
}

pub fn classify_devices_check(
    devices: &[DeviceInfo],
    non_ready: &[(String, String)],
    requested: Option<&str>,
    emulator_hits: &[EmulatorHit],
) -> (DoctorCheck, Option<String>) {
    let detail = json!({
        "online": devices,
        "non_ready": non_ready,
        "emulator_ports": emulator_hits.iter().map(|h| h.endpoint.clone()).collect::<Vec<_>>(),
    });
    if let Some(want) = requested {
        if let Some(d) = devices.iter().find(|d| d.serial == want) {
            return (
                DoctorCheck::new(
                    "devices",
                    CheckStatus::Ok,
                    format!(
                        "target device {} online ({} {}, {}x{})",
                        d.serial, d.brand, d.model, d.stream_width, d.stream_height
                    ),
                )
                .detail(detail),
                Some(d.serial.clone()),
            );
        }
        let fix = if want.contains(':') {
            format!("skyiphone connect {want}")
        } else {
            "adb devices -l".to_owned()
        };
        return (
            DoctorCheck::new(
                "devices",
                CheckStatus::Fail,
                format!(
                    "requested device '{want}' is not online (online devices: {})",
                    if devices.is_empty() {
                        "none".to_owned()
                    } else {
                        devices
                            .iter()
                            .map(|d| d.serial.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                ),
            )
            .detail(detail)
            .fix(fix),
            None,
        );
    }

    match devices.len() {
        0 => {
            if let Some((serial, state)) = non_ready.first() {
                let msg = if state == "unauthorized" {
                    format!("device {serial} is unauthorized; accept the 'Allow USB debugging' prompt on the phone")
                } else {
                    format!("device {serial} is in state '{state}'; reconnect USB or run `adb reconnect`")
                };
                return (
                    DoctorCheck::new("devices", CheckStatus::Fail, msg)
                        .detail(detail)
                        .fix("adb reconnect"),
                    None,
                );
            }
            if let Some(hit) = emulator_hits.first() {
                return (
                    DoctorCheck::new(
                        "devices",
                        CheckStatus::Fail,
                        format!(
                            "no online Android devices, but an emulator ADB port is reachable at {}. \
                             Connect to it, or plug in a phone with USB debugging enabled (Android 11+: `skyiphone pair <ip:pair_port> --connect <ip:port>`).",
                            hit.endpoint
                        ),
                    )
                    .detail(detail)
                    .fix(format!("skyiphone connect {}", hit.preset)),
                    None,
                );
            }
            (
                DoctorCheck::new(
                    "devices",
                    CheckStatus::Fail,
                    "no online Android devices. Enable Developer Options > USB debugging and plug in via USB, \
                     pair wirelessly (Android 11+), or start an emulator (mumu/ldplayer/nox/bluestacks).",
                )
                .detail(detail)
                .fix("skyiphone pair <ip:pair_port> --connect <ip:port>"),
                None,
            )
        }
        1 => {
            let d = &devices[0];
            (
                DoctorCheck::new(
                    "devices",
                    CheckStatus::Ok,
                    format!(
                        "1 device online: {} ({} {}, Android {}, stream {}x{})",
                        d.serial,
                        d.brand,
                        d.model,
                        d.android_version,
                        d.stream_width,
                        d.stream_height
                    ),
                )
                .detail(detail),
                Some(d.serial.clone()),
            )
        }
        _ => {
            let serials: Vec<&str> = devices.iter().map(|d| d.serial.as_str()).collect();
            let first = devices[0].serial.clone();
            (
                DoctorCheck::new(
                    "devices",
                    CheckStatus::Warn,
                    format!(
                        "{} devices online ({}); pass `--device <serial>` to select one explicitly",
                        devices.len(),
                        serials.join(", ")
                    ),
                )
                .detail(detail)
                .fix(format!("skyiphone up --device {first}")),
                Some(first),
            )
        }
    }
}

pub fn classify_device_state(
    serial: &str,
    screen: Option<ScreenState>,
    leftover_pids: &[String],
    leftover_forwards: &[ForwardEntry],
    active_daemon_pid: Option<u32>,
    attempted_fix: bool,
) -> DoctorCheck {
    if let Some(pid) = active_daemon_pid {
        return DoctorCheck::new(
            "device_state",
            CheckStatus::Ok,
            format!("device {serial} is managed by running background skyiphone session (pid {pid}); skipping residue check"),
        )
        .detail(json!({
            "serial": serial,
            "daemon_pid": pid,
            "screen_awake": screen.map(|s| s.is_awake()),
            "locked": screen.map(|s| s.locked),
        }));
    }
    let detail = json!({
        "serial": serial,
        "screen_awake": screen.map(|s| s.is_awake()),
        "wakefulness": screen.map(|s| format!("{:?}", s.wakefulness)),
        "locked": screen.map(|s| s.locked),
        "leftover_app_process_pids": leftover_pids,
        "leftover_forwards": leftover_forwards.iter().map(|f| format!("{} -> {}", f.local, f.remote)).collect::<Vec<_>>(),
        "fix_applied": attempted_fix,
    });
    if !leftover_pids.is_empty() || !leftover_forwards.is_empty() {
        return DoctorCheck::new(
            "device_state",
            CheckStatus::Warn,
            format!(
                "device {serial} has {} leftover scrcpy app_process pid(s) and {} stale local adb forward(s)",
                leftover_pids.len(),
                leftover_forwards.len()
            ),
        )
        .detail(detail)
        .fix(format!("skyiphone doctor --fix --device {serial}"));
    }
    if let Some(s) = screen {
        let asleep =
            !s.display_on || matches!(s.wakefulness, Wakefulness::Asleep | Wakefulness::Dozing);
        if asleep || s.locked {
            let state_desc = match (asleep, s.locked) {
                (true, true) => "screen off and locked",
                (true, false) => "screen off",
                (false, true) => "locked",
                (false, false) => unreachable!(),
            };
            return DoctorCheck::new(
                "device_state",
                CheckStatus::Warn,
                format!(
                    "device {serial} is {state_desc}; skyiphone wakes and swipes automatically (enter PIN/password manually if prompted)"
                ),
            )
            .detail(detail);
        }
    }
    DoctorCheck::new(
        "device_state",
        CheckStatus::Ok,
        format!("device {serial} ready (screen awake, no leftover scrcpy processes or forwards)"),
    )
    .detail(detail)
}

pub fn microphone_check() -> DoctorCheck {
    if cfg!(target_os = "macos") {
        DoctorCheck::new(
            "microphone",
            CheckStatus::Ok,
            "--voice --mic computer (default) requires Microphone permission for your terminal in System Settings > Privacy & Security > Microphone (or use --mic phone / --text)",
        )
    } else {
        DoctorCheck::new(
            "microphone",
            CheckStatus::Ok,
            "--voice --mic computer (default) requires microphone capture access (or use --mic phone / --text)",
        )
    }
}

pub fn phone_microphone_check() -> DoctorCheck {
    DoctorCheck::new(
        "phone_microphone",
        CheckStatus::Ok,
        "--mic phone (Android 11+, unlocked device): some ROMs (Xiaomi/Redmi/POCO/OPPO/vivo) also require \
         \"USB debugging (Security settings)\" (USB 调试（安全设置）) or disabling permission monitoring \
         in Developer Options so ADB shell can capture the phone microphone",
    )
}

async fn check_scrcpy_cache(opts: &DoctorOptions) -> DoctorCheck {
    match verify_server_at(&opts.scrcpy_server_path) {
        Ok(len) => classify_scrcpy_check(Ok((opts.scrcpy_server_path.clone(), len)), false),
        Err(e) if opts.prefetch && opts.allow_download => match ensure_server_binary().await {
            Ok(ok) => classify_scrcpy_check(Ok(ok), true),
            Err(dl) => classify_scrcpy_check(Err(format!("{dl:#}")), true),
        }
        .detail(json!({ "initial_error": e.to_string() })),
        Err(e) if opts.prefetch => {
            classify_scrcpy_check(Err(format!("download disabled: {}", e)), true)
        }
        Err(e) => classify_scrcpy_check(Err(e.to_string()), false),
    }
}

pub async fn cleanup_device_residue(adb: &Adb, serial: &str) -> (Vec<String>, Vec<ForwardEntry>) {
    let kill_script = "for p in $(pidof app_process app_process32 app_process64 2>/dev/null); do \
         grep -a -q 'com.genymobile.scrcpy.Server' /proc/$p/cmdline 2>/dev/null && kill $p 2>/dev/null; done; \
         sleep 0.1; \
         for p in $(pidof app_process app_process32 app_process64 2>/dev/null); do \
         grep -a -q 'com.genymobile.scrcpy.Server' /proc/$p/cmdline 2>/dev/null && kill -9 $p 2>/dev/null; done; true";
    let _ = adb.shell(serial, kill_script).await;
    if let Ok(out) = adb.output(&["-s", serial, "forward", "--list"]).await {
        for entry in scrcpy_forward_entries(&parse_forward_list(&out)) {
            let _ = adb
                .output(&["-s", serial, "forward", "--remove", &entry.local])
                .await;
        }
    }
    probe_device_residue(adb, serial).await
}

async fn probe_device_residue(adb: &Adb, serial: &str) -> (Vec<String>, Vec<ForwardEntry>) {
    let pids = adb
        .shell(
            serial,
            "pidof app_process app_process32 app_process64 2>/dev/null || true",
        )
        .await
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let forwards = adb
        .output(&["-s", serial, "forward", "--list"])
        .await
        .map(|out| scrcpy_forward_entries(&parse_forward_list(&out)))
        .unwrap_or_default();
    (pids, forwards)
}

pub async fn run_doctor(opts: &DoctorOptions) -> DoctorReport {
    let mut checks = Vec::with_capacity(8);
    checks.push(binary_check());

    let codex_available = opts.codex_auth_file.is_file();
    let creds = load_credentials(&opts.auth_file).map_err(|e| e.to_string());
    checks.push(classify_auth_check(
        creds,
        codex_available,
        opts.remote,
        now_unix_secs(),
    ));
    checks.push(classify_network_check(
        opts.proxy.as_deref(),
        cfg!(target_os = "macos"),
    ));

    let mut selected_serial = None;
    let mut adb_ready = None;
    match Adb::discover(opts.adb_override.as_deref()) {
        Err(_) => {
            let fix = adb_install_command();
            checks.push(
                DoctorCheck::new(
                    "adb",
                    CheckStatus::Fail,
                    "adb executable not found (checked --adb/SKYIPHONE_ADB_OVERRIDE, PATH, SKYIPHONE_ADB, and MuMu tools)",
                )
                .fix(fix),
            );
            checks.push(
                DoctorCheck::new(
                    "devices",
                    CheckStatus::Fail,
                    "cannot list devices without adb",
                )
                .fix(fix),
            );
        }
        Ok(adb) => {
            let path_label = adb.path().display().to_string();
            let start_res = adb.output(&["start-server"]).await;
            let devices_raw = match start_res {
                Ok(_) => adb
                    .output(&["devices", "-l"])
                    .await
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            match devices_raw {
                Err(err) => {
                    let fix = format!("{} kill-server && {} start-server", path_label, path_label);
                    checks.push(
                        DoctorCheck::new(
                            "adb",
                            CheckStatus::Fail,
                            format!("adb at {path_label} failed to start/query server: {err}"),
                        )
                        .detail(json!({ "path": adb.path() }))
                        .fix(&fix),
                    );
                    checks.push(
                        DoctorCheck::new("devices", CheckStatus::Fail, "adb server unavailable")
                            .fix(fix),
                    );
                }
                Ok(raw) => {
                    checks.push(
                        DoctorCheck::new(
                            "adb",
                            CheckStatus::Ok,
                            format!("adb ready ({path_label})"),
                        )
                        .detail(json!({ "path": adb.path() })),
                    );
                    let non_ready = parse_non_ready_devices(&raw);
                    let infos = adb.list_devices(1056).await.unwrap_or_default();
                    let hits = if infos.is_empty() && opts.probe_emulators {
                        probe_emulator_ports().await
                    } else {
                        Vec::new()
                    };
                    let (mut dev_check, chosen) =
                        classify_devices_check(&infos, &non_ready, opts.device.as_deref(), &hits);
                    let mut displays_map = serde_json::Map::new();
                    for d in &infos {
                        if let Ok(disps) = adb.list_displays(&d.serial).await {
                            displays_map.insert(
                                d.serial.clone(),
                                serde_json::to_value(disps).unwrap_or_default(),
                            );
                        }
                    }
                    if let Some(detail) = dev_check.detail.as_mut() {
                        detail["displays"] = Value::Object(displays_map);
                    }
                    checks.push(dev_check);
                    selected_serial = chosen;
                    adb_ready = Some(adb);
                }
            }
        }
    }

    checks.push(check_scrcpy_cache(opts).await);

    if let (Some(adb), Some(serial)) = (adb_ready.as_ref(), selected_serial.as_deref()) {
        let daemon = DaemonRegistry::new(opts.run_dir.clone());
        let active_pid = daemon.is_running(serial);
        let screen = adb.screen_state(serial).await.ok();
        let (pids, forwards) = if opts.fix && active_pid.is_none() {
            cleanup_device_residue(adb, serial).await
        } else {
            probe_device_residue(adb, serial).await
        };
        checks.push(classify_device_state(
            serial, screen, &pids, &forwards, active_pid, opts.fix,
        ));
    }

    checks.push(microphone_check());
    checks.push(phone_microphone_check());
    DoctorReport::from_checks(checks)
}

pub fn print_human_report(report: &DoctorReport) {
    println!(
        "skyiphone {} (features: {})",
        report.version,
        if report.features.is_empty() {
            "none".to_owned()
        } else {
            report.features.join(",")
        }
    );
    for check in &report.checks {
        let tag = match check.status {
            CheckStatus::Ok => "OK  ",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
        };
        println!("[{tag}] {}: {}", check.id, check.message);
        if let Some(fix) = &check.fix {
            println!("       fix: {fix}");
        }
    }
    println!(
        "Summary: {} ok, {} warn, {} fail",
        report.summary.ok, report.summary.warn, report.summary.fail
    );
}

pub fn default_codex_auth_for(home: &Path) -> PathBuf {
    home.join(".codex").join("auth.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::{WindowDensity, WindowSize};

    fn sample_creds(plan: Option<&str>, expires_at: i64, refresh: bool) -> AuthCredentials {
        AuthCredentials {
            access_token: "secret-access-token".into(),
            refresh_token: refresh.then(|| "secret-refresh-token".into()),
            account_id: "acct-123".into(),
            expires_at,
            plan_type: plan.map(str::to_owned),
            email: None,
        }
    }

    fn sample_device(serial: &str) -> DeviceInfo {
        DeviceInfo {
            serial: serial.into(),
            brand: "OPPO".into(),
            model: "PHY110".into(),
            android_version: "15".into(),
            size: WindowSize {
                physical: Some((1440, 3168)),
                override_size: None,
            },
            density: WindowDensity {
                physical: Some(640),
                override_density: None,
            },
            stream_width: 480,
            stream_height: 1056,
        }
    }

    #[test]
    fn auth_branches_cover_missing_codex_remote_plus_pro_and_expiry() {
        let missing = classify_auth_check(Err("missing".into()), false, false, 1000);
        assert_eq!(missing.status, CheckStatus::Fail);
        assert_eq!(missing.fix.as_deref(), Some("skyiphone login"));

        let codex = classify_auth_check(Err("missing".into()), true, false, 1000);
        assert_eq!(codex.status, CheckStatus::Fail);
        assert_eq!(codex.fix.as_deref(), Some("skyiphone login --import-codex"));

        let remote = classify_auth_check(Err("missing".into()), false, true, 1000);
        assert_eq!(remote.fix.as_deref(), Some("skyiphone login --manual"));

        let pro = classify_auth_check(
            Ok(sample_creds(Some("Pro"), 5000, true)),
            false,
            false,
            1000,
        );
        assert_eq!(pro.status, CheckStatus::Ok);

        let promax = classify_auth_check(
            Ok(sample_creds(Some("promax"), 5000, false)),
            false,
            false,
            1000,
        );
        assert_eq!(promax.status, CheckStatus::Ok);

        let plus = classify_auth_check(
            Ok(sample_creds(Some("plus"), 5000, true)),
            false,
            false,
            1000,
        );
        assert_eq!(plus.status, CheckStatus::Ok);
        assert!(!plus.message.contains("403"));

        let free = classify_auth_check(
            Ok(sample_creds(Some("free"), 5000, true)),
            false,
            false,
            1000,
        );
        assert_eq!(free.status, CheckStatus::Warn);
        assert!(free.message.contains("paid ChatGPT subscription"));

        let expired_refreshable =
            classify_auth_check(Ok(sample_creds(Some("pro"), 900, true)), false, false, 1000);
        assert_eq!(expired_refreshable.status, CheckStatus::Warn);

        let expired_dead =
            classify_auth_check(Ok(sample_creds(Some("pro"), 900, false)), true, false, 1000);
        assert_eq!(expired_dead.status, CheckStatus::Fail);
        assert_eq!(
            expired_dead.fix.as_deref(),
            Some("skyiphone login --import-codex")
        );

        let json = serde_json::to_string(&pro).unwrap();
        assert!(!json.contains("secret-access-token"));
        assert!(!json.contains("secret-refresh-token"));
    }

    #[test]
    fn network_and_scrcpy_branches_and_proxy_redaction() {
        let direct_mac = classify_network_check(None, true);
        assert_eq!(direct_mac.status, CheckStatus::Warn);
        assert!(direct_mac.fix.as_deref().unwrap().contains("HTTPS_PROXY="));

        let proxied = classify_network_check(Some("http://user:pass@127.0.0.1:7890"), true);
        assert_eq!(proxied.status, CheckStatus::Ok);
        assert!(!proxied.message.contains("user:pass"));
        assert!(proxied.message.contains("[redacted]@127.0.0.1:7890"));

        let missing = classify_scrcpy_check(Err("missing".into()), false);
        assert_eq!(missing.status, CheckStatus::Warn);
        assert_eq!(missing.fix.as_deref(), Some("skyiphone doctor --prefetch"));

        let dl_fail = classify_scrcpy_check(Err("HTTP 502".into()), true);
        assert_eq!(dl_fail.status, CheckStatus::Fail);

        let cached = classify_scrcpy_check(Ok((PathBuf::from("/tmp/scrcpy"), 12345)), false);
        assert_eq!(cached.status, CheckStatus::Ok);
    }

    #[test]
    fn device_branches_cover_empty_unauthorized_emulator_multi_and_target() {
        let unauth = vec![("usb-1".to_owned(), "unauthorized".to_owned())];
        let (c, sel) = classify_devices_check(&[], &unauth, None, &[]);
        assert_eq!(c.status, CheckStatus::Fail);
        assert!(c.message.contains("unauthorized"));
        assert!(sel.is_none());

        let hits = vec![EmulatorHit {
            preset: "mumu",
            endpoint: "127.0.0.1:16384".into(),
        }];
        let (c, _) = classify_devices_check(&[], &[], None, &hits);
        assert_eq!(c.status, CheckStatus::Fail);
        assert_eq!(c.fix.as_deref(), Some("skyiphone connect mumu"));

        let (c, _) = classify_devices_check(&[], &[], None, &[]);
        assert_eq!(c.status, CheckStatus::Fail);
        assert!(c.fix.as_deref().unwrap().contains("skyiphone pair"));

        let two = vec![sample_device("A"), sample_device("B")];
        let (c, sel) = classify_devices_check(&two, &[], None, &[]);
        assert_eq!(c.status, CheckStatus::Warn);
        assert!(c.message.contains("--device"));
        assert_eq!(sel.as_deref(), Some("A"));

        let (c, sel) = classify_devices_check(&two, &[], Some("B"), &[]);
        assert_eq!(c.status, CheckStatus::Ok);
        assert_eq!(sel.as_deref(), Some("B"));

        let (c, sel) = classify_devices_check(&two, &[], Some("127.0.0.1:5555"), &[]);
        assert_eq!(c.status, CheckStatus::Fail);
        assert_eq!(c.fix.as_deref(), Some("skyiphone connect 127.0.0.1:5555"));
        assert!(sel.is_none());
    }

    #[test]
    fn parses_forwards_and_classifies_device_residue_and_lock() {
        let parsed = parse_forward_list(
            "cd198c0 tcp:50123 localabstract:scrcpy_00000001\ncd198c0 tcp:50200 tcp:8080\n\n",
        );
        assert_eq!(parsed.len(), 2);
        let scrcpy = scrcpy_forward_entries(&parsed);
        assert_eq!(scrcpy.len(), 1);
        assert_eq!(scrcpy[0].local, "tcp:50123");

        let leftover =
            classify_device_state("cd198c0", None, &["1234".into()], &scrcpy, None, false);
        assert_eq!(leftover.status, CheckStatus::Warn);
        assert_eq!(
            leftover.fix.as_deref(),
            Some("skyiphone doctor --fix --device cd198c0")
        );

        let locked = classify_device_state(
            "cd198c0",
            Some(ScreenState {
                wakefulness: Wakefulness::Awake,
                display_on: true,
                locked: true,
            }),
            &[],
            &[],
            None,
            false,
        );
        assert_eq!(locked.status, CheckStatus::Warn);
        assert!(locked.message.contains("locked"));

        let managed =
            classify_device_state("cd198c0", None, &["1234".into()], &scrcpy, Some(99), false);
        assert_eq!(managed.status, CheckStatus::Ok);
        assert!(managed.message.contains("pid 99"));

        let clean = classify_device_state(
            "cd198c0",
            Some(ScreenState {
                wakefulness: Wakefulness::Awake,
                display_on: true,
                locked: false,
            }),
            &[],
            &[],
            None,
            true,
        );
        assert_eq!(clean.status, CheckStatus::Ok);

        let phone_mic = phone_microphone_check();
        assert_eq!(phone_mic.status, CheckStatus::Ok);
        assert!(phone_mic.message.contains("Android 11+"));
        assert!(phone_mic
            .message
            .contains("USB debugging (Security settings)"));
        assert!(phone_mic.message.contains("USB 调试（安全设置）"));
        assert!(!DoctorReport::from_checks(vec![phone_mic]).has_failures());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn doctor_json_end_to_end_with_temp_home_and_fake_adb() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let auth_file = home.join(".skyiphone").join("auth.json");
        crate::auth::save_credentials(
            &auth_file,
            &sample_creds(Some("plus"), now_unix_secs() + 3600, true),
        )
        .unwrap();

        let fake_adb = home.join("fake-adb");
        let script = r#"#!/bin/sh
case "$*" in
  *"start-server"*) exit 0 ;;
  *"devices -l"*) printf "List of devices attached\ncd198c0 device product:PHY110 model:PHY110\n" ;;
  *"__BRAND__"*) printf "__BRAND__\nOPPO\n__MODEL__\nPHY110\n__ANDROID__\n15\n__SIZE__\nPhysical size: 1440x3168\n__DENSITY__\nPhysical density: 640\n" ;;
  *"__POWER__"*) printf "__POWER__\nmWakefulness=Awake\nDisplay Power: state=ON\n__LOCK__\nisKeyguardShowing=false\n" ;;
  *"pidof"*) printf "" ;;
  *"forward --list"*) printf "cd198c0 tcp:50123 localabstract:scrcpy_deadbeef\n" ;;
  *"forward --remove"*) exit 0 ;;
  *) exit 0 ;;
esac
"#;
        std::fs::write(&fake_adb, script).unwrap();
        std::fs::set_permissions(&fake_adb, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut opts = DoctorOptions::isolated_for_home(home);
        opts.adb_override = Some(fake_adb);
        opts.proxy = Some("http://127.0.0.1:7890".into());
        let report = run_doctor(&opts).await;
        let val = serde_json::to_value(&report).unwrap();
        assert_eq!(val["ok"], true);
        assert!(val["checks"].is_array());
        assert_eq!(val["summary"]["fail"], 0);
        assert!(val["summary"]["warn"].as_u64().unwrap() >= 2);

        let by_id = |id: &str| {
            report
                .checks
                .iter()
                .find(|c| c.id == id)
                .unwrap_or_else(|| panic!("missing check {id}"))
        };
        assert_eq!(by_id("auth").status, CheckStatus::Ok);
        assert_eq!(by_id("adb").status, CheckStatus::Ok);
        assert_eq!(by_id("devices").status, CheckStatus::Ok);
        assert_eq!(by_id("scrcpy_server").status, CheckStatus::Warn);
        assert_eq!(by_id("device_state").status, CheckStatus::Warn);

        opts.fix = true;
        let fixed = run_doctor(&opts).await;
        let state = fixed
            .checks
            .iter()
            .find(|c| c.id == "device_state")
            .unwrap();
        assert_eq!(state.detail.as_ref().unwrap()["fix_applied"], true);
    }

    #[tokio::test]
    async fn doctor_missing_adb_and_corrupt_cache_fail_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mut opts = DoctorOptions::isolated_for_home(home);
        opts.adb_override = Some(home.join("does-not-exist-adb"));
        opts.proxy = Some("http://127.0.0.1:7890".into());
        std::fs::create_dir_all(opts.scrcpy_server_path.parent().unwrap()).unwrap();
        std::fs::write(&opts.scrcpy_server_path, b"corrupted-binary").unwrap();

        let report = run_doctor(&opts).await;
        assert!(report.has_failures());
        let val = serde_json::to_value(&report).unwrap();
        assert_eq!(val["ok"], false);
        let adb_check = report.checks.iter().find(|c| c.id == "adb").unwrap();
        assert_eq!(adb_check.status, CheckStatus::Fail);
        assert!(adb_check.fix.is_some());
        let scrcpy_check = report
            .checks
            .iter()
            .find(|c| c.id == "scrcpy_server")
            .unwrap();
        assert_eq!(scrcpy_check.status, CheckStatus::Warn);
        assert_eq!(
            scrcpy_check.fix.as_deref(),
            Some("skyiphone doctor --prefetch")
        );
    }
}
