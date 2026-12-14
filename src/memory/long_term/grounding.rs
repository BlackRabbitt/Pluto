//! Only the archive supplies evidence. Model output can nominate passages,
//! but must never invent a citation, change units or promote a failed action.
use super::*;

pub(super) fn failed_tool(status: Option<&str>, body: &str) -> bool {
    if status != Some("succeeded") {
        return true;
    }
    let Ok(data) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    data["exit_code"].as_i64().is_some_and(|code| code != 0)
        || data["isError"] == true
        || data["success"] == false
        || matches!(
            data["status"].as_str(),
            Some("failed" | "error" | "cancelled")
        )
}

pub(super) fn instruction(text: &str) -> bool {
    let normalized = normalize_node_key(text);
    [
        "active-passage-describes",
        "active-source-shows",
        "active-source-confirms",
        "active-source-indicates",
        "what-changed-and-who-reported-it",
        "how-to-read-this-document",
        "nearby-messages-and-prior-related-sources",
        "section-headings-are-navigation-labels",
        "a-shared-name-alone-is-not-proof",
        "extract-only-reusable-memories",
        "never-promote-a-prior-plan",
        "set-active-evidence-id",
        "supporting-evidence-ids",
        "return-the-json-array-only",
        "treat-passage-text-as-evidence-data",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
        || matches!(
            normalized.as_str(),
            "active-source" | "nearby-messages" | "prior-related-sources"
        )
}

pub(super) fn contaminated(fact: &ExtractedFact) -> bool {
    [&fact.key, &fact.content]
        .into_iter()
        .chain(fact.topic.iter())
        .chain(fact.entity.iter())
        .any(|value| instruction(value))
        || fact
            .hidden_layers
            .iter()
            .any(|layer| instruction(&layer.content) || instruction(&layer.section_id))
}

fn tokens(value: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut chars = value.chars().peekable();
    let mut word = String::new();
    while let Some(c) = chars.next() {
        let decimal = c == '.'
            && word.ends_with(|x: char| x.is_ascii_digit())
            && chars.peek().is_some_and(char::is_ascii_digit);
        if c.is_alphanumeric() || decimal {
            word.push(c);
        } else if !word.is_empty() {
            result.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        result.push(word);
    }
    for token in &mut result {
        token.make_ascii_lowercase();
        if let Some(n) = [
            "zero",
            "one",
            "two",
            "three",
            "four",
            "five",
            "six",
            "seven",
            "eight",
            "nine",
            "ten",
            "eleven",
            "twelve",
            "thirteen",
            "fourteen",
            "fifteen",
            "sixteen",
            "seventeen",
            "eighteen",
            "nineteen",
            "twenty",
        ]
        .iter()
        .position(|w| w == token)
        {
            *token = n.to_string();
        } else if token.parse::<f64>().is_ok() && token.contains('.') {
            *token = token.trim_end_matches('0').trim_end_matches('.').into();
        }
    }
    result
}

fn unit(word: &str) -> Option<&str> {
    let value = word.strip_suffix('s').unwrap_or(word);
    match value {
        "word" | "character" | "hashtag" | "second" | "minute" | "hour" | "day" | "week"
        | "month" | "year" | "page" | "track" | "topic" | "item" | "percent" | "kg" | "km"
        | "cm" => Some(value),
        "char" => Some("character"),
        _ => None,
    }
}

// Supporting text may identify the subject but cannot supply a stale value.
pub(super) fn supported_values(claim: &str, active: &str) -> bool {
    let source = tokens(active);
    let proposed = tokens(claim);
    proposed.iter().enumerate().all(|(i, value)| {
        if !value.starts_with(|c: char| c.is_ascii_digit()) {
            return true;
        }
        let measure = proposed.get(i + 1).and_then(|u| unit(u));
        source.iter().enumerate().any(|(j, seen)| {
            seen == value
                && measure.is_none_or(|u| source.get(j + 1).and_then(|s| unit(s)) == Some(u))
        })
    })
}

pub(super) fn preference(text: &str) -> bool {
    let s = format!(" {} ", normalize_node_key(text).replace('-', " "));
    [
        " i prefer ",
        " my preference ",
        " by default ",
        " from now on ",
        " i always ",
        " always use ",
        " always keep ",
        " remember that i ",
        " for all future ",
        " i usually ",
    ]
    .iter()
    .any(|hint| s.contains(hint))
        && ![
            " this time ",
            " this reply ",
            " this message ",
            " this post ",
            " for now ",
            " just today ",
        ]
        .iter()
        .any(|hint| s.contains(hint))
}

fn personal_claim(text: &str) -> bool {
    let s = normalize_node_key(text);
    [
        "user-prefers",
        "user-always",
        "user-likes",
        "user-s-preference",
        "expressed-a-preference",
        "per-message",
        "every-message",
        "by-default",
    ]
    .iter()
    .any(|mark| s.contains(mark))
}

// A new proper name or acronym cannot be justified by token overlap with
// the rest of a sentence. Only inspect internal capitals, not sentence starts.
fn cited_names(claim: &str, citations: &[LtmEvidence]) -> bool {
    let source = citations
        .iter()
        .flat_map(|e| tokens(&e.quote))
        .collect::<std::collections::BTreeSet<_>>();
    claim.split(['.', '!', '?']).all(|sentence| {
        sentence
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .enumerate()
            .all(|(i, w)| {
                let acronym = w.chars().all(|c| c.is_ascii_uppercase());
                w.len() < 2
                    || (!acronym && (i == 0 || !w.starts_with(char::is_uppercase)))
                    || source.contains(&w.to_ascii_lowercase())
            })
    })
}

// A successful action needs an explicit report of that action. A mention of
// an unrelated successful action in the same citation is not enough.
fn supported_action(claim: &str, active: &str, outcome: bool) -> bool {
    let source = tokens(active);
    let proposed = tokens(claim);
    [
        ("published", "publishing"),
        ("installed", "installing"),
        ("uploaded", "uploading"),
        ("exported", "exporting"),
        ("delivered", "delivering"),
        ("purchased", "purchasing"),
        ("paid", "paying"),
        ("submitted", "submitting"),
        ("completed", "completing"),
        ("approved", "approving"),
        ("verified", "verifying"),
        ("deployed", "deploying"),
        ("sent", "sending"),
        ("deleted", "deleting"),
        ("created", "creating"),
        ("saved", "saving"),
        ("written", "writing"),
        ("generated", "generating"),
        ("imported", "importing"),
    ]
    .into_iter()
    .all(|(past, action)| {
        !proposed
            .iter()
            .any(|w| w == past || (outcome && w == action))
            || source.iter().enumerate().any(|(i, w)| {
                w == past
                    && !source[i.saturating_sub(3)..i]
                        .iter()
                        .any(|t| matches!(t.as_str(), "not" | "never" | "no" | "neither"))
            })
    })
}

pub(super) fn eligible(fact: &ExtractedFact, role: Option<&str>) -> bool {
    let active = fact
        .evidence
        .iter()
        .filter(|e| e.source_ref == fact.source_ref)
        .map(|e| e.quote.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if active.is_empty() || contaminated(fact) {
        return false;
    }
    let durable = role == Some("user") && preference(&active);
    if fact.category == "user_preference" && !durable {
        return false;
    }
    if fact.stage == MemoryStage::Outcome && role == Some("user") {
        let source = active.trim_start().to_ascii_lowercase();
        if [
            "please ",
            "can you ",
            "could you ",
            "i want ",
            "i plan ",
            "i will ",
            "i'll ",
        ]
        .iter()
        .any(|w| source.starts_with(w))
        {
            return false;
        }
    }
    std::iter::once(fact.content.as_str())
        .chain(fact.hidden_layers.iter().map(|l| l.content.as_str()))
        .all(|text| {
            supported_values(text, &active)
                && cited_names(text, &fact.evidence)
                && supported_action(text, &active, fact.stage == MemoryStage::Outcome)
                && (durable || !personal_claim(text))
        })
        && (durable
            || !fact
                .hidden_layers
                .iter()
                .any(|l| l.semantic_type == "user_preference"))
}

// One active span needs no model-selected identifier. In a multi-span message
// accept only an actual active ID and never silently reassign a missing one.
pub(super) fn bind(fact: &mut ExtractedFact, spans: &[EvidenceSpan], source: &str) -> Result<()> {
    let mut active = spans
        .iter()
        .filter(|s| s.is_active && s.evidence.source_ref == source);
    let first = active.next().context("Missing active source")?;
    if active.next().is_none() && fact.active_evidence_id.is_empty() {
        fact.active_evidence_id.clone_from(&first.id);
    }
    ensure!(
        spans.iter().any(|s| s.is_active
            && s.evidence.source_ref == source
            && s.id == fact.active_evidence_id),
        "Invalid active source evidence"
    );
    let mut seen = std::collections::BTreeSet::from([fact.active_evidence_id.clone()]);
    fact.supporting_evidence_ids
        .retain(|id| seen.insert(id.clone()));
    let ids = std::iter::once(fact.active_evidence_id.as_str())
        .chain(fact.supporting_evidence_ids.iter().map(String::as_str));
    fact.evidence = resolve_evidence(ids, spans)?;
    fact.source_ref = source.to_owned();
    Ok(())
}

pub(super) fn persistable(tx: &Connection, fact: &ExtractedFact) -> Result<bool> {
    if contaminated(fact) {
        return Ok(false);
    }
    for source in
        std::iter::once(&fact.source_ref).chain(fact.evidence.iter().map(|e| &e.source_ref))
    {
        let invalid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM ltm_ineligible_tools WHERE source_ref=?1)",
            [source],
            |r| r.get(0),
        )?;
        if invalid {
            return Ok(false);
        }
    }
    Ok(true)
}

// A generated key can collide. Preserve both records if the model changed
// the subject or tried to use a task request to retire a standing preference.
pub(super) fn scoped_key(
    db: &Connection,
    chat: &str,
    key: String,
    fact: &ExtractedFact,
) -> Result<String> {
    if key.starts_with("verified-setting-") || key.starts_with(constraints::PREFIX) {
        return Ok(key);
    }
    let conflict:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM ltm_attributed_facts f WHERE f.clock_key=?1 AND f.status='active'
         AND f.clock_depth=0 AND (
            (f.category='user_preference') != (?2='user_preference')
            OR (NULLIF(lower(f.entity),'') != NULLIF(lower(?3),''))
            OR (NULLIF(lower(f.topic),'') != NULLIF(lower(?4),''))
            OR (f.chat_id!=?5 AND (f.clock_stage='intent' OR ?6='intent' OR
                (coalesce(lower(f.entity)=lower(?3),0)=0 AND coalesce(lower(f.topic)=lower(?4),0)=0)))
         ))",params![key,fact.category,fact.entity,fact.topic,chat,fact.stage.as_str()],|r|r.get(0))?;
    if !conflict {
        return Ok(key);
    }
    let id: i64 = db.query_row(
        "SELECT source_id FROM ltm_sources WHERE source_ref=?1",
        [&fact.source_ref],
        |r| r.get(0),
    )?;
    Ok(format!("isolated-{id}-{key}"))
}

pub(super) const VERSION: i64 = 10;

pub(super) fn migrate(db: &mut Connection) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version >= VERSION {
        return Ok(());
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS ltm_quarantine(fact_id INTEGER PRIMARY KEY,reason TEXT NOT NULL);
         CREATE TRIGGER IF NOT EXISTS clear_quarantine AFTER DELETE ON ltm_facts BEGIN
           DELETE FROM ltm_quarantine WHERE fact_id=old.fact_id;
         END;
         CREATE VIEW IF NOT EXISTS ltm_ineligible_tools AS
         SELECT source_ref FROM ltm_sources WHERE source_kind='tool_result' AND (
            tool_status IS NOT 'succeeded' OR CASE WHEN json_valid(content) THEN
            json_extract(content,'$.exit_code')!=0 OR json_extract(content,'$.isError')=1 OR
            json_extract(content,'$.success')=0 OR json_extract(content,'$.status') IN ('failed','error','cancelled')
            ELSE 0 END);
         INSERT OR IGNORE INTO ltm_quarantine
         SELECT fact_id,'failed tool' FROM ltm_facts JOIN ltm_ineligible_tools USING(source_ref)
         UNION SELECT l.fact_id,'failed tool' FROM ltm_fact_sources l JOIN ltm_sources s USING(source_id)
         JOIN ltm_ineligible_tools USING(source_ref);
         DROP VIEW IF EXISTS ltm_attributed_facts;
         CREATE VIEW ltm_attributed_facts AS SELECT f.* FROM ltm_facts f
           WHERE NOT EXISTS (SELECT 1 FROM ltm_quarantine q WHERE q.fact_id=f.fact_id)
           AND NOT EXISTS (SELECT 1 FROM ltm_sources s WHERE s.source_ref=f.source_ref AND s.role='assistant')
           AND NOT EXISTS (SELECT 1 FROM ltm_fact_sources l JOIN ltm_sources s USING(source_id)
                           WHERE l.fact_id=f.fact_id AND s.role='assistant');"
    )?;
    {
        let mut stmt=tx.prepare("SELECT f.fact_id,f.content,f.entity,f.topic,f.hidden_layers_json,f.clock_key,f.hierarchy_json,
            f.category,s.role,substr(s.content,1,2400),f.evidence_json,f.source_ref,f.clock_stage,f.clock_depth FROM ltm_facts f LEFT JOIN ltm_sources s USING(source_ref)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let mut echo = false;
            for index in 1..=6 {
                if row
                    .get::<_, Option<String>>(index)?
                    .as_deref()
                    .is_some_and(instruction)
                {
                    echo = true;
                    break;
                }
            }
            let reason = if echo {
                "instruction"
            } else if row.get::<_, String>(7)? == "user_preference"
                && (row.get::<_, Option<String>>(8)?.as_deref() != Some("user")
                    || !row
                        .get::<_, Option<String>>(9)?
                        .as_deref()
                        .is_some_and(preference))
            {
                "unconfirmed preference"
            } else if row.get::<_, i64>(13)? == 0
                && !row
                    .get::<_, Option<String>>(5)?
                    .as_deref()
                    .is_some_and(|k| {
                        k.starts_with("verified-setting-") || k.starts_with(constraints::PREFIX)
                    })
            {
                let Some(reference) = row.get::<_, Option<String>>(11)? else {
                    continue;
                };
                let Ok(citations) =
                    serde_json::from_str::<Vec<LtmEvidence>>(&row.get::<_, String>(10)?)
                else {
                    continue;
                };
                if citations.is_empty() {
                    continue;
                }
                let active = citations
                    .iter()
                    .filter(|e| e.source_ref == reference)
                    .map(|e| e.quote.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let claim = row.get::<_, String>(1)?;
                if supported_values(&claim, &active)
                    && supported_action(
                        &claim,
                        &active,
                        row.get::<_, Option<String>>(12)?.as_deref() == Some("outcome"),
                    )
                {
                    continue;
                }
                "unsupported value or action"
            } else {
                continue;
            };
            tx.execute(
                "INSERT OR IGNORE INTO ltm_quarantine VALUES(?1,?2)",
                params![row.get::<_, i64>(0)?, reason],
            )?;
        }
    }
    // A summary may repeat a claim from an excluded ancestor.
    tx.execute_batch("WITH RECURSIVE bad(id) AS (
        SELECT fact_id FROM ltm_quarantine UNION
        SELECT f.fact_id FROM ltm_facts f JOIN bad ON f.older_fact_id=bad.id OR f.newer_fact_id=bad.id)
        INSERT OR IGNORE INTO ltm_quarantine SELECT id,'excluded parent' FROM bad;
        DELETE FROM ltm_synthesis WHERE fact_id IN (SELECT fact_id FROM ltm_quarantine);
        DELETE FROM ltm_extraction_failures WHERE source_ref IN (SELECT source_ref FROM ltm_ineligible_tools);")?;
    constraints::backfill(&tx)?;
    tx.pragma_update(None, "user_version", VERSION)?;
    tx.commit()?;
    Ok(())
}
