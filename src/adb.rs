use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tokio::process::Command;

use crate::geometry::{compute_stream_size, DEFAULT_MAX_LONG_EDGE};

const MUMU_ADB_PATH: &str =
    "/Applications/MuMuPlayer.app/Contents/MacOS/MuMuEmulator.app/Contents/MacOS/tools/adb";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WindowSize {
    pub physical: Option<(u32, u32)>,
    pub override_size: Option<(u32, u32)>,
}

impl WindowSize {
    pub fn effective(&self) -> Option<(u32, u32)> {
        self.override_size.or(self.physical)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WindowDensity {
    pub physical: Option<u32>,
    pub override_density: Option<u32>,
}

impl WindowDensity {
    pub fn effective(&self) -> Option<u32> {
        self.override_density.or(self.physical)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub serial: String,
    pub brand: String,
    pub model: String,
    pub android_version: String,
    pub size: WindowSize,
    pub density: WindowDensity,
    pub stream_width: u32,
    pub stream_height: u32,
}

#[derive(Debug, Clone)]
pub struct Adb {
    path: PathBuf,
}

impl Adb {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Resolves adb: explicit flag -> PATH -> SKYIPHONE_ADB -> MuMu bundled adb.
    pub fn discover(explicit: Option<&Path>) -> Result<Self> {
        if let Some(p) = explicit {
            if is_executable_file(p) {
                return Ok(Self::new(p.to_path_buf()));
            }
            bail!("adb executable not found at {}", p.display());
        }
        if let Some(found) = find_in_path("adb") {
            return Ok(Self::new(found));
        }
        if let Ok(env_adb) = env::var("SKYIPHONE_ADB") {
            let p = PathBuf::from(env_adb.trim());
            if is_executable_file(&p) {
                return Ok(Self::new(p));
            }
        }
        let mumu = Path::new(MUMU_ADB_PATH);
        if is_executable_file(mumu) {
            return Ok(Self::new(mumu.to_path_buf()));
        }
        bail!(
            "adb not found in PATH, SKYIPHONE_ADB, or MuMu tools ({MUMU_ADB_PATH}). \
             Install Android platform-tools or set SKYIPHONE_ADB."
        )
    }

    pub async fn output(&self, args: &[&str]) -> Result<String> {
        let out = tokio::time::timeout(
            Duration::from_secs(20),
            Command::new(&self.path)
                .args(args)
                .stdin(Stdio::null())
                .output(),
        )
        .await
        .with_context(|| format!("adb timed out: {args:?}"))?
        .with_context(|| format!("failed to execute {} {args:?}", self.path.display()))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("adb {args:?} failed ({}): {}", out.status, stderr.trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub async fn output_bytes(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = tokio::time::timeout(
            Duration::from_secs(20),
            Command::new(&self.path)
                .args(args)
                .stdin(Stdio::null())
                .output(),
        )
        .await
        .with_context(|| format!("adb timed out: {args:?}"))?
        .with_context(|| format!("failed to execute {} {args:?}", self.path.display()))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("adb {args:?} failed ({}): {}", out.status, stderr.trim());
        }
        Ok(out.stdout)
    }

    pub async fn screenshot_png(&self, serial: &str) -> Result<Vec<u8>> {
        let bytes = self
            .output_bytes(&["-s", serial, "exec-out", "screencap", "-p"])
            .await
            .context("screencap failed")?;
        if !bytes.starts_with(b"\x89PNG") {
            bail!("unexpected screencap output (not PNG; possible FLAG_SECURE)");
        }
        Ok(bytes)
    }

    pub async fn shell(&self, serial: &str, cmd: &str) -> Result<String> {
        self.output(&["-s", serial, "shell", cmd]).await
    }

    pub async fn online_serials(&self) -> Result<Vec<String>> {
        let out = self.output(&["devices", "-l"]).await?;
        Ok(parse_adb_devices(&out))
    }

    pub async fn select_serial(&self, requested: Option<&str>) -> Result<String> {
        let serials = self.online_serials().await?;
        if let Some(want) = requested {
            if serials.iter().any(|s| s == want) {
                return Ok(want.to_owned());
            }
            bail!(
                "device '{want}' is not online (state 'device'). Online devices: {}",
                if serials.is_empty() {
                    "none".to_owned()
                } else {
                    serials.join(", ")
                }
            );
        }
        match serials.len() {
            0 => {
                bail!("no online Android devices found (check `adb devices -l` and USB debugging)")
            }
            1 => Ok(serials.into_iter().next().expect("one device")),
            _ => bail!(
                "multiple Android devices online: {}. Pass `--device <serial>` to choose one.",
                serials.join(", ")
            ),
        }
    }

    pub async fn device_info(&self, serial: &str, max_long_edge: u32) -> Result<DeviceInfo> {
        let script = concat!(
            "echo __BRAND__; getprop ro.product.brand; ",
            "echo __MODEL__; getprop ro.product.model; ",
            "echo __ANDROID__; getprop ro.build.version.release; ",
            "echo __SIZE__; wm size; ",
            "echo __DENSITY__; wm density"
        );
        let out = self.shell(serial, script).await?;
        let sections = parse_sections(&out);
        let brand = first_line(&sections, "__BRAND__").unwrap_or_else(|| "unknown".into());
        let model = first_line(&sections, "__MODEL__").unwrap_or_else(|| "unknown".into());
        let android_version =
            first_line(&sections, "__ANDROID__").unwrap_or_else(|| "unknown".into());
        let size_text = sections
            .iter()
            .find(|(k, _)| k == "__SIZE__")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let density_text = sections
            .iter()
            .find(|(k, _)| k == "__DENSITY__")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let size = parse_wm_size(size_text);
        let density = parse_wm_density(density_text);
        let (stream_width, stream_height) = size
            .effective()
            .map(|(w, h)| compute_stream_size(w, h, max_long_edge))
            .unwrap_or((0, 0));
        Ok(DeviceInfo {
            serial: serial.to_owned(),
            brand,
            model,
            android_version,
            size,
            density,
            stream_width,
            stream_height,
        })
    }

    pub async fn list_devices(&self, max_long_edge: u32) -> Result<Vec<DeviceInfo>> {
        let serials = self.online_serials().await?;
        let mut devices = Vec::with_capacity(serials.len());
        for serial in serials {
            devices.push(self.device_info(&serial, max_long_edge).await?);
        }
        Ok(devices)
    }

    pub async fn screen_state(&self, serial: &str) -> Result<crate::adapt::ScreenState> {
        let script = concat!(
            "echo __POWER__; dumpsys power 2>/dev/null | grep -E 'mWakefulness=|Display Power: state='; ",
            "echo __LOCK__; dumpsys window 2>/dev/null | grep -E 'mDreamingLockscreen=|isKeyguardShowing=|mShowingLockscreen='"
        );
        let out = self.shell(serial, script).await?;
        let sections = parse_sections(&out);
        let power = sections
            .iter()
            .find(|(k, _)| k == "__POWER__")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let lock = sections
            .iter()
            .find(|(k, _)| k == "__LOCK__")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let (wakefulness, display_on) = crate::adapt::parse_power_dump(power);
        let locked = crate::adapt::parse_lock_dump(lock);
        Ok(crate::adapt::ScreenState {
            wakefulness,
            display_on,
            locked,
        })
    }

    pub async fn power_settings_snapshot(
        &self,
        serial: &str,
    ) -> Result<(Option<String>, Option<String>)> {
        let script = "echo __STAYAWAKE__; settings get global stay_on_while_plugged_in; echo __TIMEOUT__; settings get system screen_off_timeout";
        let out = self.shell(serial, script).await?;
        let sections = parse_sections(&out);
        let clean = |key: &str| first_line(&sections, key).filter(|v| !v.is_empty() && v != "null");
        Ok((clean("__STAYAWAKE__"), clean("__TIMEOUT__")))
    }

    pub async fn restore_power_settings(
        &self,
        serial: &str,
        stay_awake: Option<&str>,
        screen_off_timeout: Option<&str>,
    ) -> Result<()> {
        let mut cmds = Vec::new();
        if let Some(v) = stay_awake {
            if v.bytes().all(|b| b.is_ascii_digit()) {
                cmds.push(format!("settings put global stay_on_while_plugged_in {v}"));
            }
        }
        if let Some(v) = screen_off_timeout {
            if v.bytes().all(|b| b.is_ascii_digit()) {
                cmds.push(format!("settings put system screen_off_timeout {v}"));
            }
        }
        if cmds.is_empty() {
            return Ok(());
        }
        self.shell(serial, &cmds.join("; ")).await?;
        Ok(())
    }

    pub async fn pair(&self, endpoint: &str, code: &str) -> Result<String> {
        validate_host_port(endpoint)?;
        if code.trim().is_empty() {
            bail!("pairing code must not be empty");
        }
        let out = self.output(&["pair", endpoint, code.trim()]).await?;
        let text = out.trim().to_owned();
        if !text.to_ascii_lowercase().contains("success") {
            bail!("adb pair {endpoint} failed: {text}");
        }
        Ok(text)
    }

    pub async fn connect(&self, endpoint: &str) -> Result<String> {
        validate_host_port(endpoint)?;
        let out = self.output(&["connect", endpoint]).await?;
        let text = out.trim().to_owned();
        let lower = text.to_ascii_lowercase();
        if lower.contains("connected to") {
            Ok(endpoint.to_owned())
        } else {
            bail!("adb connect {endpoint} failed: {text}")
        }
    }

    pub async fn get_state(&self, serial: &str) -> Result<String> {
        Ok(self
            .output(&["-s", serial, "get-state"])
            .await?
            .trim()
            .to_owned())
    }

    pub async fn rom_family(&self, serial: &str) -> Result<crate::adapt::RomFamily> {
        const KEYS: &[&str] = &[
            "ro.product.brand",
            "ro.build.display.id",
            "ro.miui.ui.version.name",
            "ro.mi.os.version.name",
            "ro.build.version.oplusrom",
            "ro.oplus.version",
            "ro.vivo.os.version",
            "ro.vivo.os.build.display.id",
            "ro.build.version.emui",
        ];
        let mut script = String::new();
        for (i, k) in KEYS.iter().enumerate() {
            script.push_str(&format!("echo __K{i}__; getprop {k}; "));
        }
        let out = self.shell(serial, &script).await?;
        let sections = parse_sections(&out);
        let props: Vec<(String, String)> = KEYS
            .iter()
            .enumerate()
            .map(|(i, k)| {
                (
                    (*k).to_owned(),
                    first_line(&sections, &format!("__K{i}__")).unwrap_or_default(),
                )
            })
            .collect();
        Ok(crate::adapt::detect_rom_family(&props))
    }

    pub async fn list_displays(&self, serial: &str) -> Result<Vec<DisplayInfo>> {
        let script = "echo __SF__; dumpsys SurfaceFlinger --display-id 2>/dev/null; echo __DISPLAY__; dumpsys display 2>/dev/null | grep -E 'DisplayInfo\\{|^  Display [0-9]+ \\['";
        let out = self.shell(serial, script).await?;
        let sections = parse_sections(&out);
        let sf = sections
            .iter()
            .find(|(k, _)| k == "__SF__")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let disp = sections
            .iter()
            .find(|(k, _)| k == "__DISPLAY__")
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        Ok(parse_displays(disp, sf))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DisplayInfo {
    pub id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub density: u32,
    pub state: String,
    pub is_default: bool,
    pub physical_id: Option<String>,
}

pub fn emulator_presets(name: &str) -> Option<Vec<&'static str>> {
    match name.trim().to_ascii_lowercase().as_str() {
        "mumu" | "mumuplayer" => Some(vec!["127.0.0.1:16384", "127.0.0.1:5555"]),
        "ldplayer" | "ld" | "leidian" => Some(vec!["127.0.0.1:5555", "127.0.0.1:5557"]),
        "nox" | "yeshen" => Some(vec!["127.0.0.1:62001", "127.0.0.1:62025"]),
        "bluestacks" | "bs" => Some(vec!["127.0.0.1:5555"]),
        _ => None,
    }
}

pub fn emulator_hint_text() -> &'static str {
    "Emulator quick-connect: `skyiphone connect mumu` (127.0.0.1:16384/5555), `skyiphone connect ldplayer` (5555), `skyiphone connect nox` (62001), `skyiphone connect bluestacks` (5555), or `skyiphone pair <ip:port>` for Android 11+ wireless debugging."
}

fn validate_host_port(endpoint: &str) -> Result<()> {
    let (host, port) = endpoint
        .trim()
        .rsplit_once(':')
        .with_context(|| format!("expected <ip:port>, got '{endpoint}'"))?;
    if host.is_empty() || port.parse::<u16>().map(|p| p == 0).unwrap_or(true) {
        bail!("invalid endpoint '{endpoint}' (expected <ip:port>)");
    }
    Ok(())
}

fn extract_between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let idx = text.find(start)? + start.len();
    let rest = &text[idx..];
    let stop = rest.find(end)?;
    Some(&rest[..stop])
}

fn parse_display_info_line(line: &str) -> Option<DisplayInfo> {
    let brace = line.find("DisplayInfo{\"")?;
    let name = extract_between(&line[brace..], "DisplayInfo{\"", "\",")?.to_owned();
    let id: u32 = extract_between(line, "displayId ", ",")?
        .trim()
        .parse()
        .ok()?;
    let (width, height) = extract_between(line, ", app ", ",")
        .and_then(parse_dimension_pair)
        .or_else(|| extract_between(line, ", real ", ",").and_then(parse_dimension_pair))?;
    let density: u32 = extract_between(line, ", density ", " ")
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let state = extract_between(line, "committedState ", ",")
        .or_else(|| extract_between(line, "state ", ","))
        .unwrap_or("UNKNOWN")
        .trim()
        .to_owned();
    let unique_id = extract_between(line, "uniqueId \"", "\"").map(str::to_owned);
    let is_override = line.contains("mOverrideDisplayInfo=");
    Some(DisplayInfo {
        id,
        name,
        width,
        height,
        density,
        state,
        is_default: id == 0 || is_override,
        physical_id: unique_id.and_then(|u| u.strip_prefix("local:").map(str::to_owned)),
    })
}

pub fn parse_displays(display_dump: &str, sf_dump: &str) -> Vec<DisplayInfo> {
    let mut map: std::collections::BTreeMap<u32, DisplayInfo> = std::collections::BTreeMap::new();
    for line in display_dump.lines() {
        if let Some(mut info) = parse_display_info_line(line) {
            let is_override = line.contains("mOverrideDisplayInfo=");
            map.entry(info.id)
                .and_modify(|existing| {
                    if is_override {
                        info.is_default = existing.id == 0;
                        *existing = info.clone();
                    }
                })
                .or_insert_with(|| {
                    info.is_default = info.id == 0;
                    info
                });
        }
    }
    if map.is_empty() {
        for line in display_dump.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("Display ") {
                if let Some(id_str) = rest.split_whitespace().next() {
                    if let Ok(id) = id_str.parse::<u32>() {
                        let state = extract_between(t, "state=", ",")
                            .unwrap_or("UNKNOWN")
                            .to_owned();
                        map.entry(id).or_insert(DisplayInfo {
                            id,
                            name: format!("Display {id}"),
                            width: 0,
                            height: 0,
                            density: 0,
                            state,
                            is_default: t.contains("isFirst=true") || id == 0,
                            physical_id: None,
                        });
                    }
                }
            }
        }
    }
    let sf_ids: Vec<String> = sf_dump
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Display "))
        .filter_map(|r| r.split_whitespace().next())
        .map(str::to_owned)
        .collect();
    for info in map.values_mut() {
        if info.physical_id.is_none() && sf_ids.len() == 1 {
            info.physical_id = Some(sf_ids[0].clone());
        }
    }
    map.into_values().collect()
}

pub fn active_display_id(displays: &[DisplayInfo]) -> Option<u32> {
    displays
        .iter()
        .find(|d| d.state == "ON")
        .or_else(|| displays.iter().find(|d| d.is_default))
        .or_else(|| displays.first())
        .map(|d| d.id)
}

fn is_executable_file(p: &Path) -> bool {
    p.is_file()
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{binary}.exe"));
            if is_executable_file(&exe) {
                return Some(exe);
            }
        }
    }
    None
}

pub fn parse_adb_devices(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("List of devices"))
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let serial = cols.next()?;
            let state = cols.next()?;
            (state == "device").then(|| serial.to_owned())
        })
        .collect()
}

fn parse_dimension_pair(value: &str) -> Option<(u32, u32)> {
    let value = value.trim().trim_end_matches(',');
    let (w, h) = value.split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

pub fn parse_wm_size(output: &str) -> WindowSize {
    let mut size = WindowSize::default();
    for line in output.lines() {
        let line = line.trim();
        if let Some((key, val)) = line.split_once(':') {
            let pair = parse_dimension_pair(val);
            match key.trim().to_ascii_lowercase().as_str() {
                "physical size" => size.physical = pair,
                "override size" => size.override_size = pair,
                _ => {}
            }
        }
    }
    size
}

pub fn parse_wm_density(output: &str) -> WindowDensity {
    let mut density = WindowDensity::default();
    for line in output.lines() {
        let line = line.trim();
        if let Some((key, val)) = line.split_once(':') {
            let parsed = val.trim().parse::<u32>().ok();
            match key.trim().to_ascii_lowercase().as_str() {
                "physical density" => density.physical = parsed,
                "override density" => density.override_density = parsed,
                _ => {}
            }
        }
    }
    density
}

fn parse_sections(output: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    for raw in output.replace("\r\n", "\n").lines() {
        let line = raw.trim();
        if line.starts_with("__") && line.ends_with("__") {
            sections.push((line.to_owned(), String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(line);
        }
    }
    sections
}

fn first_line(sections: &[(String, String)], key: &str) -> Option<String> {
    sections
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.lines().next())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub fn default_max_long_edge() -> u32 {
    DEFAULT_MAX_LONG_EDGE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_physical_and_override_wm_size() {
        let phys_only = parse_wm_size("Physical size: 1440x3168\r\n");
        assert_eq!(phys_only.physical, Some((1440, 3168)));
        assert_eq!(phys_only.override_size, None);
        assert_eq!(phys_only.effective(), Some((1440, 3168)));

        let overridden = parse_wm_size("Physical size: 1080x2400\nOverride size: 720x1600\n");
        assert_eq!(overridden.physical, Some((1080, 2400)));
        assert_eq!(overridden.override_size, Some((720, 1600)));
        assert_eq!(overridden.effective(), Some((720, 1600)));

        let none = parse_wm_size("");
        assert_eq!(none.effective(), None);
    }

    #[test]
    fn parses_density_and_device_list() {
        let d = parse_wm_density("Physical density: 640\nOverride density: 480\n");
        assert_eq!(d.physical, Some(640));
        assert_eq!(d.effective(), Some(480));

        let out = "List of devices attached\n\
                   cd198c0  device usb:34603008X product:PHY110 model:PHY110 device:OP565FL1\n\
                   emulator-5554 offline\n\
                   abc123 unauthorized\n\
                   127.0.0.1:5555 device product:emu\n\n";
        assert_eq!(parse_adb_devices(out), vec!["cd198c0", "127.0.0.1:5555"]);
    }
}

#[cfg(test)]
mod phase1_tests {
    use super::*;

    #[test]
    fn parses_phy110_and_foldable_displays() {
        let phy110_disp = r#"    mDisplayId=0
    mBaseDisplayInfo=DisplayInfo{"内置屏幕", displayId 0, displayGroupId 0, FLAG_SECURE, real 1440 x 3168, largest app 1440 x 3168, smallest app 1440 x 3168, rotation 0, state OFF, committedState OFF, type INTERNAL, uniqueId "local:4630946994637926275", app 1440 x 3168, density 640 (515.154 x 509.286) dpi, layerStack 0}
    mOverrideDisplayInfo=DisplayInfo{"内置屏幕", displayId 0, displayGroupId 0, real 1440 x 3168, largest app 3168 x 3168, smallest app 1440 x 1440, rotation 0, state OFF, committedState ON, type INTERNAL, uniqueId "local:4630946994637926275", app 1440 x 3168, density 640 (515.154 x 509.286) dpi, layerStack 0}"#;
        let phy110_sf =
            r#"Display 4630946994637926275 (HWC display 0): port=131 pnpId=QCM displayName="""#;
        let list = parse_displays(phy110_disp, phy110_sf);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, 0);
        assert_eq!(list[0].name, "内置屏幕");
        assert_eq!((list[0].width, list[0].height), (1440, 3168));
        assert_eq!(list[0].density, 640);
        assert_eq!(list[0].state, "ON");
        assert!(list[0].is_default);
        assert_eq!(list[0].physical_id.as_deref(), Some("4630946994637926275"));

        let fold_dump = r#"    mBaseDisplayInfo=DisplayInfo{"Cover screen", displayId 0, real 1080 x 2520, state OFF, app 1080 x 2520, density 480 (420.0 x 420.0) dpi, uniqueId "local:100"}
    mBaseDisplayInfo=DisplayInfo{"Inner screen", displayId 1, real 2208 x 1768, state ON, app 2208 x 1768, density 420 (380.0 x 380.0) dpi, uniqueId "local:101"}"#;
        let fold_sf = "Display 100 (HWC display 0): port=1\nDisplay 101 (HWC display 1): port=2\n";
        let fold = parse_displays(fold_dump, fold_sf);
        assert_eq!(fold.len(), 2);
        assert_eq!(active_display_id(&fold), Some(1));
        assert_eq!((fold[1].width, fold[1].height), (2208, 1768));
        assert_eq!(fold[1].physical_id.as_deref(), Some("101"));
    }

    #[test]
    fn emulator_preset_addresses() {
        assert_eq!(emulator_presets("mumu").unwrap()[0], "127.0.0.1:16384");
        assert_eq!(emulator_presets("ldplayer").unwrap()[0], "127.0.0.1:5555");
        assert_eq!(emulator_presets("nox").unwrap()[0], "127.0.0.1:62001");
        assert_eq!(emulator_presets("bluestacks").unwrap()[0], "127.0.0.1:5555");
        assert!(emulator_presets("127.0.0.1:5555").is_none());
    }
}
