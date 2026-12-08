# Pluto memory harness system design

The current implementation covers **short-term memory (STM) for VM chat**. It is off by default and can be enabled in the VM's model settings. The chat handler reads completed memory while a Rust background task updates it. A dedicated guest-local `llama.cpp` process runs the selected **LFM2.5-350M QAD Q4_0** model on CPU.

## Execution and ownership

| Owner | Execution | Responsibility |
| --- | --- | --- |
| VM chat handler | Foreground task in the Pluto VM service | Saves messages and tool runs, queues saved message ranges, and builds the main model's context. |
| Rust memory harness | One background Tokio task in the same service | Consumes the bounded queue, reads the saved transcript, builds summarizer requests, and publishes completed snapshots. |
| `llama.cpp` | Separate process inside the VM | Loads the model and returns summary text over loopback. |
| Diagnostics writer | Existing background diagnostics thread | Writes per-chat metadata to the rotating VM diagnostics log. |

```mermaid
flowchart LR
    subgraph FG["Foreground · VM chat handler"]
        Save["Save completed turn"]
        Read["Assemble next prompt"]
    end
    Disk[("VM disk · raw chat and tool results")]
    subgraph BG["Background · Rust memory harness"]
        Q["Input · bounded queue of Job"]
        W["Worker · reads events and updates summary"]
        S[("Output · Snapshot in RAM")]
        Q --> W --> S
    end
    L["Separate guest process · llama.cpp"]
    D[("Existing VM diagnostics log")]

    Save --> Disk
    Save -->|"Copy chat reference and sequence into queue"| Q
    Disk -->|"Replay saved events"| W
    W <-->|"Previous summary + new events / updated text"| L
    S -->|"Read latest completed snapshot"| Read
    Disk -->|"Load raw history"| Read
    W -->|"Update metadata"| D
    Read -->|"Context decision"| D
```

[VM chat integration](../pluto/src/vm.rs) · [Rust memory harness](../pluto/src/vm_memory.rs) · [Full VM architecture](architecture.md#system-diagram-revision-5--vm-short-term-memory)

## Input, model payload, and output

The queue stores **references to saved chat**, so pending work can be recovered from disk when a notification is missed. Message sequence numbers are one-based within a chat. Saved tool runs are attached to the user message that initiated them.

| Rust type | Fields | Lifetime and ownership |
| --- | --- | --- |
| `Job` | `path: PathBuf`, `through_seq: usize`, `queued_at: Instant`, `trace: Arc<Trace>` | The chat handler creates it. A bounded Tokio MPSC queue holds up to eight jobs for the worker. |
| `MemoryEvent<'a>` | `seq: usize`, `role: &'a str`, `content: &'a str`, `tool_results: Vec<ToolResult<'a>>` | The worker creates it from saved history for one model request. |
| `ToolResult<'a>` | `tool: &'a str`, `action: &'a str`, `status: ToolRunStatus`, `result: String` | The worker sends a bounded text excerpt of the recorded result. |
| `Snapshot` | `through_seq: usize`, `text: String` | The worker publishes the bookmark and summary as one immutable `Arc<Snapshot>`. |
| `Snapshots` | `Arc<Mutex<VecDeque<(PathBuf, Arc<Snapshot>)>>>` | Shared RAM cache of up to 32 chats. A short lock protects reads and publication. |

The foreground calls `ingest(path, through_seq, trace)` to submit work and `read(path, active_seq, context_limit, trace)` to retrieve an optional pair of **bookmark and rendered context**. The worker serializes the model input once. For example:

```json
{
  "summary": {
    "through_seq": 41,
    "text": "The prototype uses SQLite."
  },
  "pending": [
    {
      "seq": 42,
      "role": "user",
      "content": "Move the prototype to PostgreSQL.",
      "tool_results": []
    }
  ]
}
```

The model returns plain summary text, such as “The prototype uses PostgreSQL.” The worker publishes it with bookmark **42**. The bookmark establishes which saved messages were processed. A summary can still omit or misstate a fact.

## Background update loop

1. **Queue saved work.** At the start of a turn, the chat handler can queue earlier saved messages. After the turn is saved, it queues the range that includes the new message, any recorded tool runs, and the reply when available.
2. **Read and batch.** The worker reads the original transcript and takes up to three messages after the last bookmark. It bounds excerpts and shrinks the batch when needed to fit the summarizer's input budget.
3. **Generate and publish.** The worker sends the previous summary and batch to `llama.cpp`. If it receives a usable response, it publishes the text and new bookmark together. If the update fails, the last published snapshot stays available and later work can replay from its bookmark.
4. **Read on the next turn.** The chat handler uses a fitting snapshot plus messages after its bookmark, including the latest user message. If the snapshot is missing or over budget, it uses saved history. It reads the snapshot without waiting for inference.

The worker uses a 4,096-token model context, a 1,638-token input limit including framing, and a 614-token generation cap. The main model has a separate **1% design target and provisional 2% cap** for injected STM. The current implementation conservatively compares rendered UTF-8 bytes with 2% of the configured main context limit. With an unknown limit or an oversized snapshot, the turn uses saved history.

A VM or service restart clears the RAM snapshots. The original transcript and tool results stay on disk. A subsequent chat turn can trigger a rebuild when the feature is enabled and the local model is running. Disabling the feature through VM settings clears the snapshots.

## Memory diagnostics

Open the VM chat's **Diagnostics → Memory diagnostics** event filter. Select **All messages** to follow bookmarks across turns. Background events retain the originating chat and turn identifiers.

| Event | Producer | Logged data |
| --- | --- | --- |
| `memory_queue` | Chat handler | Requested bookmark and queue status, including a full queue or unavailable worker. |
| `memory_context` | Chat handler | Whether STM was used or skipped, the bookmark, active user message index, raw message count, and budget when applicable. |
| `memory_update_started` | Worker | Starting and requested bookmarks plus time spent waiting in the queue. |
| `memory_snapshot_published` | Worker | Previous and new bookmarks, batch size, pending count, input and reported output tokens, summary size, whether the text changed, and update duration. |
| `memory_update_failed` | Worker | Failure category, current and requested bookmarks, and HTTP status when available. |

Memory events contain metadata. The existing model payload capture setting governs whether the main model's full input, including an injected summary, is logged. [VM setup and diagnostics](../pluto/vm/README.md#short-term-memory)

## Evaluation and deferred work

The [CPU replay](../experiments/pluto-memory/README.md#results) ran the real 350M model in the Lima guest. It retained the scoped database correction but repeated its summary in the final two updates, dropping later decisions. The Rust service path was exercised with mock endpoints. Further evaluation should cover more conversations, including corrections and unresolved work. If misses recur after input and prompt changes, fine-tuning the 350M model remains an option.

**Long-term memory design is deferred.** Keep the proposal that consolidation could use a completed STM snapshot for orientation and original saved events to verify corrections and recover omitted facts. Long-term storage, its bookmark, and the proposed temporary reserve for delayed consolidation are open design items.
