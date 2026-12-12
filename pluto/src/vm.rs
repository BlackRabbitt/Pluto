use crate::vm_jobs::{Job, Jobs};
use crate::vm_memory::MemoryHarness;
use crate::vm_schedules::Schedules;
use anyhow::{Context, Result, bail, ensure};
use pluto::vm_inference::InferenceCoordinator;
use pluto::vm_ltm::{self, LtmHarness};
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
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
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

pub fn serve(state: PathBuf, socket: PathBuf) -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(serve_api(state, socket))
}

async fn serve_api(state: PathBuf, socket: PathBuf) -> Result<()> {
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
    let log = diagnostics::start(state.join("diagnostics.jsonl"))?;
    let ltm_log = diagnostics::start(state.join("ltm-calls.jsonl"))?;
    let inference = Arc::new(InferenceCoordinator::new());
    let settings = state.join("tools.toml");
    let service = Arc::new(Service {
        short_term: MemoryHarness::start(settings.clone(), inference.clone())?,
        long_term: Arc::new(LtmHarness::start(settings.clone(), inference, ltm_log)?),
        settings,
        jobs: Jobs::open(state.join("autopilot"))?,
        schedules: Schedules::default(),
        cooldowns: ModelCooldowns::default(),
        conversation: Mutex::new(()),
        log,
        diagnostic_capture_disabled: Mutex::new(Default::default()),
    });
    let explorer = Arc::new(MemoryExplorer {
        database: service.long_term.database_path(),
        state: state.clone(),
        long_term: service.long_term.clone(),
        diagnostics: service.log.clone(),
    });
    match TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 18093)).await {
        Ok(listener) => {
            tokio::spawn(async move {
                if let Err(error) = serve_memory_explorer(listener, explorer).await {
                    eprintln!("Memory Explorer stopped: {error:#}");
                }
            });
        }
        Err(error) => eprintln!("Could not start Memory Explorer on 127.0.0.1:18093: {error}"),
    }
    for _ in 0..GOAL_WORKERS {
        tokio::spawn(Arc::clone(&service).goal_worker());
    }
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

struct MemoryExplorer {
    database: PathBuf,
    state: PathBuf,
    long_term: Arc<LtmHarness>,
    diagnostics: LogSender,
}

async fn serve_memory_explorer(listener: TcpListener, explorer: Arc<MemoryExplorer>) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let explorer = explorer.clone();
        tokio::spawn(async move {
            if let Err(error) = handle_memory_explorer_request(stream, &explorer).await {
                eprintln!("Memory Explorer request failed: {error:#}");
            }
        });
    }
}

async fn handle_memory_explorer_request(
    mut stream: TcpStream,
    explorer: &MemoryExplorer,
) -> Result<()> {
    let database = &explorer.database;
    let mut request = Vec::with_capacity(2_048);
    let mut chunk = [0_u8; 1_024];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        request.extend_from_slice(&chunk[..read]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if request.len() > 8_192 {
            return write_memory_http(
                &mut stream,
                "413 Payload Too Large",
                "text/plain",
                b"Request too large",
            )
            .await;
        }
    }
    let request_line = request
        .split(|byte| *byte == b'\n')
        .next()
        .map(|line| String::from_utf8_lossy(line).trim().to_owned())
        .unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or("/");
    let (route, query) = target.split_once('?').unwrap_or((target, ""));
    let clear_logs = route == "/api/logs/clear";
    let allowed_method = if clear_logs { "POST" } else { "GET" };
    if method != allowed_method {
        return write_memory_http(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain",
            b"Method not allowed",
        )
        .await;
    }
    if clear_logs || matches!(route, "/logs" | "/api/logs") {
        let headers = String::from_utf8_lossy(&request);
        let header = |wanted: &str| {
            let mut matching = headers
                .lines()
                .skip(1)
                .take_while(|line| !line.is_empty())
                .filter_map(|line| line.split_once(':'))
                .filter(|(name, _)| name.eq_ignore_ascii_case(wanted));
            let (_, value) = matching.next()?;
            matching.next().is_none().then(|| value.trim())
        };
        let local_host = header("host").filter(|host| match host.split_once(':') {
            Some((name, port)) => {
                matches!(name, "127.0.0.1" | "localhost") && port.parse::<u16>().is_ok()
            }
            None => matches!(*host, "127.0.0.1" | "localhost"),
        });
        let permitted = local_host.is_some_and(|host| {
            !clear_logs || header("origin").is_some_and(|origin| origin == format!("http://{host}"))
        });
        if !permitted {
            return write_memory_http(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"Same-origin loopback request required",
            )
            .await;
        }
    }
    let parameters = parse_memory_query(query);
    let response = async {
        Ok::<_, anyhow::Error>(match route {
            "/" => MemoryHttpResponse::html(include_bytes!("memory_explorer.html")),
            "/logs" => MemoryHttpResponse::html(include_bytes!("memory_logs.html")),
            "/api/ltm-progress" => MemoryHttpResponse::json(&explorer.long_term.progress().await?)?,
            "/api/logs/clear" => {
                let diagnostics = explorer.diagnostics.clone();
                let long_term = explorer.long_term.clone();
                tokio::task::spawn_blocking(move || {
                    diagnostics::clear_memory(&diagnostics)?;
                    long_term.clear_memory_logs()
                })
                .await??;
                MemoryHttpResponse::json(&serde_json::json!({"ok": true}))?
            }
            "/api/logs" => {
                let state = explorer.state.clone();
                let page =
                    tokio::task::spawn_blocking(move || memory_log_page(&state, &parameters))
                        .await??;
                MemoryHttpResponse::json(&page)?
            }
            "/api/health" => MemoryHttpResponse::json(&serde_json::json!({"ok": true}))?,
            "/api/tree" => {
                let tree = vm_ltm::explorer_tree(database.to_owned()).await?;
                MemoryHttpResponse::json(&tree)?
            }
            "/api/topic" => match parameters.get("key") {
                Some(key) if !key.is_empty() && key.chars().count() <= 128 => {
                    let offset = parameters
                        .get("offset")
                        .and_then(|value| value.parse::<u32>().ok())
                        .unwrap_or_default();
                    let detail =
                        vm_ltm::clock_topic(database.to_owned(), key.clone(), offset as usize)
                            .await?;
                    MemoryHttpResponse::json(&detail)?
                }
                _ => MemoryHttpResponse::error("A valid topic key is required.")?,
            },
            "/api/sources" => {
                let offset = parameters
                    .get("offset")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0);
                let sources = vm_ltm::list_sources(database.to_owned(), offset, 30).await?;
                MemoryHttpResponse::json(&sources)?
            }
            "/api/search" => {
                let query = parameters.get("q").cloned().unwrap_or_default();
                if query.trim().is_empty() || query.chars().count() > 256 {
                    MemoryHttpResponse::error("Search needs 1 to 256 characters.")?
                } else {
                    let facts =
                        vm_ltm::search_explorer(database.to_owned(), query.clone(), 10).await?;
                    let sources = vm_ltm::search_sources(database.to_owned(), query, 5).await?;
                    MemoryHttpResponse::json(
                        &serde_json::json!({"facts": facts, "sources": sources}),
                    )?
                }
            }
            "/api/node" => {
                let node_id = parameters
                    .get("id")
                    .and_then(|value| value.parse::<i64>().ok());
                match node_id {
                    Some(node_id) => {
                        let query = parameters.get("q").cloned();
                        if query
                            .as_ref()
                            .is_some_and(|query| query.chars().count() > 256)
                        {
                            MemoryHttpResponse::error(
                                "Branch query must be at most 256 characters.",
                            )?
                        } else {
                            let node = vm_ltm::recall_node(database.to_owned(), node_id, query, 10)
                                .await?;
                            MemoryHttpResponse::json(&node)?
                        }
                    }
                    None => MemoryHttpResponse::error("A valid node id is required.")?,
                }
            }
            "/api/source" => match parameters.get("ref") {
                Some(source_ref) if source_ref.len() <= 512 => {
                    let offset = parameters
                        .get("offset")
                        .and_then(|value| value.parse::<usize>().ok())
                        .unwrap_or(0);
                    match vm_ltm::source_detail(
                        database.to_owned(),
                        source_ref.clone(),
                        offset,
                        4_000,
                    )
                    .await?
                    {
                        Some(source) => MemoryHttpResponse::json(&source)?,
                        None => MemoryHttpResponse::error("Source reference was not found.")?,
                    }
                }
                _ => MemoryHttpResponse::error("A valid source reference is required.")?,
            },
            _ => MemoryHttpResponse::error("Not found.")?,
        })
    }
    .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            eprintln!("Memory Explorer query failed: {error:#}");
            MemoryHttpResponse {
                status: "500 Internal Server Error",
                content_type: "application/json; charset=utf-8",
                body: match route {
                    "/api/logs" => br#"{"error":"Could not read the VM memory logs."}"#.to_vec(),
                    "/api/logs/clear" => {
                        br#"{"error":"Could not clear the VM memory logs."}"#.to_vec()
                    }
                    "/api/ltm-progress" => br#"{"error":"Could not read LTM status."}"#.to_vec(),
                    _ => br#"{"error":"Memory store is unavailable."}"#.to_vec(),
                },
            }
        }
    };
    write_memory_http(
        &mut stream,
        response.status,
        response.content_type,
        &response.body,
    )
    .await
}

fn memory_log_page(
    state: &Path,
    parameters: &std::collections::BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    use serde_json::{Value, json};
    let scope = parameters.get("scope").map_or("", String::as_str);
    let query = parameters
        .get("q")
        .map_or("", String::as_str)
        .to_lowercase();
    let offset = parameters
        .get("offset")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or_default();
    let mut entries = Vec::new();
    for file in [
        "diagnostics.previous.jsonl",
        "ltm-calls.previous.jsonl",
        "diagnostics.jsonl",
        "ltm-calls.jsonl",
    ] {
        let log = match fs::read(state.join(file)) {
            Ok(log) => log,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("Reading {file}")),
        };
        for line in log.split(|byte| *byte == b'\n') {
            let Ok(entry) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            let event = entry["event"].as_str().unwrap_or_default();
            if !diagnostics::is_memory_event(event) {
                continue;
            }
            if (scope == "ltm" && !event.starts_with("ltm_"))
                || (scope == "stm" && !(event.starts_with("stm_") || event.starts_with("memory_")))
                || (scope == "model_payloads"
                    && !(event.ends_with("_model_request_payload")
                        || event.ends_with("_model_response_payload")))
                || (scope == "failures"
                    && !["failed", "retry", "rejected", "skipped"]
                        .iter()
                        .any(|suffix| event.ends_with(suffix)))
            {
                continue;
            }
            if query.is_empty()
                || String::from_utf8_lossy(line)
                    .to_lowercase()
                    .contains(&query)
            {
                entries.push((entry, line.len()));
            }
        }
    }
    entries.sort_by_key(|(entry, _)| entry["unix_ms"].as_u64().unwrap_or_default());
    let total = entries.len();
    let mut page = Vec::new();
    let mut bytes = 0;
    for (entry, size) in entries.into_iter().rev().skip(offset).take(30) {
        if !page.is_empty() && bytes + size > 1_000_000 {
            break;
        }
        bytes += size;
        page.push(entry);
    }
    let next = offset.saturating_add(page.len());
    Ok(json!({"entries":page,"total":total,"next":(next < total).then_some(next)}))
}

struct MemoryHttpResponse {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl MemoryHttpResponse {
    fn html(body: &'static [u8]) -> Self {
        Self {
            status: "200 OK",
            content_type: "text/html; charset=utf-8",
            body: body.to_vec(),
        }
    }

    fn json(value: &impl serde::Serialize) -> Result<Self> {
        Ok(Self {
            status: "200 OK",
            content_type: "application/json; charset=utf-8",
            body: serde_json::to_vec(value)?,
        })
    }

    fn error(message: &str) -> Result<Self> {
        Ok(Self {
            status: "400 Bad Request",
            content_type: "application/json; charset=utf-8",
            body: serde_json::to_vec(&serde_json::json!({"error": message}))?,
        })
    }
}

async fn write_memory_http(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let headers = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(headers.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.shutdown().await?;
    Ok(())
}

fn parse_memory_query(query: &str) -> std::collections::BTreeMap<String, String> {
    query
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((decode_memory_component(key), decode_memory_component(value)))
        })
        .collect()
}

fn decode_memory_component(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = |byte: u8| match byte {
                    b'0'..=b'9' => Some(byte - b'0'),
                    b'a'..=b'f' => Some(byte - b'a' + 10),
                    b'A'..=b'F' => Some(byte - b'A' + 10),
                    _ => None,
                };
                if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                    decoded.push(high * 16 + low);
                    index += 3;
                } else {
                    decoded.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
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
        let result = self.session(&mut input, &mut output).await;
        let response = match result {
            Ok(()) => Response::Complete,
            Err(error) => Response::Error {
                message: format!("{error:#}"),
            },
        };
        let _ = write_message(&mut output, &response).await;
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
                vm_ltm::clear(self.long_term.database_path(), self.settings.clone()).await?;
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
        let answer = self
            .run_turn(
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
            .await;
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
                    Event::Usage { tokens, .. } => Response::Status {
                        message: String::new(),
                        update: Some(ChatUpdate::Usage { tokens }),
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
mod memory_log_tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn memory_logs_read_rotated_entries_and_restrict_the_http_endpoint() -> Result<()> {
        let state = std::env::temp_dir().join(format!("pluto-memory-logs-{}", std::process::id()));
        fs::create_dir(&state)?;
        let result = (|| {
            fs::write(
                state.join("diagnostics.previous.jsonl"),
                concat!(
                    "{\"unix_ms\":1,\"event\":\"memory_update_failed\",\"details\":{\"reason\":\"endpoint unavailable\"}}\n",
                    "{\"event\":\"model_request_payload\"}\n",
                ),
            )?;
            fs::write(
                state.join("ltm-calls.jsonl"),
                concat!(
                    "{\"unix_ms\":2,\"event\":\"ltm_model_response_payload\",\"details\":{\"raw_body\":\"Example payload\"}}\n",
                    "{\"event\":\"model_request_payload\"}\n{partial",
                ),
            )?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async {
                let explorer = MemoryExplorer {
                    database: state.join("memory.db"),
                    state: state.clone(),
                    diagnostics: diagnostics::start(state.join("diagnostics.jsonl"))?,
                    long_term: Arc::new(LtmHarness::start(state.join("tools.toml"), Arc::new(InferenceCoordinator::new()), diagnostics::start(state.join("ltm-calls.jsonl"))?)?),
                };
                let listener = TcpListener::bind("127.0.0.1:0").await?;
                let address = listener.local_addr()?;
                let fetch = |request: &'static str| async {
                    let client = async {
                        let mut stream = TcpStream::connect(address).await?;
                        stream.write_all(request.as_bytes()).await?;
                        let mut response = String::new();
                        stream.read_to_string(&mut response).await?;
                        Ok::<_, anyhow::Error>(response)
                    };
                    let server = async {
                        let (stream, _) = listener.accept().await?;
                        handle_memory_explorer_request(stream, &explorer).await
                    };
                    let (response, ()) = tokio::try_join!(client, server)?;
                    Ok::<_, anyhow::Error>(response)
                };
                let response = fetch("GET /api/logs HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await?;
                let (_, body) = response.split_once("\r\n\r\n").context("Missing body")?;
                let page: Value = serde_json::from_str(body)?;
                assert_eq!(page["total"], 2);
                assert_eq!(page["entries"][0]["details"]["raw_body"], "Example payload");
                assert_eq!(page["entries"][1]["event"], "memory_update_failed");

                let response = fetch(
                    "GET /api/logs?scope=failures&q=endpoint HTTP/1.1\r\nHost: localhost\r\n\r\n",
                )
                .await?;
                let (_, body) = response.split_once("\r\n\r\n").context("Missing body")?;
                let page: Value = serde_json::from_str(body)?;
                assert_eq!(page["total"], 1);

                let response = fetch("GET /api/logs?scope=model_payloads HTTP/1.1\r\nHost: localhost\r\n\r\n").await?;
                let (_, body) = response.split_once("\r\n\r\n").context("Missing body")?;
                let page: Value = serde_json::from_str(body)?;
                assert_eq!(page["total"], 1);
                assert_eq!(page["entries"][0]["event"], "ltm_model_response_payload");

                let response = fetch("GET /api/logs HTTP/1.1\r\nHost: example.org\r\n\r\n").await?;
                assert!(response.starts_with("HTTP/1.1 403"));
                let response = fetch("POST /api/logs HTTP/1.1\r\nHost: localhost\r\n\r\n").await?;
                assert!(response.starts_with("HTTP/1.1 405"));

                let response = fetch("GET /logs HTTP/1.1\r\nHost: localhost\r\n\r\n").await?;
                assert!(response.contains("<h1>Memory logs</h1>"));
                let database = state.join("memory.db");
                vm_ltm::explorer_tree(database.clone()).await?;
                {
                    let db = rusqlite::Connection::open(database)?;
                    db.execute_batch(
                        "INSERT INTO ltm_facts(chat_id,source_seq_start,source_seq_end,fact_key,category,topic,content,
                            confidence,extraction_version,created_at_ms,status,clock_key,clock_stage)
                         VALUES ('fixture',0,1,'intent','goal_result','TV','Looking for a TV',1,5,1,'superseded','buy-tv','intent'),
                                ('fixture',1,2,'outcome','goal_result','TV','Bought a TV',1,5,2,'active','buy-tv','outcome');",
                    )?;
                }
                let response = fetch("GET /api/topic?key=buy-tv HTTP/1.1\r\nHost: localhost\r\n\r\n").await?;
                let (_, body) = response.split_once("\r\n\r\n").context("Missing body")?;
                let topic: Value = serde_json::from_str(body)?;
                assert_eq!(topic["versions"][0]["stage"], "outcome");
                assert_eq!(topic["versions"][0]["current"], true);
                assert_eq!(topic["versions"][1]["stage"], "intent");
                assert_eq!(topic["versions"][1]["current"], false);
                let progress = fetch("GET /api/ltm-progress HTTP/1.1\r\nHost: localhost\r\n\r\n").await?;
                assert!(progress.contains(r#""state":"disabled""#));
                let rejected = fetch("POST /api/logs/clear HTTP/1.1\r\nHost: localhost\r\nOrigin: http://example.org\r\n\r\n").await?;
                assert!(rejected.starts_with("HTTP/1.1 403"));
                let response = fetch("POST /api/logs/clear HTTP/1.1\r\nHost: localhost:18093\r\nOrigin: http://localhost:18093\r\n\r\n").await?;
                assert!(response.starts_with("HTTP/1.1 200"));
                let page = memory_log_page(&state, &Default::default())?;
                assert_eq!(page["total"], 0);
                assert!(fs::read_to_string(state.join("ltm-calls.jsonl"))?.contains("model_request_payload"));
                let trace = Trace::new(Some(explorer.diagnostics.clone()), None);
                trace.record("stm_model_response", || serde_json::json!({}));
                trace.record("model_request_payload", || serde_json::json!({"after_clear": true}));
                diagnostics::clear_memory(&explorer.diagnostics)?;
                assert_eq!(memory_log_page(&state, &Default::default())?["total"], 0);
                assert!(fs::read_to_string(state.join("diagnostics.jsonl"))?.contains("after_clear"));
                assert!(fs::read_to_string(state.join("diagnostics.previous.jsonl"))?.contains("model_request_payload"));
                Ok::<_, anyhow::Error>(())
            })
        })();
        fs::remove_dir_all(state)?;
        result
    }
}
