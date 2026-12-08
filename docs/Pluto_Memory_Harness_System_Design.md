# System Design Specification: Pluto Asynchronous Memory Harness

## 1. Executive Summary & Design Philosophy

Pluto should carry relevant decisions, preferences, and lessons into later sessions while keeping the active prompt focused. A background worker maintains a rolling short-term summary and periodically consolidates durable material into long-term memory. Consolidation may lag. When a user correction is in the current context, Pluto can follow it immediately and incorporate it into long-term memory later.

- **Working memory** holds the current prompt and recent events.
- **Short-term memory (STM)** holds the active goal, project decisions, corrections, unresolved work, and relevant facts from the conversation.
- **Episodic, semantic, and procedural memory** cover past actions, durable facts and preferences, and learned workflows. Repository instructions such as `AGENTS.md` continue to enter the prompt as instructions.

## 2. System Architecture & RAM Structures

```text
Conversation events ──► ordered event log
                         ├──► STM queue ──► CPU summarizer ──► RAM snapshot
                         └──► LTM queue ───────────────────────────┐
                                                                  ▼
                                  RAM snapshot ──► LTM consolidation
                                                         │
                                                         ▼
                                                 Durable memory store
```

Each chat has a FIFO `VecDeque`. Append at the back and retire the covered prefix from the front. A chat registry can use a `HashMap` keyed by chat ID when needed.

```rust
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct Event {
    seq: u64,
    payload: EventPayload, // Typed user message, assistant message, or tool result
}

struct SummarySnapshot {
    through_seq: u64,
    text: Box<str>,
}

struct ChatMemory {
    summary: Arc<SummarySnapshot>,
    pending: VecDeque<Arc<Event>>,
    pending_bytes: usize,
}

type SharedChatMemory = Arc<Mutex<ChatMemory>>;
```

The foreground captures a consistent summary and raw-event range under a short lock. The worker takes references to a contiguous batch under the same lock. Both release it before tokenization, inference, or disk I/O. Sharing immutable event and summary allocations avoids copying message bodies.

Bound the RAM buffer by bytes, including entry overhead when choosing the limit. Store large payloads and overflow in the saved transcript or a disk spool. Keep the resident deque bounded even when the backlog spills, and preserve sequence order across disk and RAM. If restart recovery is enabled, checkpoint the summary and bookmark together to SQLite in the background. Normal snapshot reads stay in RAM.

## 3. Event Flow and Consolidation

### Ingest and summarize

Assign each event an increasing sequence number within its chat. This example uses excerpts from the design conversation and illustrative sequence numbers. Pluto records the original content.

```json
[
  {
    "seq": 41,
    "type": "message",
    "role": "user",
    "content": "My idea is the size of the short-term memory should be the context length or context window of a small language model."
  },
  {
    "seq": 42,
    "type": "message",
    "role": "user",
    "content": "For now, I am thinking of putting this into the memory like the summarized version of the short memory directly in the RAM."
  }
]
```

The worker summarizes the previous snapshot and the next contiguous batch. Publish the new summary and `through_seq` together, then retire its covered raw events from the pending buffer. On failure, keep the previous snapshot and leave the batch pending. The foreground can keep handling turns while the worker runs.

### Token budget and overflow

Use the small model's **configured** context window and tokenizer. These percentages are initial tuning values.

| Allocation | Share | At 4,096 tokens |
| --- | ---: | ---: |
| Previous summary plus fresh events | 30% | ~1,229 |
| Maximum generated output | 40% | ~1,638 |
| Temporary input reserve | 20% | ~819 |
| Instructions and message framing | 10% | ~410 |

Target a stored summary around **15%** of the context window to leave room for fresh events in the next update. Validate the fully rendered input and reserved generation against the actual window before inference.

1. **At roughly 25%** of the window in summary plus pending input, request background LTM consolidation of a completed STM snapshot. Keep processing new events. Coalesce repeated requests while a job is pending.
2. **Above the 30% normal input limit**, borrow from the 20% reserve when consolidation is delayed. Record `consolidation_delayed` when first entering this state.
3. **At the expanded limit**, process smaller contiguous batches and spill excess raw events to disk. An oversized event can be processed in bounded chunks or represented by a bounded excerpt with a reference to the original. Advance the STM bookmark past that event only after its chosen representation has been incorporated. Preserve the current user message in the foreground and surface a warning if pending context cannot fit its prompt budget.

### Deferred design note on long-term consolidation

The long-term memory architecture is open. The flow below records an idea for later review. The event queue, consolidation policy, and storage schema are proposals.

Each incoming event is available to both consumers. The STM queue feeds the rolling summary. The LTM queue retains ordered references to the original conversation events so consolidation can recover facts the summary dropped. Both queues can reference the same durable event records.

When consolidation starts, capture a completed STM snapshot and read the original events after the last LTM bookmark through that snapshot's bookmark. Use the summary to orient the pass and the original events to verify scope, corrections, and durable facts, including details absent from the summary. If a batch is too large, process a smaller contiguous range and advance only through the events processed by the successful commit. Events beyond that range stay pending.

Publishing STM can retire events from its own pending buffer. Preserve the underlying event records until LTM has committed through them or they remain recoverable from the saved transcript. A bookmark records processing progress. Fact retention still needs to be measured against the original conversation.

### Bookmarks

- **STM `through_seq`** advances when the summary is published in RAM.
- **LTM `through_seq`** advances when the consolidation results commit durably. A failed consolidation leaves its previous bookmark in place.
- **Raw head** is the latest sequence captured for a turn.

STM can advance while LTM is pending. When an LTM batch commits, later STM updates can remove redundant durable details while retaining active decisions and unresolved work. The LTM bookmark records consolidation progress. A rolling summary may still contain relevant details whose sources precede that bookmark.

## 4. Foreground Context Assembly

Target **1% of the main model's effective context window** for the rendered STM section, with a provisional hard cap of **2%**. For a 32,768-token window that is roughly 328 tokens at target and a 655-token cap. Count the rendered section, including its framing, with the main model's tokenizer. The actual allowance can be lower when the turn needs space for instructions, the current user message, and the reply.

This budget applies to STM injected into the main model. The background summarizer uses its own token budget from the previous section. If a stored snapshot exceeds the foreground allowance, render a compact view that prioritizes the active goal, current decisions and corrections, and unresolved work. Keep the original snapshot and its bookmark available for the next background update.

If the committed STM snapshot covers events 1–40 and the worker is processing 41–45 when event 46 arrives, the foreground uses the summary through 40 plus the available raw suffix through 46. After publication through 45, the raw suffix starts at 46.

Render the memory sections from typed values as a compact JSON object. Serialize the object once and keep the current user message in its native model API role. For example, with event 43 arriving as the current user message, the memory payload could be:

```json
{
  "long_term_memory": [],
  "short_term_memory": {
    "through_seq": 41,
    "summary": "Pluto is designing a rolling short-term summary maintained by a small background model."
  },
  "active_buffer": [
    {
      "seq": 42,
      "role": "user",
      "content": "For now, I am thinking of putting this into the memory like the summarized version of the short memory directly in the RAM."
    }
  ]
}
```

Retrieve relevant durable facts, use the short-term summary for task continuity, and include events after its bookmark subject to the foreground prompt budget. Keep system and repository instructions in their normal roles. The STM bookmark prevents replaying the covered raw prefix. Relevant facts may also appear in the summary, so deduplicate where practical and give current user corrections precedence.

## 5. SQLite Blueprint

SQLite remains a candidate for durable facts and an optional background checkpoint for STM. Use a single row for the summary and its replay bookmark, and persist the LTM bookmark in the same transaction as the facts and lessons produced by consolidation. On restart, replay available transcript or spool events after the checkpoint sequence.

```sql
CREATE TABLE IF NOT EXISTS stm_checkpoints (
    session_id TEXT PRIMARY KEY,
    through_seq INTEGER NOT NULL,
    summary TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS ltm_progress (
    session_id TEXT PRIMARY KEY,
    through_seq INTEGER NOT NULL
);

-- 3. Semantic Facts with Supersession Table
CREATE TABLE IF NOT EXISTS semantic_facts (
    fact_id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    subject TEXT NOT NULL,
    predicate TEXT NOT NULL,
    object TEXT NOT NULL,
    confidence REAL DEFAULT 1.0,
    source_seq INTEGER NOT NULL,
    valid_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    invalid_at TIMESTAMP NULL -- Populated when fact is superseded
);

-- 4. Episodic Tool Traces & Failure Lessons
CREATE TABLE IF NOT EXISTS episodic_lessons (
    lesson_id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    trigger_condition TEXT NOT NULL,
    lesson_learned TEXT NOT NULL,
    source_seq INTEGER NOT NULL,
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
);
```

## 6. Short-Term Model and Evaluation

Pluto's [checked-in VM defaults](../pluto/vm/lima.yaml) are ARM64, two vCPUs, and 512 MiB RAM. Use **Liquid AI LFM2.5-350M QAD Q4_0** as the initial short-term summarizer. Start with one shared CPU-only `llama.cpp` worker, one inference thread, and a 4,096-token context. The worker's inference task is text summarization. Model file sizes exclude the context cache, inference runtime, and Pluto itself.

| Candidate | GGUF weight file | Role |
| --- | ---: | --- |
| [Liquid AI LFM2.5-230M QAD Q4_0](https://huggingface.co/LiquidAI/LFM2.5-230M-GGUF/tree/main) | 149 MB | Smaller benchmark baseline |
| [Liquid AI LFM2.5-350M QAD Q4_0](https://huggingface.co/LiquidAI/LFM2.5-350M-GGUF/tree/main) | 219 MB | Selected short-term summarizer |

In the [CPU replay](../experiments/pluto-memory/README.md#results), the 350M model completed four updates at the baseline VM resources. It kept the scoped database correction but repeated its summary on the last two updates and missed new decisions. Treat this as a quality baseline from one synthetic conversation.

Evaluate the selected model on additional conversations with corrections, scope changes, completed work, and unresolved tasks. If prompt and input-format changes leave recurring failures, fine-tune the 350M model on short-term memory updates using previous summaries, new event batches, and expected updated summaries. Evaluate on held-out conversations and recheck the quantized model's quality and resource usage in the VM.

Pause the STM worker across an incoming turn and inspect the foreground prompt before and after the STM bookmark advances. Then pause LTM consolidation long enough to exercise reserve usage and disk spill. Verify the newest user message remains available and neither bookmark advances ahead of its corresponding output.
