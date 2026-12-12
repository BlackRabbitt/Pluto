use super::{Mcp, McpApproval, TerminalApproval};
use crate::providers::{Connection, Provider};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ApprovalRule;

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
