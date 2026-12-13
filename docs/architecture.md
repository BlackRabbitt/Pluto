# Pluto architecture

[Sandbox](#sandbox) · [STM](#stm) · [LTM](#ltm) · [Memory circle](#memory-circle)

Pluto runs the assistant in a Linux VM. On the host, `plutovm` manages the VM and relays API requests over SSH. In the guest, `pluto` runs the main harness and the optional memory harnesses.

## Sandbox

```mermaid
flowchart TB
    subgraph Host["Host · macOS on Apple Silicon"]
        Cli["Host CLI · plutovm"]
        Lima["Lima VZ · VM lifecycle and SSH"]
        Cli --> Lima
    end

    subgraph Guest["Guest · Alpine Linux ARM64"]
        Root["root · OpenRC and BusyBox cron"]
        Api["pluto-api · private Unix socket and Pluto service"]
        State[("Private state · /var/lib/pluto")]
        Tool["pluto-tool · terminal and local stdio MCP"]
        Work[("Tool workspace · /var/lib/pluto-workspace")]
        Root -->|"Starts service and submits scheduled goals"| Api
        Api --> State
        Api -->|"Scoped sudo for tool execution"| Tool
        Tool --> Work
    end

    Lima <-->|"SSH carries newline-delimited API JSON"| Api
    Api <-->|"Configured connections"| Remote["Main model and remote HTTP MCP"]
```

| Layer or profile | Execution and access |
| --- | --- |
| **Host CLI** | The VM CLI uses Lima SSH to reach the guest's private Unix socket. The service runs the chat and tool loop inside the guest. |
| **`root`** | OpenRC supervises the Pluto service and BusyBox cron. The installer provisions accounts and grants scoped operations for crontab changes, tools, and installation of the shared memory runtime. |
| **`pluto-api`** | Owns service state and the API socket. Runs foreground chat, goal workers, and the optional STM and LTM workers. The managed memory model also runs under this account. |
| **`pluto-tool`** | Runs local commands and stdio MCP servers in the guest workspace. The launcher supplies a clean environment. |

The VM template uses **plain mode**, an empty host-mount list, disabled host-loopback access, and no built-in containers. The guest has outbound networking. A main model on the Mac can be reached through an explicitly configured model tunnel. The memory model and Memory Explorer listen on guest loopback. [Lima template](../vm/lima.yaml) · [VM provisioning](../vm/setup-vm.sh)

### CPU, RAM, and disk

| Resource | Current configuration |
| --- | --- |
| **Runtime VM** | Alpine 3.24, ARM64, VZ, **2 vCPUs**, **2 GiB configured RAM**, and a **4 GiB sparse disk** by default. |
| **Build VM** | A separate Lima builder produces the Linux ARM64 executable. Pluto's CLI creates a new builder with **3 GiB RAM and an 8 GiB disk**. |
| **STM and LTM inference** | **LFM2.5-1.2B-Instruct QAD Q4_0**, ~696 MB on guest disk, served by `llama.cpp` on CPU at **`127.0.0.1:18092`**. One inference thread, one batch thread, one slot, **4,096 tokens** of context, and prompt caching disabled. |
| **Main model** | Runs at the configured endpoint. Its compute and memory depend on where that endpoint runs. |

The 1.2B model requires at least **2 GiB configured VM RAM**. [Build command](../vm/plutovm)

### Main and memory harnesses

| Interface | Data and ownership |
| --- | --- |
| Host CLI ↔ VM | Rust `Request` and `Response` enums serialized as newline-delimited JSON over SSH to the private Unix socket. |
| Main harness ↔ configured model | Each chat or goal turn builds a prompt, calls the configured model, handles tool calls and approvals, and saves the outcome. The main model can run locally or at a hosted endpoint. |
| API or cron → goal worker | Manual, one-time, and recurring submissions use the same job store and turn loop. Saved goals and run outcomes persist on the guest disk. |
| Main harness ↔ tools | Local commands and stdio MCP servers run as `pluto-tool`. The service connects to configured remote HTTP MCP servers. The turn can discover skill instructions or tool schemas on demand. |
| Saved activity → memory harnesses | Optional background workers read saved messages and tool results. The main harness can receive the published STM snapshot and call `recall_memory` to look up LTM. |

STM and LTM start disabled and can be enabled separately. Enabling either provisions the same guest-local model runtime. The workers share one inference permit, and LTM yields when STM is waiting for it. [Main harness](../src/agent.rs) · [Inference coordinator](../src/memory/inference.rs) · [Guest API](api.md)

<a id="memory-harness"></a>

## STM

One VM has **one rolling short-term summary and one bookmark per contributing chat or goal run**. The STM worker keeps the published snapshot in RAM. The main harness reads that snapshot when building a turn and can proceed while memory inference runs in the background.

```mermaid
flowchart LR
    Save["Save chat turn or goal outcome"] --> Disk[("Guest disk · saved messages and tool results")]
    Save --> Queue["Bounded queue · source and target sequence"]
    Queue --> Worker["STM worker · one writer"]
    Disk --> Worker
    LTM[("SQLite · related durable memories")] -->|"Optional lexical lookup"| Worker
    Worker <-->|"Summary proposal"| Model["Guest-local memory model"]
    Worker --> Snapshot[("RAM · summary and per-source bookmarks")]
    Snapshot -->|"Previous summary and bookmark"| Worker
    Snapshot -->|"Published summary and recall references"| Prompt["Next main-model prompt"]
    Disk -->|"Raw messages after the active bookmark"| Prompt
```

| Data | Ownership and use |
| --- | --- |
| Queue entry | Holds a source reference, saved sequence, and trace reference. The queue holds eight entries. Saved chat history lets a later notification catch up if the queue was full. |
| Goal transcript | A completed run contributes under `job-<run-id>`. Continuing that run in Chat uses the same ID and can read the existing STM bookmark. |
| Summary input | The previous summary, up to two already-covered messages, and up to three new messages with selected tool-result excerpts. With LTM enabled, STM can fetch up to five related durable memories and retain exact recall references. |
| Published snapshot | One immutable update contains the summary, rendered token count, and per-source bookmarks. A failed update leaves the last snapshot available. |
| Foreground context | The summary and the unprocessed suffix of the active conversation. An absent, over-budget, or otherwise unusable snapshot causes the turn to use saved history. |

**Example.** A snapshot covers chat A through 42 and chat B through 12. B can use the shared summary plus its raw messages from 13 onward. If the worker processes A’s next three messages, it publishes updated text and bookmarks **A:45, B:12** together. A new chat can read the shared summary with bookmark zero.

The worker budgets **1,638 input tokens** and **896 output tokens** per summary request, with a prompt target of up to **200 words**. The rendered snapshot has a **1,000-token foreground allowance**, measured with the local memory tokenizer. Restarting Pluto or disabling STM clears that snapshot. The saved source transcripts remain on disk. [STM worker](../src/memory/short_term.rs) · [Memory diagnostics](deployment.md#memory-diagnostics)

## LTM

Long-term memory persists in `/var/lib/pluto/ltm_store.sqlite`. It keeps **source records, evidence-linked topic versions, and connections between memories**. Its background worker can index saved conversations while STM is disabled. Foreground recall reads committed records while extraction continues. [LTM worker and store](../src/memory/long_term.rs)

### Memory circle

**Read the circle from the outside inward.** Memory Explorer calls this view the **memory clock**. The outer ring opens the archive. Topic sectors bring the relevant events together, and inward bands show a topic’s development and deeper connections.

| Part of the circle | What it shows |
| --- | --- |
| Outer ring | Dated messages and tool results run clockwise from oldest to newest on each archive page. The archive list includes undated records and sources that produced no durable fact. |
| Angle around the circle | The browser places related topics near each other using words in the topic keys and labels, with extra weight for saved connections. The angle represents topic relatedness. Dates and times appear in the detail view. |
| Topic bands | Each topic opens its version history. Intent, progress, outcome and standing describe the fact. Depth counts consolidation steps. |
| Deeper connections | Sparse rings sized to the deepest visible brief show current briefs and their earlier parents. Select a brief to trace the visible path to source records on this page. The detail view also opens off-page evidence. Positions can shift independently of durable IDs. |

**Example.** “I want to buy a TV,” “I found a Sony TV for review,” and “I bought the Sony TV” become intent, progress, and outcome on one topic. Routine recall can return the purchase as the current outcome. Opening the sector still shows the earlier decisions and the original messages supporting them. [Topic history test](../src/memory/long_term.rs) · [Circle rendering](../src/memory/ui/explorer.html)

```mermaid
flowchart LR
    Saved["Saved chat or goal run"] --> Archive[("Outer ring · indexed originals")]
    Archive --> Extract["Source chunks and original evidence"]
    Extract --> Check["Resolve milestone or verify proposed fact"]
    Check -->|"Accepted"| Topic[("Topic sector · current milestone and prior versions")]
    Topic --> Consolidate["Check a connection between two parent memories"]
    Consolidate -->|"Supported relationship or timeline"| Inner[("Inner arc · deeper connection")]
    Topic --> Recall["Recall current memory or inspect its history"]
    Inner --> Recall
    Recall -->|"Follow evidence links"| Archive
```

### From source to topic

1. **Archive the source.** The worker reads saved active and archived chats and completed goal runs. It indexes messages and recorded tool results with stable source references such as `<chat-id>:message:<sequence>` and `<chat-id>:tool:<call-id>`. The archive can advance independently of fact extraction. Chat JSON is stored under `/var/lib/pluto/chats`, with archived chats under `chats/archive`. Messages are ordered role/text pairs, and tool runs are indexed by their initiating user message.
2. **Prepare evidence.** Extraction batches cover up to three saved messages. Long sources are split into bounded chunks with overlap. Tool and skill discovery results, memory recall results, and successful terminal acknowledgments without output stay in the archive and skip extraction.
3. **Propose and verify.** Purchases use the general extractor. The model proposes durable facts from the active passage and nearby conversation and up to three earlier archived passages. Alongside full-text retrieval, the local model may select one related observation from up to ten prior verified user claims, even without shared words. The candidate pool considers the latest 48 eligible rows outside the nearby message window. Only an original quote from the selected row enters extraction. A missing, invalid or uncertain choice leaves lexical retrieval intact. Each proposed fact cites the active passage and up to two supporting passages. Pluto resolves the citations to original excerpts, then checks the model-generated claim for evidence and durability. New facts store a fixed compatibility value in the legacy confidence column. Evidence checks determine acceptance.
4. **Commit a version.** A newer fact updates the current state of its topic. Older arrivals remain in history. Shared evidence can reconnect a later milestone whose proposed topic key changed. Accepted facts, evidence links, and the extraction bookmark are committed together.
5. **Consolidate independently.** After a batch commits, the worker can extend an earlier brief with a later fact. It gathers nearby turns, full-text matches, matching subjects and shared citations. The local ring orders candidates by normalized topic, entity and event order with wraparound. It is independent of the browser page. Adjacency alone never proves a relationship. A compatible new observation produces a dated sequence of stages and a latest assertion. Repeated normalized assertions at the same stage add no depth. Each branch stops independently. A brief must fit 12 distinct evidence passages and 420 bytes of timeline text. Each merge needs a new cited observation, so a brief can currently span at most 11 merges. New disagreements can start a fresh chain while old sources remain accessible.
6. **Refine patiently.** Every 30 seconds the LTM worker can also try one queued current timeline. The local model proposes a compact relationship from the ordered original passages. A second call checks support and the latest state. Each call separately yields priority to waiting STM requests. Rejected proposals leave the timeline intact. Transient errors defer work for five minutes. A transaction checks the original evidence and current status again before publishing. [Consolidation](../src/memory/long_term/consolidation.rs) · [Synthesis](../src/memory/long_term/consolidation/synthesis.rs)

STM and LTM run independently. A published STM snapshot can cover recent turns while extraction lags, but it can omit details and advances on its own schedule. The source bookmark measures archive coverage and the extraction bookmark measures processed messages. Neither guarantees that deeper summaries are ready. Foreground recall uses committed data without waiting for the queue. Only the STM bookmark determines the automatic raw conversation suffix. When the snapshot fits, the model gets its summary and every subsequent message. If the summary omits a detail, the model can call `read_chat_history` to browse the summarized prefix of this chat in reverse order, search a literal phrase, or read a one-based message number with character pagination. This works before indexing and with LTM disabled. Messages flagged by the credential marker check are withheld. Without a usable snapshot, the full chat goes into the turn. Memory Explorer shows the last interactive turn’s counts since service startup alongside current LTM processing progress. Query-based recall checks the indexed interval between extraction and archive bookmarks across chats and returns up to three matching `pending_user_sources`, even alongside an inner hit. A direct reference still opens the exact saved version. These excerpts are unverified and limited to 360 characters each. [Memory evaluation](memory-evaluation.md)

### Storage, recovery, and recall

| Component | Current behavior |
| --- | --- |
| SQLite and indexes | Bundled SQLite uses WAL and FTS5, with a 200 ms busy timeout. Tokio dispatches database work through `spawn_blocking`. Facts and source records have separate lexical indexes. |
| Durable progress | The worker keeps separate source and extraction bookmarks and a 32-entry notification queue. Reconciliation compares saved activity with both bookmarks at startup and every 30 seconds. Transient failures leave the extraction bookmark in place and use per-source backoff from 5 seconds to 30 minutes with jitter. Invalid model output can receive two corrective retries, then the chunk is skipped with a diagnostic while its archived source remains available. |
| Routine recall | `recall_memory` searches current memories lexically, with FTS5 BM25 ranking and stable time and ID tie-breaking. It can filter by topic, defaults to five facts and accepts up to ten. The fact array is capped at 500 local-tokenizer tokens, or 1,800 bytes if tokenization is unavailable. Raw source search can supplement the results or provide evidence when there is no fact match. Source matches and exact-reference results have their own bounds. |
| Exact recall | `topic:<key>` opens version history, `node:<id>` opens a branch, and an exact source reference opens the indexed message or tool result. The main harness can follow references passed through STM or ask for lexical recall directly. |
| Condensed detail | After 90 days, routine fact search omits optional hidden detail from dated results. The current statement remains recallable, and history, evidence, and sources stay available in the Explorer. |
| Upgrade and clear | Older facts remain browsable after upgrading, while ordinary recall excludes legacy facts without a clock key. Available saved sources can be reprocessed into topics. Clearing LTM deletes the derived database records and advances both bookmarks to the end of readable saved chats and runs so the same history stays cleared. |

Extraction allows up to **896 output tokens** and budgets its input against the shared model’s **4,096-token context**. The guest stores the model weights under `/var/lib/pluto/memory`. [Worker and store](../src/memory/long_term.rs) · [Recall tool](../src/tools/mod.rs)

### Database schema

| Stored data | Role |
| --- | --- |
| `ltm_sources` and `ltm_source_fts` | Indexed original messages and tool results, with source references, timestamps, and tool metadata. |
| `ltm_synthesis` | Schema version 9 adds durable per-brief work and retry times. |
| `ltm_facts` and `ltm_fts` | Durable facts and topic versions, including stage, current status, supersession, and exact evidence excerpts. Schema version 6 adds consolidation depth, parent fact IDs, and a pending-consolidation timestamp. |
| `ltm_fact_sources` and `ltm_nodes` | Link facts to indexed sources and represent the browsable source and detail hierarchy. |
| `ltm_source_bookmarks` and `ltm_bookmarks` | Track archiving and extraction independently. Message indexes are zero-based. A bookmark of `N` covers the range `[0, N)`. |

The migration code defines the schema. The same source contains tests for topic versioning, archive-only records, and evidence retention. The consolidation tests cover parent links and exact quotations. [Schema and LTM tests](../src/memory/long_term.rs) · [Consolidation tests](../src/memory/long_term/consolidation.rs)

### Privacy and lifecycle

LTM data is VM-wide and can surface across chats. The private state directory holds the database and SQLite sidecars. The indexed archive can contain saved message text, tool arguments, and tool results. The memory prompts treat these as untrusted evidence. Evidence validation and checks for credential-like facts govern what becomes durable memory. The original source archive retains its recorded text. Memory logs can include model input and output payloads, so treat exported data as private.

Disabling LTM pauses extraction and main-model recall. The database remains available in Memory Explorer. Clearing LTM preserves the original chat and run files in their normal stores. When changing these paths, use a disposable VM to verify restart and queue recovery, clearing, and model latency. [Settings API](api.md#requests) · [VM checks](deployment.md#verify)

### Memory Explorer

The guest service embeds the browser pages and serves them on guest loopback at `127.0.0.1:18093`. On the host, run `plutovm memory-ui` and open `http://127.0.0.1:18093`. The UI shows the circle, searchable archive, evidence, version history, and LTM progress. Browsing and searching use the SQLite store. [Open Memory Explorer](deployment.md#memory-explorer) · [HTTP routes](../src/service/memory_http.rs)
