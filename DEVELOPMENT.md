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

With the local memory model healthy on port 18092, run both the retention and
daily page deadline fixtures against saved chats, the LTM worker, and the real
recall tool. Each phase runs in a fresh process against the same SQLite store.

```sh
cargo test --locked --test verified_retention_restart survives_restarts -- --ignored --nocapture
```

The daily page deadline fixture covers an explicit 07:30 CET assertion, an
08:00 CET update, linked quotes for both versions, and a mismatched old value
that must not override the current fact. The verified path only handles
unambiguous statements about the daily page deadline with an explicit UTC,
CET, or CEST time. It does not change schedules or backfill processed chats.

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

### Direct answers for verified settings

With LTM enabled, a normal chat turn can answer unambiguous questions such as
`What's the current daily page deadline?` or
`What was Project Fern nightly snapshot retention before?` without a chat
model. This is a closed route for the verified deadline and named project
retention slots. It reads the stored current value or the actual superseded
predecessor, checks the exact user source, and includes the source reference.
It does not treat an archived quote, a model-generated claim, or a withdrawn
setting as a current fact. If it sees a newer exact statement in the same chat
that has not yet been indexed, it reports that the lookup is pending.

Run the service check with the same local memory-model server used for the
restart checks above:

```sh
cargo test --locked --bin pluto verified_direct_answers_use_the_chat_service_without_a_chat_model -- --ignored --nocapture
```

The check uses the production chat request and response path with an in-process
transport, seeds real verified writes, and leaves the chat model unconfigured
to prove no model is required to answer. Ordinary questions and explicit tool
or skill selections stay on the normal chat path.
