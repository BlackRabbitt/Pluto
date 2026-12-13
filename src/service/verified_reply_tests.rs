use super::*;
use axum::{Json, Router, extract::State, routing::post};
use serde_json::Value;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::{io::duplex, net::TcpListener};

#[tokio::test]
#[ignore = "requires a healthy local llama.cpp server and model to seed genuine verified rows"]
async fn verified_memory_uses_the_main_model_in_chat() -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "pluto-direct-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    fs::create_dir(&dir)?;
    let result = run(&dir).await;
    fs::remove_dir_all(dir)?;
    result
}

async fn run(dir: &Path) -> Result<()> {
    let settings = dir.join("tools.toml");
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let router = Router::new()
        .route("/v1/chat/completions", post(main_model))
        .with_state(hits.clone());
    let mock = tokio::spawn(async move { axum::serve(listener, router).await });
    let _stop_when_done = AbortOnDrop(mock.abort_handle());
    let config = format!(
        "long_term_memory = true\n[models]\nmode = \"open_ai_compatible\"\n[models.openai]\nname = \"v1-chat-fixture\"\nurl = \"{url}\"\ncontext_limit = 4096\n"
    );
    fs::write(&settings, &config)?;
    let service = Arc::new(Service::open(dir)?);
    let mut deadline = ChatHistory::default();
    let mut retention = ChatHistory::default();
    let deadline_id = append(
        &service,
        &settings,
        &mut deadline,
        None,
        "The daily page deadline is 07:30 CET.",
    )
    .await?;
    let deadline_change = "Move the daily page deadline to 08:00 CET.";
    append(
        &service,
        &settings,
        &mut deadline,
        Some(&deadline_id),
        deadline_change,
    )
    .await?;
    let fern_id = append(
        &service,
        &settings,
        &mut retention,
        None,
        "I set Project Fern nightly snapshot retention to 17 days.",
    )
    .await?;
    let fern_change = "Correction: Project Fern nightly snapshot retention is 30 days, not 17.";
    append(
        &service,
        &settings,
        &mut retention,
        Some(&fern_id),
        fern_change,
    )
    .await?;
    append(
        &service,
        &settings,
        &mut retention,
        Some(&fern_id),
        "I retract the 30-day nightly snapshot retention setting for Project Fern.",
    )
    .await?;
    let birch_source = "I set Project Birch nightly snapshot retention to 21 days.";
    append(
        &service,
        &settings,
        &mut ChatHistory::default(),
        None,
        birch_source,
    )
    .await?;

    let cases = [
        (
            "What's the current daily page deadline?",
            "The daily page deadline is 08:00 CET.",
            Some(deadline_change),
        ),
        (
            "What was the daily page deadline before?",
            "The daily page deadline is 07:30 CET.",
            Some("The daily page deadline is 07:30 CET."),
        ),
        (
            "What is Project Birch nightly snapshot retention?",
            "Project Birch nightly snapshot retention is 21 days.",
            Some(birch_source),
        ),
        (
            "What is Project Fern nightly snapshot retention?",
            "I don't have a verified value",
            None,
        ),
        (
            "What was Project Fern nightly snapshot retention before?",
            "Project Fern nightly snapshot retention is 30 days.",
            Some(fern_change),
        ),
        (
            "What is Project Falcon nightly snapshot retention?",
            "I don't have a verified value",
            None,
        ),
        (
            "What is Project Birch log retention?",
            "I don't have a verified value",
            None,
        ),
        (
            "What was Project Birch nightly snapshot retention before?",
            "I don't have a verified previous value",
            None,
        ),
    ];
    for (q, expected, source) in cases {
        let count = hits.load(Ordering::SeqCst);
        let reply = ask(&service, q, None).await??;
        assert_eq!(hits.load(Ordering::SeqCst) - count, 1, "{q}");
        assert!(
            reply.starts_with("MODEL: "),
            "did not use model output: {reply}"
        );
        assert!(reply.contains(expected), "{q}: {reply}");
        if let Some(quote) = source {
            assert!(reply.contains("Reference: "), "{reply}");
            if quote != expected {
                assert!(
                    !reply.contains(quote),
                    "sent a raw archive quote to the model: {reply}"
                );
            }
        } else {
            assert!(!reply.contains("Reference: "), "{reply}");
            assert!(!reply.contains("30 days"), "{reply}");
        }
        println!(
            "MAIN_MODEL_PASS {}",
            json!({ "question": q, "reply":reply })
        );
    }

    let count = hits.load(Ordering::SeqCst);
    let paraphrase = ask(
        &service,
        "How long do we keep Project Birch's nightly snapshots around?",
        None,
    )
    .await??;
    assert!(paraphrase.contains("21 days"), "{paraphrase}");
    assert_eq!(
        hits.load(Ordering::SeqCst) - count,
        2,
        "initial chat plus recall result"
    );
    println!("MAIN_MODEL_PASS paraphrase uses the ordinary recall tool");

    // Save a newer correction to the same chat without letting LTM index it yet.
    let store = ChatStore::beside(&settings);
    let dl = store
        .entries()?
        .0
        .into_iter()
        .find(|row| ChatStore::chat_id(&row.path) == Some(deadline_id.as_str()))
        .context("deadline test chat")?;
    deadline.push("user", "Move the daily page deadline to 09:00 CET.".into());
    store.save(Some(&dl.path), &deadline)?;
    let pending = ask(
        &service,
        "What is the daily page deadline?",
        Some(&deadline_id),
    )
    .await??;
    assert!(pending.contains("hasn't finished indexing"), "{pending}");
    assert!(!pending.contains("08:00"), "{pending}");
    println!("MAIN_MODEL_PASS pending newer correction");

    assert_eq!(
        ask(&service, "Write a three-line poem", None).await??,
        "MODEL: Ordinary answer"
    );
    fs::write(
        &settings,
        config.replace("long_term_memory = true", "long_term_memory = false"),
    )?;
    assert_eq!(
        ask(&service, "What is the daily page deadline?", None).await??,
        "MODEL: Memory is disabled",
    );
    println!("MAIN_MODEL_PASS ordinary and LTM-disabled turns still use the model");
    Ok(())
}

struct AbortOnDrop(tokio::task::AbortHandle);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn main_model(State(hits): State<Arc<AtomicUsize>>, Json(body): Json<Value>) -> Json<Value> {
    hits.fetch_add(1, Ordering::SeqCst);
    let messages = body["messages"].as_array().expect("chat messages");
    let system = messages[0]["content"].as_str().expect("system prompt");
    let question = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .expect("user question");
    let has_recall = body["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|t| t["function"]["name"] == "recall_memory")
    });
    let tool = messages.iter().rev().find(|m| m["role"] == "tool");
    let starts = "Verified LTM lookup for this question";
    let block = system.split_once(starts).and_then(|(_, tail)| {
        tail.lines()
            .nth(1)
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
    });
    let choice = if let Some(v) = block {
        assert!(has_recall, "LTM evidence without tool");
        let text = match v["status"].as_str().unwrap() {
            "found" => {
                let prior = if v["previous"] == true {
                    "Previous verified value: "
                } else {
                    ""
                };
                assert!(v.get("quote").is_none(), "raw quote should remain local");
                format!(
                    "MODEL: {prior}{} Reference: {}",
                    v["verified_fact"].as_str().unwrap(),
                    v["source_reference"].as_str().unwrap()
                )
            }
            "pending" => "MODEL: A newer statement hasn't finished indexing.".into(),
            "missing" => if v["previous"] == true {
                "MODEL: I don't have a verified previous value."
            } else {
                "MODEL: I don't have a verified value."
            }
            .into(),
            x => panic!("unexpected status {x}"),
        };
        json!({"role":"assistant","content":text})
    } else if question.starts_with("How long do we keep") {
        assert!(has_recall);
        if let Some(tool) = tool {
            let text = tool["content"].as_str().expect("recall contents");
            assert!(
                text.contains("Project Birch nightly snapshot retention is 21 days."),
                "{text}"
            );
            json!({"role":"assistant","content":"MODEL: Project Birch keeps nightly snapshots for 21 days."})
        } else {
            json!({"role":"assistant","content":null,"tool_calls":[{"id":"recall1","type":"function",
                "function":{"name":"recall_memory","arguments":"{\"query\":\"Project Birch nightly snapshot retention\"}"}}]})
        }
    } else if question == "What is the daily page deadline?" {
        assert!(!has_recall, "LTM disabled should not supply tools");
        json!({"role":"assistant","content":"MODEL: Memory is disabled"})
    } else {
        assert!(
            !system.contains(starts),
            "ordinary prompt shouldn't have verified evidence"
        );
        json!({"role":"assistant","content":"MODEL: Ordinary answer"})
    };
    Json(
        json!({"choices":[{"index":0,"message":choice}],"usage":{"prompt_tokens":42,"completion_tokens":8}}),
    )
}

async fn append(
    service: &Service,
    settings: &Path,
    history: &mut ChatHistory,
    existing: Option<&str>,
    text: &str,
) -> Result<String> {
    let store = ChatStore::beside(settings);
    let path = existing
        .map(|id| {
            store
                .entries()?
                .0
                .into_iter()
                .find(|e| ChatStore::chat_id(&e.path) == Some(id))
                .map(|e| e.path)
                .context("could not find saved chat")
        })
        .transpose()?;
    history.push("user", text.into());
    let saved = store.save(path.as_deref(), history)?;
    let id = ChatStore::chat_id(&saved.path)
        .context("saved chat ID")?
        .to_owned();
    let n = history.messages().len();
    service.long_term.ingest(&saved.path, n);
    let at = std::time::Instant::now();
    loop {
        let ready = {
            let con = rusqlite::Connection::open(service.long_term.database_path())?;
            con.busy_timeout(Duration::from_millis(100))?;
            con.query_row(
                "SELECT coalesce((SELECT indexed_seq FROM ltm_bookmarks WHERE chat_id=?1),0)",
                [&id],
                |r| r.get::<_, i64>(0),
            )? >= i64::try_from(n)?
        };
        if ready {
            return Ok(id);
        }
        ensure!(
            at.elapsed() < Duration::from_secs(8),
            "did not ingest {text}"
        );
        // A previous job can still be leaving the bounded queue after its
        // bookmark commits. Re-submit this fixture instead of sleeping 30s for reconciliation.
        tokio::time::sleep(Duration::from_millis(50)).await;
        service.long_term.ingest(&saved.path, n);
    }
}

async fn ask(service: &Arc<Service>, prompt: &str, chat: Option<&str>) -> Result<Result<String>> {
    let (client, server) = duplex(64 * 1024);
    let (rx, mut tx) = tokio::io::split(client);
    let (input, mut output) = tokio::io::split(server);
    let service = service.clone();
    let worker = tokio::spawn(async move {
        service
            .handle_io(&mut BufReader::new(input), &mut output)
            .await;
    });
    let wire = json!({"type":"send_chat","prompt":prompt,"chat_id":chat});
    tx.write_all(format!("{wire}\n").as_bytes()).await?;
    let mut reader = BufReader::new(rx);
    let mut answer = None;
    while let Some(response) = tokio::time::timeout(
        Duration::from_secs(8),
        read_message::<Response>(&mut reader),
    )
    .await??
    {
        match response {
            Response::History { history, .. } => {
                if let Some((role, text)) = history.messages().last()
                    && role == "assistant"
                {
                    answer = Some(text.clone());
                }
            }
            Response::Error { message } => return Ok(Err(anyhow::anyhow!("{message}"))),
            Response::Complete => break,
            _ => {}
        }
    }
    worker.await?;
    Ok(answer.context("no assistant answer persisted"))
}
