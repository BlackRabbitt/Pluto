use super::*;
use crate::{
    diagnostics,
    tools::{Config, ToolSet},
};

struct Fixture {
    root: PathBuf,
    db: PathBuf,
    store: LtmStore,
}

impl Fixture {
    fn new(name: &str) -> Result<Self> {
        let root = std::env::temp_dir().join(format!(
            "pluto-consolidation-{}-{name}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir(&root)?;
        let db = root.join("ltm_store.sqlite");
        let store = LtmStore::open(&db)?;
        Ok(Self { root, db, store })
    }

    fn import(
        &mut self,
        chat: &str,
        records: &[(i64, &str, &str, &str, &str, &str)],
    ) -> Result<Vec<i64>> {
        let history: ChatHistory = serde_json::from_value(json!({
            "messages": records.iter().map(|(_, role, text, _, _, _)| (role,text)).collect::<Vec<_>>(),
            "timestamps": records.iter().map(|(time, _, _, _, _, _)| chrono::DateTime::from_timestamp(*time,0).unwrap()).collect::<Vec<_>>()
        }))?;
        self.store.store_sources(
            chat,
            records.len(),
            render_sources(&history, chat, 0, records.len()),
        )?;
        for (i, record) in records.iter().enumerate() {
            let (_, role, content, topic, key, entity) = record;
            let source = format!("{chat}:message:{i}");
            let mut spans = Vec::new();
            label_passage(&mut spans, &source, content, true);
            let output = json!([{
                "key": key, "category":"project_fact","entity":entity,"topic":topic,"content":content,
                "active_evidence_id":"S1","supporting_evidence_ids":[],"hidden_layers":[],
                "stage":if *role=="assistant" {"standing"} else {"progress"}
            }]);
            let facts = parse_facts(&output.to_string(), &spans, &source)?;
            self.store
                .commit_batch(chat, i, i + 1, facts, i + 1, vec![])?;
        }
        let mut stmt=self.store.connection.prepare(
            "SELECT fact_id FROM ltm_facts WHERE chat_id=?1 AND clock_depth=0 ORDER BY source_seq_start"
        )?;
        let ids = stmt
            .query_map([chat], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    async fn step(&self) -> Result<()> {
        let log = diagnostics::start(self.root.join("diagnostics.jsonl"))?;
        let progress = StdMutex::new(LtmProgress::Idle);
        // No network endpoint is required to exercise the production worker.
        process_one(
            &self.db,
            &reqwest::Client::new(),
            &InferenceCoordinator::new(),
            &log,
            &progress,
        )
        .await?;
        assert!(matches!(*progress.lock().unwrap(), LtmProgress::Idle));
        Ok(())
    }

    fn count(&self, predicate: &str) -> Result<i64> {
        Ok(self.store.connection.query_row(
            &format!("SELECT COUNT(*) FROM ltm_facts WHERE {predicate}"),
            [],
            |row| row.get(0),
        )?)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn tv_runtime_reenqueues_a_brief_and_keeps_three_exact_originals() -> Result<()> {
    let mut f = Fixture::new("tv")?;
    let topic = "living room TV";
    let entity = "living room TV";
    let original = "I started researching a living room TV and set a budget.";
    let shortlisted = "The living room TV shortlist is Sony and TCL; I have not purchased it yet.";
    let decision = "I chose the Sony living room TV after comparing it with TCL.";
    // Later content is indexed first and its queue drained. Older imports
    // are intentionally replayed after that to exercise the re-enqueue path.
    let later = f.import(
        "decision",
        &[(300, "user", decision, topic, "tv-shop-decision", entity)],
    )?[0];
    f.step().await?;
    assert_eq!(f.count("clock_depth>0")?, 0);
    let earlier = f.import(
        "research",
        &[(100, "user", original, topic, "tv-shop-research", entity)],
    )?[0];
    f.step().await?;
    f.step().await?; // clear the re-enqueued incomplete Research→Decision prefix
    let middle = f.import(
        "shortlist",
        &[(200, "user", shortlisted, topic, "tv-shop-shortlist", entity)],
    )?[0];
    f.step().await?;
    let mid_brief: i64=f.store.connection.query_row(
        "SELECT COUNT(*) FROM ltm_facts WHERE clock_depth=1 AND newer_fact_id=?1 AND consolidate_after_ms IS NOT NULL",
        [middle],|r|r.get(0),
    )?;
    assert_eq!(
        mid_brief, 1,
        "the new depth-one brief must have been queued"
    );
    f.step().await?;
    let links = f.store.clock_connections()?;
    assert_eq!(
        links.len(),
        1,
        "only the newer nonredundant abstraction should be current"
    );
    let brief = &links[0];
    assert_eq!(brief.depth, 2);
    assert_eq!(brief.newer_key, "tv-shop-decision");
    assert_eq!(
        brief.content,
        format!("{topic} (3 progress records). Latest: {decision}")
    );
    let id: i64 = f.store.connection.query_row(
        "SELECT fact_id FROM ltm_facts WHERE clock_key=?1",
        [&brief.key],
        |r| r.get(0),
    )?;
    assert_eq!(
        brief.recall_reference,
        format!("fact:{id}:decision:message:0")
    );
    let old_pair_for_middle: i64=f.store.connection.query_row(
        "SELECT COUNT(*) FROM ltm_facts WHERE clock_depth=1 AND older_fact_id=?1 AND newer_fact_id=?2 AND status='superseded'",
        params![earlier,middle], |r|r.get(0),
    )?;
    assert_eq!(old_pair_for_middle, 1);

    let sound = "I bought a Sony soundbar for my living room, not a television.";
    let guest = "I chose the Sony guest room TV after looking at TCL.";
    f.import(
        "lookalikes",
        &[
            (
                350,
                "user",
                sound,
                "living room soundbar",
                "soundbar-decision",
                "living room soundbar",
            ),
            (
                360,
                "user",
                guest,
                "guest room TV",
                "guest-tv-decision",
                "guest room TV",
            ),
        ],
    )?;
    for _ in 0..5 {
        f.step().await?;
    }
    assert_eq!(
        f.count("clock_depth>0")?,
        3,
        "research→decision partial, research→shortlist, then depth two; no duplicates or lookalike link"
    );
    assert_eq!(f.count("consolidate_after_ms IS NOT NULL")?, 0);
    assert_eq!(f.count("clock_depth=0 AND status='active'")?, 5);
    assert_eq!(
        f.store.clock_connections()?[0].recall_reference,
        brief.recall_reference
    );
    let topic_detail = f.store.clock_topic(&brief.key, 0)?;
    assert_eq!(topic_detail.parents.len(), 2);
    assert_eq!(topic_detail.parents[0].consolidation_depth, 1);
    assert_eq!(topic_detail.parents[1].consolidation_depth, 0);
    assert_eq!(
        f.count(&format!(
            "fact_id={later} AND clock_depth=0 AND status='active'"
        ))?,
        1
    );

    // Check public recall and branch expansion via a freshly reopened connection.
    let cfg = Config {
        vm_tools: true,
        long_term_memory: true,
        ltm_store_path: Some(f.db.clone()),
        ..Config::default()
    };
    let tools = ToolSet::connect(&cfg, |_| {}).await;
    async fn recall(tools: &ToolSet<'_>, query: serde_json::Value) -> Result<serde_json::Value> {
        Ok(serde_json::from_str(
            &tools.call("recall_memory", query).await?,
        )?)
    }
    let top = recall(&tools, json!({"query":"Sony TCL living room TV"})).await?;
    assert_eq!(top["layer"], "inner", "{top}");
    let picked = &top["memories"][0];
    assert_eq!(picked["depth"], 2, "{picked}");
    assert_eq!(picked["recall_reference"], brief.recall_reference);
    let parents = picked["parent_references"]
        .as_array()
        .context("missing parents")?;
    assert_eq!(parents.len(), 2);
    let expanded = recall(&tools, json!({"reference":parents[0]})).await?;
    assert_eq!(expanded["memory"]["depth"], 1);
    assert!(!expanded["memory"]["current"].as_bool().unwrap());
    assert_eq!(
        expanded["memory"]["parent_references"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let originals = picked["source_references"]
        .as_array()
        .context("missing originals")?;
    assert_eq!(originals.len(), 3);
    let mut fetched = BTreeSet::new();
    for pointer in originals {
        let reply = recall(&tools, json!({"reference":pointer})).await?;
        fetched.insert(reply["source"]["content"].as_str().unwrap_or("").to_owned());
    }
    assert_eq!(
        fetched,
        BTreeSet::from([
            original.to_owned(),
            shortlisted.to_owned(),
            decision.to_owned()
        ])
    );
    for query in ["Sony", "Sony TCL living room TV passport"] {
        let hit = recall(&tools, json!({"query":query})).await?;
        assert_ne!(hit["layer"], "inner", "{hit}");
    }
    Ok(())
}

#[tokio::test]
async fn exact_timeline_does_not_invent_completion_or_accept_unbacked_quotes() -> Result<()> {
    let mut f = Fixture::new("pending")?;
    let topic = "Day Ten advent video";
    let blocked = "The Day Ten advent video was blocked because Activity Studio was unresponsive.";
    let waiting = "The Day Ten advent video was re-staged and is awaiting import.";
    f.import(
        "day-ten",
        &[
            (100, "user", blocked, topic, "advent-blocker", topic),
            (150, "user", waiting, topic, "advent-restaged", topic),
        ],
    )?;
    for _ in 0..4 {
        f.step().await?;
    }
    let links = f.store.clock_connections()?;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].depth, 1);
    assert_eq!(
        links[0].content,
        format!("{topic} (2 progress records). Latest: {waiting}")
    );
    assert!(!links[0].content.contains("unblocked"));
    f.import(
        "unsupported",
        &[(
            200,
            "user",
            "The Day Ten advent video import is being checked.",
            topic,
            "advent-investigation",
            topic,
        )],
    )?;
    // Corrupt stored extracted evidence while leaving the trusted archive exact.
    f.store.connection.execute(
        "UPDATE ltm_facts SET evidence_json=?1 WHERE chat_id='unsupported'",
        [json!([{"source_ref":"unsupported:message:0","quote":"The Day Ten advent video was imported successfully."}]).to_string()],
    )?;
    f.import(
        "assistant-suggestion",
        &[(
            240,
            "assistant",
            "The Day Ten advent video is complete!",
            topic,
            "advent-claim",
            topic,
        )],
    )?;
    for _ in 0..5 {
        f.step().await?;
    }
    assert_eq!(f.count("clock_depth>0")?, 1);
    assert_eq!(
        f.count("consolidate_after_ms IS NOT NULL AND source_ref='unsupported:message:0'")?,
        0
    );
    assert_eq!(
        f.store.clock_connections()?[0].recall_reference,
        links[0].recall_reference
    );
    Ok(())
}

#[tokio::test]
async fn depth_is_bounded_and_repeated_quotes_do_not_create_nodes() -> Result<()> {
    let mut f = Fixture::new("bound")?;
    let topic = "garden design project";
    let stages = [
        "I am planning the garden design project and measuring the yard.",
        "I selected a candidate layout for the garden design project.",
        "The garden design project has an estimated materials budget.",
        "I approved the draft drawing for the garden design project.",
    ];
    f.import(
        "garden",
        &[
            (100, "user", stages[0], topic, "garden-plan", topic),
            (150, "user", stages[1], topic, "garden-layout", topic),
            (200, "user", stages[2], topic, "garden-budget", topic),
            (250, "user", stages[3], topic, "garden-drawing", topic),
            (260, "user", stages[3], topic, "garden-repeat", topic),
        ],
    )?;
    for _ in 0..18 {
        f.step().await?;
    }
    assert_eq!(f.count("clock_depth>3")?, 0);
    assert_eq!(f.count("clock_depth=3")?, 1);
    assert_eq!(f.count("consolidate_after_ms IS NOT NULL")?, 0);
    let briefs = f.store.clock_connections()?;
    assert_eq!(briefs.len(), 1);
    assert_eq!(briefs[0].depth, 3);
    let layers = f.store.clock_layers()?;
    assert_eq!(
        layers.iter().map(|b| b.depth).collect::<BTreeSet<_>>(),
        BTreeSet::from([1, 2, 3])
    );
    assert_eq!(layers.len(), 3);
    assert_eq!(briefs[0].content.matches(stages[3]).count(), 1);
    Ok(())
}

#[tokio::test]
async fn same_batch_supersedes_raw_versions_but_backfills_two_levels() -> Result<()> {
    let mut f = Fixture::new("one-batch")?;
    let texts = [
        "I want to buy a TV.",
        "I found a Sony TV and a TCL TV for review.",
        "I bought the Sony TV.",
    ];
    let mut history = ChatHistory::default();
    for text in texts {
        history.push("user", text.into());
    }
    f.store
        .store_sources("tv", 3, render_sources(&history, "tv", 0, 3))?;
    let mut batch = Vec::new();
    for (i, text) in texts.into_iter().enumerate() {
        let mut spans = Vec::new();
        let source = format!("tv:message:{i}");
        label_passage(&mut spans, &source, text, true);
        let stage = ["intent", "progress", "outcome"][i];
        let output = json!([{
           "key":"buy-tv","category":"project_fact","entity":"TV","topic":"TV",
           "content":text,"active_evidence_id":"S1","supporting_evidence_ids":[],
           "hidden_layers":[],"stage":stage
        }]);
        batch.extend(parse_facts(&output.to_string(), &spans, &source)?);
    }
    f.store.commit_batch("tv", 0, 3, batch, 3, vec![])?;
    assert_eq!(f.count("clock_depth=0 AND status='superseded'")?, 2);
    assert_eq!(
        f.count("clock_depth=0 AND consolidate_after_ms IS NOT NULL")?,
        1
    );
    f.step().await?;
    let links = f.store.clock_connections()?;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].depth, 2);
    assert_eq!(
        links[0].content,
        "TV (intent → progress → outcome). Latest: I bought the Sony TV."
    );
    assert_eq!(f.count("clock_depth=1 AND status='superseded'")?, 1);
    assert_eq!(
        f.count("clock_depth>0 AND consolidate_after_ms IS NOT NULL")?,
        1
    );
    let links = super::super::recall_inner(f.db.clone(), "Sony TV".into(), None, 3).await?;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].source_references.len(), 3);
    for _ in 0..4 {
        f.step().await?;
    }
    assert_eq!(f.count("clock_depth>0")?, 2);
    assert_eq!(f.count("consolidate_after_ms IS NOT NULL")?, 0);
    Ok(())
}

#[tokio::test]
async fn synthesis_survives_restart_and_a_late_result_cannot_undo_a_correction() -> Result<()> {
    let mut f = Fixture::new("patient")?;
    let topic = "Harbor garden irrigation";
    f.import(
        "yard",
        &[
            (
                100,
                "user",
                "Harbor garden irrigation needs a pump.",
                topic,
                "garden-pump",
                topic,
            ),
            (
                200,
                "user",
                "Harbor garden irrigation uses a solar pump.",
                topic,
                "pump-choice",
                topic,
            ),
        ],
    )?;
    f.step().await?;
    let reopened = LtmStore::open(&f.db)?;
    let work = synthesis::next(&reopened.connection, i64::MAX)?.unwrap();
    assert!(!synthesis::useful(
        &work,
        "Harbor garden irrigation uses a solar pump."
    ));
    let claim = Ok(Some(
        "The Harbor garden irrigation pump requirement was met with a solar pump.".to_owned(),
    ));
    assert!(!synthesis::finish(
        &mut f.store,
        &work,
        &Err(anyhow::anyhow!("offline")),
        100
    )?);
    assert!(synthesis::next(&reopened.connection, 101)?.is_none());
    assert!(synthesis::next(&reopened.connection, 300_101)?.is_some());
    f.import(
        "change",
        &[(
            300,
            "user",
            "Harbor garden irrigation now uses a hand pump.",
            topic,
            "pump-choice",
            topic,
        )],
    )?;
    assert!(!synthesis::finish(&mut f.store, &work, &claim, 400_000)?);
    assert_eq!(f.count("content LIKE '%requirement was met%'")?, 0);
    assert_eq!(
        f.count("status='superseded' AND clock_key='pump-choice'")?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn accepted_synthesis_preserves_parents_and_searchable_history() -> Result<()> {
    let mut f = Fixture::new("synthesis")?;
    let topic = "Harbor garden irrigation";
    f.import(
        "yard",
        &[
            (
                100,
                "user",
                "Harbor garden irrigation needs a pump.",
                topic,
                "garden-pump",
                topic,
            ),
            (
                200,
                "user",
                "Harbor garden irrigation uses a solar pump.",
                topic,
                "pump-choice",
                topic,
            ),
        ],
    )?;
    f.step().await?;
    let work = synthesis::next(&f.store.connection, i64::MAX)?.unwrap();
    let before = f.store.clock_layers()?;
    let text = "Harbor garden irrigation moved from planning to a solar pump.";
    assert!(synthesis::finish(
        &mut f.store,
        &work,
        &Ok(Some(text.into())),
        100
    )?);
    let after = f.store.clock_layers()?;
    assert_eq!(after[0].recall_reference, before[0].recall_reference);
    assert_eq!(after[0].content, text);
    assert!(synthesis::next(&f.store.connection, i64::MAX)?.is_none());
    assert_eq!(
        f.store.connection.query_row(
            "SELECT COUNT(*) FROM ltm_fts WHERE ltm_fts MATCH 'planning'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}

#[test]
fn ring_wraps_and_nearness_alone_cannot_merge_subjects() -> Result<()> {
    let mut f = Fixture::new("wrap")?;
    let ids = f.import(
        "ring",
        &[
            (
                100,
                "user",
                "Alpha garden pump",
                "Alpha garden",
                "alpha",
                "Alpha garden",
            ),
            (
                200,
                "user",
                "Beta garden pump",
                "Beta garden",
                "beta",
                "Beta garden",
            ),
            (
                300,
                "user",
                "Gamma garden pump",
                "Gamma garden",
                "gamma",
                "Gamma garden",
            ),
            (
                150,
                "user",
                "Zulu garden pump",
                "Zulu garden",
                "zulu",
                "Zulu garden",
            ),
        ],
    )?;
    let focus = load_parent(&f.store.connection, ids[0])?.unwrap();
    let pool = candidate_pool(&f.store.connection, &focus)?;
    assert_eq!(
        pool.iter()
            .take(2)
            .map(|p| p.key.as_str())
            .collect::<Vec<_>>(),
        ["beta", "zulu"]
    );
    assert!(build_pending(&f.store.connection, &focus)?.0.is_none());
    Ok(())
}

#[tokio::test]
async fn changing_topic_grows_beyond_three_and_recalls_every_original() -> Result<()> {
    let mut f = Fixture::new("adaptive")?;
    let topic = "Harbor garden irrigation";
    let updates = [
        "Measured the plot",
        "Mapped the beds",
        "Selected tubing",
        "Installed valves",
        "Tested pressure",
        "Fixed a leak",
    ];
    let rows = updates
        .iter()
        .enumerate()
        .map(|(i, t)| (100 + i as i64, "user", *t, topic, "harbor-garden", topic))
        .collect::<Vec<_>>();
    f.import("yard", &rows)?;
    f.step().await?;
    let layers = f.store.clock_layers()?;
    assert_eq!(layers.len(), 5);
    assert_eq!(layers[0].depth, 5);
    let reopened = LtmStore::open(&f.db)?;
    let hits = reopened.clock_recall_inner("Harbor garden", None, 1)?;
    assert_eq!(hits[0].source_references.len(), 6);
    assert_eq!(hits[0].parent_references.len(), 2);
    for _ in 0..4 {
        f.step().await?
    }
    assert_eq!(f.count("clock_depth>0")?, 5);
    Ok(())
}
mod evaluation;

#[tokio::test]
async fn newer_pending_source_accompanies_an_older_inner_hit() -> Result<()> {
    let mut f = Fixture::new("lagging")?;
    let topic = "Valley orchestra";
    f.import(
        "music",
        &[
            (
                100,
                "user",
                "Valley orchestra rehearsal is Monday.",
                topic,
                "rehearsal",
                topic,
            ),
            (
                200,
                "user",
                "Valley orchestra rehearsal is Tuesday.",
                topic,
                "rehearsal",
                topic,
            ),
        ],
    )?;
    f.step().await?;
    let mut h = ChatHistory::default();
    h.push("user", "Valley orchestra moved to Wednesday.".into());
    f.store
        .store_sources("news", 1, render_sources(&h, "news", 0, 1))?;
    let config = Config {
        vm_tools: true,
        long_term_memory: true,
        ltm_store_path: Some(f.db.clone()),
        ..Config::default()
    };
    let tools = ToolSet::connect(&config, |_| {}).await;
    let reply: serde_json::Value = serde_json::from_str(
        &tools
            .call("recall_memory", json!({"query":"Valley orchestra"}))
            .await?,
    )?;
    assert_eq!(reply["layer"], "inner");
    assert_eq!(
        reply["pending_user_sources"][0]["source_reference"],
        "news:message:0"
    );
    Ok(())
}

#[test]
fn semantic_candidates_include_disjoint_prior_claims_but_no_future_messages() -> Result<()> {
    let mut f = Fixture::new("paraphrase")?;
    f.import(
        "boat",
        &[
            (
                100,
                "user",
                "I reserved the overnight ferry from Dover to Calais.",
                "Ferry booking",
                "boat",
                "Ferry booking",
            ),
            (
                500,
                "user",
                "I got a refund.",
                "Later refund",
                "refund",
                "Later refund",
            ),
        ],
    )?;
    let chunk = SourceChunk {
        timestamp_ms: Some(200_000),
        chat_id: "trip".into(),
        source_ref: "trip:message:0".into(),
        message_seq: 0,
        is_tool_result: false,
        char_start: 0,
        text: "HEADER\nMy nocturnal Channel sailing was cancelled.".into(),
    };
    assert!(
        f.store
            .clock_neighborhood(&source_search_query(&chunk.text), &chunk)?
            .excerpts
            .is_empty()
    );
    assert_eq!(f.store.semantic_candidates(&chunk, &[])?.len(), 1);
    assert!(
        f.store
            .semantic_candidates(&chunk, &[("boat:message:0".into(), String::new())])?
            .is_empty()
    );
    Ok(())
}
