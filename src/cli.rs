use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

#[derive(Debug, Parser)]
#[command(
    name = "skyiphone",
    version,
    about = "Control any Android phone or emulator in real time with ChatGPT Skydive using voice or text"
)]
pub struct Cli {
    /// Path to auth JSON (overrides ~/.skyiphone/auth.json)
    #[arg(long, global = true, env = "SKYIPHONE_AUTH_FILE")]
    pub auth_file: Option<PathBuf>,

    /// Path to adb executable (falls back to PATH, SKYIPHONE_ADB, then MuMu tools)
    #[arg(long, global = true, env = "SKYIPHONE_ADB_OVERRIDE")]
    pub adb: Option<PathBuf>,

    /// Skydive realtime endpoint URL
    #[arg(
        long,
        global = true,
        env = "SKYIPHONE_SD_URL",
        default_value = "https://chatgpt.com/realtime/sd",
        hide = true
    )]
    pub sd_url: String,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Sign in with ChatGPT (browser by default, --manual for SSH, or --import-codex)
    Login(LoginArgs),
    /// Sign out and remove saved skyiphone credentials (~/.skyiphone/auth.json)
    Logout,
    /// List connected Android devices and their streaming resolutions
    Devices(DevicesArgs),
    /// Pair with an Android 11+ device over wireless debugging (prompts for pairing code)
    Pair(PairArgs),
    /// Connect to a wireless ADB endpoint (<ip:port> or emulator preset: mumu|ldplayer|nox|bluestacks)
    Connect(ConnectArgs),
    /// Inject an Android navigation gesture (back|home|recents|notifications) for debugging
    Nav(NavArgs),
    /// Launch an app by package name or common alias (e.g. 微信, camera, settings)
    Open(OpenArgs),
    /// Run a stdio Model Context Protocol (MCP) server exposing phone tools to AI agents
    #[command(subcommand_negates_reqs = true)]
    Mcp(McpArgs),
    /// Start a real-time voice/text control session
    Run(RunArgs),
    /// Run a local HTTP API that submits text tasks and returns action logs
    Serve(ServeArgs),
    /// Check login, adb, devices, scrcpy cache, and environment; print actionable fixes
    Doctor(DoctorArgs),
    /// One-command setup and launch: auto-login, adb/emulator connect, cleanup, and run
    Up(UpArgs),
    /// Show background (`up --daemon`) sessions
    Status(StatusArgs),
    /// Stop background (`up --daemon`) sessions
    Stop(StopArgs),
    /// Install the bundled skyiphone skill for AI coding agents
    Skill(SkillArgs),
}

#[derive(Debug, clap::Args)]
pub struct OpenArgs {
    /// App package name or alias (微信/wechat, 支付宝/alipay, 相机/camera, 设置/settings, ...)
    pub app: String,

    /// Device serial (auto-selected when exactly one device is online)
    #[arg(long, short = 'd')]
    pub device: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct McpArgs {
    #[command(subcommand)]
    pub command: Option<McpCommand>,

    /// Enable UIAutomator clickable-element context in start_session by default
    #[arg(long)]
    pub uiautomator: bool,

    /// Capture phone audio in start_session by default (Android 11+)
    #[arg(long)]
    pub phone_audio: bool,

    /// Default voice microphone source in start_session: computer or phone (Android 11+)
    #[arg(long, value_enum, default_value_t = MicSource::Computer)]
    pub mic: MicSource,
}

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Install or print MCP client configuration for Codex, Claude Code, or Cursor
    Install(McpInstallArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpAgent {
    Codex,
    Claude,
    Cursor,
}

#[derive(Debug, clap::Args)]
pub struct McpInstallArgs {
    /// Target MCP client
    #[arg(long, value_enum, default_value_t = McpAgent::Codex)]
    pub agent: McpAgent,

    /// Print the configuration snippet to stdout without writing files
    #[arg(long)]
    pub print: bool,

    /// Target directory (for Codex config.toml or Claude/Cursor .mcp.json)
    #[arg(long)]
    pub dir: Option<PathBuf>,
}

#[derive(Debug, clap::Args)]
pub struct DoctorArgs {
    /// Output structured JSON for AI agents and scripts
    #[arg(long)]
    pub json: bool,

    /// Target a specific device serial for device-state checks
    #[arg(long, short = 'd')]
    pub device: Option<String>,

    /// Download and verify scrcpy-server into the local cache if missing
    #[arg(long)]
    pub prefetch: bool,

    /// Clean up leftover scrcpy app_process on the device and stale local adb forwards
    #[arg(long)]
    pub fix: bool,
}

#[derive(Debug, clap::Args)]
#[allow(clippy::struct_excessive_bools)]
pub struct UpArgs {
    /// Device serial (auto-selected when exactly one device is online)
    #[arg(long, short = 'd')]
    pub device: Option<String>,

    /// Text instruction to send once the session is ready
    #[arg(long, conflicts_with = "voice")]
    pub text: Option<String>,

    /// Capture microphone audio (--mic computer|phone) and stream Opus at 48 kHz
    #[arg(long)]
    pub voice: bool,

    /// Voice microphone source: computer (default) or phone (Android 11+ device mic via scrcpy; mutually exclusive with --phone-audio)
    #[arg(long, value_enum, default_value_t = MicSource::Computer)]
    pub mic: MicSource,

    /// Run the session in the background (manage with `skyiphone status` / `skyiphone stop`)
    #[arg(long)]
    pub daemon: bool,

    /// Run full doctor checks and auto-fix recoverable issues before starting
    #[arg(long)]
    pub fix: bool,

    /// Import existing Codex CLI credentials automatically when not logged in
    #[arg(long)]
    pub import_codex: bool,

    /// Exit automatically when the model issues computer.stop
    #[arg(long)]
    pub once: bool,

    /// Maximum session duration in seconds before graceful shutdown
    #[arg(long)]
    pub max_duration: Option<f64>,

    /// Disable automatic fallback to H.265 when H.264 fails
    #[arg(long)]
    pub no_codec_fallback: bool,

    /// Attach compact UIAutomator clickable-element context to text instructions
    #[arg(long)]
    pub uiautomator: bool,

    /// Capture device audio output (Android 11+ Opus) and mix into WebRTC uplink (mutually exclusive with --mic phone)
    #[arg(long)]
    pub phone_audio: bool,

    /// Model reasoning effort
    #[arg(long, value_enum, default_value_t = ReasoningEffort::Low)]
    pub reasoning: ReasoningEffort,

    /// Skydive speed tier: default (sd-fast) or ultrafast (sd-ultrafast, lower latency, up to 10x quota usage)
    #[arg(long, value_enum, default_value_t = SpeedTier::Default)]
    pub speed: SpeedTier,

    /// Custom Skydive session.model slug overriding --speed (must match ^[a-z0-9][a-z0-9_-]{0,63}$)
    #[arg(long, value_parser = parse_model_slug)]
    pub model: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct StatusArgs {
    /// Show only this device serial
    #[arg(long, short = 'd')]
    pub device: Option<String>,

    /// Output background session status as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, clap::Args)]
pub struct StopArgs {
    /// Stop the background session for this device serial
    #[arg(long, short = 'd', conflicts_with = "all")]
    pub device: Option<String>,

    /// Stop all background sessions
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SkillAgent {
    Codex,
    Claude,
    Agents,
    All,
}

#[derive(Debug, clap::Args)]
pub struct SkillArgs {
    #[command(subcommand)]
    pub command: SkillCommand,
}

#[derive(Debug, Subcommand)]
pub enum SkillCommand {
    /// Install the bundled skyiphone SKILL.md into AI agent skill directories
    Install(SkillInstallArgs),
}

#[derive(Debug, clap::Args)]
pub struct SkillInstallArgs {
    /// Target agent(s); `all` installs into every existing agent root (~/.codex, ~/.claude, ~/.agents)
    #[arg(long, value_enum, default_value_t = SkillAgent::All)]
    pub agent: SkillAgent,

    /// Custom target directory (skill dir, skills root, or agent home)
    #[arg(long)]
    pub dir: Option<PathBuf>,

    /// Print the bundled SKILL.md to stdout without writing files
    #[arg(long)]
    pub print: bool,

    /// Overwrite an existing SKILL.md
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, clap::Args)]
pub struct PairArgs {
    /// Wireless debugging pairing endpoint shown on the phone (ip:pair_port)
    pub endpoint: String,

    /// 6-digit pairing code (prompted without echo when omitted)
    #[arg(long, env = "SKYIPHONE_PAIR_CODE")]
    pub code: Option<String>,

    /// Also connect to <ip:connect_port> after pairing succeeds
    #[arg(long)]
    pub connect: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct ConnectArgs {
    /// Target <ip:port> or emulator preset (mumu, ldplayer, nox, bluestacks)
    pub target: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum NavAction {
    Back,
    Home,
    Recents,
    Notifications,
    Pinch,
    Fling,
}

#[derive(Debug, clap::Args)]
pub struct NavArgs {
    #[arg(value_enum)]
    pub action: NavAction,

    /// Device serial (auto-selected when exactly one device is online)
    #[arg(long, short = 'd')]
    pub device: Option<String>,

    /// Logical display ID to target
    #[arg(long)]
    pub display: Option<u32>,

    /// Use gesture-navigation swipe (default) instead of keyevents where applicable
    #[arg(long, num_args = 0..=1, default_value_t = true, default_missing_value = "true")]
    pub gesture: bool,
}

#[derive(Debug, clap::Args)]
pub struct LoginArgs {
    /// Import existing Codex CLI credentials instead of opening a browser (default: ~/.codex/auth.json)
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "-",
        conflicts_with_all = ["manual", "status"]
    )]
    pub import_codex: Option<PathBuf>,

    /// Do not open a browser; print the URL and paste the localhost callback URL back here
    #[arg(long, conflicts_with = "status")]
    pub manual: bool,

    /// Sign in again even if valid credentials already exist
    #[arg(long, conflicts_with = "status")]
    pub force: bool,

    /// Show current sign-in status, plan, expiry, and credentials path (exits non-zero if signed out)
    #[arg(long)]
    pub status: bool,

    /// OAuth authorization endpoint
    #[arg(
        long,
        default_value = "https://auth.openai.com/oauth/authorize",
        hide = true
    )]
    pub authorize_url: String,

    /// OAuth token endpoint
    #[arg(
        long,
        default_value = "https://auth.openai.com/oauth/token",
        hide = true
    )]
    pub token_url: String,

    /// Local OAuth callback port
    #[arg(long, default_value_t = 1455, hide = true)]
    pub callback_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DevicePlatform {
    All,
    Android,
    Ios,
}

#[derive(Debug, clap::Args)]
pub struct DevicesArgs {
    /// Target long edge in pixels for the video stream
    #[arg(long, default_value_t = 1056)]
    pub max_long_edge: u32,

    /// Filter listed devices by platform (iOS requires `--features ios`)
    #[arg(long, value_enum, default_value_t = DevicePlatform::All)]
    pub platform: DevicePlatform,

    /// Output device information as JSON
    #[arg(long)]
    pub json: bool,

    /// Enumerate logical/physical displays for each device
    #[arg(long)]
    pub displays: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum MicSource {
    #[default]
    Computer,
    Phone,
}

impl MicSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Computer => "computer",
            Self::Phone => "phone",
        }
    }

    pub fn parse_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "computer" => Some(Self::Computer),
            "phone" => Some(Self::Phone),
            _ => None,
        }
    }
}

impl std::fmt::Display for MicSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const IOS_PHONE_MIC_ERROR: &str =
    "iOS 暂不支持采集手机麦克风，请使用 `--mic computer` (phone microphone capture is not supported on iOS; use `--mic computer`)";

pub const MIC_PHONE_AUDIO_CONFLICT_ERROR: &str =
    "`--mic phone` and `--phone-audio` cannot be used together: scrcpy captures one phone audio source per session. Use `--mic phone` for the phone microphone, `--phone-audio` (with `--mic computer`) to mix computer mic + phone playback, or `--mic computer` alone.";

pub fn validate_audio_sources(mic: MicSource, phone_audio: bool) -> Result<(), String> {
    if mic == MicSource::Phone && phone_audio {
        return Err(MIC_PHONE_AUDIO_CONFLICT_ERROR.to_owned());
    }
    Ok(())
}

pub fn validate_run_args(args: &RunArgs) -> Result<(), String> {
    if args.ios && args.mic == MicSource::Phone {
        return Err(IOS_PHONE_MIC_ERROR.to_owned());
    }
    validate_audio_sources(args.mic, args.phone_audio)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum SpeedTier {
    #[default]
    Default,
    Ultrafast,
}

impl SpeedTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Ultrafast => "ultrafast",
        }
    }

    pub fn model_slug(self) -> &'static str {
        match self {
            Self::Default => crate::skydive::handshake::DEFAULT_MODEL,
            Self::Ultrafast => crate::skydive::handshake::ULTRAFAST_MODEL,
        }
    }

    pub fn parse_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "fast" | "sd-fast" => Some(Self::Default),
            "ultrafast" | "sd-ultrafast" => Some(Self::Ultrafast),
            _ => None,
        }
    }
}

pub fn parse_model_slug(raw: &str) -> Result<String, String> {
    if crate::skydive::handshake::is_valid_model_slug(raw) {
        Ok(raw.to_owned())
    } else {
        Err(format!(
            "invalid model slug {raw:?}: must match ^[a-z0-9][a-z0-9_-]{{0,63}}$"
        ))
    }
}

pub fn resolve_model(speed: SpeedTier, model_override: Option<&str>) -> String {
    model_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| speed.model_slug())
        .to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Xhigh,
}

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct RunArgs {
    /// Device serial(s); repeat `--device A --device B` to control multiple devices concurrently
    #[arg(long, short = 'd')]
    pub device: Option<Vec<String>>,

    /// Target an iOS simulator or physical iPhone (`--features ios`, WebDriverAgent required for touch)
    #[arg(long)]
    pub ios: bool,

    /// WebDriverAgent HTTP base URL for iOS control (defaults to SKYIPHONE_WDA_URL or http://127.0.0.1:8100)
    #[arg(long, env = "SKYIPHONE_WDA_URL")]
    pub wda_url: Option<String>,

    /// Text instruction to send once the session is ready
    #[arg(long)]
    pub text: Option<String>,

    /// Capture microphone audio (--mic computer|phone) and stream Opus at 48 kHz
    #[arg(long)]
    pub voice: bool,

    /// Voice microphone source: computer (default) or phone (Android 11+ device mic via scrcpy; mutually exclusive with --phone-audio)
    #[arg(long, value_enum, default_value_t = MicSource::Computer)]
    pub mic: MicSource,

    /// Target long edge in pixels for the video stream
    #[arg(long, default_value_t = 1056)]
    pub max_long_edge: u32,

    /// Maximum video frame rate (defaults: USB 24 fps, wireless 15 fps)
    #[arg(long)]
    pub fps: Option<u32>,

    /// Video bitrate in bits per second (defaults: USB 4000000, wireless 2000000)
    #[arg(long)]
    pub bitrate: Option<u32>,

    /// Logical display ID to capture (auto-follows active display on foldables when omitted)
    #[arg(long)]
    pub display: Option<u32>,

    /// Video codec: Skydive (/realtime/sd) currently negotiates H.264 only; h265 is for --dry-run or endpoints that negotiate H.265 in their SDP answer
    #[arg(long, value_enum, default_value_t = crate::scrcpy::VideoCodec::H264)]
    pub video_codec: crate::scrcpy::VideoCodec,

    /// Disable automatic H.265 fallback when H.264 stalls (auto-fallback only switches if the remote SDP answer negotiated H.265; otherwise H.264 capture is restarted)
    #[arg(long)]
    pub no_codec_fallback: bool,

    /// Model reasoning effort
    #[arg(long, value_enum, default_value_t = ReasoningEffort::Low)]
    pub reasoning: ReasoningEffort,

    /// Skydive speed tier: default (sd-fast) or ultrafast (sd-ultrafast, lower latency, up to 10x quota usage)
    #[arg(long, value_enum, default_value_t = SpeedTier::Default)]
    pub speed: SpeedTier,

    /// Custom Skydive session.model slug overriding --speed (must match ^[a-z0-9][a-z0-9_-]{0,63}$)
    #[arg(long, value_parser = parse_model_slug)]
    pub model: Option<String>,

    /// Computer platform reported to Skydive (must be macos or windows)
    #[arg(long, value_parser = ["macos", "windows"], default_value = "macos", hide = true)]
    pub platform: String,

    /// Exit automatically when the model issues computer.stop
    #[arg(long)]
    pub once: bool,

    /// Maximum session duration in seconds before graceful shutdown
    #[arg(long)]
    pub max_duration: Option<f64>,

    /// Reconnect strategy on disconnect (defaults to `never` with --once, otherwise `always`)
    #[arg(long, value_enum)]
    pub reconnect_policy: Option<crate::reconnect::ReconnectPolicy>,

    /// Maximum automatic reconnect attempts
    #[arg(long, default_value_t = 6)]
    pub max_retries: u32,

    /// Disable RTCP-driven adaptive bitrate/fps adjustments
    #[arg(long)]
    pub no_adaptive_bitrate: bool,

    /// Connect to the phone's scrcpy stream, measure FPS, and exit without contacting OpenAI
    #[arg(long)]
    pub dry_run: bool,

    /// Duration of a --dry-run capture in seconds
    #[arg(long, default_value_t = 3.0)]
    pub dry_run_secs: f64,

    /// Warn when the video stream looks blank/FLAG_SECURE (pass `--secure-hint false` to disable)
    #[arg(long, num_args = 0..=1, default_value_t = true, default_missing_value = "true")]
    pub secure_hint: bool,

    /// Do not restore the previous device clipboard after non-ASCII paste
    #[arg(long)]
    pub no_clipboard_restore: bool,

    /// Attach compact UIAutomator clickable-element context to text instructions
    #[arg(long)]
    pub uiautomator: bool,

    /// Capture device audio output (Android 11+ Opus) and mix into WebRTC uplink (mutually exclusive with --mic phone)
    #[arg(long)]
    pub phone_audio: bool,
}

#[derive(Debug, clap::Args)]
pub struct ServeArgs {
    /// Address to bind the local HTTP API
    #[arg(long, default_value = "127.0.0.1:8787")]
    pub addr: SocketAddr,

    /// Device serial (auto-selected when exactly one device is online)
    #[arg(long, short = 'd')]
    pub device: Option<String>,

    /// Target long edge in pixels for the video stream
    #[arg(long, default_value_t = 1056)]
    pub max_long_edge: u32,

    /// Maximum video frame rate (defaults: USB 24 fps, wireless 15 fps)
    #[arg(long)]
    pub fps: Option<u32>,

    /// Video bitrate in bits per second (defaults: USB 4000000, wireless 2000000)
    #[arg(long)]
    pub bitrate: Option<u32>,

    /// Logical display ID to capture
    #[arg(long)]
    pub display: Option<u32>,

    /// Video codec (Skydive currently negotiates H.264 only; h265 requires an endpoint that negotiates H.265 in its SDP answer)
    #[arg(long, value_enum, default_value_t = crate::scrcpy::VideoCodec::H264)]
    pub video_codec: crate::scrcpy::VideoCodec,

    /// Model reasoning effort
    #[arg(long, value_enum, default_value_t = ReasoningEffort::Low)]
    pub reasoning: ReasoningEffort,

    /// Skydive speed tier: default (sd-fast) or ultrafast (sd-ultrafast, lower latency, up to 10x quota usage)
    #[arg(long, value_enum, default_value_t = SpeedTier::Default)]
    pub speed: SpeedTier,

    /// Custom Skydive session.model slug overriding --speed (must match ^[a-z0-9][a-z0-9_-]{0,63}$)
    #[arg(long, value_parser = parse_model_slug)]
    pub model: Option<String>,

    /// Warn when the video stream looks blank/FLAG_SECURE
    #[arg(long, num_args = 0..=1, default_value_t = true, default_missing_value = "true")]
    pub secure_hint: bool,

    /// Do not restore the previous device clipboard after non-ASCII paste
    #[arg(long)]
    pub no_clipboard_restore: bool,

    /// Attach compact UIAutomator clickable-element context to text instructions
    #[arg(long)]
    pub uiautomator: bool,

    /// Capture device audio output (Android 11+ Opus) and mix into WebRTC uplink (mutually exclusive with --mic phone)
    #[arg(long)]
    pub phone_audio: bool,

    /// Default voice microphone source for tasks: computer or phone (Android 11+; mutually exclusive with --phone-audio when phone)
    #[arg(long, value_enum, default_value_t = MicSource::Computer)]
    pub mic: MicSource,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_login_modes_status_and_logout() {
        let cli = Cli::try_parse_from(["skyiphone", "login"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Login(LoginArgs {
                import_codex: None,
                manual: false,
                force: false,
                status: false,
                ..
            })
        ));

        let cli = Cli::try_parse_from(["skyiphone", "login", "--manual", "--force"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Login(LoginArgs {
                manual: true,
                force: true,
                ..
            })
        ));

        let cli = Cli::try_parse_from(["skyiphone", "login", "--status"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Login(LoginArgs { status: true, .. })
        ));

        let cli = Cli::try_parse_from(["skyiphone", "login", "--import-codex", "/tmp/codex.json"])
            .unwrap();
        assert!(matches!(
            cli.command,
            Command::Login(LoginArgs {
                import_codex: Some(ref p),
                ..
            }) if p == &PathBuf::from("/tmp/codex.json")
        ));

        assert!(Cli::try_parse_from(["skyiphone", "login", "--status", "--manual"]).is_err());
        assert!(Cli::try_parse_from(["skyiphone", "login", "--status", "--force"]).is_err());
        assert!(Cli::try_parse_from(["skyiphone", "login", "--manual", "--import-codex"]).is_err());

        let cli =
            Cli::try_parse_from(["skyiphone", "logout", "--auth-file", "/tmp/a.json"]).unwrap();
        assert!(matches!(cli.command, Command::Logout));
        assert_eq!(cli.auth_file, Some(PathBuf::from("/tmp/a.json")));
    }

    #[test]
    fn parses_login_devices_run_and_serve_flags() {
        let cli = Cli::try_parse_from(["skyiphone", "login", "--import-codex"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Login(LoginArgs {
                import_codex: Some(_),
                ..
            })
        ));

        let cli = Cli::try_parse_from([
            "skyiphone",
            "--auth-file",
            "/tmp/custom-auth.json",
            "run",
            "--device",
            "cd198c0",
            "--text",
            "open settings",
            "--voice",
            "--max-long-edge",
            "1056",
            "--fps",
            "20",
            "--bitrate",
            "3000000",
            "--reasoning",
            "xhigh",
        ])
        .unwrap();
        assert_eq!(cli.auth_file, Some(PathBuf::from("/tmp/custom-auth.json")));
        match cli.command {
            Command::Run(r) => {
                assert_eq!(r.device, Some(vec!["cd198c0".to_owned()]));
                assert_eq!(r.text.as_deref(), Some("open settings"));
                assert!(r.voice);
                assert_eq!(r.max_long_edge, 1056);
                assert_eq!(r.fps, Some(20));
                assert_eq!(r.bitrate, Some(3_000_000));
                assert_eq!(r.reasoning, ReasoningEffort::Xhigh);
            }
            _ => panic!("expected run"),
        }

        for r in ["low", "medium", "high", "xhigh"] {
            assert!(ReasoningEffort::from_str(r, false).is_ok());
        }
        assert!(ReasoningEffort::from_str("ultra", false).is_err());

        let cli = Cli::try_parse_from(["skyiphone", "serve", "--addr", "127.0.0.1:8787"]).unwrap();
        assert!(matches!(cli.command, Command::Serve(_)));

        let cli = Cli::try_parse_from([
            "skyiphone",
            "run",
            "--secure-hint",
            "false",
            "--no-clipboard-restore",
        ])
        .unwrap();
        match cli.command {
            Command::Run(r) => {
                assert!(!r.secure_hint);
                assert!(r.no_clipboard_restore);
                assert!(!r.no_codec_fallback);
                assert_eq!(r.video_codec, crate::scrcpy::VideoCodec::H264);
            }
            _ => panic!("expected run"),
        }

        let cli = Cli::try_parse_from(["skyiphone", "run", "--no-codec-fallback"]).unwrap();
        match cli.command {
            Command::Run(r) => assert!(r.no_codec_fallback),
            _ => panic!("expected run"),
        }
    }

    #[test]
    fn parses_speed_and_model_flags_and_validates_slug() {
        let cli = Cli::try_parse_from(["skyiphone", "run"]).unwrap();
        match cli.command {
            Command::Run(r) => {
                assert_eq!(r.speed, SpeedTier::Default);
                assert_eq!(r.model, None);
                assert_eq!(resolve_model(r.speed, r.model.as_deref()), "sd-fast");
            }
            _ => panic!("expected run"),
        }

        let cli = Cli::try_parse_from(["skyiphone", "run", "--speed", "ultrafast"]).unwrap();
        match cli.command {
            Command::Run(r) => {
                assert_eq!(r.speed, SpeedTier::Ultrafast);
                assert_eq!(resolve_model(r.speed, r.model.as_deref()), "sd-ultrafast");
            }
            _ => panic!("expected run"),
        }

        let cli = Cli::try_parse_from([
            "skyiphone",
            "run",
            "--speed",
            "ultrafast",
            "--model",
            "sd-custom_2",
        ])
        .unwrap();
        match cli.command {
            Command::Run(r) => {
                assert_eq!(r.model.as_deref(), Some("sd-custom_2"));
                assert_eq!(resolve_model(r.speed, r.model.as_deref()), "sd-custom_2");
            }
            _ => panic!("expected run"),
        }

        let cli = Cli::try_parse_from([
            "skyiphone",
            "serve",
            "--speed",
            "ultrafast",
            "--model",
            "sd-serve_1",
        ])
        .unwrap();
        match cli.command {
            Command::Serve(s) => {
                assert_eq!(s.speed, SpeedTier::Ultrafast);
                assert_eq!(resolve_model(s.speed, s.model.as_deref()), "sd-serve_1");
            }
            _ => panic!("expected serve"),
        }

        for sub in ["run", "up", "serve"] {
            for bad in ["-bad", "SD-FAST", "sd.fast", ""] {
                assert!(
                    Cli::try_parse_from(["skyiphone", sub, "--model", bad]).is_err(),
                    "expected invalid --model {bad:?} on {sub} to be rejected"
                );
            }
        }
    }
}

#[cfg(test)]
mod phase1_tests {
    use super::*;

    #[test]
    fn parses_phase1_commands_and_flags() {
        let cli = Cli::try_parse_from(["skyiphone", "pair", "192.168.1.5:39127"]).unwrap();
        assert!(
            matches!(cli.command, Command::Pair(PairArgs { endpoint, code: None, .. }) if endpoint == "192.168.1.5:39127")
        );

        let cli = Cli::try_parse_from(["skyiphone", "connect", "mumu"]).unwrap();
        assert!(
            matches!(cli.command, Command::Connect(ConnectArgs { target }) if target == "mumu")
        );

        let cli = Cli::try_parse_from(["skyiphone", "devices", "--displays"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Devices(DevicesArgs { displays: true, .. })
        ));

        let cli = Cli::try_parse_from([
            "skyiphone",
            "nav",
            "recents",
            "--device",
            "cd198c0",
            "--display",
            "1",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Nav(NavArgs {
                action: NavAction::Recents,
                display: Some(1),
                ..
            })
        ));

        let cli = Cli::try_parse_from([
            "skyiphone",
            "run",
            "--text",
            "open camera",
            "--once",
            "--max-duration",
            "45",
            "--display",
            "0",
            "--video-codec",
            "h265",
            "--reconnect-policy",
            "scrcpy-only",
        ])
        .unwrap();
        match cli.command {
            Command::Run(r) => {
                assert!(r.once);
                assert_eq!(r.max_duration, Some(45.0));
                assert_eq!(r.display, Some(0));
                assert_eq!(r.video_codec, crate::scrcpy::VideoCodec::H265);
                assert_eq!(r.fps, None);
                assert_eq!(r.bitrate, None);
                assert_eq!(
                    r.reconnect_policy,
                    Some(crate::reconnect::ReconnectPolicy::ScrcpyOnly)
                );
            }
            _ => panic!("expected run"),
        }
    }
}

#[cfg(test)]
mod ios_cli_tests {
    use super::*;

    #[test]
    fn parses_ios_devices_and_run_flags() {
        let cli =
            Cli::try_parse_from(["skyiphone", "devices", "--platform", "ios", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Devices(DevicesArgs {
                platform: DevicePlatform::Ios,
                json: true,
                ..
            })
        ));

        let cli = Cli::try_parse_from([
            "skyiphone",
            "run",
            "--ios",
            "--device",
            "40A8085B-C7DB-4E17-BB82-85A3F1B214E9",
            "--wda-url",
            "http://127.0.0.1:8100",
            "--dry-run",
        ])
        .unwrap();
        match cli.command {
            Command::Run(r) => {
                assert!(r.ios);
                assert!(r.dry_run);
                assert_eq!(r.wda_url.as_deref(), Some("http://127.0.0.1:8100"));
            }
            _ => panic!("expected run"),
        }
    }
}

#[cfg(test)]
mod phase2_tests {
    use super::*;

    #[test]
    fn parses_mcp_open_multi_device_and_audio_ui_flags() {
        let cli =
            Cli::try_parse_from(["skyiphone", "mcp", "--uiautomator", "--phone-audio"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Mcp(McpArgs {
                uiautomator: true,
                phone_audio: true,
                mic: MicSource::Computer,
                command: None,
            })
        ));

        let cli = Cli::try_parse_from(["skyiphone", "open", "微信", "--device", "cd198c0"]).unwrap();
        assert!(matches!(cli.command, Command::Open(OpenArgs { app, .. }) if app == "微信"));

        let cli = Cli::try_parse_from([
            "skyiphone",
            "run",
            "--device",
            "usb-A",
            "--device",
            "192.168.1.2:5555",
            "--uiautomator",
            "--phone-audio",
        ])
        .unwrap();
        match cli.command {
            Command::Run(r) => {
                assert_eq!(
                    r.device,
                    Some(vec!["usb-A".to_owned(), "192.168.1.2:5555".to_owned()])
                );
                assert!(r.uiautomator);
                assert!(r.phone_audio);
            }
            _ => panic!("expected run"),
        }
    }
}

#[cfg(test)]
mod agent_onboarding_tests {
    use super::*;

    #[test]
    fn parses_agent_onboarding_commands() {
        let cli = Cli::try_parse_from([
            "skyiphone",
            "doctor",
            "--json",
            "--device",
            "emu-1",
            "--fix",
            "--prefetch",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Doctor(DoctorArgs { json: true, prefetch: true, fix: true, device: Some(d) }) if d == "emu-1"
        ));

        let cli = Cli::try_parse_from([
            "skyiphone",
            "up",
            "--voice",
            "--daemon",
            "--fix",
            "--import-codex",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Up(UpArgs {
                voice: true,
                daemon: true,
                fix: true,
                import_codex: true,
                text: None,
                ..
            })
        ));
        assert!(Cli::try_parse_from(["skyiphone", "up", "--voice", "--text", "hi"]).is_err());

        let cli = Cli::try_parse_from(["skyiphone", "status", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Status(StatusArgs {
                json: true,
                device: None
            })
        ));

        let cli = Cli::try_parse_from(["skyiphone", "stop", "--all"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Stop(StopArgs {
                all: true,
                device: None
            })
        ));
        assert!(Cli::try_parse_from(["skyiphone", "stop", "--all", "--device", "x"]).is_err());

        let cli = Cli::try_parse_from([
            "skyiphone", "skill", "install", "--agent", "claude", "--force",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Skill(SkillArgs {
                command: SkillCommand::Install(SkillInstallArgs {
                    agent: SkillAgent::Claude,
                    force: true,
                    print: false,
                    dir: None
                })
            })
        ));

        let cli =
            Cli::try_parse_from(["skyiphone", "mcp", "install", "--agent", "cursor", "--print"])
                .unwrap();
        assert!(matches!(
            cli.command,
            Command::Mcp(McpArgs {
                command: Some(McpCommand::Install(McpInstallArgs {
                    agent: McpAgent::Cursor,
                    print: true,
                    dir: None
                })),
                ..
            })
        ));

        let cli = Cli::try_parse_from(["skyiphone", "login", "--manual"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Login(LoginArgs {
                manual: true,
                import_codex: None,
                ..
            })
        ));
        assert!(Cli::try_parse_from(["skyiphone", "login", "--manual", "--import-codex"]).is_err());

        let cli = Cli::try_parse_from([
            "skyiphone",
            "run",
            "--speed",
            "ultrafast",
            "--model",
            "custom-sd",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Run(RunArgs { speed: SpeedTier::Ultrafast, model: Some(m), .. }) if m == "custom-sd"
        ));

        let cli = Cli::try_parse_from(["skyiphone", "up", "--speed", "ultrafast"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Up(UpArgs {
                speed: SpeedTier::Ultrafast,
                model: None,
                ..
            })
        ));
        assert!(Cli::try_parse_from(["skyiphone", "up", "--speed", "bogus"]).is_err());
    }
}

#[cfg(test)]
mod mic_cli_tests {
    use super::*;

    #[test]
    fn mic_defaults_to_computer_and_parses_phone_across_subcommands() {
        for sub in ["run", "up", "serve", "mcp"] {
            let cli = Cli::try_parse_from(["skyiphone", sub]).unwrap();
            match cli.command {
                Command::Run(r) => assert_eq!(r.mic, MicSource::Computer),
                Command::Up(u) => assert_eq!(u.mic, MicSource::Computer),
                Command::Serve(s) => assert_eq!(s.mic, MicSource::Computer),
                Command::Mcp(m) => assert_eq!(m.mic, MicSource::Computer),
                _ => panic!("unexpected subcommand"),
            }

            let cli = Cli::try_parse_from(["skyiphone", sub, "--mic", "phone"]).unwrap();
            match cli.command {
                Command::Run(r) => assert_eq!(r.mic, MicSource::Phone),
                Command::Up(u) => assert_eq!(u.mic, MicSource::Phone),
                Command::Serve(s) => assert_eq!(s.mic, MicSource::Phone),
                Command::Mcp(m) => assert_eq!(m.mic, MicSource::Phone),
                _ => panic!("unexpected subcommand"),
            }

            assert!(
                Cli::try_parse_from(["skyiphone", sub, "--mic", "usb"]).is_err(),
                "expected invalid --mic on {sub} to fail"
            );
        }
    }

    #[test]
    fn validates_ios_phone_mic_and_phone_audio_conflict() {
        let cli = Cli::try_parse_from(["skyiphone", "run", "--ios", "--mic", "phone"]).unwrap();
        let Command::Run(args) = cli.command else {
            panic!("expected run");
        };
        let err = validate_run_args(&args).unwrap_err();
        assert!(err.contains("iOS 暂不支持采集手机麦克风，请使用 `--mic computer`"));

        let cli = Cli::try_parse_from([
            "skyiphone",
            "run",
            "--voice",
            "--mic",
            "phone",
            "--phone-audio",
        ])
        .unwrap();
        let Command::Run(args) = cli.command else {
            panic!("expected run");
        };
        let err = validate_run_args(&args).unwrap_err();
        assert!(err.contains("cannot be used together"));

        assert!(validate_audio_sources(MicSource::Computer, true).is_ok());
        assert!(validate_audio_sources(MicSource::Computer, false).is_ok());
        assert!(validate_audio_sources(MicSource::Phone, false).is_ok());
        assert_eq!(MicSource::parse_opt(" phone "), Some(MicSource::Phone));
        assert_eq!(MicSource::parse_opt("COMPUTER"), Some(MicSource::Computer));
        assert_eq!(MicSource::parse_opt("headset"), None);
    }
}
