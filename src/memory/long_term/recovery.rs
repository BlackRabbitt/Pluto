use super::*;

pub(super) struct ChunkFailure {
    pub source_ref: String,
    pub char_start: usize,
    pub reason: &'static str,
}

#[derive(Serialize)]
pub struct FailurePage {
    failures: Vec<FailureRow>,
    next_after: Option<i64>,
}

#[derive(Serialize)]
struct FailureRow {
    id: i64,
    source_ref: String,
    message_seq: usize,
    char_start: usize,
    reason: String,
    runs: u32,
    last_failed_at_utc: Option<String>,
    retry_queued: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayRequest {
    Queued,
    AlreadyQueued,
    NotFound,
    Disabled,
    Busy,
}

pub(super) fn migrate(connection: &mut Connection) -> Result<()> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if current < RECOVERY_SCHEMA_VERSION {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS ltm_extraction_failures (
                failure_id INTEGER PRIMARY KEY AUTOINCREMENT,
                source_ref TEXT NOT NULL REFERENCES ltm_sources(source_ref) ON DELETE CASCADE,
                char_start INTEGER NOT NULL,
                batch_start INTEGER NOT NULL,
                batch_end INTEGER NOT NULL,
                context_end INTEGER NOT NULL,
                reason TEXT NOT NULL,
                runs INTEGER NOT NULL DEFAULT 1,
                last_failed_at_ms INTEGER NOT NULL,
                UNIQUE(source_ref,char_start)
            );",
        )?;
        tx.pragma_update(None, "user_version", RECOVERY_SCHEMA_VERSION)?;
    }
    tx.commit()?;
    Ok(())
}

fn read_index(row: &rusqlite::Row<'_>, col: usize) -> rusqlite::Result<usize> {
    let v = row.get::<_, i64>(col)?;
    usize::try_from(v).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            col,
            rusqlite::types::Type::Integer,
            Box::new(error),
        )
    })
}

pub(super) fn record(
    connection: &Connection,
    batch_start: usize,
    batch_end: usize,
    context_end: usize,
    failure: ChunkFailure,
    now: i64,
) -> Result<()> {
    connection.execute(
        "INSERT INTO ltm_extraction_failures(
             source_ref,char_start,batch_start,batch_end,context_end,reason,last_failed_at_ms)
         VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(source_ref,char_start) DO UPDATE SET
             reason=excluded.reason,runs=runs+1,last_failed_at_ms=excluded.last_failed_at_ms",
        params![
            failure.source_ref,
            i64::try_from(failure.char_start)?,
            i64::try_from(batch_start)?,
            i64::try_from(batch_end)?,
            i64::try_from(context_end)?,
            failure.reason,
            now
        ],
    )?;
    Ok(())
}

impl LtmHarness {
    pub async fn extraction_failures(&self, after: i64) -> Result<FailurePage> {
        if !Config::load_from(&self.settings)?.long_term_memory {
            return Ok(FailurePage {
                failures: vec![],
                next_after: None,
            });
        }
        let database = self.database.clone();
        let mut page =
            tokio::task::spawn_blocking(move || LtmStore::open(&database)?.failures(after))
                .await??;
        let pending = self.replaying.lock().unwrap();
        for row in &mut page.failures {
            row.retry_queued = pending.contains(&row.id);
        }
        Ok(page)
    }

    pub async fn retry_extraction(&self, id: i64) -> Result<ReplayRequest> {
        if !Config::load_from(&self.settings)?.long_term_memory {
            return Ok(ReplayRequest::Disabled);
        }
        let database = self.database.clone();
        let found =
            tokio::task::spawn_blocking(move || LtmStore::open(&database)?.contains_failure(id))
                .await??;
        if !found {
            return Ok(ReplayRequest::NotFound);
        }
        let mut pending = self.replaying.lock().unwrap();
        if !pending.insert(id) {
            return Ok(ReplayRequest::AlreadyQueued);
        }
        if self.replay_queue.try_send(id).is_err() {
            pending.remove(&id);
            return Ok(ReplayRequest::Busy);
        }
        Ok(ReplayRequest::Queued)
    }
}

struct ReplayInput {
    chunk: SourceChunk,
    messages: Vec<(String, String)>,
    context_start: usize,
    batch_start: usize,
    batch_end: usize,
}

impl LtmStore {
    pub(super) fn failed_chunk_count(&self) -> Result<usize> {
        Ok(self.connection.query_row(
            "SELECT COUNT(*) FROM ltm_extraction_failures",
            [],
            |row| read_index(row, 0),
        )?)
    }

    fn contains_failure(&self, id: i64) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM ltm_extraction_failures WHERE failure_id=?1)",
            [id],
            |row| row.get(0),
        )?)
    }

    fn failures(&self, after: i64) -> Result<FailurePage> {
        const PAGE: usize = 20;
        let mut stmt = self.connection.prepare(
            "SELECT f.failure_id,f.source_ref,s.message_seq,f.char_start,f.reason,f.runs,f.last_failed_at_ms
             FROM ltm_extraction_failures f JOIN ltm_sources s USING(source_ref)
             WHERE f.failure_id>?1 ORDER BY f.failure_id LIMIT ?2",
        )?;
        let mut failures = stmt
            .query_map(params![after, i64::try_from(PAGE + 1)?], |row| {
                Ok(FailureRow {
                    id: row.get(0)?,
                    source_ref: row.get(1)?,
                    message_seq: read_index(row, 2)?,
                    char_start: read_index(row, 3)?,
                    reason: row.get(4)?,
                    runs: row.get(5)?,
                    last_failed_at_utc: timestamp_iso_utc(row.get(6)?),
                    retry_queued: false,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_after = if failures.len() > PAGE {
            failures.truncate(PAGE);
            failures.last().map(|row| row.id)
        } else {
            None
        };
        Ok(FailurePage {
            failures,
            next_after,
        })
    }

    fn replay_input(&self, id: i64) -> Result<Option<ReplayInput>> {
        let saved = self.connection.query_row(
            "SELECT s.source_ref,s.chat_id,s.message_seq,s.source_kind,s.role,s.timestamp_ms,
                    s.tool_call_id,s.tool_name,s.tool_action,s.tool_status,s.tool_args_json,s.content,
                    f.char_start,f.batch_start,f.batch_end,f.context_end
             FROM ltm_extraction_failures f JOIN ltm_sources s USING(source_ref) WHERE f.failure_id=?1",
            [id], |r| {
                let kind: String = r.get(3)?;
                Ok((LtmSource {
                    source_ref: r.get(0)?,
                    chat_id: r.get(1)?,
                    message_seq: read_index(r, 2)?,
                    source_kind: if kind == "message" { "message" } else { "tool_result" },
                    role: r.get(4)?,
                    timestamp_ms: r.get(5)?,
                    tool_call_id: r.get(6)?,
                    tool_name: r.get(7)?,
                    tool_action: r.get(8)?,
                    tool_status: r.get(9)?,
                    tool_args_json: r.get(10)?,
                    content: r.get(11)?,
                }, read_index(r, 12)?, read_index(r, 13)?, read_index(r, 14)?, read_index(r, 15)?))
            },
        ).optional()?;
        let Some((source, char_start, batch_start, batch_end, context_end)) = saved else {
            return Ok(None);
        };
        let chunk = render_source_chunks(&[source])
            .into_iter()
            .find(|chunk| chunk.char_start == char_start)
            .context("Archived LTM chunk no longer matches the recorded failure")?;
        let mut stmt = self.connection.prepare(
            "SELECT message_seq,role,content FROM ltm_sources WHERE chat_id=?1
             AND message_seq>=?2 AND message_seq<?3 AND source_kind='message' ORDER BY message_seq",
        )?;
        let first = chunk
            .message_seq
            .saturating_sub(MAX_CONTEXT_MESSAGES_PER_SIDE.max(PURCHASE_CONTEXT_MESSAGES));
        let last = context_end.min(
            chunk
                .message_seq
                .saturating_add(MAX_CONTEXT_MESSAGES_PER_SIDE + 1),
        );
        ensure!(
            chunk.message_seq < last,
            "Invalid LTM replay context boundary"
        );
        let mut rows = stmt.query(params![
            chunk.chat_id,
            i64::try_from(first)?,
            i64::try_from(last)?
        ])?;
        // Keep absolute citation indexes with only the original context window.
        let mut messages = vec![(String::new(), String::new()); last - first];
        while let Some(row) = rows.next()? {
            let seq = read_index(row, 0)?;
            messages[seq - first] = (row.get(1)?, row.get(2)?);
        }
        ensure!(
            !messages[chunk.message_seq - first].0.is_empty(),
            "Missing active message in LTM archive"
        );
        Ok(Some(ReplayInput {
            chunk,
            messages,
            context_start: first,
            batch_start,
            batch_end,
        }))
    }

    fn complete_replay(&mut self, id: i64, input: ReplayInput, result: Extraction) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Memory may have been cleared while the model was running. Never resurrect it.
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM ltm_extraction_failures WHERE failure_id=?1)",
            [id],
            |row| row.get(0),
        )?;
        if exists {
            let now = chrono::Utc::now().timestamp_millis();
            match result {
                Extraction::Facts(facts) => {
                    Self::save_facts(
                        &tx,
                        &input.chunk.chat_id,
                        input.batch_start,
                        input.batch_end,
                        facts,
                        now,
                    )?;
                    tx.execute(
                        "DELETE FROM ltm_extraction_failures WHERE failure_id=?1",
                        [id],
                    )?;
                }
                Extraction::Failed(reason) => {
                    tx.execute(
                        "UPDATE ltm_extraction_failures SET reason=?2,runs=runs+1,last_failed_at_ms=?3 WHERE failure_id=?1",
                        params![id, reason, now],
                    )?;
                }
                Extraction::Disabled => {}
            }
        }
        tx.commit()?;
        Ok(())
    }
}

pub(super) async fn replay(
    settings: &Path,
    database: &Path,
    client: &reqwest::Client,
    inference: &InferenceCoordinator,
    log: &LogSender,
    capture_next: &Arc<StdMutex<std::collections::BTreeSet<String>>>,
    id: i64,
) -> Result<()> {
    if !Config::load_from(settings)?.long_term_memory {
        return Ok(());
    }
    let path = database.to_owned();
    let input = tokio::task::spawn_blocking(move || {
        let store = LtmStore::open(&path)?;
        match store.replay_input(id) {
            Ok(input) => Ok(input),
            Err(error) => {
                store.connection.execute(
                    "UPDATE ltm_extraction_failures SET reason='archived_source_unavailable',
                     runs=runs+1,last_failed_at_ms=?2 WHERE failure_id=?1",
                    params![id, chrono::Utc::now().timestamp_millis()],
                )?;
                Err(error)
            }
        }
    })
    .await??;
    let Some(input) = input else { return Ok(()) };
    let trace =
        Trace::new(Some(log.clone()), Some(&input.chunk.chat_id)).with_payload_capture(false);
    let extraction = extract(
        settings,
        client,
        inference,
        &input.chunk.chat_id,
        MessageContext {
            start: input.context_start,
            messages: &input.messages,
        },
        &input.chunk,
        &trace,
        capture_next,
    )
    .await;
    let result = if !Config::load_from(settings)?.long_term_memory {
        Extraction::Disabled
    } else {
        extraction.unwrap_or_else(|error| Extraction::Failed(batch_failure_kind(&error)))
    };
    let outcome = match &result {
        Extraction::Facts(facts) if facts.is_empty() => "checked_no_fact",
        Extraction::Facts(_) => "checked_with_candidates",
        Extraction::Failed(reason) => reason,
        Extraction::Disabled => "disabled",
    };
    let path = database.to_owned();
    tokio::task::spawn_blocking(move || LtmStore::open(&path)?.complete_replay(id, input, result))
        .await??;
    trace.record(
        "ltm_replay_finished",
        || json!({"failure_id":id,"outcome":outcome}),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_store(name: &str, check: impl FnOnce(&Path, LtmStore) -> Result<()>) -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "pluto-recovery-{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir(&dir)?;
        let path = dir.join("ltm.sqlite");
        let result = LtmStore::open(&path).and_then(|store| check(&path, store));
        std::fs::remove_dir_all(dir)?;
        result
    }

    fn failure(chunk: &SourceChunk) -> ChunkFailure {
        ChunkFailure {
            source_ref: chunk.source_ref.clone(),
            char_start: chunk.char_start,
            reason: "invalid_json",
        }
    }

    #[test]
    fn recovery_survives_reopen_and_targets_the_exact_unicode_chunk() -> Result<()> {
        with_store("reopen", |path, mut store| {
            let mut history = ChatHistory::default();
            history.push("user", "é".repeat(4_000));
            let sources = render_sources(&history, "test", 0, 1);
            let chunks = render_source_chunks(&sources);
            let second = &chunks[1];
            assert!(second.char_start > 0);
            store.store_sources("test", 1, sources)?;
            store.commit_batch("test", 0, 1, vec![], 1, vec![failure(second)])?;
            drop(store);

            let mut store = LtmStore::open(path)?;
            let page = store.failures(0)?;
            assert_eq!(page.failures.len(), 1);
            assert_eq!(page.failures[0].char_start, second.char_start);
            let id = page.failures[0].id;
            let input = store.replay_input(id)?.context("reopened retry record")?;
            assert_eq!(input.chunk.text, second.text);
            store.complete_replay(id, input, Extraction::Facts(vec![]))?;
            assert_eq!(store.failed_chunk_count()?, 0);
            assert_eq!(store.bookmark("test")?, 1);
            assert_eq!(store.source_bookmark("test")?, 1);
            Ok(())
        })
    }

    #[test]
    fn in_flight_recovery_cannot_resurrect_cleared_memory() -> Result<()> {
        with_store("clear", |_, mut store| {
            let mut history = ChatHistory::default();
            history.push("user", "The daily page deadline is 07:30 CET.".into());
            let sources = render_sources(&history, "test", 0, 1);
            let chunks = render_source_chunks(&sources);
            let original =
                explicit_daily_page_deadline(MessageContext::full(history.messages()), &chunks[0])
                    .context("verified source")?;
            store.store_sources("test", 1, sources)?;
            store.commit_batch("test", 0, 1, vec![], 1, vec![failure(&chunks[0])])?;
            let id = store.failures(0)?.failures[0].id;
            let input = store.replay_input(id)?.context("queued retry")?;
            store.clear(&[("test".into(), 1)])?;
            store.complete_replay(id, input, Extraction::Facts(vec![original]))?;
            assert_eq!(store.failed_chunk_count()?, 0);
            assert!(
                store
                    .search("daily page deadline", None, None, 10, true)?
                    .is_empty()
            );
            assert_eq!(store.bookmark("test")?, 1);
            Ok(())
        })
    }

    #[test]
    fn migration_preserves_existing_facts_and_does_not_invent_failures() -> Result<()> {
        with_store("migration", |path, mut store| {
            let mut history = ChatHistory::default();
            history.push("user", "The daily page deadline is 07:30 CET.".into());
            let sources = render_sources(&history, "test", 0, 1);
            let chunks = render_source_chunks(&sources);
            let fact =
                explicit_daily_page_deadline(MessageContext::full(history.messages()), &chunks[0])
                    .context("verified source")?;
            store.store_sources("test", 1, sources)?;
            store.commit_batch("test", 0, 1, vec![fact], 1, vec![])?;
            store
                .connection
                .execute_batch("DROP TABLE ltm_extraction_failures; PRAGMA user_version=6;")?;
            drop(store);
            let store = LtmStore::open(path)?;
            assert_eq!(store.failed_chunk_count()?, 0);
            assert_eq!(
                store
                    .search("daily page deadline", None, None, 10, true)?
                    .len(),
                1
            );
            assert_eq!(store.bookmark("test")?, 1);
            Ok(())
        })
    }
}
