# Pluto VM architecture

This diagram follows Pluto Desktop requests from the Mac host into the Alpine VM. It shows the accounts that manage the VM, run the Pluto service, and execute local tools. **Diagram revision 3** includes the VM clock and one-time and recurring schedules alongside live chat, background jobs, and the proposed Planner and Reviewer calls.

## System diagram

```mermaid
flowchart TB
    subgraph Host["Mac host"]
        Desktop["Pluto Desktop<br/>Chat, jobs, schedules, and VM clock"]
    end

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
            Worker["Autopilot worker"]
            Planner["Planner skill<br/>Plan or replan call"]
            Reviewer["Reviewer skill<br/>Review call"]
            Agent["Shared model and tool loop"]

            Socket -->|"Send"| Chat
            Chat <-->|"Live turn"| Agent
            Socket -->|"Submit or query run"| Store
            Store <-->|"Claim job and save checkpoints"| Worker
            Worker <-->|"Goal or blocker / plan"| Planner
            Worker <-->|"Evidence / review decision"| Reviewer
            Worker <-->|"Step or revision / execution results"| Agent
        end

        subgraph Tool["pluto-tool · local tool profile"]
            Local["Terminal commands and stdio MCP servers"]
            Workspace[("Guest workspace")]
            Local --> Workspace
        end

        OpenRC -->|"Runs service as pluto-api"| Socket
        Socket -->|"Save schedule via scoped crontab command"| Crontab
        Cron -->|"Submits a due goal as pluto-api"| Socket
        Agent -->|"Scoped sudo launches local tools"| Local
    end

    Desktop <-->|"Lima SSH"| Socket
```

## Execution and account boundaries

- **Mac host.** Desktop sends requests over Lima SSH and streams regular chat replies. For background jobs, it gets a run ID and can reconnect to check the result. [VM transport](../pluto-desktop/src/desktop/vm_client.rs#L1419)
- **Alpine root.** OpenRC manages Pluto and BusyBox cron. The service installs Desktop schedules through scoped access to the `pluto-api` crontab. Cron fires the scheduled submissions as `pluto-api`. [Service definition](../pluto/vm/pluto.init#L4) · [VM provisioning](../pluto/vm/setup-vm.sh#L10)
- **`pluto-api`.** The Pluto service handles live chat turns, owns the VM job store, and runs background workers. In the Autopilot design, a worker loads the Planner and Reviewer skills in their respective calls, sends those requests to the configured model endpoint, and passes the plan or review decision to the next step. [Background workers](../pluto/src/vm.rs#L214) · [Planner and Reviewer design](../research/AUTONOMOUS_RESEARCH.md#planner-and-reviewer)
- **`pluto-tool`.** The service uses scoped sudo rules to launch terminal commands and local stdio MCP servers as the tool account. Those processes work in the guest workspace. [Tool account and sudo rules](../pluto/vm/setup-vm.sh#L5)

[Implemented foundation](../research/AUTONOMOUS_RESEARCH.md#implemented-alpine-foundation) · [Operations guide](../pluto/vm/README.md#background-jobs)

## Diagram revisions

When the diagram’s components, connections, or implementation status change, increment its revision and add a row below. Keep the research copy in sync. Git retains the previous diagram for each committed revision.

| Revision | Date | Changes |
| --- | --- | --- |
| 3 | 2026-11-28 | Added the VM local clock and one-time schedules. The VM removes a one-time trigger after it queues the run. |
| 2 | 2026-11-28 | Added Desktop-managed schedules and the VM service’s scoped crontab update path. |
| 1 | 2026-11-28 | Recorded the layered VM architecture, live chat and background job paths, and placement of the planned Autopilot calls. |
