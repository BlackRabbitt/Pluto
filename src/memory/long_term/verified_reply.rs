//! Answer only explicit questions for the closed set of verified memory slots.
use super::{
    DAILY_PAGE_DEADLINE, MAX_EVIDENCE_SPAN_CHARS, VERIFIED_FIELDS, contains_secret_marker,
    daily_page_deadline_candidate, timestamp_iso_utc, valid_verified_project,
    verified_retention_key, verified_setting_candidate,
};
use anyhow::Result;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::{Path, PathBuf};

/// A read-only input for the ordinary model turn, never a reply by itself.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VerifiedMemoryEvidence {
    Found {
        previous: bool,
        verified_fact: String,
        source_reference: String,
        observed_at_utc: Option<String>,
    },
    Missing {
        previous: bool,
    },
    Pending {
        previous: bool,
    },
    Unavailable {
        previous: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct Lookup {
    key: String,
    previous: bool,
}

fn qualified_retention(text: &str) -> Option<String> {
    for &field in VERIFIED_FIELDS {
        let project = text
            .strip_prefix("project ")
            .and_then(|tail| tail.strip_suffix(field))
            .and_then(|p| p.strip_suffix(' '))
            .or_else(|| {
                text.strip_prefix(field)
                    .and_then(|tail| tail.strip_prefix(" for project "))
            });
        if let Some(project) = project.filter(|name| valid_verified_project(name)) {
            return Some(verified_retention_key(project, field));
        }
    }
    None
}

fn lookup(question: &str) -> Option<Lookup> {
    let q = question.trim().to_ascii_lowercase().replace('’', "'");
    if q.contains(['\n', '\r']) {
        return None;
    }
    let q = q.strip_suffix('?').unwrap_or(&q);
    let (tail, previous) = if let Some(x) = q.strip_prefix("what was ") {
        (x, true)
    } else if let Some(x) = q
        .strip_prefix("what is ")
        .or_else(|| q.strip_prefix("what's "))
    {
        (x, false)
    } else {
        return None;
    };
    let tail = tail.strip_prefix("the ").unwrap_or(tail);
    let (tail, previous) = if let Some(x) = tail.strip_prefix("previous ") {
        (x, true)
    } else if let Some(x) = tail.strip_suffix(" before") {
        (x, true)
    } else if !previous {
        (tail.strip_prefix("current ").unwrap_or(tail), false)
    } else {
        (tail, true)
    };
    let key = if tail == DAILY_PAGE_DEADLINE {
        "verified-setting-daily-page-deadline".into()
    } else {
        qualified_retention(tail)?
    };
    Some(Lookup { key, previous })
}

fn source_assertion(text: &str) -> Option<(String, Option<String>)> {
    if text.chars().count() > MAX_EVIDENCE_SPAN_CHARS || contains_secret_marker(text) {
        return None;
    }
    if let Some((project, field, days, _)) = verified_setting_candidate("user", text) {
        return Some((
            verified_retention_key(project, field),
            days.map(|n| format!("Project {project} {field} is {n} days.")),
        ));
    }
    let (value, _) = daily_page_deadline_candidate(text)?;
    Some((
        "verified-setting-daily-page-deadline".into(),
        Some(format!("The daily page deadline is {value}.")),
    ))
}

fn answer(
    db: &Path,
    lookup: &Lookup,
    chat: Option<&str>,
    messages: &[(usize, String)],
) -> Result<VerifiedMemoryEvidence> {
    if !db.try_exists()? {
        return Ok(VerifiedMemoryEvidence::Missing {
            previous: lookup.previous,
        });
    }
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(std::time::Duration::from_millis(200))?;
    let tx = conn.unchecked_transaction()?;
    if let Some(chat) = chat {
        let indexed = tx
            .query_row(
                "SELECT indexed_seq FROM ltm_bookmarks WHERE chat_id=?1",
                [chat],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0);
        let indexed = usize::try_from(indexed)?;
        if messages.iter().any(|(seq, text)| {
            *seq >= indexed && source_assertion(text).is_some_and(|(key, _)| key == lookup.key)
        }) {
            return Ok(VerifiedMemoryEvidence::Pending {
                previous: lookup.previous,
            });
        }
    }

    // Only the writer's actual supersession chain counts as previous. A merely
    // older row may never have been the active value (e.g. a delayed import).
    let mut statement = tx.prepare(
        "WITH heads AS (
            SELECT f.fact_id,f.supersedes_id,f.status,f.fact_key,f.source_ref
              FROM ltm_attributed_facts f
             WHERE f.clock_key=?1 AND f.clock_depth=0 AND f.layer='durable'
               AND f.clock_stage='standing'
               AND (f.status='active' OR
                    (f.fact_key='retract:' || f.clock_key || ':' || f.source_ref
                     AND f.supersedes_id IS NOT NULL))
           ), head AS (
            SELECT h.* FROM heads h JOIN ltm_sources hs ON hs.source_ref=h.source_ref
             ORDER BY (h.status='active') DESC,hs.timestamp_ms DESC,hs.message_seq DESC,h.fact_id DESC LIMIT 1
           )
           SELECT f.content,s.source_ref,s.content,s.timestamp_ms
             FROM head h JOIN ltm_attributed_facts f
               ON f.fact_id=CASE WHEN ?2 THEN h.supersedes_id ELSE h.fact_id END
             JOIN ltm_sources s ON s.source_ref=f.source_ref
            WHERE (?2 OR h.status='active')
              AND (SELECT COUNT(*) FROM heads WHERE status='active')<=1
              AND f.clock_key=?1 AND f.clock_depth=0 AND f.layer='durable'
              AND f.clock_stage='standing' AND f.fact_key='clock:' || f.clock_key || ':' || s.source_ref
              AND s.source_kind='message' AND s.role='user'",
    )?;
    let fact = statement
        .query_row(params![lookup.key, lookup.previous], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })
        .optional()?;
    if let Some((content, source_ref, quote, timestamp)) = fact
        && source_assertion(&quote).is_some_and(|(key, expected)| {
            key == lookup.key && expected.is_some_and(|value| value == content)
        })
    {
        return Ok(VerifiedMemoryEvidence::Found {
            previous: lookup.previous,
            verified_fact: content,
            source_reference: source_ref,
            observed_at_utc: timestamp.and_then(timestamp_iso_utc),
        });
    }
    Ok(VerifiedMemoryEvidence::Missing {
        previous: lookup.previous,
    })
}

/// Try an exact lookup first. Unrecognized queries continue with normal memory
/// recall, and recognized lookups still use the same main model as other turns.
pub async fn verified_memory_evidence(
    db: PathBuf,
    prompt: &str,
    chat: Option<String>,
    history: &[(String, String)],
) -> Option<VerifiedMemoryEvidence> {
    let query = lookup(prompt)?;
    let history = if chat.is_some() {
        history
            .iter()
            .enumerate()
            .filter(|(_, (role, text))| role == "user" && source_assertion(text).is_some())
            .map(|(i, (_, text))| (i, text.clone()))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let previous = query.previous;
    let result =
        tokio::task::spawn_blocking(move || answer(&db, &query, chat.as_deref(), &history)).await;
    Some(
        result
            .ok()
            .and_then(Result::ok)
            .unwrap_or(VerifiedMemoryEvidence::Unavailable { previous }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_named_questions_only() {
        for question in [
            "What's the current daily page deadline?",
            "What is Project Fern nightly snapshot retention?",
            "What is the backup retention for Project Fern?",
        ] {
            assert!(!lookup(question).unwrap().previous, "{question}");
        }
        for question in [
            "What was the daily page deadline before?",
            "What is the previous snapshot retention for Project Fern?",
        ] {
            assert!(lookup(question).unwrap().previous, "{question}");
        }
        for question in [
            "What is the retention?",
            "What is Project Fern and Project Alder backup retention?",
            "What was the daily page deadline yesterday?",
            "What is Project Fern backup retention? Please update it.",
            "Set the daily page deadline to 07:30 CET.",
            "What is\nthe daily page deadline?",
        ] {
            assert!(lookup(question).is_none(), "{question}");
        }
        assert_ne!(
            lookup("What is Project Fern backup retention?")
                .unwrap()
                .key,
            lookup("What is Project Fern nightly snapshot retention?")
                .unwrap()
                .key,
        );
    }

    #[test]
    fn reconstructs_only_values_proved_by_source() {
        assert_eq!(
            source_assertion("Move the daily page deadline from 07:30 CET to 08:00 CET."),
            Some((
                "verified-setting-daily-page-deadline".into(),
                Some("The daily page deadline is 08:00 CET.".into())
            ))
        );
        assert!(source_assertion("The daily page deadline might be 08:00 CET.").is_none());
    }
}
