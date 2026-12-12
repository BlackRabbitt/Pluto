use crate::providers::{Connection, Provider};
use anyhow::{Context, Result, bail, ensure};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParam, Tool},
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub models: ModelSettings,
    pub model_fallbacks: crate::model_fallback::FallbackSettings,
    pub workspace: PathBuf,
    pub auto_approve_tools: bool,
    pub auto_approve_packages: bool,
    pub short_term_memory: bool,
    pub long_term_memory: bool,
    #[serde(skip)]
    pub ltm_store_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub terminal_approvals: Vec<TerminalApproval>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_approvals: Vec<McpApproval>,
    pub skills: BTreeMap<String, Skill>,
    pub mcp: BTreeMap<String, Mcp>,
    #[serde(skip)]
    pub vm_tools: bool,
    #[serde(skip)]
    pub desktop_packages: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelMode {
    #[default]
    LocalOnly,
    OpenAiCompatible,
}

impl ModelMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::LocalOnly => "Local only",
            Self::OpenAiCompatible => "OpenAI-compatible",
        }
    }
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ModelSettings {
    pub mode: ModelMode,
    pub local: ModelProfile,
    pub openai: ModelProfile,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ModelProfile {
    pub provider: Option<Provider>,
    pub url: String,
    pub name: String,
    pub token_env: String,
    pub context_limit: u32,
}

impl ModelSettings {
    pub fn profile(&self, mode: ModelMode) -> &ModelProfile {
        match mode {
            ModelMode::LocalOnly => &self.local,
            ModelMode::OpenAiCompatible => &self.openai,
        }
    }

    pub fn connection(&self, mode: ModelMode) -> Result<Connection> {
        self.profile(mode).connection(mode)
    }
}

impl ModelProfile {
    pub fn connection(&self, mode: ModelMode) -> Result<Connection> {
        let provider = match mode {
            ModelMode::LocalOnly => match self.provider {
                Some(provider @ (Provider::LlamaCpp | Provider::Ollama)) => provider,
                _ => anyhow::bail!("Choose llama.cpp or Ollama for the local model"),
            },
            ModelMode::OpenAiCompatible => Provider::OpenAiCompatible,
        };
        Connection::new(provider, &self.url, &self.token_env)
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Skill {
    pub path: PathBuf,
    pub description: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct VmSettings {
    pub models: ModelSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_fallbacks: Option<crate::model_fallback::FallbackSettings>,
    pub skills: BTreeMap<String, Skill>,
    pub mcp: BTreeMap<String, Mcp>,
    pub auto_approve_tools: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_approve_packages: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_term_memory: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_term_memory: Option<bool>,
}

impl From<Config> for VmSettings {
    fn from(config: Config) -> Self {
        Self {
            models: config.models,
            model_fallbacks: Some(config.model_fallbacks),
            skills: config.skills,
            mcp: config.mcp,
            auto_approve_tools: config.auto_approve_tools,
            auto_approve_packages: Some(config.auto_approve_packages),
            short_term_memory: Some(config.short_term_memory),
            long_term_memory: Some(config.long_term_memory),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TerminalApproval {
    workspace: PathBuf,
    command: String,
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operand_count: Option<usize>,
}

#[derive(Deserialize)]
struct TerminalInvocation {
    command: String,
    args: Vec<String>,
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
    server: String,
    tool: String,
    connection: Mcp,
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

impl Default for Config {
    fn default() -> Self {
        Self {
            models: ModelSettings::default(),
            model_fallbacks: Default::default(),
            workspace: env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            auto_approve_tools: false,
            auto_approve_packages: false,
            short_term_memory: false,
            long_term_memory: false,
            ltm_store_path: None,
            terminal_approvals: Vec::new(),
            mcp_approvals: Vec::new(),
            skills: BTreeMap::new(),
            mcp: BTreeMap::new(),
            vm_tools: false,
            desktop_packages: false,
        }
    }
}

#[derive(Deserialize)]
struct SkillHeader {
    name: String,
    description: String,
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

    pub fn set_mcp_server(&mut self, name: &str, server: Option<Mcp>) -> Result<()> {
        if let Some(server) = server {
            ensure!(
                valid_name(name),
                "Use letters, numbers, hyphens, or underscores for the server name"
            );
            server.validate()?;
            self.mcp.insert(name.to_owned(), server);
        } else {
            self.mcp.remove(name);
        }
        self.mcp_approvals
            .retain(|rule| rule.server != name || self.mcp.get(name) == Some(&rule.connection));
        Ok(())
    }

    pub fn model_connection(&self) -> Result<Connection> {
        self.models.connection(self.models.mode)
    }

    pub fn path() -> Result<PathBuf> {
        if let Some(path) = env::var_os("PLUTO_CONFIG").or_else(|| env::var_os("HARNESS_CONFIG")) {
            return Ok(path.into());
        }
        let root = dirs::config_dir().context("Could not find the user config directory")?;
        Ok(Self::app_data_dir(&root)?.join("tools.toml"))
    }

    fn app_data_dir(root: &Path) -> Result<PathBuf> {
        let directory = root.join(env!("CARGO_PKG_NAME"));
        if !directory.try_exists()? {
            let legacy = root.join("personal-harness");
            match fs::rename(legacy, &directory) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error)
                    if directory.is_dir() && error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error).context("Could not move app data to Pluto"),
            }
        }
        Ok(directory)
    }

    pub fn load() -> Result<Self> {
        Self::load_from(&Self::path()?)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        Self::read_settings(path)?
            .try_into()
            .with_context(|| format!("Invalid {}", path.display()))
    }

    fn read_settings(path: &Path) -> Result<toml::Table> {
        let mut table = match fs::read_to_string(path) {
            Ok(text) => toml::from_str::<toml::Table>(&text)
                .with_context(|| format!("Invalid {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(toml::Table::new());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Could not read {}", path.display()));
            }
        };
        if !table.contains_key("models") {
            let mut profile: ModelProfile = [
                ("model_provider", "provider"),
                ("model_url", "url"),
                ("model_name", "name"),
                ("model_token_env", "token_env"),
                ("model_context_limit", "context_limit"),
            ]
            .into_iter()
            .filter_map(|(old, new)| table.remove(old).map(|value| (new.into(), value)))
            .collect::<toml::Table>()
            .try_into()?;
            let mut models = ModelSettings::default();
            if profile.provider == Some(Provider::OpenAiCompatible)
                || (profile.provider.is_none() && !profile.url.trim().is_empty())
            {
                profile.provider = None;
                models.mode = ModelMode::OpenAiCompatible;
                models.openai = profile;
            } else {
                models.local = profile;
            }
            table.insert("models".into(), toml::Value::try_from(models)?);
        }
        Ok(table)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::path()?)
    }

    pub fn save_vm_models(
        path: &Path,
        previous: &ModelSettings,
        models: &ModelSettings,
    ) -> Result<()> {
        let mut table = Self::read_settings(path)?;
        let current: Self = table.clone().try_into()?;
        let current = current.models;
        ensure!(
            &current == previous,
            "Model settings changed. Reload them before saving."
        );
        models.connection(models.mode)?;
        ensure!(
            !models.profile(models.mode).name.trim().is_empty(),
            "Enter a model name"
        );
        table.insert("models".into(), toml::Value::try_from(models)?);
        Self::write_settings(path, &toml::to_string_pretty(&table)?)
    }

    pub fn save_vm_settings(
        path: &Path,
        previous: &VmSettings,
        settings: &VmSettings,
    ) -> Result<()> {
        let mut table = Self::read_settings(path)?;
        let current: Self = table.clone().try_into()?;
        let mut current = VmSettings::from(current);
        if previous.model_fallbacks.is_none() && settings.model_fallbacks.is_none() {
            current.model_fallbacks = None;
        }
        if previous.auto_approve_packages.is_none() && settings.auto_approve_packages.is_none() {
            current.auto_approve_packages = None;
        }
        if previous.short_term_memory.is_none() && settings.short_term_memory.is_none() {
            current.short_term_memory = None;
        }
        if previous.long_term_memory.is_none() && settings.long_term_memory.is_none() {
            current.long_term_memory = None;
        }
        ensure!(
            current == *previous,
            "VM settings changed. Reload them before saving."
        );
        table.remove("limits");
        if settings.models != previous.models {
            settings.models.connection(settings.models.mode)?;
            ensure!(
                !settings
                    .models
                    .profile(settings.models.mode)
                    .name
                    .trim()
                    .is_empty(),
                "Enter a model name"
            );
            table.insert("models".into(), toml::Value::try_from(&settings.models)?);
        }
        if settings.model_fallbacks != previous.model_fallbacks {
            let fallbacks = settings
                .model_fallbacks
                .as_ref()
                .context("Missing model fallbacks")?;
            fallbacks.validate()?;
            table.insert("model_fallbacks".into(), toml::Value::try_from(fallbacks)?);
        }
        if settings.skills != previous.skills {
            for (name, skill) in &settings.skills {
                if previous.skills.get(name) != Some(skill) {
                    let (registered, details) = Self::inspect_skill(&skill.path)?;
                    ensure!(
                        &registered == name && &details == skill,
                        "Skill {name} changed. Add it again before saving."
                    );
                }
            }
            table.insert("skills".into(), toml::Value::try_from(&settings.skills)?);
        }
        if settings.mcp != previous.mcp {
            for (name, server) in &settings.mcp {
                if previous.mcp.get(name) != Some(server) {
                    ensure!(valid_name(name), "Enter a valid MCP server name");
                    match server {
                        Mcp::Stdio { command, .. } => {
                            ensure!(!command.trim().is_empty(), "Enter a command for {name}")
                        }
                        Mcp::Http { url, .. } => {
                            let url = reqwest::Url::parse(url)
                                .with_context(|| format!("Enter a valid URL for {name}"))?;
                            ensure!(
                                matches!(url.scheme(), "http" | "https")
                                    && url.host_str().is_some(),
                                "Use an HTTP or HTTPS URL for {name}"
                            );
                        }
                    }
                }
            }
            table.insert("mcp".into(), toml::Value::try_from(&settings.mcp)?);
        }
        if settings.auto_approve_tools != previous.auto_approve_tools {
            table.insert(
                "auto_approve_tools".into(),
                settings.auto_approve_tools.into(),
            );
        }
        if let Some(enabled) = settings.auto_approve_packages
            && settings.auto_approve_packages != previous.auto_approve_packages
        {
            table.insert("auto_approve_packages".into(), enabled.into());
        }
        if let Some(enabled) = settings.short_term_memory
            && settings.short_term_memory != previous.short_term_memory
        {
            table.insert("short_term_memory".into(), enabled.into());
        }
        if let Some(enabled) = settings.long_term_memory
            && settings.long_term_memory != previous.long_term_memory
        {
            table.insert("long_term_memory".into(), enabled.into());
        }
        Self::write_settings(path, &toml::to_string_pretty(&table)?)
    }

    pub fn update_saved_approvals(path: &Path, edit: impl FnOnce(&mut Self)) -> Result<()> {
        let mut table = Self::read_settings(path)?;
        let mut config: Self = table.clone().try_into()?;
        edit(&mut config);
        table.insert(
            "terminal_approvals".into(),
            toml::Value::try_from(&config.terminal_approvals)?,
        );
        table.insert(
            "mcp_approvals".into(),
            toml::Value::try_from(&config.mcp_approvals)?,
        );
        Self::write_settings(path, &toml::to_string_pretty(&table)?)
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        Self::write_settings(path, &toml::to_string_pretty(self)?)
    }

    fn write_settings(path: &Path, text: &str) -> Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = fs::File::create(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(temporary, path)?;
        Ok(())
    }

    pub fn add_skill(&mut self, path: &Path) -> Result<String> {
        let (name, skill) = Self::inspect_skill(path)?;
        self.skills.insert(name.clone(), skill);
        Ok(name)
    }

    pub fn inspect_skill(path: &Path) -> Result<(String, Skill)> {
        let path = if path.is_dir() {
            path.join("SKILL.md")
        } else {
            path.to_owned()
        };
        let path = path
            .canonicalize()
            .context("Could not find the skill file")?;
        ensure!(
            path.file_name().is_some_and(|name| name == "SKILL.md"),
            "Select a skill folder or SKILL.md"
        );
        ensure!(path.is_file(), "SKILL.md must be a regular file");
        let text = fs::read_to_string(&path)?;
        let header = Self::skill_header(&text)?;
        Ok((
            header.name,
            Skill {
                path,
                description: header.description,
            },
        ))
    }

    fn skill_header(text: &str) -> Result<SkillHeader> {
        let mut lines = text.lines();
        ensure!(
            lines.next() == Some("---"),
            "SKILL.md needs YAML front matter"
        );
        let front_matter = lines
            .by_ref()
            .take_while(|line| *line != "---")
            .collect::<Vec<_>>()
            .join("\n");
        ensure!(
            lines.next().is_some(),
            "SKILL.md needs a closing front matter delimiter and instructions"
        );
        let header: SkillHeader =
            yaml_serde::from_str(&front_matter).context("SKILL.md needs name and description")?;
        ensure!(
            valid_name(&header.name) && !header.description.trim().is_empty(),
            "Use a letter, number, hyphen or underscore for the skill name and provide a description"
        );
        Ok(header)
    }

    pub fn import_vm_skill(directory: &Path, text: &str) -> Result<(String, Skill)> {
        let header = Self::skill_header(text)?;
        let directory = directory.join(&header.name);
        fs::create_dir_all(&directory)?;
        let path = directory.join("SKILL.md");
        match fs::read_to_string(&path) {
            Ok(existing) => ensure!(
                existing == text,
                "A different imported skill named {} already exists",
                header.name
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::write_settings(&path, text)?
            }
            Err(error) => return Err(error.into()),
        }
        Self::inspect_skill(&path)
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

impl Mcp {
    async fn discover(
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

struct RemoteTool {
    server: usize,
    server_name: String,
    name: String,
    target: String,
    activity: ToolActivity,
    definition: Value,
    search: SearchDocument,
}

struct SearchDocument {
    target_words: BTreeSet<String>,
    counts: HashMap<String, usize>,
    length: usize,
}

impl SearchDocument {
    fn new(target: &str, name: &str, description: &str) -> Self {
        let target_words = ranking_words(&target.to_lowercase())
            .map(str::to_owned)
            .collect();
        let mut counts = HashMap::new();
        let mut length = 0;
        for word in ranking_words(&format!("{name} {description}").to_lowercase()) {
            *counts.entry(word.to_owned()).or_insert(0) += 1;
            length += 1;
        }
        Self {
            target_words,
            counts,
            length,
        }
    }
}

#[derive(Default)]
struct SearchStatistics {
    inverse_frequencies: HashMap<String, f64>,
    mean_length: f64,
}

impl SearchStatistics {
    fn from_documents<'a>(documents: impl ExactSizeIterator<Item = &'a SearchDocument>) -> Self {
        let size = documents.len() as f64;
        let mut frequencies = HashMap::<String, usize>::new();
        let mut total_length = 0;
        for document in documents {
            total_length += document.length;
            for word in document.counts.keys() {
                *frequencies.entry(word.clone()).or_insert(0) += 1;
            }
        }
        let inverse_frequencies = frequencies
            .into_iter()
            .map(|(word, frequency)| {
                let frequency = frequency as f64;
                (word, ((size - frequency + 0.5) / (frequency + 0.5)).ln_1p())
            })
            .collect();
        Self {
            inverse_frequencies,
            mean_length: if total_length == 0 {
                1.0
            } else {
                total_length as f64 / size
            },
        }
    }

    fn score(&self, document: &SearchDocument, terms: &BTreeSet<&str>) -> f64 {
        const K1: f64 = 1.2;
        const B: f64 = 0.75;
        const NAME_MATCH_BOOST: f64 = 3.0;
        let normalization = K1 * (1.0 - B + B * document.length as f64 / self.mean_length);
        let mut score = 0.0;
        for &word in terms {
            if document.target_words.contains(word) {
                score += NAME_MATCH_BOOST;
            }
            if let Some(&count) = document.counts.get(word) {
                let frequency = count as f64;
                score += self.inverse_frequencies[word] * (frequency * (K1 + 1.0))
                    / (frequency + normalization);
            }
        }
        score
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct ToolActivity {
    pub name: String,
    pub action: Option<String>,
}

impl std::fmt::Display for ToolActivity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)?;
        if let Some(action) = &self.action {
            write!(f, " · {action}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
pub struct McpToolId {
    pub server: String,
    pub name: String,
}

pub struct ToolSet<'a> {
    config: &'a Config,
    servers: Vec<RunningService<RoleClient, ()>>,
    remote: BTreeMap<String, RemoteTool>,
    mcp_search: SearchStatistics,
    skill_documents: Vec<(&'a String, &'a Skill, SearchDocument)>,
    skill_search: SearchStatistics,
}

const EAGER_MCP_TOOL_LIMIT: usize = 3;
const EAGER_MCP_SCHEMA_BYTES: usize = 8_192;

fn search_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn ranking_words(text: &str) -> impl Iterator<Item = &str> {
    const COMMON: &[&str] = &[
        "a", "an", "and", "are", "by", "can", "for", "i", "is", "it", "me", "of", "the", "to",
        "what", "when", "which", "who", "with",
    ];
    search_words(text).filter(|word| !COMMON.contains(word))
}

fn function(name: &str, description: &str, parameters: Value) -> Value {
    json!({"type":"function","function":{
        "name":name,"description":description,"parameters":parameters
    }})
}

fn activity_text(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(100) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

fn terminal_activity(args: &Value) -> ToolActivity {
    let command = args["command"]
        .as_str()
        .and_then(|path| Path::new(path).file_name()?.to_str())
        .unwrap_or("Terminal command");
    let mut arguments = args["args"]
        .as_array()
        .into_iter()
        .flatten()
        .map(Value::as_str);
    let first = arguments.next().flatten();
    // Display a sleep duration without exposing arbitrary terminal arguments.
    let sleep_seconds = match (command, first, arguments.clone().next().flatten()) {
        ("sleep", Some(seconds), None) => Some(seconds),
        ("sh" | "bash", Some("sleep"), Some(seconds)) => Some(seconds),
        ("sh" | "bash", Some("-c"), Some(script)) => script.strip_prefix("sleep "),
        _ => None,
    }
    .and_then(|seconds| seconds.parse::<u64>().ok());
    if let Some(seconds) = sleep_seconds {
        let name = match (command, first) {
            ("sleep", _) => format!("sleep {seconds}"),
            (_, Some("-c")) => format!("{command} -c 'sleep {seconds}'"),
            _ => format!("{command} sleep {seconds}"),
        };
        return ToolActivity { name, action: None };
    }
    let script = match command.split('.').next() {
        Some("python" | "python3" | "node" | "ruby" | "perl") => first
            .filter(|arg| !arg.starts_with('-'))
            .and_then(|arg| Path::new(arg).file_name()?.to_str()),
        _ => None,
    };
    // Show familiar subcommands without copying arbitrary argument values.
    let operation = if script.is_some() {
        arguments.next().flatten()
    } else {
        first
    }
    .filter(|arg| {
        matches!(
            *arg,
            "add"
                | "check"
                | "create"
                | "edit"
                | "fetch"
                | "get"
                | "list"
                | "log"
                | "lookup"
                | "read"
                | "search"
                | "show"
                | "status"
                | "update"
        )
    });
    let name = script.map_or_else(
        || command.to_owned(),
        |script| format!("{command} {script}"),
    );
    ToolActivity {
        name: activity_text(&name),
        action: Some(operation.map_or_else(
            || "Run terminal command".into(),
            |operation| format!("Run {operation}"),
        )),
    }
}

impl<'a> ToolSet<'a> {
    pub async fn connect(config: &'a Config, mut warning: impl FnMut(String)) -> Self {
        let skill_documents: Vec<_> = config
            .skills
            .iter()
            .map(|(name, skill)| {
                (
                    name,
                    skill,
                    SearchDocument::new(name, name, &skill.description),
                )
            })
            .collect();
        let skill_search =
            SearchStatistics::from_documents(skill_documents.iter().map(|(_, _, doc)| doc));
        let mut set = Self {
            config,
            servers: Vec::new(),
            remote: BTreeMap::new(),
            mcp_search: SearchStatistics::default(),
            skill_documents,
            skill_search,
        };
        let mut requests = tokio::task::JoinSet::new();
        let workspace = config.vm_tools.then_some(&config.workspace);
        for (name, entry) in &config.mcp {
            let (name, entry) = (name.clone(), entry.clone());
            let workspace = workspace.cloned();
            requests.spawn(async move { (name, entry.discover(workspace.as_deref()).await) });
        }
        let mut discovered = BTreeMap::new();
        while let Some(result) = requests.join_next().await {
            if let Ok((name, result)) = result {
                discovered.insert(name, result);
            }
        }
        for (name, result) in discovered {
            match result {
                Ok((client, tools)) => {
                    let server = set.servers.len();
                    set.servers.push(client);
                    for tool in tools {
                        let target = format!("{name} / {}", tool.name);
                        let purpose = [
                            tool.title.as_deref(),
                            tool.annotations
                                .as_ref()
                                .and_then(|hint| hint.title.as_deref()),
                            tool.description.as_deref(),
                        ]
                        .into_iter()
                        .flatten()
                        .map(activity_text)
                        .find(|text| !text.is_empty());
                        let activity = ToolActivity {
                            name: activity_text(&target),
                            action: purpose,
                        };
                        let slug = format!("{name}_{}", tool.name)
                            .chars()
                            .map(|c| {
                                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                                    c
                                } else {
                                    '_'
                                }
                            })
                            .take(50)
                            .collect::<String>();
                        let alias = format!("mcp_{}_{slug}", set.remote.len());
                        let description = tool.description.as_deref().unwrap_or_default();
                        let search = SearchDocument::new(&target, &tool.name, description);
                        let definition = function(
                            &alias,
                            &format!("{target}: {description}"),
                            json!(tool.input_schema),
                        );
                        set.remote.insert(
                            alias,
                            RemoteTool {
                                server,
                                server_name: name.clone(),
                                name: tool.name.into_owned(),
                                target,
                                activity,
                                definition,
                                search,
                            },
                        );
                    }
                }
                Err(error) => warning(format!("{name}: {error:#}")),
            }
        }
        set.mcp_search =
            SearchStatistics::from_documents(set.remote.values().map(|tool| &tool.search));
        set
    }

    pub fn initial_mcp_tools(&self) -> BTreeSet<String> {
        if self.remote.len() <= EAGER_MCP_TOOL_LIMIT
            && self
                .remote
                .values()
                .map(|tool| tool.definition.to_string().len())
                .sum::<usize>()
                <= EAGER_MCP_SCHEMA_BYTES
        {
            self.remote.keys().cloned().collect()
        } else {
            BTreeSet::new()
        }
    }

    pub fn mcp_tool_choices(&self) -> Vec<McpToolId> {
        self.remote
            .values()
            .map(|tool| McpToolId {
                server: tool.server_name.clone(),
                name: tool.name.clone(),
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn mcp_alias(&self, selected: &McpToolId) -> Option<String> {
        self.remote.iter().find_map(|(alias, tool)| {
            (tool.server_name == selected.server && tool.name == selected.name)
                .then(|| alias.clone())
        })
    }

    pub fn definitions(&self, active_mcp_tools: &BTreeSet<String>) -> Vec<Value> {
        let mut tools = vec![function(
            "terminal",
            r#"Run an installed executable in the user's configured workspace after desktop approval. Set command to the executable only and pass each argument in args. For shell built-ins and pipelines, use /bin/sh -c. For example: {"command":"/bin/sh","args":["-c","command -v chromium"]}."#,
            json!({
                "type":"object","properties":{"command":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}},
                "required":["command","args"],"additionalProperties":false
            }),
        )];
        if self.config.vm_tools && self.config.desktop_packages {
            tools.push(function(
                crate::packages::INSTALL_TOOL,
                "Request installation of one Alpine package required for the task in the current Pluto VM. Provide its exact repository package name. Use the result before continuing, and check that any executable you need is available before relying on it. If skipped or failed, report the outcome or use an available alternative.",
                json!({
                    "type":"object","properties":{"package":{"type":"string"}},
                    "required":["package"],"additionalProperties":false
                }),
            ));
        }
        #[cfg(unix)]
        if self.config.vm_tools && self.config.long_term_memory {
            tools.push(function(
                "recall_memory",
                "Recall current long-term memories with a focused query. Use a topic:<key> reference to see earlier versions of a topic, a node:<id> reference to expand a hierarchy branch, or a source reference to read the original record. Set include_sources when the user asks for archived details.",
                json!({
                    "type":"object",
                    "properties":{
                        "query":{"type":"string","description":"Optional focused keywords or topic phrase for related facts."},
                        "reference":{"type":"string","description":"Exact recall_reference from short-term memory."},
                        "topic":{"type":"string","description":"Optional exact topic filter."},
                        "limit":{"type":"integer","minimum":1,"maximum":10,"default":5},
                        "offset":{"type":"integer","minimum":0,"description":"Next version or source character offset, depending on the reference."},
                        "include_sources":{"type":"boolean","description":"Include matching original records alongside current memories."},
                        "source_chars":{"type":"integer","minimum":1,"maximum":4000,"default":1200}
                    },
                    "additionalProperties":false
                }),
            ));
        }
        if !self.config.skills.is_empty() {
            tools.push(function(
                "find_skills",
                "Find registered skills for a specialized workflow you need. Search with a short action phrase or an exact skill name. Review the matches and use load_skill to read the chosen skill.",
                json!({
                    "type":"object","properties":{"query":{"type":"string"}},
                    "required":["query"],"additionalProperties":false
                }),
            ));
            tools.push(function(
                "load_skill",
                "Read the instructions and installed directory of a skill by its exact registered name.",
                json!({
                    "type":"object","properties":{"name":{"type":"string"}},
                    "required":["name"],"additionalProperties":false
                }),
            ));
        }
        if !self.remote.is_empty() {
            tools.push(function(
                "find_tools",
                "Use this first to discover an MCP tool for a capability the user needs. Search for one action at a time. Start the query with a verb followed by its object, or give an exact tool name. Leave server unset unless you know its exact configured name. The best match becomes callable on the next model request.",
                json!({
                    "type":"object",
                    "properties":{
                        "query":{"type":"string","description":"A verb and an object in two to four words, such as 'resize image' or 'list branches', or an exact tool name. Save specific names, IDs, dates, and filenames for the eventual tool call."},
                        "server":{"type":"string","description":"Optional. Set this only to a known exact MCP server name from Pluto's configuration. Otherwise leave it unset."}
                    },
                    "required":["query"],
                    "additionalProperties":false
                }),
            ));
        }
        tools.extend(
            active_mcp_tools
                .iter()
                .filter_map(|name| self.remote.get(name))
                .map(|tool| tool.definition.clone()),
        );
        tools
    }

    pub fn needs_discovery(&self, name: &str, active_mcp_tools: &BTreeSet<String>) -> bool {
        self.remote.contains_key(name) && !active_mcp_tools.contains(name)
    }

    fn find_skills(&self, args: Value) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Query {
            query: String,
        }

        let query: Query = serde_json::from_value(args)?;
        let query = query.query.trim();
        ensure!(
            search_words(query).next().is_some(),
            "Enter a skill name or an action to find"
        );
        let match_entry =
            |name: &String, skill: &Skill| json!({"name": name, "description": skill.description});
        let skills = &self.config.skills;
        if let Some((name, skill)) = skills.get_key_value(query).or_else(|| {
            skills
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(query))
        }) {
            return Ok(json!({"matches": [match_entry(name, skill)]}).to_string());
        }

        let lower = query.to_lowercase();
        let terms = ranking_words(&lower).collect();
        let mut ranked: Vec<_> = self
            .skill_documents
            .iter()
            .map(|(name, skill, doc)| (self.skill_search.score(doc, &terms), *name, *skill))
            .filter(|(score, _, _)| *score > 0.0)
            .collect();
        ranked.sort_by(|first, second| second.0.total_cmp(&first.0).then(first.1.cmp(second.1)));
        let matches: Vec<_> = ranked
            .into_iter()
            .take(3)
            .map(|(_, name, skill)| match_entry(name, skill))
            .collect();
        Ok(json!({"matches": matches}).to_string())
    }

    pub fn find_tools(&self, args: Value, found: &mut BTreeSet<String>) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Query {
            query: String,
            server: Option<String>,
        }

        let query: Query = serde_json::from_value(args)?;
        let text = query.query.trim();
        ensure!(
            search_words(text).next().is_some(),
            "Enter a tool name or an action to find"
        );
        let lower = text.to_lowercase();
        let terms: BTreeSet<_> = ranking_words(&lower).collect();
        let qualified = text.rsplit_once('/');
        let server = query.server.as_deref().map(str::trim);
        let mut best = None;
        for (alias, tool) in &self.remote {
            if server.is_some_and(|name| !name.eq_ignore_ascii_case(&tool.server_name)) {
                continue;
            }
            if tool.name.eq_ignore_ascii_case(text)
                || qualified.is_some_and(|(source, name)| {
                    source.trim().eq_ignore_ascii_case(&tool.server_name)
                        && name.trim().eq_ignore_ascii_case(&tool.name)
                })
            {
                best = Some((f64::INFINITY, alias, tool));
                break;
            }
            let score = self.mcp_search.score(&tool.search, &terms);
            if score > 0.0
                && best
                    .as_ref()
                    .is_none_or(|(best_score, _, _)| score > *best_score)
            {
                best = Some((score, alias, tool));
            }
        }
        let matches: Vec<_> = best
            .into_iter()
            .map(|(_, alias, tool)| {
                found.insert(alias.clone());
                json!({"name": alias, "server": tool.server_name, "summary": tool.activity.to_string()})
            })
            .collect();
        Ok(json!({"matches": matches}).to_string())
    }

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

    pub fn activity(&self, name: &str, args: &Value) -> ToolActivity {
        match name {
            "terminal" => terminal_activity(args),
            crate::packages::INSTALL_TOOL => ToolActivity {
                name: "VM package installation".into(),
                action: args["package"]
                    .as_str()
                    .filter(|name| crate::packages::valid_package_name(name))
                    .map(str::to_owned),
            },
            "recall_memory" => ToolActivity {
                name: "Long-term memory".into(),
                action: Some("Search saved facts".into()),
            },
            "find_tools" => ToolActivity {
                name: "MCP tool discovery".into(),
                action: Some("Find a matching tool".into()),
            },
            "find_skills" => ToolActivity {
                name: "Skill discovery".into(),
                action: Some("Find matching skills".into()),
            },
            "load_skill" => ToolActivity {
                name: args["name"]
                    .as_str()
                    .filter(|name| valid_name(name))
                    .map_or_else(|| "Skill".into(), activity_text),
                action: Some("Load skill instructions".into()),
            },
            _ => self.remote.get(name).map_or_else(
                || ToolActivity {
                    name: activity_text(name),
                    action: None,
                },
                |tool| tool.activity.clone(),
            ),
        }
    }

    pub async fn call(&self, name: &str, args: Value) -> Result<String> {
        match name {
            "terminal" => {
                let invocation: TerminalInvocation = serde_json::from_value(args)?;
                validate_terminal_invocation(&invocation)?;
                run_process(
                    &self.config.workspace,
                    self.config.vm_tools,
                    &invocation.command,
                    &invocation.args,
                )
                .await
            }
            "find_skills" => self.find_skills(args),
            #[cfg(unix)]
            "recall_memory" => self.recall_memory(args).await,
            "load_skill" => {
                let name = args["name"].as_str().context("Expected a skill name")?;
                let skill = self
                    .config
                    .skills
                    .get(name)
                    .context("Skill is not registered")?;
                let path = std::path::absolute(&skill.path)?;
                let directory = path.parent().context("Skill directory is missing")?;
                let instructions =
                    if self.config.vm_tools && path.starts_with(&self.config.workspace) {
                        read_vm_workspace_skill(&self.config.workspace, &path).await?
                    } else {
                        fs::read_to_string(&path).context("Could not read the skill file")?
                    };
                Ok(format!(
                    "Skill directory: {}\nResolve paths to files bundled with this skill against that directory. Terminal commands start in the configured workspace.\n\n{instructions}",
                    directory.display()
                ))
            }
            _ => {
                let Some(tool) = self.remote.get(name) else {
                    bail!("Unknown tool: {name}")
                };
                let request = CallToolRequestParam {
                    name: tool.name.clone().into(),
                    arguments: args.as_object().cloned(),
                };
                let result = self.servers[tool.server].call_tool(request).await?;
                Ok(serde_json::to_string(&result)?)
            }
        }
    }

    #[cfg(unix)]
    async fn recall_memory(&self, args: Value) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Query {
            query: Option<String>,
            reference: Option<String>,
            topic: Option<String>,
            limit: Option<usize>,
            offset: Option<usize>,
            source_chars: Option<usize>,
            #[serde(default)]
            include_sources: bool,
        }
        let query: Query = serde_json::from_value(args)?;
        let text = query
            .query
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        ensure!(
            text.is_some() || query.reference.is_some(),
            "Provide a recall reference or a search query"
        );
        ensure!(
            text.is_none_or(|text| text.chars().count() <= 256),
            "Enter a search query of at most 256 characters"
        );
        ensure!(
            query.topic.as_ref().is_none_or(|topic| topic.len() <= 100),
            "Topic filter is too long"
        );
        ensure!(
            query
                .reference
                .as_ref()
                .is_none_or(|reference| !reference.trim().is_empty() && reference.len() <= 512),
            "Invalid LTM recall reference"
        );
        let limit = query.limit.unwrap_or(5);
        ensure!((1..=10).contains(&limit), "Limit must be between 1 and 10");
        let path = self
            .config
            .ltm_store_path
            .clone()
            .context("Long-term memory store is unavailable")?;
        let mut response = serde_json::Map::new();
        if let Some(reference) = query.reference {
            if let Some(key) = reference.strip_prefix("topic:") {
                ensure!(!key.is_empty(), "Invalid LTM topic reference");
                let offset = query.offset.unwrap_or_default();
                let mut history = crate::vm_ltm::clock_topic(path, key.to_owned(), offset).await?;
                let next_offset = if history.versions.len() > limit || history.next_offset.is_some()
                {
                    offset.checked_add(limit)
                } else {
                    None
                };
                history.versions.truncate(limit);
                let versions: Vec<_> = history.versions.into_iter().map(|fact| json!({
                    "stage": fact.stage, "current": fact.current, "content": fact.content,
                    "source_reference": fact.source_ref, "observed_at_utc": fact.observed_at_utc
                })).collect();
                return Ok(json!({"topic_history":versions,"next_offset":next_offset}).to_string());
            }
            if let Some(node_id) = reference.strip_prefix("node:") {
                let node_id = node_id
                    .parse::<i64>()
                    .context("Invalid LTM node reference")?;
                let branch =
                    crate::vm_ltm::recall_node(path, node_id, text.map(str::to_owned), limit)
                        .await?;
                return Ok(json!({"node_branch": branch}).to_string());
            }
            let source = crate::vm_ltm::source_detail(
                path.clone(),
                reference,
                query.offset.unwrap_or(0),
                query.source_chars.unwrap_or(1_200),
            )
            .await?
            .context("LTM recall reference was not found")?;
            response.insert("source".into(), serde_json::to_value(source)?);
        }
        let Some(text) = text else {
            return Ok(serde_json::Value::Object(response).to_string());
        };
        let facts =
            crate::vm_ltm::search(path.clone(), text.to_owned(), query.topic, limit).await?;
        let sources = if query.include_sources || facts.is_empty() {
            crate::vm_ltm::search_sources(path, text.to_owned(), 3).await?
        } else {
            Vec::new()
        };
        if facts.is_empty() && sources.is_empty() && response.is_empty() {
            return Ok("No relevant long-term memories found for query.".into());
        }
        let mut results = Vec::new();
        let mut tokenizer_available = true;
        for fact in facts {
            results.push(json!({
                "category": fact.category,
                "entity": fact.entity,
                "topic": fact.topic,
                "stage": fact.stage,
                "content": fact.content,
                "layer": fact.layer,
                "hierarchy": fact.hierarchy,
                "hidden_layers": fact.hidden_layers,
                "confidence": fact.confidence,
                "source_chat_id": fact.chat_id,
                "source_seq": [fact.source_seq_start, fact.source_seq_end],
                "observed_at_utc": fact.observed_at_utc,
                "recall_reference": fact.recall_reference(),
                "source_reference": fact.source_ref
            }));
            let candidate = json!({"memories": results}).to_string();
            if tokenizer_available {
                match crate::vm_ltm::count_tokens(&candidate).await {
                    Ok(tokens) if tokens <= 500 => {}
                    Ok(_) => {
                        results.pop();
                        break;
                    }
                    Err(_) => {
                        tokenizer_available = false;
                        if candidate.len() > 1_800 {
                            results.pop();
                            break;
                        }
                    }
                }
            } else if candidate.len() > 1_800 {
                results.pop();
                break;
            }
        }
        response.insert("memories".into(), serde_json::Value::Array(results));
        response.insert("source_matches".into(), serde_json::to_value(sources)?);
        Ok(serde_json::Value::Object(response).to_string())
    }
}

fn vm_command(executable: &str, workspace: &Path, launcher: &str) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command.env_clear().current_dir(workspace).args([
        "-n",
        "-u",
        "pluto-tool",
        "--",
        "/usr/local/bin/pluto",
        launcher,
        executable,
    ]);
    command
}

fn validate_terminal_invocation(invocation: &TerminalInvocation) -> Result<()> {
    ensure!(
        !invocation.command.trim().is_empty(),
        "Terminal command is empty. Set command to one executable and pass its arguments in args."
    );
    ensure!(
        invocation.command == invocation.command.trim()
            && !invocation.command.chars().any(char::is_whitespace),
        "Terminal command must be one executable only. Pass flags and operands in args; for shell syntax, use command \"/bin/sh\" with args [\"-c\", \"...\"]."
    );
    Ok(())
}

async fn read_vm_workspace_skill(workspace: &Path, path: &Path) -> Result<String> {
    // Workspace files can be replaced by terminal tools, so read them under the same account.
    let output = vm_command("/bin/sh", workspace, "--vm-run-tool")
        .args(["-ec", r#"test -f "$1"; exec cat -- "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("Could not read the workspace skill file")?;
    ensure!(
        output.status.success(),
        "Could not read the workspace skill file: {}",
        path.display()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn run_process(
    workspace: &Path,
    vm_tools: bool,
    executable: &str,
    args: &[String],
) -> Result<String> {
    let supervised = cfg!(target_os = "linux") && vm_tools;
    let mut command = if vm_tools {
        let launcher = if supervised {
            "--vm-run-terminal"
        } else {
            "--vm-run-tool"
        };
        vm_command(executable, workspace, launcher)
    } else {
        Command::new(executable)
    };
    let stdin = if supervised {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    command
        .args(args)
        .current_dir(workspace)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(!supervised);
    let mut child = command.spawn().with_context(|| format!("Could not run {executable:?} in {}. Check that the command is installed on PATH and the workspace exists", workspace.display()))?;
    // child.wait() closes stdin automatically. Hold the pipe separately for the whole call.
    // Closing it tells the Linux wrapper to stop the process group under the tool account.
    let _terminal_control = child.stdin.take();
    let stdout = child.stdout.take().context("Could not capture stdout")?;
    let stderr = child.stderr.take().context("Could not capture stderr")?;
    let mut stdout = stdout;
    let mut stderr = stderr;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let (status, _, _) = tokio::try_join!(
        child.wait(),
        stdout.read_to_end(&mut stdout_bytes),
        stderr.read_to_end(&mut stderr_bytes),
    )?;
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    Ok(json!({"exit_code":status.code(),"stdout":stdout,"stderr":stderr}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bm25_rewards_rare_terms_and_normalizes_document_length() {
        let documents = [
            SearchDocument::new("finance / lookup", "lookup", "Fetch an invoice by number."),
            SearchDocument::new("finance / summary", "summary", "Show payment status."),
            SearchDocument::new(
                "finance / activity",
                "activity",
                "Show payment status, incoming transfers, and updates to account balances.",
            ),
        ];
        let stats = SearchStatistics::from_documents(documents.iter());
        let terms = ranking_words("invoice payment").collect();

        assert!(stats.score(&documents[0], &terms) > stats.score(&documents[1], &terms));
        assert!(stats.score(&documents[1], &terms) > stats.score(&documents[2], &terms));
    }

    #[test]
    fn bm25_prefers_cancel_for_captured_calendar_lookup() {
        let list = SearchDocument::new(
            "calendar / list_events",
            "list_events",
            "List calendar appointments over a date range.",
        );
        let cancel = SearchDocument::new(
            "calendar / cancel_event",
            "cancel_event",
            "Cancel a calendar appointment.",
        );
        let stats = SearchStatistics::from_documents([&list, &cancel].into_iter());
        let terms = ranking_words("remove tomorrow's design review from my calendar").collect();

        assert!(stats.score(&cancel, &terms) > stats.score(&list, &terms));
    }

    #[test]
    fn skill_header_accepts_yaml_aliases_and_folded_descriptions() -> Result<()> {
        let header = Config::skill_header(
            r#"---
name: sample-skill
metadata:
  summary: &summary >-
    Format a report:
    preserve the source details.
description: *summary
---
Skill instructions.
"#,
        )?;
        assert_eq!(header.name, "sample-skill");
        assert_eq!(
            header.description,
            "Format a report: preserve the source details."
        );
        Ok(())
    }

    #[test]
    fn vm_settings_preserve_other_fields_and_reject_stale_edits() -> Result<()> {
        let directory =
            env::temp_dir().join(format!("pluto-vm-settings-test-{}", std::process::id()));
        fs::create_dir(&directory)?;
        let result = (|| -> Result<()> {
            let path = directory.join("tools.toml");
            fs::write(
                &path,
                "workspace = '/custom'\ncustom_value = 'preserve'\n[limits]\nterminal_seconds = 42\n",
            )?;
            let initial = VmSettings::from(Config::load_from(&path)?);
            assert_eq!(initial.auto_approve_packages, Some(false));
            let mut edited = initial.clone();
            edited.auto_approve_tools = true;
            edited.mcp.insert(
                "local".into(),
                Mcp::Stdio {
                    command: "/bin/true".into(),
                    args: Vec::new(),
                },
            );
            Config::save_vm_settings(&path, &initial, &edited)?;
            let config = Config::load_from(&path)?;
            assert_eq!(config.workspace, Path::new("/custom"));
            assert!(VmSettings::from(config) == edited);
            let document = Config::read_settings(&path)?;
            assert!(!document.contains_key("limits"));
            assert_eq!(document["custom_value"].as_str(), Some("preserve"));
            assert!(Config::save_vm_settings(&path, &initial, &initial).is_err());
            let mut legacy = edited.clone();
            legacy.model_fallbacks = None;
            legacy.auto_approve_packages = None;
            let mut legacy_update = legacy.clone();
            legacy_update.auto_approve_tools = false;
            Config::save_vm_settings(&path, &legacy, &legacy_update)?;
            assert!(
                VmSettings::from(Config::load_from(&path)?)
                    .model_fallbacks
                    .is_some()
            );
            let initial = VmSettings::from(Config::load_from(&path)?);
            let mut edited = initial.clone();
            edited.auto_approve_packages = Some(true);
            Config::save_vm_settings(&path, &initial, &edited)?;
            let saved = Config::load_from(&path)?;
            assert!(saved.auto_approve_packages);
            assert!(!saved.auto_approve_tools);
            Ok(())
        })();
        fs::remove_dir_all(directory)?;
        result
    }

    #[test]
    fn global_auto_approval_defaults_off_and_round_trips() -> Result<()> {
        assert!(!toml::from_str::<Config>("")?.auto_approve_tools);
        for enabled in [true, false] {
            let config = Config {
                auto_approve_tools: enabled,
                ..Config::default()
            };
            assert_eq!(
                toml::from_str::<Config>(&toml::to_string(&config)?)?.auto_approve_tools,
                enabled
            );
        }
        Ok(())
    }

    #[test]
    fn model_settings_migrate_legacy_profiles() -> Result<()> {
        let directory =
            env::temp_dir().join(format!("pluto-model-settings-{}", std::process::id()));
        fs::create_dir(&directory)?;
        let path = directory.join("tools.toml");
        let result = (|| -> Result<()> {
            for (legacy_provider, mode) in [
                ("model_provider = 'llama_cpp'\n", ModelMode::LocalOnly),
                (
                    "model_provider = 'open_ai_compatible'\n",
                    ModelMode::OpenAiCompatible,
                ),
                ("", ModelMode::OpenAiCompatible),
            ] {
                fs::write(
                    &path,
                    format!(
                        "{legacy_provider}model_url = 'http://localhost:8080/v1'\nmodel_name = 'existing'\nmodel_context_limit = 32768\n"
                    ),
                )?;
                let mut config = Config::load_from(&path)?;
                assert_eq!(config.models.mode, mode);
                assert_eq!(config.models.profile(mode).name, "existing");
                assert_eq!(config.models.profile(mode).context_limit, 32768);
                if mode == ModelMode::OpenAiCompatible {
                    config.models.local.provider = Some(Provider::Ollama);
                    config.models.local.url = "http://localhost:11434".into();
                    config.models.local.name = "local".into();
                    config.models.mode = ModelMode::LocalOnly;
                    config.save_to(&path)?;
                    let saved = Config::load_from(&path)?;
                    assert_eq!(saved.models.mode, ModelMode::LocalOnly);
                    assert_eq!(saved.model_connection()?.provider, Provider::Ollama);
                    assert_eq!(saved.models.openai.name, "existing");
                }
            }
            Ok(())
        })();
        fs::remove_dir_all(directory)?;
        result
    }

    #[test]
    fn mcp_changes_require_an_explicit_save() -> Result<()> {
        let directory =
            env::temp_dir().join(format!("pluto-mcp-settings-test-{}", std::process::id()));
        fs::create_dir(&directory)?;
        let path = directory.join("tools.toml");
        let result = (|| -> Result<()> {
            let mut config = Config::default();
            config.models.local.name = "Existing model".into();
            config.save_to(&path)?;
            let server = Mcp::Stdio {
                command: "python3".into(),
                args: vec!["fixture.py".into(), "stdio".into()],
            };
            config.set_mcp_server("fixture", Some(server.clone()))?;
            assert!(Config::load_from(&path)?.mcp.is_empty());
            config.save_to(&path)?;
            let mut reopened = Config::load_from(&path)?;
            assert_eq!(reopened.models.local.name, "Existing model");
            assert!(reopened.mcp.get("fixture") == Some(&server));

            let approval = ApprovalRule::Mcp(McpApproval {
                server: "fixture".into(),
                tool: "lookup".into(),
                connection: server,
            });
            reopened.remember_approval(approval.clone());
            reopened.save_to(&path)?;
            assert!(Config::load_from(&path)?.permits(&approval));

            reopened.set_mcp_server("fixture", None)?;
            assert!(Config::load_from(&path)?.permits(&approval));
            reopened.save_to(&path)?;
            let reopened = Config::load_from(&path)?;
            assert!(reopened.mcp.is_empty());
            assert!(reopened.mcp_approvals.is_empty());
            assert_eq!(reopened.models.local.name, "Existing model");
            Ok(())
        })();
        fs::remove_dir_all(directory)?;
        result
    }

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

    #[test]
    fn migrates_settings_and_history_without_overwriting_pluto_data() -> Result<()> {
        let root = env::temp_dir().join(format!("pluto-migration-test-{}", std::process::id()));
        let legacy = root.join("personal-harness");
        fs::create_dir_all(legacy.join("chats"))?;
        let result = (|| -> Result<()> {
            fs::write(legacy.join("tools.toml"), "model_name = \"test\"")?;
            fs::write(legacy.join("chats/chat.json"), "{}")?;

            let pluto = Config::app_data_dir(&root)?;
            assert_eq!(pluto, root.join("pluto"));
            assert_eq!(
                fs::read_to_string(pluto.join("tools.toml"))?,
                "model_name = \"test\""
            );
            assert_eq!(fs::read_to_string(pluto.join("chats/chat.json"))?, "{}");
            assert!(!legacy.exists());

            fs::create_dir(&legacy)?;
            fs::write(legacy.join("tools.toml"), "model_name = \"old\"")?;
            assert_eq!(Config::app_data_dir(&root)?, pluto);
            assert_eq!(
                fs::read_to_string(pluto.join("tools.toml"))?,
                "model_name = \"test\""
            );
            assert!(legacy.join("tools.toml").is_file());
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
