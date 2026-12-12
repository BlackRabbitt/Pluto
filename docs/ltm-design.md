# Pluto long-term memory design

Implementation reference for Pluto’s long-term memory worker, topic versions, and consolidation.

[Current architecture](architecture.md#ltm) · [Memory circle](architecture.md#memory-circle) · [Development guide](../DEVELOPMENT.md#code-map)

## Goals and boundaries

LTM stores small, attributable facts extracted from saved conversations and makes relevant facts available to later turns. It is a VM-local subsystem: transcript data, derived facts, indexes, and progress markers stay under `/var/lib/pluto`. The foreground path reads committed records; it never waits for extraction or lets a background worker rewrite active prompt text.

SQLite FTS5 ranks lexical matches in the committed store. Source links let readers check the evidence behind an extracted fact.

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

- `ChatStore` persists chat JSON beside the VM settings file, under `/var/lib/pluto/chats`, and stores messages as ordered role/text pairs. Tool records are indexed by their initiating user-message position. Archived chats are moved under `chats/archive`. [ChatStore](../src/history.rs)
- The optional STM worker reads saved events from its per-chat count bookmark and publishes one shared summary in RAM with a bookmark per chat. The summary and those bookmarks are lost on service restart. [MemoryHarness](../src/memory/short_term.rs)
- STM job notifications are bounded and in memory; saved chat history is the backlog. LTM must also derive progress from the saved source rather than relying on a queue payload. [STM enqueue](../src/memory/short_term.rs)
- Tool definitions and executions are supplied through Pluto's `ToolSet` and agent loop. A `recall_memory` schema alone is insufficient; the implementation needs a built-in executor wired to the active VM service's LTM store. [Agent tool flow](../src/agent.rs)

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

1. A persisted chat or goal run enqueues a source reference and target sequence. Goal runs use the stable `job-<run-id>` ID.
2. The worker advances the source archive independently from extraction. It queries both bookmarks when reconciling active chats, archived chats, and saved job runs on startup and every 30 seconds.
3. Extraction processes up to three saved messages per batch. For each eligible chunk it uses the active passage, nearby conversation, and up to three earlier related archived passages. LTM uses its saved sources when STM is disabled.
4. Model-generated facts are verified against cited passages. Accepted facts, evidence links, and the extraction bookmark commit together. Malformed model output can receive two corrective retries. If both fail, Pluto logs the skipped chunk and retains its source in the archive.
5. Transient failures leave the extraction bookmark in place and schedule per-source backoff from 5 seconds to 30 minutes with jitter. Consolidation runs separately against committed facts, so a failed consolidation leaves its parent facts available.

[Worker, retries, and transactions](../src/memory/long_term.rs) · [Consolidation](../src/memory/long_term/consolidation.rs)

### Inference and resource limits

STM and LTM share the guest-local LFM2.5-1.2B model on `llama-server`. The inference coordinator grants one permit and lets a waiting STM request go before the next LTM request. LTM reserves up to 896 output tokens and budgets its input against the 4,096-token context. The guest keeps its memory model weights under `/var/lib/pluto/memory`. [Runtime and model](architecture.md#cpu-ram-and-disk) · [Inference coordinator](../src/memory/inference.rs)

## Storage technology

The guest uses bundled SQLite with FTS5, WAL, a 200 ms busy timeout, and blocking database operations dispatched through Tokio. Facts and source rows have separate lexical indexes. Search results combine BM25 ranking with stable time and ID tie-breaking. [Store and queries](../src/memory/long_term.rs)

## Schema

| Stored data | Role |
| --- | --- |
| `ltm_sources` and `ltm_source_fts` | Indexed original messages and tool results, with source references, timestamps, and tool metadata. |
| `ltm_facts` and `ltm_fts` | Durable facts and topic versions, including stage, current status, supersession, and exact evidence excerpts. Schema version 6 adds consolidation depth, parent IDs, and a pending-consolidation timestamp. |
| `ltm_fact_sources` and `ltm_nodes` | Link facts to indexed sources and represent the browseable source and detail hierarchy. |
| `ltm_source_bookmarks` and `ltm_bookmarks` | Separate per-source progress for archiving and extraction. Indexes are zero-based, and the recorded end sequence is exclusive. |

The migration code defines the SQLite schema. Older facts remain available through Explorer search. Ordinary recall filters to active facts with a clock key. [Migrations and schema](../src/memory/long_term.rs)

## Retrieval and prompt budgeting

With both memory features enabled, STM can search for up to five related durable facts during a summary update. The published STM snapshot can include exact recall references, and the main harness receives it within its 1,000-token foreground allowance. The main harness can also request LTM directly with `recall_memory`. [STM handoff](architecture.md#stm) · [LTM recall](architecture.md#storage-recovery-and-recall)

## `recall_memory` tool

The tool accepts a lexical query or an exact reference. It can filter by topic, open a topic’s version history, walk a node branch, or page through an original source. A lexical query defaults to five facts and accepts up to ten. The fact array is capped at 500 local-tokenizer tokens, with a 1,800-byte fallback when tokenization fails. Source matches and exact-reference results have their own bounds. [Tool implementation](../src/tools/mod.rs)

## Privacy, lifecycle, and settings

LTM is VM-wide and disabled by default. While enabled it indexes eligible saved activity from active chats, archived chats, and goal runs. The private state directory holds the database and SQLite sidecars. The archive can contain message text, tool arguments, and tool results. The model receives source passages as untrusted evidence. Evidence validation and checks for credential-like facts reduce what gets promoted into durable memory. The original source archive retains its recorded text. [Source records and validation](../src/memory/long_term.rs)

Disabling LTM pauses extraction and main-model recall while leaving the database available to Memory Explorer. Clearing LTM deletes facts and indexed sources and moves both bookmarks to the end of readable saved chats and runs. Saved transcripts remain in their normal stores. [Clear operation](../src/memory/long_term.rs) · [Settings API](api.md#requests)

## Implementation and remaining validation

Existing tests cover topic versioning, archive-only records, evidence retention, and consolidation provenance. Verify restart and queue recovery, memory clearing, and model latency on a disposable VM when changing those paths. [LTM tests](../src/memory/long_term.rs) · [Consolidation tests](../src/memory/long_term/consolidation.rs) · [VM checks](deployment.md#verify)
