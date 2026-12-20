//! Claude Code's MCP servers: added and removed with `claude mcp add|remove --scope user` (its
//! own settings, for every folder), and listed with `claude mcp list`, which also names the
//! claude.ai connectors of the signed-in account, as `claude.ai Gmail: https://… - ✔ Connected`.

use anyhow::{Context, Result};

use crate::agents::McpServer;

pub fn add(name: &str, command: &[String]) -> Vec<String> {
    let mut cmd: Vec<String> = ["claude", "mcp", "add", "--scope", "user", name, "--"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    cmd.extend(command.iter().cloned());
    cmd
}

pub fn remove(name: &str) -> Vec<String> {
    ["claude", "mcp", "remove", "--scope", "user", name]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Every server `claude mcp list` names. It checks each one's health, so it takes seconds.
pub async fn servers() -> Result<Vec<McpServer>> {
    let out = tokio::process::Command::new("claude")
        .args(["mcp", "list"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("could not run claude mcp list")?;
    // A server that is down makes it fail; the list is still there.
    Ok(parse(&String::from_utf8_lossy(&out.stdout)))
}

/// `name: target - status`, one per line; the other lines say nothing about servers.
fn parse(text: &str) -> Vec<McpServer> {
    text.lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once(": ")?;
            let target = rest.rsplit_once(" - ").map_or(rest, |(t, _)| t).trim();
            let name = name.trim();
            (!name.is_empty() && !target.is_empty()).then(|| McpServer {
                name: name.to_string(),
                target: target.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list() {
        let text = "Checking MCP server health…\n\nclaude.ai Gmail: https://gmailmcp.googleapis.com/mcp/v1 - ✔ Connected\nmobimux: /usr/local/bin/mobimux mcp --agent claude - ✗ Failed to connect\nhttp-one: https://mcp.example/mcp (HTTP) - ! Needs authentication\n";
        let s = parse(text);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].name, "claude.ai Gmail");
        assert_eq!(s[0].target, "https://gmailmcp.googleapis.com/mcp/v1");
        assert_eq!(s[1].target, "/usr/local/bin/mobimux mcp --agent claude");
        assert_eq!(s[2].target, "https://mcp.example/mcp (HTTP)");
        assert!(
            parse("No MCP servers configured. Use `claude mcp add` to add a server.\n").is_empty()
        );
    }

    #[test]
    fn commands() {
        let c = add("mobimux", &["/bin/mobimux".into(), "mcp".into()]);
        assert_eq!(
            c,
            [
                "claude",
                "mcp",
                "add",
                "--scope",
                "user",
                "mobimux",
                "--",
                "/bin/mobimux",
                "mcp"
            ]
        );
        assert_eq!(
            remove("mobimux").last().map(String::as_str),
            Some("mobimux")
        );
    }
}
