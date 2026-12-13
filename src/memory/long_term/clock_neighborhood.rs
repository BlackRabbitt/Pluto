//! Gather the memory-clock neighborhood before the local model proposes a fact.
//! Sources must predate the active assertion and still match its own wording.
use super::{
    LtmStore, MAX_CONTEXT_MESSAGES_PER_SIDE, RELATED_SOURCE_LIMIT, SourceChunk, fts_query,
};
use anyhow::Result;
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};

const BRANCH_LIMIT: i64 = 20;
const EXCERPT_CHARS: usize = 520;

pub(super) fn anchors(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.chars().count() >= 3 || s.eq_ignore_ascii_case("tv"))
        .map(str::to_lowercase)
        .filter(|s| {
            !matches!(
                s.as_str(),
                "the"
                    | "and"
                    | "for"
                    | "this"
                    | "that"
                    | "with"
                    | "can"
                    | "you"
                    | "was"
                    | "have"
                    | "what"
                    | "one"
                    | "need"
                    | "want"
                    | "found"
                    | "would"
                    | "from"
                    | "then"
                    | "were"
                    | "they"
                    | "about"
                    | "just"
                    | "some"
                    | "other"
                    | "there"
                    | "said"
                    | "look"
                    | "looking"
                    | "into"
                    | "review"
                    | "reviewing"
                    | "currently"
                    | "today"
                    | "later"
            )
        })
        .map(|w| if w == "tvs" { "tv".into() } else { w })
        .take(32)
        .collect()
}

fn best_excerpt(text: &str, query: &BTreeSet<String>, minimum: usize) -> Option<(usize, String)> {
    // Evaluate fixed windows in the original text. Do not edit the text we cite.
    let mut best: Option<(usize, String)> = None;
    let starts = std::iter::once(0).chain(
        text.char_indices()
            .filter(|(_, c)| c.is_whitespace())
            .map(|(i, c)| i + c.len_utf8()),
    );
    let mut sample = 0;
    for start in starts {
        if start < sample {
            continue;
        }
        sample = start.saturating_add(100);
        let excerpt = text[start..]
            .chars()
            .take(EXCERPT_CHARS)
            .collect::<String>();
        let score = anchors(&excerpt).intersection(query).count();
        if score >= minimum && best.as_ref().is_none_or(|(old, _)| score > *old) {
            best = Some((score, excerpt.trim().to_owned()));
        }
    }
    best
}

#[derive(Default)]
pub(super) struct Neighborhood {
    pub(super) excerpts: Vec<(String, String)>,
    pub(super) archive_candidates: usize,
    pub(super) linked_candidates: usize,
}

impl LtmStore {
    pub(super) fn clock_neighborhood(
        &self,
        query: &str,
        chunk: &SourceChunk,
    ) -> Result<Neighborhood> {
        let terms = anchors(query);
        if terms.len() < 2 {
            return Ok(Neighborhood::default());
        }
        let query = terms
            .iter()
            .cloned()
            .chain(terms.contains("tv").then_some("tvs".into()))
            .collect::<Vec<_>>()
            .join(" ");
        let Some(query) = fts_query(&query) else {
            return Ok(Neighborhood::default());
        };
        // Earlier nearby messages are already drawn from the open transcript.
        // Look further back in the same chat and across older conversations.
        let cutoff = chunk
            .message_seq
            .saturating_sub(MAX_CONTEXT_MESSAGES_PER_SIDE);
        let mut archive = self.connection.prepare(
            "SELECT s.source_ref,substr(s.content,1,4000),s.timestamp_ms,NULL
             FROM ltm_source_fts JOIN ltm_sources s ON s.source_id=ltm_source_fts.rowid
             WHERE ltm_source_fts MATCH ?1 AND s.source_ref<>?2
               AND s.source_kind='message' AND s.role='user'
               AND ((s.chat_id=?3 AND s.message_seq<?4)
                 OR (s.chat_id<>?3 AND s.timestamp_ms<?5))
             ORDER BY bm25(ltm_source_fts),s.timestamp_ms DESC,s.source_id DESC LIMIT ?6",
        )?;
        let mut linked = self.connection.prepare(
            "SELECT s.source_ref,substr(s.content,1,4000),s.timestamp_ms,f.content
             FROM ltm_fts JOIN ltm_attributed_facts f ON f.fact_id=ltm_fts.rowid
             JOIN ltm_fact_sources refs ON refs.fact_id=f.fact_id
             JOIN ltm_sources s ON s.source_id=refs.source_id
             WHERE ltm_fts MATCH ?1 AND s.source_ref<>?2 AND f.status='active'
               AND s.source_kind='message' AND s.role='user'
               AND ((s.chat_id=?3 AND s.message_seq<?4)
                 OR (s.chat_id<>?3 AND s.timestamp_ms<?5))
             ORDER BY bm25(ltm_fts),f.clock_depth DESC,s.timestamp_ms DESC,s.source_id DESC LIMIT ?6"
        )?;
        let mut pool = BTreeMap::<String, (usize, i64, bool, String)>::new();
        let mut coverage = Neighborhood::default();
        for (statement, from_fact) in [(&mut archive, false), (&mut linked, true)] {
            let rows = statement.query_map(
                params![
                    query,
                    chunk.source_ref,
                    chunk.chat_id,
                    i64::try_from(cutoff)?,
                    chunk.timestamp_ms,
                    BRANCH_LIMIT
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )?;
            for row in rows {
                let (reference, text, time, linked_fact) = row?;
                // An already attributed, closely matching fact can bridge an
                // elliptical quote, but it never substitutes for the raw source.
                let scoped = linked_fact
                    .is_some_and(|fact| anchors(&fact).intersection(&terms).count() >= 2);
                if from_fact && !scoped {
                    continue;
                }
                let Some((score, excerpt)) =
                    best_excerpt(&text, &terms, if scoped { 1 } else { 2 })
                else {
                    continue;
                };
                if from_fact {
                    coverage.linked_candidates += 1;
                } else {
                    coverage.archive_candidates += 1;
                }
                pool.entry(reference)
                    .and_modify(|prior| prior.2 |= from_fact)
                    .or_insert((score, time.unwrap_or(i64::MIN), from_fact, excerpt));
            }
        }
        let mut ranked = pool.into_iter().collect::<Vec<_>>();
        ranked.sort_by(|(ra, a), (rb, b)| {
            b.0.cmp(&a.0)
                .then(b.2.cmp(&a.2))
                .then(b.1.cmp(&a.1))
                .then(ra.cmp(rb))
        });
        coverage.excerpts = ranked
            .into_iter()
            .take(RELATED_SOURCE_LIMIT as usize)
            .map(|(reference, (_, _, _, excerpt))| (reference, excerpt))
            .collect();
        Ok(coverage)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ChatHistory, render_sources};
    use super::*;
    #[test]
    fn pre_extraction_uses_old_subject_matches_not_future_or_brand_only() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "pluto-neighborhood-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir(&dir)?;
        let result = (|| {
            let mut store = LtmStore::open(&dir.join("ltm.sqlite"))?;
            for (name, text, time) in [
                ("budget", "The living room TV budget is 800 euros.", 100),
                ("other", "I am looking at a Sony soundbar.", 101),
                ("later", "I bought a Sony living room TV.", 300),
                (
                    "same-far",
                    "A Sony and TCL living room TV both fit the cabinet.",
                    120,
                ),
            ] {
                let mut history = ChatHistory::default();
                history.push("user", text.to_string());
                let mut sources = render_sources(&history, name, 0, 1);
                sources[0].timestamp_ms = Some(time);
                store.store_sources(name, 1, sources)?;
            }
            let mut short = ChatHistory::default();
            short.push("user", "The cabinet is 140 cm wide.".into());
            let mut raw = render_sources(&short, "cabinet", 0, 1);
            raw[0].timestamp_ms = Some(110);
            store.store_sources("cabinet", 1, raw)?;
            store.connection.execute_batch(
                "INSERT INTO ltm_facts(fact_id,chat_id,source_seq_start,source_seq_end,fact_key,category,
                    topic,content,confidence,extraction_version,created_at_ms,source_ref,layer,clock_key,clock_stage)
                 VALUES(1,'cabinet',0,1,'cabinet','project_fact','living room TV',
                     'Living room TV cabinet is 140 cm wide.',1,1,1,'cabinet:message:0',
                     'durable','cabinet','standing');
                 INSERT INTO ltm_fact_sources(fact_id,source_id)
                 SELECT 1,source_id FROM ltm_sources WHERE source_ref='cabinet:message:0';"
            )?;
            let chunk = SourceChunk {
                timestamp_ms: Some(200),
                chat_id: "same-far".into(),
                source_ref: "same-far:message:8".into(),
                message_seq: 8,
                is_tool_result: false,
                char_start: 0,
                text: "HEADER\nI am comparing Sony and TCL TVs for the living room cabinet.".into(),
            };
            let hits = store.clock_neighborhood(
                "I am comparing Sony and TCL TVs for the living room cabinet.",
                &chunk,
            )?;
            let refs = hits
                .excerpts
                .iter()
                .map(|(r, _)| r.as_str())
                .collect::<Vec<_>>();
            assert_eq!(
                refs,
                [
                    "same-far:message:0",
                    "budget:message:0",
                    "cabinet:message:0"
                ]
            );
            assert_eq!(hits.archive_candidates, 2);
            assert_eq!(hits.linked_candidates, 1);
            assert!(
                !refs
                    .iter()
                    .any(|r| r.contains("other") || r.contains("later"))
            );
            for (r, quote) in hits.excerpts {
                assert!(
                    store
                        .source_detail(&r, 0, 1000)?
                        .unwrap()
                        .content
                        .contains(&quote)
                );
            }
            Ok(())
        })();
        std::fs::remove_dir_all(dir)?;
        result
    }
}
