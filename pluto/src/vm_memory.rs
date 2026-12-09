use crate::vm_jobs::Job as GoalJob;
use anyhow::{Context, Result, ensure};
use pluto::{
    api::{MemoryDiagnostics, MemoryServerStatus, MemorySnapshot},
    diagnostics::Trace,
    history::ChatStore,
    tools::Config,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    process::Child,
    sync::{mpsc, watch},
};

const SETUP: &str = "/usr/local/libexec/pluto-setup-memory";
const CHECKPOINT: &str = "/var/lib/pluto/memory/LFM2.5-350M-QAD-Q4_0.gguf";
const ENDPOINT: &str = "http://127.0.0.1:18092";
const INPUT_BUDGET: usize = 1_638; // 30% for memory and events, 10% for framing.
const SUMMARY_BUDGET: usize = 896;
const FOREGROUND_BUDGET_TOKENS: usize = 1_000;
const MAX_BATCH: usize = 3;
const EVENT_BYTES: usize = 4_096;
const PROMPT: &str = "Update short-term memory. A user's correction replaces an earlier instruction. \
    Keep the new value and the original trigger as one rule for future turns. Tool results describe past actions. \
    Keep project decisions and open work. Output only the updated memory, up to 200 words.";

#[derive(Default)]
struct SharedSnapshot {
    text: String,
    rendered: String,
    rendered_tokens: usize,
    through_seq_by_chat: BTreeMap<String, usize>,
}

impl SharedSnapshot {
    fn bookmark(&self, chat_id: &str) -> usize {
        self.through_seq_by_chat.get(chat_id).copied().unwrap_or(0)
    }
}

enum Source {
    Chat(PathBuf),
    GoalRun(PathBuf),
}

struct Job {
    chat_id: String,
    source: Source,
    through_seq: usize,
    queued_at: Instant,
    trace: Arc<Trace>,
}

type PublishedSnapshot = Arc<Mutex<Arc<SharedSnapshot>>>;

pub(crate) struct MemoryHarness {
    published: PublishedSnapshot,
    queue: mpsc::Sender<Job>,
    enabled: watch::Sender<bool>,
    client: reqwest::Client,
    starting: Arc<AtomicBool>,
}

impl MemoryHarness {
    pub(crate) fn start(settings: PathBuf) -> Result<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .build()?;
        let (queue, mut incoming) = mpsc::channel::<Job>(8);
        let (enabled, mut desired) = watch::channel(
            Config::load_from(&settings).is_ok_and(|config| config.short_term_memory),
        );
        let published = PublishedSnapshot::default();
        let worker_snapshot = published.clone();
        let managed =
            settings == Path::new("/var/lib/pluto/tools.toml") && Path::new(SETUP).is_file();
        let starting = Arc::new(AtomicBool::new(false));
        let worker_starting = starting.clone();
        let worker_client = client.clone();
        tokio::spawn(async move {
            let client = worker_client;
            let mut server = None;
            let mut start_requested = *desired.borrow_and_update();
            loop {
                if managed && start_requested {
                    tokio::select! {
                        biased;
                        changed = desired.changed() => {
                            if changed.is_err() { break; }
                            start_requested = *desired.borrow_and_update();
                            continue;
                        }
                        result = ensure_runtime(&client, &mut server, &worker_starting) => {
                            if let Err(error) = result {
                                eprintln!("Short-term memory setup deferred: {error:#}");
                            }
                        }
                    }
                }
                tokio::select! {
                    biased;
                    changed = desired.changed() => {
                        if changed.is_err() { break; }
                        start_requested = *desired.borrow_and_update();
                        if !start_requested && let Some(mut child) = server.take() {
                            let _ = child.kill().await;
                        }
                    }
                    item = incoming.recv() => {
                        let Some(job) = item else { break; };
                        start_requested = false;
                        if *desired.borrow() {
                            let interrupted_state = desired.clone();
                            let update = async {
                                if managed && let Err(error) = ensure_runtime(&client, &mut server, &worker_starting).await {
                                    job.trace.record("memory_runtime_failed", || json!({
                                        "requested_bookmark": job.through_seq,
                                    }));
                                    return Err(error);
                                }
                                process(&settings, &client, &worker_snapshot, &job, &interrupted_state).await
                            };
                            // Leave a toggle notification pending for the outer loop.
                            let mut interrupted = desired.clone();
                            tokio::select! {
                                biased;
                                _ = interrupted.changed() => {}
                                result = update => {
                                    if let Err(error) = result {
                                        record_update_failure(&worker_snapshot, &job, &error);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        Ok(Self {
            published,
            queue,
            enabled,
            client,
            starting,
        })
    }

    pub(crate) async fn diagnostics(&self, chat_id: &str) -> MemoryDiagnostics {
        let server = if !*self.enabled.borrow() {
            MemoryServerStatus::Disabled
        } else if self.starting.load(Ordering::Relaxed) {
            MemoryServerStatus::Starting
        } else if runtime_ready(&self.client).await {
            MemoryServerStatus::Running
        } else {
            MemoryServerStatus::Unavailable
        };
        let snapshot = if matches!(server, MemoryServerStatus::Disabled) {
            None
        } else {
            let snapshot = get_snapshot(&self.published);
            (!snapshot.text.is_empty()).then(|| MemorySnapshot {
                through_seq: snapshot.bookmark(chat_id),
                through_seq_by_chat: snapshot.through_seq_by_chat.clone(),
                text: snapshot.text.clone(),
            })
        };
        MemoryDiagnostics { server, snapshot }
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.enabled.send_if_modified(|current| {
            let changed = *current != enabled;
            *current = enabled;
            changed
        });
        if !enabled {
            self.clear();
        }
    }

    pub(crate) fn ingest(&self, path: &Path, through_seq: usize, trace: &Arc<Trace>) {
        if through_seq > 0
            && let Some(chat_id) = ChatStore::chat_id(path)
        {
            self.enqueue(
                chat_id.into(),
                Source::Chat(path.into()),
                through_seq,
                trace,
            );
        }
    }

    pub(crate) async fn ingest_goal(&self, chat_id: String, path: PathBuf, trace: &Arc<Trace>) {
        // Completed goals have no next turn to recover a notification dropped under load.
        let job = Job {
            chat_id,
            source: Source::GoalRun(path),
            through_seq: 2,
            queued_at: Instant::now(),
            trace: Arc::clone(trace),
        };
        let status = if self.queue.send(job).await.is_ok() {
            "queued"
        } else {
            "worker_unavailable"
        };
        record_queue(trace, 2, status);
    }

    fn enqueue(&self, chat_id: String, source: Source, through_seq: usize, trace: &Arc<Trace>) {
        // The saved chat is the backlog. A full notification queue can catch up on
        // the next turn without allocating a second copy of the pending events.
        let result = self.queue.try_send(Job {
            chat_id,
            source,
            through_seq,
            queued_at: Instant::now(),
            trace: Arc::clone(trace),
        });
        let status = match result {
            Ok(()) => "queued",
            Err(mpsc::error::TrySendError::Full(_)) => "queue_full",
            Err(mpsc::error::TrySendError::Closed(_)) => "worker_unavailable",
        };
        record_queue(trace, through_seq, status);
    }

    pub(crate) fn clear(&self) {
        *self.published.lock().unwrap() = Arc::default();
    }

    pub(crate) fn read(
        &self,
        chat_id: &str,
        active_seq: usize,
        context_limit: u32,
        trace: &Trace,
    ) -> Option<(usize, String)> {
        let snapshot = get_snapshot(&self.published);
        let bookmark = snapshot.bookmark(chat_id);
        let status = if snapshot.text.is_empty() {
            "no_snapshot"
        } else if bookmark >= active_seq {
            "snapshot_covers_current_message"
        } else if snapshot.rendered_tokens > FOREGROUND_BUDGET_TOKENS {
            "over_budget"
        } else {
            "used"
        };
        trace.record("memory_context", || json!({
            "status": status,
            "bookmark": bookmark,
            "active_user_index": active_seq,
            "raw_message_count": if status == "used" { active_seq - bookmark } else { active_seq },
            "rendered_bytes": snapshot.rendered.len(),
            "rendered_tokens": snapshot.rendered_tokens,
            "context_limit_tokens": context_limit,
            "budget_tokens": FOREGROUND_BUDGET_TOKENS,
            "budget_source": "fixed",
            "budget_tokenizer": "stm_model",
        }));
        (status == "used").then(|| (bookmark, snapshot.rendered.clone()))
    }
}

fn record_queue(trace: &Trace, through_seq: usize, status: &str) {
    trace.record("memory_queue", || {
        json!({
            "status": status,
            "requested_bookmark": through_seq,
        })
    });
}

fn record_update_failure(published: &PublishedSnapshot, job: &Job, error: &anyhow::Error) {
    let http_error = error.downcast_ref::<reqwest::Error>();
    let reason = match http_error {
        Some(error) if error.is_timeout() => "timeout",
        Some(error) if error.is_connect() => "endpoint_unavailable",
        Some(error) if error.is_status() => "endpoint_http_error",
        Some(error) if error.is_decode() => "invalid_endpoint_response",
        Some(_) => "endpoint_request_failed",
        None => "update_failed",
    };
    let bookmark = get_snapshot(published).bookmark(&job.chat_id);
    job.trace.record("memory_update_failed", || json!({
        "reason": reason,
        "http_status": http_error.and_then(reqwest::Error::status).map(|status| status.as_u16()),
        "bookmark": bookmark,
        "requested_bookmark": job.through_seq,
    }));
}

struct Starting<'a>(&'a AtomicBool);
impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

async fn runtime_ready(client: &reqwest::Client) -> bool {
    client
        .get(format!("{ENDPOINT}/health"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

async fn ensure_runtime(
    client: &reqwest::Client,
    server: &mut Option<Child>,
    starting: &AtomicBool,
) -> Result<()> {
    if let Some(child) = server
        && child.try_wait()?.is_none()
    {
        return Ok(());
    }
    starting.store(true, Ordering::Relaxed);
    let _starting = Starting(starting);
    let status = tokio::time::timeout(
        Duration::from_secs(360),
        tokio::process::Command::new(SETUP)
            .kill_on_drop(true)
            .status(),
    )
    .await
    .context("Timed out provisioning the memory model")?
    .context("Could not run memory model setup")?;
    ensure!(status.success(), "Memory model setup returned {status}");
    ensure!(
        tokio::net::TcpStream::connect("127.0.0.1:18092")
            .await
            .is_err(),
        "The guest memory endpoint port is already in use"
    );

    let mut command = tokio::process::Command::new("/usr/bin/llama-server");
    command
        .args([
            "-m",
            CHECKPOINT,
            "--host",
            "127.0.0.1",
            "--port",
            "18092",
            "-ngl",
            "0",
            "-t",
            "1",
            "-tb",
            "1",
            "-c",
            "4096",
            "-np",
            "1",
            "--no-warmup",
            "--no-context-shift",
            "--cache-ram",
            "0",
        ])
        .kill_on_drop(true);
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id();
        // Keep a server started by OpenRC's Pluto service from surviving a service restart.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().context("Could not start llama-server")?;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("llama-server exited during startup with {status}");
            }
            if runtime_ready(client).await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("Timed out waiting for llama-server to load the memory model")??;
    *server = Some(child);
    Ok(())
}

fn get_snapshot(published: &PublishedSnapshot) -> Arc<SharedSnapshot> {
    published.lock().unwrap().clone()
}

async fn process(
    settings: &Path,
    client: &reqwest::Client,
    published: &PublishedSnapshot,
    job: &Job,
    enabled: &watch::Receiver<bool>,
) -> Result<()> {
    if !Config::load_from(settings)?.short_term_memory {
        return Ok(());
    }
    let history = match &job.source {
        Source::Chat(path) => ChatStore::beside(settings).read(path)?,
        Source::GoalRun(path) => GoalJob::from_path(path)?.chat_history()?,
    };
    let end = history.messages().len().min(job.through_seq);
    let mut snapshot = get_snapshot(published);
    let mut bookmark = snapshot.bookmark(&job.chat_id);
    if bookmark >= end {
        return Ok(());
    }
    job.trace.record("memory_update_started", || {
        json!({
            "bookmark": bookmark,
            "requested_bookmark": end,
            "queue_wait_ms": job.queued_at.elapsed().as_millis(),
        })
    });
    while bookmark < end {
        let started_at = Instant::now();
        let start = bookmark;
        let mut count = (end - start).min(MAX_BATCH);
        let mut excerpt_bytes = EVENT_BYTES;
        let mut recent_start = start.saturating_sub(2);
        let tokens = loop {
            let recent = history.messages()[recent_start..start]
                .iter()
                .map(|(role, content)| format!("{role}: {}", excerpt(content, 1_024)))
                .collect::<Vec<_>>()
                .join("\n");
            let recent = if recent.is_empty() { "(none)" } else { &recent };
            let mut events = String::new();
            let mut tool_results = String::new();
            for (offset, (role, content)) in
                history.messages()[start..start + count].iter().enumerate()
            {
                if offset > 0 {
                    events.push('\n');
                }
                write!(events, "{role}: {}", excerpt(content, excerpt_bytes))?;
                for run in history
                    .tool_runs_at(start + offset)
                    .iter()
                    .filter(|run| {
                        run.tool != "terminal"
                            || run.status != pluto::history::ToolRunStatus::Succeeded
                    })
                    .take(4)
                {
                    if tool_results.is_empty() {
                        tool_results.push_str("PAST TOOL RESULTS:\n");
                    }
                    let result = run.result.to_string();
                    writeln!(
                        tool_results,
                        "{} {} ({}): {}",
                        run.tool,
                        run.action,
                        match run.status {
                            pluto::history::ToolRunStatus::Succeeded => "succeeded",
                            pluto::history::ToolRunStatus::Failed => "failed",
                            pluto::history::ToolRunStatus::Skipped => "skipped",
                        },
                        excerpt(&result, excerpt_bytes / 8),
                    )?;
                }
            }
            if !tool_results.is_empty() {
                tool_results.push('\n');
            }
            let previous = if snapshot.text.is_empty() {
                "(empty)"
            } else {
                &snapshot.text
            };
            let data = format!(
                "PREVIOUS MEMORY:\n{previous}\n\nRECENT CONTEXT:\n{recent}\n\n{tool_results}NEW CONVERSATION:\n{events}\n\nWrite the updated memory. Apply the latest corrections from the new conversation."
            ).replace('<', r"\u003c");
            let prompt = format!(
                "<|startoftext|><|im_start|>system\n{PROMPT}<|im_end|>\n<|im_start|>user\n{data}<|im_end|>\n<|im_start|>assistant\n"
            );
            let tokens = tokenize(client, &prompt, true).await?;
            if tokens.len() <= INPUT_BUDGET {
                break tokens;
            }
            if count > 1 {
                count -= 1;
            } else if recent_start < start {
                recent_start += 1;
            } else {
                ensure!(
                    excerpt_bytes > 128,
                    "Memory event does not fit the input budget"
                );
                excerpt_bytes /= 2;
            }
        };
        let input_tokens = tokens.len();
        let response = request(
            client,
            "/completion",
            json!({
                "prompt": tokens,
                "n_predict": SUMMARY_BUDGET,
                "temperature": 0,
                "cache_prompt": false,
                "stream": false,
                "stop": ["<|im_end|>"]
            }),
        )
        .await?;
        ensure!(
            response["stopped_limit"] != true
                && response["truncated"] != true
                && response["stop_type"] != "limit",
            "Local memory model truncated the summary"
        );
        let text = response["content"].as_str().unwrap_or_default().trim();
        ensure!(
            !text.is_empty() && text.len() <= EVENT_BYTES,
            "Invalid local memory summary"
        );
        if !Config::load_from(settings)?.short_term_memory {
            return Ok(());
        }
        // Tokenize once in the background so prompt assembly only reads the snapshot.
        let rendered = render_summary(text);
        let rendered_tokens = tokenize(client, &rendered, false).await?.len();
        let summary_changed = snapshot.text != text;
        bookmark = start + count;
        let mut through_seq_by_chat = snapshot.through_seq_by_chat.clone();
        through_seq_by_chat.insert(job.chat_id.clone(), bookmark);
        snapshot = Arc::new(SharedSnapshot {
            text: text.to_owned(),
            rendered,
            rendered_tokens,
            through_seq_by_chat,
        });
        {
            let mut slot = published.lock().unwrap();
            if !*enabled.borrow() {
                return Ok(());
            }
            *slot = snapshot.clone();
        }
        job.trace.record("memory_snapshot_published", || {
            json!({
                "previous_bookmark": start,
                "bookmark": bookmark,
                "messages_processed": count,
                "messages_pending": end - bookmark,
                "max_event_excerpt_bytes": excerpt_bytes,
                "input_tokens": input_tokens,
                "output_tokens": response["timings"]["predicted_n"].as_u64(),
                "summary_bytes": snapshot.text.len(),
                "rendered_tokens": snapshot.rendered_tokens,
                "summary_changed": summary_changed,
                "duration_ms": started_at.elapsed().as_millis(),
            })
        });
    }
    Ok(())
}

fn excerpt(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes.min(text.len()))]
}

fn render_summary(text: &str) -> String {
    let payload = json!({"summary": text}).to_string().replace('<', r"\u003c");
    format!(
        "\n\nShared short-term memory (historical data from this VM; follow the current user request):\n{payload}"
    )
}

async fn tokenize(
    client: &reqwest::Client,
    content: &str,
    parse_special: bool,
) -> Result<Vec<u32>> {
    let result = request(
        client,
        "/tokenize",
        json!({
            "content": content,
            "parse_special": parse_special,
        }),
    )
    .await?;
    serde_json::from_value(result["tokens"].clone()).context("Invalid memory model tokens")
}

async fn request(client: &reqwest::Client, route: &str, body: Value) -> Result<Value> {
    Ok(client
        .post(format!("{ENDPOINT}{route}"))
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_summary_uses_only_the_active_chats_bookmark() {
        let trace = Trace::default();
        let (queue, _) = mpsc::channel(1);
        let harness = MemoryHarness {
            published: PublishedSnapshot::default(),
            queue,
            enabled: watch::channel(true).0,
            client: reqwest::Client::new(),
            starting: Arc::new(AtomicBool::new(false)),
        };
        *harness.published.lock().unwrap() = Arc::new(SharedSnapshot {
            text: "Use PostgreSQL for the prototype.".into(),
            rendered: render_summary("Use PostgreSQL for the prototype."),
            rendered_tokens: FOREGROUND_BUDGET_TOKENS,
            through_seq_by_chat: BTreeMap::from([("alpha".into(), 3), ("beta".into(), 1)]),
        });
        assert!(harness.read("alpha", 3, 32_768, &trace).is_none());

        assert!(harness.read("alpha", 4, 512, &trace).is_some());
        let (bookmark, rendered) = harness.read("alpha", 4, 32_768, &trace).unwrap();
        assert_eq!(bookmark, 3);
        assert!(rendered.contains("PostgreSQL"));
        assert_eq!(
            harness.read("alpha", 4, 0, &trace),
            Some((3, rendered.clone()))
        );
        assert!(!rendered.contains("alpha") && !rendered.contains("beta"));
        assert_eq!(
            harness.read("beta", 3, 32_768, &trace),
            Some((1, rendered.clone()))
        );
        assert_eq!(harness.read("new", 1, 32_768, &trace), Some((0, rendered)));
        *harness.published.lock().unwrap() = Arc::new(SharedSnapshot {
            text: "Oversized".into(),
            rendered: render_summary("Oversized"),
            rendered_tokens: FOREGROUND_BUDGET_TOKENS + 1,
            through_seq_by_chat: BTreeMap::from([("alpha".into(), 3)]),
        });
        assert!(harness.read("alpha", 4, 0, &trace).is_none());
        assert!(harness.read("alpha", 4, 32_768, &trace).is_none());
        assert!(harness.read("alpha", 4, 65_536, &trace).is_none());
        harness.clear();
        assert!(harness.read("alpha", 4, 32_768, &trace).is_none());
    }
}
