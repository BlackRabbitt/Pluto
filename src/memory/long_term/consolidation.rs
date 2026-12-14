//! Bounded inward summaries built from already attributed original evidence.
use super::*;
mod synthesis;
use std::collections::BTreeSet;
pub(super) use synthesis::tick;

const MAX_PARENT_CANDIDATES: i64 = 96;
const MAX_EVIDENCE: usize = 12;
const MAX_BRIEF_BYTES: usize = 420;
const MAX_VISIBLE_ASSERTION_BYTES: usize = 200;
const MAX_VISIBLE_TOPIC_BYTES: usize = 80;

#[derive(Clone, Debug, Serialize)]
pub struct ClockConnection {
    pub key: String,
    pub current: bool,
    pub older_source: String,
    pub newer_source: String,
    pub older_key: String,
    pub newer_key: String,
    pub content: String,
    pub depth: u32,
    pub recall_reference: String,
}

#[derive(Clone)]
struct Parent {
    id: i64,
    key: String,
    source_ref: String,
    chat_id: String,
    entity: Option<String>,
    topic: Option<String>,
    depth: u32,
    evidence: Vec<LtmEvidence>,
    observed_at_ms: Option<i64>,
    message_seq: i64,
    older: Option<i64>,
    newer: Option<i64>,
    active: bool,
    content: String,
    stage: Option<MemoryStage>,
}

const SELECT_PARENT: &str =
    "SELECT f.fact_id,f.clock_key,f.source_ref,f.chat_id,f.entity,f.topic,f.clock_depth,
            f.evidence_json,s.timestamp_ms,s.message_seq,f.older_fact_id,f.newer_fact_id,f.status,
            f.content,f.clock_stage
     FROM ltm_attributed_facts f JOIN ltm_sources s ON s.source_ref=f.source_ref";

fn read_parent(row: &rusqlite::Row<'_>) -> rusqlite::Result<Parent> {
    Ok(Parent {
        id: row.get(0)?,
        key: row.get(1)?,
        source_ref: row.get(2)?,
        chat_id: row.get(3)?,
        entity: row.get(4)?,
        topic: row.get(5)?,
        depth: row.get(6)?,
        // A malformed legacy payload cannot supply a valid lineage.
        evidence: serde_json::from_str(&row.get::<_, String>(7)?).unwrap_or_default(),
        observed_at_ms: row.get(8)?,
        message_seq: row.get(9)?,
        older: row.get(10)?,
        newer: row.get(11)?,
        active: row.get::<_, String>(12)? == "active",
        content: row.get(13)?,
        stage: MemoryStage::from_sql(row.get(14)?),
    })
}

fn precedes(older: &Parent, newer: &Parent) -> bool {
    match (older.observed_at_ms, newer.observed_at_ms) {
        (Some(left), Some(right)) if left != right => left < right,
        // A saved message sequence only orders events inside its own chat.
        _ => older.chat_id == newer.chat_id && older.message_seq < newer.message_seq,
    }
}

fn primary(parent: &Parent) -> Option<&LtmEvidence> {
    parent.evidence.iter().find(|evidence| {
        evidence.source_ref == parent.source_ref && !evidence.quote.trim().is_empty()
    })
}

fn scope(text: Option<&str>) -> Option<String> {
    text.map(normalize_node_key).filter(|key| !key.is_empty())
}

fn distinctive(text: &str) -> bool {
    text.split('-')
        .filter(|part| {
            part.len() > 2
                && !matches!(
                    *part,
                    "the"
                        | "and"
                        | "for"
                        | "project"
                        | "progress"
                        | "decision"
                        | "context"
                        | "memory"
                        | "shopping"
                        | "preferences"
                        | "research"
                )
        })
        .count()
        >= 2
}

fn compatible(left: &Parent, right: &Parent) -> bool {
    if [&left.key, &right.key]
        .iter()
        .any(|key| key.starts_with("verified-setting-") || key.starts_with(constraints::PREFIX))
    {
        return false;
    }
    if left.key.starts_with("user-event-") || right.key.starts_with("user-event-") {
        return left.chat_id == right.chat_id && left.key == right.key;
    }
    let le = scope(left.entity.as_deref());
    let re = scope(right.entity.as_deref());
    let lt = scope(left.topic.as_deref());
    let rt = scope(right.topic.as_deref());
    if le.as_ref().zip(re.as_ref()).is_some_and(|(a, b)| a != b)
        || lt.as_ref().zip(rt.as_ref()).is_some_and(|(a, b)| a != b)
    {
        return false;
    }

    // Exact subject metadata is required. Lexical overlap alone can mix two
    // different TV purchases, projects, or decisions.
    let same_entity = le
        .as_ref()
        .zip(re.as_ref())
        .is_some_and(|(a, b)| a == b && distinctive(a));
    let same_topic = lt
        .as_ref()
        .zip(rt.as_ref())
        .is_some_and(|(a, b)| a == b && distinctive(a));
    let same_key = left.key == right.key && !left.key.is_empty();
    let explicit_link = left
        .evidence
        .iter()
        .any(|e| e.source_ref == right.source_ref)
        || right
            .evidence
            .iter()
            .any(|e| e.source_ref == left.source_ref);
    if left.chat_id == right.chat_id {
        // Extraction already resolved a stable lifecycle key. It is local to
        // this thread; a short subject such as "TV" is not cross-chat proof.
        return same_key || same_entity || same_topic || explicit_link;
    }
    if !(same_entity || same_topic) {
        return false;
    }

    // Across chats, a generic model-supplied scope is insufficient: require
    // that both original passages name the shared scope, or that one linked
    // the other's original source explicitly during extraction.
    explicit_link
        || [
            same_entity.then_some(le.as_deref()).flatten(),
            same_topic.then_some(lt.as_deref()).flatten(),
        ]
        .into_iter()
        .flatten()
        .any(|named| {
            [left, right].into_iter().all(|parent| {
                primary(parent).is_some_and(|p| normalize_node_key(&p.quote).contains(named))
            })
        })
}

fn load_parent(connection: &Connection, id: i64) -> Result<Option<Parent>> {
    Ok(connection
        .query_row(
            &format!("{SELECT_PARENT} WHERE f.fact_id=?1"),
            [id],
            read_parent,
        )
        .optional()?)
}

fn exact_authority(connection: &Connection, passage: &LtmEvidence) -> Result<bool> {
    if passage.quote.trim().is_empty() || contains_secret_marker(&passage.quote) {
        return Ok(false);
    }
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM ltm_sources
          WHERE source_ref=?1 AND instr(content,?2)>0
            AND (role='user' OR (source_kind='tool_result' AND tool_status='succeeded')))",
        params![passage.source_ref, passage.quote],
        |row| row.get(0),
    )?)
}

fn collect_leaves(
    connection: &Connection,
    node: &Parent,
    seen: &mut BTreeSet<i64>,
    leaves: &mut Vec<Parent>,
    remaining: u32,
) -> Result<bool> {
    if node.depth > remaining || !seen.insert(node.id) {
        return Ok(false);
    }
    if node.depth == 0 {
        if node.older.is_some()
            || node.newer.is_some()
            || node.evidence.len() > MAX_EVIDENCE
            || primary(node).is_none()
        {
            return Ok(false);
        }
        for passage in &node.evidence {
            if !exact_authority(connection, passage)? {
                return Ok(false);
            }
        }
        leaves.push(node.clone());
        return Ok(true);
    }
    let (Some(older), Some(newer)) = (node.older, node.newer) else {
        return Ok(false);
    };
    // Parent ids must already have existed when this brief was written.
    if older >= node.id || newer >= node.id || remaining == 0 {
        return Ok(false);
    }
    let (Some(older), Some(newer)) = (
        load_parent(connection, older)?,
        load_parent(connection, newer)?,
    ) else {
        return Ok(false);
    };
    if newer.depth != 0
        || node.source_ref != newer.source_ref
        || node.depth != older.depth.max(newer.depth) + 1
    {
        return Ok(false);
    }
    Ok(
        collect_leaves(connection, &older, seen, leaves, remaining - 1)?
            && collect_leaves(connection, &newer, seen, leaves, remaining - 1)?,
    )
}

fn lineage(connection: &Connection, parent: &Parent) -> Result<Option<Vec<Parent>>> {
    let mut leaves = Vec::new();
    if !collect_leaves(
        connection,
        parent,
        &mut BTreeSet::new(),
        &mut leaves,
        MAX_EVIDENCE as u32 - 1,
    )? {
        return Ok(None);
    }
    if leaves.windows(2).any(|p| !precedes(&p[0], &p[1]))
        || leaves
            .iter()
            .enumerate()
            .any(|(i, leaf)| leaves[..i].iter().any(|earlier| !compatible(earlier, leaf)))
    {
        return Ok(None);
    }
    Ok(Some(leaves))
}

struct Brief {
    older: Parent,
    newer: Parent,
    content: String,
    evidence: Vec<LtmEvidence>,
    leaf_ids: BTreeSet<i64>,
    depth: u32,
}

fn prepare_brief(
    connection: &Connection,
    older: &Parent,
    newer: &Parent,
    live: bool,
) -> Result<Option<Brief>> {
    if newer.depth != 0 || (live && !newer.active) || !precedes(older, newer) {
        return Ok(None);
    }
    let (Some(mut leaves), Some(mut latest)) =
        (lineage(connection, older)?, lineage(connection, newer)?)
    else {
        return Ok(None);
    };
    if leaves.iter().any(|leaf| !compatible(leaf, newer)) {
        return Ok(None);
    }
    leaves.append(&mut latest);
    Ok(assemble(older, newer, &leaves))
}

fn assemble(older: &Parent, newer: &Parent, leaves: &[Parent]) -> Option<Brief> {
    let mut source_refs = BTreeSet::new();
    let mut unique_quotes = BTreeSet::new();
    let mut assertions = BTreeSet::new();
    for leaf in leaves {
        let quote = primary(leaf)
            .expect("lineage validated primary source")
            .quote
            .trim();
        if !assertions.insert((
            leaf.stage.map(|s| s.as_str()),
            normalize_node_key(&leaf.content),
        )) || !source_refs.insert(&leaf.source_ref)
            || !unique_quotes.insert(normalize_node_key(quote))
        {
            // Merely repeating an already supported observation is no abstraction.
            return None;
        }
    }

    // Only the latest complete short assertion is visible at this depth.
    // Earlier wording and values are still available at the parent pointers.
    // Stage names are recorded metadata, not generated claims of completion.
    let latest = primary(newer)?.quote.trim();
    let latest = if latest.len() <= MAX_VISIBLE_ASSERTION_BYTES {
        latest
    } else {
        let verified = newer.content.trim();
        if verified.is_empty() || verified.len() > MAX_VISIBLE_ASSERTION_BYTES {
            return None;
        }
        verified
    };
    let topic = newer
        .topic
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.len() <= MAX_VISIBLE_TOPIC_BYTES)
        .unwrap_or("Linked memory");
    let mut stages = Vec::new();
    for milestone in leaves {
        let stage = milestone.stage.map(|s| s.as_str()).unwrap_or("record");
        if stages.last() != Some(&stage) {
            stages.push(stage);
        }
    }
    let content = if stages.len() == 1 {
        format!(
            "{topic} ({} {} records). Latest: {latest}",
            leaves.len(),
            stages[0]
        )
    } else {
        format!("{topic} ({}). Latest: {latest}", stages.join(" → "))
    };
    if content.len() > MAX_BRIEF_BYTES || contains_secret_marker(&content) {
        return None;
    }
    // Latest evidence first, preserving the existing recall/Explorer contract.
    let mut evidence = Vec::new();
    for passage in leaves.iter().rev().flat_map(|leaf| &leaf.evidence) {
        if !evidence.contains(passage) {
            evidence.push(passage.clone());
        }
    }
    if evidence.len() > MAX_EVIDENCE {
        return None;
    }
    Some(Brief {
        older: older.clone(),
        newer: newer.clone(),
        content,
        evidence,
        leaf_ids: leaves.iter().map(|leaf| leaf.id).collect(),
        depth: older.depth + 1,
    })
}

fn next_pending(connection: &Connection, now: i64) -> Result<Option<Parent>> {
    Ok(connection
        .query_row(
            &format!(
                "{SELECT_PARENT}
         WHERE f.consolidate_after_ms <= ?1 AND f.status='active'
         ORDER BY f.consolidate_after_ms,s.timestamp_ms,s.message_seq,f.fact_id LIMIT 1"
            ),
            [now],
            read_parent,
        )
        .optional()?)
}

fn duplicate_brief(connection: &Connection, brief: &Brief) -> Result<bool> {
    let mut statement = connection.prepare(&format!(
        "{SELECT_PARENT} WHERE f.newer_fact_id=?1 AND f.clock_depth>=?2 AND f.status='active'
         ORDER BY f.clock_depth DESC,f.fact_id DESC LIMIT ?3"
    ))?;
    let rows = statement.query_map(
        params![brief.newer.id, brief.depth, MAX_PARENT_CANDIDATES],
        read_parent,
    )?;
    for row in rows {
        if let Some(leaves) = lineage(connection, &row?)?
            && brief
                .leaf_ids
                .iter()
                .all(|id| leaves.iter().any(|leaf| leaf.id == *id))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn active_subsets(connection: &Connection, brief: &Brief) -> Result<Vec<i64>> {
    let mut statement = connection.prepare(&format!(
        "{SELECT_PARENT} WHERE f.newer_fact_id=?1 AND f.clock_depth>0 AND f.status='active'
         ORDER BY f.fact_id DESC LIMIT ?2"
    ))?;
    let rows = statement.query_map(params![brief.newer.id, MAX_PARENT_CANDIDATES], read_parent)?;
    let mut covered = Vec::new();
    for row in rows {
        let row = row?;
        if let Some(leaves) = lineage(connection, &row)?
            && leaves.iter().all(|leaf| brief.leaf_ids.contains(&leaf.id))
        {
            covered.push(row.id);
        }
    }
    Ok(covered)
}

fn candidate_pool(connection: &Connection, pending: &Parent) -> Result<Vec<Parent>> {
    let Some(leaves) = lineage(connection, pending)? else {
        return Ok(Vec::new());
    };
    let terminal = leaves.last().expect("valid lineage is nonempty");
    // Keep an independent budget for each route. A busy topic must not
    // displace its immediate neighbors or a distant explicitly cited event.
    let mut pool = Vec::new();
    let mut seen = BTreeSet::from([pending.id, terminal.id]);
    let mut gather = |filter: &str, args: &[&dyn rusqlite::ToSql]| -> Result<()> {
        let mut stmt =
            connection
                .prepare(&format!(
            "{SELECT_PARENT} WHERE f.clock_key IS NOT NULL AND f.fact_key NOT LIKE 'retract:%'
              AND {filter}"))?;
        for row in stmt.query_map(args, read_parent)? {
            let item = row?;
            if seen.insert(item.id) {
                pool.push(item)
            }
        }
        Ok(())
    };
    gather(
        "(f.clock_key=?1 OR lower(f.topic)=lower(?2) OR lower(f.entity)=lower(?3))
        ORDER BY s.timestamp_ms DESC,s.message_seq DESC,f.fact_id DESC LIMIT ?4",
        &[
            &terminal.key,
            &terminal.topic,
            &terminal.entity,
            &MAX_PARENT_CANDIDATES,
        ],
    )?;
    gather(
        "f.chat_id=?1 AND f.clock_depth=0 AND s.message_seq BETWEEN ?2-3 AND ?2+3
        ORDER BY abs(s.message_seq-?2),f.fact_id LIMIT 16",
        &[&terminal.chat_id, &terminal.message_seq],
    )?;
    if let Some(query) = fts_query(&terminal.content) {
        gather(
            "f.fact_id IN (SELECT rowid FROM ltm_fts WHERE ltm_fts MATCH ?1 ORDER BY rank LIMIT 16)",
            &[&query],
        )?;
    }
    gather(
        "f.fact_id IN (SELECT other.fact_id FROM ltm_fact_sources mine
            JOIN ltm_fact_sources other USING(source_id) WHERE mine.fact_id=?1
            ORDER BY other.fact_id DESC LIMIT 16)",
        &[&terminal.id],
    )?;
    order_neighbors(terminal, &mut pool);
    Ok(pool)
}

// The ring is a local projection, never a stored address. Inspect both sides
// of the focus, including the seam. A failed match can fall through to the
// wider neighborhood. Exact links and chronology are checked separately.
fn order_neighbors(focus: &Parent, pool: &mut [Parent]) {
    let position = |p: &Parent| {
        (
            scope(p.topic.as_deref()),
            scope(p.entity.as_deref()),
            p.observed_at_ms,
            p.message_seq,
            p.id,
        )
    };
    let mut ring: Vec<_> = pool
        .iter()
        .filter(|p| p.depth == focus.depth)
        .map(position)
        .collect();
    ring.push(position(focus));
    ring.sort_unstable();
    let i = ring.iter().position(|p| p.4 == focus.id).unwrap();
    let adjacent = [
        ring[(i + ring.len() - 1) % ring.len()].4,
        ring[(i + 1) % ring.len()].4,
    ];
    pool.sort_by_key(|p| {
        std::cmp::Reverse((
            p.depth,
            adjacent.contains(&p.id),
            p.observed_at_ms,
            p.message_seq,
            p.id,
        ))
    });
}

fn repeats_previous(connection: &Connection, candidate: &Parent, pool: &[Parent]) -> Result<bool> {
    let Some(quote) = primary(candidate) else {
        return Ok(false);
    };
    let normalized = normalize_node_key(&quote.quote);
    for known in pool {
        if known.depth == 0
            && precedes(known, candidate)
            && compatible(known, candidate)
            && primary(known).is_some_and(|p| normalize_node_key(&p.quote) == normalized)
            && lineage(connection, known)?.is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn build_pending(
    connection: &Connection,
    pending: &Parent,
) -> Result<(Option<Brief>, &'static str)> {
    let mut pool = candidate_pool(connection, pending)?;
    if pending.depth == 0 && repeats_previous(connection, pending, &pool)? {
        return Ok((None, "repeated_quote"));
    }
    // First extend the strongest compatible earlier brief. Later parents remain
    // raw facts to keep stale-brief checks and outward links unambiguous.
    if pending.depth == 0 {
        for older in &pool {
            if let Some(brief) = prepare_brief(connection, older, pending, true)? {
                if duplicate_brief(connection, &brief)? {
                    return Ok((None, "already_covered"));
                }
                return Ok((Some(brief), "candidate"));
            }
        }
    }
    // Re-enqueued briefs and late arriving older originals can grow into the
    // earliest already-known newer event even when it is no longer scheduled.
    pool.sort_by_key(|leaf| (leaf.observed_at_ms, leaf.message_seq, leaf.id));
    let reason = if pool.is_empty() {
        "no_neighbors"
    } else if pending.depth > 0
        && !pool
            .iter()
            .any(|n| n.depth == 0 && n.active && precedes(pending, n))
    {
        "no_later_observation"
    } else if pending.depth == 0 && !pool.iter().any(|n| n.depth == 0 && compatible(pending, n)) {
        "no_compatible_fact"
    } else {
        "no_new_supported_timeline"
    };
    for newer in &pool {
        if newer.depth == 0 && repeats_previous(connection, newer, &pool)? {
            continue;
        }
        if let Some(brief) = prepare_brief(connection, pending, newer, true)?
            && !duplicate_brief(connection, &brief)?
        {
            return Ok((Some(brief), "candidate"));
        }
    }
    Ok((None, reason))
}

fn insert_brief(
    connection: &Connection,
    brief: &Brief,
    now: i64,
    live: bool,
) -> Result<Option<Parent>> {
    let key = format!("connection-{}-{}", brief.older.id, brief.newer.id);
    let inserted = connection.execute(
        "INSERT OR IGNORE INTO ltm_facts(
            chat_id,source_seq_start,source_seq_end,fact_key,category,entity,topic,content,
            confidence,extraction_version,created_at_ms,source_ref,layer,evidence_json,
            clock_key,clock_stage,clock_depth,older_fact_id,newer_fact_id,consolidate_after_ms,status)
         SELECT chat_id,source_seq_start,source_seq_end,?1,'context',entity,topic,?2,1.0,
            extraction_version,?3,source_ref,'durable',?4,?1,clock_stage,?5,?6,fact_id,?8,?9
         FROM ltm_facts WHERE fact_id=?7 AND clock_depth=0 AND (NOT ?10 OR status='active')",
        params![
            key, brief.content, now, serde_json::to_string(&brief.evidence)?, brief.depth,
            brief.older.id, brief.newer.id, (live && brief.evidence.len() < MAX_EVIDENCE).then_some(now),
            if live { "active" } else { "superseded" }, live,
        ],
    )?;
    if inserted > 0 {
        let id = connection.last_insert_rowid();
        super::link_fact_evidence(connection, id, &brief.evidence)?;
        if live {
            connection.execute(
                "INSERT INTO ltm_synthesis(fact_id,due_ms) VALUES(?1,?2)",
                params![id, now],
            )?;
        }
        return load_parent(connection, id);
    }
    if live {
        return Ok(None);
    }
    // A prior run may already have built the same exact historical prefix.
    Ok(connection
        .query_row(
            &format!(
                "{SELECT_PARENT} WHERE f.clock_key=?1 AND f.older_fact_id=?2 AND f.newer_fact_id=?3"
            ),
            params![key, brief.older.id, brief.newer.id],
            read_parent,
        )
        .optional()?)
}

fn historical_prefix(connection: &Connection, pending: &Parent, now: i64) -> Result<Option<Brief>> {
    if !pending.active || pending.depth != 0 || lineage(connection, pending)?.is_none() {
        return Ok(None);
    }
    // Reconstruct versions of this exact key when extraction already
    // superseded the old rows in one commit. No cross-key guessing here.
    let mut branches = candidate_pool(connection, pending)?;
    if repeats_previous(connection, pending, &branches)? {
        return Ok(None);
    }
    branches.retain(|p| {
        p.depth == 0
            && !p.active
            && p.key == pending.key
            && precedes(p, pending)
            && compatible(p, pending)
    });
    branches.sort_by_key(|leaf| (leaf.observed_at_ms, leaf.message_seq, leaf.id));
    let mut raw = vec![pending.clone()];
    for leaf in branches.into_iter().rev() {
        if raw.len() >= MAX_EVIDENCE {
            break;
        }
        if raw
            .iter()
            .any(|later| !precedes(&leaf, later) || !compatible(&leaf, later))
            || lineage(connection, &leaf)?.is_none()
        {
            continue;
        }
        let mut proposal = vec![leaf.clone()];
        proposal.extend(raw.iter().cloned());
        if assemble(&leaf, pending, &proposal).is_some() {
            raw = proposal;
        }
    }
    if raw.len() < 3 {
        return Ok(None);
    }
    let mut parent = raw[0].clone();
    for milestone in &raw[1..raw.len() - 1] {
        let Some(part) = prepare_brief(connection, &parent, milestone, false)? else {
            anyhow::bail!("validated historical timeline no longer materializable");
        };
        let Some(prefix) = insert_brief(connection, &part, now, false)? else {
            anyhow::bail!("could not retain validated historical timeline");
        };
        parent = prefix;
    }
    prepare_brief(connection, &parent, pending, true)
}

struct Consolidated {
    chat_id: String,
    depth: Option<u32>,
    outcome: &'static str,
}

impl LtmStore {
    fn consolidate_once(&mut self, now: i64) -> Result<Option<Consolidated>> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(pending) = next_pending(&transaction, now)? else {
            return Ok(None);
        };
        let (mut candidate, mut outcome) = build_pending(&transaction, &pending)?;
        if candidate.as_ref().is_none_or(|brief| brief.depth == 1)
            && let Some(backfill) = historical_prefix(&transaction, &pending, now)?
            && !duplicate_brief(&transaction, &backfill)?
        {
            candidate = Some(backfill);
        }
        transaction.execute(
            "UPDATE ltm_facts SET consolidate_after_ms=NULL WHERE fact_id=?1",
            [pending.id],
        )?;
        let mut depth = None;
        if let Some(brief) = candidate {
            outcome = "already_stored";
            let mut covered = active_subsets(&transaction, &brief)?;
            if brief.older.depth > 0 {
                covered.push(brief.older.id);
            }
            if insert_brief(&transaction, &brief, now, true)?.is_some() {
                for predecessor in covered {
                    transaction.execute(
                        "UPDATE ltm_facts SET status='superseded',consolidate_after_ms=NULL
                          WHERE fact_id=?1 AND clock_depth>0",
                        [predecessor],
                    )?;
                }
                outcome = "saved";
                depth = Some(brief.depth);
            }
        }
        transaction.commit()?;
        Ok(Some(Consolidated {
            chat_id: pending.chat_id,
            depth,
            outcome,
        }))
    }

    #[cfg(test)]
    fn clock_connections(&self) -> Result<Vec<ClockConnection>> {
        self.connections(false)
    }

    pub(super) fn clock_layers(&self) -> Result<Vec<ClockConnection>> {
        self.connections(true)
    }

    fn connections(&self, include_parents: bool) -> Result<Vec<ClockConnection>> {
        let mut stmt = self.connection.prepare(
            "WITH RECURSIVE visible(id) AS (
                SELECT root.fact_id FROM ltm_attributed_facts root
                JOIN ltm_attributed_facts latest ON latest.fact_id=root.newer_fact_id
                WHERE root.status='active' AND latest.status='active'
                UNION
                SELECT p.older_fact_id FROM visible v JOIN ltm_attributed_facts p ON p.fact_id=v.id
                WHERE ?1 AND p.clock_depth>1
             )
             SELECT f.clock_key,a.clock_key,b.clock_key,f.content,f.clock_depth,f.fact_id,f.source_ref,a.source_ref,f.status
             FROM ltm_attributed_facts f
             JOIN ltm_attributed_facts a ON a.fact_id=f.older_fact_id
             JOIN ltm_attributed_facts b ON b.fact_id=f.newer_fact_id
             WHERE f.fact_id IN (SELECT id FROM visible) AND f.clock_key NOT LIKE 'verified-setting-%'
             ORDER BY f.status,f.clock_depth,f.fact_id DESC LIMIT 288",
        )?;
        let rows = stmt.query_map([include_parents], |row| {
            Ok(ClockConnection {
                key: row.get(0)?,
                current: row.get::<_, String>(8)? == "active",
                older_source: row.get(7)?,
                newer_source: row.get(6)?,
                older_key: row.get(1)?,
                newer_key: row.get(2)?,
                content: row.get(3)?,
                depth: row.get(4)?,
                recall_reference: format!(
                    "fact:{}:{}",
                    row.get::<_, i64>(5)?,
                    row.get::<_, String>(6)?
                ),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

pub(super) async fn process_one(
    database: &Path,
    _client: &reqwest::Client,
    _inference: &InferenceCoordinator,
    log: &LogSender,
    progress: &StdMutex<LtmProgress>,
) -> Result<()> {
    let path = database.to_owned();
    *progress.lock().unwrap() = LtmProgress::Consolidating;
    let result = tokio::task::spawn_blocking(move || {
        LtmStore::open(&path)?.consolidate_once(chrono::Utc::now().timestamp_millis())
    })
    .await;
    *progress.lock().unwrap() = LtmProgress::Idle;
    if let Some(saved) = result?? {
        let trace = Trace::new(Some(log.clone()), Some(&saved.chat_id)).with_payload_capture(false);
        trace.record(
            if saved.depth.is_some() {
                "ltm_connection_saved"
            } else {
                "ltm_connection_rejected"
            },
            || json!({"method":"verified_timeline","depth":saved.depth,"outcome":saved.outcome}),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
