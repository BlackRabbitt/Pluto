# Pluto API

`plutovm api` relays newline-delimited JSON over SSH to the private Unix socket in the VM. Install the [host CLI](deployment.md#install-the-host-cli) before using the examples. Set `PLUTO_INSTANCE` to select a VM. Use one connection per request and send any approval replies on that connection.

[Deploy and configure](deployment.md) · [Request and response types](../src/api.rs)

## Start a chat

```sh
export PLUTO_INSTANCE=pluto  # Change this if you installed a named VM
plutovm start
printf '%s\n' '{"type":"history"}' | plutovm api
```

A fresh VM returns an empty history. Send a message with `chat_id` set to `null` to start a new chat.

```sh
{
  printf '%s\n' '{"type":"send_chat","chat_id":null,"prompt":"Run pwd using the terminal tool and tell me the working directory."}'
  cat
} | plutovm api
```

`cat` keeps the input open so you can answer an approval in the same terminal. With auto-approval or a matching saved approval, the tool can run without a prompt.

## Approve a tool call

1. Wait for an event with `"type":"approval"`. Read its `description` and copy its numeric `id`.
2. Paste the line below into the running command and press Enter. Replace `1` with the event’s ID. To decline, use `false`.
3. Repeat if Pluto asks about another call. The assistant reply appears in a `history` event. When you see `complete` or `error`, press **Control-D** to finish the command.

```json
{"type":"decision","id":1,"accept":true}
```

Use the returned `chat_id` in the next `send_chat` to continue the conversation. Run the same `history` command to look up saved chat IDs.

## Select a skill or MCP tool

List the skills and MCP tools registered in this VM.

```sh
printf '%s\n' '{"type":"list_skills_and_mcp_tools"}' | plutovm api
```

Copy a skill name from `skills` or a tool’s `server` and `name` from `tools`. Replace the JSON after `printf` in the chat command with one of these examples, using the names returned by your VM. Keep both arrays in `selection` and use an empty array for anything you aren’t selecting.

**Skill**

```json
{"type":"send_chat","chat_id":null,"prompt":"Use the notes skill to search my test notes for milk.","selection":{"skills":["test-notes"],"mcp":[]}}
```

**MCP tool**

```json
{"type":"send_chat","chat_id":null,"prompt":"Call lookup and tell me its exact result.","selection":{"skills":[],"mcp":[{"server":"demo","name":"lookup"}]}}
```

Selection applies to this message. Answer tool approvals in the same terminal. If an MCP tool is missing, check the response’s `warnings` for connection errors. If you have no skills or servers configured, add them to the VM’s settings file. [Configure from Terminal](deployment.md#configure-from-terminal) · [API reference](#requests)

## Requests

| Action | Message |
| --- | --- |
| Read the latest conversation and list saved chats | `{"type":"history"}` |
| Open a saved or archived chat | `{"type":"open_chat","chat_id":"…"}` |
| Archive or restore a chat | `{"type":"move_chat","chat_id":"…","archive":true}`. Use `false` to restore. |
| Send to a saved chat or start a fresh one | `{"type":"send_chat","chat_id":"…","prompt":"…"}`. Use `null` for a fresh chat. |
| List registered skills and discover MCP tools | `{"type":"list_skills_and_mcp_tools"}` returns `skills_and_mcp_tools`. |
| Read thinking options and context limits for the configured model | `{"type":"model_capabilities"}` |
| List or forget a saved approval | `{"type":"saved_approvals"}` or `{"type":"forget_approval","rule":{…}}` with a returned rule. |
| Read chat diagnostics and memory status | `{"type":"read_diagnostics","chat_id":"…","previous":false}` |
| Read model settings | `{"type":"model_settings"}` |
| Save model settings | `{"type":"save_model_settings","previous":{…},"models":{…}}` |
| Read or save editable VM settings | `{"type":"vm_settings"}` or `{"type":"save_vm_settings","previous":{…},"settings":{…}}` |
| Load a model catalog or check fallback metadata | `{"type":"list_models","mode":"local_only","profile":{…}}` or `{"type":"check_fallback_model","model":{…}}` |
| Test MCP and list exposed tools | `{"type":"test_mcp","server":{…}}` |
| Validate a skill already in the VM | `{"type":"inspect_skill","path":"/path/in/vm/SKILL.md"}` |
| Import only skill instructions through the API | `{"type":"import_skill","text":"…"}` |
| Send to the latest conversation | `{"type":"send","prompt":"..."}` |
| Answer an `approval` or `retry` event | `{"type":"decision","id":1,"accept":true}` with the event’s ID. Set `accept` to `false` to decline. |

The service also accepts the earlier `picker_catalog` request and returns its original response type for existing clients.

Keep the input stream open during a turn. The service sends history and progress events and finishes with `complete` or `error`. A history response includes the active `chat_id` when a chat exists. When you open a chat or start a turn, the response includes `chats` and `archived` summaries. `send_chat` also accepts optional `selection` and `thinking`. Both chat requests accept an optional IANA `timezone` for the model’s time context and use the VM’s clock when it is omitted. For a tool approval that includes a rule, a decision can include `"remember":"exact"` or `"remember":"other_operands"` when the command allows that scope. [API types](../src/api.rs)

## Background jobs

Each background run executes one agent turn. Saved approvals and tool auto-approval apply. Calls requiring interactive approval are declined. Two runs can execute concurrently per VM. After a restart, queued runs resume and previously active runs are marked interrupted.

Recurring submissions for the same goal and UTC minute are deduplicated. If that goal is already queued or running, the occurrence shows **Skipped**. When the VM is off, recurring runs resume at the next scheduled time after boot. An overdue one-time run queues on the next cron tick after startup. Pluto removes its trigger after saving the run.

### Run a saved goal through the API

Save and submit a prompt by ID. A submitted run keeps the prompt as it was when queued.

```sh
printf '%s\n' '{"type":"save_goal","goal_id":"notes","prompt":"Summarize the Markdown files in the workspace."}' | plutovm api
printf '%s\n' '{"type":"submit_goal","goal_id":"notes"}' | plutovm api
```

The second request returns a `goal_run` event containing the queued run ID. Use `{"type":"goal_run","run_id":"…"}` for a single run, `{"type":"background_jobs"}` to list saved goal IDs and runs, `{"type":"saved_goal","goal_id":"notes"}` to read the saved prompt, or `{"type":"cancel_goal_run","run_id":"…"}` to stop a run. The job store lives under `/var/lib/pluto/autopilot`.

Use `{"type":"continue_goal_run","run_id":"…"}` to open a finished run as a chat. The request returns a `history` event with the chat ID for follow-up messages.

Use `{"type":"goal_schedule","goal_id":"notes"}` to read a schedule and the VM time zone. This example schedules the goal at 09:00 Berlin time on Mondays and Fridays.

```json
{"type":"save_goal_schedule","goal_id":"notes","schedule":{"hour":9,"minute":0,"weekdays":["Mon","Fri"],"timezone":"Europe/Berlin"}}
```

Use an empty `weekdays` list for every day. The recurring `timezone` is an IANA name and defaults to UTC. Set `schedule` to `null` to disable the managed schedule.

For a one-time schedule, use a future UTC instant such as `{"utc_at":"2030-05-20T07:00:00Z"}` as the `schedule` value. The `background_jobs` response includes the VM’s current UTC time in `vm_time`.
