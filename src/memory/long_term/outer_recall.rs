//! FTS uses OR for candidate generation. Do not return an unrelated memory
//! just because it shares a common word with a multi-term query.
use super::*;

pub(super) fn relevant(query: &str, text: &str) -> bool {
    let terms = clock_recall::query_anchors(query);
    let words = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    let Some(first) = terms.first() else {
        return false;
    };
    if terms.len() > 2 && !words.contains(first) {
        return false;
    }
    for (i, t) in terms.iter().enumerate() {
        if t.chars().all(|c| c.is_ascii_digit()) {
            if !words.contains(t) {
                return false;
            }
            // A day number, scene, issue, etc. must belong to its own label.
            if i > 0
                && matches!(
                    terms[i - 1].as_str(),
                    "day"
                        | "scene"
                        | "episode"
                        | "chapter"
                        | "part"
                        | "issue"
                        | "version"
                        | "week"
                        | "step"
                )
                && !words.windows(2).any(|p| p == &terms[i - 1..=i])
            {
                return false;
            }
        }
    }
    terms.iter().filter(|w| words.contains(w)).count() >= terms.len().min(2)
}

impl LtmStore {
    fn linked_limits(&self, source: &str) -> Result<Vec<LtmFact>> {
        let mut stmt=self.connection.prepare_cached(
            "SELECT f.category,f.entity,f.topic,f.content,f.confidence,f.chat_id,f.source_seq_start,f.source_seq_end,
              f.source_ref,f.layer,f.hierarchy_json,f.node_id,s.timestamp_ms,f.hidden_layers_json,f.evidence_json,
              f.clock_key,f.clock_stage,f.status,f.clock_depth
             FROM ltm_attributed_facts f JOIN ltm_sources s ON s.source_ref=f.source_ref
             WHERE f.status='active' AND f.clock_depth=0 AND f.clock_key IN (
                SELECT v.clock_key FROM ltm_sources origin JOIN ltm_fact_sources refs USING(source_id)
                JOIN ltm_attributed_facts v USING(fact_id) WHERE origin.source_ref=?1
                AND v.clock_key LIKE 'task-limit-%' AND origin.chat_id=v.chat_id)
             ORDER BY s.timestamp_ms DESC,s.message_seq DESC LIMIT 3")?;
        Ok(stmt
            .query_map([source], read_ltm_fact)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn recall_outer(
        &self,
        query: &str,
        topic: Option<&str>,
        limit: usize,
        include_sources: bool,
    ) -> Result<(Vec<LtmFact>, Vec<LtmSourceHit>)> {
        let mut facts = self.search_at_depth(query, topic, None, 10, false, true)?;
        facts.retain(|f| {
            relevant(
                query,
                &format!(
                    "{} {} {}",
                    f.content,
                    f.topic.as_deref().unwrap_or_default(),
                    f.entity.as_deref().unwrap_or_default()
                ),
            )
        });
        let mut sources = vec![];
        let anchors = clock_recall::query_anchors(query);
        let complete = facts.iter().any(|f| {
            let words = f.content.to_lowercase();
            anchors.iter().all(|term| {
                words
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| w == term)
            })
        });
        if include_sources || (!complete && topic.is_none()) {
            let mut has_limit = false;
            for source in self.search_sources(query, 24)? {
                if contains_secret_marker(&source.preview) || !relevant(query, &source.preview) {
                    continue;
                }
                if source.role.as_deref() == Some("user") && topic.is_none() {
                    for fact in self.linked_limits(&source.source_ref)? {
                        if !facts.iter().any(|f| f.memory_key == fact.memory_key) {
                            has_limit = true;
                            facts.insert(0, fact);
                        }
                    }
                }
                if !include_sources && source.role.as_deref() != Some("user") {
                    // A successful tool invocation can still report a nonzero
                    // exit code. Check the full stored payload, not the preview.
                    if source.source_kind != "tool_result"
                        || self.connection.query_row(
                            "SELECT EXISTS(SELECT 1 FROM ltm_ineligible_tools WHERE source_ref=?1)",
                            [&source.source_ref],
                            |row| row.get::<_, bool>(0),
                        )?
                    {
                        continue;
                    }
                }
                sources.push(source);
                if sources.len() == 3 {
                    break;
                }
            }
            if !include_sources && has_limit {
                sources.clear();
            } else if !include_sources && !facts.is_empty() {
                sources.truncate(1);
            }
        }
        facts.truncate(limit);
        for fact in &mut facts {
            omit_old_detail(fact);
        }
        Ok((facts, sources))
    }
}
