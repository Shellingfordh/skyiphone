use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::cli::McpAgent;
use crate::skill::codex_home_for;

pub const CODEX_MCP_SNIPPET: &str =
    "[mcp_servers.skyiphone]\ncommand = \"skyiphone\"\nargs = [\"mcp\"]\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeAction {
    Created(String),
    Updated(String),
    AlreadyPresent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpInstallOutcome {
    Installed,
    Updated,
    SkippedExists,
}

#[derive(Debug, Clone)]
pub struct McpInstallResult {
    pub target: PathBuf,
    pub backup: Option<PathBuf>,
    pub outcome: McpInstallOutcome,
}

pub fn json_mcp_snippet() -> Value {
    json!({
        "mcpServers": {
            "skyiphone": {
                "command": "skyiphone",
                "args": ["mcp"]
            }
        }
    })
}

pub fn render_snippet(agent: McpAgent) -> String {
    match agent {
        McpAgent::Codex => CODEX_MCP_SNIPPET.to_owned(),
        McpAgent::Claude | McpAgent::Cursor => {
            let mut s = serde_json::to_string_pretty(&json_mcp_snippet()).expect("valid JSON");
            s.push('\n');
            s
        }
    }
}

pub fn mcp_target_path(agent: McpAgent, home: &Path, custom_dir: Option<&Path>) -> PathBuf {
    match agent {
        McpAgent::Codex => match custom_dir {
            Some(p) if p.file_name().and_then(|s| s.to_str()) == Some("config.toml") => {
                p.to_path_buf()
            }
            Some(dir) => dir.join("config.toml"),
            None => codex_home_for(home).join("config.toml"),
        },
        McpAgent::Claude | McpAgent::Cursor => {
            let dir = custom_dir.unwrap_or_else(|| Path::new("."));
            if dir.extension().and_then(|s| s.to_str()) == Some("json") {
                dir.to_path_buf()
            } else {
                dir.join(".mcp.json")
            }
        }
    }
}

pub fn has_codex_skyiphone_table(toml_text: &str) -> bool {
    for raw in toml_text.lines() {
        let line = raw.trim();
        let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            continue;
        };
        if inner.starts_with('[') {
            continue;
        }
        let parts: Vec<String> = inner
            .split('.')
            .map(|p| p.trim().trim_matches('"').trim_matches('\'').to_owned())
            .collect();
        if parts.len() == 2 && parts[0] == "mcp_servers" && parts[1] == "skyiphone" {
            return true;
        }
    }
    false
}

pub fn merge_codex_toml(existing: Option<&str>) -> MergeAction {
    let Some(raw) = existing.map(str::trim).filter(|s| !s.is_empty()) else {
        return MergeAction::Created(CODEX_MCP_SNIPPET.to_owned());
    };
    if has_codex_skyiphone_table(raw) {
        return MergeAction::AlreadyPresent;
    }
    let mut out = raw.to_owned();
    out.push_str("\n\n");
    out.push_str(CODEX_MCP_SNIPPET);
    MergeAction::Updated(out)
}

pub fn merge_mcp_json(existing: Option<&str>) -> Result<MergeAction> {
    let Some(text) = existing.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(MergeAction::Created(render_snippet(McpAgent::Claude)));
    };
    let mut root: Value = serde_json::from_str(text)
        .context("existing .mcp.json is not valid JSON; fix or move it before installing")?;
    let Some(obj) = root.as_object_mut() else {
        bail!("existing .mcp.json must contain a JSON object at the top level");
    };
    if obj
        .get("mcpServers")
        .and_then(|v| v.as_object())
        .is_some_and(|servers| servers.contains_key("skyiphone"))
    {
        return Ok(MergeAction::AlreadyPresent);
    }
    let entry = obj
        .entry("mcpServers".to_owned())
        .or_insert_with(|| json!({}));
    let Some(servers) = entry.as_object_mut() else {
        bail!("existing .mcp.json field 'mcpServers' must be a JSON object");
    };
    servers.insert(
        "skyiphone".to_owned(),
        json!({"command": "skyiphone", "args": ["mcp"]}),
    );
    let mut out = serde_json::to_string_pretty(&root)?;
    out.push('\n');
    Ok(MergeAction::Updated(out))
}

pub fn backup_path_for(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_owned();
    os.push(".bak");
    PathBuf::from(os)
}

fn write_atomic(dest: &Path, body: &str) -> Result<()> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("mcp-config");
    let tmp = dest.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
    fs::write(&tmp, body).with_context(|| format!("failed to write {}", tmp.display()))?;
    fs::rename(&tmp, dest)
        .with_context(|| format!("failed to move {} into {}", tmp.display(), dest.display()))?;
    Ok(())
}

pub fn install_mcp(
    agent: McpAgent,
    home: &Path,
    custom_dir: Option<&Path>,
) -> Result<McpInstallResult> {
    let target = mcp_target_path(agent, home, custom_dir);
    let existing = if target.exists() {
        Some(
            fs::read_to_string(&target)
                .with_context(|| format!("failed to read {}", target.display()))?,
        )
    } else {
        None
    };
    let merged = match agent {
        McpAgent::Codex => merge_codex_toml(existing.as_deref()),
        McpAgent::Claude | McpAgent::Cursor => merge_mcp_json(existing.as_deref())?,
    };
    match merged {
        MergeAction::AlreadyPresent => Ok(McpInstallResult {
            target,
            backup: None,
            outcome: McpInstallOutcome::SkippedExists,
        }),
        MergeAction::Created(body) => {
            write_atomic(&target, &body)?;
            Ok(McpInstallResult {
                target,
                backup: None,
                outcome: McpInstallOutcome::Installed,
            })
        }
        MergeAction::Updated(body) => {
            let backup = backup_path_for(&target);
            fs::copy(&target, &backup).with_context(|| {
                format!(
                    "failed to back up {} to {}",
                    target.display(),
                    backup.display()
                )
            })?;
            write_atomic(&target, &body)?;
            Ok(McpInstallResult {
                target,
                backup: Some(backup),
                outcome: McpInstallOutcome::Updated,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_config_appends_backs_up_and_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let codex_dir = tmp.path().join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let cfg = codex_dir.join("config.toml");
        let original = "model = \"gpt-5.2\"\n\n[mcp_servers.other]\ncommand = \"other\"\n";
        fs::write(&cfg, original).unwrap();

        let res = install_mcp(McpAgent::Codex, tmp.path(), None).unwrap();
        assert_eq!(res.outcome, McpInstallOutcome::Updated);
        let bak = codex_dir.join("config.toml.bak");
        assert_eq!(res.backup, Some(bak.clone()));
        assert_eq!(fs::read_to_string(&bak).unwrap(), original);

        let updated = fs::read_to_string(&cfg).unwrap();
        assert!(updated.starts_with(original));
        assert!(
            updated.contains("[mcp_servers.skyiphone]\ncommand = \"skyiphone\"\nargs = [\"mcp\"]")
        );

        let second = install_mcp(McpAgent::Codex, tmp.path(), None).unwrap();
        assert_eq!(second.outcome, McpInstallOutcome::SkippedExists);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), updated);
        assert_eq!(fs::read_to_string(&bak).unwrap(), original);
    }

    #[test]
    fn codex_detects_quoted_table_names_and_creates_new_file() {
        assert!(has_codex_skyiphone_table(
            "[mcp_servers.skyiphone]\ncommand = \"x\""
        ));
        assert!(has_codex_skyiphone_table("[mcp_servers.\"skyiphone\"]\n"));
        assert!(has_codex_skyiphone_table("[mcp_servers . 'skyiphone']\n"));
        assert!(!has_codex_skyiphone_table("[mcp_servers.skyiphone_other]\n"));

        let tmp = tempfile::tempdir().unwrap();
        let res = install_mcp(McpAgent::Codex, tmp.path(), None).unwrap();
        assert_eq!(res.outcome, McpInstallOutcome::Installed);
        assert!(res.backup.is_none());
        assert_eq!(fs::read_to_string(&res.target).unwrap(), CODEX_MCP_SNIPPET);
    }

    #[test]
    fn claude_and_cursor_json_merge_preserves_existing_and_backs_up() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mcp_file = dir.join(".mcp.json");
        let original = "{\n  \"mcpServers\": {\n    \"filesystem\": {\n      \"command\": \"npx\"\n    }\n  }\n}\n";
        fs::write(&mcp_file, original).unwrap();

        let res = install_mcp(McpAgent::Claude, dir, Some(dir)).unwrap();
        assert_eq!(res.outcome, McpInstallOutcome::Updated);
        assert_eq!(res.backup, Some(dir.join(".mcp.json.bak")));
        assert_eq!(
            fs::read_to_string(dir.join(".mcp.json.bak")).unwrap(),
            original
        );

        let parsed: Value = serde_json::from_str(&fs::read_to_string(&mcp_file).unwrap()).unwrap();
        assert_eq!(parsed["mcpServers"]["filesystem"]["command"], "npx");
        assert_eq!(parsed["mcpServers"]["skyiphone"]["command"], "skyiphone");
        assert_eq!(parsed["mcpServers"]["skyiphone"]["args"][0], "mcp");

        let again = install_mcp(McpAgent::Cursor, dir, Some(dir)).unwrap();
        assert_eq!(again.outcome, McpInstallOutcome::SkippedExists);
    }

    #[test]
    fn invalid_existing_json_is_not_clobbered() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(".mcp.json");
        fs::write(&file, "{not valid json").unwrap();
        assert!(install_mcp(McpAgent::Claude, tmp.path(), Some(tmp.path())).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{not valid json");
        assert!(!tmp.path().join(".mcp.json.bak").exists());
    }
}
