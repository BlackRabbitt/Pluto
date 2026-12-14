//! Compact, relevant inner links and stable outward pointers for the recall tool.
use super::{LtmStore, MemoryStage, fts_query, timestamp_iso_utc};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Serialize)]
pub struct ClockRecall {
    pub content: String,
    pub stage: Option<MemoryStage>,
    pub current: bool,
    pub depth: u32,
    pub recall_reference: String,
    pub parent_references: Vec<String>,
    pub source_references: Vec<String>,
    pub observed_at_utc: Option<String>,
}

fn fact_reference(id: i64, source: &str) -> String {
    format!("fact:{id}:{source}")
}

pub(super) fn query_anchors(query: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.chars().count() > 1 || s.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_lowercase)
        .filter(|s| {
            !matches!(
                s.as_str(),
                "the"
                    | "what"
                    | "which"
                    | "who"
                    | "where"
                    | "when"
                    | "how"
                    | "did"
                    | "have"
                    | "has"
                    | "was"
                    | "were"
                    | "is"
                    | "are"
                    | "we"
                    | "my"
                    | "me"
                    | "our"
                    | "you"
                    | "with"
                    | "and"
                    | "or"
                    | "to"
                    | "of"
                    | "for"
                    | "in"
                    | "on"
                    | "at"
                    | "a"
                    | "an"
                    | "about"
                    | "please"
            )
        })
        .filter(|s| seen.insert(s.clone()))
        .take(12)
        .collect()
}

impl LtmStore {
    fn clock_recall_fact(&self, id: i64, source_ref: &str) -> Result<Option<ClockRecall>> {
        let row = self
            .connection
            .query_row(
                "SELECT f.content,f.clock_stage,f.status,f.clock_depth,s.timestamp_ms,
                    f.older_fact_id,f.newer_fact_id
             FROM ltm_attributed_facts f JOIN ltm_sources s ON s.source_ref=f.source_ref
             WHERE f.fact_id=?1 AND f.source_ref=?2",
                params![id, source_ref],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, u32>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((content, stage, status, depth, time, older, newer)) = row else {
            return Ok(None);
        };

        // Include only parents we can actually open through the attributed view.
        let mut parent_references = Vec::new();
        for parent_id in [older, newer].into_iter().flatten() {
            if let Some(source) = self
                .connection
                .query_row(
                    "SELECT f.source_ref FROM ltm_attributed_facts f
                 JOIN ltm_sources s ON s.source_ref=f.source_ref
                 WHERE f.fact_id=?1",
                    [parent_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                parent_references.push(fact_reference(parent_id, &source));
            }
        }
        let mut s = self.connection.prepare(
            "WITH RECURSIVE tree(id, hop) AS (
                 SELECT ?1, 0
                 UNION
                 SELECT p.fact_id,t.hop+1 FROM tree t
                   JOIN ltm_attributed_facts f ON f.fact_id=t.id
                   JOIN ltm_attributed_facts p ON p.fact_id IN (f.older_fact_id,f.newer_fact_id)
                  WHERE p.fact_id<f.fact_id
             ), sources(ref, hop) AS (
                 SELECT s.source_ref,t.hop FROM tree t
                   JOIN ltm_attributed_facts f ON f.fact_id=t.id
                   JOIN ltm_sources s ON s.source_ref=f.source_ref
                 UNION ALL
                 SELECT s.source_ref,t.hop FROM tree t
                   JOIN ltm_fact_sources link ON link.fact_id=t.id
                   JOIN ltm_sources s USING(source_id)
             )
             SELECT ref FROM sources GROUP BY ref ORDER BY min(hop),ref LIMIT 12",
        )?;
        let source_references = s
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(ClockRecall {
            content,
            stage: MemoryStage::from_sql(stage),
            current: status == "active",
            depth,
            recall_reference: fact_reference(id, source_ref),
            parent_references,
            source_references,
            observed_at_utc: time.and_then(timestamp_iso_utc),
        }))
    }

    pub(super) fn clock_recall_inner(
        &self,
        query: &str,
        topic: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ClockRecall>> {
        let anchors = query_anchors(query);
        // Depth never wins on a lone shared brand or a generic word.
        // Match every focused anchor, otherwise use normal outer recall.
        if anchors.len() < 2 {
            return Ok(Vec::new());
        }
        let Some(fts) = fts_query(&anchors.join(" ")).map(|q| q.replace(" OR ", " AND ")) else {
            return Ok(Vec::new());
        };
        let mut statement = self.connection.prepare(
            "SELECT f.fact_id,f.source_ref
             FROM ltm_fts JOIN ltm_attributed_facts f ON f.fact_id=ltm_fts.rowid
             JOIN ltm_attributed_facts latest ON latest.fact_id=f.newer_fact_id
             WHERE ltm_fts MATCH ?1 AND f.status='active' AND latest.status='active'
               AND f.clock_depth>0 AND f.older_fact_id IS NOT NULL
               AND (?2 IS NULL OR lower(f.topic)=lower(?2))
             ORDER BY f.clock_depth DESC,bm25(ltm_fts),f.fact_id DESC LIMIT ?3",
        )?;
        let seeds = statement
            .query_map(params![fts, topic, i64::try_from(limit.min(3))?], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut results = Vec::new();
        for (id, source) in seeds {
            if let Some(hit) = self.clock_recall_fact(id, &source)?
                && hit.parent_references.len() == 2
                && hit.source_references.len() >= 2
            {
                results.push(hit);
            }
        }
        Ok(results)
    }
}

pub async fn recall_inner(
    path: PathBuf,
    query: String,
    topic: Option<String>,
    limit: usize,
) -> Result<Vec<ClockRecall>> {
    tokio::task::spawn_blocking(move || {
        LtmStore::open(&path)?.clock_recall_inner(&query, topic.as_deref(), limit)
    })
    .await?
}

pub async fn recall_clock_fact(
    path: PathBuf,
    id: i64,
    source: String,
) -> Result<Option<ClockRecall>> {
    tokio::task::spawn_blocking(move || LtmStore::open(&path)?.clock_recall_fact(id, &source))
        .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recall_demands_focused_anchors_and_deduplicates() {
        assert_eq!(query_anchors("What was our Sony TV? TV"), ["sony", "tv"]);
        assert_eq!(query_anchors("What is Sony?"), ["sony"]);
    }
    #[tokio::test]
    async fn tv_depth_two_keeps_three_archive_pointers_after_reopen() -> Result<()> {
        use super::super::{ChatHistory, render_sources};
        let root = std::env::temp_dir().join(format!(
            "pluto-inner-tv-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir(&root)?;
        let path = root.join("ltm.sqlite");
        let fixture = [
            "I am looking for a living room TV.",
            "I am comparing Sony and TCL TVs.",
            "I bought the Sony TV.",
        ];
        let result = async {
            {
                let mut store = LtmStore::open(&path)?;
                let mut history = ChatHistory::default();
                for text in fixture { history.push("user",text.to_string()); }
                store.store_sources("tv",3,render_sources(&history,"tv",0,3))?;
                let rows = [
                    (1, 0, "Shopping for a TV.", 0, None, None),
                    (2, 1, "Sony and TCL TV comparison underway.", 0, None, None),
                    (3, 1, "Shopping led to a Sony and TCL TV comparison.", 1, Some(1), Some(2)),
                    (4, 2, "Sony TV bought.", 0, None, None),
                    (5, 2, "Sony TV bought after comparison with TCL.", 2, Some(3), Some(4)),
                ];
                for (id, seq, content, depth, older, newer) in rows {
                    store.connection.execute(
                        "INSERT INTO ltm_facts(fact_id,chat_id,source_seq_start,source_seq_end,
                            fact_key,category,topic,content,confidence,extraction_version,created_at_ms,
                            source_ref,layer,clock_key,clock_stage,clock_depth,older_fact_id,newer_fact_id)
                         VALUES(?1,'tv',?2,?2+1,?3,'context','TV shopping',?4,1,1,0,
                                ?5,'durable',?3,'progress',?6,?7,?8)",
                        params![id,seq,format!("tv-key-{id}"),content,format!("tv:message:{seq}"),depth,older,newer],
                    )?;
                }
            }
            let hits = recall_inner(path.clone(), "Sony TCL TV".into(), None, 2).await?;
            assert_eq!(hits.len(), 2);
            let deepest = &hits[0];
            assert_eq!(deepest.depth, 2);
            assert_eq!(deepest.parent_references.len(),2);
            assert_eq!(deepest.source_references.iter().collect::<BTreeSet<_>>().len(),3);
            for (i,text) in fixture.into_iter().enumerate() {
                let source = format!("tv:message:{i}");
                assert!(deepest.source_references.contains(&source));
                let raw = super::super::source_detail(path.clone(),source,0,500).await?.unwrap();
                assert_eq!(raw.content,text);
            }
            let parent = recall_clock_fact(path.clone(),3,"tv:message:1".into()).await?.unwrap();
            assert_eq!(parent.depth,1);
            assert_eq!(parent.source_references.len(),2);
            assert!(recall_clock_fact(path.clone(),3,"tv:message:0".into()).await?.is_none());

            // A superseded latest parent must not keep the inner brief in default recall.
            let store = LtmStore::open(&path)?;
            store.connection.execute("UPDATE ltm_facts SET status='superseded' WHERE fact_id=4", [])?;
            let later_hits = recall_inner(path.clone(),"Sony TCL TV".into(),None,3).await?;
            assert_eq!(later_hits.len(),1);
            assert_eq!(later_hits[0].depth,1);
            assert!(recall_clock_fact(path.clone(),5,"tv:message:2".into()).await?.is_some());
            Ok(())
        }.await;
        std::fs::remove_dir_all(root)?;
        result
    }
}
