# Deploy Pluto

Install the host CLI from the repository root on an Apple Silicon Mac with Lima 2.3 or later. Once installed, run `plutovm` from any directory. Pluto runs in an Alpine guest. The host CLI provisions the guest and connects over SSH. See [architecture](architecture.md#sandbox) for the VM, workspace, and service boundaries.

[Install](#install-the-host-cli) · [Connect a model](#connect-a-model) · [Configure](#configure-from-terminal) · [Manage](#run-and-manage-a-vm) · [Verify](#verify) · [API](api.md)

## Quick start

### Install the host CLI

From the repository root, run:

```sh
./install.sh
export PATH="$HOME/.local/bin:$PATH"
plutovm --help
```

The installer links `~/.local/bin/plutovm` to this checkout, so changes to the host CLI are available as soon as you update the checkout. Keep the checkout in place and add the PATH setting to your shell startup file. You can also pass a different bin directory to `./install.sh`. The installer removes the old host link if it points to this checkout’s former CLI. Inside the VM, OpenRC continues to run `/usr/local/bin/pluto`.

Run `plutovm` for the short command list. Use `plutovm help vm`, `plutovm help config`, `plutovm help files`, or `plutovm help advanced` for syntax and flags.

### Create the VM

```sh
plutovm create pluto
```

Creation builds the guest binary in a separate Lima builder, provisions the runtime VM, and starts the Pluto service. Use `PLUTO_INSTANCE=NAME` for subsequent commands when you choose a VM name other than `pluto`. For an existing VM, [update the guest service](#update-pluto-vm) with `plutovm install`.

### Connect a model

Start llama.cpp in its own terminal on the Mac. Replace the example GGUF path with the path to your model. Keep this terminal open. The `--alias` value is the model name Pluto will request. [llama.cpp server options](https://github.com/ggml-org/llama.cpp/blob/b12426/tools/server/README.md)

```sh
llama-server -m "/path/to/Qwen3.5-27B-Q4_K_M.gguf" \
  --jinja --ctx-size 32768 --alias qwen3.5-27b --host 127.0.0.1 --port 8080
```

In a second terminal at the repository root, check that the server lists `qwen3.5-27b`.

```sh
curl -fsS http://127.0.0.1:8080/v1/models
```

Forward port 8080 from the VM to llama.cpp on your Mac. Leave this command running in the second terminal.

```sh
plutovm forward-model 8080
```

In a third terminal, [configure the model](#model-settings-in-toolstoml), then [send a chat request](api.md#start-a-chat).

## Other model options

- **Ollama on the Mac.** Use `provider = "ollama"`, `url = "http://127.0.0.1:11434"`, and the exact name of a downloaded model, such as `qwen3:4b`. Run `plutovm forward-model 11434`. [Ollama model page](https://ollama.com/library/qwen3:4b)
- **Hosted model.** Set `mode = "open_ai_compatible"` and configure `[models.openai]` with the API URL, model name, and `token_env` if needed. [Set the variable in the VM service](#hosted-models-and-remote-mcp).

## Configure from Terminal

### Edit existing settings

Use [`vm_settings` and `save_vm_settings`](api.md#requests) for in-place changes to skills, MCP, memory, or approval settings. Use `model_settings` and `save_model_settings` to update model profiles. Pass the object you read as `previous` and the edited object as `settings` or `models`.

To install a dependency for a skill or local MCP server, [open a guest shell](#open-a-shell-in-the-vm), then use `apk search TERM` and `sudo -n apk add PACKAGE` with the package you choose.

### Forward a LAN model server to a named VM

If the model server runs on another machine on your LAN, use the SSH config
Lima generates for the target VM. For a VM named `ltm` and a model server at
`192.168.2.69:8080`, run these commands from the repository root on your Mac.
If you still need to create the VM, run `plutovm create ltm` first.

```sh
PLUTO_INSTANCE=ltm plutovm start &&
  ssh -F "${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}/ltm/ssh.config" -S none -NT \
    -o ExitOnForwardFailure=yes \
    -R 127.0.0.1:8080:192.168.2.69:8080 \
    lima-ltm
```

For another VM name, update `PLUTO_INSTANCE`, the config path, and the
`lima-<instance>` alias. Keep the tunnel running while you use the model.
Use `http://127.0.0.1:8080` as the model URL in the guest.

### Model settings in `tools.toml`

To configure a model, upload a `tools.toml` file. The `configure` command replaces that file inside the VM. On an existing VM, merge these model settings into your current file first.

```sh
pluto_model_config=$(mktemp)
cat > "$pluto_model_config" <<'EOF'
[models]
mode = "local_only"

[models.local]
provider = "llama_cpp"
url = "http://127.0.0.1:8080"
name = "qwen3.5-27b"
EOF

plutovm configure "$pluto_model_config"
rm -f "$pluto_model_config"
```

Set `PLUTO_INSTANCE` before configuring a named VM. Pluto stores the settings at `/var/lib/pluto/tools.toml` in the selected guest.

### Model fallbacks

For the OpenAI-compatible route, set `enabled = true` under `[model_fallbacks]`. Add each backup as a `[[model_fallbacks.models]]` entry with its API `url`, exact `model` ID, and `free_open = true` after confirming its cost and license. Use `token_env` when the endpoint requires a key. The [fallback metadata request](api.md#requests) checks context and tool support. Use `context_limit` and `verified_tools` for capabilities you have verified independently when catalog metadata is incomplete.

### Skills and MCP

Use VM paths for registered skills and local MCP commands. To try the repo fixtures, follow the [file setup commands](#try-the-notes-skill-and-mcp-fixture), then merge these entries into the same TOML file before running `plutovm configure` again.

```toml
[skills.test-notes]
path = "/var/lib/pluto-workspace/tests/test-notes/SKILL.md"
description = "Search and manage test notes"

[mcp.demo]
transport = "stdio"
command = "python3"
args = ["/var/lib/pluto-workspace/pluto-demo-mcp.py", "stdio"]
```

Save the merged TOML locally, then run `plutovm configure PATH_TO_TOOLS_TOML`. Changes take effect on the next turn.

## Environment variables in Pluto VM

### Open a shell in the VM

From the repository root on your Mac, replace `plutoVM` with your VM name. The default name is `pluto`. Lima opens the shell over SSH.

```sh
export PLUTO_INSTANCE=plutoVM
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"
plutovm start &&
  plutovm shell
```

For commands you run yourself, export variables in this shell. To load them in future login shells, add the exports to your guest user's `~/.profile`.

### Hosted models and remote MCP

From the repository root on your Mac, replace `plutoVM` with your running VM name. Finish any active Pluto turn before updating a variable. This example assumes the key is already set in your Mac shell.

```sh
export PLUTO_INSTANCE=plutoVM
printf '%s' "$MODEL_API_KEY" | plutovm set-env MODEL_API_KEY
```

`set-env` reads a nonempty, single-line value from standard input, saves the export, and restarts the Pluto service. Run the same command with a new value to rotate the key. If the file already has a hand-written export for that variable, the managed export takes precedence.

In the model profile, set `token_env = "MODEL_API_KEY"`. In a remote HTTP MCP profile, set `token_env` to the name you exported for that server. Several profiles in the same VM can reference the same variable.

### Local MCP and terminal tools

Pluto starts local MCP servers and terminal commands with a clean environment under the `pluto-tool` account. A CLI installed inside the VM can use its own credential configuration. For a CLI that requires environment variables, use a launcher that loads the exports for that CLI.

In the guest, open a root shell with `sudo -n sh` and create a file for the exports.

```sh
umask 077
touch /etc/example-tool.env
chown root:pluto-tool /etc/example-tool.env
chmod 640 /etc/example-tool.env
vi /etc/example-tool.env
```

In the editor, add an export such as `export TOOL_API_KEY='your-key-here'`, using the variable name your CLI expects. Save it, then create the launcher. Replace `/usr/bin/example-tool` with the actual executable path in the VM.

```sh
cat > /usr/local/bin/example-tool-with-env <<'EOF'
#!/bin/sh
set -e
. /etc/example-tool.env
exec /usr/bin/example-tool "$@"
EOF
chmod 755 /usr/local/bin/example-tool-with-env
exit
```

For local MCP, use `/usr/local/bin/example-tool-with-env` as the profile's `command`. Use [`test_mcp`](api.md#requests) to check the connection. For terminal tools, ask Pluto to run that launcher with the arguments you need. Updates take effect the next time the launcher runs and persist across VM restarts. Any process running as `pluto-tool` can read the exports file.

## Try the notes skill and MCP fixture

These examples run the repo’s test tools with your configured model. Run the commands from the repository root on your Mac. Set `PLUTO_INSTANCE` to the VM you want to use and keep its model connection available.

```sh
export PLUTO_INSTANCE=plutoVM
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"
plutovm start
limactl shell --tty=false --workdir=/ "$PLUTO_INSTANCE" sudo -n apk add --no-progress python3
```

Copy the fixtures into the VM and put the notes files at the paths the skill expects.

```sh
plutovm import tests/test-notes/SKILL.md pluto-demo-SKILL.md
plutovm import tests/test-notes/notes.py pluto-demo-notes.py
plutovm import tests/fixture.py pluto-demo-mcp.py

limactl shell --tty=false --workdir=/ "$PLUTO_INSTANCE" sudo -n -u pluto-tool -- sh -ec '
  cd /var/lib/pluto-workspace
  mkdir -p tests/test-notes
  mv pluto-demo-SKILL.md tests/test-notes/SKILL.md
  mv pluto-demo-notes.py tests/test-notes/notes.py
'
```

Merge the skill and MCP entries from [Model settings in tools.toml](#model-settings-in-toolstoml) into your VM configuration, then [start a chat](api.md#start-a-chat). Approve the tool calls when asked.

| Test | Prompt | Expected result |
| --- | --- | --- |
| Notes skill | Use `test-notes` to create a note titled Shopping with the body Buy milk, then search my test notes for milk. | The search finds Shopping in the sample database. |
| MCP server | Call the `lookup` tool on the `demo` MCP server and report its exact result. | `fixture lookup succeeded` |

## Update Pluto VM

Finish any active chat turn first. The update restarts the Pluto service and keeps the VM disk, workspace, conversation, and model settings. In a Git checkout with a tracking branch, this command fetches and installs the latest upstream source without changing your checkout.

```sh
plutovm install --latest
```

To install the version in your current checkout or source archive, run `plutovm install`. To install a Linux ARM64 binary you already built, run `plutovm setup PATH_TO_BINARY`. If your model tunnel is closed, start it again.

## Build manually from source

Run these commands from the repository root on an Apple Silicon Mac with Lima installed. The build command uses the Lima builder, named `pluto-builder` by default, and writes an Alpine ARM64 executable to the path you give it.

```sh
plutovm build target/vm/pluto &&
  plutovm setup target/vm/pluto
```

Run only the build command if you just need the binary. To update an existing runtime VM with the setup command, use the same Lima home and instance name. Set `PLUTO_BUILDER` to choose the separate build VM.

## Run and manage a VM

| Task | Command |
| --- | --- |
| Start for file transfers or model forwarding | `plutovm start` |
| Set or update a [service environment variable](#hosted-models-and-remote-mcp) | `plutovm set-env NAME < VALUE_FILE` |
| Import a file as `sales.csv` in the VM | `plutovm import sales.csv sales.csv` |
| Export a report Pluto wrote | `plutovm export report.csv > report.csv` |
| Upload a whole folder to the VM workspace | `plutovm import --folder HOST_FOLDER WORKSPACE_PATH` |
| Upload a skill folder to `skills/SKILL_NAME` | `plutovm import --skill HOST_FOLDER SKILL_NAME`, then register the guest path in `tools.toml` |
| Download a workspace folder as a ZIP | `plutovm export --folder WORKSPACE_PATH > HOST_ZIP` |
| List VMs | `plutovm list` |
| Check VM status | `plutovm status` |
| Restart the VM | `plutovm restart` |
| Stop the VM | `plutovm stop` |

See [Copy whole folders between Mac and VM](#copy-whole-folders-between-mac-and-vm) for setup and examples.

Setup copies earlier OpenRC settings to `/etc/conf.d/pluto` if that file is absent.

## Name or rename a VM

From the repository root, run `plutovm create plutoVM` for the defaults, or pass resource overrides. The CLI takes RAM and disk sizes in GiB.

```sh
plutovm create plutoVM --cpus=4 --memory=2 --disk=16
```

The create command refuses an existing name. Each new instance gets its own disk, chat history, and model settings.

The install and setup commands reuse the Lima instance selected by `PLUTO_INSTANCE` (default `pluto`). If that name belongs to an Ubuntu or other non-Alpine guest, create a new Pluto VM with an unused name. Use that name in `PLUTO_INSTANCE` for subsequent Terminal installs and updates.

To rename the existing `pluto` instance and keep its disk, finish any active turn and run these commands from the repository root.

```sh
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"
limactl stop pluto &&
  limactl rename --tty=false pluto plutoVM &&
  export PLUTO_INSTANCE=plutoVM &&
  plutovm start
```

Use `PLUTO_INSTANCE=plutoVM` for future CLI commands, including updates and model forwarding. [Lima rename reference](https://lima-vm.io/docs/reference/limactl_rename/)

Keep `PLUTO_LIMA_HOME` the same to use the existing storage location. Set `PLUTO_BUILDER` to reuse a differently named builder with `plutovm install` or `plutovm build`. [VM defaults](../vm/lima.yaml)

## Files and diagnostics

### Guest login in the VM

| Path | Contents |
| --- | --- |
| `$HOME` | Home directory for the guest account you use with `limactl shell`. Run `echo "$HOME"` in that shell to see the full path. |
| `~/.profile` | Startup settings for that account’s login shell. |

### Pluto tools in the VM (`pluto-tool`)

| Path | Contents |
| --- | --- |
| `/var/lib/pluto-workspace/` | Workspace and `HOME` for Pluto’s terminal commands and local MCP servers. Put imported projects, skill folders, and supporting files here. Register each skill or MCP server using its path inside the VM. |

### Pluto service in the VM (`pluto-api`)

| Path | Contents |
| --- | --- |
| `/var/lib/pluto/` | Private service home and persistent state. |
| `/var/lib/pluto/tools.toml` | Per-VM settings for models, registered skills, MCP servers, and approvals. Both the Local only and OpenAI-compatible model profiles live here. |
| `/var/lib/pluto/chats/` | Saved conversations. |
| `/var/lib/pluto/diagnostics.jsonl` | Model, tool, and approval events. Older events may be in `diagnostics.previous.jsonl` in the same directory. |
| `/var/lib/pluto/service.log` | OpenRC service errors. |
| `/usr/local/bin/pluto` | Installed Linux application binary. |
| `/etc/init.d/pluto` | OpenRC startup script. |
| `/etc/conf.d/pluto` | Service environment file. VM setup creates it with root ownership and mode `0600`. Update variables with [`plutovm set-env`](#hosted-models-and-remote-mcp). |
| `/run/pluto/api.sock` | Private Unix socket `plutovm api` reaches over SSH. |

For startup problems, run `rc-service pluto status` as root inside the VM. For turn problems, check the diagnostics log.

Lima stores each VM’s disk on the Mac, usually at `~/.pluto-lima/<instance>/disk`. When `PLUTO_LIMA_HOME` is set, Lima uses that directory for Pluto VM instances. Each instance has its own workspace, settings, and chats, which persist through restarts and updates. [Lima instance storage](https://lima-vm.io/docs/dev/internals/)

Pluto VM uses 2 CPUs, 2 GiB RAM, and a sparse 4 GiB disk by default. It has outbound networking. Lima disables shared mounts, automatic port forwards, and the host-loopback alias. Terminal commands and local stdio MCP servers run under a separate account with a clean environment. They can reach the explicitly forwarded model port.

## Copy whole folders between Mac and VM

Start the target VM. Paths can be relative to `/var/lib/pluto-workspace` or absolute within it. Import creates a new destination folder and preserves hidden files and symbolic links. Export writes a ZIP to the host. Use a fresh ZIP filename to preserve earlier downloads.

```sh
plutovm import --folder "$HOME/Documents/My Project" "projects/My Project"
plutovm export --folder "projects/My Project" > "$HOME/Downloads/my-project.zip"
unzip -l "$HOME/Downloads/my-project.zip"
```

See the [command table](#run-and-manage-a-vm) for single files and skill folders.

## Verify

The smoke test replaces the model configuration and imports files. Use a disposable VM.

```sh
export PLUTO_INSTANCE=pluto-smoke
plutovm install
python3 -B tests/vm_smoke.py
plutovm stop
```

The fixture checks folder transfers, model settings, skill and MCP selection, tool accounts, context usage, approval decisions, cron submissions, and terminal child cancellation. A cold restart verifies the saved report, recent and archived chats, saved approvals, and stored background job results.

## Long-term memory database

Enable LTM with `long_term_memory = true` in the root of `tools.toml`, or use the [settings API](api.md#requests). The guest stores facts and sources in `/var/lib/pluto/ltm_store.sqlite`. To inspect the database from the [guest shell](#open-a-shell-in-the-vm), run `sudo -n -u pluto-api sqlite3 -readonly /var/lib/pluto/ltm_store.sqlite`.

## Short-term memory

STM is off by default. Set `short_term_memory = true` in the root of `tools.toml`, or use the [settings API](api.md#requests). The first enable provisions the memory model and packages in the guest. Chat uses saved history while that setup runs. Follow the [architecture guide](architecture.md#memory-harness) for model and token budgets.

From the [guest shell](#open-a-shell-in-the-vm), check the memory model with `curl -fsS http://127.0.0.1:18092/health`. Check the Pluto service log if setup fails. Disabling STM or restarting the service clears the in-memory summary and bookmarks. The model files and saved transcripts persist.

## Pluto Web

Install the updated service, then keep the tunnel open:

```sh
plutovm install
plutovm web-ui
```

Open `http://127.0.0.1:18094` on the Mac. Use `plutovm web-ui HOST_PORT` to choose another port, and `PLUTO_INSTANCE=NAME` to choose another VM. Reopen the tunnel after a guest service restart. The guest serves the UI on a separate Unix socket; there is no guest TCP listener for Pluto Web. The terminal API and standalone Memory Explorer commands are unchanged.

On the phone, use the same controls as desktop: Chat and tool approvals, Jobs and schedules, Settings, Memory Explorer, and VM Status. The mobile conversation list opens from the top-left button. The top bar shows live CPU, RAM, and storage graphs for the guest. The app samples about every two seconds while the browser tab is visible and keeps the last minute in that tab only. Select the graphs to expand them. Storage refers to the filesystem that holds Pluto’s data.

If a chat disconnects, reopen the saved conversation before trying again. Pluto does not automatically retry messages or approve pending calls on disconnect. Settings includes model configuration, skills, MCP servers, tool approvals, and memory on both devices. Model credentials and discretionary package installation still use the CLI. Chat renders Markdown, with a Write/Preview composer and per-message copy and timestamps when available. The chat header shows the model and context usage for the latest model request when it is reported. Turn activity lists tools and skills, with expandable result previews. Use the Skills and Tools buttons to choose multiple registered skills and MCP tools for the next message; normal tool approvals still apply. Drag the divider to resize the desktop sidebar, or use the arrow keys while the divider has focus.

### Private HTTPS on a phone

With the Mac and phone signed into your tailnet, keep `plutovm web-ui` running. In another Mac terminal, use [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve):

```sh
tailscale serve http://127.0.0.1:18094
```

Open the printed HTTPS URL on the phone. For a custom web port, replace `18094` in the Serve target. Keep the Mac, VM, tunnel, and Serve running while you need access. Restrict tailnet access to the intended signed-in user/devices before sharing the URL. The HTTPS route accepts requests from signed-in users through Serve; do not use Funnel, a public proxy, or router port forwarding. Any account granted this access can use the full UI, including chat, configuration and tool approvals. Other users on the Mac can access the loopback port, so only run the tunnel on a trusted Mac. This version does not have a separate Pluto login screen.

## Memory Explorer

Run `plutovm memory-ui` to open an SSH tunnel to the guest's loopback web server. Open `http://127.0.0.1:18093` on the Mac. To use a different local port, pass it to the command. Keep the tunnel running while you browse.

**What Pluto received** shows message ranges for the last interactive chat turn since service startup. The short-term summary boundary stays fixed for that turn while the long-term processing count updates. The model receives later messages automatically and can request earlier originals from the same chat. A processed message may have produced no durable fact.

The Memory Clock's outer ring shows dated archive records from oldest to newest on each page. Undated imports are available separately. The inner rings group subjects and briefs by relationship, not time. Open a brief, then **Parent memories** or **Original sources**, to trace it to the original records even if a point moves on the clock. The explorer reads SQLite without calling the chat model. **Memory logs** shows STM and LTM events from the current and previous diagnostics files, including recorded request and response bodies.

**Failed extraction chunks** shows newly recorded failures when the model cannot
return valid extraction or verification output after retries. The archive is
still searchable, but a saved source is not proof of a durable fact. Open the
source to review it or use **Retry extraction** after fixing the model or updating
Pluto. A retry checks just that saved chunk against the original conversation
window. It can add a verified fact or leave the archive unchanged when it finds
nothing to save. A failed retry stays listed. Automatic retries for temporary
server errors continue separately.

Failure records survive guest restarts. A retry still waiting when Pluto stops
can be requested again after restart. Old failures from before this feature
aren't inferred from the logs, and retry doesn't republish the chat or change
schedules.

### Memory diagnostics

Use the [diagnostics API](api.md#requests) for the memory server status, shared summary, and chat bookmarks. Memory Explorer and the VM logs show events across turns.

| Event | What to check |
| --- | --- |
| `memory_queue` | Which saved sequence was queued, or whether the queue was full. |
| `memory_update_started` | Starting bookmark, requested bookmark, and queue wait. |
| `memory_snapshot_published` | New bookmark, summary change, rendered token count, and update time. |
| `memory_context` | Whether the main model received STM or used saved history, with the fixed budget and measured token count. |
| `memory_runtime_failed` | Whether automatic setup or server startup failed. |
| `memory_update_failed` | Failure category and the bookmark still in effect. |

A published bookmark shows which messages the worker processed. To verify a
correction, inspect the summary text and check for `memory_context.status = used`
on a later turn. The main-model payload
capture setting controls whether the injected summary appears inside captured
main-model requests. [Memory harness architecture](architecture.md#memory-harness)
