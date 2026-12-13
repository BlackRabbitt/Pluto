use super::*;
use serde_json::json;
use tokio::io::duplex;

#[tokio::test]
#[ignore = "requires a healthy local llama.cpp server and model to seed genuine verified rows"]
async fn verified_direct_answers_use_the_chat_service_without_a_chat_model() -> Result<()> {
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
    // There is no configured chat model. A supported response must bypass it.
    fs::write(&settings, "long_term_memory = true\n")?;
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
        let reply = ask(&service, q, None).await??;
        assert!(reply.contains(expected), "{q}: {reply}");
        if let Some(quote) = source {
            assert!(reply.contains(&format!("> {quote}")), "{reply}");
            assert!(reply.contains("Reference: "), "{reply}");
        } else {
            assert!(!reply.contains("Reference: "), "{reply}");
            assert!(!reply.contains("30 days"), "{reply}");
        }
        println!("DIRECT_PASS {}", json!({ "question": q, "reply":reply }));
    }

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
    println!("DIRECT_PASS pending newer correction");

    assert!(
        ask(&service, "Write a three-line poem", None)
            .await?
            .is_err()
    );
    fs::write(&settings, "long_term_memory = false\n")?;
    assert!(
        ask(&service, "What is the daily page deadline?", None)
            .await?
            .is_err()
    );
    println!("DIRECT_PASS unrelated requests and disabled LTM bypass the direct route");
    Ok(())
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
