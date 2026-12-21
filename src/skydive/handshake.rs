use serde::Deserialize;
use serde_json::{json, Value};
use thiserror::Error;

use crate::auth::AuthCredentials;

pub const DEFAULT_SD_URL: &str = "https://chatgpt.com/realtime/sd";
pub const SKYDIVE_USER_AGENT: &str = "Skydive/1.0 (macOS) SkydiveEvents/1";
pub const OAI_CLIENT_VERSION: &str = "26.1212.21740";
pub const DEFAULT_MODEL: &str = "sd-fast";
pub const ULTRAFAST_MODEL: &str = "sd-ultrafast";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionConfig {
    pub platform: String,
    pub reasoning_effort: String,
    pub model: Option<String>,
}

pub fn is_valid_model_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

#[derive(Debug, Clone, Deserialize)]
pub struct HandshakeResponse {
    pub session: HandshakeSession,
    pub transport: HandshakeTransport,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HandshakeSession {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HandshakeTransport {
    pub sdp: String,
}

#[derive(Debug, Error)]
pub enum SkydiveError {
    #[error(
        "Skydive access denied (HTTP 403 forbidden). Live Skydive control requires an active \
         paid ChatGPT subscription (Plus, Pro, or ProMax) with Skydive access enabled. Server said: {0}"
    )]
    Forbidden(String),
    #[error(
        "Skydive authentication failed (HTTP 401). Run `skyiphone login` to refresh your session."
    )]
    Unauthorized,
    #[error("Skydive handshake failed with HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("Skydive handshake transport error: {0}")]
    Transport(#[from] anyhow::Error),
}

pub fn build_handshake_body(offer_sdp: &str, platform: &str, reasoning_effort: &str) -> Value {
    build_handshake_body_with_config(
        offer_sdp,
        &SessionConfig {
            platform: platform.to_owned(),
            reasoning_effort: reasoning_effort.to_owned(),
            model: None,
        },
    )
}

pub fn build_handshake_body_with_config(offer_sdp: &str, config: &SessionConfig) -> Value {
    let platform = if config.platform == "windows" {
        "windows"
    } else {
        "macos"
    };
    let mut session = json!({
        "type": "skydive",
        "computer": {
            "platform": platform,
            "reasoning_effort": config.reasoning_effort,
            "drawing": {"supported": []},
            "previews": [],
            "timing": {"client_action_freshness": 1}
        }
    });
    if let Some(model) = config
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        session["model"] = json!(model);
    }
    json!({
        "session": session,
        "transport": {
            "type": "webrtc",
            "sdp": offer_sdp
        }
    })
}

pub async fn create_session(
    client: &reqwest::Client,
    sd_url: &str,
    creds: &AuthCredentials,
    offer_sdp: &str,
    platform: &str,
    reasoning_effort: &str,
) -> Result<HandshakeResponse, SkydiveError> {
    create_session_with_config(
        client,
        sd_url,
        creds,
        offer_sdp,
        &SessionConfig {
            platform: platform.to_owned(),
            reasoning_effort: reasoning_effort.to_owned(),
            model: None,
        },
    )
    .await
}

pub async fn create_session_with_config(
    client: &reqwest::Client,
    sd_url: &str,
    creds: &AuthCredentials,
    offer_sdp: &str,
    config: &SessionConfig,
) -> Result<HandshakeResponse, SkydiveError> {
    let body = build_handshake_body_with_config(offer_sdp, config);
    let resp = client
        .post(sd_url)
        .header("Authorization", format!("Bearer {}", creds.access_token))
        .header("ChatGPT-Account-ID", &creds.account_id)
        .header("User-Agent", SKYDIVE_USER_AGENT)
        .header("OAI-Client-Version", OAI_CLIENT_VERSION)
        .header("X-Skydive-Preview", "1")
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| SkydiveError::Transport(anyhow::anyhow!(e)))?;

    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| SkydiveError::Transport(anyhow::anyhow!(e)))?;
    if status.as_u16() == 403 {
        let text = String::from_utf8_lossy(&bytes);
        let brief = if text.trim().is_empty() {
            "forbidden".to_owned()
        } else {
            text.chars().take(300).collect()
        };
        return Err(SkydiveError::Forbidden(brief));
    }
    if status.as_u16() == 401 {
        return Err(SkydiveError::Unauthorized);
    }
    if status.as_u16() != 201 {
        return Err(SkydiveError::Http {
            status: status.as_u16(),
            body: String::from_utf8_lossy(&bytes).chars().take(500).collect(),
        });
    }
    serde_json::from_slice::<HandshakeResponse>(&bytes)
        .map_err(|e| SkydiveError::Transport(anyhow::anyhow!("invalid 201 handshake JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn handshake_body_matches_verified_protocol() {
        let body = build_handshake_body("v=0\r\n", "macos", "low");
        assert_eq!(
            body,
            json!({
                "session": {
                    "type": "skydive",
                    "computer": {
                        "platform": "macos",
                        "reasoning_effort": "low",
                        "drawing": {"supported": []},
                        "previews": [],
                        "timing": {"client_action_freshness": 1}
                    }
                },
                "transport": {"type": "webrtc", "sdp": "v=0\r\n"}
            })
        );
        let win = build_handshake_body("v=0\r\n", "windows", "medium");
        assert_eq!(win["session"]["computer"]["platform"], "windows");
        let android_coerced = build_handshake_body("v=0\r\n", "android", "low");
        assert_eq!(android_coerced["session"]["computer"]["platform"], "macos");
    }

    #[test]
    fn forbidden_error_explains_plan_requirement() {
        let err = SkydiveError::Forbidden("forbidden".to_owned()).to_string();
        assert!(err.contains("403"));
        assert!(err.contains("paid ChatGPT subscription"));
        assert!(err.contains("Plus, Pro, or ProMax"));
    }

    #[test]
    fn session_config_serializes_optional_model() {
        let without_model = build_handshake_body_with_config(
            "v=0\r\n",
            &SessionConfig {
                platform: "macos".to_owned(),
                reasoning_effort: "low".to_owned(),
                model: None,
            },
        );
        assert!(without_model["session"].get("model").is_none());

        let blank = build_handshake_body_with_config(
            "v=0\r\n",
            &SessionConfig {
                platform: "macos".to_owned(),
                reasoning_effort: "low".to_owned(),
                model: Some("  ".to_owned()),
            },
        );
        assert!(blank["session"].get("model").is_none());

        for slug in [
            DEFAULT_MODEL,
            ULTRAFAST_MODEL,
            "sd-custom_v2",
            "custom-model-v1",
        ] {
            let body = build_handshake_body_with_config(
                "v=0\r\n",
                &SessionConfig {
                    platform: "macos".to_owned(),
                    reasoning_effort: "low".to_owned(),
                    model: Some(format!("  {slug}  ")),
                },
            );
            assert_eq!(body["session"]["model"], json!(slug));
            assert_eq!(body["session"]["type"], "skydive");
        }
    }

    #[test]
    fn model_slug_validation_matches_official_grammar() {
        for ok in [
            "sd-fast",
            "sd-ultrafast",
            "a",
            "0",
            "sd_custom-1",
            &"a".repeat(64),
        ] {
            assert!(is_valid_model_slug(ok), "expected valid slug: {ok:?}");
        }
        for bad in [
            "",
            "-sd-fast",
            "_sd",
            "SD-FAST",
            "sd.fast",
            "sd fast",
            "sd/fast",
            &"a".repeat(65),
        ] {
            assert!(!is_valid_model_slug(bad), "expected invalid slug: {bad:?}");
        }
    }
}
