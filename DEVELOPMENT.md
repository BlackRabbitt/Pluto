# Develop Pluto

## Start a task

1. Check `git status --short` and the existing diff for files you will touch.
2. Start at the named file or symbol, or use the code map. Read the relevant line-numbered range and follow dependencies as needed.
3. Run the focused check. Use the full Rust checks for code changes and the VM smoke test for provisioning, transport, or guest persistence changes.

## Code map

| Task | Entry point | Focused check |
| --- | --- | --- |
| Chat prompt, clock, tool loop, and approvals | [agent.rs](pluto/src/agent.rs) · `chat` | `global_auto_approval_runs_and_tracks` |
| Provider URLs, catalog, and thinking | [providers/mod.rs](pluto/src/providers/mod.rs) · `Connection` | `provider_metadata_controls_chat_reasoning` |
| Model settings and fallback | [tools.rs](pluto/src/tools.rs) · `ModelSettings`, [model_fallback.rs](pluto/src/model_fallback.rs) · `FallbackSettings::pick` | `rate_limit_fallback_matches_metadata_and_reuses_tool_results` |
| Configuration, skills, and local processes | [tools.rs](pluto/src/tools.rs) · `Config::load_from`, `ToolSet::call`, `run_process` | `pluto_loads_and_runs_the_test_notes_skill` |
| MCP discovery and tool schemas | [tools.rs](pluto/src/tools.rs) · `Mcp::discover`, `ToolSet::definitions`, `find_tools` | `find_tools_exposes_fixture_schemas_on_demand` |
| Chat persistence and archives | [history.rs](pluto/src/history.rs) · `ChatStore` | `saves_reopens_and_updates_separate_chats` |
| VM lifecycle and provisioning | [VM CLI](pluto/vm/vm), [setup-vm.sh](pluto/vm/setup-vm.sh), [lima.yaml](pluto/vm/lima.yaml) | [VM smoke test](docs/deployment.md#verify) |
| Socket protocol and VM settings | [api.rs](pluto/src/api.rs) · `Request`, `Response`, [vm.rs](pluto/src/vm.rs) · `Service::session` | [VM smoke test](docs/deployment.md#verify) |
| Background runs and schedules | [vm_jobs.rs](pluto/src/vm_jobs.rs), [vm_schedules.rs](pluto/src/vm_schedules.rs) | `vm_jobs`, `vm_schedules`, and the [VM smoke test](docs/deployment.md#verify) |
| STM and persistent LTM | [vm_memory.rs](pluto/src/vm_memory.rs), [vm_ltm.rs](pluto/src/vm_ltm.rs) | `vm_memory` and `vm_ltm` |
| Diagnostics | [diagnostics.rs](pluto/src/diagnostics.rs) · `Trace::record` | `background_writer_records_events` |
| Operating docs and API examples | [deployment.md](docs/deployment.md), [api.md](docs/api.md) | Match commands to the CLI and request examples to the Rust types |

## Compatibility

- Keep older TOML and saved chat JSON readable. VM settings saves preserve unrelated fields and reject stale edits. The host CLI's `configure` command replaces the full settings file.
- Switch fallback models within the turn so prior tool results, approvals, and tool counts carry forward.
- Keep chat IDs stable through archive and restore. Keep credentials out of diagnostics and exclude model payload events from exports by default.
- Keep API variants compatible with existing clients and preserve VM disk state across updates. See the [execution boundaries](docs/architecture.md#sandbox).

## Verify a change

Use Rust 1.100.0. Run commands from the repository root. Add the test name after `--manifest-path pluto/Cargo.toml` to run a focused check. Model and MCP integration tests use Python 3 and ephemeral loopback ports.

```sh
cargo fmt --manifest-path pluto/Cargo.toml --check
cargo build --locked --manifest-path pluto/Cargo.toml
cargo test --locked --quiet --manifest-path pluto/Cargo.toml
sh -n pluto/vm/vm
```

[Provision and smoke-test a disposable VM](docs/deployment.md#verify).
