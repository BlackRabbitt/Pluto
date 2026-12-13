mod memory_http;
mod web_http;

use crate::jobs::{Job, Jobs};
use crate::schedules::Schedules;
use crate::short_term::MemoryHarness;
use anyhow::{Context, Result, bail, ensure};
use pluto::memory::inference::InferenceCoordinator;
use pluto::memory::long_term::{self, LtmHarness};
use pluto::{
    agent::{self, ApprovalDecision, Event, ModelPhase, ToolPhase, TurnSelection},
    api::{
        ApprovalScope, ChatActivityUpdate, ChatSummary, ChatUpdate, Request, Response,
        read_message, write_message,
    },
    diagnostics::{self, LogSender, Trace},
    history::{ChatEntry, ChatHistory, ChatStore, TurnMemory},
    model_fallback::ModelCooldowns,
    packages::PackageOutcome,
    providers::{Provider, ThinkingSetting},
    tools::{ApprovalRequest, ApprovalRule, Config, ToolSet},
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Mutex, mpsc, oneshot},
};

pub(crate) const VM_WORKSPACE: &str = "/var/lib/pluto-workspace";
const GOAL_WORKERS: usize = 2;

pub fn run_tool(executable: &OsStr, args: &[OsString]) -> Result<()> {
    let error = Command::new(executable)
        .args(args)
        .env_clear()
        .env("HOME", VM_WORKSPACE)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .exec();
    Err(error).with_context(|| format!("Could not run {executable:?} in Pluto VM"))
}

pub fn connect(socket: PathBuf) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let socket = UnixStream::connect(socket)
            .await
            .context("Could not reach Pluto’s API")?;
        let (mut from_service, mut to_service) = socket.into_split();
        let mut input = tokio::io::stdin();
        let mut output = tokio::io::stdout();
        let upstream = async {
            tokio::io::copy(&mut input, &mut to_service).await?;
            to_service.shutdown().await
        };
        let downstream = async {
            tokio::io::copy(&mut from_service, &mut output).await?;
            output.flush().await
        };
        tokio::pin!(upstream, downstream);
        tokio::select! {
            result = &mut upstream => {
                result?;
                downstream.await?;
            }
            result = &mut downstream => result?,
        }
        Ok(())
    });
    // The async stdin adapter can still be blocked waiting for the SSH client.
    runtime.shutdown_background();
    result
}

pub fn submit_scheduled_goal(
    socket: PathBuf,
    goal_id: &OsStr,
    trigger: Option<&OsStr>,
) -> Result<()> {
    let goal_id = goal_id
        .to_str()
        .context("Goal ID must be UTF-8")?
        .to_owned();
    let now = chrono::Utc::now().timestamp();
    let request = match trigger {
        Some(trigger) if trigger == "recurring" => Request::FireRecurringGoal { goal_id },
        Some(due) => {
            let due: i64 = due.to_str().context("Invalid one-time schedule")?.parse()?;
            if due > now {
                return Ok(());
            }
            Request::FireOneTimeGoal { goal_id, due }
        }
        None => Request::SubmitGoal {
            goal_id,
            scheduled_minute: Some(now.div_euclid(60)),
        },
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let stream = UnixStream::connect(socket)
                .await
                .context("Could not reach Pluto’s API")?;
            let (input, mut output) = stream.into_split();
            write_message(&mut output, &request).await?;
            let mut input = BufReader::new(input);
            let run = match read_message::<Response>(&mut input).await? {
                Some(Response::GoalRun(run)) => run,
                Some(Response::Complete)
                    if matches!(
                        request,
                        Request::FireOneTimeGoal { .. } | Request::FireRecurringGoal { .. }
                    ) =>
                {
                    return Ok(());
                }
                Some(Response::Error { message }) => bail!("{message}"),
                _ => bail!("Pluto did not return a goal run"),
            };
            match read_message::<Response>(&mut input).await? {
                Some(Response::Complete) => println!("{}", run.run_id),
                Some(Response::Error { message }) => bail!("{message}"),
                _ => bail!("Pluto did not complete the submission"),
            }
            Ok(())
        })
}

pub fn serve(state: PathBuf, socket: PathBuf, web: Option<PathBuf>) -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(serve_api(state, socket, web))
}

async fn serve_api(state: PathBuf, socket: PathBuf, web: Option<PathBuf>) -> Result<()> {
    fs::create_dir_all(&state)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("service.lock"))?;
    lock.try_lock()
        .context("This Pluto state directory is already in use")?;
    let listener = UnixListener::bind(&socket).or_else(|error| {
        if error.kind() != io::ErrorKind::AddrInUse {
            return Err(error);
        }
        if std::os::unix::net::UnixStream::connect(&socket)
            .is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused)
        {
            fs::remove_file(&socket)?;
            return UnixListener::bind(&socket);
        }
        Err(error)
    })?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let service = Arc::new(Service::open(&state)?);
    memory_http::start(state, service.long_term.clone(), service.log.clone()).await;
    let web = web.unwrap_or_else(|| socket.with_extension("web.sock"));
    web_http::start(Arc::clone(&service), &web).await;
    service.start_goal_workers();
    let connections = Arc::new(tokio::sync::Semaphore::new(8));
    loop {
        let (stream, _) = listener.accept().await?;
        let service = Arc::clone(&service);
        let Ok(permit) = Arc::clone(&connections).try_acquire_owned() else {
            continue;
        };
        tokio::spawn(async move {
            let _permit = permit;
            service.handle(stream).await;
        });
    }
}

struct Service {
    short_term: MemoryHarness,
    long_term: Arc<LtmHarness>,
    settings: PathBuf,
    jobs: Jobs,
    schedules: Schedules,
    cooldowns: ModelCooldowns,
    conversation: Mutex<()>,
    log: LogSender,
    diagnostic_capture_disabled: Mutex<std::collections::BTreeSet<String>>,
}

fn chat_summaries(entries: Vec<ChatEntry>) -> Vec<ChatSummary> {
    entries
        .into_iter()
        .filter_map(|entry| {
            Some(ChatSummary {
                id: ChatStore::chat_id(&entry.path)?.to_owned(),
                title: entry.title,
            })
        })
        .collect()
}

impl Service {
    fn open(state: &Path) -> Result<Self> {
        let log = diagnostics::start(state.join("diagnostics.jsonl"))?;
        let ltm_log = diagnostics::start(state.join("ltm-calls.jsonl"))?;
        let inference = Arc::new(InferenceCoordinator::new());
        let settings = state.join("tools.toml");
        Ok(Self {
            short_term: MemoryHarness::start(settings.clone(), inference.clone())?,
            long_term: Arc::new(LtmHarness::start(settings.clone(), inference, ltm_log)?),
            settings,
            jobs: Jobs::open(state.join("autopilot"))?,
            schedules: Schedules::default(),
            cooldowns: ModelCooldowns::default(),
            conversation: Mutex::new(()),
            log,
            diagnostic_capture_disabled: Mutex::new(Default::default()),
        })
    }

    fn start_goal_workers(self: &Arc<Self>) {
        for _ in 0..GOAL_WORKERS {
            tokio::spawn(Arc::clone(self).goal_worker());
        }
    }

    async fn goal_worker(self: Arc<Self>) {
        loop {
            match self.jobs.claim() {
                Ok(Some((mut job, mut cancelled))) => {
                    let chat_id = job.chat_id();
                    let trace = Arc::new(
                        Trace::new(Some(self.log.clone()), Some(&chat_id))
                            .with_payload_capture(false),
                    );
                    let mut memory = TurnMemory::default();
                    let result = tokio::select! {
                        biased;
                        _ = &mut cancelled => Err(anyhow::anyhow!("Goal run cancelled")),
                        result = self.run_goal(&job, &trace, &mut memory) => result,
                    };
                    match self.jobs.finish(&mut job, result, memory.current) {
                        Ok(true)
                            if Config::load_from(&self.settings).is_ok_and(|config| {
                                config.short_term_memory || config.long_term_memory
                            }) =>
                        {
                            match self.jobs.run_path(&job.run.run_id) {
                                Ok(path) => {
                                    if Config::load_from(&self.settings)
                                        .is_ok_and(|config| config.short_term_memory)
                                    {
                                        self.short_term
                                            .ingest_goal(chat_id.clone(), path.clone(), &trace)
                                            .await;
                                    }
                                    if Config::load_from(&self.settings)
                                        .is_ok_and(|config| config.long_term_memory)
                                    {
                                        self.long_term.ingest_goal(&path, chat_id, 2);
                                    }
                                }
                                Err(error) => {
                                    eprintln!("Could not queue goal run memory: {error:#}")
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(error) => eprintln!("Could not save the goal run outcome: {error:#}"),
                    }
                }
                Ok(None) => self.jobs.ready.notified().await,
                Err(error) => {
                    eprintln!("Could not claim a queued goal run: {error:#}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }

    async fn run_goal(&self, job: &Job, trace: &Trace, memory: &mut TurnMemory) -> Result<String> {
        let config = self.runtime_config()?;
        if config.short_term_memory {
            let limit = config.models.profile(config.models.mode).context_limit;
            memory.short_term_context = self
                .short_term
                .read(&job.chat_id(), 1, limit, trace, 1_000)
                .map(|(_, context)| context);
        } else {
            trace.record(
                "memory_context",
                || serde_json::json!({"status": "disabled", "active_user_index": 1}),
            );
        }
        let emit = |event| {
            if let Event::Approve(request, reply) = event {
                let decision = if request
                    .rule
                    .as_ref()
                    .is_some_and(|rule| config.permits(rule))
                {
                    ApprovalDecision::AutoApproved
                } else {
                    ApprovalDecision::Decline
                };
                let _ = reply.send(decision);
            }
        };
        agent::chat_with_memory(
            config.clone(),
            vec![("user".to_owned(), job.prompt.clone())],
            None,
            TurnSelection::default(),
            None,
            &self.cooldowns,
            trace,
            emit,
            memory,
        )
        .await
    }

    async fn handle(&self, stream: UnixStream) {
        let (input, mut output) = stream.into_split();
        let mut input = BufReader::new(input);
        self.handle_io(&mut input, &mut output).await;
    }

    async fn handle_io(
        &self,
        input: &mut (impl AsyncBufRead + Unpin),
        output: &mut (impl AsyncWrite + Unpin),
    ) {
        let result = self.session(input, output).await;
        let response = match result {
            Ok(()) => Response::Complete,
            Err(error) => Response::Error {
                message: format!("{error:#}"),
            },
        };
        let _ = write_message(output, &response).await;
    }

    async fn session(
        &self,
        input: &mut (impl AsyncBufRead + Unpin),
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<()> {
        let Some(request) = read_message(input).await? else {
            return Ok(());
        };
        let request = match request {
            Request::ReadDiagnostics { chat_id, previous } => {
                let current = self.settings.with_file_name("diagnostics.jsonl");
                let ltm = self.settings.with_file_name("ltm-calls.jsonl");
                let filter_chat_id = chat_id.clone();
                let (jsonl, previous_available) = tokio::task::spawn_blocking(move || {
                    let mut lines = Vec::new();
                    let mut previous_available = false;
                    for base in [current, ltm] {
                        let rotated = base.with_file_name(
                            if base
                                .file_name()
                                .is_some_and(|name| name == "ltm-calls.jsonl")
                            {
                                "ltm-calls.previous.jsonl"
                            } else {
                                "diagnostics.previous.jsonl"
                            },
                        );
                        previous_available |= rotated.exists();
                        let path = if previous { rotated } else { base };
                        if let Ok(log) = std::fs::read_to_string(path) {
                            lines.extend(
                                log.lines()
                                    .filter(|line| {
                                        serde_json::from_str::<serde_json::Value>(line)
                                            .is_ok_and(|entry| entry["chat_id"] == filter_chat_id)
                                    })
                                    .map(str::to_owned),
                            );
                        }
                    }
                    lines.sort_by_key(|line| {
                        serde_json::from_str::<serde_json::Value>(line)
                            .ok()
                            .and_then(|entry| entry["unix_ms"].as_u64())
                            .unwrap_or_default()
                    });
                    (
                        lines
                            .into_iter()
                            .map(|line| format!("{line}\n"))
                            .collect::<String>(),
                        previous_available,
                    )
                })
                .await?;
                let capture_enabled = !self
                    .diagnostic_capture_disabled
                    .lock()
                    .await
                    .contains(&chat_id);
                return write_message(
                    output,
                    &Response::Diagnostics {
                        jsonl,
                        previous_available,
                        capture_enabled,
                        memory: Some(self.short_term.diagnostics(&chat_id).await),
                    },
                )
                .await;
            }
            Request::CaptureDiagnostics { chat_id, enabled } => {
                let mut capture = self.diagnostic_capture_disabled.lock().await;
                if enabled {
                    capture.remove(&chat_id);
                } else {
                    capture.insert(chat_id);
                }
                return Ok(());
            }
            Request::CaptureLtmPayload { chat_id } => {
                self.long_term.capture_next_model_call(&chat_id).await?;
                return Ok(());
            }
            Request::SaveGoal { goal_id, prompt } => return self.jobs.save_goal(&goal_id, &prompt),
            Request::SubmitGoal {
                goal_id,
                scheduled_minute,
            } => {
                let run = self.jobs.submit(goal_id, scheduled_minute)?;
                return write_message(output, &Response::GoalRun(run)).await;
            }
            Request::GoalRun { run_id } => {
                let run = self.jobs.status(&run_id)?;
                return write_message(output, &Response::GoalRun(run)).await;
            }
            Request::CancelGoalRun { run_id } => {
                let run = self.jobs.cancel(&run_id)?;
                return write_message(output, &Response::GoalRun(run)).await;
            }
            Request::BackgroundJobs { run_id } => {
                let jobs = self.jobs.overview(run_id.as_deref())?;
                return write_message(output, &Response::BackgroundJobs(jobs)).await;
            }
            Request::SavedGoal { goal_id } => {
                let prompt = self.jobs.goal(&goal_id)?;
                return write_message(output, &Response::SavedGoal { goal_id, prompt }).await;
            }
            Request::GoalSchedule { goal_id } => {
                self.jobs.goal(&goal_id)?;
                let schedule = self.schedules.get(&goal_id).await?;
                return write_message(
                    output,
                    &Response::GoalSchedule {
                        schedule,
                        timezone: Some("UTC".into()),
                    },
                )
                .await;
            }
            Request::SaveGoalSchedule { goal_id, schedule } => {
                self.jobs.goal(&goal_id)?;
                let schedule = self.schedules.save(&goal_id, schedule).await?;
                return write_message(
                    output,
                    &Response::GoalSchedule {
                        schedule,
                        timezone: Some("UTC".into()),
                    },
                )
                .await;
            }
            Request::FireOneTimeGoal { goal_id, due } => {
                if let Some(run) = self.schedules.fire_once(&self.jobs, goal_id, due).await? {
                    write_message(output, &Response::GoalRun(run)).await?;
                }
                return Ok(());
            }
            Request::FireRecurringGoal { goal_id } => {
                if let Some(run) = self.schedules.fire_recurring(&self.jobs, goal_id).await? {
                    write_message(output, &Response::GoalRun(run)).await?;
                }
                return Ok(());
            }
            request => request,
        };
        let _guard = match &request {
            Request::ListModels { .. }
            | Request::CheckFallbackModel { .. }
            | Request::TestMcp { .. }
            | Request::ListSkillsAndMcpTools
            | Request::PickerCatalog
            | Request::ModelCapabilities
            | Request::SavedApprovals => None,
            _ => Some(
                self.conversation
                    .try_lock()
                    .context("A chat turn is already active")?,
            ),
        };
        let mut selection = None;
        let mut thinking = None;
        let mut timezone = None;
        let mut desktop_packages = false;
        let store = ChatStore::beside(&self.settings);
        let (prompt, chat_id, use_latest) = match request {
            Request::History => (None, None, true),
            Request::OpenChat { chat_id } => (None, Some(chat_id), false),
            Request::ContinueGoalRun { run_id } => {
                let job = self.jobs.load_job(&run_id)?;
                let history = job.chat_history()?;
                let path = store.open_job_chat(&run_id, &history)?;
                let id = ChatStore::chat_id(&path).context("Invalid background chat ID")?;
                (None, Some(id.to_owned()), false)
            }
            Request::Send {
                prompt,
                timezone: zone,
            } => {
                timezone = zone;
                (Some(prompt), None, true)
            }
            Request::SendChat {
                chat_id,
                prompt,
                selection: tools,
                thinking: setting,
                timezone: zone,
                desktop_packages: packages,
            } => {
                selection = tools;
                thinking = setting;
                timezone = zone;
                desktop_packages = packages;
                (Some(prompt), chat_id, false)
            }
            Request::MoveChat { chat_id, archive } => {
                let (entries, _) = if archive {
                    store.entries()?
                } else {
                    store.archived_entries()?
                };
                let entry = entries
                    .iter()
                    .find(|entry| ChatStore::chat_id(&entry.path) == Some(&chat_id))
                    .context("Saved VM chat was not found")?;
                if archive {
                    store.archive(&entry.path)?;
                } else {
                    store.restore(&entry.path)?;
                }
                (None, Some(chat_id), false)
            }
            Request::ListSkillsAndMcpTools | Request::PickerCatalog => {
                let config = self.runtime_config()?;
                let mut warnings = Vec::new();
                let tools = ToolSet::connect(&config, |warning| warnings.push(warning))
                    .await
                    .mcp_tool_choices();
                let skills = config.skills.into_keys().collect();
                // Clients using the previous request name expect its original response tag.
                let response = if matches!(request, Request::PickerCatalog) {
                    Response::PickerCatalog {
                        skills,
                        tools,
                        warnings,
                    }
                } else {
                    Response::SkillsAndMcpTools {
                        skills,
                        tools,
                        warnings,
                    }
                };
                return write_message(output, &response).await;
            }
            Request::ModelCapabilities => {
                let config = Config::load_from(&self.settings)?;
                let discovery = reqwest::Client::builder().build()?;
                let mode = config.models.mode;
                let profile = config.models.profile(mode);
                let model = profile.name.trim();
                let connection = config.model_connection().ok();
                let (provider, mut context_window, thinking) =
                    match connection.filter(|_| !model.is_empty()) {
                        Some(connection) => {
                            let provider = Some(connection.provider);
                            match connection.capabilities(&discovery, model).await {
                                Ok(caps) => (
                                    provider,
                                    caps.context_window,
                                    caps.thinking.map_err(|error| format!("{error:#}")),
                                ),
                                Err(error) => (provider, None, Err(format!("{error:#}"))),
                            }
                        }
                        None => (None, None, Ok(Vec::new())),
                    };
                if provider != Some(Provider::LlamaCpp) && profile.context_limit > 0 {
                    context_window = Some(u64::from(profile.context_limit));
                }
                return write_message(
                    output,
                    &Response::ModelCapabilities {
                        mode,
                        provider,
                        context_window,
                        thinking,
                        model: (!model.is_empty()).then(|| model.to_owned()),
                    },
                )
                .await;
            }
            Request::SavedApprovals | Request::ForgetApproval { .. } => {
                if let Request::ForgetApproval { rule } = request {
                    Config::update_saved_approvals(&self.settings, |config| {
                        config.forget_approval(&rule)
                    })?;
                }
                let config = Config::load_from(&self.settings)?;
                let rules = config
                    .terminal_approvals
                    .into_iter()
                    .map(ApprovalRule::Terminal)
                    .chain(config.mcp_approvals.into_iter().map(ApprovalRule::Mcp))
                    .collect();
                return write_message(output, &Response::SavedApprovals { rules }).await;
            }
            Request::Decision { .. } | Request::PackageResult { .. } => {
                bail!("No action is awaiting a decision")
            }
            Request::ReadDiagnostics { .. }
            | Request::CaptureDiagnostics { .. }
            | Request::CaptureLtmPayload { .. }
            | Request::SaveGoal { .. }
            | Request::SubmitGoal { .. }
            | Request::GoalRun { .. }
            | Request::CancelGoalRun { .. }
            | Request::BackgroundJobs { .. }
            | Request::SavedGoal { .. }
            | Request::GoalSchedule { .. }
            | Request::SaveGoalSchedule { .. }
            | Request::FireOneTimeGoal { .. }
            | Request::FireRecurringGoal { .. } => {
                unreachable!("Goal requests are handled before chat")
            }
            Request::ModelSettings => {
                let models = Config::load_from(&self.settings)?.models;
                return write_message(output, &Response::ModelSettings { models }).await;
            }
            Request::SaveModelSettings { previous, models } => {
                Config::save_vm_models(&self.settings, &previous, &models)?;
                return write_message(output, &Response::ModelSettings { models: *models }).await;
            }
            Request::VmSettings => {
                let settings = Config::load_from(&self.settings)?.into();
                return write_message(
                    output,
                    &Response::VmSettings {
                        settings: Box::new(settings),
                    },
                )
                .await;
            }
            Request::SaveVmSettings { previous, settings } => {
                Config::save_vm_settings(&self.settings, &previous, &settings)?;
                let config = Config::load_from(&self.settings)?;
                self.short_term
                    .set_enabled(config.short_term_memory || config.long_term_memory);
                if !config.short_term_memory {
                    self.short_term.clear();
                }
                return write_message(output, &Response::VmSettings { settings }).await;
            }
            Request::ClearLongTermMemory => {
                long_term::clear(self.long_term.database_path(), self.settings.clone()).await?;
                let settings = Box::new(Config::load_from(&self.settings)?.into());
                return write_message(output, &Response::LongTermMemoryCleared { settings }).await;
            }
            Request::ListModels { mode, profile } => {
                let discovery = reqwest::Client::builder().build()?;
                let names = profile.connection(mode)?.models(&discovery).await?;
                return write_message(output, &Response::Models { names }).await;
            }
            Request::CheckFallbackModel { model } => {
                let discovery = reqwest::Client::builder().build()?;
                let metadata = model
                    .connection()?
                    .fallback_metadata(&discovery, model.model.trim())
                    .await?;
                return write_message(output, &Response::FallbackModelMetadata { metadata }).await;
            }
            Request::TestMcp { server } => {
                let names = server.test_vm_connection(Path::new(VM_WORKSPACE)).await?;
                return write_message(output, &Response::McpTools { names }).await;
            }
            Request::InspectSkill { path } => {
                let path = PathBuf::from(path);
                ensure!(path.is_absolute(), "Enter an absolute path inside Pluto VM");
                let (name, skill) = Config::inspect_skill(&path)?;
                return write_message(output, &Response::Skill { name, skill }).await;
            }
            Request::ImportSkill { text } => {
                let directory = self.settings.with_file_name("skills");
                let (name, skill) = Config::import_vm_skill(&directory, &text)?;
                return write_message(output, &Response::Skill { name, skill }).await;
            }
        };
        let (mut entries, _) = store.entries()?;
        let (archived, _) = store.archived_entries()?;
        let path = if let Some(id) = chat_id.as_deref() {
            Some(
                &entries
                    .iter()
                    .chain(&archived)
                    .find(|entry| ChatStore::chat_id(&entry.path) == Some(id))
                    .context("Saved VM chat was not found")?
                    .path,
            )
        } else if use_latest {
            entries.first().map(|entry| &entry.path)
        } else {
            None
        };
        let mut history = match path {
            Some(path) => store.read(path)?,
            None => ChatHistory::default(),
        };
        let Some(prompt) = prompt else {
            let chat_id = path
                .and_then(|path| ChatStore::chat_id(path))
                .map(str::to_owned);
            let chats = Some(chat_summaries(entries));
            return write_message(
                output,
                &Response::History {
                    history,
                    chat_id,
                    chats,
                    archived: Some(chat_summaries(archived)),
                },
            )
            .await;
        };
        ensure!(!prompt.trim().is_empty(), "Enter a message");
        ensure!(
            !path.is_some_and(|path| store.is_archived(path)),
            "Restore this chat before sending a message"
        );
        let mut config = self.runtime_config()?;
        config.desktop_packages = desktop_packages;
        let direct_answer = if config.long_term_memory
            && selection
                .as_ref()
                .is_none_or(|selection| selection.skills.is_empty() && selection.mcp.is_empty())
        {
            long_term::direct_verified_reply(
                self.long_term.database_path(),
                &prompt,
                path.and_then(|path| ChatStore::chat_id(path))
                    .map(str::to_owned),
                history.messages(),
            )
            .await
        } else {
            None
        };
        if direct_answer.is_none() {
            config.model_connection()?;
            ensure!(
                !config
                    .models
                    .profile(config.models.mode)
                    .name
                    .trim()
                    .is_empty(),
                "Set a model name in Pluto VM settings"
            );
        }

        history.push("user", prompt);
        let entry = store.save(path.map(PathBuf::as_path), &history)?;
        let path = entry.path.clone();
        let chat_id = ChatStore::chat_id(&path).map(str::to_owned);
        entries.retain(|existing| existing.path != path);
        entries.insert(0, entry);
        let chats = Some(chat_summaries(entries));
        let capture = self.diagnostic_capture_disabled.lock().await;
        let trace = Arc::new(
            Trace::new(Some(self.log.clone()), chat_id.as_deref())
                .with_payload_capture(chat_id.as_ref().is_some_and(|id| !capture.contains(id))),
        );
        drop(capture);
        let mut memory = history.turn_memory();
        let mut start = 0;
        let short_term_enabled = config.short_term_memory;
        let long_term_enabled = config.long_term_memory;
        if short_term_enabled {
            let message_count = history.messages().len();
            let limit = config.models.profile(config.models.mode).context_limit;
            if let Some(id) = chat_id.as_deref()
                && let Some((through_seq, context)) =
                    self.short_term
                        .read(id, message_count, limit, &trace, 1_000)
            {
                start = through_seq;
                memory.history_offset = through_seq;
                memory.short_term_context = Some(context);
            }
            self.short_term.ingest(&path, message_count - 1, &trace);
        } else {
            trace.record(
                "memory_context",
                || serde_json::json!({"status": "disabled", "active_user_index": history.messages().len()}),
            );
        }
        let messages = history.messages()[start..].to_vec();
        write_message(
            output,
            &Response::History {
                history,
                chat_id: chat_id.clone(),
                chats,
                archived: Some(chat_summaries(archived)),
            },
        )
        .await?;
        let answer = if let Some(answer) = direct_answer {
            trace.record(
                "verified_memory_reply",
                || serde_json::json!({"model_called": false}),
            );
            Ok(answer)
        } else {
            self.run_turn(
                config,
                messages,
                selection.unwrap_or_default(),
                thinking,
                timezone.and_then(|zone| zone.parse().ok()),
                &trace,
                input,
                output,
                &mut memory,
            )
            .await
        };
        trace.record(
            "turn_finished",
            || serde_json::json!({"reply_returned": answer.is_ok()}),
        );
        let mut history = store.read(&path)?;
        history.remember_tool_runs(memory.current);
        match answer {
            Ok(answer) => history.push("assistant", answer),
            Err(error) => {
                store.save(Some(&path), &history)?;
                if short_term_enabled {
                    self.short_term
                        .ingest(&path, history.messages().len(), &trace);
                }
                if long_term_enabled {
                    self.long_term.ingest(&path, history.messages().len());
                }
                return Err(error);
            }
        }
        store.save(Some(&path), &history)?;
        if short_term_enabled {
            self.short_term
                .ingest(&path, history.messages().len(), &trace);
        }
        if long_term_enabled {
            self.long_term.ingest(&path, history.messages().len());
        }
        write_message(
            output,
            &Response::History {
                history,
                chat_id,
                chats: None,
                archived: None,
            },
        )
        .await
    }

    fn runtime_config(&self) -> Result<Config> {
        let mut config = Config::load_from(&self.settings)?;
        config.vm_tools = true;
        config.workspace = VM_WORKSPACE.into();
        config.ltm_store_path = Some(self.long_term.database_path());
        Ok(config)
    }

    async fn run_turn(
        &self,
        config: Config,
        messages: Vec<(String, String)>,
        selection: TurnSelection,
        thinking: Option<ThinkingSetting>,
        timezone: Option<chrono_tz::Tz>,
        trace: &Trace,
        input: &mut (impl AsyncBufRead + Unpin),
        output: &mut (impl AsyncWrite + Unpin),
        memory: &mut TurnMemory,
    ) -> Result<String> {
        let (events, mut incoming) = mpsc::unbounded_channel();
        let emit = |event| {
            let _ = events.send(event);
        };
        let turn = agent::chat_with_memory(
            config.clone(),
            messages,
            thinking,
            selection,
            timezone,
            &self.cooldowns,
            trace,
            emit,
            memory,
        );
        tokio::pin!(turn);
        let mut approvals = config;
        let mut decision = None;
        let mut next_id = 1;
        let mut finished = None;
        loop {
            let request = read_message::<Request>(input);
            tokio::pin!(request);
            let request = loop {
                let event = if let Some(result) = finished.take() {
                    match incoming.try_recv() {
                        Ok(event) => {
                            finished = Some(result);
                            event
                        }
                        Err(_) => return result,
                    }
                } else {
                    tokio::select! {
                        request_result = &mut request => break request_result?,
                        event = incoming.recv() => event.context("Turn events closed unexpectedly")?,
                        result = &mut turn => {
                            finished = Some(result);
                            continue;
                        }
                    }
                };
                let response = match event {
                    Event::Approve(request, reply) => {
                        if request
                            .rule
                            .as_ref()
                            .is_some_and(|rule| approvals.permits(rule))
                        {
                            let _ = reply.send(ApprovalDecision::AutoApproved);
                            continue;
                        }
                        let id = next_id;
                        next_id += 1;
                        let response = approval_response(id, &request, None);
                        decision = Some((id, Pending::Tool(request, reply)));
                        response
                    }
                    Event::InstallPackage(package, reply) => {
                        let id = next_id;
                        next_id += 1;
                        decision = Some((id, Pending::Package(reply)));
                        Response::PackageInstall {
                            id,
                            package,
                            auto_approve: approvals.auto_approve_packages,
                        }
                    }
                    Event::ModelRequestFailed(description, reply) => {
                        let id = next_id;
                        next_id += 1;
                        decision = Some((id, Pending::Retry(reply)));
                        Response::Retry { id, description }
                    }
                    Event::ModelRequest(phase) => {
                        let message = match phase {
                            ModelPhase::Thinking => "Thinking…",
                            ModelPhase::ReviewingToolResults => "Reviewing tool results…",
                        };
                        Response::Status {
                            message: message.into(),
                            update: None,
                            activity: matches!(phase, ModelPhase::ReviewingToolResults)
                                .then_some(ChatActivityUpdate::ReviewingToolResults),
                        }
                    }
                    Event::Tool(tool) => {
                        let phase = match tool.phase {
                            ToolPhase::AwaitingApproval => "Awaiting approval",
                            ToolPhase::Running => "Running",
                            ToolPhase::AutoApproved | ToolPhase::GloballyAutoApproved => {
                                "Approved and running"
                            }
                        };
                        Response::Status {
                            message: format!("{phase} · {}", tool.activity),
                            update: Some(ChatUpdate::Tool {
                                activity: tool.activity,
                                phase: tool.phase,
                            }),
                            activity: None,
                        }
                    }
                    Event::SkillLoaded(name) => Response::Status {
                        message: format!("Loaded skill · {name}"),
                        update: Some(ChatUpdate::Skill { name }),
                        activity: None,
                    },
                    Event::ToolResult(result) => Response::Status {
                        message: String::new(),
                        update: None,
                        activity: Some(ChatActivityUpdate::ToolResult { result }),
                    },
                    Event::Usage {
                        connection,
                        model,
                        tokens,
                    } => Response::Status {
                        message: String::new(),
                        update: Some(ChatUpdate::Usage {
                            tokens,
                            model: Some(model),
                            provider: Some(connection.provider),
                        }),
                        activity: None,
                    },
                    Event::ModelSwitched {
                        model,
                        provider,
                        origin,
                        context_window,
                    } => Response::Warning {
                        message: format!(
                            "Switched to {model} via {} at {origin}",
                            provider.label()
                        ),
                        update: Some(ChatUpdate::ModelSwitch {
                            provider,
                            context_window,
                            model: Some(model),
                        }),
                    },
                    Event::Warning(message) => Response::Warning {
                        message,
                        update: None,
                    },
                    _ => continue,
                };
                write_message(output, &response).await?;
            };
            let Some((pending_id, pending)) = decision.take() else {
                bail!("No action is awaiting a decision");
            };
            if let Pending::Package(reply) = pending {
                let Some(Request::PackageResult { id, outcome }) = request else {
                    bail!("Expected a package result from the connected client");
                };
                ensure!(
                    id == pending_id,
                    "Result does not match the pending package"
                );
                let _ = reply.send(outcome);
                continue;
            }
            let Some(Request::Decision {
                id,
                accept,
                remember,
            }) = request
            else {
                bail!("Expected a decision from the connected client");
            };
            ensure!(
                id == pending_id,
                "Decision does not match the pending action"
            );
            match pending {
                Pending::Tool(request, reply) => {
                    if let Some(scope) = remember.filter(|_| accept) {
                        let rule = match (scope, request.rule.as_ref()) {
                            (ApprovalScope::Exact, Some(rule)) => Some(rule.clone()),
                            (ApprovalScope::OtherOperands, Some(ApprovalRule::Terminal(rule))) => {
                                rule.allow_other_operands().map(ApprovalRule::Terminal)
                            }
                            _ => None,
                        };
                        let result = rule
                            .context("This tool call cannot be saved with that scope")
                            .and_then(|rule| {
                                Config::update_saved_approvals(&self.settings, |saved| {
                                    saved.remember_approval(rule.clone())
                                })?;
                                approvals.remember_approval(rule);
                                Ok(())
                            });
                        if let Err(error) = result {
                            write_message(
                                output,
                                &approval_response(
                                    id,
                                    &request,
                                    Some(format!("Could not save approval: {error:#}")),
                                ),
                            )
                            .await?;
                            decision = Some((id, Pending::Tool(request, reply)));
                            continue;
                        }
                    }
                    let _ = reply.send(if accept {
                        ApprovalDecision::RunOnce
                    } else {
                        ApprovalDecision::Decline
                    });
                }
                Pending::Retry(reply) if accept => {
                    let _ = reply.send(());
                }
                Pending::Retry(_) => {}
                Pending::Package(_) => unreachable!(),
            }
        }
    }
}

fn approval_response(id: u64, request: &ApprovalRequest, error: Option<String>) -> Response {
    Response::Approval {
        id,
        description: request.description.clone(),
        rule: request.rule.clone(),
        error,
    }
}

enum Pending {
    Tool(ApprovalRequest, oneshot::Sender<ApprovalDecision>),
    Retry(oneshot::Sender<()>),
    Package(oneshot::Sender<PackageOutcome>),
}

#[cfg(test)]
mod verified_reply_tests;
