use super::*;

fn candidate(source: &str, quote: &str, content: &str) -> Result<ExtractedFact> {
    let mut spans = Vec::new();
    label_passage(&mut spans, source, quote, true);
    let output = json!([{"key":"report","stage":"intent","category":"context","entity":null,
        "topic":"Report","content":content,"hidden_layers":[],"supporting_evidence_ids":[]}]);
    Ok(parse_facts(&output.to_string(), &spans, source)?.remove(0))
}

#[test]
fn citations_are_bound_to_actual_passages_and_instructions_cannot_be_facts() -> Result<()> {
    let mut fact = candidate("p", "Ready for review.", "Ready for review.")?;
    assert_eq!(fact.evidence[0].quote, "Ready for review.");
    assert!(
        candidate(
            "p",
            "A plan.",
            "ACTIVE SOURCE shows what changed and who reported it."
        )
        .is_err()
    );
    fact.entity = Some("PRIOR RELATED SOURCES".into());
    assert!(!grounding::eligible(&fact, Some("user")));
    let mut spans = vec![];
    label_passage(&mut spans, "p", "First", true);
    label_passage(&mut spans, "p", "Second", true);
    label_passage(&mut spans, "q", "Older", false);
    fact.active_evidence_id.clear();
    assert!(grounding::bind(&mut fact, &spans, "p").is_err());
    fact.active_evidence_id = "S3".into();
    assert!(grounding::bind(&mut fact, &spans, "p").is_err());
    fact.active_evidence_id = "S2".into();
    fact.supporting_evidence_ids = vec!["S2".into(), "S3".into(), "S3".into()];
    grounding::bind(&mut fact, &spans, "p")?;
    assert_eq!(
        fact.evidence
            .iter()
            .map(|e| e.quote.as_str())
            .collect::<Vec<_>>(),
        ["Second", "Older"]
    );
    Ok(())
}

#[test]
fn supporting_text_cannot_supply_a_stale_quantity_or_invent_a_completion() -> Result<()> {
    for (claim, active) in [
        ("Keep 60 words.", "Actually, 60 characters."),
        ("The clip is 1.5 seconds.", "The clip is 1.0 seconds."),
        ("Use 6 hashtags.", "Use five hashtags."),
        ("The user selected River.", "I selected Willow."),
        ("The post was published.", "It was not published."),
        (
            "The user reported publishing the post.",
            "I finished the outline.",
        ),
    ] {
        let mut f = candidate("new", active, claim)?;
        f.stage = MemoryStage::Outcome;
        f.evidence.push(LtmEvidence {
            source_ref: "old".into(),
            quote: "Keep 60 words.".into(),
        });
        assert!(!grounding::eligible(&f, Some("user")), "{claim}");
    }
    assert!(grounding::supported_values(
        "5 hashtags",
        "Only five hashtags are allowed."
    ));
    assert!(grounding::supported_values("1.0 seconds", "1 second"));
    let mut f = candidate(
        "p",
        "Use headings for this reply.",
        "The user prefers headings.",
    )?;
    assert!(!grounding::eligible(&f, Some("user")));
    f.evidence[0].quote = "I prefer headings by default.".into();
    f.category = "user_preference".into();
    assert!(grounding::eligible(&f, Some("user")));
    assert!(!grounding::eligible(&f, Some("tool")));
    Ok(())
}

fn current_event(texts: &[&str]) -> Option<ExtractedFact> {
    let mut history = ChatHistory::default();
    for text in texts {
        history.push("user", (*text).into());
    }
    let sources = render_sources(&history, "c", 0, texts.len());
    let last = render_source_chunks(&sources).pop()?;
    constraints::user_event(MessageContext::full(history.messages()), &last)
}

#[test]
fn first_person_reports_require_the_right_action_and_object() {
    let start = "I plan to buy a camera.";
    for end in [
        "I bought the camera case.",
        "I sold the camera.",
        "I never bought the camera.",
        "I might buy the camera.",
        "I bought the camera?",
    ] {
        assert!(current_event(&[start, end]).is_none(), "{end}");
    }
    assert!(current_event(&["I intend to sell a camera.", "I bought the camera."]).is_none());
    let end =
        current_event(&[start, "I found a used camera.", "I bought the used camera."]).unwrap();
    assert_eq!(end.stage, MemoryStage::Outcome);
    assert_eq!(end.content, "I bought the used camera.");
    assert_eq!(end.key, current_event(&[start]).unwrap().key);
    assert_eq!(end.evidence[0].quote, end.content);
}

#[test]
fn errors_stay_in_the_archive_and_cannot_replace_user_facts() -> Result<()> {
    let path =
        std::env::temp_dir().join(format!("pluto-failed-tool-{}.sqlite", std::process::id()));
    let mut db = LtmStore::open(&path)?;
    let mut h = ChatHistory::default();
    h.push("user", "Use the blue report.".to_string());
    h.remember_tool_runs(vec![ToolRun {
        call_id: "oops".into(),
        tool: "terminal".into(),
        status: ToolRunStatus::Failed,
        action: "export".into(),
        purpose: None,
        args: json!({}),
        result: json!({"error":"missing argument"}),
    }]);
    let sources = render_sources(&h, "a", 0, 1);
    assert_eq!(render_source_chunks(&sources).len(), 1);
    db.store_sources("a", 1, sources)?;
    let good = candidate(
        "a:message:0",
        "Use the blue report.",
        "Use the blue report.",
    )?;
    let bad = candidate(
        "a:tool:oops",
        "missing argument",
        "The report was exported.",
    )?;
    db.commit_batch("a", 0, 1, vec![good, bad], 1, vec![])?;
    let current = db.search("report", None, None, 5, false)?;
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].content, "Use the blue report.");
    assert!(db.source_detail("a:tool:oops", 0, 300)?.is_some());
    db.connection.execute(
        "UPDATE ltm_sources SET tool_status='succeeded',content=?1 WHERE source_ref='a:tool:oops'",
        [json!({"error":"missing argument","exit_code":2}).to_string()],
    )?;
    assert!(
        db.recall_outer("missing argument", None, 3, false)?
            .1
            .is_empty()
    );
    assert_eq!(
        db.recall_outer("missing argument", None, 3, true)?.1.len(),
        1
    );
    let conflicting = candidate(
        "a:message:0",
        "Use the blue report.",
        "Use the blue report.",
    )?;
    assert_ne!(
        grounding::scoped_key(&db.connection, "b", "report".into(), &conflicting)?,
        "report"
    );
    let mut poisoned = candidate("a:message:0", "Use the blue report.", "New report")?;
    poisoned.evidence.push(LtmEvidence {
        source_ref: "a:tool:oops".into(),
        quote: "missing argument".into(),
    });
    assert!(!grounding::persistable(&db.connection, &poisoned)?);
    assert!(grounding::failed_tool(
        Some("succeeded"),
        r#"{"exit_code":2}"#
    ));
    assert!(grounding::failed_tool(
        Some("succeeded"),
        r#"{"isError":true}"#
    ));
    drop(db);
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
fn absent_subjects_and_mismatched_labels_are_not_answers() {
    assert!(!outer_recall::relevant(
        "Day 24 activity",
        "Day 4 activity has 24 items"
    ));
    assert!(!outer_recall::relevant(
        "Vienna team schedule",
        "Berlin team schedule"
    ));
    assert!(!outer_recall::relevant("mandolin lesson", "guitar lesson"));
    assert!(outer_recall::relevant(
        "Day 4 activity",
        "Day 4 activity has 24 items"
    ));
}

#[test]
fn migration_and_restart_keep_scoped_corrections_without_rewriting_history() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("pluto-scope-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let path = dir.join("test.sqlite");
    let result = (|| -> Result<()> {
        let mut db = LtmStore::open(&path)?;
        for (chat, topic, cap) in [
            ("a", "Write a museum caption.", "sorry 90 characters"),
            ("b", "Draft a garden notice.", "actually 75 words"),
        ] {
            let mut h = ChatHistory::default();
            for text in [topic, "90 words", cap] {
                h.push("user", text.to_string());
            }
            db.store_sources(chat, 3, render_sources(&h, chat, 0, 3))?;
            db.commit_batch(chat, 0, 3, vec![], 3, vec![])?;
        }
        db.connection.execute_batch("PRAGMA user_version=9;
            INSERT INTO ltm_facts(chat_id,source_seq_start,source_seq_end,fact_key,category,content,confidence,extraction_version,created_at_ms,source_ref,clock_key)
            VALUES('a',0,1,'bad','context','ACTIVE SOURCE shows what changed and who reported it.',1,5,0,'a:message:0','bad');")?;
        drop(db);
        for _ in 0..2 {
            let db = LtmStore::open(&path)?;
            for (query, value) in [
                ("museum caption", "90 characters"),
                ("garden notice", "75 words"),
            ] {
                let (hits, _) = db.recall_outer(query, None, 5, false)?;
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].category, "context");
                assert_eq!(hits[0].stage, Some(MemoryStage::Intent));
                assert!(hits[0].content.contains(value));
                let history = db.clock_topic(&hits[0].memory_key, 0)?;
                assert_eq!(history.versions.len(), 2);
                assert!(!history.versions[1].current);
                assert!(history.versions[1].content.contains("90 words"));
            }
            assert_eq!(db.bookmark("a")?, 3);
            assert!(db.search("ACTIVE SOURCE", None, None, 5, true)?.is_empty());
            assert_eq!(
                db.connection
                    .query_row("SELECT count(*) FROM ltm_facts", [], |row| row
                        .get::<_, i64>(0))?,
                5
            );
            assert_eq!(
                db.connection
                    .query_row("SELECT count(*) FROM ltm_sources", [], |row| row
                        .get::<_, i64>(0))?,
                6
            );
        }
        Ok(())
    })();
    std::fs::remove_dir_all(dir)?;
    result
}
