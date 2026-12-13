//! Identical questions for raw search, active facts and clock-first retrieval.
use super::*;

#[derive(Deserialize)]
struct Case {
    name: String,
    messages: Vec<(String, String, String)>,
    questions: Vec<Question>,
}
#[derive(Deserialize)]
struct Question {
    query: String,
    expected: Vec<usize>,
    avoid: Vec<usize>,
    terms: Vec<String>,
}

async fn live_import(f: &mut Fixture, case: &Case) -> Result<()> {
    let settings = f.root.join("tools.toml");
    std::fs::write(&settings, "long_term_memory = true\n")?;
    let log = diagnostics::start(f.root.join("live.log"))?;
    let trace = Trace::new(Some(log.clone()), Some("eval")).with_payload_capture(false);
    let mut history = ChatHistory::default();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()?;
    let inference = InferenceCoordinator::new();
    let capture = Arc::new(StdMutex::new(BTreeSet::new()));
    for (i, (_, _, text)) in case.messages.iter().enumerate() {
        history.push("user", text.clone());
        let sources = render_sources(&history, "eval", i, i + 1);
        let chunks = render_source_chunks(&sources);
        f.store.store_sources("eval", i + 1, sources)?;
        let mut facts = vec![];
        for chunk in chunks {
            let result = extract(
                &settings,
                &client,
                &inference,
                "eval",
                MessageContext::full(history.messages()),
                &chunk,
                &trace,
                &capture,
            )
            .await?;
            let Extraction::Facts(found) = result else {
                anyhow::bail!("extraction unavailable for message {i}")
            };
            facts.extend(found);
        }
        f.store
            .commit_batch("eval", i, i + 1, facts, i + 1, vec![])?;
        tick(
            &f.db,
            &client,
            &inference,
            &log,
            &StdMutex::new(LtmProgress::Idle),
        )
        .await?;
    }
    for _ in 0..case.messages.len() * 3 {
        if f.count("consolidate_after_ms IS NOT NULL")? == 0
            && synthesis::next(&f.store.connection, i64::MAX)?.is_none()
        {
            return Ok(());
        }
        tick(
            &f.db,
            &client,
            &inference,
            &log,
            &StdMutex::new(LtmProgress::Idle),
        )
        .await?;
    }
    anyhow::bail!("pending or deferred work in {}", case.name)
}

async fn evaluate(live: bool) -> Result<()> {
    let data = match std::env::var_os("PLUTO_MEMORY_CASES") {
        Some(path) => std::fs::read_to_string(path)?,
        None => include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/memory_cases.json"
        ))
        .into(),
    };
    let cases: Vec<Case> = serde_json::from_str(&data)?;
    let mut totals = [[0usize; 3]; 3];
    let mut count = 0;
    for case in cases {
        let mut f = Fixture::new("eval")?;
        if live {
            live_import(&mut f, &case).await?
        } else {
            let rows = case
                .messages
                .iter()
                .enumerate()
                .map(|(i, (topic, key, text))| {
                    (
                        100 + i as i64,
                        "user",
                        text.as_str(),
                        topic.as_str(),
                        key.as_str(),
                        topic.as_str(),
                    )
                })
                .collect::<Vec<_>>();
            f.import("eval", &rows)?;
            for _ in 0..rows.len() * 3 {
                if f.store
                    .consolidate_once(chrono::Utc::now().timestamp_millis())?
                    .is_none()
                {
                    break;
                }
            }
            ensure!(
                f.count("consolidate_after_ms IS NOT NULL")? == 0,
                "queue did not settle"
            );
        }
        let store = LtmStore::open(&f.db)?;
        for q in case.questions {
            ensure!(
                !q.expected.is_empty()
                    && !q.query.is_empty()
                    && q.expected
                        .iter()
                        .chain(&q.avoid)
                        .all(|i| *i < case.messages.len())
                    && !q.expected.iter().any(|i| q.avoid.contains(i)),
                "invalid case {}",
                case.name
            );
            count += 1;
            for (method, label) in ["raw", "flat", "clock"].iter().enumerate() {
                let started = Instant::now();
                let mut refs = vec![];
                let mut text = String::new();
                let mut depth = 0;
                if method == 2
                    && let Some(hit) = store.clock_recall_inner(&q.query, None, 1)?.pop()
                {
                    refs = hit.source_references;
                    text = hit.content;
                    depth = hit.depth;
                }
                if method >= 1
                    && refs.is_empty()
                    && let Some(hit) = store
                        .search_at_depth(&q.query, None, None, 1, false, true)?
                        .pop()
                {
                    refs = hit.evidence.into_iter().map(|e| e.source_ref).collect();
                    text = hit.content;
                }
                if refs.is_empty()
                    && let Some(hit) = store.search_sources(&q.query, 1)?.pop()
                {
                    refs.push(hit.source_ref);
                    text = hit.preview;
                }
                let latency = started.elapsed().as_micros();
                let has = |i: &usize| refs.contains(&format!("eval:message:{i}"));
                let evidence = q.expected.iter().all(has);
                let mixed = q.avoid.iter().any(has);
                let answer = q
                    .terms
                    .iter()
                    .all(|term| text.to_lowercase().contains(&term.to_lowercase()));
                for (n, pass) in totals[method].iter_mut().zip([evidence, mixed, answer]) {
                    *n += usize::from(pass)
                }
                println!(
                    "CLOCK_CASE {}",
                    json!({"case":case.name,"query":q.query,"method":label,"depth":depth,"all_evidence":evidence,"contaminated":mixed,"terms_present":answer,"lookup_us":latency})
                );
            }
        }
    }
    ensure!(count > 0, "empty evaluation");
    for (method, [all, mixed, terms]) in ["raw", "flat", "clock"].iter().zip(totals) {
        println!(
            "CLOCK_SCORE {}",
            json!({"live":live,"method":method,"questions":count,"all_evidence":all,"contaminated":mixed,"terms_present":terms})
        );
    }
    if !live && std::env::var_os("PLUTO_MEMORY_CASES").is_none() {
        ensure!(totals[2] == [count, 0, count], "clock evidence regression");
    }
    Ok(())
}

#[tokio::test]
async fn clock_eval_offline() -> Result<()> {
    evaluate(false).await
}

#[tokio::test]
#[ignore = "requires local Pluto memory server on port 18092"]
async fn clock_eval_live() -> Result<()> {
    evaluate(true).await
}
