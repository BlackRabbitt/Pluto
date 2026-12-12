use serde::Serialize;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 10_000_000;
static NEXT_TURN: AtomicU64 = AtomicU64::new(1);

pub fn memory_model_call_id() -> String {
    static NEXT_CALL: AtomicU64 = AtomicU64::new(1);
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let sequence = NEXT_CALL.fetch_add(1, Ordering::Relaxed);
    format!(
        "model-{}-{}-{sequence:016x}",
        std::process::id(),
        elapsed.as_nanos()
    )
}

pub fn is_memory_event(event: &str) -> bool {
    ["memory_", "stm_", "ltm_"]
        .iter()
        .any(|prefix| event.starts_with(prefix))
}

pub type LogSender = SyncSender<Entry>;

#[derive(Serialize)]
#[serde(untagged)]
pub enum Entry {
    Event(LogEvent),
    #[serde(skip_serializing)]
    ClearMemory(mpsc::Sender<io::Result<()>>),
}

pub fn clear_memory(log: &LogSender) -> io::Result<()> {
    let (reply, result) = mpsc::channel();
    log.send(Entry::ClearMemory(reply))
        .map_err(|_| io::Error::other("Diagnostics writer is unavailable"))?;
    result
        .recv()
        .map_err(|_| io::Error::other("Diagnostics writer stopped during clear"))?
}

#[derive(Serialize)]
pub struct LogEvent {
    unix_ms: u128,
    process: u32,
    turn: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_id: Option<String>,
    event: &'static str,
    details: Value,
}

#[derive(Default)]
pub struct Trace {
    sender: Option<LogSender>,
    turn: u64,
    chat_id: Option<String>,
    arguments: RandomState,
    capture_payloads: bool,
}

impl Trace {
    pub fn new(sender: Option<LogSender>, chat_id: Option<&str>) -> Self {
        Self {
            sender,
            turn: NEXT_TURN.fetch_add(1, Ordering::Relaxed),
            chat_id: chat_id.map(str::to_owned),
            arguments: RandomState::new(),
            capture_payloads: chat_id.is_some(),
        }
    }

    pub fn with_payload_capture(mut self, enabled: bool) -> Self {
        self.capture_payloads = enabled;
        self
    }

    pub fn fork_with_payload_capture(&self, enabled: bool) -> Self {
        Self {
            sender: self.sender.clone(),
            turn: self.turn,
            chat_id: self.chat_id.clone(),
            arguments: self.arguments.clone(),
            capture_payloads: enabled,
        }
    }

    pub fn record_payload(&self, event: &'static str, details: impl FnOnce() -> Value) {
        if self.capture_payloads {
            self.record(event, details);
        }
    }

    pub fn arguments_id(&self, raw: &str) -> u64 {
        self.arguments.hash_one(raw)
    }

    pub fn record(&self, event: &'static str, details: impl FnOnce() -> Value) {
        if let Some(sender) = &self.sender {
            let _ = sender.try_send(Entry::Event(LogEvent {
                unix_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis(),
                process: std::process::id(),
                turn: self.turn,
                chat_id: self.chat_id.clone(),
                event,
                details: details(),
            }));
        }
    }
}

pub fn start(path: PathBuf) -> io::Result<LogSender> {
    let (sender, receiver) = mpsc::sync_channel::<Entry>(256);
    std::thread::Builder::new()
        .name("pluto-diagnostics".into())
        .spawn(move || {
            let mut log = None;
            for command in receiver {
                match command {
                    Entry::Event(entry) => {
                        if let Err(error) = append(&path, &mut log, &entry) {
                            eprintln!("Pluto could not write diagnostics: {error}");
                            break;
                        }
                    }
                    Entry::ClearMemory(reply) => {
                        // Reopen the current file after its atomic replacement, with the new size.
                        log = None;
                        let result = clear_memory_file(&path.with_extension("previous.jsonl"))
                            .and_then(|()| clear_memory_file(&path));
                        let _ = reply.send(result);
                    }
                }
            }
        })?;
    Ok(sender)
}

fn clear_memory_file(path: &Path) -> io::Result<()> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut retained = Vec::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let memory = serde_json::from_slice::<Value>(line)
            .is_ok_and(|entry| entry["event"].as_str().is_some_and(is_memory_event));
        if !memory {
            retained.extend_from_slice(line);
        }
    }
    if retained.len() == bytes.len() {
        return Ok(());
    }
    if retained.is_empty() {
        return fs::remove_file(path);
    }
    let temporary = path.with_extension(format!("{}.tmp", memory_model_call_id()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&temporary)?.write_all(&retained)?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn append(path: &Path, log: &mut Option<(File, u64)>, entry: &LogEvent) -> io::Result<()> {
    let mut line = serde_json::to_vec(entry)?;
    if line.len() >= MAX_LOG_BYTES as usize {
        line = serde_json::to_vec(&LogEvent {
            details: serde_json::json!({"request": entry.details["request"], "payload_omitted": "exceeds log size limit"}),
            chat_id: entry.chat_id.clone(),
            ..*entry
        })?;
    }
    line.push(b'\n');
    if log.is_none() {
        fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))?;
        let file = open(path)?;
        let bytes = file.metadata()?.len();
        *log = Some((file, bytes));
    }
    let (file, bytes) = log.as_mut().expect("log is open");
    if *bytes + line.len() as u64 > MAX_LOG_BYTES {
        fs::rename(path, path.with_extension("previous.jsonl"))?;
        *file = open(path)?;
        *bytes = 0;
    }
    file.write_all(&line)?;
    *bytes += line.len() as u64;
    Ok(())
}

fn open(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    #[test]
    fn saved_chat_traces_capture_payloads_by_default() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let trace = Trace::new(Some(sender.clone()), Some("1234-7-1"));
        trace.record_payload("model_request_payload", || json!({"request": 1}));
        let Entry::Event(entry) = receiver.try_recv().expect("saved chat payload") else {
            panic!("expected append");
        };
        assert_eq!(entry.chat_id.as_deref(), Some("1234-7-1"));
        assert_eq!(entry.details["request"], 1);

        Trace::new(Some(sender), None).record_payload("model_request_payload", || {
            panic!("a trace without a chat must skip payload capture")
        });
    }

    #[test]
    fn background_writer_records_events_and_rotates_a_full_log() -> anyhow::Result<()> {
        let directory = std::env::temp_dir().join(format!("pluto-log-test-{}", std::process::id()));
        fs::create_dir(&directory)?;
        let path = directory.join("agent-debug.jsonl");
        let result = (|| {
            File::create(&path)?.set_len(MAX_LOG_BYTES)?;
            let trace = Trace::new(Some(start(path.clone())?), Some("1234-7-1"));
            trace.record("tool_finished", || json!({"call": 1}));
            drop(trace);

            let deadline = Instant::now() + Duration::from_secs(3);
            let line = loop {
                if let Ok(line) = fs::read_to_string(&path)
                    && line.ends_with('\n')
                {
                    break line;
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "Diagnostic event was not written"
                );
                std::thread::sleep(Duration::from_millis(10));
            };
            let entry: Value = serde_json::from_str(&line)?;
            assert_eq!(entry["event"], "tool_finished");
            assert_eq!(entry["chat_id"], "1234-7-1");
            assert_eq!(entry["details"]["call"], 1);
            assert_eq!(
                fs::metadata(path.with_extension("previous.jsonl"))?.len(),
                MAX_LOG_BYTES
            );
            anyhow::Ok(())
        })();
        fs::remove_dir_all(directory)?;
        result
    }
}
