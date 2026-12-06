# Autopilot for goal-driven work in Pluto

[Reviewed baseline `981f2a5`](https://github.com/BlackRabbitt/pluto/commit/981f2a5228f5a8eb64a676327343aa5d04cca730) · [Versioned architecture diagram](../docs/architecture.md) · [VM design](SANDBOXING.md) · [MCP tool discovery](TOOL_DISCOVERY.md)

## Research question

Can Pluto take a goal in chat and carry it through to completion without the user driving each turn? A representative goal is to research a topic, email the findings to the user, then record the completed work in a logbook. Other goals can include writing and running programs, verifying results, and investigating gaps.

Add a **Start Autopilot** action to the chat composer in VM mode. The user supplies the goal once. A planner turns it into steps, the runner executes them with Pluto’s existing model and tool loop, and a reviewer checks milestones that require judgment. The runner can use every tool configured in the VM, including terminal and MCP tools, without per-call prompts.

## Planner and reviewer

Autopilot ships with two general-purpose skills, **Planner** and **Reviewer**, that work across goals. Each is independently replaceable in Autopilot settings. A replacement changes the instructions for that role and uses the same input and output formats. The runner records the selected skill revisions for the run and validates their responses. Planning, execution, and review can use the same configured model.

| Model call | Skill loaded for the call | What the runner passes in | What the runner gets back |
| --- | --- | --- | --- |
| Plan or replan | Planner | Original goal, relevant originating chat history, available capabilities, and completed steps and the blocker when replanning. | Executable steps with stable IDs, dependencies, expected outputs, and completion criteria. |
| Execute | Task skills as needed | Current plan step, relevant prior results, configured tools, and the requested revision if any. | Work products, evidence, tool results, and any blocker. |
| Review | Reviewer | Original goal, current step’s completion criteria, and its work products and evidence. | A decision to accept, request a concrete revision, or replan around an identified blocker. |

Load the Planner skill only for planning or replanning calls and the Reviewer skill only for review calls. The runner assembles each request from the original goal and the validated outputs it needs. It saves the plan, sends the next eligible step to the executor, and sends the resulting evidence to the reviewer at milestones that require judgment. A revision sends the reviewer’s specific follow-up back to the executor for the same step. A replan sends the blocker and completed steps back to the planner and preserves existing receipts and the remaining budget. An acceptance advances the run once the step’s required outputs are saved. Concrete actions advance when the tool confirms their outcome. [Anthropic’s agent architecture patterns](https://www.anthropic.com/research/building-effective-agents)

When launched from chat, a run captures relevant prior messages from that chat at the time of submission. This lets Pluto resolve references such as “compare the options we discussed.” Save the originating chat ID and the captured context with the run. Each model call receives the parts it needs alongside the goal, step, and evidence. The run records its own progress under its run ID and links it to the chat transcript. Later chat messages enter the run when the user explicitly supplies them as clarification. A cron run starts from its saved brief and context. [Existing chat history format](../pluto/src/history.rs#L14)

## A research goal from start to finish

Email and logbook are tools used in this example. The implementation models plan steps, dependencies, outputs, and tool results generically. A goal such as building and testing a program uses the same runner with test results and artifact paths as its evidence.

> Research the options for this project, send me a summary with sources, then add an entry to my logbook with the report link and when the email was sent.

| Step | How Pluto proceeds | What lets the runner advance |
| --- | --- | --- |
| Plan | The planning call loads the Planner skill and returns research and report, email, then logbook. The plan requires a reviewed report before email and a confirmed send before logging. | The runner validates and saves the plan, then passes the research step to the executor. |
| Research and report | The executor returns a draft and sources. The review call loads the Reviewer skill and requests a current primary source for a key cost comparison. The runner passes that specific request to the executor, then sends the revised report and evidence back for review. | The reviewer accepts the revised report and the runner saves its reference. |
| Email | Pluto sends a summary linked to that report through the configured account. | The runner saves the mail tool’s success result and the message ID or send time when available. |
| Logbook | Pluto writes an entry for the same report using the recorded send details. | The runner saves the logbook entry reference and marks the goal complete. |

The runner uses observable results to track completion. If the logbook write fails after the email succeeds, it resumes from the logbook step using the saved receipt. If the mail tool times out with an unknown outcome, it checks the sent folder or uses the provider’s idempotency mechanism when available. If the sender, recipient, or logbook cannot be resolved from the brief and configured defaults, Pluto reports the missing detail and preserves any research it completed.

## Normal chat and Autopilot

Use the same composer and transcript for both. **Send** is the default action for a normal chat turn in VM and Standalone. In VM mode, **Start Autopilot** is an explicit action for the current submission, with the target VM visible before starting. The app routes by the action the user chooses.

| | Normal chat | Autopilot |
| --- | --- | --- |
| Entry point | Send a message through the existing chat path. | Start a run with a goal, budget, and run ID. |
| Who drives the conversation | Pluto runs the current model and tool loop and returns an answer. The user decides whether to take the next turn. | The runner uses the plan and review decisions to drive further turns until the goal completes, the run stops, or it needs missing information. |
| What appears in chat | The existing transcript, tool activity, and approval behavior. | A run card with the checklist, current step, follow-up decisions, results, and a Stop control. If the run needs information, the user can supply it and resume that run. |

Keep the existing send path and add a separate start-run entry point. Both paths call `agent::chat` for model and tool execution. Autopilot resolves its role skills from Autopilot settings. Normal chat uses its existing skill selection. Persist Autopilot’s plan, checkpoints, and status under its run ID. Link that run to the transcript so Desktop can render progress from run state. [Shared chat behavior](../DEVELOPMENT.md#boundaries-to-check-when-changing-behavior)

## What Pluto already does

| Area | Behavior on `main` | Implication for the experiment |
| --- | --- | --- |
| Model loop | Pluto returns tool results to the model until it gets a text answer. It produces a partial answer when the next batch would exceed 128 tool calls. [Agent loop](../pluto/src/agent.rs#L464) | Reuse the loop inside each round. Give the worker a structured outcome so it can distinguish a draft from a tool-limit handoff. |
| Tool approvals and execution | Auto-approval covers terminal and MCP calls. The terminal runs installed guest executables and has a 30-second timeout. Base guest setup installs sudo, certificates, and ZIP utilities. [Approvals](../docs/tools.md#approvals-and-live-activity) · [Terminal runner](../pluto/src/tools.rs#L1255) · [Guest setup](../pluto/vm/setup-vm.sh#L4) | Apply the existing approval setting to the job’s runtime config. Provision the experiment’s toolchain and allow a longer command timeout within the run deadline. |
| MCP discovery | Small catalogs expose schemas up front. For larger catalogs, BM25 returns one candidate per lookup and exposes its schema on the next model request. [Catalog exposure](../pluto/src/tools.rs#L993) · [Ranking](../pluto/src/tools.rs#L1074) | Keep search and add a paginated catalog of names and summaries. Use the configured server and tool name as the stable identity when selecting a schema. |
| Run lifetime | The VM saves the prompt, runs a turn against the client connection with a 15-minute timeout, then saves the returned answer. After fallback handling, some model errors can still trigger a client retry prompt. [VM turn lifecycle](../pluto/src/vm.rs#L585) · [Retry event](../pluto/src/vm.rs#L710) | Move run ownership into the service, persist intermediate work, and handle retryable model errors without a client. |

## Alpine capabilities on the Pluto VM

The VM template targets Alpine 3.24 on aarch64. A read-only inventory of the running guest on November 28, 2026 found Alpine 3.24.4 and kernel `6.18.60-0-virt`. The table distinguishes what that guest exposed from what Autopilot would add. [Alpine image](../pluto/vm/lima.yaml#L2)

**BusyBox** provides many of Alpine’s command-line utilities. Its `crond` utility reads recurring schedules from crontabs and starts commands at the matching times. **OpenRC** manages services inside Alpine. Its `supervise-daemon` keeps watch over the Pluto process and can restart it after a crash. The service can keep running after Desktop closes because its process lives in the VM and OpenRC manages it there. [BusyBox commands](https://busybox.net/downloads/BusyBox.html#crond) · [OpenRC supervision](https://github.com/OpenRC/openrc/blob/master/supervise-daemon-guide.md)

| Capability | Observed in the guest | Use in Autopilot |
| --- | --- | --- |
| OpenRC and `supervise-daemon` | The `pluto` service is running as `pluto-api` and provisioning registers it for guest boot. | Reuse process supervision. OpenRC can also run a health check for an unresponsive service. A useful probe would check the local API independently of model-provider availability. [Service definition](../pluto/vm/pluto.init#L4) · [Provisioning](../pluto/vm/setup-vm.sh#L37) · [OpenRC supervision](https://github.com/OpenRC/openrc/blob/master/supervise-daemon-guide.md) |
| Unix socket and file lock | Pluto serves `/run/pluto/api.sock` and holds an exclusive lock on its state directory. | Add start, status, and cancel requests to the socket API. The service persists the run under `/var/lib/pluto` before returning its ID. [Socket and state lock](../pluto/src/vm.rs#L141) |
| BusyBox cron | `crond` and `crontab` are present. The OpenRC `crond` service is stopped. | Enable the existing `crond` service at guest boot. Crontab entries trigger scheduled Autopilot submissions through a guest CLI. [BusyBox commands](https://busybox.net/downloads/BusyBox.html#crond) |
| Logs and metrics | OpenRC `syslog` is running and `logger` and `logread` are present. Pluto already directs service errors to `service.log` and writes structured diagnostics. | Inspect service failures with OpenRC status and logs. Expose workflow progress by run ID and link it to diagnostics. Desktop already samples guest CPU and memory from `/proc`. [Service error log](../pluto/vm/pluto.init#L14) · [Diagnostics setup](../pluto/src/vm.rs#L162) · [Guest usage sampler](../pluto-desktop/src/desktop/vm_client.rs#L409) |
| Linux process controls | The guest has a Linux kernel. `/sys/fs/cgroup` is on `sysfs` and `cgroup.controllers` is absent there. | Process groups cover commands and descendants that stay in the group. Per-run cgroup v2 containment could support resource limits and cleanup of an entire subtree, after provisioning and verifying the mount and delegation. Test signal permissions across `pluto-api` and `pluto-tool`. [Linux process-group signaling](https://man7.org/linux/man-pages/man2/kill.2.html) · [Linux cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) |

For example, a terminal step might start a build command that launches compiler processes. When the user stops that run, Pluto can signal the command’s process group so the compiler children that stayed in it stop too. A per-run cgroup could also track and limit local processes across multiple process groups. These controls apply to processes inside the guest. A request already submitted to an external MCP service depends on that service’s cancellation support. [Linux process-group signaling](https://man7.org/linux/man-pages/man2/kill.2.html) · [Linux cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html)

## Service and job architecture

The worker runs inside Pluto’s existing service. A manual start from Desktop and a scheduled start from cron both submit a job through the private Unix socket. The service saves the job and returns its run ID. The worker claims the saved job and drives it independently of the requesting process.

The [VM architecture](../docs/architecture.md#system-diagram) shows the implemented components. In the proposed Autopilot design, the worker builds the Planner and Reviewer requests under the VM’s `pluto-api` account and sends them to Pluto’s configured model endpoint. The worker loads each skill for its corresponding call and validates the returned plan or review decision. A local terminal command or stdio MCP server launched during execution runs under `pluto-tool`. [Service account](../pluto/vm/pluto.init#L4) · [Tool account and scoped sudo rules](../pluto/vm/setup-vm.sh#L5)

| Component | Responsibility |
| --- | --- |
| **OpenRC** | Starts Pluto and `crond` at guest boot. Pluto’s existing `supervise-daemon` configuration can restart the Pluto process after a crash. On startup, Pluto reads the store to recover unfinished runs. [Pluto service definition](../pluto/vm/pluto.init#L4) · [OpenRC supervision](https://github.com/OpenRC/openrc/blob/master/supervise-daemon-guide.md) |
| **Autopilot worker** | Claims a queued job, calls the Planner, executes each eligible step, and calls the Reviewer where judgment is needed. It handles retries, cancellation, and checkpoints. Desktop gets progress by querying the service with the run ID. |
| **Run store** | Keeps run records under `/var/lib/pluto` on the VM disk. Each record holds the goal, plan, current step, status, remaining budget, retry timing, tool receipts, and artifact references. The API reads it for progress and the worker reads it on recovery. [Guest state directory ownership](../pluto/vm/setup-vm.sh#L8) |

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

Use run status to show queued, active, waiting for input, and terminal outcomes in Desktop. Keep status and cancellation available while a job is waiting on the model or a tool. When Desktop disconnects, the job continues while the guest runs. After a guest boot, Pluto recovers eligible work from the disk. Guest commands and stdio MCP servers keep the existing `pluto-tool` account, clean environment, and VM filesystem boundary. Remote MCP services act with their connected accounts’ permissions. [Pluto VM environment](../pluto/vm/README.md#L373) · [Lima plain mode](https://lima-vm.io/docs/config/plain/)

### Concurrent runs from different chats

The worker can drive multiple workflows from different chat IDs on the same VM. Each gets a separate run ID, context snapshot, plan, artifacts directory, and cancellation state. Bound the number of active runs per VM and queue excess work. Use short, atomic claims on job records, release the store before model and tool calls, and keep status and cancellation responsive. Separate VMs each run their own service and queue.

The current VM chat path has a service-wide conversation lock, so multiple API connections alone give no workflow concurrency. Autopilot jobs need their own execution path outside that lock. Independent run state and default artifact directories keep ordinary outputs separate. Tools in the same VM still share the guest account and can affect common files or connected services. Serialize writes when runs deliberately target the same resource and its update cannot be made atomic. [Current VM conversation lock](../pluto/src/vm.rs#L350)

## Implemented Alpine foundation

Desktop’s **Background jobs** page saves goals, edits schedules, starts runs, shows results, and stops active runs through the VM API. It also lists jobs started by BusyBox cron through that API. The existing OpenRC service hosts two workers outside the conversation lock. Each worker runs one existing `agent::chat` turn using the VM’s configured approvals. The planner, reviewer, and chat attachment described above are parts of the Autopilot design.

```mermaid
flowchart LR
    OpenRC["OpenRC at guest boot"] --> Cron["BusyBox crond"]
    OpenRC -->|"Supervise and restart"| Service["Pluto VM service"]
    Cron -->|"Scheduled goal ID"| CLI["Guest CLI"]
    CLI --> API["Private Unix socket API"]
    Client["Desktop Background jobs or API client"] --> API
    API --> Service
    Service -->|"Save, claim, query, cancel"| Store[("Goal and run JSON on VM disk")]
    Service --> Worker["Two background workers"]
    Worker -->|"One agent turn per run"| Harness["Existing model and tools"]
    Harness -->|"Local terminal via sudo"| Wrapper["pluto-tool terminal supervisor"]
    Wrapper --> Group["Linux command process group"]
    Worker -.->|"Cancel or timeout closes control pipe"| Wrapper
```

The service syncs each run record to the VM disk under `/var/lib/pluto/autopilot`. The branch uses atomic JSON records. At service startup, queued runs return to the workers and previously active runs become interrupted so ambiguous tool effects can be checked before retrying. A Linux terminal wrapper starts each command in a new process group as `pluto-tool`. It waits for command exit or for the service to close its control pipe, then cleans up the group. This covers child processes that stay in that group. [VM user guide](../pluto/vm/README.md#background-jobs) · [Run store](../pluto/src/vm_jobs.rs) · [Linux terminal supervisor](../pluto/src/vm_process.rs)

## Cron scheduling and persistent state

BusyBox `crond` triggers recurring and one-time runs. Desktop can save a new goal and queue it immediately or install a schedule. The editor writes one managed entry per goal through the VM API, with a fixed CLI command that passes the goal ID. Desktop displays the VM’s local time and UTC offset. [BusyBox cron](https://busybox.net/downloads/BusyBox.html#crond)

Deduplicate recurring submissions for the same schedule and occurrence. If the prior run is still active, record a skipped occurrence. A one-time entry checks a fixed due timestamp and persists the run before removing its trigger. If cleanup fails, cron retries and finds the same run ID. When the VM is off, recurring occurrences are missed and overdue one-time work queues after boot.

```mermaid
flowchart LR
    Now["Start Autopilot now"] --> API["Submit through Pluto API"]
    Editor["Desktop schedule editor"] -->|"Write managed entry through VM API"| Tab["VM crontab"]
    Tab --> Cron["BusyBox crond"]
    Cron -->|"Scheduled time or one-time deadline"| CLI["CLI submits goal ID"]
    CLI --> API
    API -->|"Save run or record skipped occurrence"| Queue[("Run store on VM disk")]
    Queue --> Worker["Autopilot worker"]
```

Prefer embedded SQLite under `/var/lib/pluto` so the service can commit a cron occurrence and its queued run together, claim jobs, and query run history. Per-run JSON files could reuse Pluto’s temporary-write and rename pattern if the store only needed independent snapshots. Put durable records on the guest disk. Keep runtime state such as the Unix socket under `/run/pluto` and generated files in the tool workspace. Test recovery after an abrupt guest shutdown and verify that completed effects remain recorded. [Current chat persistence](../pluto/src/history.rs#L202) · [SQLite atomic commit](https://www.sqlite.org/atomiccommit.html)

## Autopilot job lifecycle

1. **Start and plan.** The VM service stores a run ID, the original brief, and the run budget. The worker calls the planner and stores the validated steps and completion criteria. Desktop can query progress, request cancellation, and open the result using that ID.
2. **Work.** The worker calls the existing agent harness with the full configured tool catalog available through discovery. It records source references, workspace artifact paths, tool outcomes, and remaining budget. Tool definitions can still load on demand.
3. **Check progress.** Apply the reviewer’s decision at milestones requiring judgment and use confirmed tool results for concrete actions. Save the step outcome before advancing. When replanning, carry forward completed steps and the remaining budget.
4. **Finish.** The worker stores the report and artifact references, with an outcome for completion, partial results, failure, or cancellation. The run deadline and work budget apply across all rounds and retries. Model retry backoff also counts toward the deadline.

Persist each completed round and record tool invocations before dispatch. Closing Desktop should leave the run active while the VM service is running. After a service restart, completed checkpoints can supply evidence for the next round. A tool call interrupted before its result was saved can have an unknown outcome. Resume by checking observable state or using a service-supported idempotency key. If the outcome remains unknown, record it and continue independent work. Verify cancellation against a command that starts child processes as well as a pending MCP call. [Temporal’s activity retry and idempotency model](https://docs.temporal.io/activity-definition)

The diagram follows recovery when the service stops around the email step and the logbook entry is still pending.

```mermaid
flowchart TD
    Restart["Guest boot or service restart"] --> Read["Read the durable run checkpoint"]
    Read --> Receipt{"Email receipt saved?"}
    Receipt -->|"Yes"| Logbook["Resume the logbook step"]
    Receipt -->|"No, a send was started"| Check["Check sent mail or reconcile by idempotency key"]
    Receipt -->|"No send started"| Work["Resume at the saved step"]
    Check -->|"Send confirmed"| Save["Save the receipt"]
    Save --> Logbook
    Check -->|"Outcome still unknown"| Wait["Record uncertainty and pause dependent work"]
```

## Workflow and recovery experiment

Start with the research, email, and logbook goal using a test inbox and logbook. Check that Pluto finishes each step in order, the email and logbook entry reference the same report, and each is created once. Disconnect Desktop during a run and verify completion after reconnecting. Restart the Pluto service after it saves the mail receipt and verify that recovery continues at the logbook step. Inject a logbook failure and verify that retrying creates one entry without sending a second email.

Seed a research draft with an unsupported comparison and check that the reviewer requests a specific follow-up before the runner advances to email. Submit the same brief through **Send** and verify that it follows the ordinary turn lifecycle and creates no Autopilot run.

Use replacement skills with distinct markers in a model fixture. Check that the Planner marker appears only in plan and replan requests and the Reviewer marker appears only in review requests. Verify that execution receives the validated step and, after a revision decision, the specific follow-up.

Start two runs from different chats on the same VM, using different goals and prior messages. Verify that both advance within the configured limit and each sees its own context and results. Cancel one and check that the other continues. Submit work above the concurrency limit and verify that queued work starts when capacity frees up. Use a code-and-test workflow alongside the research example to exercise the same runner with different output types.

For scheduling, check that `crond` starts at guest boot and that a scheduled submission runs while Desktop is closed. Stop the VM across a scheduled time, then confirm that an already queued job recovers and cron submits at its next scheduled time. Exercise guest time-zone changes, overlapping runs, duplicate trigger submissions, and a service interruption during the enqueue transaction. For cancellation, run a fixture with a child process and verify that it exits along with the parent. Verify any cgroup-based option on the actual Alpine template after provisioning it.

## Research quality experiment

Compare a planned run with a planned run that adds milestone review. Use the same brief in both and keep the existing single-turn harness as a reference baseline.

> Compare an inverted index with a full scan for searching a fixed Markdown corpus. Consult primary sources, implement both approaches in the VM, verify that they return equivalent matches for the supplied queries, and benchmark them. Deliver the code, a command to reproduce the benchmark, raw timings, and a cited recommendation.

- Use a fixed corpus and queries, a pinned model and guest image, identical installed runtimes, and identical MCP fixtures. Reset the workspace between trials. Use more than three MCP tools to exercise on-demand discovery and include duplicate tool names across servers to check identity as well as relevance.
- Run both variants with the same total time, model token, and tool budgets. Include review calls in the totals. Repeat trials and report results for each run so variation in model behavior is visible.
- Check functional equivalence using fixture queries. Require the report to state corpus size, query count, hardware, timing method, and whether timing includes index construction. Rerun the saved command independently and check that the raw outputs support the report’s claims. Check that cited sources support the statements attributed to them.
- Close Desktop during a run and retrieve the artifacts after reconnecting. In separate trials, inject a transient provider error, a failed test, and a service restart between rounds. Record whether Pluto finishes or reports the failure with the work it preserved.

Record the proportion of runs that satisfy all deliverable checks without intervention, plus elapsed time, model usage, tool calls, and duplicate effects. For each follow-up, record what triggered it and which evidence, code, or result changed. Keep the review loop if it produces more complete runs or stronger verified evidence at a cost the experiment can justify.
