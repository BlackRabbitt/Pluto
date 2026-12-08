# Pluto VM architecture

This diagram shows the implemented Pluto VM architecture, including live chat, background jobs, schedules, the VM clock, and how the model discovers skills and MCP tools. **Diagram revision 4** covers the model-facing tool paths.

## System diagram

```mermaid
flowchart TB
    subgraph Host["Mac host"]
        Desktop["Pluto Desktop<br/>Chat, jobs, schedules, and VM clock"]
    end

    Model["Configured model endpoint"]
    RemoteMcp["Configured remote HTTP MCP servers"]

    subgraph VM["Alpine VM"]
        subgraph Root["root · service management"]
            OpenRC["OpenRC and supervise-daemon"]
            Cron["BusyBox crond"]
            Crontab[("pluto-api crontab<br/>Recurring and one-time entries")]
            OpenRC -->|"Start at boot"| Cron
            Crontab -->|"Scheduled entries"| Cron
        end

        subgraph Service["pluto-api · Pluto service"]
            Socket["Private Unix socket"]
            Chat["Regular chat<br/>Live turn"]
            Store[("Job queue and run state<br/>VM disk")]
            Worker["Background job worker"]
            Agent["Shared model and tool loop"]
            Skills["find_skills searches registered skills<br/>load_skill reads instructions"]
            Mcp["MCP catalog discovered at turn start<br/>find_tools exposes one matching schema"]
            Settings[("Registered skill metadata and SKILL.md files")]

            Socket -->|"Send"| Chat
            Chat <-->|"Live turn"| Agent
            Socket -->|"Submit or query run"| Store
            Store <-->|"Claim job and save checkpoints"| Worker
            Worker <-->|"Run goal / execution results"| Agent
            Agent <-->|"Skill lookup or load"| Skills
            Skills --> Settings
            Agent <-->|"Tool listing and calls"| Mcp
        end

        subgraph Tool["pluto-tool · local tool profile"]
            Local["Terminal commands and stdio MCP servers"]
            Workspace[("Guest workspace")]
            Local --> Workspace
        end

        OpenRC -->|"Runs service as pluto-api"| Socket
        Socket -->|"Save schedule via scoped crontab command"| Crontab
        Cron -->|"Submits a due goal as pluto-api"| Socket
        Agent -->|"Scoped sudo runs terminal commands"| Local
        Mcp -->|"Scoped sudo launches stdio servers"| Local
    end

    Desktop <-->|"Lima SSH"| Socket
    Agent <-->|"Messages, available tool schemas, and tool calls"| Model
    Mcp <-->|"Streamable HTTP"| RemoteMcp
```

## Execution and account boundaries

- **Mac host.** Desktop sends requests over Lima SSH and streams regular chat replies. For background jobs, it gets a run ID and can reconnect to check the result. [VM transport](../pluto-desktop/src/desktop/vm_client.rs#L1419)
- **Alpine root.** OpenRC manages Pluto and BusyBox cron. The service installs Desktop schedules through scoped access to the `pluto-api` crontab. Cron fires the scheduled submissions as `pluto-api`. [Service definition](../pluto/vm/pluto.init#L4) · [VM provisioning](../pluto/vm/setup-vm.sh#L10)
- **`pluto-api`.** The service runs live chat and queued goals through the shared model and tool loop. Planner and Reviewer calls are proposed in the [Autopilot design](../research/AUTONOMOUS_RESEARCH.md#planner-and-reviewer).
- **`pluto-tool`.** The service uses scoped sudo rules to launch terminal commands and local stdio MCP servers as the tool account. Those processes work in the guest workspace. [Tool account and sudo rules](../pluto/vm/setup-vm.sh#L5)

[Implemented foundation](../research/AUTONOMOUS_RESEARCH.md#implemented-alpine-foundation) · [Operations guide](../pluto/vm/README.md#background-jobs)

## What the model can call

| Capability | Available on the first model request | Available on demand |
| --- | --- | --- |
| Local commands | `terminal`. VM Desktop chat also exposes package installation when enabled. | The terminal runs installed commands through the tool account. |
| Registered skills | `find_skills` and `load_skill` when skills are registered. Picker selections preload their instructions. | `find_skills` returns up to three names and descriptions. `load_skill` returns the full instructions for a registered name. |
| MCP tools | `find_tools` when discovered tools exist. Explicitly selected tools are callable immediately. Without a selection, all discovered schemas are available up front when there are at most three tools and 8 KiB of definitions. | `find_tools` makes the best match callable on the next model request. Pluto lists tools from configured servers at turn start. |

Pluto prepares separate in-memory BM25 search data for registered skills and discovered MCP tools at turn startup. Searches in the same turn reuse it. [BM25 search data](../research/TOOL_DISCOVERY.md#bm25-search-data-in-memory)

## Diagram revisions

When the diagram’s components, connections, or implementation status change, increment its revision and add a row below. Keep the research copy in sync. Git retains the previous diagram for each committed revision.

| Revision | Date | Changes |
| --- | --- | --- |
| 4 | 2026-12-06 | Shows implemented services and model-facing skill and MCP discovery. Moves proposed Planner and Reviewer calls to the research design. |
| 3 | 2026-11-28 | Added the VM local clock and one-time schedules. The VM removes a one-time trigger after it queues the run. |
| 2 | 2026-11-28 | Added Desktop-managed schedules and the VM service’s scoped crontab update path. |
| 1 | 2026-11-28 | Recorded the layered VM architecture, live chat and background job paths, and placement of the planned Autopilot calls. |

## System diagram revision 5 · VM short-term memory

2026-12-08

### Example across two turns

1. **Save the turn.** You tell Pluto, “Use PostgreSQL for this prototype.” Pluto saves the conversation and queues the saved message range for the memory worker.
2. **Update memory in the background.** The worker asks the local model for a rolling summary and publishes it in RAM with a bookmark, such as “through message 42.”
3. **Build the next prompt.** If your next message is 43 and the summary fits, Pluto sends the summary through 42 plus message 43. If the worker is still catching up, Pluto uses its last usable summary and the messages after that bookmark. With no usable summary, Pluto uses the saved history.

**After a VM restart**, the RAM summary and bookmark are gone. The saved conversation and tool results are still on disk, so the worker can rebuild memory when you return to the chat and the local model is running again.

### Foreground and background responsibilities

| Owner | Runs where | Owns |
| --- | --- | --- |
| VM chat handler | Foreground task in the Pluto VM service | Saves the transcript and tool results, submits a chat reference and sequence, and chooses the context for each turn. |
| Rust memory worker | Background Tokio task in the same Pluto VM service | Consumes the queue, reads saved events, and publishes each chat's RAM summary and bookmark together. |
| `llama.cpp` | Separate CPU process inside the VM | Loads the 350M model and returns summary text. The Rust worker sets the bookmark. |

The swimlane shows a turn finishing while the worker is still processing. On the next turn the chat handler reads whichever completed snapshot is available at that moment.

```mermaid
sequenceDiagram
    actor Desktop
    box Pluto VM service · one process
        participant Chat as Foreground · chat handler
        participant Disk as VM disk · saved transcript
        participant Queue as RAM · bounded queue
        participant Worker as Background · Rust worker
        participant Snapshot as RAM · summary and bookmark
    end
    participant Local as Guest process · llama.cpp

    Chat->>Disk: Save chat and tool results through message 42
    Chat-)Queue: Submit chat reference and sequence 42
    Queue-->>Worker: Deliver queued work
    par Foreground completes the turn and can start the next
        Chat-->>Desktop: Send the completed turn
        Desktop->>Chat: Send message 43
        Chat->>Snapshot: Read latest completed snapshot without waiting
        alt Usable snapshot through message 42
            Note right of Chat: Use summary through 42 and raw message 43
        else Older usable snapshot
            Note right of Chat: Use its summary and every newer message
        else No usable snapshot
            Note right of Chat: Use saved history
        end
    and Background updates short-term memory
        Worker->>Disk: Read saved events through 42
        Worker->>Snapshot: Read previous summary and bookmark
        Worker->>Local: Summarize previous summary and new events
        Local-->>Worker: Return summary text
        Worker->>Snapshot: Publish summary and bookmark together
    end
```

### Infrastructure and data flow

```mermaid
flowchart LR
    Desktop["Pluto Desktop<br/>VM model settings and chat diagnostics"]
    Main["Main model<br/>Configured chat endpoint"]

    subgraph Guest["Alpine Linux guest · Lima"]
        subgraph Service["Pluto VM service · pluto-api"]
            Socket["Private VM API socket"]
            Chat["Foreground chat and tool loop"]
            Transcript[("Saved chat and tool results<br/>VM disk")]
            Queue["Bounded queue<br/>Chat reference and latest saved sequence"]
            Worker["Rust memory worker<br/>Summarizes batches of saved events"]
            Snapshot[("RAM snapshot<br/>Summary and bookmark")]
            Context["Build context for the next turn"]
            Diagnostics[("Per-chat diagnostics<br/>Queue, updates, and context decisions")]

            Socket -->|"Send message or change settings"| Chat
            Chat -->|"Save chat messages and tool results"| Transcript
            Chat -->|"At turn boundaries, when enabled"| Queue
            Queue --> Worker
            Transcript -->|"Read original events through queued sequence"| Worker
            Snapshot -->|"Previous summary"| Worker
            Worker -->|"Publish summary and bookmark together"| Snapshot
            Snapshot -->|"Read latest completed snapshot"| Context
            Transcript -->|"Newer messages, or saved history if summary is skipped"| Context
            Chat -->|"Current user message stays in the raw suffix"| Context
            Chat -->|"Queue and context decisions"| Diagnostics
            Worker -->|"Bookmark changes, timings, tokens, and failures"| Diagnostics
            Diagnostics -->|"Read chat diagnostics"| Socket
        end

        Local["Dedicated llama.cpp endpoint<br/>LFM2.5-350M QAD Q4_0 · guest CPU"]
        Worker <-->|"Loopback request and updated summary"| Local
    end

    Desktop <-->|"Lima SSH"| Socket
    Context -->|"Summary within budget and raw messages"| Main
    Main -->|"Replies and tool calls"| Chat
```

Short-term memory is off by default and can be enabled in the VM's model settings. The chat loop can proceed while the worker runs. An enabled turn uses a completed snapshot when it fits the configured context budget, with a provisional cap of 2%. The saved transcript is also the replay source after a service restart. The worker's diagnostics record metadata. The existing model payload capture setting controls whether the main model's full input is logged.

The Rust service path was exercised with mock model endpoints. The earlier CPU benchmark ran the real 350M model in Lima using the experimental harness. Long-term consolidation remains a design note.

[Rust worker](../pluto/src/vm_memory.rs) · [VM setup and diagnostics](../pluto/vm/README.md#short-term-memory) · [Memory design](Pluto_Memory_Harness_System_Design.md)
