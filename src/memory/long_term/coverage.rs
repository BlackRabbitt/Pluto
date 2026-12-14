//! Bookmarks are exclusive message counts. Neither is proof a claim was extracted.
use super::*;

#[derive(Serialize)]
pub(super) struct TurnCoverage {
    total: usize,
    summarized: usize,
    extracted: Option<usize>,
}

impl LtmHarness {
    // Capture only counts and the internal lookup key. Never send chat text to the dashboard.
    pub fn note_turn(&self, chat: Option<String>, summarized: usize, total: usize) {
        *self.last_turn.lock().unwrap() = chat.map(|id| (id, summarized.min(total), total));
    }

    pub(super) async fn turn_coverage(&self, enabled: bool) -> Result<Option<TurnCoverage>> {
        let turn = self.last_turn.lock().unwrap().clone();
        let Some((id, summarized, total)) = turn else {
            return Ok(None);
        };
        let path = self.database.clone();
        let extracted = if enabled {
            Some(
                tokio::task::spawn_blocking(move || LtmStore::open(&path)?.bookmark(&id))
                    .await??
                    .min(total),
            )
        } else {
            None
        };
        Ok(Some(TurnCoverage {
            total,
            summarized,
            extracted,
        }))
    }
}

// Also check lagging chats when an older inner hit would otherwise short-circuit recall.
pub async fn pending_sources(path: PathBuf, query: String) -> Result<Vec<serde_json::Value>> {
    tokio::task::spawn_blocking(move || pending_matches(&path, &query)).await?
}

fn pending_matches(path: &Path, query: &str) -> Result<Vec<serde_json::Value>> {
    let terms = clock_neighborhood::anchors(query);
    let Some(fts) = fts_query(&terms.into_iter().collect::<Vec<_>>().join(" ")) else {
        return Ok(vec![]);
    };
    let store = LtmStore::open(path)?;
    let mut stmt = store.connection.prepare(
        "SELECT s.source_ref,s.content,s.timestamp_ms,s.message_seq FROM ltm_source_fts
             JOIN ltm_sources s ON s.source_id=ltm_source_fts.rowid
             JOIN ltm_source_bookmarks a ON a.chat_id=s.chat_id
             LEFT JOIN ltm_bookmarks b ON b.chat_id=s.chat_id
             WHERE ltm_source_fts MATCH ?1 AND s.role='user' AND s.source_kind='message'
             AND s.message_seq>=coalesce(b.indexed_seq,0) AND s.message_seq<a.indexed_seq
             ORDER BY bm25(ltm_source_fts),s.timestamp_ms DESC,s.message_seq DESC LIMIT 8",
    )?;
    let rows = stmt.query_map([fts], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut out = vec![];
    for row in rows {
        let (reference, text, time, index) = row?;
        if !contains_secret_marker(&text) && outer_recall::relevant(query, &text) {
            out.push(json!({"source_reference":reference,"observed_at_ms":time,"message_seq":index,"excerpt":text.chars().take(360).collect::<String>()}));
            if out.len() == 3 {
                break;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn pending_sources_respect_exclusive_bookmarks() -> Result<()> {
        let mut h = ChatHistory::default();
        for t in [
            "Harbor ferry Monday",
            "Harbor ferry Tuesday",
            "Harbor token=bad",
            "Harbor ferry?",
        ] {
            h.push("user", t.into())
        }
        let path = std::env::temp_dir().join(format!(
            "pluto-gap-{}.sqlite",
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let mut store = LtmStore::open(&path)?;
        store.store_sources("trip", 3, render_sources(&h, "trip", 0, 3))?;
        store.commit_batch("trip", 0, 1, vec![], 1, vec![])?;
        let hits = pending_sources(path.clone(), "Harbor ferry".into()).await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["source_reference"], "trip:message:1");
        store.commit_batch("trip", 1, 3, vec![], 3, vec![])?;
        assert!(
            pending_sources(path.clone(), "Harbor ferry".into())
                .await?
                .is_empty()
        );
        drop(store);
        std::fs::remove_file(path)?;
        Ok(())
    }
}
