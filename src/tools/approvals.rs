use super::{Config, Mcp, ToolSet, terminal::TerminalInvocation};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TerminalApproval {
    workspace: PathBuf,
    command: String,
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operand_count: Option<usize>,
}

pub struct ApprovalRequest {
    pub description: String,
    pub rule: Option<ApprovalRule>,
}

#[derive(Clone, Deserialize, Serialize)]
pub enum ApprovalRule {
    Terminal(TerminalApproval),
    Mcp(McpApproval),
}

impl ApprovalRule {
    pub fn label(&self) -> String {
        match self {
            Self::Terminal(rule) => rule.label(),
            Self::Mcp(rule) => format!("MCP · {} / {}", rule.server, rule.tool),
        }
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct McpApproval {
    pub(super) server: String,
    pub(super) tool: String,
    pub(super) connection: Mcp,
}

impl TerminalApproval {
    fn for_invocation(workspace: &Path, invocation: TerminalInvocation) -> Option<Self> {
        Some(Self {
            workspace: workspace.canonicalize().ok()?,
            command: invocation.command,
            args: invocation.args,
            operand_count: None,
        })
    }

    pub fn allow_other_operands(&self) -> Option<Self> {
        let separator = self.args.iter().position(|arg| arg == "--")?;
        let prefix_len = separator + 1;
        let operand_count = self.args.len() - prefix_len;
        if separator == 0 || operand_count == 0 {
            return None;
        }
        Some(Self {
            args: self.args[..prefix_len].to_vec(),
            operand_count: Some(operand_count),
            ..self.clone()
        })
    }

    pub fn matches(&self, request: &Self) -> bool {
        request.operand_count.is_none()
            && self.workspace == request.workspace
            && self.command == request.command
            && match self.operand_count {
                Some(count) => {
                    self.args.len() > 1
                        && self.args.last().is_some_and(|arg| arg == "--")
                        && count > 0
                        && request.args.starts_with(&self.args)
                        && request.args.len() - self.args.len() == count
                }
                None => self.args == request.args,
            }
    }

    pub fn label(&self) -> String {
        let args = serde_json::to_string(&self.args).unwrap_or_default();
        let scope = match self.operand_count {
            Some(count) => format!("{args} followed by {count} argument(s)"),
            None => args,
        };
        format!("{} {scope}\n{}", self.command, self.workspace.display())
    }
}

impl Config {
    pub fn permits(&self, rule: &ApprovalRule) -> bool {
        match rule {
            ApprovalRule::Terminal(request) => self
                .terminal_approvals
                .iter()
                .any(|saved| saved.matches(request)),
            ApprovalRule::Mcp(request) => {
                self.mcp.get(&request.server) == Some(&request.connection)
                    && self.mcp_approvals.contains(request)
            }
        }
    }

    pub fn remember_approval(&mut self, rule: ApprovalRule) {
        match rule {
            ApprovalRule::Terminal(rule) => {
                if !self.terminal_approvals.contains(&rule) {
                    self.terminal_approvals.push(rule);
                }
            }
            ApprovalRule::Mcp(rule) => {
                if !self.mcp_approvals.contains(&rule) {
                    self.mcp_approvals.push(rule);
                }
            }
        }
    }

    pub fn forget_approval(&mut self, rule: &ApprovalRule) {
        match rule {
            ApprovalRule::Terminal(rule) => self.terminal_approvals.retain(|saved| saved != rule),
            ApprovalRule::Mcp(rule) => self.mcp_approvals.retain(|saved| saved != rule),
        }
    }
}

impl ToolSet<'_> {
    pub fn approval(&self, name: &str, args: &Value) -> Option<ApprovalRequest> {
        if name == "terminal" {
            let terminal = serde_json::from_value(args.clone())
                .ok()
                .and_then(|invocation| {
                    TerminalApproval::for_invocation(&self.config.workspace, invocation)
                });
            return Some(ApprovalRequest {
                description: format!(
                    "Run a terminal command in {}\n\n{}",
                    self.config.workspace.display(),
                    serde_json::to_string_pretty(args).unwrap_or_default()
                ),
                rule: terminal.map(ApprovalRule::Terminal),
            });
        }
        self.remote.get(name).map(|tool| ApprovalRequest {
            description: format!(
                "Call {}\n\n{}",
                tool.target,
                serde_json::to_string_pretty(args).unwrap_or_default()
            ),
            rule: self.config.mcp.get(&tool.server_name).map(|connection| {
                ApprovalRule::Mcp(McpApproval {
                    server: tool.server_name.clone(),
                    tool: tool.name.clone(),
                    connection: connection.clone(),
                })
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result, bail};

    #[test]
    fn saved_mcp_approval_is_specific_to_the_tool_and_server() -> Result<()> {
        let server = Mcp::Http {
            url: "http://127.0.0.1:8080/mcp".into(),
            token_env: String::new(),
        };
        let approval = McpApproval {
            server: "first".into(),
            tool: "lookup".into(),
            connection: server.clone(),
        };
        let mut config = Config::default();
        config.mcp.insert("first".into(), server.clone());
        config.mcp.insert("second".into(), server);
        let approved = ApprovalRule::Mcp(approval.clone());
        config.remember_approval(approved.clone());
        let mut reopened: Config = toml::from_str(&toml::to_string(&config)?)?;
        assert!(reopened.permits(&approved));
        assert!(!reopened.permits(&ApprovalRule::Mcp(McpApproval {
            server: "second".into(),
            ..approval.clone()
        })));
        assert!(!reopened.permits(&ApprovalRule::Mcp(McpApproval {
            tool: "write".into(),
            ..approval
        })));
        reopened.forget_approval(&approved);
        assert!(!reopened.permits(&approved));

        config.mcp.insert(
            "first".into(),
            Mcp::Http {
                url: "http://127.0.0.1:9000/mcp".into(),
                token_env: String::new(),
            },
        );
        assert!(!config.permits(&approved));
        Ok(())
    }

    #[test]
    fn remembered_cli_approvals_match_only_the_saved_scope() -> Result<()> {
        let first = TerminalApproval {
            workspace: "/workspace".into(),
            command: "python3".into(),
            args: ["notes.py", "search", "--", "milk"]
                .map(str::to_owned)
                .to_vec(),
            operand_count: None,
        };
        let mut next = first.clone();
        next.args[3] = "coffee".into();
        let similar = first
            .allow_other_operands()
            .context("Missing operand scope")?;
        let config = Config {
            terminal_approvals: vec![first.clone(), similar],
            ..Config::default()
        };
        let reopened: Config = toml::from_str(&toml::to_string(&config)?)?;
        let [exact, similar] = reopened.terminal_approvals.as_slice() else {
            bail!("Expected both approval rules");
        };
        assert!(exact.matches(&first));
        assert!(!exact.matches(&next));
        assert!(similar.matches(&next));

        next.args.insert(2, "--extra-option".into());
        assert!(!similar.matches(&next));
        next.args.remove(2);
        next.args.push("another operand".into());
        assert!(!similar.matches(&next));
        next.args.pop();
        next.workspace = "/other-workspace".into();
        assert!(!similar.matches(&next));
        next.workspace = first.workspace.clone();
        next.command = "other-executable".into();
        assert!(!similar.matches(&next));
        Ok(())
    }
}
