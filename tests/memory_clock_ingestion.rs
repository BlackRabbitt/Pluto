//! Exercise the real archive/extraction/consolidation worker with a local memory runtime.
use anyhow::{Context, Result, ensure};
use pluto::{
    diagnostics,
    history::{ChatHistory, ChatStore},
    memory::{
        inference::InferenceCoordinator,
        long_term::{self, LtmHarness},
    },
    tools::{Config, ToolSet},
};
use serde_json::{Value, json};
use std::{
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

#[tokio::test]
#[ignore = "requires Pluto's local memory-model server at 127.0.0.1:18092"]
async fn memory_clock_replays_a_saved_tv_timeline_and_traces_all_sources() -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "pluto-clock-e2e-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    fs::create_dir(&dir)?;
    let result = async {
        let settings = dir.join("tools.toml");
        fs::write(&settings, "long_term_memory = true\n")?;
        let chats = ChatStore::beside(&settings);
        let mut distractor = ChatHistory::default();
        distractor.push("user", "I want to buy a soundbar.".into());
        distractor.push("user", "I found a Sony soundbar for review.".into());
        let sound = chats.save(None, &distractor)?;
        let mut history = ChatHistory::default();
        let texts = [
            "I want to buy a TV.",
            "I found a Sony TV and a TCL TV for review.",
            "I bought the Sony TV.",
        ];
        for text in texts {
            history.push("user", text.into());
        }
        let tv = chats.save(None, &history)?;
        let tv_id = ChatStore::chat_id(&tv.path).context("TV chat ID")?;
        let sound_id = ChatStore::chat_id(&sound.path).context("soundbar chat ID")?;
        let worker = LtmHarness::start(
            settings,
            Arc::new(InferenceCoordinator::new()),
            diagnostics::start(dir.join("clock.log"))?,
        )?;
        let db = worker.database_path();
        worker.ingest(&sound.path, distractor.messages().len());
        worker.ingest(&tv.path, history.messages().len());
        let config = Config {
            vm_tools: true,
            long_term_memory: true,
            ltm_store_path: Some(db.clone()),
            ..Config::default()
        };
        let tools = ToolSet::connect(&config, |_| {}).await;
        let started = Instant::now();
        let deepest = loop {
            let hits = long_term::recall_inner(db.clone(), "Sony TV".to_string(), None, 3).await?;
            if let Some(brief) = hits.into_iter().find(|r| r.depth >= 2) {
                break brief;
            }
            ensure!(
                started.elapsed() < Duration::from_secs(75),
                "worker did not produce two levels of TV summary"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let recalled: Value = serde_json::from_str(
            &tools
                .call("recall_memory", json!({"query":"Sony TV"}))
                .await?,
        )?;
        assert_eq!(recalled["layer"], "inner");
        assert_eq!(
            recalled["memories"][0]["recall_reference"],
            deepest.recall_reference
        );
        assert!(deepest.content.contains("Sony TV"));
        assert!(!deepest.content.contains("soundbar"));
        assert!(
            deepest
                .source_references
                .iter()
                .all(|r| !r.starts_with(sound_id))
        );
        for (i, text) in texts.into_iter().enumerate() {
            let source = format!("{tv_id}:message:{i}");
            assert!(deepest.source_references.contains(&source));
            let original: Value = serde_json::from_str(
                &tools
                    .call("recall_memory", json!({"reference":source}))
                    .await?,
            )?;
            assert_eq!(original["source"]["content"], text);
        }
        let reopened: Value = serde_json::from_str(
            &tools
                .call(
                    "recall_memory",
                    json!({"reference":deepest.recall_reference}),
                )
                .await?,
        )?;
        assert_eq!(reopened["memory"]["depth"], deepest.depth);
        assert_eq!(
            reopened["memory"]["parent_references"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        println!(
            "CLOCK_PASS depth={} sources={} duration_ms={}",
            deepest.depth,
            deepest.source_references.len(),
            started.elapsed().as_millis()
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    fs::remove_dir_all(dir)?;
    result
}
