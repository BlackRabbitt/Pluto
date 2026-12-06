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
