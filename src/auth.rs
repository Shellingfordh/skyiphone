use std::env;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const DEFAULT_AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
pub const DEFAULT_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub const DEFAULT_CALLBACK_PORT: u16 = 1455;
pub const CALLBACK_PATH: &str = "/auth/callback";
pub const OAUTH_SCOPE: &str = "openid profile email offline_access";
pub const PAID_PLAN_NOTICE: &str = "Note: live Skydive control requires an active paid ChatGPT subscription (Plus, Pro, or ProMax); Free accounts are not supported.";
const REFRESH_SKEW_SECS: i64 = 60;

#[derive(Clone, Serialize, Deserialize)]
pub struct AuthCredentials {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    pub account_id: String,
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl fmt::Debug for AuthCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthCredentials")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("account_id", &self.account_id)
            .field("expires_at", &self.expires_at)
            .field("plan_type", &self.plan_type)
            .field("email", &self.email)
            .finish()
    }
}

impl AuthCredentials {
    pub fn is_expired(&self, now_unix: i64) -> bool {
        self.expires_at > 0 && now_unix >= self.expires_at - REFRESH_SKEW_SECS
    }
}

pub fn plan_warning(creds: &AuthCredentials) -> Option<String> {
    if is_paid_plan(creds.plan_type.as_deref()) {
        None
    } else {
        Some(format!(
            "ChatGPT plan '{}' does not include live Skydive control; \
             an active paid ChatGPT subscription (Plus, Pro, or ProMax) is required.",
            display_plan(creds.plan_type.as_deref())
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JwtProfile {
    pub account_id: Option<String>,
    pub plan_type: Option<String>,
    pub exp: Option<i64>,
    pub email: Option<String>,
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn skyiphone_auth_dir() -> Result<PathBuf> {
    let home = env::home_dir().context("could not determine home directory")?;
    Ok(home.join(".skyiphone"))
}

pub fn managed_auth_file() -> Result<PathBuf> {
    Ok(skyiphone_auth_dir()?.join("auth.json"))
}

pub fn default_auth_file() -> Result<PathBuf> {
    if let Ok(p) = env::var("SKYIPHONE_AUTH_FILE") {
        if !p.trim().is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    managed_auth_file()
}

pub fn default_codex_auth_file() -> PathBuf {
    let base = env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| env::home_dir().unwrap_or_default().join(".codex"));
    base.join("auth.json")
}

pub fn existing_codex_auth_file() -> Option<PathBuf> {
    let path = default_codex_auth_file();
    path.is_file().then_some(path)
}

pub fn is_remote_session() -> bool {
    ["SSH_CONNECTION", "SSH_TTY"]
        .iter()
        .any(|key| env::var_os(key).is_some_and(|v| !v.is_empty()))
}

pub fn is_paid_plan(plan_type: Option<&str>) -> bool {
    matches!(
        plan_type
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "plus"
                | "pro"
                | "promax"
                | "pro_max"
                | "pro-max"
                | "team"
                | "business"
                | "enterprise"
                | "edu"
        )
    )
}

pub fn plan_notice(plan_type: Option<&str>) -> Option<&'static str> {
    (!is_paid_plan(plan_type)).then_some(PAID_PLAN_NOTICE)
}

pub fn display_plan(plan_type: Option<&str>) -> &str {
    plan_type
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
}

pub fn format_utc_timestamp(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs = unix_secs.rem_euclid(86_400);
    let hour = secs / 3600;
    let minute = (secs % 3600) / 60;
    let second = secs % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

pub fn format_expiry(expires_at: i64, now_unix: i64) -> String {
    if expires_at <= 0 {
        return "unknown".to_owned();
    }
    let ts = format_utc_timestamp(expires_at);
    let delta = expires_at - now_unix;
    if delta <= 0 {
        return format!("{ts} (expired)");
    }
    let relative = if delta < 3600 {
        format!("in {} minute(s)", (delta + 59) / 60)
    } else if delta < 86_400 {
        format!("in {} hour(s)", (delta + 3599) / 3600)
    } else {
        format!("in {} day(s)", (delta + 86_399) / 86_400)
    };
    format!("{ts} ({relative})")
}

fn format_account_line(creds: &AuthCredentials) -> String {
    match creds.email.as_deref().filter(|s| !s.is_empty()) {
        Some(email) => format!("{email} ({})", creds.account_id),
        None => creds.account_id.clone(),
    }
}

pub fn login_guidance(codex_auth: Option<&Path>) -> String {
    let mut out = String::from(
        "Sign in to ChatGPT to use skyiphone:\n\
         \x20 1. Browser (recommended): skyiphone login\n\
         \x20 2. Remote / headless (SSH): skyiphone login --manual\n\
         \x20 3. Reuse Codex CLI login:    skyiphone login --import-codex",
    );
    if let Some(path) = codex_auth {
        out.push_str(&format!(
            "\nFound {} — run `skyiphone login --import-codex` to import it directly.",
            path.display()
        ));
    }
    out
}

#[derive(Debug, Clone)]
pub enum AuthStatus {
    NotLoggedIn,
    SignedIn {
        creds: AuthCredentials,
        expired: bool,
        can_refresh: bool,
    },
}

impl AuthStatus {
    pub fn is_active(&self) -> bool {
        match self {
            Self::NotLoggedIn => false,
            Self::SignedIn {
                expired,
                can_refresh,
                ..
            } => !expired || *can_refresh,
        }
    }

    pub fn is_fresh(&self) -> bool {
        matches!(self, Self::SignedIn { expired: false, .. })
    }
}

pub fn inspect_status(auth_file: &Path, now_unix: i64) -> AuthStatus {
    match load_credentials(auth_file) {
        Ok(creds) => {
            let expired = creds.is_expired(now_unix);
            let can_refresh = creds.refresh_token.is_some();
            AuthStatus::SignedIn {
                creds,
                expired,
                can_refresh,
            }
        }
        Err(_) => AuthStatus::NotLoggedIn,
    }
}

pub fn format_status(
    auth_file: &Path,
    status: &AuthStatus,
    now_unix: i64,
    codex_auth: Option<&Path>,
) -> String {
    match status {
        AuthStatus::NotLoggedIn => format!(
            "Signed in: no\nCredentials: {} (not found)\n\n{}",
            auth_file.display(),
            login_guidance(codex_auth)
        ),
        AuthStatus::SignedIn {
            creds,
            expired,
            can_refresh,
        } => {
            let state = if !expired {
                "yes"
            } else if *can_refresh {
                "yes (access token expired; will refresh automatically)"
            } else {
                "no (credentials expired)"
            };
            let mut out = format!(
                "Signed in: {state}\nAccount: {}\nPlan: {}\nExpires: {}\nCredentials: {}",
                format_account_line(creds),
                display_plan(creds.plan_type.as_deref()),
                format_expiry(creds.expires_at, now_unix),
                auth_file.display()
            );
            if let Some(note) = plan_notice(creds.plan_type.as_deref()) {
                out.push_str(&format!("\n{note}"));
            }
            if *expired && !*can_refresh {
                out.push_str("\nRun `skyiphone login --force` to sign in again.");
            }
            out
        }
    }
}

pub fn format_login_success(
    auth_file: &Path,
    creds: &AuthCredentials,
    now_unix: i64,
    heading: &str,
) -> String {
    let mut out = format!(
        "{heading}\nAccount: {}\nPlan: {}\nExpires: {}\nSaved to: {}",
        format_account_line(creds),
        display_plan(creds.plan_type.as_deref()),
        format_expiry(creds.expires_at, now_unix),
        auth_file.display()
    );
    #[cfg(unix)]
    out.push_str(" (permissions 0600)");
    if let Some(email) = creds.email.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!("\nEmail: {email}"));
    }
    if let Some(note) = plan_notice(creds.plan_type.as_deref()) {
        out.push_str(&format!("\n{note}"));
    }
    out
}

pub fn require_sign_in(auth_file: &Path) -> Result<AuthCredentials> {
    let codex = existing_codex_auth_file();
    match load_credentials(auth_file) {
        Ok(creds) => {
            if creds.is_expired(now_unix_secs()) && creds.refresh_token.is_none() {
                bail!(
                    "Credentials at {} have expired.\n\n{}",
                    auth_file.display(),
                    login_guidance(codex.as_deref())
                );
            }
            Ok(creds)
        }
        Err(err) => {
            if !auth_file.exists() {
                bail!(
                    "Not signed in (no credentials at {}).\n\n{}",
                    auth_file.display(),
                    login_guidance(codex.as_deref())
                );
            }
            Err(err)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogoutOutcome {
    Removed(PathBuf),
    NotLoggedIn(PathBuf),
    RefusedExternal(PathBuf),
}

fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn logout_credentials(auth_file: &Path, skyiphone_dir: &Path) -> Result<LogoutOutcome> {
    let normalized_target = normalize_lexically(auth_file);
    let normalized_dir = normalize_lexically(skyiphone_dir);
    if !normalized_target.starts_with(&normalized_dir) || normalized_target == normalized_dir {
        return Ok(LogoutOutcome::RefusedExternal(auth_file.to_path_buf()));
    }
    match fs::remove_file(auth_file) {
        Ok(()) => Ok(LogoutOutcome::Removed(auth_file.to_path_buf())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(LogoutOutcome::NotLoggedIn(auth_file.to_path_buf()))
        }
        Err(e) => Err(e).with_context(|| format!("failed to remove {}", auth_file.display())),
    }
}

pub fn generate_pkce() -> (String, String) {
    let mut verifier_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut verifier_bytes);
    let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
    let challenge = pkce_challenge(&verifier);
    (verifier, challenge)
}

pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn generate_state() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn build_authorize_url(
    authorize_endpoint: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
) -> String {
    let mut params = Vec::new();
    for (k, v) in [
        ("response_type", "code"),
        ("client_id", CLIENT_ID),
        ("redirect_uri", redirect_uri),
        ("scope", OAUTH_SCOPE),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("id_token_add_issuer", "true"),
        ("state", state),
    ] {
        params.push(format!("{}={}", k, url_encode(v)));
    }
    format!("{authorize_endpoint}?{}", params.join("&"))
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                    if let Ok(v) = u8::from_str_radix(hex, 16) {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                }
                out.push(bytes[i]);
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_jwt_profile(token: &str) -> Option<JwtProfile> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let _sig = parts.next()?;
    let mut padded = payload.to_owned();
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&padded))
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    let auth = json.get("https://api.openai.com/auth");
    let account_id = auth
        .and_then(|a| a.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let plan_type = auth
        .and_then(|a| a.get("chatgpt_plan_type"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let exp = json.get("exp").and_then(|v| v.as_i64());
    let email = json
        .get("email")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some(JwtProfile {
        account_id,
        plan_type,
        exp,
        email,
    })
}

pub fn save_credentials(path: &Path, creds: &AuthCredentials) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }
    let mut body = serde_json::to_vec_pretty(creds)?;
    body.push(b'\n');
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("auth.json");
    let tmp_path = path.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)
            .with_context(|| format!("failed to write {}", tmp_path.display()))?;
        file.write_all(&body)?;
        file.sync_all()?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(&body)?;
        file.sync_all()?;
    }

    fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed to move {} into {}",
            tmp_path.display(),
            path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn load_credentials(path: &Path) -> Result<AuthCredentials> {
    let raw = fs::read_to_string(path).with_context(|| {
        format!(
            "failed to read {}. Run `skyiphone login` first.",
            path.display()
        )
    })?;
    parse_credentials_json(&raw).with_context(|| format!("invalid auth JSON in {}", path.display()))
}

pub fn parse_credentials_json(raw: &str) -> Result<AuthCredentials> {
    let v: serde_json::Value = serde_json::from_str(raw).context("malformed JSON")?;
    let tokens = v.get("tokens").unwrap_or(&v);
    let access_token = tokens
        .get("access_token")
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty())
        .context("missing access_token")?
        .to_owned();
    let refresh_token = tokens
        .get("refresh_token")
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let id_token = tokens
        .get("id_token")
        .and_then(|t| t.as_str())
        .unwrap_or("");
    let access_profile = parse_jwt_profile(&access_token);
    let id_profile = parse_jwt_profile(id_token);
    let account_id = tokens
        .get("account_id")
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| access_profile.as_ref().and_then(|p| p.account_id.clone()))
        .or_else(|| id_profile.as_ref().and_then(|p| p.account_id.clone()))
        .context("missing account_id (and none found in token claims)")?;
    let plan_type = tokens
        .get("plan_type")
        .and_then(|t| t.as_str())
        .map(str::to_owned)
        .or_else(|| access_profile.as_ref().and_then(|p| p.plan_type.clone()))
        .or_else(|| id_profile.as_ref().and_then(|p| p.plan_type.clone()));
    let expires_at = tokens
        .get("expires_at")
        .and_then(|t| t.as_i64())
        .or_else(|| access_profile.as_ref().and_then(|p| p.exp))
        .or_else(|| id_profile.as_ref().and_then(|p| p.exp))
        .unwrap_or(0);
    let email = tokens
        .get("email")
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| v.get("email").and_then(|t| t.as_str()).map(str::to_owned))
        .or_else(|| id_profile.as_ref().and_then(|p| p.email.clone()))
        .or_else(|| access_profile.as_ref().and_then(|p| p.email.clone()));
    Ok(AuthCredentials {
        access_token,
        refresh_token,
        account_id,
        expires_at,
        plan_type,
        email,
    })
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

fn credentials_from_token_response(
    resp: TokenResponse,
    previous: Option<&AuthCredentials>,
) -> Result<AuthCredentials> {
    let now = now_unix_secs();
    let access_profile = parse_jwt_profile(&resp.access_token);
    let id_profile = resp.id_token.as_deref().and_then(parse_jwt_profile);
    let account_id = access_profile
        .as_ref()
        .and_then(|p| p.account_id.clone())
        .or_else(|| id_profile.as_ref().and_then(|p| p.account_id.clone()))
        .or_else(|| previous.map(|p| p.account_id.clone()))
        .context("OAuth token response did not contain chatgpt_account_id")?;
    let plan_type = access_profile
        .as_ref()
        .and_then(|p| p.plan_type.clone())
        .or_else(|| id_profile.as_ref().and_then(|p| p.plan_type.clone()))
        .or_else(|| previous.and_then(|p| p.plan_type.clone()));
    let expires_at = resp
        .expires_in
        .map(|secs| now + secs)
        .or_else(|| access_profile.as_ref().and_then(|p| p.exp))
        .or_else(|| id_profile.as_ref().and_then(|p| p.exp))
        .unwrap_or(now + 3600);
    let email = id_profile
        .as_ref()
        .and_then(|p| p.email.clone())
        .or_else(|| access_profile.as_ref().and_then(|p| p.email.clone()))
        .or_else(|| previous.and_then(|p| p.email.clone()));
    Ok(AuthCredentials {
        access_token: resp.access_token,
        refresh_token: resp
            .refresh_token
            .or_else(|| previous.and_then(|p| p.refresh_token.clone())),
        account_id,
        expires_at,
        plan_type,
        email,
    })
}

#[derive(Debug, Clone)]
pub struct OAuthConfig {
    pub authorize_url: String,
    pub token_url: String,
    pub callback_port: u16,
}

impl Default for OAuthConfig {
    fn default() -> Self {
        Self {
            authorize_url: DEFAULT_AUTHORIZE_URL.to_owned(),
            token_url: DEFAULT_TOKEN_URL.to_owned(),
            callback_port: DEFAULT_CALLBACK_PORT,
        }
    }
}

/// In-flight browser OAuth flow for GUI callers that open `url` themselves and may cancel early.
pub struct PendingBrowserLogin {
    listener: TcpListener,
    url: String,
    redirect_uri: String,
    state: String,
    verifier: String,
    token_url: String,
}

impl PendingBrowserLogin {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    pub async fn complete(self, auth_file: &Path, timeout: Duration) -> Result<AuthCredentials> {
        complete_browser_login(
            &self.listener,
            &self.state,
            &self.verifier,
            &self.redirect_uri,
            &self.token_url,
            auth_file,
            timeout,
        )
        .await
    }
}

pub async fn begin_browser_login(config: &OAuthConfig) -> Result<PendingBrowserLogin> {
    let listener = TcpListener::bind(("127.0.0.1", config.callback_port))
        .await
        .with_context(|| {
            format!(
                "failed to bind 127.0.0.1:{} for OAuth callback (is another login in progress?)",
                config.callback_port
            )
        })?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://localhost:{port}{CALLBACK_PATH}");
    let (verifier, challenge) = generate_pkce();
    let state = generate_state();
    let url = build_authorize_url(&config.authorize_url, &redirect_uri, &challenge, &state);
    Ok(PendingBrowserLogin {
        listener,
        url,
        redirect_uri,
        state,
        verifier,
        token_url: config.token_url.clone(),
    })
}

pub async fn login_browser(auth_file: &Path, config: &OAuthConfig) -> Result<AuthCredentials> {
    login_browser_with(auth_file, config, open_browser).await
}

pub async fn login_browser_with<F>(
    auth_file: &Path,
    config: &OAuthConfig,
    opener: F,
) -> Result<AuthCredentials>
where
    F: FnOnce(&str) -> Result<()>,
{
    let pending = begin_browser_login(config).await?;
    let url = pending.url();
    let redirect_uri = pending.redirect_uri().to_owned();

    println!("Opening your browser to sign in to ChatGPT...");
    println!("If it does not open automatically, click or copy this URL:\n\n  {url}\n");
    match opener(url) {
        Ok(()) => {
            if is_remote_session() {
                println!(
                    "Tip: SSH session detected. If no browser opened on this machine, open the URL above on your device or rerun `skyiphone login --manual`."
                );
            }
        }
        Err(err) => {
            println!(
                "Tip: could not open a browser automatically ({err}). Open the URL above manually, or rerun `skyiphone login --manual` in a remote/headless environment."
            );
        }
    }
    println!("Waiting for sign-in callback on {redirect_uri} ... (press Ctrl+C to cancel)");
    let _ = std::io::stdout().flush();

    tokio::select! {
        res = pending.complete(auth_file, Duration::from_secs(180)) => res,
        _ = tokio::signal::ctrl_c() => {
            bail!("sign-in cancelled by user");
        }
    }
}

async fn complete_browser_login(
    listener: &TcpListener,
    expected_state: &str,
    verifier: &str,
    redirect_uri: &str,
    token_url: &str,
    auth_file: &Path,
    timeout: Duration,
) -> Result<AuthCredentials> {
    let (mut stream, code) = accept_callback(listener, expected_state, timeout).await?;
    let result = async {
        let creds = exchange_code_for_tokens(token_url, &code, redirect_uri, verifier).await?;
        save_credentials(auth_file, &creds)?;
        Ok(creds)
    }
    .await;

    match result {
        Ok(creds) => {
            let _ = write_callback_html(
                &mut stream,
                200,
                "Signed in to skyiphone",
                "Signed in to skyiphone — you can close this tab and return to the terminal.",
            )
            .await;
            Ok(creds)
        }
        Err(err) => {
            let detail = format!("Token exchange failed: {err:#}");
            let _ = write_callback_html(&mut stream, 502, "Sign-in failed", &detail).await;
            Err(err)
        }
    }
}

pub async fn login_manual(auth_file: &Path, config: &OAuthConfig) -> Result<AuthCredentials> {
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = std::io::stdout();
    login_manual_with_io(auth_file, config, &mut reader, &mut stdout).await
}

pub async fn login_manual_with_io<R, W>(
    auth_file: &Path,
    config: &OAuthConfig,
    reader: &mut R,
    writer: &mut W,
) -> Result<AuthCredentials>
where
    R: AsyncBufRead + Unpin,
    W: Write,
{
    let redirect_uri = format!("http://localhost:{}{CALLBACK_PATH}", config.callback_port);
    let (verifier, challenge) = generate_pkce();
    let state = generate_state();
    let url = build_authorize_url(&config.authorize_url, &redirect_uri, &challenge, &state);

    writeln!(
        writer,
        "Manual sign-in (no browser will be opened on this machine).\n"
    )?;
    writeln!(
        writer,
        "1. Open this URL in a browser on any device:\n\n  {url}\n"
    )?;
    writeln!(
        writer,
        "2. Finish signing in. The browser will redirect to {redirect_uri}?code=...&state=... and the page may fail to load — this is normal."
    )?;
    writeln!(
        writer,
        "3. Copy the full URL from the browser address bar (or just the ?code=...&state=... query) and paste it below.\n"
    )?;
    write!(writer, "Paste callback URL (press Ctrl+C to cancel): ")?;
    let _ = writer.flush();

    let mut line = String::new();
    let code = loop {
        line.clear();
        let read = tokio::select! {
            res = reader.read_line(&mut line) => res.context("failed to read callback URL from stdin")?,
            _ = tokio::signal::ctrl_c() => bail!("sign-in cancelled by user"),
        };
        if read == 0 {
            bail!("no callback URL received before stdin closed");
        }
        if line.trim().is_empty() {
            write!(writer, "Paste callback URL (press Ctrl+C to cancel): ")?;
            let _ = writer.flush();
            continue;
        }
        break parse_manual_callback(&line, &state)?;
    };

    let creds =
        exchange_code_for_tokens(&config.token_url, &code, &redirect_uri, &verifier).await?;
    save_credentials(auth_file, &creds)?;
    Ok(creds)
}

#[derive(Debug, Default)]
struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

fn parse_callback_query(query: &str) -> CallbackParams {
    let mut params = CallbackParams::default();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match url_decode(k).as_str() {
            "code" => params.code = Some(url_decode(v)),
            "state" => params.state = Some(url_decode(v)),
            "error" => params.error = Some(url_decode(v)),
            "error_description" => params.error_description = Some(url_decode(v)),
            _ => {}
        }
    }
    params
}

fn validate_callback(params: CallbackParams, expected_state: &str) -> Result<String> {
    if let Some(err) = params.error.filter(|s| !s.is_empty()) {
        match params.error_description.filter(|s| !s.is_empty()) {
            Some(desc) => bail!("OAuth authorization failed: {err} ({desc})"),
            None => bail!("OAuth authorization failed: {err}"),
        }
    }
    let code = params
        .code
        .filter(|s| !s.is_empty())
        .context("OAuth callback is missing `code`")?;
    let state = params
        .state
        .filter(|s| !s.is_empty())
        .context("OAuth callback is missing `state`")?;
    if state != expected_state {
        bail!(
            "OAuth state mismatch: the callback does not belong to this login attempt. Restart `skyiphone login` and use the latest URL."
        );
    }
    Ok(code)
}

pub fn parse_manual_callback(input: &str, expected_state: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("empty callback input; paste the full http://localhost:1455/auth/callback?code=...&state=... URL");
    }
    if trimmed.chars().any(char::is_whitespace) {
        bail!("callback URL must not contain spaces or multiple lines");
    }
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let (prefix, query) = match without_fragment.split_once('?') {
        Some((p, q)) => (p, q),
        None => ("", without_fragment),
    };
    if !prefix.is_empty() {
        let path = if let Some(rest) = prefix
            .strip_prefix("http://")
            .or_else(|| prefix.strip_prefix("https://"))
        {
            match rest.find('/') {
                Some(idx) => &rest[idx..],
                None => "/",
            }
        } else if prefix.starts_with('/') {
            prefix
        } else if prefix.starts_with("localhost:") || prefix.starts_with("127.0.0.1:") {
            match prefix.find('/') {
                Some(idx) => &prefix[idx..],
                None => "/",
            }
        } else {
            bail!(
                "unrecognized callback URL '{prefix}'; paste http://localhost:1455/auth/callback?code=...&state=... or just code=...&state=..."
            );
        };
        if path != CALLBACK_PATH {
            bail!("unexpected callback path '{path}' (expected {CALLBACK_PATH})");
        }
    }
    validate_callback(parse_callback_query(query), expected_state)
}

async fn exchange_code_for_tokens(
    token_url: &str,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<AuthCredentials> {
    let client = crate::http::build_http_client()?;
    let resp = client
        .post(token_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ])
        .send()
        .await
        .context("OAuth token exchange request failed")?;
    if !resp.status().is_success() {
        bail!("OAuth token exchange failed with HTTP {}", resp.status());
    }
    let token_resp: TokenResponse = resp.json().await.context("invalid OAuth token response")?;
    credentials_from_token_response(token_resp, None)
}

async fn accept_callback(
    listener: &TcpListener,
    expected_state: &str,
    timeout: Duration,
) -> Result<(TcpStream, String)> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let (mut stream, _) = tokio::time::timeout_at(deadline, listener.accept())
            .await
            .context("timed out waiting for OAuth browser callback")??;
        let mut buf = vec![0u8; 8192];
        let n = tokio::time::timeout_at(deadline, stream.read(&mut buf)).await??;
        if n == 0 {
            continue;
        }
        let req = String::from_utf8_lossy(&buf[..n]);
        let first_line = req.lines().next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        if target.starts_with("/favicon.ico") {
            let _ = stream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .await;
            continue;
        }
        let is_callback = target == CALLBACK_PATH
            || target
                .strip_prefix(CALLBACK_PATH)
                .is_some_and(|rest| rest.starts_with('?'));
        if method != "GET" || !is_callback {
            let body = "Not found";
            let resp = format!(
                "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            continue;
        }
        let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
        match validate_callback(parse_callback_query(query), expected_state) {
            Ok(code) => return Ok((stream, code)),
            Err(err) => {
                let reason = err.to_string();
                let (title, detail) = if reason.contains("state mismatch") {
                    (
                        "Sign-in failed: state mismatch",
                        "Invalid OAuth state. Return to the terminal and run `skyiphone login --force` to try again.",
                    )
                } else {
                    ("Sign-in failed", reason.as_str())
                };
                let _ = write_callback_html(&mut stream, 400, title, detail).await;
                return Err(err);
            }
        }
    }
}

pub async fn wait_for_callback(
    listener: &TcpListener,
    expected_state: &str,
    timeout: Duration,
) -> Result<String> {
    let (mut stream, code) = accept_callback(listener, expected_state, timeout).await?;
    write_callback_html(
        &mut stream,
        200,
        "Signed in to skyiphone",
        "Signed in to skyiphone — you can close this tab and return to the terminal.",
    )
    .await?;
    Ok(code)
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

async fn write_callback_html(
    stream: &mut TcpStream,
    status: u16,
    title: &str,
    detail: &str,
) -> Result<()> {
    let title = html_escape(title);
    let detail = html_escape(detail);
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font-family:system-ui,sans-serif;display:grid;place-items:center;min-height:90vh;margin:0;background:#0f172a;color:#f8fafc}}\
         main{{max-width:32rem;padding:2rem;text-align:center}}h1{{font-weight:600;font-size:1.5rem}}p{{line-height:1.5;color:#cbd5e1}}</style></head>\
         <body><main><h1>{title}</h1><p>{detail}</p></main></body></html>"
    );
    let reason = match status {
        200 => "OK",
        502 => "Bad Gateway",
        _ => "Bad Request",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };

    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = url;
        bail!("automatic browser launch is not supported on this platform");
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        let mut child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("failed to launch system browser")?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait());
        });
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => bail!("browser launcher exited with {status}"),
            Ok(Err(err)) => Err(err).context("failed waiting for browser launcher"),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(()),
        }
    }
}

pub async fn refresh_credentials(
    auth_file: &Path,
    creds: &AuthCredentials,
    token_url: &str,
) -> Result<AuthCredentials> {
    let refresh_token = creds.refresh_token.as_deref().context(
        "credentials expired and no refresh_token is available; run `skyiphone login --force`",
    )?;
    let client = crate::http::build_http_client()?;
    let resp = client
        .post(token_url)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CLIENT_ID),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .context("token refresh request failed")?;
    if !resp.status().is_success() {
        bail!(
            "token refresh failed with HTTP {}. Please run `skyiphone login --force` again.",
            resp.status()
        );
    }
    let token_resp: TokenResponse = resp.json().await.context("invalid refresh response")?;
    let updated = credentials_from_token_response(token_resp, Some(creds))?;
    save_credentials(auth_file, &updated)?;
    Ok(updated)
}

pub async fn ensure_valid_credentials(
    auth_file: &Path,
    token_url: &str,
) -> Result<AuthCredentials> {
    let creds = require_sign_in(auth_file)?;
    if creds.is_expired(now_unix_secs()) {
        tracing::info!("access token expired or near expiry; refreshing");
        return refresh_credentials(auth_file, &creds, token_url).await;
    }
    Ok(creds)
}

pub async fn import_codex(source: Option<&Path>, dest: &Path) -> Result<AuthCredentials> {
    let src = match source {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => default_codex_auth_file(),
    };
    let raw = fs::read_to_string(&src)
        .with_context(|| format!("failed to read Codex credentials at {}", src.display()))?;
    let creds = parse_credentials_json(&raw)
        .with_context(|| format!("unsupported Codex auth format in {}", src.display()))?;
    save_credentials(dest, &creds)?;
    Ok(creds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_jwt() -> String {
        synthetic_jwt_with("promax", Some("dev@example.com"))
    }

    fn synthetic_jwt_with(plan: &str, email: Option<&str>) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&serde_json::json!({
                "exp": 1_900_000_000,
                "email": email,
                "https://api.openai.com/auth": {
                    "chatgpt_account_id": "acct-test-123",
                    "chatgpt_plan_type": plan
                }
            }))
            .unwrap(),
        );
        format!("{header}.{payload}.sig")
    }

    #[test]
    fn pkce_rfc7636_vector_and_state() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let (v, c) = generate_pkce();
        assert!(v.len() >= 43);
        assert_eq!(pkce_challenge(&v), c);
        let s1 = generate_state();
        let s2 = generate_state();
        assert_eq!(s1.len(), 32);
        assert_ne!(s1, s2);

        let url = build_authorize_url(
            DEFAULT_AUTHORIZE_URL,
            "http://localhost:1455/auth/callback",
            &c,
            &s1,
        );
        assert!(url.starts_with("https://auth.openai.com/oauth/authorize?"));
        assert!(url.contains("client_id=app_EMoamEEZ73f0CkXaXp7hrann"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback"));
        assert!(url.contains("scope=openid%20profile%20email%20offline_access"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("state={s1}")));
    }

    #[test]
    fn parses_jwt_and_flat_or_codex_credentials() {
        let jwt = synthetic_jwt();
        let profile = parse_jwt_profile(&jwt).unwrap();
        assert_eq!(profile.account_id.as_deref(), Some("acct-test-123"));
        assert_eq!(profile.plan_type.as_deref(), Some("promax"));
        assert_eq!(profile.exp, Some(1_900_000_000));
        assert_eq!(profile.email.as_deref(), Some("dev@example.com"));

        let flat = format!(r#"{{"access_token":"{jwt}","account_id":"acct-flat"}}"#);
        let c = parse_credentials_json(&flat).unwrap();
        assert_eq!(c.account_id, "acct-flat");
        assert_eq!(c.expires_at, 1_900_000_000);

        let codex = format!(
            r#"{{"tokens":{{"access_token":"{jwt}","refresh_token":"rt-secret","account_id":"acct-nested"}},"last_refresh":"2026-01-01T00:00:00Z"}}"#
        );
        let c2 = parse_credentials_json(&codex).unwrap();
        assert_eq!(c2.account_id, "acct-nested");
        assert_eq!(c2.plan_type.as_deref(), Some("promax"));
        assert_eq!(c2.refresh_token.as_deref(), Some("rt-secret"));

        let dbg = format!("{c2:?}");
        assert!(!dbg.contains("rt-secret"));
        assert!(!dbg.contains(&jwt));
    }

    #[cfg(unix)]
    #[test]
    fn saves_credentials_with_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("auth.json");
        let creds = parse_credentials_json(&format!(
            r#"{{"access_token":"{}","refresh_token":"rt","account_id":"a1"}}"#,
            synthetic_jwt()
        ))
        .unwrap();
        save_credentials(&path, &creds).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let parent_mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(parent_mode, 0o700);
        let loaded = load_credentials(&path).unwrap();
        assert_eq!(loaded.account_id, "a1");
    }

    #[tokio::test]
    async fn begin_browser_login_builds_pkce_url_and_supports_drop_cancel() {
        let cfg = OAuthConfig {
            callback_port: 0,
            ..OAuthConfig::default()
        };
        let pending = begin_browser_login(&cfg).await.unwrap();
        assert!(pending.url().contains("code_challenge="));
        assert!(pending.redirect_uri().ends_with(CALLBACK_PATH));
        let port: u16 = pending
            .redirect_uri()
            .trim_start_matches("http://localhost:")
            .split('/')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(port > 0);
        let dir = tempfile::tempdir().unwrap();
        let auth_file = dir.path().join("auth.json");
        let auth_target = auth_file.clone();
        let task = tokio::spawn(async move {
            pending
                .complete(&auth_target, Duration::from_secs(30))
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!auth_file.exists());
    }

    #[tokio::test]
    async fn oauth_callback_validates_state() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let waiter = tokio::spawn(async move {
            wait_for_callback(&listener, "expected-state", Duration::from_secs(5)).await
        });
        let mut bad = tokio::net::TcpStream::connect(addr).await.unwrap();
        bad.write_all(
            b"GET /auth/callback?code=abc&state=wrong HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp = Vec::new();
        bad.read_to_end(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).contains("400"));
        assert!(waiter.await.unwrap().is_err());

        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let waiter2 = tokio::spawn(async move {
            wait_for_callback(&listener2, "good-state", Duration::from_secs(5)).await
        });
        let mut ok = tokio::net::TcpStream::connect(addr2).await.unwrap();
        ok.write_all(
            b"GET /auth/callback?code=mycode&state=good-state HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp2 = Vec::new();
        ok.read_to_end(&mut resp2).await.unwrap();
        let body = String::from_utf8_lossy(&resp2);
        assert!(body.contains("200 OK"));
        assert!(body.contains(
            "Signed in to skyiphone — you can close this tab and return to the terminal."
        ));
        assert_eq!(waiter2.await.unwrap().unwrap(), "mycode");
    }

    #[tokio::test]
    async fn oauth_callback_rejects_subpaths_and_shows_error_reason() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let waiter = tokio::spawn(async move {
            wait_for_callback(&listener, "expected-state", Duration::from_secs(5)).await
        });

        let mut wrong_path = tokio::net::TcpStream::connect(addr).await.unwrap();
        wrong_path
            .write_all(
                b"GET /auth/callback/extra?code=abc&state=expected-state HTTP/1.1\r\nHost: localhost\r\n\r\n",
            )
            .await
            .unwrap();
        let mut resp = Vec::new();
        wrong_path.read_to_end(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp).contains("404"));

        let mut denied = tokio::net::TcpStream::connect(addr).await.unwrap();
        denied
            .write_all(
                b"GET /auth/callback?error=access_denied&error_description=User+cancelled+%3Cscript%3E HTTP/1.1\r\nHost: localhost\r\n\r\n",
            )
            .await
            .unwrap();
        let mut resp = Vec::new();
        denied.read_to_end(&mut resp).await.unwrap();
        let body = String::from_utf8_lossy(&resp);
        assert!(body.contains("400"));
        assert!(body.contains("access_denied"));
        assert!(body.contains("User cancelled &lt;script&gt;"));
        assert!(!body.contains("<script>"));
        let err = waiter.await.unwrap().unwrap_err().to_string();
        assert!(err.contains("access_denied"));
        assert!(err.contains("User cancelled <script>"));
    }

    #[test]
    fn manual_callback_parses_url_or_query_and_rejects_bad_state() {
        let expected = "state-123";
        for valid in [
            "http://localhost:1455/auth/callback?code=code-abc&state=state-123",
            "  http://localhost:1455/auth/callback?state=state-123&code=code-abc  \n",
            "localhost:1455/auth/callback?code=code-abc&state=state-123",
            "/auth/callback?code=code-abc&state=state-123",
            "?code=code-abc&state=state-123",
            "code=code-abc&state=state-123",
            "http://localhost:1455/auth/callback?code=code-abc&state=state-123#fragment",
        ] {
            assert_eq!(
                parse_manual_callback(valid, expected).unwrap(),
                "code-abc",
                "input: {valid}"
            );
        }

        assert_eq!(
            parse_manual_callback(
                "http://localhost:1455/auth/callback?code=a%2Bb%3D&state=state-123",
                expected
            )
            .unwrap(),
            "a+b="
        );

        let mismatch = parse_manual_callback(
            "http://localhost:1455/auth/callback?code=code-abc&state=wrong",
            expected,
        )
        .unwrap_err()
        .to_string();
        assert!(mismatch.contains("state mismatch"));

        assert!(parse_manual_callback("code=code-abc&state=wrong", expected)
            .unwrap_err()
            .to_string()
            .contains("state mismatch"));
        assert!(
            parse_manual_callback("http://localhost:1455/auth/callback?code=only", expected)
                .unwrap_err()
                .to_string()
                .contains("state")
        );
        assert!(parse_manual_callback("state=state-123", expected)
            .unwrap_err()
            .to_string()
            .contains("code"));
        assert!(parse_manual_callback(
            "http://localhost:1455/other?code=x&state=state-123",
            expected
        )
        .unwrap_err()
        .to_string()
        .contains("unexpected callback path"));
        assert!(parse_manual_callback(
            "http://localhost:1455/auth/callback?error=access_denied&state=state-123",
            expected
        )
        .unwrap_err()
        .to_string()
        .contains("access_denied"));
        assert!(parse_manual_callback("   ", expected).is_err());
    }

    #[test]
    fn plan_notice_only_warns_free_or_unknown_plans() {
        for paid in [
            "plus",
            "Plus",
            " plus ",
            "pro",
            "promax",
            "Pro",
            "ProMax",
            "PROMAX",
            "team",
            "business",
            "enterprise",
            "edu",
        ] {
            assert!(is_paid_plan(Some(paid)), "{paid}");
            assert_eq!(plan_notice(Some(paid)), None, "{paid}");
        }
        for unpaid in [Some("free"), Some("Free"), Some(""), None] {
            assert!(!is_paid_plan(unpaid), "{unpaid:?}");
            assert_eq!(plan_notice(unpaid), Some(PAID_PLAN_NOTICE), "{unpaid:?}");
        }
    }

    #[test]
    fn status_and_login_summary_never_expose_token_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let jwt = synthetic_jwt_with("plus", Some("plus-user@example.com"));
        let creds = AuthCredentials {
            access_token: jwt.clone(),
            refresh_token: Some("refresh-super-secret-value".to_owned()),
            account_id: "acct-plus-1".to_owned(),
            expires_at: 1_800_000_000,
            plan_type: Some("plus".to_owned()),
            email: Some("plus-user@example.com".to_owned()),
        };
        save_credentials(&path, &creds).unwrap();

        let now = 1_799_996_400;
        let status = inspect_status(&path, now);
        assert!(status.is_active());
        assert!(status.is_fresh());
        let output = format_status(&path, &status, now, None);
        assert!(output.contains("Signed in: yes"));
        assert!(output.contains("plus-user@example.com"));
        assert!(output.contains("acct-plus-1"));
        assert!(output.contains("Plan: plus"));
        assert!(output.contains("Expires: 2027-01-15"));
        assert!(output.contains(&path.display().to_string()));
        assert!(!output.contains(PAID_PLAN_NOTICE));
        assert!(!output.contains("refresh-super-secret-value"));
        assert!(!output.contains(&jwt));
        for part in jwt.split('.') {
            assert!(!output.contains(part));
        }

        let summary = format_login_success(&path, &creds, now, "Signed in to skyiphone.");
        assert!(summary.contains("Email: plus-user@example.com"));
        assert!(summary.contains("Plan: plus"));
        assert!(!summary.contains(PAID_PLAN_NOTICE));
        assert!(!summary.contains("refresh-super-secret-value"));
        assert!(!summary.contains(&jwt));

        let missing = dir.path().join("missing.json");
        let signed_out = inspect_status(&missing, now);
        assert!(!signed_out.is_active());
        let out_text = format_status(&missing, &signed_out, now, None);
        assert!(out_text.contains("Signed in: no"));
        assert!(out_text.contains("skyiphone login"));
        assert!(out_text.contains("skyiphone login --manual"));
        assert!(out_text.contains("skyiphone login --import-codex"));

        let expired_no_refresh = AuthStatus::SignedIn {
            creds: AuthCredentials {
                refresh_token: None,
                expires_at: 100,
                ..creds.clone()
            },
            expired: true,
            can_refresh: false,
        };
        assert!(!expired_no_refresh.is_active());
        assert!(!expired_no_refresh.is_fresh());
        let expired_text = format_status(&path, &expired_no_refresh, now, None);
        assert!(expired_text.contains("no (credentials expired)"));
        assert!(expired_text.contains("skyiphone login --force"));
    }

    #[test]
    fn login_guidance_lists_methods_in_order_and_flags_existing_codex() {
        let base = login_guidance(None);
        let browser = base.find("skyiphone login").unwrap();
        let manual = base.find("skyiphone login --manual").unwrap();
        let import = base.find("skyiphone login --import-codex").unwrap();
        assert!(browser < manual && manual < import);
        assert!(!base.contains("Found "));

        let codex_path = Path::new("/home/test/.codex/auth.json");
        let with_codex = login_guidance(Some(codex_path));
        assert!(with_codex.contains("Found /home/test/.codex/auth.json"));
        assert!(with_codex.contains("import it directly"));

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("auth.json");
        let err = require_sign_in(&missing).unwrap_err().to_string();
        assert!(err.contains("skyiphone login"));
        assert!(err.contains("skyiphone login --manual"));
        assert!(err.contains("skyiphone login --import-codex"));
    }

    #[test]
    fn logout_removes_managed_credentials_but_refuses_external_files() {
        let dir = tempfile::tempdir().unwrap();
        let sky_dir = dir.path().join(".skyiphone");
        fs::create_dir_all(&sky_dir).unwrap();
        let managed = sky_dir.join("auth.json");
        fs::write(&managed, "{}").unwrap();

        let codex_dir = dir.path().join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let external = codex_dir.join("auth.json");
        fs::write(&external, "{\"tokens\":{}}").unwrap();

        let traversal = sky_dir.join("..").join(".codex").join("auth.json");
        assert_eq!(
            logout_credentials(&traversal, &sky_dir).unwrap(),
            LogoutOutcome::RefusedExternal(traversal.clone())
        );
        assert!(external.exists());

        assert_eq!(
            logout_credentials(&external, &sky_dir).unwrap(),
            LogoutOutcome::RefusedExternal(external.clone())
        );
        assert!(external.exists());
        assert_eq!(fs::read_to_string(&external).unwrap(), "{\"tokens\":{}}");

        let outside = dir.path().join("custom.json");
        fs::write(&outside, "{}").unwrap();
        assert_eq!(
            logout_credentials(&outside, &sky_dir).unwrap(),
            LogoutOutcome::RefusedExternal(outside.clone())
        );
        assert!(outside.exists());

        assert_eq!(
            logout_credentials(&managed, &sky_dir).unwrap(),
            LogoutOutcome::Removed(managed.clone())
        );
        assert!(!managed.exists());
        assert_eq!(
            logout_credentials(&managed, &sky_dir).unwrap(),
            LogoutOutcome::NotLoggedIn(managed)
        );
    }

    #[test]
    fn formats_utc_timestamps_accurately() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(
            format_utc_timestamp(1_709_164_800),
            "2024-02-29 00:00:00 UTC"
        );
        assert_eq!(
            format_utc_timestamp(1_900_000_000),
            "2030-03-17 17:46:40 UTC"
        );
        assert_eq!(format_expiry(0, 100), "unknown");
        assert!(format_expiry(50, 100).ends_with("(expired)"));
    }
}
