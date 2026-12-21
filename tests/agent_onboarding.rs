#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn run_cli(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_skyiphone"))
        .args(args)
        .env("HOME", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("SKYIPHONE_AUTH_FILE")
        .env_remove("SKYIPHONE_ADB")
        .env_remove("SKYIPHONE_ADB_OVERRIDE")
        .env_remove("SKYIPHONE_SCRCPY_SERVER")
        .env_remove("SSH_CONNECTION")
        .env_remove("SSH_TTY")
        .env_remove("SSH_CLIENT")
        .env("DISPLAY", ":0")
        .env_remove("WAYLAND_DISPLAY")
        .env("SKYIPHONE_RUN_DIR", home.join(".skyiphone").join("run"))
        .env("RUST_LOG", "info")
        .output()
        .expect("run skyiphone binary")
}

fn write_fake_adb(home: &Path) {
    let adb = home.join("bin").join("adb");
    fs::create_dir_all(adb.parent().unwrap()).unwrap();
    fs::write(
        &adb,
        "#!/bin/sh\ncase \"$*\" in\n  *\"devices -l\"*) printf \"List of devices attached\\n\" ;;\n  *) exit 0 ;;\nesac\n",
    )
    .unwrap();
    fs::set_permissions(&adb, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn doctor_json_is_clean_stdout_and_up_exits_nonzero_without_login() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    write_fake_adb(home);

    let out = run_cli(
        home,
        &[
            "--adb",
            home.join("bin/adb").to_str().unwrap(),
            "doctor",
            "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let report: Value = serde_json::from_str(&stdout).expect("stdout must be pure valid JSON");
    assert_eq!(report["ok"], false);
    let checks = report["checks"].as_array().unwrap();
    let auth = checks.iter().find(|c| c["id"] == "auth").unwrap();
    assert_eq!(auth["status"], "fail");
    assert_eq!(auth["fix"], "skyiphone login");

    let remote_out = Command::new(env!("CARGO_BIN_EXE_skyiphone"))
        .args([
            "--adb",
            home.join("bin/adb").to_str().unwrap(),
            "doctor",
            "--json",
        ])
        .env("HOME", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env_remove("SKYIPHONE_AUTH_FILE")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("SSH_CONNECTION", "127.0.0.1 50000 127.0.0.1 22")
        .output()
        .expect("run skyiphone doctor over SSH");
    assert_eq!(remote_out.status.code(), Some(1));
    let remote_report: Value = serde_json::from_slice(&remote_out.stdout).unwrap();
    let remote_auth = remote_report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "auth")
        .unwrap();
    assert_eq!(remote_auth["fix"], "skyiphone login --manual");

    let devices = checks.iter().find(|c| c["id"] == "devices").unwrap();
    assert_eq!(devices["status"], "fail");
    assert!(devices["fix"].as_str().unwrap().contains("skyiphone pair"));

    let up = run_cli(home, &["up", "--text", "open settings"]);
    assert!(!up.status.success());
    let stderr = String::from_utf8(up.stderr).unwrap();
    assert!(stderr.contains("skyiphone login"), "stderr was: {stderr}");

    let doctor_val: Value = serde_json::from_str(&stdout).unwrap();
    let phone_mic_check = doctor_val["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "phone_microphone")
        .expect("doctor should include phone_microphone hint");
    assert_eq!(phone_mic_check["status"], "ok");

    let ios_mic = run_cli(home, &["run", "--ios", "--mic", "phone", "--dry-run"]);
    assert!(!ios_mic.status.success());
    let ios_err = String::from_utf8(ios_mic.stderr).unwrap();
    assert!(
        ios_err.contains("iOS 暂不支持采集手机麦克风，请使用 `--mic computer`"),
        "stderr was: {ios_err}"
    );

    let conflict = run_cli(
        home,
        &[
            "run",
            "--voice",
            "--mic",
            "phone",
            "--phone-audio",
            "--dry-run",
        ],
    );
    assert!(!conflict.status.success());
    let conflict_err = String::from_utf8(conflict.stderr).unwrap();
    assert!(
        conflict_err.contains("cannot be used together"),
        "stderr was: {conflict_err}"
    );
}

#[test]
fn skill_and_mcp_install_cli_workflows() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    fs::create_dir_all(home.join(".codex")).unwrap();

    let printed = run_cli(home, &["skill", "install", "--print"]);
    assert!(printed.status.success());
    let printed_text = String::from_utf8(printed.stdout).unwrap();
    assert!(printed_text.starts_with("---\nname: skyiphone\n"));

    let first = run_cli(home, &["skill", "install"]);
    assert!(first.status.success());
    let skill_path = home.join(".codex/skills/skyiphone/SKILL.md");
    assert_eq!(fs::read_to_string(&skill_path).unwrap(), printed_text);

    fs::write(&skill_path, "custom").unwrap();
    let second = run_cli(home, &["skill", "install", "--agent", "codex"]);
    assert!(second.status.success());
    assert_eq!(fs::read_to_string(&skill_path).unwrap(), "custom");

    let forced = run_cli(home, &["skill", "install", "--agent", "codex", "--force"]);
    assert!(forced.status.success());
    assert_eq!(fs::read_to_string(&skill_path).unwrap(), printed_text);

    let mcp_print = run_cli(home, &["mcp", "install", "--agent", "codex", "--print"]);
    assert!(mcp_print.status.success());
    assert_eq!(
        String::from_utf8(mcp_print.stdout).unwrap(),
        "[mcp_servers.skyiphone]\ncommand = \"skyiphone\"\nargs = [\"mcp\"]\n"
    );

    let cfg = home.join(".codex/config.toml");
    fs::write(&cfg, "model = \"gpt-5.2\"\n").unwrap();
    let mcp_add = run_cli(home, &["mcp", "install", "--agent", "codex"]);
    assert!(mcp_add.status.success());
    assert_eq!(
        fs::read_to_string(home.join(".codex/config.toml.bak")).unwrap(),
        "model = \"gpt-5.2\"\n"
    );
    let updated = fs::read_to_string(&cfg).unwrap();
    assert!(updated.contains("[mcp_servers.skyiphone]"));

    let mcp_again = run_cli(home, &["mcp", "install", "--agent", "codex"]);
    assert!(mcp_again.status.success());
    assert!(String::from_utf8(mcp_again.stdout)
        .unwrap()
        .contains("already configured"));

    let proj = home.join("proj");
    fs::create_dir_all(&proj).unwrap();
    let claude = run_cli(
        home,
        &[
            "mcp",
            "install",
            "--agent",
            "claude",
            "--dir",
            proj.to_str().unwrap(),
        ],
    );
    assert!(claude.status.success());
    let mcp_json: Value =
        serde_json::from_str(&fs::read_to_string(proj.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(
        mcp_json,
        json!({"mcpServers": {"skyiphone": {"command": "skyiphone", "args": ["mcp"]}}})
    );
}

#[test]
fn status_and_stop_cli_manage_daemon_pid_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let run_dir = home.join(".skyiphone").join("run");
    fs::create_dir_all(&run_dir).unwrap();

    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let reaper = std::thread::spawn(move || child.wait());
    fs::write(
        run_dir.join("emu-5554.pid"),
        serde_json::to_string(&json!({
            "pid": pid,
            "serial": "emu-5554",
            "started_at": 1_700_000_000,
            "voice": true,
            "log_path": run_dir.join("emu-5554.log"),
            "args": ["run", "--device", "emu-5554", "--voice"]
        }))
        .unwrap(),
    )
    .unwrap();

    let status = run_cli(home, &["status", "--json"]);
    assert!(status.status.success());
    let val: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(val["sessions"][0]["serial"], "emu-5554");
    assert_eq!(val["sessions"][0]["pid"], pid);
    assert_eq!(val["sessions"][0]["running"], true);

    let stop = run_cli(home, &["stop", "--device", "emu-5554"]);
    assert!(stop.status.success());
    assert!(String::from_utf8(stop.stdout).unwrap().contains("Stopped"));
    assert!(!run_dir.join("emu-5554.pid").exists());
    let _ = reaper.join();

    let after = run_cli(home, &["status", "--json"]);
    let val2: Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(val2["sessions"].as_array().unwrap().len(), 0);
}
