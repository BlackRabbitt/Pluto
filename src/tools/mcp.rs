use super::terminal::vm_command;
use anyhow::{Context, Result, ensure};
use rmcp::{
    RoleClient, ServiceExt,
    model::Tool,
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde::{Deserialize, Serialize};
use std::{env, path::Path};
use tokio::process::Command;

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum Mcp {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
    Http {
        url: String,
        #[serde(default)]
        token_env: String,
    },
}

impl Mcp {
    pub(super) async fn discover(
        &self,
        workspace: Option<&Path>,
    ) -> Result<(RunningService<RoleClient, ()>, Vec<Tool>)> {
        let client = self.connect(workspace).await?;
        let tools = client.list_all_tools().await?;
        Ok((client, tools))
    }

    pub async fn test_connection(&self) -> Result<Vec<String>> {
        self.test_connection_at(None).await
    }

    pub async fn test_vm_connection(&self, workspace: &Path) -> Result<Vec<String>> {
        self.test_connection_at(Some(workspace)).await
    }

    pub async fn test_connection_at(&self, workspace: Option<&Path>) -> Result<Vec<String>> {
        let (_client, tools) = self.discover(workspace).await?;
        Ok(tools
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect())
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Stdio { command, .. } => {
                ensure!(!command.trim().is_empty(), "Enter a launch command")
            }
            Self::Http { url, token_env } => {
                let parsed = reqwest::Url::parse(url).context("Enter a valid MCP URL")?;
                ensure!(
                    parsed.scheme() == "https"
                        || (parsed.scheme() == "http"
                            && matches!(
                                parsed.host_str(),
                                Some("localhost" | "127.0.0.1" | "[::1]")
                            )),
                    "Use HTTPS for a remote MCP server or HTTP on localhost"
                );
                ensure!(
                    parsed.username().is_empty() && parsed.password().is_none(),
                    "Use a token environment variable for credentials"
                );
                ensure!(
                    token_env.is_empty()
                        || token_env
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                    "Enter an environment variable name"
                );
            }
        }
        Ok(())
    }

    async fn connect(&self, workspace: Option<&Path>) -> Result<RunningService<RoleClient, ()>> {
        self.validate()?;
        match self {
            Self::Stdio { command, args } => {
                let mut process = match workspace {
                    Some(workspace) => vm_command(command, workspace, "--vm-run-tool"),
                    None => Command::new(command),
                };
                process.args(args);
                let transport = TokioChildProcess::new(process).context(
                    "Could not start the local MCP process. Check its launch command and PATH",
                )?;
                Ok(().serve(transport).await?)
            }
            Self::Http { url, token_env } => {
                let mut options = StreamableHttpClientTransportConfig::with_uri(url.as_str());
                if !token_env.is_empty() {
                    options = options.auth_header(
                        env::var(token_env)
                            .with_context(|| format!("Set {token_env} before launching Pluto"))?,
                    );
                }
                let transport = StreamableHttpClientTransport::from_config(options);
                Ok(().serve(transport).await?)
            }
        }
    }
}
