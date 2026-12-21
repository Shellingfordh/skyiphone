use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Coord {
    Absolute { absolute: f64 },
    Relative { relative: f64 },
    Scalar(f64),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type")]
pub enum ComputerCommand {
    #[serde(rename = "computer.move")]
    Move { x: Coord, y: Coord },
    #[serde(rename = "computer.click")]
    Click {
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        x: Option<Coord>,
        #[serde(default)]
        y: Option<Coord>,
    },
    #[serde(rename = "computer.drag")]
    Drag {
        #[serde(default)]
        x: Option<Coord>,
        #[serde(default)]
        y: Option<Coord>,
    },
    #[serde(rename = "computer.release")]
    Release,
    #[serde(rename = "computer.scroll")]
    Scroll {
        #[serde(default)]
        dx: Option<Coord>,
        #[serde(default)]
        dy: Option<Coord>,
        #[serde(default)]
        x: Option<Coord>,
        #[serde(default)]
        y: Option<Coord>,
    },
    #[serde(rename = "computer.sleep")]
    Sleep {
        #[serde(default)]
        ms: Option<f64>,
    },
    #[serde(rename = "computer.press", alias = "computer.key")]
    Press {
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        name: Option<String>,
    },
    #[serde(rename = "computer.text", alias = "computer.type")]
    Text { text: String },
    #[serde(rename = "computer.stop")]
    Stop,
    #[serde(rename = "computer.wait")]
    Wait,
    #[serde(rename = "computer.fling")]
    Fling {
        #[serde(default)]
        x: Option<Coord>,
        #[serde(default)]
        y: Option<Coord>,
        #[serde(default)]
        dx: Option<Coord>,
        #[serde(default)]
        dy: Option<Coord>,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    #[serde(rename = "computer.pinch")]
    Pinch {
        #[serde(default)]
        x: Option<Coord>,
        #[serde(default)]
        y: Option<Coord>,
        #[serde(default)]
        scale: Option<f64>,
        #[serde(default)]
        span: Option<f64>,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    #[serde(rename = "computer.long_press")]
    LongPress {
        #[serde(default)]
        x: Option<Coord>,
        #[serde(default)]
        y: Option<Coord>,
        #[serde(default)]
        ms: Option<u64>,
    },
    #[serde(rename = "computer.gesture")]
    Gesture { name: String },
    #[serde(rename = "computer.launch_app", alias = "computer.open_app")]
    LaunchApp { app: String },
    #[serde(rename = "computer.tap_text", alias = "computer.click_text")]
    TapText { text: String },
    #[serde(other)]
    Unknown,
}

impl<'de> Deserialize<'de> for ComputerCommand {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        Self::from_value(v).map_err(serde::de::Error::custom)
    }
}

impl ComputerCommand {
    pub fn from_value(v: Value) -> Result<Self, String> {
        let kind = v
            .get("type")
            .and_then(|t| t.as_str())
            .ok_or_else(|| "computer command missing 'type'".to_owned())?;
        match kind {
            "computer.move" => {
                let x: Coord = serde_json::from_value(
                    v.get("x").cloned().unwrap_or(Coord::Scalar(0.0).to_value()),
                )
                .map_err(|e| format!("invalid move x: {e}"))?;
                let y: Coord = serde_json::from_value(
                    v.get("y").cloned().unwrap_or(Coord::Scalar(0.0).to_value()),
                )
                .map_err(|e| format!("invalid move y: {e}"))?;
                Ok(Self::Move { x, y })
            }
            "computer.click" => Ok(Self::Click {
                button: v.get("button").and_then(|b| b.as_str()).map(str::to_owned),
                x: parse_opt_coord(&v, "x")?,
                y: parse_opt_coord(&v, "y")?,
            }),
            "computer.drag" => Ok(Self::Drag {
                x: parse_opt_coord(&v, "x")?,
                y: parse_opt_coord(&v, "y")?,
            }),
            "computer.release" => Ok(Self::Release),
            "computer.scroll" => Ok(Self::Scroll {
                dx: parse_opt_coord(&v, "dx")?,
                dy: parse_opt_coord(&v, "dy")?,
                x: parse_opt_coord(&v, "x")?,
                y: parse_opt_coord(&v, "y")?,
            }),
            "computer.sleep" => Ok(Self::Sleep {
                ms: v.get("ms").and_then(|m| m.as_f64()),
            }),
            "computer.press" | "computer.key" => Ok(Self::Press {
                key: v.get("key").and_then(|k| k.as_str()).map(str::to_owned),
                name: v.get("name").and_then(|k| k.as_str()).map(str::to_owned),
            }),
            "computer.text" | "computer.type" => Ok(Self::Text {
                text: v
                    .get("text")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_owned(),
            }),
            "computer.stop" => Ok(Self::Stop),
            "computer.wait" => Ok(Self::Wait),
            "computer.fling" => Ok(Self::Fling {
                x: parse_opt_coord(&v, "x")?,
                y: parse_opt_coord(&v, "y")?,
                dx: parse_opt_coord(&v, "dx")?,
                dy: parse_opt_coord(&v, "dy")?,
                duration_ms: v.get("duration_ms").and_then(|m| m.as_u64()),
            }),
            "computer.pinch" => Ok(Self::Pinch {
                x: parse_opt_coord(&v, "x")?,
                y: parse_opt_coord(&v, "y")?,
                scale: v.get("scale").and_then(|s| s.as_f64()),
                span: v.get("span").and_then(|s| s.as_f64()),
                duration_ms: v.get("duration_ms").and_then(|m| m.as_u64()),
            }),
            "computer.long_press" => Ok(Self::LongPress {
                x: parse_opt_coord(&v, "x")?,
                y: parse_opt_coord(&v, "y")?,
                ms: v.get("ms").and_then(|m| m.as_u64()),
            }),
            "computer.gesture" => Ok(Self::Gesture {
                name: v
                    .get("name")
                    .or_else(|| v.get("gesture"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_owned(),
            }),
            "computer.back" => Ok(Self::Gesture {
                name: "back".to_owned(),
            }),
            "computer.home" => Ok(Self::Gesture {
                name: "home".to_owned(),
            }),
            "computer.recents" => Ok(Self::Gesture {
                name: "recents".to_owned(),
            }),
            "computer.notifications" => Ok(Self::Gesture {
                name: "notifications".to_owned(),
            }),
            "computer.launch_app" | "computer.open_app" => Ok(Self::LaunchApp {
                app: v
                    .get("app")
                    .or_else(|| v.get("package"))
                    .or_else(|| v.get("name"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_owned(),
            }),
            "computer.tap_text" | "computer.click_text" => Ok(Self::TapText {
                text: v
                    .get("text")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_owned(),
            }),
            _ => Ok(Self::Unknown),
        }
        .map_err(|e: String| format!("{kind}: {e}"))
    }
}

impl Coord {
    pub fn to_value(self) -> Value {
        serde_json::to_value(self).unwrap_or(json!(0))
    }
}

fn parse_opt_coord(v: &Value, key: &str) -> Result<Option<Coord>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => serde_json::from_value(val.clone())
            .map(Some)
            .map_err(|e| format!("invalid {key}: {e}")),
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CommandUpdate {
    #[serde(default)]
    pub op: String,
    pub command_id: String,
    #[serde(default)]
    pub input_video_capture_ntp_ms: Option<u64>,
    pub command: ComputerCommand,
}

pub fn is_preview_op(op: &str) -> bool {
    matches!(op, "begin" | "delta" | "cancelled" | "cancel")
}

pub fn is_executable_op(op: &str) -> bool {
    op.is_empty() || op == "ready"
}

fn fmt_coord(c: &Coord) -> String {
    match c {
        Coord::Absolute { absolute } => format!("abs:{absolute:.0}"),
        Coord::Relative { relative } => format!("rel:{relative:.0}"),
        Coord::Scalar(v) => format!("{v:.0}"),
    }
}

fn fmt_opt_coord(c: &Option<Coord>) -> String {
    c.as_ref()
        .map(fmt_coord)
        .unwrap_or_else(|| "cursor".to_owned())
}

pub fn summarize_command(cmd: &ComputerCommand) -> String {
    match cmd {
        ComputerCommand::Move { x, y } => format!("x={} y={}", fmt_coord(x), fmt_coord(y)),
        ComputerCommand::Click { button, x, y } => format!(
            "x={} y={} button={}",
            fmt_opt_coord(x),
            fmt_opt_coord(y),
            button.as_deref().unwrap_or("left")
        ),
        ComputerCommand::Drag { x, y } => {
            format!("x={} y={}", fmt_opt_coord(x), fmt_opt_coord(y))
        }
        ComputerCommand::Release => String::new(),
        ComputerCommand::Scroll { dx, dy, x, y } => format!(
            "dx={} dy={} x={} y={}",
            fmt_opt_coord(dx),
            fmt_opt_coord(dy),
            fmt_opt_coord(x),
            fmt_opt_coord(y)
        ),
        ComputerCommand::Sleep { ms } => format!("ms={}", ms.unwrap_or(0.0)),
        ComputerCommand::Press { key, name } => {
            format!("key={}", key.as_deref().or(name.as_deref()).unwrap_or(""))
        }
        ComputerCommand::Text { text } => format!(
            "chars={} bytes={} ascii={}",
            text.chars().count(),
            text.len(),
            text.is_ascii()
        ),
        ComputerCommand::Stop | ComputerCommand::Wait => String::new(),
        ComputerCommand::Fling {
            x,
            y,
            dx,
            dy,
            duration_ms,
        } => format!(
            "x={} y={} dx={} dy={} duration_ms={:?}",
            fmt_opt_coord(x),
            fmt_opt_coord(y),
            fmt_opt_coord(dx),
            fmt_opt_coord(dy),
            duration_ms
        ),
        ComputerCommand::Pinch {
            x,
            y,
            scale,
            span,
            duration_ms,
        } => format!(
            "x={} y={} scale={:?} span={:?} duration_ms={:?}",
            fmt_opt_coord(x),
            fmt_opt_coord(y),
            scale,
            span,
            duration_ms
        ),
        ComputerCommand::LongPress { x, y, ms } => {
            format!("x={} y={} ms={:?}", fmt_opt_coord(x), fmt_opt_coord(y), ms)
        }
        ComputerCommand::Gesture { name } => format!("name={name}"),
        ComputerCommand::LaunchApp { app } => format!("app={app}"),
        ComputerCommand::TapText { text } => format!("chars={}", text.chars().count()),
        ComputerCommand::Unknown => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServerEvent {
    SessionCreated(Value),
    InputAccepted(Value),
    ComputerCommands {
        batch_seq: Option<u64>,
        updates: Vec<CommandUpdate>,
    },
    SafetyStarted(Value),
    SafetyFinished(Value),
    TelemetryReport(Value),
    Error {
        code: Option<String>,
        message: Option<String>,
        raw: Value,
    },
    Closed(Value),
    Other {
        event_type: String,
        raw: Value,
    },
}

impl ServerEvent {
    pub fn parse(raw_text: &str) -> Result<Self, serde_json::Error> {
        let v: Value = serde_json::from_str(raw_text)?;
        Ok(Self::from_value(v))
    }

    pub fn from_value(v: Value) -> Self {
        let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match ty {
            "session.created" => Self::SessionCreated(v),
            "input.accepted" => Self::InputAccepted(v),
            "computer.commands" => {
                let batch_seq = v.get("batch_seq").and_then(|b| b.as_u64());
                let mut updates = Vec::new();
                if let Some(arr) = v.get("updates").and_then(|u| u.as_array()) {
                    for item in arr {
                        let command_id = item
                            .get("command_id")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_owned();
                        let op = item
                            .get("op")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_owned();
                        let input_video_capture_ntp_ms = item
                            .get("input_video_capture_ntp_ms")
                            .and_then(|c| c.as_u64());
                        if is_preview_op(&op) {
                            tracing::debug!(
                                "computer.commands streaming preview update: op={op} command_id={command_id}"
                            );
                            continue;
                        }
                        if !is_executable_op(&op) {
                            tracing::debug!(
                                "ignoring non-ready computer.commands update: op={op} command_id={command_id}"
                            );
                            continue;
                        }
                        match item.get("command").cloned() {
                            Some(cmd_val) => match ComputerCommand::from_value(cmd_val) {
                                Ok(command) => updates.push(CommandUpdate {
                                    op,
                                    command_id,
                                    input_video_capture_ntp_ms,
                                    command,
                                }),
                                Err(e) => tracing::warn!("failed to decode computer command: {e}"),
                            },
                            None => tracing::warn!(
                                "computer.commands update missing command (op={op}, command_id={command_id})"
                            ),
                        }
                    }
                }
                Self::ComputerCommands { batch_seq, updates }
            }
            "computer.safety.started" => Self::SafetyStarted(v),
            "computer.safety.finished" => Self::SafetyFinished(v),
            "telemetry.report" => Self::TelemetryReport(v),
            "error" => {
                let err = v.get("error").unwrap_or(&v);
                let code = err.get("code").and_then(|c| c.as_str()).map(str::to_owned);
                let message = err
                    .get("message")
                    .and_then(|c| c.as_str())
                    .map(str::to_owned);
                Self::Error {
                    code,
                    message,
                    raw: v,
                }
            }
            "closed" => Self::Closed(v),
            _ => Self::Other {
                event_type: ty.to_owned(),
                raw: v,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandResult {
    pub command_id: String,
    pub status: String,
    pub timestamp: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

pub fn unix_millis_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

pub fn build_input_text_append(text: &str) -> Value {
    json!({
        "type": "input.text.append",
        "event_id": format!("event_{}", Uuid::new_v4().simple()),
        "submission_id": Uuid::new_v4().to_string(),
        "text": text,
        "source": "typed"
    })
}

/// The only verified zero-error acknowledgement format: `results` array + f64 `timestamp`.
pub fn build_command_results(results: Vec<CommandResult>) -> Value {
    json!({
        "type": "computer.command.results",
        "event_id": Uuid::new_v4().to_string(),
        "results": results
    })
}

impl CommandResult {
    pub fn succeeded(command_id: impl Into<String>, timestamp: f64) -> Self {
        Self {
            command_id: command_id.into(),
            status: "succeeded".to_owned(),
            timestamp,
            code: None,
        }
    }

    pub fn failed(command_id: impl Into<String>, timestamp: f64, code: impl Into<String>) -> Self {
        Self {
            command_id: command_id.into(),
            status: "failed".to_owned(),
            timestamp,
            code: Some(code.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_all_computer_commands() {
        let raw = json!({
            "type": "computer.commands",
            "batch_seq": 1,
            "updates": [
                {"op":"ready","command_id":"cmd_1","input_video_capture_ntp_ms":123,"command":{"type":"computer.move","x":{"absolute":330},"y":{"absolute":969}}},
                {"op":"ready","command_id":"cmd_2","command":{"type":"computer.move","x":{"relative":-12},"y":{"relative":40}}},
                {"op":"ready","command_id":"cmd_3","command":{"type":"computer.move","x":100,"y":200}},
                {"op":"ready","command_id":"cmd_4","command":{"type":"computer.click","button":"left"}},
                {"op":"ready","command_id":"cmd_5","command":{"type":"computer.drag"}},
                {"op":"ready","command_id":"cmd_6","command":{"type":"computer.release"}},
                {"op":"ready","command_id":"cmd_7","command":{"type":"computer.scroll","dx":{"relative":10},"dy":-300}},
                {"op":"ready","command_id":"cmd_8","command":{"type":"computer.sleep","ms":250}},
                {"op":"ready","command_id":"cmd_9","command":{"type":"computer.press","key":"enter"}},
                {"op":"ready","command_id":"cmd_10","command":{"type":"computer.key","name":"home"}},
                {"op":"ready","command_id":"cmd_11","command":{"type":"computer.text","text":"hello"}},
                {"op":"ready","command_id":"cmd_12","command":{"type":"computer.type","text":"你好"}},
                {"op":"ready","command_id":"cmd_13","command":{"type":"computer.stop"}},
                {"op":"ready","command_id":"cmd_14","command":{"type":"computer.wait"}},
                {"op":"ready","command_id":"cmd_15","command":{"type":"computer.drawing.stroke","points":[]}}
            ]
        });
        let ServerEvent::ComputerCommands { batch_seq, updates } = ServerEvent::from_value(raw)
        else {
            panic!("expected ComputerCommands");
        };
        assert_eq!(batch_seq, Some(1));
        assert_eq!(updates.len(), 15);
        assert_eq!(
            updates[0].command,
            ComputerCommand::Move {
                x: Coord::Absolute { absolute: 330.0 },
                y: Coord::Absolute { absolute: 969.0 },
            }
        );
        assert_eq!(
            updates[1].command,
            ComputerCommand::Move {
                x: Coord::Relative { relative: -12.0 },
                y: Coord::Relative { relative: 40.0 },
            }
        );
        assert_eq!(
            updates[2].command,
            ComputerCommand::Move {
                x: Coord::Scalar(100.0),
                y: Coord::Scalar(200.0),
            }
        );
        assert_eq!(
            updates[6].command,
            ComputerCommand::Scroll {
                dx: Some(Coord::Relative { relative: 10.0 }),
                dy: Some(Coord::Scalar(-300.0)),
                x: None,
                y: None,
            }
        );
        assert_eq!(
            updates[8].command,
            ComputerCommand::Press {
                key: Some("enter".into()),
                name: None
            }
        );
        assert_eq!(
            updates[9].command,
            ComputerCommand::Press {
                key: None,
                name: Some("home".into())
            }
        );
        assert_eq!(
            updates[10].command,
            ComputerCommand::Text {
                text: "hello".into()
            }
        );
        assert_eq!(
            updates[11].command,
            ComputerCommand::Text {
                text: "你好".into()
            }
        );
        assert_eq!(updates[12].command, ComputerCommand::Stop);
        assert_eq!(updates[13].command, ComputerCommand::Wait);
        assert_eq!(updates[14].command, ComputerCommand::Unknown);
    }

    #[test]
    fn streaming_preview_ops_are_filtered_without_executable_updates() {
        let raw = json!({
            "type": "computer.commands",
            "batch_seq": 9,
            "updates": [
                {"op":"begin","command_id":"prev_1","field":"search","preview":"适"},
                {"op":"delta","command_id":"prev_1","append":"乐肤"},
                {"op":"delta","command_id":"prev_1","append":" PM乳","command":{"type":"computer.text","text":"ignored preview"}} ,
                {"op":"cancelled","command_id":"prev_2","preview":""},
                {"op":"ready","command_id":"cmd_real","command":{"type":"computer.text","text":"适乐肤 PM乳"}}
            ]
        });
        let ServerEvent::ComputerCommands { batch_seq, updates } = ServerEvent::from_value(raw)
        else {
            panic!("expected ComputerCommands");
        };
        assert_eq!(batch_seq, Some(9));
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].command_id, "cmd_real");
        assert_eq!(updates[0].op, "ready");
    }

    #[test]
    fn summarize_command_reports_lengths_and_coordinates() {
        let text = summarize_command(&ComputerCommand::Text {
            text: "适乐肤 PM乳".to_owned(),
        });
        assert!(text.contains("chars=7"));
        assert!(text.contains("ascii=false"));

        let click = summarize_command(&ComputerCommand::Click {
            button: Some("left".to_owned()),
            x: Some(Coord::Absolute { absolute: 240.0 }),
            y: None,
        });
        assert!(click.contains("x=abs:240"));
        assert!(click.contains("y=cursor"));
        assert!(click.contains("button=left"));
    }

    #[test]
    fn command_results_schema_has_timestamp_and_no_forbidden_keys() {
        let ack = build_command_results(vec![
            CommandResult::succeeded("cmd_ok", 1_797_753_409_734.4),
            CommandResult::failed("cmd_bad", 1_797_753_409_800.0, "io_error"),
        ]);
        let s = serde_json::to_string(&ack).unwrap();
        assert!(
            !s.contains("timestamp_ms"),
            "ack must not contain timestamp_ms: {s}"
        );
        assert!(
            !s.contains("batch_seq"),
            "ack must not contain batch_seq: {s}"
        );
        assert_eq!(ack["type"], "computer.command.results");
        assert!(ack["event_id"].as_str().is_some_and(|v| !v.is_empty()));
        let results = ack["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["command_id"], "cmd_ok");
        assert_eq!(results[0]["status"], "succeeded");
        assert!(results[0]["timestamp"].is_f64() || results[0]["timestamp"].is_number());
        assert!(results[0].get("timestamp_ms").is_none());
        assert!(results[0].get("code").is_none());
        assert_eq!(results[1]["status"], "failed");
        assert_eq!(results[1]["code"], "io_error");
    }

    #[test]
    fn input_text_append_and_lifecycle_events() {
        let msg = build_input_text_append("Open settings");
        assert_eq!(msg["type"], "input.text.append");
        assert_eq!(msg["text"], "Open settings");
        assert_eq!(msg["source"], json!("typed"));
        assert!(msg["source"].is_string());
        assert!(Uuid::parse_str(msg["submission_id"].as_str().unwrap()).is_ok());

        assert!(matches!(
            ServerEvent::parse(r#"{"type":"session.created","session":{"id":"s1"}}"#).unwrap(),
            ServerEvent::SessionCreated(_)
        ));
        assert!(matches!(
            ServerEvent::parse(r#"{"type":"input.accepted"}"#).unwrap(),
            ServerEvent::InputAccepted(_)
        ));
        assert!(matches!(
            ServerEvent::parse(r#"{"type":"computer.safety.started"}"#).unwrap(),
            ServerEvent::SafetyStarted(_)
        ));
        assert!(matches!(
            ServerEvent::parse(r#"{"type":"computer.safety.finished"}"#).unwrap(),
            ServerEvent::SafetyFinished(_)
        ));
        assert!(matches!(
            ServerEvent::parse(r#"{"type":"telemetry.report"}"#).unwrap(),
            ServerEvent::TelemetryReport(_)
        ));
        assert!(matches!(
            ServerEvent::parse(r#"{"type":"closed"}"#).unwrap(),
            ServerEvent::Closed(_)
        ));
        match ServerEvent::parse(
            r#"{"type":"error","error":{"code":"invalid_value","message":"bad"}}"#,
        )
        .unwrap()
        {
            ServerEvent::Error { code, message, .. } => {
                assert_eq!(code.as_deref(), Some("invalid_value"));
                assert_eq!(message.as_deref(), Some("bad"));
            }
            _ => panic!("expected Error"),
        }
    }
}
