//! pi's MCP servers: added and removed with `pi mcp add|remove` (its global `mcp.json`), and read
//! from that file (`~/.pi/agent/mcp.json`, or under `PI_CODING_AGENT_DIR`). Reading the file is
//! instant, where `pi mcp list` connects to every server first.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::agents::McpServer;

pub fn add(name: &str, command: &[String]) -> Vec<String> {
    let mut cmd: Vec<String> = ["pi", "mcp", "add", name, "--"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    cmd.extend(command.iter().cloned());
    cmd
}

pub fn remove(name: &str) -> Vec<String> {
    ["pi", "mcp", "remove", name]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn config() -> PathBuf {
    match std::env::var_os("PI_CODING_AGENT_DIR") {
        Some(dir) => PathBuf::from(dir).join("mcp.json"),
        None => super::home().join(".pi/agent/mcp.json"),
    }
}

pub async fn servers() -> Result<Vec<McpServer>> {
    let path = config();
    match tokio::fs::read_to_string(&path).await {
        Ok(text) => parse(&text).with_context(|| format!("{} is unreadable", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
    }
}

/// The enabled servers of an `mcp.json`: a stdio one by its command line, a remote one by its
/// address.
fn parse(text: &str) -> Result<Vec<McpServer>> {
    let v: Value = serde_json::from_str(text)?;
    let Some(servers) = v.get("mcpServers").and_then(|s| s.as_object()) else {
        return Ok(Vec::new());
    };
    Ok(servers
        .iter()
        .filter(|(_, s)| s.get("enabled").and_then(|e| e.as_bool()) != Some(false))
        .filter_map(|(name, s)| {
            let target = match s.get("url").and_then(|u| u.as_str()) {
                Some(url) => url.to_string(),
                None => {
                    let command = s.get("command").and_then(|c| c.as_str())?;
                    let args = s
                        .get("args")
                        .and_then(|a| a.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str())
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    format!("{command} {args}").trim().to_string()
                }
            };
            Some(McpServer {
                name: name.clone(),
                target,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_file() {
        let text = r#"{"mcpServers": {
            "mobimux": {"command": "/bin/mobimux", "args": ["mcp", "--agent", "pi"]},
            "docs": {"url": "https://example.com/mcp"},
            "off": {"url": "https://off.example/mcp", "enabled": false}
        }}"#;
        let s = parse(text).unwrap();
        assert_eq!(s.len(), 2);
        assert!(
            s.iter()
                .any(|x| x.name == "mobimux" && x.target == "/bin/mobimux mcp --agent pi")
        );
        assert!(
            s.iter()
                .any(|x| x.name == "docs" && x.target == "https://example.com/mcp")
        );
        assert!(parse("{}").unwrap().is_empty());
    }

    #[test]
    fn commands() {
        assert_eq!(
            add("mobimux", &["/bin/m".into()]),
            ["pi", "mcp", "add", "mobimux", "--", "/bin/m"]
        );
        assert_eq!(remove("mobimux"), ["pi", "mcp", "remove", "mobimux"]);
    }
}
