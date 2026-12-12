# Pluto architecture

[Sandbox](#sandbox) · [Memory harness](#memory-harness) · [LTM design and implementation](ltm-design.md) · [Complete system](#system-diagram)

Pluto Desktop supports standalone execution on the Mac and isolated execution in a Linux VM. The diagrams below show the current VM design, including optional STM and persistent LTM for VM mode.

## Sandbox

```mermaid
flowchart TB
    subgraph Host["Host · macOS on Apple Silicon"]
        Desktop["Pluto Desktop · user account"]
        Lima["Lima VZ · VM lifecycle and SSH"]
        Desktop --> Lima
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
| **Standalone mode** | The Pluto library runs inside Desktop. Terminal commands and local MCP servers use the Mac user's permissions. |
| **VM mode** | Desktop uses Lima SSH to reach the guest's private Unix socket. The service runs the chat and tool loop inside the guest. |
| **`root`** | OpenRC supervises the Pluto service and BusyBox cron. The installer provisions accounts and grants scoped operations for crontab changes, tools, and the optional STM runtime package install. |
| **`pluto-api`** | Owns service state and the API socket. Runs foreground chat, goal workers, and the optional memory worker. The managed STM server also runs under this account. |
| **`pluto-tool`** | Runs local commands and stdio MCP servers in the guest workspace. The launcher supplies a clean environment. |

The VM template uses **plain mode**, an empty host-mount list, disabled host-loopback access, and no built-in containers. The guest has outbound networking. A main model on the Mac can be reached through an explicitly configured model tunnel. The STM endpoint is guest-local. [Lima template](../pluto/vm/lima.yaml) · [VM provisioning](../pluto/vm/setup-vm.sh) · [Sandbox boundaries](../research/SANDBOXING.md#2-what-crosses-the-vm-boundary)

### CPU, RAM, and disk

| Resource | Current configuration |
| --- | --- |
| **Runtime VM** | Alpine 3.24, ARM64, VZ, **2 vCPUs**, **2 GiB configured RAM**, and a **4 GiB sparse disk** by default. |
| **Build VM** | A separate Lima builder produces the Linux ARM64 executable. Pluto's CLI creates a new builder with **3 GiB RAM and an 8 GiB disk**. |
| **STM and LTM inference** | **LFM2.5-1.2B-Instruct QAD Q4_0**, ~696 MB on guest disk, served by `llama.cpp` on CPU at **`127.0.0.1:18092`**. One inference thread, one batch thread, one slot, **4,096 tokens** of context, and prompt caching disabled. |
| **Main model** | Runs at the configured endpoint. Its compute and memory depend on where that endpoint runs. |

The 1.2B model requires at least **2 GiB configured VM RAM**. The earlier 350M benchmark does not predict the larger model's RAM use or latency; measure the new model on representative VMs before lowering this minimum. [Build command](../pluto/vm/vm) · [Benchmark](../experiments/pluto-memory/README.md#results)

## Memory harness

One VM has **one rolling STM summary and one bookmark per contributing chat**. The Rust worker runs in the background inside the Pluto service. A separate guest-local `llama.cpp` process generates summary proposals. The Rust worker is the sole publisher of summaries and bookmarks. The chat handler supplies the main model with read-only historical context and tells it that memory updates happen in the background.

```mermaid
flowchart LR
    subgraph Foreground["Foreground · VM chat handler"]
        Save["Save completed turn or goal outcome"]
        Prompt["Build next chat or goal prompt"]
    end
    Transcript[("VM disk · ChatHistory or GoalRun")]
    subgraph Background["Background · one Rust writer"]
        Queue["Bounded Tokio queue · Job"]
        Merge["Render saved events and validate proposal"]
        Shared[("RAM · SharedSnapshot<br/>Summary + A:42, B:12")]
        Queue --> Merge --> Shared
        Shared -->|"Previous summary and source bookmark"| Merge
    end
    Local["Separate guest process · llama.cpp"]
    Diag["VM chat Diagnostics"]

    Save --> Transcript
    Save -->|"Enqueue chat reference and saved sequence"| Queue
    Transcript -->|"Read raw source messages and tool results"| Merge
    Merge <-->|"Previous summary and events / proposed summary"| Local
    Shared -->|"Read shared summary and active chat bookmark"| Prompt
    Transcript -->|"Active chat history or saved goal prompt"| Prompt
    Shared -->|"Live summary and bookmark map"| Diag
    Merge -->|"Update events"| Diag
    Prompt -->|"Context decision"| Diag
```

| Data type | Owner and location | Shape and use |
| --- | --- | --- |
| `ChatHistory` | Chat handler · guest disk | Ordered role/text pairs, optional timestamps, and recorded `ToolRun` values indexed by the initiating user message. Both paths can load it. |
| Memory queue job | Chat or goal runner → memory worker · RAM | Source ID, saved chat or run path, target sequence, enqueue time, and trace reference. The bounded queue has eight slots. |
| Model input | Memory worker · temporary RAM | Previous summary, up to two preceding messages, and the next batch with bounded recent tool-result excerpts. Routine successful terminal runs stay in the transcript. |
| `SharedSnapshot` | Memory worker publishes · RAM | `text: String`, rendered prompt text, its local token count, and `through_seq_by_chat: BTreeMap<String, usize>`. One immutable snapshot is published through `Arc<Mutex<Arc<SharedSnapshot>>>`. |
| `MemoryDiagnostics` | VM API → Desktop | Server status plus the current shared summary and bookmarks. The rotating JSONL event log records queue status, timings, token counts, failures, and use of STM. |

### Update and prompt handoff

The queue carries a saved chat or goal-run reference and the latest sequence. Manual and scheduled goals read the shared snapshot before execution. When a goal finishes, the service persists its outcome and recorded tool activity, then queues that saved run for STM processing under `job-<run-id>`. That ID is stable when the user continues the run in chat. Separate scheduled occurrences have separate run IDs and bookmarks; they still read and contribute to the same shared summary. The worker supplies the memory model with the previous summary, up to two already-covered messages for context, and the next batch. It separates selected tool results from the new conversation and keeps successful terminal runs in the transcript. The prompt asks the STM model to preserve the trigger and corrected value as a future rule. The worker checks the result before publishing. Failed updates leave the last snapshot available for replay from its bookmark.

**Example.** A published snapshot covers chat A through 42 and chat B through 12. B's message 13 is sent with the shared summary and B's raw message 13. When the worker finishes A's events 43–45, it publishes updated text and bookmarks **A:45, B:12** together. B can use that text on its next turn and still reads its own raw suffix from 13. A new chat can read the shared summary with bookmark zero.

The worker processes up to three saved messages per batch. It allows **1,638 input tokens** including framing and **896 output tokens**, with a prompt target of up to **200 words**. The main prompt has a fixed **1,000-token STM budget**, measured with the local STM tokenizer when the snapshot is published. If the summary is unavailable or exceeds its allowance, the foreground uses saved history. The bookmark map stays internal. Each bookmark measures processing progress within its source chat. Summary text can still omit or misstate a fact.

### Lifecycle and diagnostics

STM and LTM are off by default. Enabling either provisions the guest-local model runtime when needed. A service or VM restart clears the STM summary and bookmarks; LTM facts and bookmarks persist in SQLite. LTM can be cleared from VM settings without reindexing old transcripts. See the [LTM design and implementation](ltm-design.md). [STM worker](../pluto/src/vm_memory.rs) · [LTM store and worker](../pluto/src/vm_ltm.rs) · [Setup and diagnostics](../pluto/vm/README.md#short-term-memory)

The VM diagnostics view shows the live summary, server status, and bookmark map. It also distinguishes a published summary from a summary actually included in a chat request. The earlier CPU replay and later live guest smoke test establish performance and cross-chat injection on their fixtures. Live reviews have also shown a bookmark advancing despite a missed correction. [Memory diagnostics](../pluto/vm/README.md#memory-diagnostics) · [CPU replay](../experiments/pluto-memory/README.md#results)

## System diagram

```mermaid
flowchart TB
    Desktop["Mac · Pluto Desktop<br/>Chat, approvals, jobs, schedules, VM settings, diagnostics"]
    Main["Configured main model<br/>Local or OpenAI-compatible profile"]
    Remote["Remote HTTP MCP servers"]

    subgraph VM["Lima VZ guest · Alpine ARM64"]
        Cron["root · OpenRC and BusyBox cron"]
        subgraph Service["pluto-api · Rust VM service"]
            Api["Private Unix socket · typed API"]
            Live["Foreground chat handler"]
            Goals["Background goal workers"]
            Agent["Shared model and tool loop"]
            Memory["Background STM worker"]
            Skills["Skill registry and MCP discovery"]
        end
        subgraph Disk["Guest disk"]
            State[("Settings, transcripts, jobs, diagnostics")]
            Models[("Verified GGUF weights")]
            Workspace[("Tool workspace")]
        end
        Llama["pluto-api · separate llama.cpp process"]
        Tools["pluto-tool · terminal and stdio MCP"]

        Cron -->|"Starts service and submits due goals"| Api
        Api -->|"Chat requests"| Live
        Api <-->|"Settings and diagnostics"| State
        Api -->|"Submit or query goal"| Goals
        Live <-->|"Live turn"| Agent
        Goals <-->|"Goal execution"| Agent
        Live -->|"Saved range"| Memory
        Goals <-->|"Read STM and enqueue persisted outcome"| Memory
        Memory -->|"Shared summary and bookmark for a later turn"| Live
        Live <--> State
        Goals <--> State
        State -->|"Read saved transcript"| Memory
        Memory -->|"Write diagnostic events"| State
        Memory <--> Llama
        Models --> Llama
        Agent <--> Skills
        Agent -->|"Scoped execution"| Tools
        Tools <--> Workspace
    end

    Desktop <-->|"Lima SSH · Request / Response JSON"| Api
    Agent <-->|"Messages, model replies, and tool calls"| Main
    Skills <-->|"Discovery and remote calls"| Remote
```

| Interface | Data and ownership |
| --- | --- |
| Desktop ↔ VM | Rust `Request` and `Response` enums serialized as newline-delimited JSON. Desktop reads status and streams chat updates over SSH. |
| VM settings → main model | `ModelSettings` selects `LocalOnly` or `OpenAiCompatible`. Each `ModelProfile` holds the provider configuration, URL, model name, token environment reference, and context limit. |
| Desktop or cron → goal worker | Saved goals and `GoalRun` state live on VM disk. Recurring and one-time schedules submit runs through the service. Goals reuse the model and tool loop. |
| Agent → tools | Selected or discovered schemas, tool calls, results, and approval decisions. Local subprocesses run as `pluto-tool`. |

### What the model can call

| Capability | Initial request | On demand |
| --- | --- | --- |
| Local commands | `terminal`. VM Desktop chat also exposes package installation when enabled. | Terminal commands run installed executables under the guest tool account. |
| Skills | `find_skills` and `load_skill` when skills are registered. Selected skills are preloaded. | `find_skills` returns up to three matches. `load_skill` supplies the selected instructions. |
| MCP | Selected schemas are included immediately. Without a selection, initial schemas are included when the catalog fits the three-tool and 8 KiB limits. | `find_tools` can expose the matching schema on the next model request. |

Pluto builds in-memory BM25 indexes for skill and MCP discovery at turn startup and reuses them during the turn. [API types](../pluto/src/api.rs) · [Goal jobs and schedules](../pluto/vm/README.md#background-jobs) · [Tool discovery](../research/TOOL_DISCOVERY.md#bm25-search-data-in-memory)

## Diagram revisions

| Revision | Date | Changes |
| --- | --- | --- |
| 7 | 2026-12-08 | Reorganized the current architecture into sandbox, memory harness, and complete system views with execution profiles, data types, and resource boundaries. |
| 6 | 2026-12-08 | Added shared STM with one bookmark per chat. |
| 5 | 2026-12-08 | Added the VM STM worker, context flow, and diagnostics. |
| 4 | 2026-12-06 | Added implemented skill and MCP discovery and linked proposed Autopilot roles. |
| 3 | 2026-11-28 | Added the VM clock and one-time schedules. |
| 2 | 2026-11-28 | Added Desktop-managed schedules and scoped crontab updates. |
| 1 | 2026-11-28 | Recorded the layered VM, chat, and background job architecture. |
