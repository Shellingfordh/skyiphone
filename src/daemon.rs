use std::env;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::auth::now_unix_secs;
use crate::cli::{MicSource, UpArgs};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonRecord {
    pub pid: u32,
    pub serial: String,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default)]
    pub voice: bool,
    #[serde(default)]
    pub mic: MicSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default)]
    pub log_path: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonStatus {
    pub serial: String,
    pub pid: u32,
    pub running: bool,
    pub started_at: i64,
    pub voice: bool,
    pub mic: MicSource,
    pub text: Option<String>,
    pub pid_file: PathBuf,
    pub log_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StopReport {
    pub stopped: Vec<String>,
    pub stale_cleaned: Vec<String>,
    pub still_running: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DaemonRegistry {
    run_dir: PathBuf,
}

pub fn default_run_dir() -> Result<PathBuf> {
    if let Ok(dir) = env::var("SKYIPHONE_RUN_DIR") {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    let home = env::home_dir().context("could not determine home directory")?;
    Ok(home.join(".skyiphone").join("run"))
}

pub fn serial_file_stem(serial: &str) -> String {
    let stem: String = serial
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if stem.is_empty() {
        "default".to_owned()
    } else {
        stem
    }
}

pub fn parse_pid_record(raw: &str, fallback_serial: &str, log_path: &Path) -> Result<DaemonRecord> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("empty pid file");
    }
    if trimmed.starts_with('{') {
        let rec: DaemonRecord = serde_json::from_str(trimmed).context("invalid daemon pid JSON")?;
        if rec.pid == 0 {
            bail!("invalid pid 0 in daemon record");
        }
        return Ok(rec);
    }
    let pid: u32 = trimmed.parse().context("invalid pid in pid file")?;
    if pid == 0 {
        bail!("invalid pid 0 in pid file");
    }
    Ok(DaemonRecord {
        pid,
        serial: fallback_serial.to_owned(),
        started_at: 0,
        voice: false,
        mic: MicSource::Computer,
        text: None,
        log_path: log_path.to_path_buf(),
        args: Vec::new(),
    })
}

#[cfg(target_os = "linux")]
fn is_zombie_process(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| {
            s.rsplit_once(')')
                .map(|(_, rest)| rest.trim().starts_with('Z'))
        })
        .unwrap_or(false)
}

pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            #[cfg(target_os = "linux")]
            {
                return !is_zombie_process(pid);
            }
            #[cfg(not(target_os = "linux"))]
            {
                return true;
            }
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn send_sigterm(pid: u32) -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

pub fn read_log_tail(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return Some(String::new());
    }
    let start = len.saturating_sub(max_bytes as u64);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let tail: Vec<&str> = text.lines().collect();
    let keep = tail.len().saturating_sub(10);
    Some(tail[keep..].join("\n"))
}

impl DaemonRegistry {
    pub fn new(run_dir: PathBuf) -> Self {
        Self { run_dir }
    }

    pub fn default_dir() -> Result<Self> {
        Ok(Self::new(default_run_dir()?))
    }

    pub fn run_dir(&self) -> &Path {
        &self.run_dir
    }

    pub fn pid_path(&self, serial: &str) -> PathBuf {
        self.run_dir
            .join(format!("{}.pid", serial_file_stem(serial)))
    }

    pub fn log_path(&self, serial: &str) -> PathBuf {
        self.run_dir
            .join(format!("{}.log", serial_file_stem(serial)))
    }

    pub fn write_record(&self, record: &DaemonRecord) -> Result<PathBuf> {
        fs::create_dir_all(&self.run_dir)
            .with_context(|| format!("failed to create {}", self.run_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.run_dir, fs::Permissions::from_mode(0o700));
        }
        let dest = self.pid_path(&record.serial);
        let tmp = dest.with_extension(format!("tmp-{}", std::process::id()));
        let mut body = serde_json::to_vec_pretty(record)?;
        body.push(b'\n');
        fs::write(&tmp, body)?;
        fs::rename(&tmp, &dest)?;
        Ok(dest)
    }

    pub fn load_record(&self, serial: &str) -> Option<DaemonRecord> {
        let pid_file = self.pid_path(serial);
        let raw = fs::read_to_string(&pid_file).ok()?;
        parse_pid_record(&raw, serial, &self.log_path(serial)).ok()
    }

    pub fn is_running(&self, serial: &str) -> Option<u32> {
        let rec = self.load_record(serial)?;
        is_process_alive(rec.pid).then_some(rec.pid)
    }

    fn all_records(&self, filter: Option<&str>) -> Vec<DaemonRecord> {
        if let Some(serial) = filter {
            return self.load_record(serial).into_iter().collect();
        }
        let Ok(entries) = fs::read_dir(&self.run_dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("pid"))
            .collect();
        paths.sort();
        let mut out = Vec::new();
        for path in paths {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("default");
            if let Ok(raw) = fs::read_to_string(&path) {
                let log = self.run_dir.join(format!("{stem}.log"));
                if let Ok(rec) = parse_pid_record(&raw, stem, &log) {
                    out.push(rec);
                }
            }
        }
        out
    }

    pub fn list(&self, filter: Option<&str>) -> Vec<DaemonStatus> {
        let mut out = Vec::new();
        for rec in self.all_records(filter) {
            let pid_file = self.pid_path(&rec.serial);
            if !is_process_alive(rec.pid) {
                let _ = fs::remove_file(&pid_file);
                continue;
            }
            let log_path = if rec.log_path.as_os_str().is_empty() {
                self.log_path(&rec.serial)
            } else {
                rec.log_path.clone()
            };
            out.push(DaemonStatus {
                serial: rec.serial,
                pid: rec.pid,
                running: true,
                started_at: rec.started_at,
                voice: rec.voice,
                mic: rec.mic,
                text: rec.text,
                pid_file,
                log_tail: read_log_tail(&log_path, 4096),
                log_path,
            });
        }
        out
    }

    pub fn stop(&self, device: Option<&str>, all: bool) -> StopReport {
        let filter = if all { None } else { device };
        let mut report = StopReport::default();
        for rec in self.all_records(filter) {
            let pid_file = self.pid_path(&rec.serial);
            if !is_process_alive(rec.pid) {
                let _ = fs::remove_file(&pid_file);
                report.stale_cleaned.push(rec.serial);
                continue;
            }
            send_sigterm(rec.pid);
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if !is_process_alive(rec.pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if is_process_alive(rec.pid) {
                report.still_running.push(rec.serial);
            } else {
                let _ = fs::remove_file(&pid_file);
                report.stopped.push(rec.serial);
            }
        }
        report
    }

    pub fn start_daemon(
        &self,
        args: &UpArgs,
        serial: &str,
        auth_file: &Path,
        adb_override: Option<&Path>,
        sd_url: &str,
    ) -> Result<DaemonStatus> {
        if let Some(pid) = self.is_running(serial) {
            bail!(
                "a background skyiphone session is already running for {serial} (pid {pid}). \
                 Check `skyiphone status` or stop it with `skyiphone stop --device {serial}`."
            );
        }
        fs::create_dir_all(&self.run_dir)
            .with_context(|| format!("failed to create {}", self.run_dir.display()))?;
        let log_path = self.log_path(serial);
        let log_out = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&log_path)
            .with_context(|| format!("failed to open log {}", log_path.display()))?;
        let log_err = log_out.try_clone()?;

        let exe = env::current_exe().context("failed to locate current skyiphone executable")?;
        let run_args = daemon_run_args(args, serial, auth_file, adb_override, sd_url);

        let mut cmd = Command::new(&exe);
        cmd.args(&run_args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_out))
            .stderr(Stdio::from(log_err));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .context("failed to spawn background skyiphone run")?;
        let pid = child.id();
        let record = DaemonRecord {
            pid,
            serial: serial.to_owned(),
            started_at: now_unix_secs(),
            voice: args.voice,
            mic: args.mic,
            text: args.text.clone(),
            log_path: log_path.clone(),
            args: run_args,
        };
        let pid_file = self.write_record(&record)?;

        std::thread::sleep(Duration::from_millis(300));
        if let Some(status) = child.try_wait()? {
            let _ = fs::remove_file(&pid_file);
            let tail = read_log_tail(&log_path, 4096).unwrap_or_default();
            bail!(
                "background skyiphone session exited immediately ({status}). Check log {}:\n{tail}",
                log_path.display()
            );
        }

        Ok(DaemonStatus {
            serial: serial.to_owned(),
            pid,
            running: true,
            started_at: record.started_at,
            voice: record.voice,
            mic: record.mic,
            text: record.text,
            pid_file,
            log_path,
            log_tail: None,
        })
    }
}

pub fn daemon_run_args(
    args: &UpArgs,
    serial: &str,
    auth_file: &Path,
    adb_override: Option<&Path>,
    sd_url: &str,
) -> Vec<String> {
    let mut run_args: Vec<String> = vec![
        "--auth-file".into(),
        auth_file.display().to_string(),
        "--sd-url".into(),
        sd_url.to_owned(),
    ];
    if let Some(adb) = adb_override {
        run_args.push("--adb".into());
        run_args.push(adb.display().to_string());
    }
    run_args.push("run".into());
    run_args.push("--device".into());
    run_args.push(serial.to_owned());
    if args.voice {
        run_args.push("--voice".into());
    }
    if args.mic != MicSource::Computer {
        run_args.push("--mic".into());
        run_args.push(args.mic.as_str().to_owned());
    }
    if let Some(text) = &args.text {
        run_args.push("--text".into());
        run_args.push(text.clone());
    }
    if args.once {
        run_args.push("--once".into());
    }
    if let Some(dur) = args.max_duration {
        run_args.push("--max-duration".into());
        run_args.push(dur.to_string());
    }
    if args.no_codec_fallback {
        run_args.push("--no-codec-fallback".into());
    }
    if args.uiautomator {
        run_args.push("--uiautomator".into());
    }
    if args.phone_audio {
        run_args.push("--phone-audio".into());
    }
    run_args.push("--reasoning".into());
    run_args.push(args.reasoning.as_str().to_owned());
    if args.speed != crate::cli::SpeedTier::Default {
        run_args.push("--speed".into());
        run_args.push(args.speed.as_str().to_owned());
    }
    if let Some(model) = args
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        run_args.push("--model".into());
        run_args.push(model.to_owned());
    }
    run_args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_json_and_plain_pid_files() {
        let log = Path::new("/tmp/x.log");
        let plain = parse_pid_record("  4242\n", "cd198c0", log).unwrap();
        assert_eq!(plain.pid, 4242);
        assert_eq!(plain.serial, "cd198c0");
        assert_eq!(plain.log_path, log);

        let rec = DaemonRecord {
            pid: 777,
            serial: "127.0.0.1:5555".into(),
            started_at: 1_700_000_000,
            voice: true,
            mic: MicSource::Computer,
            text: Some("open settings".into()),
            log_path: log.to_path_buf(),
            args: vec!["run".into()],
        };
        let json = serde_json::to_string(&rec).unwrap();
        let parsed = parse_pid_record(&json, "ignored", log).unwrap();
        assert_eq!(parsed, rec);

        assert!(parse_pid_record("", "s", log).is_err());
        assert!(parse_pid_record("0", "s", log).is_err());
        assert!(parse_pid_record("not-a-pid", "s", log).is_err());
        assert!(parse_pid_record("{bad json", "s", log).is_err());
    }

    #[test]
    fn daemon_run_args_forward_mic_source_and_roundtrip_through_cli() {
        use clap::Parser;
        let mut args = crate::cli::UpArgs {
            device: None,
            text: None,
            voice: true,
            mic: MicSource::Phone,
            daemon: true,
            fix: false,
            import_codex: false,
            once: false,
            max_duration: Some(45.0),
            no_codec_fallback: false,
            uiautomator: true,
            phone_audio: false,
            reasoning: crate::cli::ReasoningEffort::Low,
            speed: crate::cli::SpeedTier::Default,
            model: None,
        };
        let forwarded = daemon_run_args(
            &args,
            "cd198c0",
            Path::new("/tmp/auth.json"),
            Some(Path::new("/opt/adb")),
            "https://chatgpt.com/realtime/sd",
        );
        assert!(forwarded.windows(2).any(|w| w == ["--mic", "phone"]));
        assert!(forwarded.iter().any(|a| a == "--voice"));
        assert!(!forwarded.iter().any(|a| a == "--phone-audio"));

        let argv: Vec<&str> = std::iter::once("skyiphone")
            .chain(forwarded.iter().map(String::as_str))
            .collect();
        let parsed = crate::cli::Cli::try_parse_from(argv).unwrap();
        match parsed.command {
            crate::cli::Command::Run(r) => {
                assert!(r.voice);
                assert_eq!(r.mic, MicSource::Phone);
                assert!(r.uiautomator);
                assert_eq!(r.device, Some(vec!["cd198c0".to_owned()]));
            }
            _ => panic!("expected run"),
        }

        args.mic = MicSource::Computer;
        args.phone_audio = true;
        let default_mic_args = daemon_run_args(
            &args,
            "cd198c0",
            Path::new("/tmp/auth.json"),
            None,
            "https://x",
        );
        assert!(!default_mic_args.iter().any(|a| a == "--mic"));
        assert!(default_mic_args.iter().any(|a| a == "--phone-audio"));
    }

    #[test]
    fn sanitizes_wireless_serials_for_filenames() {
        assert_eq!(serial_file_stem("cd198c0"), "cd198c0");
        assert_eq!(serial_file_stem("127.0.0.1:16384"), "127.0.0.1_16384");
        assert_eq!(serial_file_stem("192.168.1.5:39127"), "192.168.1.5_39127");
        assert_eq!(serial_file_stem(""), "default");
    }

    #[cfg(unix)]
    #[test]
    fn status_and_stop_manage_child_processes_and_stale_pids() {
        let dir = tempfile::tempdir().unwrap();
        let reg = DaemonRegistry::new(dir.path().join("run"));

        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let reaper = std::thread::spawn(move || child.wait());
        assert!(is_process_alive(pid));

        reg.write_record(&DaemonRecord {
            pid,
            serial: "emu-5554".into(),
            started_at: 123,
            voice: false,
            mic: MicSource::Computer,
            text: None,
            log_path: reg.log_path("emu-5554"),
            args: vec![],
        })
        .unwrap();
        fs::write(reg.log_path("emu-5554"), "line1\nline2\n").unwrap();

        reg.write_record(&DaemonRecord {
            pid: 9_999_999,
            serial: "stale-dev".into(),
            started_at: 100,
            voice: false,
            mic: MicSource::Computer,
            text: None,
            log_path: reg.log_path("stale-dev"),
            args: vec![],
        })
        .unwrap();

        assert_eq!(reg.is_running("emu-5554"), Some(pid));
        assert_eq!(reg.is_running("stale-dev"), None);

        let listed = reg.list(None);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].serial, "emu-5554");
        assert!(listed[0].running);
        assert!(listed[0].log_tail.as_deref().unwrap().contains("line2"));
        assert!(!reg.pid_path("stale-dev").exists());

        let rep = reg.stop(Some("emu-5554"), false);
        assert_eq!(rep.stopped, vec!["emu-5554"]);
        assert!(!is_process_alive(pid));
        assert!(!reg.pid_path("emu-5554").exists());
        let _ = reaper.join();
    }
}
