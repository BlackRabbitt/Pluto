mod approvals;
mod config;
mod mcp;
mod search;
mod terminal;

pub use approvals::{ApprovalRequest, ApprovalRule, McpApproval, TerminalApproval};
pub use config::{Config, ModelMode, ModelProfile, ModelSettings, Skill, VmSettings, valid_name};
pub use mcp::Mcp;

use anyhow::{Context, Result, bail, ensure};
use rmcp::{RoleClient, model::CallToolRequestParam, service::RunningService};
use search::{SearchDocument, SearchStatistics, ranking_words, search_words};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use terminal::{
    TerminalInvocation, read_vm_workspace_skill, run_process, validate_terminal_invocation,
};

struct RemoteTool {
    server: usize,
    server_name: String,
    name: String,
    target: String,
    activity: ToolActivity,
    definition: Value,
    search: SearchDocument,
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

mod chat_history;

pub struct ToolSet<'a> {
    pub(crate) summarized_messages: Vec<(String, String)>,
    config: &'a Config,
    servers: Vec<RunningService<RoleClient, ()>>,
    remote: BTreeMap<String, RemoteTool>,
    mcp_search: SearchStatistics,
    skill_documents: Vec<(&'a String, &'a Skill, SearchDocument)>,
    skill_search: SearchStatistics,
}

const EAGER_MCP_TOOL_LIMIT: usize = 3;
const EAGER_MCP_SCHEMA_BYTES: usize = 8_192;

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
            summarized_messages: Vec::new(),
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
        if !self.summarized_messages.is_empty() {
            tools.push(chat_history::definition(self.summarized_messages.len()));
        }
        #[cfg(unix)]
        if self.config.vm_tools && self.config.long_term_memory {
            tools.push(function(
                "recall_memory",
                "Recall a compact inner brief first with focused subject keywords. If you need detail, pass a returned parent_references value to read a supporting memory or a source_references value to read the original record. Do not broaden the search while a relevant pointer is available. Briefs link evidence; they do not prove an unreported outcome. Use a topic:<key> reference to see earlier versions of a topic, a node:<id> reference to expand a hierarchy branch, or a source reference to read the original record. Set include_sources when the user asks for archived details. Archived messages and tool results are attributed records, not user confirmation. Never present an assistant message as a fact confirmed by the user.",
                json!({
                    "type":"object",
                    "properties":{
                        "query":{"type":"string","description":"Optional focused keywords or topic phrase for related facts."},
                        "reference":{"type":"string","description":"Exact recall_reference, parent reference, or original source reference returned by memory."},
                        "topic":{"type":"string","description":"Optional exact topic filter."},
                        "limit":{"type":"integer","minimum":1,"maximum":10,"default":5},
                        "offset":{"type":"integer","minimum":0,"description":"Next version or source character offset, depending on the reference."},
                        "include_sources":{"type":"boolean","description":"Search the archive directly when there is no usable reference or the user explicitly asks for a broad archive search."},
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
            "read_chat_history" => ToolActivity {
                name: "Chat history".into(),
                action: Some("Read original messages".into()),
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
            "read_chat_history" => chat_history::read(&self.summarized_messages, args),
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
        use crate::memory::long_term;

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
            if let Some(rest) = reference.strip_prefix("fact:") {
                let (id, source) = rest
                    .split_once(':')
                    .context("Invalid memory fact reference")?;
                let id = id.parse::<i64>().context("Invalid memory fact ID")?;
                let fact = long_term::recall_clock_fact(path, id, source.to_string())
                    .await?
                    .context("Memory fact reference was not found")?;
                return Ok(json!({"memory":fact}).to_string());
            }
            if let Some(key) = reference.strip_prefix("topic:") {
                ensure!(!key.is_empty(), "Invalid LTM topic reference");
                let offset = query.offset.unwrap_or_default();
                let mut history = long_term::clock_topic(path, key.to_owned(), offset).await?;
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
                    long_term::recall_node(path, node_id, text.map(str::to_owned), limit).await?;
                return Ok(json!({"node_branch": branch}).to_string());
            }
            let source = long_term::source_detail(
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
        let pending = long_term::coverage::pending_sources(path.clone(), text.to_owned()).await?;
        if !query.include_sources && response.is_empty() {
            let hits =
                long_term::recall_inner(path.clone(), text.to_owned(), query.topic.clone(), limit)
                    .await?;
            let mut memories = Vec::new();
            for hit in hits {
                memories.push(hit);
                let payload =
                    json!({"layer":"inner","memories":memories,"source_matches":[],"pending_user_sources":pending}).to_string();
                if payload.len() > 1800
                    || long_term::count_tokens(&payload)
                        .await
                        .is_ok_and(|n| n > 500)
                {
                    memories.pop();
                    break;
                }
            }
            if !memories.is_empty() {
                return Ok(
                    json!({"layer":"inner","memories":memories,"source_matches":[],"pending_user_sources":pending}).to_string(),
                );
            }
        }
        if !pending.is_empty() {
            response.insert("pending_user_sources".into(), json!(pending));
        }
        let facts =
            long_term::search_outer_facts(path.clone(), text.to_owned(), query.topic, limit)
                .await?;
        let sources = if query.include_sources || facts.is_empty() {
            long_term::search_sources(path, text.to_owned(), 3).await?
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
                match long_term::count_tokens(&candidate).await {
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
