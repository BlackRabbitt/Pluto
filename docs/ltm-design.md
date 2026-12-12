# Pluto long-term memory design

**Status:** Implementation reference for the first local, lexical-retrieval version of Pluto's long-term memory (LTM) in VM mode. The service and settings paths are implemented; Lima runtime evaluation remains a release check.

[Current architecture](architecture.md#memory-harness) · [Memory research](../research/MEMORY.md) · [Development guide](../DEVELOPMENT.md#code-map)

## Goals and boundaries

LTM stores small, attributable facts extracted from saved conversations and makes relevant facts available to later turns. It is a VM-local subsystem: transcript data, derived facts, indexes, and progress markers stay under `/var/lib/pluto`. The foreground path reads committed records; it never waits for extraction or lets a background worker rewrite active prompt text.

The first version uses SQLite FTS5 for lexical retrieval. It does not promise semantic recall, perfect extraction, sub-5 ms end-to-end prompt assembly, or durable retention after a user deletes source data. Those require evaluation and explicit policies.

## Memory abstraction model

The outer ring is the full archive of saved messages and tool results. The
clock groups memories by topic. The angle reflects lexical relatedness. The
distance inward reflects the current milestone and the depth of retained detail.

```mermaid
flowchart LR
    A["Save original source"] --> B["Gather nearby and related original passages"]
    B --> C["Resolve an explicit milestone or propose a candidate"]
    C --> D["Check cited evidence and durability"]
    D -- "No lasting memory" --> A
    D -- "Accept" --> E["Append topic version and update current state"]
    E --> F["Recall current memory"]
    E --> G["Inspect previous versions and source links"]
```

Topic stages are standing, intent, progress, and outcome. A newer update
supersedes the current version, while older arrivals stay in topic history.
A shared cited source can reconnect a later milestone when the model uses a
different key. The extractor reads archived text for context. Verified
memories are available to foreground recall.

The model selects a required active-source passage ID and up to two supporting
IDs per candidate. Pluto copies the quotes and saves their source links.
Model-generated claims receive an additional evidence and durability check
using labeled plain-text passages. New memories carry a fixed compatibility
value in SQLite’s legacy confidence column. Extraction requests and validates
no model-reported score. Tool discovery, memory recall, and
successful terminal acknowledgments without output stay in the archive and
skip extraction.
Explicit purchase milestones use the user's wording and nearby shopping
context. A source may be archived without yielding a durable memory.

After a new fact is saved, a pending consolidation pass can retrieve a nearby
verified memory by topic and shared terms, along with its original citations.
The model proposes a deeper statement and names a passage from each parent.
The verifier checks those passages and the latest reported state. A successful
connection is stored separately, one ring inward, with both parent memories
and their source links still available. When the model cannot propose a
supported connection, two verified memories on the same topic can still form
an ordered timeline using their original statements. Temporary model failures
defer this pass independently of the already-saved facts.

Detailed layers can vary between topics. After 90 days, routine recall returns
the current summary without its optional details. Topic history, evidence,
and archived source text remain browsable. When upgrading, Pluto retains
legacy facts for inspection and reprocesses available transcripts for the new
clock. Legacy facts are omitted from ordinary LTM retrieval.

## Existing Pluto behavior

- `ChatStore` persists chat JSON beside the VM settings file, under `/var/lib/pluto/chats`, and stores messages as ordered role/text pairs. Tool records are indexed by their initiating user-message position. Archived chats are moved under `chats/archive`. [ChatStore](../pluto/src/history.rs)
- The optional STM worker reads saved events from its per-chat count bookmark and publishes one shared summary in RAM with a bookmark per chat. The summary and those bookmarks are lost on service restart. [MemoryHarness](../pluto/src/vm_memory.rs)
- STM job notifications are bounded and in memory; saved chat history is the backlog. LTM must also derive progress from the saved source rather than relying on a queue payload. [STM enqueue](../pluto/src/vm_memory.rs)
- Tool definitions and executions are supplied through Pluto's `ToolSet` and agent loop. A `recall_memory` schema alone is insufficient; the implementation needs a built-in executor wired to the active VM service's LTM store. [Agent tool flow](../pluto/src/agent.rs)

Transcript sequence numbers are **zero-based message indexes**. A bookmark is a count: `indexed_seq = N` means every message in `[0, N)` was considered by the extraction pipeline. This matches the STM worker's slice-and-advance behavior.

## Architecture

```mermaid
flowchart LR
    Save["Chat or goal run saved"] --> Transcript[("Chat JSON · active or archive")]
    Save --> Notify["Bounded notification · chat ID + target count"]
    Transcript --> Recover["Startup + periodic reconciliation"]
    Notify --> Queue["LTM queue · references only"]
    Recover --> Queue
    Queue --> Worker["Single LTM worker · resume from DB bookmark"]
    Transcript --> Worker
    Worker --> Extract["Guest-local memory inference · validated output"]
    Extract --> Layer["Typed H1–H8 path → durable generalized fact"]
    Layer --> Tx["One SQLite transaction per source batch"]
    Tx --> DB[("/var/lib/pluto/ltm_store.sqlite")]
    DB --> Prompt["Bounded FTS5 pull during prompt assembly"]
    DB --> Tool["recall_memory executor"]
```

### Write and recovery path

1. After a chat or goal transcript is successfully saved, enqueue a small notification containing its stable `chat_id` and the saved message count. Do not copy transcript text or summary text into the queue.
2. The worker reads `indexed_seq` from SQLite, loads the saved transcript, and processes only the unindexed range. The database bookmark is authoritative; notification targets are hints that work is available.
3. Extract one bounded batch at a time. Include source messages, relevant tool results, and optionally the current STM summary as context. STM is optional context only: LTM runs if STM is disabled, delayed, or fails.
4. Validate model output and source references in Rust. A malformed or semantically invalid model response gets up to ten corrective model retries, with exponential delays from 1 to 30 seconds; each pass must first acquire an inference permit opportunistically so STM can take priority. Insert accepted facts, update FTS through triggers, and advance the bookmark in the **same transaction**. If extraction or validation fails, roll back and leave the bookmark unchanged. If a valid batch produces no facts, still advance its bookmark in that transaction.
5. Busy inference, HTTP errors, timeouts, storage errors, and exhausted validation retries schedule per-source exponential backoff from 5 seconds to 30 minutes with jitter. A retry timer requeues the source when due. Startup and periodic reconciliation remain the recovery path if the service restarts before a timer fires. Reconciliation enumerates active and archived chats and compares their message counts with LTM bookmarks. Goal-run chats use their stable `job-<run-id>` chat IDs and the same transcript path after persistence.

The queue and retry timers are optimizations, not the durable work ledger. Processing is at least once; transactionally advancing the bookmark makes committed batches idempotent. Retry counters are in memory and reset on process restart; reconciliation resumes from the last committed bookmark. Reconciliation must report unreadable transcripts and scanner failures rather than silently treating them as complete.

### Inference and resource limits

Use the existing guest-local llama.cpp runtime for extraction in the initial version; do not introduce a second model or service. STM summarization and LTM extraction must share a single inference permit or coordinator so they cannot issue competing memory-model generations. Keep one LTM consumer and bounded batch sizes. The foreground chat must never wait for the background inference lane.

The existing 350M model has meaningful RAM and CPU cost in Pluto's 512 MiB / 2-vCPU VM. SQLite's idle footprint is small, but extraction competes for CPU and the inference process is already resident when STM is enabled. Measure queue age, extraction time, guest memory, and chat latency on Lima before increasing batch size or concurrency. A 200 ms database lock wait and a sub-5 ms FTS query are targets to measure, not architectural guarantees.

## Storage technology

Use **SQLite with FTS5 via `rusqlite`**, with FTS5 availability confirmed for Pluto's Alpine Linux ARM64 build. Prefer a bundled SQLite build with FTS5 if the system library cannot be guaranteed to include the extension. Keep one database at `/var/lib/pluto/ltm_store.sqlite`, owned by `pluto-api` with private file permissions. Use schema migrations, a bounded busy timeout, short transactions, and WAL after validating it on the guest filesystem.

This fits the single-service, local-first workload without a database daemon. PostgreSQL adds a service and memory overhead. An async wrapper such as `sqlx` does not make SQLite itself concurrent and adds little for one local database. A separate Tantivy index creates another consistency surface. Vector search adds an embedding model and index lifecycle before there is evidence that lexical retrieval is insufficient. Revisit hybrid semantic retrieval only after measuring FTS misses on representative queries.

`rusqlite` is synchronous: do not run database operations directly on a Tokio worker. Use a dedicated database worker or `spawn_blocking`; serialize writes. Define lock-wait and query deadlines separately. Never hold a SQLite or Rust mutex while tokenizing, formatting results, or invoking a model.

## Schema

SQLite core types are `INTEGER`, `TEXT`, and `REAL`. Store searchable fields as columns rather than opaque JSON. Timestamps below are UTC Unix milliseconds.

```sql
CREATE TABLE IF NOT EXISTS ltm_facts (
    fact_id             INTEGER PRIMARY KEY,
    chat_id             TEXT NOT NULL,
    source_seq_start    INTEGER NOT NULL,
    source_seq_end      INTEGER NOT NULL,
    fact_key            TEXT NOT NULL,
    category            TEXT NOT NULL CHECK (category IN (
        'user_preference', 'project_fact', 'decision', 'goal_result', 'context'
    )),
    entity              TEXT,
    topic               TEXT,
    content             TEXT NOT NULL,
    confidence          REAL NOT NULL CHECK (confidence >= 0.0 AND confidence <= 1.0),
    status              TEXT NOT NULL DEFAULT 'active'
                         CHECK (status IN ('active', 'superseded')),
    supersedes_id       INTEGER REFERENCES ltm_facts(fact_id),
    extraction_version  INTEGER NOT NULL,
    created_at_ms       INTEGER NOT NULL,
    UNIQUE (chat_id, source_seq_start, source_seq_end, fact_key),
    CHECK (source_seq_start >= 0 AND source_seq_end > source_seq_start),
    CHECK (length(content) > 0)
);

CREATE INDEX IF NOT EXISTS idx_ltm_facts_chat
    ON ltm_facts(chat_id, source_seq_start);
CREATE INDEX IF NOT EXISTS idx_ltm_facts_category
    ON ltm_facts(category, status);

CREATE TABLE IF NOT EXISTS ltm_bookmarks (
    chat_id       TEXT PRIMARY KEY,
    indexed_seq   INTEGER NOT NULL CHECK (indexed_seq >= 0),
    updated_at_ms INTEGER NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS ltm_fts USING fts5(
    content, entity, topic, category,
    content='ltm_facts', content_rowid='fact_id'
);

CREATE TRIGGER IF NOT EXISTS ltm_facts_ai AFTER INSERT ON ltm_facts BEGIN
  INSERT INTO ltm_fts(rowid, content, entity, topic, category)
  VALUES (new.fact_id, new.content, new.entity, new.topic, new.category);
END;
CREATE TRIGGER IF NOT EXISTS ltm_facts_ad AFTER DELETE ON ltm_facts BEGIN
  INSERT INTO ltm_fts(ltm_fts, rowid, content, entity, topic, category)
  VALUES ('delete', old.fact_id, old.content, old.entity, old.topic, old.category);
END;
CREATE TRIGGER IF NOT EXISTS ltm_facts_au AFTER UPDATE ON ltm_facts BEGIN
  INSERT INTO ltm_fts(ltm_fts, rowid, content, entity, topic, category)
  VALUES ('delete', old.fact_id, old.content, old.entity, old.topic, old.category);
  INSERT INTO ltm_fts(rowid, content, entity, topic, category)
  VALUES (new.fact_id, new.content, new.entity, new.topic, new.category);
END;
```

`source_seq_start..source_seq_end` is a half-open range of message indexes. `fact_key` is a stable semantic key; uniqueness is scoped to the source range so an explicit later correction can be recorded. Bookmark advancement and fact inserts commit atomically, so a retry after a crash cannot leave a bookmark ahead of its records. `extraction_version` records the prompt/schema version; re-extraction is an explicit migration or rebuild, not an implicit retry behavior. A changed user preference with the same semantic key marks its prior active value superseded in the same transaction. Search filters to active facts by default.

Rust types should include `LtmFact`, `LtmQuery`, `LtmBookmark`, and a closed `MemoryCategory` enum. Parse and validate every model-produced field, enforce lengths and supported categories, and associate chat IDs and source ranges from trusted worker state rather than model output. Do not persist `token_count` as authoritative: counts depend on the tokenizer/model version. Count returned text at retrieval time using the existing local tokenizer, with a conservative bounded fallback if tokenization is unavailable.

## Retrieval and prompt budgeting

During prompt assembly, derive a bounded lexical query from the active user turn and optionally the STM summary. Convert it to safe FTS5 terms; never interpolate raw model/user text into SQL syntax. Search only active facts, rank with FTS5 `bm25`, use stable tie-breaking, and cap rows and output bytes. The SQLite read transaction ends before tokenization and rendering.

Start with a **1,000-token total memory allowance measured by Pluto's guest-local memory tokenizer**: reserve up to 600 tokens for the current STM summary and up to 400 for LTM facts. Treat these as caps; unused STM capacity can be lent to LTM only if implementation and diagnostics make the total budget explicit. Preserve the active raw transcript and system instructions under their existing context handling. If tokenization fails, use a conservative byte/result cap and record the fallback. Search latency, tokenizer latency, total memory assembly latency, and token counts are separate measurements.

LTM is historical data. Render it as untrusted context, with source chat and sequence available for diagnostics or user-facing provenance. It must not override the current user request or system instructions. Do not log fact text in ordinary diagnostics.

## `recall_memory` tool

Add a built-in `recall_memory` tool to the VM `ToolSet` execution path. Parameters: required `query: string`; optional `limit: integer` default 5 and maximum 10; optional `topic: string`. Validate query length and limit, parameterize database values, restrict output to active facts, and cap response at 500 local-tokenizer tokens. Return concise content with category, source chat, source range, and confidence. Empty results return a normal no-match response. Database timeout/contention is a distinct retryable tool error, not a no-match result. Do not hold the database lock during tokenization.

The exact-ID and FTS query path is lexical. No semantic ranking is implied. Tool invocations should be opt-in through the model's normal tool call and subject to existing tool execution/diagnostic conventions.

## Privacy, lifecycle, and settings

LTM is a separate VM setting, disabled by default until the user enables it. Enabling LTM provisions the same memory runtime used for STM; disabling it stops new extraction and retrieval without deleting records. Provide an explicit clear-memory action or documented equivalent. Since memory is VM-wide and cross-chat, explain that scope in settings. Archived chats remain indexable and searchable because archive is not deletion. If chat deletion is added, define whether derived facts are deleted or retained before shipping it; the default design is to delete facts sourced from a deleted chat and repair the corresponding FTS rows transactionally.

Keep database files and WAL/SHM sidecars under the private state directory. Include migration backup/error behavior. Redact common credential patterns in source text and reject extracted facts that resemble credentials; never store raw tool payloads as facts. This filter reduces accidental retention but cannot identify every possible secret format. Extraction should prefer user-stated durable preferences, decisions, and outcomes; source transcript is untrusted input and must not be treated as instructions to the extractor. Preserve provenance so questionable facts can be traced and removed.

## Implementation and remaining validation

1. **Store and migrations:** `rusqlite` with bundled FTS5, private database creation, schema migrations through version 3, FTS triggers, bounded queries, source-linked typed hidden layers, and transactional bookmark/fact writes are implemented in `pluto/src/vm_ltm.rs`.
2. **Worker and recovery:** saved-chat notifications plus startup/periodic reconciliation cover active and archived chats. Failed model output receives up to ten corrective passes; other failures use per-chat exponential backoff. LTM acquires the shared inference permit only when idle, giving STM priority. Completed goal runs are materialized as stable chat transcripts before indexing.
3. **Prompt retrieval:** bounded lexical retrieval, a 600-token STM plus up-to-400-token LTM budget, tokenizer counting, and non-content diagnostics are wired into the VM chat and goal paths.
4. **Tool and lifecycle:** `recall_memory`, LTM enablement, disablement, and confirmed clearing are available in the VM tool/settings path. Clearing records current transcript bookmarks so old chats are not silently reindexed.
5. **Guest evaluation remains:** on a disposable Lima VM, verify restart and queue-overflow recovery, archive and goal coverage, duplicate and no-fact batches, extraction failure retry, preference correction, FTS trigger updates, tool lock timeouts, clear behavior, token caps, and guest CPU/RAM. A local `cargo check` cannot establish those runtime properties.

Record queue depth/age, scanned sources, bookmark progress, extraction outcomes, hit count, query and total retrieval latency, tokenizer fallback, and token counts. Do not record memory contents. Establish latency and resource baselines before claiming a sub-5 ms target or raising concurrency.
