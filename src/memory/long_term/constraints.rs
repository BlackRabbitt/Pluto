//! A short request for a particular output is not a permanent preference.
//! Identify the task by the first message in a local correction chain.
use super::*;

pub(super) const PREFIX: &str = "task-limit-";

struct Limit {
    value: String,
    property: &'static str,
    correction: bool,
    maximum: bool,
}

fn parse(text: &str) -> Option<Limit> {
    if text.len() > 512 || contains_secret_marker(text) || text.contains('?') {
        return None;
    }
    let lower = text.trim().to_ascii_lowercase();
    let mut clause = lower.trim_end_matches(['.', '!']);
    let mut correction = false;
    for marker in [
        "sorry ",
        "sorry, ",
        "correction: ",
        "actually, ",
        "actually ",
        "i meant ",
    ] {
        if let Some(rest) = clause.strip_prefix(marker) {
            clause = rest.trim();
            correction = true;
            break;
        }
    }
    let mut maximum = false;
    if let Some(rest) = clause.strip_prefix("only ") {
        let (limit, tail) = rest.split_once(" are allowed")?;
        if !tail.is_empty() && !tail.starts_with(['.', '!']) {
            return None;
        }
        if tail.chars().any(|c| c.is_ascii_digit()) {
            return None;
        }
        clause = limit;
        maximum = true;
    }
    let mut parts = clause.split_whitespace();
    let count = parts.next()?.parse::<u32>().ok()?;
    let unit = parts.next()?;
    if parts.next().is_some() || count == 0 {
        return None;
    }
    let property = match unit {
        "word" | "words" | "character" | "characters" => "length",
        "hashtag" | "hashtags" => "hashtag count",
        _ => return None,
    };
    Some(Limit {
        value: format!("{count} {unit}"),
        property,
        correction,
        maximum,
    })
}

pub(super) fn task_limit(
    messages: MessageContext<'_>,
    chunk: &SourceChunk,
) -> Option<ExtractedFact> {
    let seq = chunk.message_seq;
    let (role, body) = messages.get(seq)?;
    if chunk.is_tool_result
        || role != "user"
        || chunk.char_start != 0
        || chunk.text.split_once('\n')?.1 != body
    {
        return None;
    }
    let limit = parse(body)?;
    let mut evidence = vec![LtmEvidence {
        source_ref: chunk.source_ref.clone(),
        quote: body.clone(),
    }];
    let mut root = seq;
    let mut cursor = seq;
    let mut correcting = limit.correction;
    while let Some(i) = (cursor.saturating_sub(2)..cursor)
        .rev()
        .find(|&i| messages.get(i).is_some_and(|(r, _)| r == "user"))
    {
        let prior = &messages.get(i)?.1;
        if contains_secret_marker(prior) {
            break;
        }
        let other = parse(prior);
        if correcting {
            let prev = other?;
            if prev.property != limit.property {
                return None;
            }
            root = i;
            correcting = prev.correction;
        } else if other.is_some() {
            break;
        }
        if evidence.len() < MAX_EVIDENCE_SPANS_PER_FACT && !prior.trim().is_empty() {
            evidence.push(LtmEvidence {
                source_ref: format!("{}:message:{i}", chunk.chat_id),
                quote: prior.chars().take(MAX_EVIDENCE_SPAN_CHARS).collect(),
            });
        }
        cursor = i;
        if seq - i >= MAX_CONTEXT_MESSAGES_PER_SIDE
            || (!correcting && evidence.len() >= MAX_EVIDENCE_SPANS_PER_FACT)
        {
            break;
        }
    }
    if correcting {
        return None;
    }
    let id = chat_key(&chunk.chat_id);
    let direction = if limit.maximum { "at most " } else { "" };
    Some(ExtractedFact {
        key: format!("{PREFIX}{id}-{root}"),
        category: "context".into(),
        topic: Some(format!("Requested output {}", limit.property)),
        entity: None,
        content: format!(
            "For this task only, the requested output {} is {direction}{}.",
            limit.property, limit.value
        ),
        stage: MemoryStage::Intent,
        hidden_layers: vec![],
        source_ref: chunk.source_ref.clone(),
        active_evidence_id: String::new(),
        supporting_evidence_ids: vec![],
        evidence,
        verified_retract: false,
        expected_previous_content: None,
    })
}

// Re-evaluate only unambiguous short constraints from already processed user
// messages. No inference, chat files, history edits or bookmark movement.
pub(super) fn backfill(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT s.chat_id,s.message_seq,s.source_ref,s.content FROM ltm_sources s
         JOIN ltm_bookmarks b USING(chat_id)
         WHERE s.message_seq<b.indexed_seq AND s.role='user' AND length(s.content)<=512
         AND s.content GLOB '*[0-9]*' ORDER BY s.chat_id,s.message_seq",
    )?;
    let mut rows = stmt.query([])?;
    let now = chrono::Utc::now().timestamp_millis();
    while let Some(row) = rows.next()? {
        let body: String = row.get(3)?;
        if parse(&body).is_none() {
            continue;
        }
        let chat: String = row.get(0)?;
        let seq = usize::try_from(row.get::<_, i64>(1)?)?;
        let source: String = row.get(2)?;
        let first = seq.saturating_sub(MAX_CONTEXT_MESSAGES_PER_SIDE);
        let mut messages = vec![(String::new(), String::new()); seq - first + 1];
        let mut context=tx.prepare("SELECT message_seq,role,content FROM ltm_sources WHERE chat_id=?1 AND source_kind='message' AND message_seq BETWEEN ?2 AND ?3")?;
        let mut prior = context.query(params![chat, i64::try_from(first)?, i64::try_from(seq)?])?;
        while let Some(r) = prior.next()? {
            messages[usize::try_from(r.get::<_, i64>(0)?)? - first] = (r.get(1)?, r.get(2)?);
        }
        let chunk = SourceChunk {
            chat_id: chat.clone(),
            message_seq: seq,
            source_ref: source.clone(),
            is_tool_result: false,
            timestamp_ms: None,
            char_start: 0,
            text: format!("\n{body}"),
        };
        if let Some(fact) = task_limit(
            MessageContext {
                start: first,
                messages: &messages,
            },
            &chunk,
        ) {
            LtmStore::save_facts(tx, &chat, seq, seq + 1, vec![fact], now)?;
            tx.execute(
                "DELETE FROM ltm_extraction_failures WHERE source_ref=?1 AND char_start=0",
                [source],
            )?;
        }
    }
    Ok(())
}

// Short first-person plans and subsequent reports can be kept verbatim.
// Only bind a later report when it repeats the complete object of the plan
// in the same conversation. Never use a model key to join two such plans.
pub(super) fn user_event(
    messages: MessageContext<'_>,
    chunk: &SourceChunk,
) -> Option<ExtractedFact> {
    let seq = chunk.message_seq;
    let (role, body) = messages.get(seq)?;
    if role != "user"
        || chunk.is_tool_result
        || chunk.char_start != 0
        || chunk.text.split_once('\n')?.1 != body
    {
        return None;
    }
    let (stage, words) = statement(body)?;
    let mut root = seq;
    let mut subject = None;
    for i in (seq.saturating_sub(MAX_CONTEXT_MESSAGES_PER_SIDE)..=seq).rev() {
        let (speaker, text) = messages.get(i)?;
        if speaker == "assistant" {
            continue;
        }
        let (kind, parts) = statement(text)?;
        if kind == MemoryStage::Intent {
            let start = if matches!(parts.get(4).copied(), Some("a" | "an" | "the" | "my")) {
                5
            } else {
                4
            };
            let object = parts.get(start..)?;
            if !(1..=4).contains(&object.len())
                || object.iter().any(|w| {
                    matches!(
                        *w,
                        "it" | "this" | "that" | "something" | "them" | "and" | "or"
                    )
                })
            {
                return None;
            }
            let last = object.last()?;
            if last.len() < 3 && !last.chars().all(|c| c.is_ascii_uppercase()) {
                return None;
            }
            if stage == MemoryStage::Outcome {
                let action = match words[1] {
                    "bought" | "purchased" => matches!(parts[3], "buy" | "purchase"),
                    "finished" | "completed" => matches!(parts[3], "finish" | "complete"),
                    "submitted" => parts[3] == "submit",
                    "shipped" => parts[3] == "ship",
                    other => other.strip_suffix("ed") == Some(parts[3]),
                };
                if !action {
                    return None;
                }
            }
            // Do not turn a report about a camera case into a camera purchase.
            if !words
                .windows(object.len())
                .enumerate()
                .any(|(idx, window)| {
                    let suffix = words.get(idx + object.len());
                    (suffix.is_none()
                        || (stage == MemoryStage::Progress
                            && matches!(suffix, Some(&"and" | &"or" | &"for"))))
                        && window
                            .iter()
                            .zip(object)
                            .all(|(a, b)| a.eq_ignore_ascii_case(b))
                })
            {
                return None;
            }
            subject = Some(object.join(" "));
            root = i;
            break;
        }
        // Stop at a completed episode rather than folding in another action.
        if i != seq && kind == MemoryStage::Outcome {
            return None;
        }
    }
    let subject = subject?;
    let mut evidence = vec![LtmEvidence {
        source_ref: chunk.source_ref.clone(),
        quote: body.clone(),
    }];
    if root != seq {
        evidence.push(LtmEvidence {
            source_ref: format!("{}:message:{root}", chunk.chat_id),
            quote: messages.get(root)?.1.clone(),
        });
    }
    Some(ExtractedFact {
        key: format!("user-event-{}-{root}", chat_key(&chunk.chat_id)),
        category: "context".into(),
        topic: Some(subject.clone()),
        entity: Some(subject),
        content: body.clone(),
        stage,
        hidden_layers: vec![],
        source_ref: chunk.source_ref.clone(),
        active_evidence_id: String::new(),
        supporting_evidence_ids: vec![],
        evidence,
        verified_retract: false,
        expected_previous_content: None,
    })
}

fn chat_key(chat: &str) -> String {
    chat.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

fn statement(text: &str) -> Option<(MemoryStage, Vec<&str>)> {
    let s = text.trim().strip_suffix('.').unwrap_or(text.trim());
    if text.len() > 200
        || contains_secret_marker(text)
        || !s
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-'))
    {
        return None;
    }
    let words = s.split_whitespace().collect::<Vec<_>>();
    if words.iter().any(|w| {
        matches!(
            w.to_ascii_lowercase().as_str(),
            "not"
                | "never"
                | "if"
                | "might"
                | "unless"
                | "but"
                | "without"
                | "instead"
                | "cancelled"
                | "maybe"
        )
    }) {
        return None;
    }
    let stage = match words.as_slice() {
        ["I", "want" | "plan" | "intend", "to", _, _, ..] => MemoryStage::Intent,
        [
            "I",
            "found" | "shortlisted" | "reviewed" | "started" | "tested" | "compared",
            _,
            ..,
        ] => MemoryStage::Progress,
        [
            "I",
            "bought" | "purchased" | "installed" | "finished" | "delivered" | "completed"
            | "shipped" | "published" | "submitted" | "booked",
            _,
            ..,
        ] => MemoryStage::Outcome,
        _ => return None,
    };
    Some((stage, words))
}
