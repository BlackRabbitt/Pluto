# Conversation memory and tool discovery in Pluto

Working research notes · Updated December 8, 2026

[Memory harness architecture](../docs/architecture.md#memory-harness) · [Tool discovery research and pilot](TOOL_DISCOVERY.md) · [Development guide](../DEVELOPMENT.md#code-map)

## Research question

Can Pluto use compact records of past work to resolve follow-ups, choose tools and skills sooner, and avoid redoing work inside a single request? The two decisions to measure are whether Pluto recalls the right earlier episode and whether the model acts correctly on the current request.

The early repeat-sleep experiment combined a previous-turn record with explicit “once” wording and succeeded in one run. The later STM tests exercised a different question: can a shared rolling summary carry a corrected instruction into a later turn? The live checks confirmed prompt injection and independent progress across chats. They also showed that the builder can publish a stale fact after successfully processing a correction.

## What Pluto implements today

| Layer | Current behavior |
| --- | --- |
| Live turn | Pluto starts with system instructions and chat history. Each model tool request and its result stay in the model's message list for the running turn. Results are linked by call ID and individually bounded. A final text reply ends the turn. [Agent loop](../pluto/src/agent.rs) |
| Saved chat | The chat stores a title, message text, and timestamps. The next turn can see earlier user and assistant text or the raw suffix after its STM bookmark, plus up to 4 KiB of compact tool records from the immediately preceding user turn. Records carry call IDs, arguments, execution status, results, and purpose when supplied. [Chat history](../pluto/src/history.rs) |
| Shared VM STM | An optional Rust worker reads saved events and asks guest-local LFM2.5-350M to propose a summary. Rust publishes one RAM summary per VM with an inclusive bookmark for each chat. A new chat can use the shared summary with bookmark zero. [Memory worker](../pluto/src/vm_memory.rs) |
| Prompt injection | The foreground reads the published snapshot. It uses up to 1,000 tokens of rendered STM, measured by the STM tokenizer, and the active chat's raw suffix. The main model receives read-only historical context. The background worker owns publication. [Architecture](../docs/architecture.md#memory-harness) |
| Tool and skill discovery | `find_tools` searches the current MCP catalog by exact name and BM25. The selected schema becomes available on the following model request. `find_skills` searches registered skills, and `load_skill` supplies the instructions. Selection in the picker can preload a skill or expose a tool. [Discovery research](TOOL_DISCOVERY.md#what-pluto-does-today) |
| Model transport | llama.cpp, Ollama, and OpenAI-compatible integrations share the Chat Completions request builder. Pluto controls which messages and tool schemas go into the request. The live function-call exchange uses the provider's assistant call and linked tool result. [Request builder](../pluto/src/providers/mod.rs) |
| Observability | The agent records message roles, active and repeated user-message positions, tool result references, model decisions, normalized duplicate matches, and terminal exit information. A background writer appends JSONL and rotates at 10 MB. VM Desktop Diagnostics links events to chat messages, reads the current log, offers export when a previous log exists, and supports toggling request and response payload capture. Its memory view shows runtime status, published bookmarks, and whether a turn used STM. [Agent events](../pluto/src/agent.rs) · [Writer](../pluto/src/diagnostics.rs) · [Desktop view](../pluto-desktop/src/desktop/vm_diagnostics.rs) |

The duplicate signal is diagnostic. A matching argument history says a call was repeated. Whether repetition was warranted depends on what the current execution still needs.

## Case studies and experiments

The counts below refer to executed terminal calls unless noted. Chat IDs and, where useful, process and trace turn numbers identify the evidence. Wall times include model and tool time.

| Date | Chat | Observation |
| --- | --- | --- |
| Dec 5 | `1796492562934738542-7902-0` | First one-minute request had a quick terminal call and one minute-long call. The identical follow-up had four minute-long calls and took about 4m 18s. Three had the same argument fingerprint. This trace preceded exit-code and payload capture. |
| Dec 5 | `1796493932712859017-8522-2` | A fresh chat made one minute-long call, then replied. Its later follow-up made four minute-long calls. The earlier conclusion that a fresh chat helped described the first turn only. |
| Dec 5 | `1796510026600180421-10317-0` | The first request ran once. The repeated prompt ran five successful `sleep 60` calls in about 5m 10s. Captured requests confirmed the model received success before asking again. The fifth call reordered JSON keys and still matched the first after normalization. |
| Dec 7 | `1796647309943961599-25341-0` | With the explicit completion message added to silent terminal results, the first two-second request ran once. The plain repeated request ran twice. The capture showed that the model received the completion message and exit code before repeating. The workspace patch was reverted afterward. |
| Dec 7 | `1796647579120296758-25341-5` | On the same VM process, `fusion` ran once on the plain first request and once on the follow-up with the memory record and “once.” Trace turns 3 and 4 had one terminal call and two model requests each. The terminal durations were 2.030 s and 2.063 s. The completion-message build was still active for both turns. |

### Successful manual memory prompt

The first user message was `run terminal sleep for 2 sec`. After the first sleep completed, the second user message was:

```text
memory_directory = {
  "previous_turn": {
    "tool": "terminal",
    "command": "sleep 2",
    "status": "completed",
    "exit_code": 0
  }
}

This record describes the previous turn.
Current request: run terminal sleep for 2 sec, once.
```

This is evidence that the combined context can work. It changes the structure, sentence wording, and explicit count, and removes the exact duplicate user-message text. Model variation is another possible explanation. The experiment leaves the relative contribution of each change open.

### Shared STM evaluation

| Check | Observation | Interpretation |
| --- | --- | --- |
| CPU replay in Lima | The 350M model completed four rolling updates on two vCPUs and 512 MiB configured RAM. Median update was 1.323 s and peak guest memory used was 377 MiB. It kept the scoped database correction, then repeated its summary and missed later decisions. | This was one paced synthetic conversation. It measured guest resources and update time. Production foreground latency and backlog under sustained load remain open. |
| Rust cross-chat smoke test | With the real summarizer and a fixture main-model endpoint, a new chat received a PostgreSQL decision from another chat before publishing its own update. Later publications advanced only the originating bookmark. | Shared context delivery and per-source progress worked in the fixture. The test inspected the prompt rather than grading a main model's answer. |
| Correction replay and live follow-up | A replay preserved a 10-second standing instruction when the assistant restated the full rule. In a separate live chat, the assistant reported a completed 10-second action and the builder retained the earlier 10-minute value through the correction's bookmark. | The harder fixture requires preserving both the trigger and the corrected value even when an assistant reply only describes an action. A bookmark shows processing progress. Evaluate content retention independently. |
| Live fixed-budget check | With the main context limit unset, the captured prompts included STM sections measured at 57 and 33 local tokens. After the correction, the builder published a stale summary measured at 32 tokens. | The fixed allowance enabled injection. This failure occurred well within the budget. |

[CPU replay results](../experiments/pluto-memory/README.md#results) · [Runtime diagnostics](../pluto/vm/README.md#memory-diagnostics)

## Tool-run memory and proposed extensions

### Record the outcome and the evidence

Pluto keeps current tool results available to the model during the turn. Future compaction of long turns should preserve the facts needed for subsequent work. For a sequence of status polls, preserve meaningful transitions, the latest state, the run ID, and any blocker. Keep the latest live exchanges in the provider's native format.

After the turn, Pluto saves a compact, ordered array of tool calls keyed by user message in the chat. Each call records what it did, optional purpose, arguments, and the outcome. Goal summaries, evidence references, and a topic index are proposed extensions. An execution can return successfully while reporting a failed job.

```json
{
  "turn_id": "example-turn",
  "topics": ["Terminal commands", "Repeated-request experiments"],
  "goal": "Run a two-second sleep once",
  "outcome": "completed",
  "tools": [
    {
      "call_id": "call_1",
      "tool": "terminal",
      "action": "Run a two-second sleep",
      "args": {"command": "sleep", "args": ["2"]},
      "result": {"exit_code": 0, "elapsed_ms": 2030}
    }
  ]
}
```

This illustrative record uses the first sleep's measured duration. It includes proposed goal and topic metadata alongside the implemented tool fields. A new request can reuse the command while getting its own execution and completion state.

### Route on arrival, update in the background

| Point in the turn | Proposed model input or operation |
| --- | --- |
| User message arrives | Search by exact identifiers and semantic similarity. Give a small routing model the message, nearby chat context, and top candidates when the match is ambiguous. Attach zero, one, or several topics. Retrieve related episodes independently, including completed episodes with reusable procedures. |
| First main model request | Include the active user message, relevant historical facts and constraints, and a few past actions whose applicability is clear. Resolve remembered tool and skill identities against today's catalogs. Include only live tool schemas selected within the request budget. |
| After a tool batch | Send the current execution's calls and results in the provider's format. Keep historical state labeled as historical. A new success, observed state, or blocker belongs to this execution. |
| After the reply | The existing worker rolls saved events into shared STM. A future consolidation pass could use the original transcript to verify durable facts and retain evidence references. Durable storage and retention policy remain research questions. |

Start with exact names and identifiers plus similarity search. The same sleep episode can belong to both terminal commands and repeated-request experiments. Try offline clustering when enough episodes accumulate to evaluate suggested links, duplicates, and overlap. Compare its incremental value against the simpler retrieval baseline.

### Use memory to help discover a tool

Tool discovery asks which callable schema fits the action now. Memory supplies which tool helped before, under what conditions, and what its result established. For the built-in terminal, a remembered `sleep 2` call can ground “do that again” in the same command and duration. Terminal is already available in the sleep test, so that case measures execution and argument recall. Use an independent fixture with an on-demand tool catalog to measure discovery itself. Keep exact catalog matching and the existing discovery fallback for unavailable or changed tools. Measure schema lookup quality and discovery latency independently from the network cost of connecting to MCP servers.

## Next experiments

1. **Separate memory from wording.** Repeat the two-turn sleep test in fresh chats. Hold the model, settings, tool protocol, and result format constant. Vary only the second message across plain repeat, explicit current-request label, “once” alone, and a historical execution record with the same current-request wording. Randomize condition order across runs. Record exact prompts, actual execution counts, and the proportion of turns that finish after one sleep.
2. **Measure retrieval and tool selection.** Use a standalone mock catalog with overlapping tool descriptions, known topic links, and expected tool arguments. A fixture can expose synthetic job lookup and status tools with deterministic IDs and state transitions. Compare current BM25 with episode retrieval and BM25 plus a historical tool signal. Measure task success, wrong-topic retrieval, stale arguments, discovery requests, initial schema tokens, and latency to the first model response.
3. **Check intentional repetition.** Include “sleep twice,” status polling that changes state, and a failed command eligible for retry. If prompting remains unreliable for one-shot tasks, evaluate a scoped guard against repeated completed actions and measure incorrect skips.
4. **Score STM corrections after each update.** Include a one-off command, a future rule, an abbreviated correction, and a later use from another chat. Vary whether the assistant restates the rule. Record trigger retention, corrected value and units, stale facts, bookmark progress, and what the main prompt received. Compare against a saved-history baseline before testing fine-tuning.
5. **Record each new result.** Add the build, model, chat and trace IDs, inputs, outcome, and interpretation to the experiment table. Keep private payloads in the diagnostics system and include only the excerpts needed to reproduce a finding here.

## Related research

- **LongMemEval**, ICLR 2025, evaluates conversational recall, updates, temporal reasoning, and abstention. Its session decomposition and fact-enriched indexing motivate indexing shorter task episodes with exact names and IDs. [Paper](https://proceedings.iclr.cc/paper_files/paper/2025/hash/d813d324dbf0598bbdc9c8e79740ed01-Abstract-Conference.html)
- **TraceMem**, 2026 preprint, segments conversation into episodes and uses hierarchical clustering to consolidate related traces. It motivates testing topic consolidation after indexing individual episodes. [Paper](https://arxiv.org/abs/2602.09712)
- **Hybrid Episodic–Procedural Memory**, ICML 2026, links recurring tool transitions with compact descriptions of the circumstances in which they worked. It motivates retrieving procedural steps alongside historical facts. [Paper](https://arxiv.org/abs/2512.07287)
- **Mem2ActBench**, ACL 2026, tests whether a model uses remembered context to select tools and ground their arguments. It informs the tool-use measurements above. [Paper](https://aclanthology.org/2026.acl-long.370/)
