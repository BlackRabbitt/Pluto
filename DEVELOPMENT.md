# Develop Pluto

## Start a task

1. Check `git status --short` and the existing diff for files you will touch.
2. Start at the named file or symbol, or use the code map. Read the relevant line-numbered range and follow dependencies as needed.
3. Run the focused check. Use the full Rust checks for code changes and the VM smoke test for provisioning, transport, or guest persistence changes.

## Code map

| Task | Entry point | Focused check |
| --- | --- | --- |
| Chat prompt, clock, and tool loop | [agent.rs](src/agent.rs) · `chat` | `global_auto_approval_runs_and_tracks` |
| Saved tool approvals and request rules | [approvals.rs](src/tools/approvals.rs) · `ToolSet::approval` | `remembered_cli_approvals_match_only_the_saved_scope` |
| Provider URLs, catalog, and thinking | [providers/mod.rs](src/providers/mod.rs) · `Connection` | `provider_metadata_controls_chat_reasoning` |
| Model settings and migrations | [config.rs](src/tools/config.rs) · `Config::load_from` | `model_settings_migrate_legacy_profiles` |
| Model fallback selection | [model_fallback.rs](src/model_fallback.rs) · `FallbackSettings::pick` | `rate_limit_fallback_matches_metadata_and_reuses_tool_results` |
| Skill registration | [config.rs](src/tools/config.rs) · `Config::inspect_skill` | `skill_header_accepts_yaml_aliases_and_folded_descriptions` |
| Tool dispatch and schemas | [tools/mod.rs](src/tools/mod.rs) · `ToolSet::call`, `ToolSet::definitions` | `pluto_loads_and_runs_the_test_notes_skill` |
| MCP connections and discovery | [mcp.rs](src/tools/mcp.rs) · `Mcp::discover` | `chat_loads_skill_runs_cli_and_calls_both_mcp_transports` |
| Skill and MCP search ranking | [search.rs](src/tools/search.rs) · `SearchStatistics::score` | `bm25_rewards_rare_terms_and_normalizes_document_length` |
| Chat persistence and archives | [history.rs](src/history.rs) · `ChatStore` | `saves_reopens_and_updates_separate_chats` |
| VM lifecycle and provisioning | [VM CLI](vm/plutovm), [setup-vm.sh](vm/setup-vm.sh), [lima.yaml](vm/lima.yaml) | [VM smoke test](docs/deployment.md#verify) |
| Socket protocol and VM settings | [api.rs](src/api.rs) · `Request`, `Response`, [service.rs](src/service.rs) · `Service::session` | [VM smoke test](docs/deployment.md#verify) |
| Background runs and schedules | [jobs.rs](src/jobs.rs), [schedules.rs](src/schedules.rs) | `jobs::tests`, `schedules::tests`, and the [VM smoke test](docs/deployment.md#verify) |
| STM and persistent LTM | [short_term.rs](src/memory/short_term.rs), [long_term.rs](src/memory/long_term.rs) | `short_term::tests` and `memory::long_term` |
| Memory model startup and inference | [runtime.rs](src/memory/runtime.rs) · `ensure_runtime`, [inference.rs](src/memory/inference.rs) · `InferenceCoordinator` | [VM smoke test](docs/deployment.md#verify) |
| Terminal command execution | [terminal.rs](src/tools/terminal.rs) · `run_process` | `pluto_loads_and_runs_the_test_notes_skill` |
| Guest tool subprocesses and cancellation | [tool_process.rs](src/tool_process.rs) · `run` | [VM smoke test](docs/deployment.md#verify) |
| Pluto Web and guest metrics | [web_http.rs](src/service/web_http.rs), [embedded UI](src/web/) | `web_http::tests` and the [browser smoke check](#pluto-web-browser-smoke-check) |
| Memory Explorer HTTP routes | [memory_http.rs](src/service/memory_http.rs) · `handle_memory_explorer_request` | `memory_logs_read_rotated_entries_and_restrict_the_http_endpoint` |
| Memory Explorer browser UI | [explorer.html](src/memory/ui/explorer.html), [logs.html](src/memory/ui/logs.html) | [Open Memory Explorer](docs/deployment.md#memory-explorer) |
| Diagnostics | [diagnostics.rs](src/diagnostics.rs) · `Trace::record` | `background_writer_records_events` |
| Operating docs and API examples | [deployment.md](docs/deployment.md), [api.md](docs/api.md) | Match commands to the CLI and request examples to the Rust types |

## Compatibility

- Keep older TOML and saved chat JSON readable. VM settings saves preserve unrelated fields and reject stale edits. The host CLI's `configure` command replaces the full settings file.
- Switch fallback models within the turn so prior tool results, approvals, and tool counts carry forward.
- Keep chat IDs stable through archive and restore. Keep credentials out of diagnostics and exclude model payload events from exports by default.
- Keep API variants compatible with existing clients and preserve VM disk state across updates. See the [execution boundaries](docs/architecture.md#sandbox).

## Verify a change

Use Rust 1.100.0. Run commands from the repository root. Pass a test name to `cargo test --locked` to run a focused check. Model and MCP integration tests use Python 3 and ephemeral loopback ports.

```sh
cargo fmt --check
cargo build --locked
cargo test --locked --quiet
sh -n install.sh
sh -n vm/plutovm
```

[Provision and smoke-test a disposable VM](docs/deployment.md#verify).

### Pluto Web browser smoke check

On a disposable Linux host with Python 3, Node, Chromium and Playwright installed, run the web UI against the compiled guest service and a scripted model/MCP server:

```sh
cargo build --locked
npm install --prefix /tmp/pluto-browser playwright-core
PLUTO_PLAYWRIGHT=/tmp/pluto-browser/node_modules/playwright-core \
  PLUTO_CHROMIUM=/usr/bin/chromium node tests/web_browser.cjs
node tests/web_markdown.cjs
node tests/web_chat_activity.cjs
node --test tests/web_chat_context.cjs
```

On CI that cannot open Unix sockets, run the same browser suite against the production router and service over a test-only loopback listener:

```sh
PLUTO_PLAYWRIGHT=/tmp/pluto-browser/node_modules/playwright-core \
  PLUTO_CHROMIUM=/usr/bin/chromium \
  cargo test --locked --bin pluto chromium_runs_desktop_and_phone_against_service
```

This checks local HTTP/WebSocket behavior and desktop/mobile Chromium layouts. It does not configure Tailscale, need model credentials, or write your crontab. Set `PLUTO_WEB_SCREENSHOT_DIR` to capture desktop, phone, and phone Settings screenshots from the test fixture. Use an Apple Silicon Mac with Lima to verify the real SSH forward, cron dispatch, and a private Tailscale URL from a physical phone.

### Verified memory restart checks

With the local memory model healthy on port 18092, run the retention, deadline
and task limit fixtures against saved chats, the LTM worker, and the real
recall tool. Each phase runs in a fresh process against the same SQLite store.

```sh
cargo test --locked --test verified_retention_restart survives_restarts -- --ignored --nocapture
```

The daily page deadline fixture covers an explicit 07:30 CET assertion, an
08:00 CET update, linked quotes for both versions, and a mismatched old value
that must not override the current fact. The verified path only handles
unambiguous statements about the daily page deadline with an explicit UTC,
CET, or CEST time. It does not change schedules or backfill processed chats.

The task limit fixture corrects words to characters, reopens the store, and
checks that a separate conversation about hashtags keeps a separate history.
Run `cargo test --locked --lib correctness_tests` for offline evidence, scope,
migration and false-recall checks.

Database version 10 records excluded fact IDs and reasons in `ltm_quarantine`.
The original facts, links and archive remain available for inspection. The
read view excludes those facts and dependent summaries. Migration removes
failed tool results from the extraction retry queue and reconstructs narrowly
recognized output limits from already processed user messages. It leaves both
bookmarks intact. When assessing an upgrade, compare current facts and archive
matches separately. A source excerpt alone does not establish a current fact.

### Failed extraction recovery

The opt-in test runs a scripted localhost model through the real LTM worker,
SQLite store, Memory Explorer API, and recall tool. Stop any running memory
model on port 18092 first.

```sh
cargo test --locked --bin pluto ltm_failures_surface_and_replay_through_memory_explorer -- --ignored --nocapture
```

Set `PLUTO_PLAYWRIGHT` and `PLUTO_CHROMIUM` as in the browser smoke check to drive
the recovery card from a mobile-sized Chromium session as part of this test.

Assistant messages remain searchable as attributed source records. Durable
recall excludes claims whose primary source or supporting evidence came from
the assistant. The upgrade does not delete the archive or rewrite prior rows.

### V1: one chat route for memory answers

All interactive turns use the configured chat model, including exact questions
about verified settings. With LTM enabled, high-precision deadline and project
retention lookups supply a small JSON record with the value, current/previous
status, and source reference. The original source message remains available via
the recall tool rather than being automatically sent with the verified value.
Missing, pending, and unavailable lookups carry a status without a guessed
value. Other memory questions use the same chat route and the general
`recall_memory` tool. Disabling LTM disables both forms of lookup.

Run the service check with the same local memory-model server used for the
restart checks above:

```sh
cargo test --locked --bin pluto verified_memory_uses_the_main_model_in_chat -- --ignored --nocapture
```

The check seeds genuine verified rows and uses a loopback chat model fixture to
inspect the model request and distinguish model-authored replies from a service
shortcut. It also checks paraphrased questions, pending updates, and disabled
memory. The fixture verifies routing and payloads, not the quality of arbitrary
model responses. Test the chosen main model in a disposable Pluto VM before
releasing it to other users.

### Recall the memory clock from inside out

Start a normal `recall_memory` query with a focused subject phrase. The tool
tries compact, attributed inner links before individual facts. The first
reply contains short briefs, not archive excerpts, and returns both
`parent_references` and `source_references`. Only sufficiently focused
matches are eligible; a weak match falls back to first-layer facts or raw
archive search.

Pass an exact `recall_reference` or `parent_references` entry as the next
call's `reference` to open that precise stored fact version. Pass a
`source_references` entry to open the original attributed message or tool
record directly. The `fact:<id>:<source_ref>` handle binds the fact to its
source instead of resolving whichever version happens to be current. An
explicit `include_sources: true` still supports a broad archive lookup.

Opening a link is read-only. Source timestamps, archive order, and the
existing extraction/consolidation loop are unchanged. Depth controls which
search results are considered first; it is not confidence or proof of a
current outcome. Test the tool path and deeper provenance traversal with:

```sh
cargo test --locked --lib day_ten_connection_preserves_both_memories_and_exact_quotes
cargo test --locked --lib tv_depth_two_keeps_three_archive_pointers_after_reopen
```

### Full memory clock: write, links, and Explorer

The outer archive remains ordered by source chronology. The Explorer's inner
rings are grouped by subject, not by time; moving a displayed marker never
changes its source ID. The clock reads the archive a page at a time; timestamp
ties use the stable archive order, and undated sources are shown separately.

Before model extraction, LTM collects earlier nearby user messages, focused
older archive matches, and original citations reached through related verified
facts. This bounded evidence search does not create facts. The active message
still has to support the new claim, and the same model input limit applies.
Related archive text cannot turn an intent into a purchase. Unambiguous
verified settings retain their existing exact version history rather than
acquiring speculative abstractions.

The inner worker can add a bounded, source-backed brief as new related facts
arrive. The Explorer and the chat recall tool follow parent links outward to
the literal messages; they do not depend on visual position. To check a catch-up
write and recall through the full worker, start the usual local memory model and run:

```sh
cargo test --locked --test memory_clock_ingestion -- --ignored --nocapture
```

This is a functional regression test, not a LongMemEval-S accuracy claim.
