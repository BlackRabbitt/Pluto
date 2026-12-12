use anyhow::{Context, Result};
use pluto::{
    diagnostics::{self, LogSender},
    memory::long_term::{self, LtmHarness},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

pub(super) async fn start(state: PathBuf, long_term: Arc<LtmHarness>, diagnostics: LogSender) {
    let explorer = Arc::new(MemoryExplorer {
        database: long_term.database_path(),
        state,
        long_term,
        diagnostics,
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
            "/" => MemoryHttpResponse::html(include_bytes!("../memory/ui/explorer.html")),
            "/logs" => MemoryHttpResponse::html(include_bytes!("../memory/ui/logs.html")),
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
                let tree = long_term::explorer_tree(database.to_owned()).await?;
                MemoryHttpResponse::json(&tree)?
            }
            "/api/topic" => match parameters.get("key") {
                Some(key) if !key.is_empty() && key.chars().count() <= 128 => {
                    let offset = parameters
                        .get("offset")
                        .and_then(|value| value.parse::<u32>().ok())
                        .unwrap_or_default();
                    let detail =
                        long_term::clock_topic(database.to_owned(), key.clone(), offset as usize)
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
                let sources = long_term::list_sources(database.to_owned(), offset, 30).await?;
                MemoryHttpResponse::json(&sources)?
            }
            "/api/search" => {
                let query = parameters.get("q").cloned().unwrap_or_default();
                if query.trim().is_empty() || query.chars().count() > 256 {
                    MemoryHttpResponse::error("Search needs 1 to 256 characters.")?
                } else {
                    let facts =
                        long_term::search_explorer(database.to_owned(), query.clone(), 10).await?;
                    let sources = long_term::search_sources(database.to_owned(), query, 5).await?;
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
                            let node =
                                long_term::recall_node(database.to_owned(), node_id, query, 10)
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
                    match long_term::source_detail(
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

#[cfg(test)]
mod memory_log_tests {
    use super::*;
    use pluto::{diagnostics::Trace, memory::inference::InferenceCoordinator};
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
                long_term::explorer_tree(database.clone()).await?;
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
