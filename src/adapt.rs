use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wakefulness {
    Awake,
    Dozing,
    Asleep,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenState {
    pub wakefulness: Wakefulness,
    pub display_on: bool,
    pub locked: bool,
}

impl ScreenState {
    pub fn is_awake(&self) -> bool {
        self.display_on && self.wakefulness == Wakefulness::Awake
    }
}

pub fn parse_power_dump(output: &str) -> (Wakefulness, bool) {
    let mut wakefulness = Wakefulness::Unknown;
    let mut display_on = true;
    for line in output.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("mWakefulness=") {
            wakefulness = match v.trim() {
                "Awake" => Wakefulness::Awake,
                "Dozing" => Wakefulness::Dozing,
                "Asleep" => Wakefulness::Asleep,
                _ => Wakefulness::Unknown,
            };
        } else if let Some(v) = line.strip_prefix("Display Power: state=") {
            display_on = matches!(v.trim(), "ON" | "DOZE" | "VR");
        }
    }
    (wakefulness, display_on)
}

pub fn parse_lock_dump(output: &str) -> bool {
    for line in output.lines() {
        let line = line.trim();
        if line == "mDreamingLockscreen=true"
            || line == "isKeyguardShowing=true"
            || line == "mShowingLockscreen=true"
        {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RomFamily {
    MiuiOrHyperOs,
    ColorOs,
    OriginOsOrFuntouch,
    EmuiOrHarmony,
    OneUi,
    Generic,
}

pub fn detect_rom_family(props: &[(String, String)]) -> RomFamily {
    let get = |key: &str| {
        props
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.trim().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let brand = get("ro.product.brand");
    let display = get("ro.build.display.id");
    if !get("ro.miui.ui.version.name").is_empty()
        || !get("ro.mi.os.version.name").is_empty()
        || display.contains("miui")
        || display.contains("hyperos")
        || matches!(brand.as_str(), "xiaomi" | "redmi" | "poco")
    {
        return RomFamily::MiuiOrHyperOs;
    }
    if !get("ro.build.version.oplusrom").is_empty()
        || !get("ro.oplus.version").is_empty()
        || display.contains("coloros")
        || display.contains("oxygenos")
        || matches!(brand.as_str(), "oppo" | "oneplus" | "realme")
    {
        return RomFamily::ColorOs;
    }
    if !get("ro.vivo.os.version").is_empty()
        || !get("ro.vivo.os.build.display.id").is_empty()
        || display.contains("originos")
        || display.contains("funtouch")
        || matches!(brand.as_str(), "vivo" | "iqoo")
    {
        return RomFamily::OriginOsOrFuntouch;
    }
    if !get("ro.build.version.emui").is_empty() || matches!(brand.as_str(), "huawei" | "honor") {
        return RomFamily::EmuiOrHarmony;
    }
    if brand == "samsung" {
        return RomFamily::OneUi;
    }
    RomFamily::Generic
}

pub fn rom_input_hint_for(family: RomFamily) -> String {
    let specific = match family {
        RomFamily::MiuiOrHyperOs => Some(
            "Xiaomi/Redmi/POCO (MIUI/HyperOS): enable \"USB debugging (Security settings)\" (USB 调试（安全设置）) in Developer Options.",
        ),
        RomFamily::ColorOs => Some(
            "OPPO/OnePlus/realme (ColorOS/OxygenOS): in Developer Options enable USB simulated taps and \"Disable permission monitoring\" (USB 模拟点击 / 禁止权限监控).",
        ),
        RomFamily::OriginOsOrFuntouch => Some(
            "vivo/iQOO (OriginOS/Funtouch): enable \"USB simulated clicks\" (USB 模拟点击) in Developer Options.",
        ),
        RomFamily::EmuiOrHarmony => Some(
            "Huawei/Honor: enable \"Allow ADB debugging in charge only mode\" and verify USB input permissions in Developer Options.",
        ),
        _ => None,
    };
    match specific {
        Some(s) => format!(
            "If touches/keys are not reaching the phone, check {s} Also check logcat for INJECT_EVENTS permission denials."
        ),
        None => "If touches/keys are not reaching the phone, check Developer Options for USB input simulation permissions (e.g. \"USB debugging (Security settings)\") and logcat for INJECT_EVENTS denials.".to_owned(),
    }
}

pub fn rom_input_hint(brand: &str) -> String {
    rom_input_hint_for(detect_rom_family(&[(
        "ro.product.brand".to_owned(),
        brand.to_owned(),
    )]))
}

pub fn system_time_to_ntp(t: std::time::SystemTime) -> (u32, u32) {
    let dur = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let msw = (dur.as_secs() as u32).wrapping_add(2_208_988_800);
    let lsw = ((dur.subsec_nanos() as u64) << 32) / 1_000_000_000;
    (msw, lsw as u32)
}

/// RFC 3550 §6.4.1 round-trip time from RR LSR/DLSR against arrival NTP timestamp.
pub fn rtt_ms_from_rtcp(lsr: u32, dlsr: u32, now_ntp_msw: u32, now_ntp_lsw: u32) -> Option<f64> {
    if lsr == 0 {
        return None;
    }
    let now_compact = ((now_ntp_msw & 0xffff) << 16) | (now_ntp_lsw >> 16);
    let elapsed = now_compact.wrapping_sub(lsr).wrapping_sub(dlsr);
    if elapsed > (10 * 65536) {
        return None;
    }
    Some(elapsed as f64 * 1000.0 / 65536.0)
}

pub fn is_injection_failure_log(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    (l.contains("inject_events") && l.contains("permission"))
        || l.contains("securityexception")
        || l.contains("could not inject")
        || l.contains("failed to inject")
        || l.contains("permissionmonitor")
}

/// Flags when actions are dispatched while video is healthy but the screen never changes afterwards.
#[derive(Debug, Default)]
pub struct InputWatchdog {
    pending: Option<(Instant, u64)>,
    warned: bool,
}

impl InputWatchdog {
    pub fn record_action(&mut self, video_seq: u64) {
        if !self.warned {
            self.pending = Some((Instant::now(), video_seq));
        }
    }

    pub fn poll(
        &mut self,
        current_video_seq: u64,
        screen_awake: bool,
        rom_hint: &str,
    ) -> Option<String> {
        let (since, seq_at_action) = self.pending?;
        if current_video_seq != seq_at_action {
            self.pending = None;
            return None;
        }
        if !self.warned && screen_awake && since.elapsed() >= Duration::from_millis(1800) {
            self.warned = true;
            self.pending = None;
            return Some(format!(
                "No screen change observed 1.8s after injecting input. {rom_hint}"
            ));
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlankObservation {
    None,
    RequestKeyframe,
    SecurePage(String),
}

/// Bitstream-level FLAG_SECURE / solid-black detector for H.264 passthrough (no decoder needed).
/// Distinguishes true secure surfaces (solid-black IDR + tiny P-frames) from normal static pages
/// (healthy IDR followed by tiny static P-frames) by probing a fresh keyframe before warning.
#[derive(Debug)]
pub struct BlankStreamDetector {
    window: Vec<usize>,
    total_bytes: usize,
    first_frame: Option<Instant>,
    tiny_since: Option<Instant>,
    last_idr_bytes: Option<usize>,
    solid_idr_count: u32,
    probe_requested: bool,
    blank_active: bool,
}

impl Default for BlankStreamDetector {
    fn default() -> Self {
        Self {
            window: Vec::with_capacity(24),
            total_bytes: 0,
            first_frame: None,
            tiny_since: None,
            last_idr_bytes: None,
            solid_idr_count: 0,
            probe_requested: false,
            blank_active: false,
        }
    }
}

impl BlankStreamDetector {
    pub const WINDOW_LEN: usize = 24;
    pub const MAX_AVG_BYTES: usize = 260;
    pub const MAX_FRAME_BYTES: usize = 600;
    pub const SOLID_IDR_MAX_BYTES: usize = 1_200;
    pub const NORMAL_IDR_MIN_BYTES: usize = 2_000;
    pub const STATIC_PROBE_DELAY: Duration = Duration::from_millis(1500);
    pub const MIN_SUSTAINED_TINY: Duration = Duration::from_millis(1500);

    pub fn reset(&mut self) {
        self.window.clear();
        self.total_bytes = 0;
        self.first_frame = None;
        self.tiny_since = None;
        self.last_idr_bytes = None;
        self.solid_idr_count = 0;
        self.probe_requested = false;
        self.blank_active = false;
    }

    /// Returns an informational observation; never blocks input.
    pub fn observe(&mut self, frame_bytes: usize, keyframe: bool) -> BlankObservation {
        let now = Instant::now();
        if self.first_frame.is_none() {
            self.first_frame = Some(now);
        }
        if keyframe {
            self.last_idr_bytes = Some(frame_bytes);
            self.probe_requested = false;
            if frame_bytes >= Self::NORMAL_IDR_MIN_BYTES {
                self.blank_active = false;
                self.solid_idr_count = 0;
                self.window.clear();
                self.total_bytes = 0;
                self.tiny_since = None;
                return BlankObservation::None;
            } else if frame_bytes < Self::SOLID_IDR_MAX_BYTES {
                self.solid_idr_count += 1;
            } else {
                self.solid_idr_count = 0;
            }
        }

        if frame_bytes < Self::MAX_FRAME_BYTES {
            if self.tiny_since.is_none() {
                self.tiny_since = Some(now);
            }
        } else {
            self.tiny_since = None;
            self.probe_requested = false;
        }

        if self.window.len() >= Self::WINDOW_LEN {
            if let Some(old) = self.window.first().copied() {
                self.total_bytes = self.total_bytes.saturating_sub(old);
            }
        }
        self.window.push(frame_bytes);
        self.total_bytes += frame_bytes;
        if self.window.len() > Self::WINDOW_LEN {
            self.window.remove(0);
        }
        if self.window.len() < Self::WINDOW_LEN {
            return BlankObservation::None;
        }

        let avg = self.total_bytes / self.window.len();
        let max = self.window.iter().copied().max().unwrap_or(0);
        if avg >= Self::MAX_AVG_BYTES || max >= Self::MAX_FRAME_BYTES {
            if avg > 1_000 {
                self.blank_active = false;
            }
            return BlankObservation::None;
        }

        if self.blank_active {
            return BlankObservation::None;
        }

        let tiny_elapsed = self.tiny_since.map(|t| t.elapsed()).unwrap_or_default();
        let has_solid_idr_evidence = self.solid_idr_count > 0
            || matches!(self.last_idr_bytes, Some(b) if b < Self::SOLID_IDR_MAX_BYTES)
            || self.last_idr_bytes.is_none();

        if has_solid_idr_evidence {
            let required = if self.last_idr_bytes.is_some() {
                Self::MIN_SUSTAINED_TINY
            } else {
                Duration::from_secs(4)
            };
            if tiny_elapsed >= required {
                self.blank_active = true;
                let idr_desc = self
                    .last_idr_bytes
                    .map(|b| format!("{b}B"))
                    .unwrap_or_else(|| "none".to_owned());
                return BlankObservation::SecurePage(format!(
                    "检测到系统禁止投屏的安全页面（如密码/支付页），请手动输入，页面恢复后会话自动继续 (FLAG_SECURE: avg={avg}B over {} frames, IDR={idr_desc})",
                    self.window.len()
                ));
            }
            return BlankObservation::None;
        }

        if tiny_elapsed >= Self::STATIC_PROBE_DELAY && !self.probe_requested {
            self.probe_requested = true;
            return BlankObservation::RequestKeyframe;
        }
        BlankObservation::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rom_hints_cover_major_chinese_oems() {
        assert!(rom_input_hint("Xiaomi").contains("Security settings"));
        assert!(rom_input_hint("Redmi").contains("USB 调试（安全设置）"));
        assert!(rom_input_hint("POCO").contains("Security settings"));
        assert!(rom_input_hint("OPPO").contains("禁止权限监控"));
        assert!(rom_input_hint("OnePlus").contains("USB 模拟点击"));
        assert!(rom_input_hint("realme").contains("Disable permission monitoring"));
        assert!(rom_input_hint("vivo").contains("USB 模拟点击"));
        assert!(rom_input_hint("iQOO").contains("USB simulated clicks"));
        assert!(rom_input_hint("Google").contains("INJECT_EVENTS"));

        assert!(is_injection_failure_log(
            "java.lang.SecurityException: Injecting to another application requires INJECT_EVENTS permission"
        ));
        assert!(is_injection_failure_log(
            "[server] ERROR: Could not inject input event"
        ));
        assert!(!is_injection_failure_log(
            "[server] INFO: Device: OPPO PHY110"
        ));
    }

    #[test]
    fn parses_power_and_lock_state() {
        let (w, on) = parse_power_dump("  mWakefulness=Dozing\nDisplay Power: state=OFF\n");
        assert_eq!(w, Wakefulness::Dozing);
        assert!(!on);
        let (w2, on2) = parse_power_dump("mWakefulness=Awake\nDisplay Power: state=ON\n");
        assert_eq!(w2, Wakefulness::Awake);
        assert!(on2);
        assert!(parse_lock_dump(
            "mShowingDream=false\nisKeyguardShowing=true\n"
        ));
        assert!(parse_lock_dump("mDreamingLockscreen=true\n"));
        assert!(!parse_lock_dump(
            "isKeyguardShowing=false\nmDreamingLockscreen=false\n"
        ));
    }

    #[test]
    fn blank_detector_distinguishes_static_page_from_secure_black_surface() {
        let mut normal = BlankStreamDetector::default();
        assert_eq!(normal.observe(18_000, true), BlankObservation::None);
        for _ in 0..30 {
            assert_eq!(normal.observe(18_000, false), BlankObservation::None);
        }

        // Static input page: healthy IDR followed by tiny P-frames (e.g. 257B) must NOT warn;
        // it requests one verification keyframe, and a healthy probe IDR resets the window.
        let mut static_page = BlankStreamDetector {
            tiny_since: Some(Instant::now() - Duration::from_secs(5)),
            ..Default::default()
        };
        assert_eq!(static_page.observe(14_000, true), BlankObservation::None);
        static_page.tiny_since = Some(Instant::now() - Duration::from_secs(5));
        let mut probes = 0;
        for _ in 0..40 {
            match static_page.observe(257, false) {
                BlankObservation::RequestKeyframe => probes += 1,
                BlankObservation::SecurePage(msg) => {
                    panic!("static input page must not trigger FLAG_SECURE: {msg}")
                }
                BlankObservation::None => {}
            }
        }
        assert_eq!(probes, 1, "should probe a fresh IDR at most once");
        assert_eq!(static_page.observe(9_500, true), BlankObservation::None);
        for _ in 0..24 {
            assert_ne!(
                static_page.observe(257, false),
                BlankObservation::RequestKeyframe,
                "no new probe until another sustained static window"
            );
        }

        // True FLAG_SECURE page (e.g. WeChat password): solid-black IDR + tiny P-frames warns once.
        let mut secure = BlankStreamDetector::default();
        assert_eq!(secure.observe(240, true), BlankObservation::None);
        secure.tiny_since = Some(Instant::now() - Duration::from_secs(2));
        let mut got = None;
        for i in 0..30 {
            if let BlankObservation::SecurePage(w) = secure.observe(30 + (i % 8), false) {
                got = Some(w);
                break;
            }
        }
        let msg = got.expect("expected FLAG_SECURE warning for solid-black IDR");
        assert!(msg.contains(
            "检测到系统禁止投屏的安全页面（如密码/支付页），请手动输入，页面恢复后会话自动继续"
        ));
        assert_eq!(secure.observe(35, false), BlankObservation::None);

        // Recovery: a healthy IDR clears the state so a later secure page warns again.
        assert_eq!(secure.observe(11_000, true), BlankObservation::None);
        assert_eq!(secure.observe(210, true), BlankObservation::None);
        secure.tiny_since = Some(Instant::now() - Duration::from_secs(2));
        let mut warned_again = false;
        for _ in 0..30 {
            if matches!(secure.observe(28, false), BlankObservation::SecurePage(_)) {
                warned_again = true;
                break;
            }
        }
        assert!(warned_again);
    }

    #[test]
    fn input_watchdog_warns_once_when_screen_never_changes() {
        let mut wd = InputWatchdog::default();
        wd.record_action(10);
        wd.pending = Some((Instant::now() - Duration::from_secs(2), 10));
        assert!(wd.poll(11, true, "OPPO").is_none());
        wd.record_action(11);
        wd.pending = Some((Instant::now() - Duration::from_secs(2), 11));
        let hint = wd
            .poll(11, true, &rom_input_hint("OPPO"))
            .expect("watchdog warning");
        assert!(hint.contains("禁止权限监控"));
        wd.record_action(11);
        assert!(wd.poll(11, true, &rom_input_hint("OPPO")).is_none());
    }
}

#[cfg(test)]
mod phase1_tests {
    use super::*;

    #[test]
    fn detects_rom_families_from_oem_properties() {
        let p = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(
            detect_rom_family(&[
                p("ro.product.brand", "Xiaomi"),
                p("ro.mi.os.version.name", "OS3.0")
            ]),
            RomFamily::MiuiOrHyperOs
        );
        assert_eq!(
            detect_rom_family(&[p("ro.miui.ui.version.name", "V816")]),
            RomFamily::MiuiOrHyperOs
        );
        assert_eq!(
            detect_rom_family(&[
                p("ro.product.brand", "OPPO"),
                p("ro.build.version.oplusrom", "16.0")
            ]),
            RomFamily::ColorOs
        );
        assert_eq!(
            detect_rom_family(&[
                p("ro.product.brand", "OnePlus"),
                p("ro.build.display.id", "OxygenOS 16")
            ]),
            RomFamily::ColorOs
        );
        assert_eq!(
            detect_rom_family(&[
                p("ro.product.brand", "vivo"),
                p("ro.vivo.os.version", "5.0")
            ]),
            RomFamily::OriginOsOrFuntouch
        );
        assert_eq!(
            detect_rom_family(&[p("ro.vivo.os.build.display.id", "Funtouch OS 15")]),
            RomFamily::OriginOsOrFuntouch
        );
        assert_eq!(
            detect_rom_family(&[
                p("ro.product.brand", "Google"),
                p("ro.build.display.id", "AP4A")
            ]),
            RomFamily::Generic
        );
    }

    #[test]
    fn computes_rtcp_rtt() {
        let (msw, lsw) =
            system_time_to_ntp(std::time::UNIX_EPOCH + Duration::from_secs(3_900_000_000));
        let compact = ((msw & 0xffff) << 16) | (lsw >> 16);
        let lsr = compact - 6554; // ~100.1ms in 1/65536s units
        let rtt = rtt_ms_from_rtcp(lsr, 0, msw, lsw).unwrap();
        assert!((rtt - 100.1).abs() < 1.0, "rtt={rtt}");
        assert!(rtt_ms_from_rtcp(0, 0, msw, lsw).is_none());
    }
}
