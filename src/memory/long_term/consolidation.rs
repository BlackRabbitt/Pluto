use super::*;

const MAX_DEPTH: u32 = 3;
const RETRY_DELAY_MS: i64 = 120_000;

#[derive(Clone, Debug, Serialize)]
pub struct ClockConnection {
    pub key: String,
    pub older_key: String,
    pub newer_key: String,
    pub content: String,
    pub depth: u32,
}

struct Parent {
    id: i64,
    key: String,
    source_ref: String,
    chat_id: String,
    content: String,
    topic: Option<String>,
    stage: MemoryStage,
    depth: u32,
    evidence: Vec<LtmEvidence>,
    observed_at_ms: Option<i64>,
    message_seq: i64,
}

fn read_parent(row: &rusqlite::Row<'_>) -> rusqlite::Result<Parent> {
    let evidence = serde_json::from_str(&row.get::<_, String>(8)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(Parent {
        id: row.get(0)?,
        key: row.get(1)?,
        source_ref: row.get(2)?,
        chat_id: row.get(3)?,
        content: row.get(4)?,
        topic: row.get(5)?,
        stage: MemoryStage::from_sql(row.get(6)?).unwrap_or_default(),
        depth: row.get(7)?,
        evidence,
        observed_at_ms: row.get(9)?,
        message_seq: row.get(10)?,
    })
}

fn terms(text: &str) -> std::collections::BTreeSet<String> {
    normalize_node_key(text)
        .split('-')
        .filter(|word| {
            word.len() > 2
                && !matches!(
                    *word,
                    "the"
                        | "and"
                        | "was"
                        | "for"
                        | "has"
                        | "that"
                        | "with"
                        | "from"
                        | "user"
                        | "this"
                        | "memory"
                        | "into"
                        | "will"
                )
        })
        .map(str::to_owned)
        .collect()
}

fn precedes(older: &Parent, newer: &Parent) -> bool {
    match (older.observed_at_ms, newer.observed_at_ms) {
        (Some(earlier), Some(later)) if earlier != later => earlier < later,
        _ => older.chat_id == newer.chat_id && older.message_seq <= newer.message_seq,
    }
}

fn same_topic(older: &Parent, newer: &Parent) -> bool {
    older.key == newer.key
        || older
            .topic
            .as_deref()
            .zip(newer.topic.as_deref())
            .is_some_and(|(left, right)| {
                let left = normalize_node_key(left);
                !left.is_empty() && left == normalize_node_key(right)
            })
}

fn similarity(older: &Parent, newer: &Parent) -> usize {
    if !precedes(older, newer) || older.evidence.is_empty() || older.content == newer.content {
        return 0;
    }
    let old_terms = terms(&format!(
        "{} {}",
        older.topic.as_deref().unwrap_or(""),
        older.content
    ));
    let new_terms = terms(&format!(
        "{} {}",
        newer.topic.as_deref().unwrap_or(""),
        newer.content
    ));
    let overlap = old_terms.intersection(&new_terms).count();
    if same_topic(older, newer) {
        10 + overlap
    } else if overlap >= 2 {
        overlap
    } else {
        0
    }
}

impl LtmStore {
    fn next_consolidation(&self) -> Result<Option<Parent>> {
        Ok(self.connection.query_row(
            "SELECT f.fact_id,f.clock_key,f.source_ref,f.chat_id,f.content,f.topic,f.clock_stage,
                    f.clock_depth,f.evidence_json,s.timestamp_ms,s.message_seq
             FROM ltm_attributed_facts f JOIN ltm_sources s ON s.source_ref=f.source_ref
             WHERE f.consolidate_after_ms <= ?1 AND f.status='active'
             ORDER BY f.consolidate_after_ms,f.fact_id DESC LIMIT 1",
            [chrono::Utc::now().timestamp_millis()], read_parent,
        ).optional()?)
    }

    fn nearby_parent(&self, newer: &Parent) -> Result<Option<Parent>> {
        if newer.depth >= MAX_DEPTH
            || !newer
                .evidence
                .iter()
                .any(|passage| passage.source_ref == newer.source_ref)
        {
            return Ok(None);
        }
        let query = fts_query(
            &terms(&format!(
                "{} {}",
                newer.topic.as_deref().unwrap_or(""),
                newer.content
            ))
            .into_iter()
            .collect::<Vec<_>>()
            .join(" "),
        );
        let mut stmt = self.connection.prepare(
            "SELECT f.fact_id,f.clock_key,f.source_ref,f.chat_id,f.content,f.topic,f.clock_stage,
                    f.clock_depth,f.evidence_json,s.timestamp_ms,s.message_seq
             FROM ltm_attributed_facts f JOIN ltm_sources s ON s.source_ref=f.source_ref
             WHERE f.fact_id<?1 AND f.clock_key IS NOT NULL AND f.clock_depth<?2 AND f.source_ref<>?3
               AND (f.clock_key=?4 OR (f.topic=?5 AND f.topic<>'') OR f.fact_id IN
                    (SELECT rowid FROM ltm_fts WHERE ltm_fts MATCH ?6))
             ORDER BY (f.clock_key=?4) DESC,(f.topic=?5) DESC,f.fact_id DESC LIMIT 96"
        )?;
        let rows = stmt.query_map(
            params![
                newer.id,
                MAX_DEPTH,
                newer.source_ref,
                newer.key,
                newer.topic,
                query.unwrap_or_else(|| "\"pluto-unmatched-token\"".into())
            ],
            read_parent,
        )?;
        let mut best = None;
        let mut best_score = 0;
        for row in rows {
            let older = row?;
            let score = similarity(&older, newer);
            if score > best_score {
                best = Some(older);
                best_score = score;
            }
        }
        Ok(best)
    }

    fn finish_consolidation(
        &mut self,
        newer: &Parent,
        candidate: Option<(&Parent, &ExtractedFact)>,
    ) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let done = transaction.execute(
            "UPDATE ltm_facts SET consolidate_after_ms=NULL
             WHERE fact_id=?1 AND consolidate_after_ms IS NOT NULL AND status='active'",
            [newer.id],
        )?;
        let mut saved = false;
        if let Some((older, fact)) = candidate.filter(|_| done > 0) {
            let depth = older.depth.max(newer.depth) + 1;
            let key = format!("connection-{}-{}", older.id, newer.id);
            let inserted = transaction.execute(
                "INSERT OR IGNORE INTO ltm_facts(
                    chat_id,source_seq_start,source_seq_end,fact_key,category,topic,content,
                    confidence,extraction_version,created_at_ms,source_ref,layer,evidence_json,
                    clock_key,clock_stage,clock_depth,older_fact_id,newer_fact_id)
                 SELECT chat_id,source_seq_start,source_seq_end,?1,'context',topic,?2,1.0,
                    extraction_version,?3,source_ref,'durable',?4,?1,clock_stage,?5,?6,fact_id
                 FROM ltm_facts WHERE fact_id=?7",
                params![
                    key,
                    fact.content,
                    chrono::Utc::now().timestamp_millis(),
                    serde_json::to_string(&fact.evidence)?,
                    depth,
                    older.id,
                    newer.id
                ],
            )?;
            if inserted > 0 {
                super::link_fact_evidence(
                    &transaction,
                    transaction.last_insert_rowid(),
                    &fact.evidence,
                )?;
                saved = true;
            }
        }
        transaction.commit()?;
        Ok(saved)
    }

    pub(super) fn clock_connections(&self) -> Result<Vec<ClockConnection>> {
        let mut stmt = self.connection.prepare(
            "SELECT f.clock_key,a.clock_key,b.clock_key,f.content,f.clock_depth
             FROM ltm_attributed_facts f
             JOIN ltm_attributed_facts a ON a.fact_id=f.older_fact_id
             JOIN ltm_attributed_facts b ON b.fact_id=f.newer_fact_id
             WHERE f.status='active' AND f.clock_key NOT LIKE 'verified-setting-%' ORDER BY f.clock_depth,f.fact_id DESC LIMIT 96",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ClockConnection {
                key: row.get(0)?,
                older_key: row.get(1)?,
                newer_key: row.get(2)?,
                content: row.get(3)?,
                depth: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    content: String,
    older_id: String,
    newer_id: String,
}

fn render_parent(parent: &Parent, prefix: &str) -> String {
    use std::fmt::Write as _;
    let mut text = format!("SUMMARY: {}\n", literal_prompt_text(&parent.content));
    for (index, passage) in parent.evidence.iter().enumerate() {
        writeln!(
            text,
            "[{prefix}{}] {}",
            index + 1,
            literal_prompt_text(&passage.quote)
        )
        .expect("writing to a String");
    }
    text
}

fn evidence_for<'a>(parent: &'a Parent, prefix: &str, id: &str) -> Option<&'a LtmEvidence> {
    let index = id
        .strip_prefix(prefix)?
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    parent.evidence.get(index)
}

fn resolve_proposal(proposal: Proposal, older: &Parent, newer: &Parent) -> Option<ExtractedFact> {
    let content = proposal.content.trim().to_owned();
    if content.is_empty()
        || content.len() > 1_000
        || contains_secret_marker(&content)
        || [older, newer]
            .iter()
            .any(|parent| normalize_node_key(&parent.content) == normalize_node_key(&content))
    {
        return None;
    }
    let older_quote = evidence_for(older, "A", &proposal.older_id)?;
    let newer_quote = evidence_for(newer, "B", &proposal.newer_id)?;
    let claim_terms = terms(&content);
    let earlier_terms = terms(&older_quote.quote);
    let later_terms = terms(&newer_quote.quote);
    if newer_quote.source_ref != newer.source_ref
        || older_quote.source_ref == newer_quote.source_ref
        || earlier_terms.is_disjoint(&claim_terms)
        || !later_terms
            .difference(&earlier_terms)
            .any(|term| claim_terms.contains(term))
    {
        return None;
    }
    Some(connection_fact(
        newer,
        content,
        vec![newer_quote.clone(), older_quote.clone()],
    ))
}

fn connection_fact(newer: &Parent, content: String, evidence: Vec<LtmEvidence>) -> ExtractedFact {
    ExtractedFact {
        key: newer.key.clone(),
        category: "context".into(),
        hidden_layers: Vec::new(),
        entity: None,
        topic: newer.topic.clone(),
        content,
        source_ref: newer.source_ref.clone(),
        active_evidence_id: String::new(),
        supporting_evidence_ids: Vec::new(),
        evidence,
        stage: newer.stage,
        expected_previous_content: None,
        verified_retract: false,
    }
}

fn verified_timeline(older: &Parent, newer: &Parent) -> Option<ExtractedFact> {
    if older.depth != 0
        || newer.depth != 0
        || !precedes(older, newer)
        || !same_topic(older, newer)
        || terms(&older.content)
            .intersection(&terms(&newer.content))
            .count()
            < 2
    {
        return None;
    }
    let content = format!(
        "Earlier: {} Latest update: {}",
        older.content, newer.content
    );
    if content.len() > 1_000 || contains_secret_marker(&content) {
        return None;
    }
    // Preserve each verified statement verbatim and carry its original evidence.
    // The ordering comes from the source records, without a new causal claim.
    let mut evidence = newer.evidence.clone();
    for passage in &older.evidence {
        if !evidence.contains(passage) {
            evidence.push(passage.clone());
        }
    }
    Some(connection_fact(newer, content, evidence))
}

async fn synthesize(
    client: &reqwest::Client,
    inference: &InferenceCoordinator,
    older: &Parent,
    newer: &Parent,
    trace: &Trace,
) -> Result<Option<ExtractedFact>> {
    let earlier = render_parent(older, "A");
    let later = render_parent(newer, "B");
    for attempt in 1..=2 {
        let correction = if attempt == 1 {
            ""
        } else {
            "The previous proposal was not supported. Use concrete words from the later passage for the latest action and status. Connect that action to the original earlier event. If you cannot, return [].\n"
        };
        let document = format!("LATER\n{later}\nEARLIER\n{earlier}\n{correction}");
        let prompt = ltm_prompt(
            "Connect two memories about the same named subject when the original passages support one useful summary. Lead with the specific later action and its reported status. Relate it to the earlier event. Preserve any supported caveat that changes the status. A pending action does not establish completion. Omit unsupported causes or claims that a blocker was resolved. Return [] when there is no supported connection. Otherwise return one JSON object in an array with content, older_id from EARLIER, and newer_id from LATER.",
            "LATER is the current update. EARLIER is the memory it may connect to. Use summaries to identify the subject and original passages as evidence.",
            &document,
        );
        let body = json!({
            "prompt": prompt, "n_predict": 192, "temperature": 0, "stream": false, "cache_prompt": false,
            "json_schema": {
                "type": "array", "maxItems": 1,
                "items": {
                    "type": "object",
                    "properties": {
                        "content": {"type": "string", "minLength": 1, "maxLength": 1000},
                        "older_id": {"type": "string", "enum": (1..=older.evidence.len()).map(|i| format!("A{i}")).collect::<Vec<_>>()},
                        "newer_id": {"type": "string", "enum": newer.evidence.iter().enumerate()
                            .filter(|(_, passage)| passage.source_ref == newer.source_ref)
                            .map(|(i, _)| format!("B{}", i + 1)).collect::<Vec<_>>()}
                    },
                    "required": ["content", "older_id", "newer_id"], "additionalProperties": false
                }
            }
        });
        let permit = inference.acquire_ltm().await?;
        if tokenize_count(client, body["prompt"].as_str().unwrap_or_default(), true).await?
            > LTM_PROMPT_TOKENS
        {
            return Ok(None);
        }
        let output = model_output(
            client,
            body,
            &newer.source_ref,
            attempt,
            "consolidation",
            trace,
        )
        .await;
        drop(permit);
        let output = match output {
            Ok(output) => output,
            Err(ExtractFailure::Transient(error)) => return Err(error),
            Err(ExtractFailure::ModelOutput(_)) => continue,
        };
        let Ok(mut proposals) = serde_json::from_str::<Vec<Proposal>>(&output) else {
            continue;
        };
        if proposals.is_empty() {
            return Ok(None);
        }
        if proposals.len() != 1 {
            continue;
        }
        if let Some(fact) = resolve_proposal(proposals.remove(0), older, newer) {
            let _permit = inference.acquire_ltm().await?;
            if verify_fact(client, &fact, trace, attempt, None).await? {
                return Ok(Some(fact));
            }
        }
        trace.record(
            "ltm_connection_proposal_rejected",
            || json!({"source_ref":newer.source_ref,"attempt":attempt}),
        );
    }
    Ok(None)
}

pub(super) async fn process_one(
    database: &Path,
    client: &reqwest::Client,
    inference: &InferenceCoordinator,
    log: &LogSender,
    progress: &StdMutex<LtmProgress>,
) -> Result<()> {
    let path = database.to_owned();
    let work = tokio::task::spawn_blocking(move || {
        let store = LtmStore::open(&path)?;
        let Some(newer) = store.next_consolidation()? else {
            return Ok::<_, anyhow::Error>(None);
        };
        let older = store.nearby_parent(&newer)?;
        Ok(Some((older, newer)))
    })
    .await??;
    let Some((older, newer)) = work else {
        return Ok(());
    };

    let trace = Trace::new(Some(log.clone()), Some(&newer.chat_id)).with_payload_capture(false);
    let result = if let Some(older) = &older {
        *progress.lock().unwrap() = LtmProgress::Consolidating;
        synthesize(client, inference, older, &newer, &trace).await
    } else {
        Ok(None)
    };
    *progress.lock().unwrap() = LtmProgress::Idle;
    let path = database.to_owned();
    match result {
        Ok(fact) => {
            let mut used_timeline = false;
            let fact = fact.or_else(|| {
                let timeline = verified_timeline(older.as_ref()?, &newer)?;
                used_timeline = true;
                Some(timeline)
            });
            let candidate_exists = older.is_some();
            let saved = tokio::task::spawn_blocking(move || {
                let candidate = older.as_ref().zip(fact.as_ref());
                LtmStore::open(&path)?.finish_consolidation(&newer, candidate)
            })
            .await??;
            if candidate_exists {
                trace.record(
                    if saved {
                        "ltm_connection_saved"
                    } else {
                        "ltm_connection_rejected"
                    },
                    || json!({"method": if used_timeline { "verified_timeline" } else { "model" }}),
                );
            }
        }
        Err(error) => {
            trace.record("ltm_consolidation_retry", || json!({"failure_kind":batch_failure_kind(&error),"retry_after_ms":RETRY_DELAY_MS}));
            tokio::task::spawn_blocking(move || -> Result<()> {
                LtmStore::open(&path)?.connection.execute(
                    "UPDATE ltm_facts SET consolidate_after_ms=?1 WHERE fact_id=?2 AND consolidate_after_ms IS NOT NULL",
                    params![chrono::Utc::now().timestamp_millis() + RETRY_DELAY_MS, newer.id],
                )?;
                Ok(())
            }).await??;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_ten_connection_preserves_both_memories_and_exact_quotes() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("pluto-day-ten-{}", std::process::id()));
        std::fs::create_dir(&directory)?;
        let result = (|| {
            let path = directory.join("ltm.sqlite");
            let mut store = LtmStore::open(&path)?;
            let texts = [
                "The Day 10 advent video was blocked because Activity Studio was unresponsive.",
                "The Day 10 advent video request was re-staged and is awaiting import.",
            ];
            let mut history = ChatHistory::default();
            for text in texts {
                history.push("user", text.into());
            }
            store.store_sources("day-ten", 2, render_sources(&history, "day-ten", 0, 2))?;
            for (index, key) in ["day-10-blocker", "day-10-restaging"]
                .into_iter()
                .enumerate()
            {
                let source_ref = format!("day-ten:message:{index}");
                let mut spans = Vec::new();
                label_passage(&mut spans, &source_ref, texts[index], true);
                let output = json!([{
                    "key": key, "category": "project_fact", "entity": null,
                    "topic": "Day 10 advent video", "content": texts[index],
                    "active_evidence_id": "S1", "supporting_evidence_ids": [],
                    "hidden_layers": [], "stage": "progress"
                }]);
                let facts = parse_facts(&output.to_string(), &spans, &source_ref)?;
                store.commit_batch("day-ten", index, index + 1, facts, index + 1, vec![])?;
                if index == 0 {
                    let first = store
                        .next_consolidation()?
                        .context("Expected first memory")?;
                    assert!(store.nearby_parent(&first)?.is_none());
                    assert!(!store.finish_consolidation(&first, None)?);
                }
            }

            let newer = store.next_consolidation()?.context("Expected new memory")?;
            let older = store
                .nearby_parent(&newer)?
                .context("Expected Studio blocker")?;
            let timeline = verified_timeline(&older, &newer)
                .context("Expected the two verified milestones")?;
            assert_eq!(
                timeline.content,
                format!("Earlier: {} Latest update: {}", texts[0], texts[1])
            );
            assert_eq!(timeline.evidence.len(), 2);
            assert!(verified_timeline(&newer, &older).is_none());
            let sentence = "The Day 10 advent video was re-staged after the unresponsive Studio blocked it. The replacement is awaiting import.";
            assert!(
                resolve_proposal(
                    Proposal {
                        content: sentence.into(),
                        older_id: "B1".into(),
                        newer_id: "B1".into()
                    },
                    &older,
                    &newer
                )
                .is_none()
            );
            assert!(resolve_proposal(Proposal {
                content: "Activity Studio was unresponsive and the Day 10 advent video was blocked.".into(),
                older_id: "A1".into(), newer_id: "B1".into()
            }, &older, &newer).is_none());
            let fact = resolve_proposal(
                Proposal {
                    content: sentence.into(),
                    older_id: "A1".into(),
                    newer_id: "B1".into(),
                },
                &older,
                &newer,
            )
            .context("Expected distinct sources")?;
            assert!(store.finish_consolidation(&newer, Some((&older, &fact)))?);
            assert!(!store.finish_consolidation(&newer, Some((&older, &fact)))?);
            let tree = store.explorer_tree()?;
            assert_eq!(tree.topics.len(), 2);
            assert_eq!(tree.connections.len(), 1);
            let connection = &tree.connections[0];
            assert_eq!(connection.depth, 1);
            assert_eq!(connection.older_key, "day-10-blocker");
            assert_eq!(connection.newer_key, "day-10-restaging");
            let detail = store.clock_topic(&connection.key, 0)?;
            assert_eq!(detail.versions[0].content, sentence);
            assert_eq!(detail.versions[0].evidence[0].quote, texts[1]);
            assert_eq!(detail.versions[0].evidence[1].quote, texts[0]);
            assert_eq!(detail.parents.len(), 2);
            assert_eq!(detail.parents[0].content, texts[0]);
            assert_eq!(detail.parents[1].content, texts[1]);
            assert!(
                store
                    .search("Day 10 advent video", None, None, 10, false)?
                    .iter()
                    .any(|fact| fact.content == sentence)
            );
            assert!(store.next_consolidation()?.is_none());
            Ok(())
        })();
        std::fs::remove_dir_all(directory)?;
        result
    }
}
