//! Integration check for source readiness while the fact worker cannot make progress.
use anyhow::{Context, Result, ensure};
use pluto::{
    diagnostics,
    history::{ChatHistory, ChatStore},
    memory::{inference::InferenceCoordinator, long_term::LtmHarness},
    tools::{Config, ToolSet},
};
use rusqlite::Connection;
use serde_json::json;
use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

fn bookmarks(path: &Path, id: &str) -> Result<(usize, usize)> {
    let c = Connection::open(path)?;
    let (archive, facts) = c.query_row(
        "SELECT coalesce((SELECT indexed_seq FROM ltm_source_bookmarks WHERE chat_id=?1),0),
                coalesce((SELECT indexed_seq FROM ltm_bookmarks WHERE chat_id=?1),0)",
        [id],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    )?;
    Ok((archive.try_into()?, facts.try_into()?))
}

async fn wait_for_source(path: &Path, id: &str) -> Result<Duration> {
    let started = Instant::now();
    loop {
        if bookmarks(path, id)?.0 >= 1 {
            return Ok(started.elapsed());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(3),
            "source {id} not searchable within three seconds"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn new_chat_is_searchable_while_first_chat_cannot_extract() -> Result<()> {
    let d = std::env::temp_dir().join(format!(
        "pluto-archive-lane-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    fs::create_dir(&d)?;
    let result = async {
        let settings = d.join("tools.toml");
        fs::write(&settings, "long_term_memory = true\n")?;
        let chats = ChatStore::beside(&settings);
        let gate = Arc::new(InferenceCoordinator::new());
        let _hold = gate.acquire_stm().await?;
        let log = diagnostics::start(d.join("memory.jsonl"))?;
        let ltm = LtmHarness::start(settings, gate, log)?;
        let db = ltm.database_path();
        let mut h = ChatHistory::default();
        h.push("user", "I bought the Scarlet Saffron telescope.".into());
        let first = chats.save(None, &h)?;
        let first_id = ChatStore::chat_id(&first.path).context("first chat ID")?;
        ltm.ingest(&first.path, 1);
        wait_for_source(&db, first_id).await?;
        // Ensure the extraction queue has picked a job and cannot make progress.
        let started = Instant::now();
        loop {
            let p = serde_json::to_value(ltm.progress().await?)?;
            if matches!(
                p["state"].as_str(),
                Some("waiting_for_model" | "processing")
            ) {
                break;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(3),
                "fact worker did not pick up a job"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut h2 = ChatHistory::default();
        let exact = "The Project Iolite rehearsal moved to Monday at 14:30.";
        h2.push("user", exact.into());
        let second = chats.save(None, &h2)?;
        let second_id = ChatStore::chat_id(&second.path).context("second chat ID")?;
        ltm.ingest(&second.path, 1);
        let ready = wait_for_source(&db, second_id).await?;
        assert_eq!(bookmarks(&db, first_id)?, (1, 0));
        assert_eq!(bookmarks(&db, second_id)?, (1, 0));
        // Reopen persistence independently of the running harness (no cached memory).
        let config = Config {
            long_term_memory: true,
            ltm_store_path: Some(db),
            ..Config::default()
        };
        let recalled = ToolSet::connect(&config, |_| {}).await;
        let raw = recalled
            .call(
                "recall_memory",
                json!({"query":"Iolite rehearsal", "limit":2}),
            )
            .await?;
        let response: serde_json::Value = serde_json::from_str(&raw)?;
        assert_eq!(response["source_matches"][0]["preview"], exact);
        assert_eq!(response["source_matches"][0]["chat_id"], second_id);
        println!(
            "Second chat archive visible in {:.1} ms; both fact bookmarks at zero",
            ready.as_secs_f64() * 1000.
        );
        Ok(())
    }
    .await;
    let _ = fs::remove_dir_all(d);
    result
}
