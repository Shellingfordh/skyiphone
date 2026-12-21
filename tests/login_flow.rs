use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::json;
use sha2::{Digest, Sha256};
use skyiphone::auth::{
    login_browser_with, login_manual_with_io, pkce_challenge, OAuthConfig, PAID_PLAN_NOTICE,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

const MOCK_ACCESS_SECRET: &str = "mock-access-secret-never-print";
const MOCK_REFRESH_SECRET: &str = "mock-refresh-secret-never-print";

#[derive(Clone)]
struct MockOAuthState {
    codes: Arc<Mutex<HashMap<String, IssuedCode>>>,
    plan: String,
    email: Option<String>,
    fail_token_exchange: bool,
    token_requests: Arc<Mutex<Vec<HashMap<String, String>>>>,
}

#[derive(Clone)]
struct IssuedCode {
    challenge: String,
    redirect_uri: String,
}

impl MockOAuthState {
    fn new(plan: &str, email: Option<&str>) -> Self {
        Self {
            codes: Arc::new(Mutex::new(HashMap::new())),
            plan: plan.to_owned(),
            email: email.map(str::to_owned),
            fail_token_exchange: false,
            token_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

fn synthetic_jwt(plan: &str, email: Option<&str>, account_id: &str) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let mut payload = json!({
        "exp": 4_102_444_800_i64,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account_id,
            "chatgpt_plan_type": plan
        }
    });
    if let Some(email) = email {
        payload["email"] = json!(email);
    }
    format!(
        "{header}.{}.sig",
        URL_SAFE_NO_PAD.encode(payload.to_string())
    )
}

fn decode_form(body: &str) -> HashMap<String, String> {
    body.split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((decode_component(k), decode_component(v)))
        })
        .collect()
}

fn decode_component(s: &str) -> String {
    let bytes = s.as_bytes();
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

async fn start_mock_oauth(state: MockOAuthState) -> String {
    async fn authorize(
        State(state): State<MockOAuthState>,
        Query(params): Query<HashMap<String, String>>,
    ) -> impl IntoResponse {
        assert_eq!(
            params.get("response_type").map(String::as_str),
            Some("code")
        );
        assert_eq!(
            params.get("client_id").map(String::as_str),
            Some("app_EMoamEEZ73f0CkXaXp7hrann")
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        let redirect_uri = params.get("redirect_uri").cloned().unwrap();
        let challenge = params.get("code_challenge").cloned().unwrap();
        let oauth_state = params.get("state").cloned().unwrap();
        let code = format!("mock-code-{}", uuid::Uuid::new_v4().simple());
        state.codes.lock().await.insert(
            code.clone(),
            IssuedCode {
                challenge,
                redirect_uri: redirect_uri.clone(),
            },
        );
        let location = format!("{redirect_uri}?code={code}&state={oauth_state}");
        (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
    }

    async fn token(State(state): State<MockOAuthState>, body: String) -> impl IntoResponse {
        let form = decode_form(&body);
        state.token_requests.lock().await.push(form.clone());
        if state.fail_token_exchange {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_grant"})),
            )
                .into_response();
        }
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        assert_eq!(
            form.get("client_id").map(String::as_str),
            Some("app_EMoamEEZ73f0CkXaXp7hrann")
        );
        let code = form.get("code").unwrap();
        let issued = state.codes.lock().await.remove(code).expect("known code");
        assert_eq!(form.get("redirect_uri"), Some(&issued.redirect_uri));
        let verifier = form.get("code_verifier").unwrap();
        assert_eq!(pkce_challenge(verifier), issued.challenge);
        let _ = Sha256::digest(verifier.as_bytes());

        let access_token = format!(
            "{}.{MOCK_ACCESS_SECRET}",
            synthetic_jwt(&state.plan, None, "acct-mock-oauth")
        );
        let id_token = synthetic_jwt(&state.plan, state.email.as_deref(), "acct-mock-oauth");
        (
            StatusCode::OK,
            Json(json!({
                "access_token": access_token,
                "id_token": id_token,
                "refresh_token": MOCK_REFRESH_SECRET,
                "expires_in": 3600
            })),
        )
            .into_response()
    }

    let app = Router::new()
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn local_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

fn extract_query_param(url: &str, key: &str) -> String {
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or(url);
    decode_form(query).remove(key).unwrap()
}

#[tokio::test]
async fn browser_login_runs_full_pkce_callback_against_mock_oauth() {
    let mock = MockOAuthState::new("pro", Some("browser@example.com"));
    let base = start_mock_oauth(mock.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join("home/.skyiphone/auth.json");
    let cfg = OAuthConfig {
        authorize_url: format!("{base}/authorize"),
        token_url: format!("{base}/token"),
        callback_port: 0,
    };

    let (html_tx, html_rx) = tokio::sync::oneshot::channel();
    let creds = login_browser_with(&auth_file, &cfg, move |url| {
        assert!(url.starts_with("http://127.0.0.1:"));
        let url = url.to_owned();
        tokio::spawn(async move {
            let client = local_client();
            let auth_resp = client.get(url).send().await.unwrap();
            assert_eq!(auth_resp.status(), StatusCode::FOUND);
            let location = auth_resp
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap()
                .replace("localhost", "127.0.0.1");
            let cb_resp = client.get(location).send().await.unwrap();
            let status = cb_resp.status();
            let body = cb_resp.text().await.unwrap();
            let _ = html_tx.send((status, body));
        });
        Ok(())
    })
    .await
    .unwrap();

    let (status, html) = html_rx.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert!(
        html.contains("Signed in to skyiphone — you can close this tab and return to the terminal.")
    );
    assert_eq!(creds.account_id, "acct-mock-oauth");
    assert_eq!(creds.plan_type.as_deref(), Some("pro"));
    assert_eq!(creds.email.as_deref(), Some("browser@example.com"));
    assert_eq!(creds.refresh_token.as_deref(), Some(MOCK_REFRESH_SECRET));
    let saved = skyiphone::auth::load_credentials(&auth_file).unwrap();
    assert_eq!(saved.email.as_deref(), Some("browser@example.com"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&auth_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(mock.token_requests.lock().await.len(), 1);
}

#[tokio::test]
async fn browser_login_reports_token_exchange_failure_in_callback_html() {
    let mut mock = MockOAuthState::new("pro", None);
    mock.fail_token_exchange = true;
    let base = start_mock_oauth(mock).await;
    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join("auth.json");
    let cfg = OAuthConfig {
        authorize_url: format!("{base}/authorize"),
        token_url: format!("{base}/token"),
        callback_port: 0,
    };

    let (html_tx, html_rx) = tokio::sync::oneshot::channel();
    let err = login_browser_with(&auth_file, &cfg, move |url| {
        let url = url.to_owned();
        tokio::spawn(async move {
            let client = local_client();
            let auth_resp = client.get(url).send().await.unwrap();
            let location = auth_resp
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap()
                .replace("localhost", "127.0.0.1");
            let cb_resp = client.get(location).send().await.unwrap();
            let status = cb_resp.status();
            let body = cb_resp.text().await.unwrap();
            let _ = html_tx.send((status, body));
        });
        Ok(())
    })
    .await
    .unwrap_err();

    assert!(err.to_string().contains("HTTP 400"));
    let (status, html) = html_rx.await.unwrap();
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(html.contains("Sign-in failed"));
    assert!(html.contains("HTTP 400"));
    assert!(!auth_file.exists());
}

#[derive(Clone, Default)]
struct SharedBuffer(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SharedBuffer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

async fn drive_manual_login(
    auth_file: &Path,
    cfg: &OAuthConfig,
    paste_query_only: bool,
    tamper_state: bool,
) -> (
    Result<skyiphone::auth::AuthCredentials, anyhow::Error>,
    String,
) {
    let (tx, rx) = tokio::io::duplex(256);
    let mut reader = tokio::io::BufReader::new(rx);
    let buffer = SharedBuffer::default();
    let mut writer = buffer.clone();
    let auth_file = auth_file.to_path_buf();
    let cfg = cfg.clone();
    let login = tokio::spawn(async move {
        login_manual_with_io(&auth_file, &cfg, &mut reader, &mut writer).await
    });

    let authorize_url = loop {
        tokio::task::yield_now().await;
        let printed = buffer.text();
        if printed.contains("Paste callback URL") {
            break printed
                .lines()
                .map(str::trim)
                .find(|l| l.contains("/authorize?"))
                .unwrap()
                .to_owned();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };

    let client = local_client();
    let resp = client.get(&authorize_url).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::FOUND);
    let mut location = resp
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    if tamper_state {
        location = location.replace("state=", "state=tampered-");
    }
    let pasted = if paste_query_only {
        location.split_once('?').unwrap().1.to_owned()
    } else {
        location
    };

    let mut tx = tx;
    tx.write_all(format!("\n{pasted}\n").as_bytes())
        .await
        .unwrap();
    drop(tx);
    let res = login.await.unwrap();
    (res, buffer.text())
}

#[tokio::test]
async fn manual_login_exchanges_pasted_url_or_query_and_rejects_wrong_state() {
    let mock = MockOAuthState::new("plus", Some("manual@example.com"));
    let base = start_mock_oauth(mock.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let auth_file = tmp.path().join("auth.json");
    let cfg = OAuthConfig {
        authorize_url: format!("{base}/authorize"),
        token_url: format!("{base}/token"),
        callback_port: 1455,
    };

    let (err, printed) = drive_manual_login(&auth_file, &cfg, false, true).await;
    assert!(err.unwrap_err().to_string().contains("state mismatch"));
    assert!(printed.contains("page may fail to load"));
    assert!(printed.contains("http://localhost:1455/auth/callback"));
    assert!(!auth_file.exists());
    assert_eq!(mock.token_requests.lock().await.len(), 0);

    let (creds, _) = drive_manual_login(&auth_file, &cfg, false, false).await;
    let creds = creds.unwrap();
    assert_eq!(creds.plan_type.as_deref(), Some("plus"));
    assert_eq!(creds.email.as_deref(), Some("manual@example.com"));
    assert!(auth_file.exists());

    std::fs::remove_file(&auth_file).unwrap();
    let (creds2, _) = drive_manual_login(&auth_file, &cfg, true, false).await;
    assert_eq!(creds2.unwrap().account_id, "acct-mock-oauth");
    assert_eq!(mock.token_requests.lock().await.len(), 2);
}

fn skyiphone_bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_skyiphone"));
    cmd.env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("SKYIPHONE_AUTH_FILE")
        .env_remove("CODEX_HOME")
        .env("NO_PROXY", "127.0.0.1,localhost");
    cmd
}

fn read_until(haystack: &mut Vec<u8>, reader: &mut impl Read, needle: &str) {
    let mut buf = [0u8; 1024];
    while !String::from_utf8_lossy(haystack).contains(needle) {
        let n = reader.read(&mut buf).unwrap();
        assert!(n > 0, "child closed stdout before printing {needle:?}");
        haystack.extend_from_slice(&buf[..n]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_manual_login_status_force_logout_and_guidance_end_to_end() {
    let mock = MockOAuthState::new("plus", Some("cli-user@example.com"));
    let base = start_mock_oauth(mock.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let auth_file = home.join(".skyiphone/auth.json");

    let mut child = skyiphone_bin()
        .env("HOME", &home)
        .args([
            "login",
            "--manual",
            "--authorize-url",
            &format!("{base}/authorize"),
            "--token-url",
            &format!("{base}/token"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdout_prefix = Vec::new();
    {
        let stdout = child.stdout.as_mut().unwrap();
        read_until(&mut stdout_prefix, stdout, "Paste callback URL");
    }
    let prompt_text = String::from_utf8_lossy(&stdout_prefix).into_owned();
    let authorize_line = prompt_text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with(&format!("{base}/authorize?")))
        .expect("printed clickable authorize URL");
    let state = extract_query_param(authorize_line, "state");
    let client = local_client();
    let auth_resp = client.get(authorize_line).send().await.unwrap();
    assert_eq!(auth_resp.status(), StatusCode::FOUND);
    let callback_url = auth_resp
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(callback_url.contains(&format!("state={state}")));

    {
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{callback_url}").unwrap();
    }
    let out = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut full_stdout = prompt_text;
    full_stdout.push_str(&String::from_utf8_lossy(&out.stdout));
    assert!(full_stdout.contains("Signed in to skyiphone."));
    assert!(full_stdout.contains("Email: cli-user@example.com"));
    assert!(full_stdout.contains("Plan: plus"));
    assert!(full_stdout.contains(&auth_file.display().to_string()));
    assert!(!full_stdout.contains(PAID_PLAN_NOTICE));
    assert!(!full_stdout.contains(MOCK_ACCESS_SECRET));
    assert!(!full_stdout.contains(MOCK_REFRESH_SECRET));

    let again = skyiphone_bin()
        .env("HOME", &home)
        .arg("login")
        .output()
        .unwrap();
    assert!(again.status.success());
    let again_stdout = String::from_utf8_lossy(&again.stdout);
    assert!(again_stdout.contains("Already signed in."));
    assert!(again_stdout.contains("--force"));
    assert!(!again_stdout.contains("Opening your browser"));

    let status = skyiphone_bin()
        .env("HOME", &home)
        .args(["login", "--status"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let status_stdout = String::from_utf8_lossy(&status.stdout);
    assert!(status_stdout.contains("Signed in: yes"));
    assert!(status_stdout.contains("Plan: plus"));
    assert!(status_stdout.contains("cli-user@example.com"));
    assert!(status_stdout.contains("Expires:"));
    assert!(status_stdout.contains(&auth_file.display().to_string()));
    assert!(!status_stdout.contains(PAID_PLAN_NOTICE));
    assert!(!status_stdout.contains(MOCK_ACCESS_SECRET));
    assert!(!status_stdout.contains(MOCK_REFRESH_SECRET));

    let external: PathBuf = home.join(".codex/auth.json");
    std::fs::write(&external, r#"{"tokens":{"access_token":"keep-me"}}"#).unwrap();
    let refused = skyiphone_bin()
        .env("HOME", &home)
        .args(["logout", "--auth-file", external.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Refusing to delete external"));
    assert!(external.exists());

    let codex_jwt = synthetic_jwt("promax", Some("codex@example.com"), "acct-codex");
    std::fs::write(
        &external,
        json!({
            "tokens": {
                "access_token": codex_jwt,
                "refresh_token": "codex-refresh-secret",
                "account_id": "acct-codex"
            }
        })
        .to_string(),
    )
    .unwrap();

    std::fs::remove_file(&auth_file).unwrap();
    let run_unauth = skyiphone_bin()
        .env("HOME", &home)
        .args(["run", "--once", "--text", "hi"])
        .output()
        .unwrap();
    assert!(!run_unauth.status.success());
    let run_err = String::from_utf8_lossy(&run_unauth.stderr);
    assert!(run_err.contains("skyiphone login"));
    assert!(run_err.contains("skyiphone login --manual"));
    assert!(run_err.contains("skyiphone login --import-codex"));
    assert!(run_err.contains("Found "));
    assert!(run_err.contains(".codex/auth.json"));

    let serve_unauth = skyiphone_bin()
        .env("HOME", &home)
        .arg("serve")
        .output()
        .unwrap();
    assert!(!serve_unauth.status.success());
    let serve_err = String::from_utf8_lossy(&serve_unauth.stderr);
    assert!(serve_err.contains("skyiphone login --manual"));
    assert!(serve_err.contains("skyiphone login --import-codex"));

    let signed_out = skyiphone_bin()
        .env("HOME", &home)
        .args(["login", "--status"])
        .output()
        .unwrap();
    assert!(!signed_out.status.success());
    let signed_out_stdout = String::from_utf8_lossy(&signed_out.stdout);
    assert!(signed_out_stdout.contains("Signed in: no"));
    assert!(signed_out_stdout.contains("skyiphone login"));

    let imported = skyiphone_bin()
        .env("HOME", &home)
        .args(["login", "--import-codex"])
        .output()
        .unwrap();
    assert!(
        imported.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let imported_stdout = String::from_utf8_lossy(&imported.stdout);
    assert!(imported_stdout.contains("Imported Codex credentials"));
    assert!(imported_stdout.contains("Plan: promax"));
    assert!(imported_stdout.contains("Expires:"));
    assert!(!imported_stdout.contains(PAID_PLAN_NOTICE));
    assert!(!imported_stdout.contains("codex-refresh-secret"));
    assert!(external.exists());

    let logged_out = skyiphone_bin()
        .env("HOME", &home)
        .arg("logout")
        .output()
        .unwrap();
    assert!(logged_out.status.success());
    assert!(!auth_file.exists());
    assert!(external.exists());

    let mcp_unauth = skyiphone_bin()
        .env("HOME", &home)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mcp_out = mcp_unauth.wait_with_output().unwrap();
    let mcp_stdout = String::from_utf8_lossy(&mcp_out.stdout);
    assert!(
        mcp_stdout.trim().is_empty(),
        "stdout must stay JSON-RPC clean"
    );
    let mcp_stderr = String::from_utf8_lossy(&mcp_out.stderr);
    assert!(mcp_stderr.contains("skyiphone login --manual"));
    assert!(mcp_stderr.contains("skyiphone login --import-codex"));
}
