# Set up Pluto VM

Pluto VM is the optional Alpine Linux sandbox for Pluto, the assistant. Its virtual disk keeps your workspace and conversation between restarts. Connect with Pluto Desktop, the Mac app, or use the API from Terminal.

[Use Pluto from Terminal](#use-pluto-without-desktop) · [Copy folders](#copy-whole-folders-between-mac-and-vm) · [Find files and settings](#files-and-diagnostics) · [Set environment variables](#environment-variables-in-pluto-vm) · [Update Pluto in your existing VM](#update-pluto-vm)

## Quick start

You’ll need an Apple Silicon Mac and Lima 2.3 or later. This example uses `llama-server` and a tool-capable GGUF model on the Mac. Running Pluto Desktop from source also requires Rust 1.100.0. [Lima installation](https://lima-vm.io/docs/installation/) · [Tested llama.cpp setup](../../docs/models.md#tested-local-setup)

### 1. Install Pluto VM

From the repository root on your Mac, run:

```sh
pluto/vm/vm install
```

This builds Pluto from the current checkout in a separate Lima builder and installs it in the runtime VM, named `pluto` by default. Rerunning it updates the existing Pluto service. To keep the Linux binary, [build and install in separate steps](#build-manually-from-source).

You can also open **Settings → Connection → New VM** in Pluto Desktop on Apple Silicon. Enter a name and click **Create VM**. Keep Desktop open while it builds and provisions the VM. When the VM appears in the connection list, click **Connect** and configure its model. Lima must already be installed.

### 2. Connect a model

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
pluto/vm/vm forward-model 8080
```

### 3. Select the VM in Pluto Desktop

You can also go straight to the [Terminal walkthrough](#use-pluto-without-desktop).

Open the installed Pluto Desktop app, or run it from the repository root.

```sh
cargo run --locked --manifest-path pluto-desktop/Cargo.toml
```

1. Open **Settings → Connection** and click **Connect** next to **pluto**.
2. In the VM’s **Settings → Model**, choose **Local only** and **llama.cpp**. Set **Server URL** to `http://127.0.0.1:8080`, click **Load models**, and choose `qwen3.5-27b`. You can also enter the model name directly.
3. Click **Save settings**, open **Chat**, and send “Say hello in one sentence.”

Desktop remembers the selected connection. Click **Connect** next to **Standalone** to switch back, or launch with `--vm INSTANCE` or `--standalone` for a one-time override.

Open **Settings → Packages** to search the selected VM’s Alpine repositories. Select a result and click **Install**. The package is available as soon as installation finishes, without a VM restart.

When Pluto requests a package during a Desktop VM chat, click **Install** or **Skip**. Skip applies to that package in the current chat session. To let Pluto install packages without asking in this VM, enable **Auto-approve package installs in VM chat** under **Settings → Approvals**, then click **Save settings**. The setting is off by default and independent of tool auto-approval. Chat package requests require an up-to-date Pluto VM service.

Use **New chat** to start fresh, **Recent chats** to reopen a conversation, or **Archive chat** to move a conversation out of the recent list. Open it under **Archived chats** and click **Restore chat** to continue. Type `/` in the composer to select a skill or MCP tool for the next message.

The VM saves each conversation after its first message. Chats share that VM’s workspace and settings. Update Pluto Desktop and the Pluto service to get the latest chat controls.

If you stop the VM, reopen the model tunnel before chatting. Closing Desktop ends the current turn. Changes a tool already made can persist.

## Use Pluto without Desktop

Run these commands from the repository root on your Mac. Use your VM’s name for `PLUTO_INSTANCE`. Install the VM and configure a model first. For a model running on the Mac, leave its port forward open in another terminal. [Install Pluto VM](#1-install-pluto-vm) · [Configure from Terminal](#configure-from-terminal)

### Start a chat

```sh
export PLUTO_INSTANCE=plutoVM  # The default name is pluto
pluto/vm/vm start
printf '%s\n' '{"type":"history"}' | pluto/vm/vm api
```

A fresh VM returns an empty history. Send a message with `chat_id` set to `null` to start a new chat.

```sh
{
  printf '%s\n' '{"type":"send_chat","chat_id":null,"prompt":"Run pwd using the terminal tool and tell me the working directory."}'
  cat
} | pluto/vm/vm api
```

`cat` keeps the input open so you can answer an approval in the same terminal. With auto-approval or a matching saved approval, the tool can run without a prompt.

### Approve a tool call

1. Wait for an event with `"type":"approval"`. Read its `description` and copy its numeric `id`.
2. Paste the line below into the running command and press Enter. Replace `1` with the event’s ID. To decline, use `false`.
3. Repeat if Pluto asks about another call. The assistant reply appears in a `history` event. When you see `complete` or `error`, press **Control-D** to finish the command.

```json
{"type":"decision","id":1,"accept":true}
```

Use the returned `chat_id` in the next `send_chat` to continue the conversation. Run the same `history` command to look up saved chat IDs.

### Select a skill or MCP tool

List the skills and MCP tools registered in this VM.

```sh
printf '%s\n' '{"type":"list_skills_and_mcp_tools"}' | pluto/vm/vm api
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

Selection applies to this message. Answer tool approvals in the same terminal. If an MCP tool is missing, check the response’s `warnings` for connection errors. If you have no skills or servers configured, add them to the VM’s settings file. [Configure from Terminal](#configure-from-terminal) · [API reference](#api)

## Configure a VM in Desktop

Connect to the instance you want to configure. In **Settings**, the instance name appears above its settings. Changes are saved on that VM and take effect on the next turn. New VMs start with their own settings.

| Section | What you can configure |
| --- | --- |
| **Model** | Local or OpenAI-compatible profile, server URL, model catalog, context limit, token environment variable, and hosted fallbacks. Discovery and fallback checks run inside the VM. |
| **Skills** | Add a folder or `SKILL.md` using an absolute path in the VM. **Import from Mac** copies the entire skill folder, including its bundled scripts, to `/var/lib/pluto-workspace/skills/<name>/`. Choose the folder or its `SKILL.md`, then click **Save settings** to register it. |
| **MCP servers** | Add, edit, or remove local stdio commands and remote HTTP endpoints. Use **Test connection** on the form or **Test** beside a server to view its tools. Both tests run inside the VM. Install local commands and set token variables there. |
| **Tool approvals** | Choose whether calls ask for approval in this VM. |

Click **Save settings** to apply your changes on the next turn. The service reads its settings file for each turn, so saving doesn’t restart the VM. To use these controls with an older install, update both Pluto Desktop and the Pluto service.

If you previously imported a skill as instructions only, import its original folder and save settings to register the workspace copy with its bundled files.

In **Settings → VM runtime**, check the instance status, allocated vCPUs, and allocated memory. While the VM is running and Settings is open, Desktop samples Linux CPU and RAM usage about every three seconds. This shows usage inside the VM and excludes Mac processes such as a host model server. Use **Stop VM** or **Restart VM** while the VM is running, and **Start VM** when it is stopped. Use **Refresh status** to check changes made outside Desktop. Restarting or stopping can close a model tunnel to the Mac. Reopen the tunnel before chatting.

## Other model options

- **Ollama on the Mac.** Use `provider = "ollama"`, `url = "http://127.0.0.1:11434"`, and the exact name of a downloaded model, such as `qwen3:4b`. Run `pluto/vm/vm forward-model 11434`. [Ollama model page](https://ollama.com/library/qwen3:4b)
- **Hosted model.** Set `mode = "open_ai_compatible"` and configure `[models.openai]` with the API URL, model name, and `token_env` if needed. [Set the variable in the VM service](#hosted-models-and-remote-mcp).

### Configure from Terminal

#### Forward a LAN model server to a named VM

If the model server runs on another machine on your LAN, use the SSH config
Lima generates for the target VM. For a VM named `ltm` and a model server at
`192.168.2.69:8080`, run these commands from the repository root on your Mac.
If you still need to create the VM, run `pluto/vm/vm create ltm` first.

```sh
PLUTO_INSTANCE=ltm pluto/vm/vm start &&
  ssh -F "${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}/ltm/ssh.config" -S none -NT \
    -o ExitOnForwardFailure=yes \
    -R 127.0.0.1:8080:192.168.2.69:8080 \
    lima-ltm
```

For another VM name, update `PLUTO_INSTANCE`, the config path, and the
`lima-<instance>` alias. Keep the tunnel running while you use the model.
In the VM's **Settings → Model**, use `http://127.0.0.1:8080` as the server URL
and select the model served by the LAN endpoint. You can also use that URL
in the TOML example below.

#### Model settings in `tools.toml`

To configure a model without Desktop, upload a `tools.toml` file. The `configure` command replaces that file inside the VM. On an existing VM, merge these model settings into your current file first.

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

pluto/vm/vm configure "$pluto_model_config"
```

To apply the file to a named VM, prefix the configure command with
`PLUTO_INSTANCE=ltm`, using your VM's name. Pluto stores the file at
`/var/lib/pluto/tools.toml` inside that VM.

Use VM paths for registered skills and local MCP commands. To try the repo fixtures without Desktop, follow the [file setup commands](#try-the-notes-skill-and-mcp-fixture), then merge these entries into the same TOML file before running `vm configure` again.

```toml
[skills.test-notes]
path = "/var/lib/pluto-workspace/tests/test-notes/SKILL.md"
description = "Search and manage test notes"

[mcp.demo]
transport = "stdio"
command = "python3"
args = ["/var/lib/pluto-workspace/pluto-demo-mcp.py", "stdio"]
```

Save the TOML file, then rerun `pluto/vm/vm configure "$pluto_model_config"` if you used the example file above. Changes take effect on the next turn.

## Environment variables in Pluto VM

### Open a shell in the VM

From the repository root on your Mac, replace `plutoVM` with the instance name shown under **Settings → Connection**. The default name is `pluto`. Lima opens the shell over SSH.

```sh
export PLUTO_INSTANCE=plutoVM
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"
pluto/vm/vm start &&
  limactl shell --workdir=/ "$PLUTO_INSTANCE"
```

For commands you run yourself, export variables in this shell. To load them in future login shells, add the exports to your guest user's `~/.profile`.

### Hosted models and remote MCP

From the repository root on your Mac, replace `plutoVM` with the running instance name shown under **Settings → Connection**. Finish any active Pluto turn before updating a variable. This example assumes the key is already set in your Mac shell.

```sh
export PLUTO_INSTANCE=plutoVM
printf '%s' "$MODEL_API_KEY" | pluto/vm/vm set-env MODEL_API_KEY
```

`set-env` reads a nonempty, single-line value from standard input, saves the export, and restarts the Pluto service. Run the same command with a new value to rotate the key. If the file already has a hand-written export for that variable, the managed export takes precedence.

In the model profile, set **Token environment variable** to `MODEL_API_KEY` (the `token_env` field in TOML). In a remote HTTP MCP profile, set **Bearer token environment variable** to the name you exported for that server. Several profiles in the same VM can reference the same variable.

### Host-side Kokoro narration

If your Boring Parents MCP gateway includes `kokoro__synthesize_narration`, use the existing HTTP gateway entry. Call it with short cues containing a unique ID, text, and a start time in seconds. Heart is the default voice. Save the returned WAV and cue manifest into the VM workflow folder while the Mac gateway is running.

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

For local MCP, use `/usr/local/bin/example-tool-with-env` as the profile's **Launch command**, keep the usual arguments, and select **Test connection**. For terminal tools, ask Pluto to run that launcher with the arguments you need. Updates take effect the next time the launcher runs and persist across VM restarts. Any process running as `pluto-tool` can read the exports file.

## Try the notes skill and MCP fixture

These examples run the repo’s test tools with your configured model. Run the commands from the repository root on your Mac. Set `PLUTO_INSTANCE` to the VM you want to use and keep its model connection available.

```sh
export PLUTO_INSTANCE=plutoVM
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"
pluto/vm/vm start
limactl shell --tty=false --workdir=/ "$PLUTO_INSTANCE" sudo -n apk add --no-progress python3
```

Copy the fixtures into the VM and put the notes files at the paths the skill expects.

```sh
pluto/vm/vm import pluto/tests/test-notes/SKILL.md pluto-demo-SKILL.md
pluto/vm/vm import pluto/tests/test-notes/notes.py pluto-demo-notes.py
pluto/vm/vm import pluto/tests/fixture.py pluto-demo-mcp.py

limactl shell --tty=false --workdir=/ "$PLUTO_INSTANCE" sudo -n -u pluto-tool -- sh -ec '
  cd /var/lib/pluto-workspace
  mkdir -p tests/test-notes
  mv pluto-demo-SKILL.md tests/test-notes/SKILL.md
  mv pluto-demo-notes.py tests/test-notes/notes.py
'
```

1. In Desktop, connect to the same VM. Under **Settings → Skills → Path in VM**, enter `/var/lib/pluto-workspace/tests/test-notes/SKILL.md` and click **Add skill**.
2. Under **MCP servers**, choose **Local process (stdio)**. Enter `demo` as the server name, `python3` as the command, and the following two arguments on separate lines.

   ```text
   /var/lib/pluto-workspace/pluto-demo-mcp.py
   stdio
   ```

3. Click **Add MCP server**, then **Save settings**. Open a new chat and try the prompts below. Approve the tool calls when asked.

| Test | Prompt | Expected result |
| --- | --- | --- |
| Notes skill | Use `test-notes` to create a note titled Shopping with the body Buy milk, then search my test notes for milk. | The search finds Shopping in the sample database. |
| MCP server | Call the `lookup` tool on the `demo` MCP server and report its exact result. | `fixture lookup succeeded` |

## Update Pluto VM

Finish any active chat turn first. The update restarts the Pluto service and keeps the VM disk, workspace, conversation, and model settings. In a Git checkout with a tracking branch, this command fetches and installs the latest upstream source without changing your checkout.

```sh
pluto/vm/vm install --latest
```

To install the version in your current checkout or source archive, run `pluto/vm/vm install`. To install a Linux ARM64 binary you already built, run `pluto/vm/vm setup PATH_TO_BINARY`. Reopen Desktop after updating it from the same source version if needed. If your model tunnel is closed, start it again.

## Build manually from source

Run these commands from the repository root on an Apple Silicon Mac with Lima installed. The build command uses the Lima builder, named `pluto-builder` by default, and writes an Alpine ARM64 executable to the path you give it.

```sh
pluto/vm/vm build target/vm/pluto &&
  pluto/vm/vm setup target/vm/pluto
```

Run only the build command if you just need the binary. To update an existing runtime VM with the setup command, use the same Lima home and instance name. Set `PLUTO_BUILDER` to choose the separate build VM.

## Run and manage a VM

| Task | Command from the repository root |
| --- | --- |
| Start for file transfers or model forwarding | `pluto/vm/vm start` |
| Set or update a [service environment variable](#hosted-models-and-remote-mcp) | `pluto/vm/vm set-env NAME < VALUE_FILE` |
| Import a file as `sales.csv` in the VM | `pluto/vm/vm import sales.csv sales.csv` |
| Export a report Pluto wrote | `pluto/vm/vm export report.csv > report.csv` |
| Upload a whole folder to the VM workspace | `pluto/vm/vm import --folder HOST_FOLDER WORKSPACE_PATH` |
| Upload a skill folder to `skills/SKILL_NAME` | `pluto/vm/vm import --skill HOST_FOLDER SKILL_NAME`, then register it with **Path in VM** |
| Download a workspace folder as a ZIP | `pluto/vm/vm export --folder WORKSPACE_PATH > HOST_ZIP` |
| Stop the VM | `pluto/vm/vm stop` |

See [Copy whole folders between Mac and VM](#copy-whole-folders-between-mac-and-vm) for setup and examples.

Setup copies earlier OpenRC settings to `/etc/conf.d/pluto` if that file is absent.

## Name or rename a VM

To create a new instance called `plutoVM`, open **New VM** in Desktop and enter the name. You can set the vCPU count, RAM, and disk size before clicking **Create VM**. The defaults are 2 vCPUs, 2 GiB of RAM, and a 4 GiB disk. The local memory model requires at least 2 GiB of VM RAM; existing VMs retain their allocation and must be resized before enabling STM or LTM if they are below 2 GiB.

From the repository root, run `pluto/vm/vm create plutoVM` for the defaults, or pass resource overrides. The CLI takes RAM and disk sizes in GiB.

```sh
pluto/vm/vm create plutoVM --cpus=4 --memory=2 --disk=16
```

Both flows refuse an existing name. Each new instance gets its own disk, chat history, and model settings.

The install and setup commands reuse the Lima instance selected by `PLUTO_INSTANCE` (default `pluto`). If that name belongs to an Ubuntu or other non-Alpine guest, create a new Pluto VM with an unused name and select it in Desktop. Use that name in `PLUTO_INSTANCE` for subsequent Terminal installs and updates.

To rename the existing `pluto` instance and keep its disk, finish any active turn and run these commands from the repository root.

```sh
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"
limactl stop pluto &&
  limactl rename --tty=false pluto plutoVM &&
  export PLUTO_INSTANCE=plutoVM &&
  pluto/vm/vm start
```

Use `PLUTO_INSTANCE=plutoVM` for future CLI commands, including updates and model forwarding. In Desktop, select `plutoVM` under **Settings → Connection**, or launch with `--vm plutoVM`. [Lima rename reference](https://lima-vm.io/docs/reference/limactl_rename/)

Keep `PLUTO_LIMA_HOME` the same to use the existing storage location. Set `PLUTO_BUILDER` to reuse a differently named builder with `vm install` or `vm build`. [VM defaults](lima.yaml)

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
| `/etc/conf.d/pluto` | Service environment file. VM setup creates it with root ownership and mode `0600`. Update variables with [`vm set-env`](#hosted-models-and-remote-mcp). |
| `/run/pluto/api.sock` | Private Unix socket Pluto Desktop and `vm api` reach over SSH. |

For startup problems, run `rc-service pluto status` as root inside the VM. For turn problems, check the diagnostics log.

### Standalone on the Mac

| Path | Contents |
| --- | --- |
| `~/Library/Application Support/pluto/tools.toml` | Default Standalone settings. `PLUTO_CONFIG` can override the location. |
| Workspace selected in Standalone settings | Folder where Pluto runs tools on your Mac. It defaults to the working directory at launch. |
| `~/Applications/Pluto.app` | Pluto Desktop app installed by the repo’s Mac installer. The same app can connect to a VM. |

Lima stores each VM’s disk on the Mac, usually at `~/.pluto-lima/<instance>/disk`. When `PLUTO_LIMA_HOME` is set, Lima uses that directory for Pluto VM instances. Each instance has its own workspace, settings, and chats, which persist through restarts and updates. [Lima instance storage](https://lima-vm.io/docs/dev/internals/)

Pluto VM uses 2 CPUs, 2 GiB RAM, and a sparse 4 GiB disk by default. It has outbound networking. Lima disables shared mounts, automatic port forwards, and the host-loopback alias. Terminal commands and local stdio MCP servers run under a separate account with a clean environment. They can reach the explicitly forwarded model port.

## Copy whole folders between Mac and VM

In Pluto Desktop, connect to a VM and open **Files**. Open a workspace folder to browse its contents. Choose **New Folder** to create a folder in the current location. **Import File** and **Import Folder** copy from your Mac into the open folder. Select a file or folder and choose **Export Selected** to save it on your Mac. Folder exports are ZIPs.

Choose **Remove Selected** to permanently remove a file or folder from the VM workspace. The confirmation shows the VM and item path. Removing a folder also removes its contents.

Run these commands from the repository root on your Mac. Replace `plutoVM` with the instance name in **Settings → Connection**. The default instance name is `pluto`. Start the VM if it’s stopped.

```sh
export PLUTO_INSTANCE=plutoVM
pluto/vm/vm start
```

New VM installs include `zip` and `unzip`. If a folder export reports that `zip` is missing, run this one-time setup for that VM, then retry the export.

```sh
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"
limactl shell --tty=false --workdir=/ "$PLUTO_INSTANCE" \
  sudo -n apk add --no-progress zip unzip
```

### Upload a folder from Mac to VM

Pass a folder on your Mac and its destination in the VM. For both import and export, you can use a folder name, a path relative to `/var/lib/pluto-workspace/`, or the full path inside that workspace. Quote paths that contain spaces. Use paths without `..`.

```sh
pluto/vm/vm import --folder "$HOME/Documents/My Project" "projects/My Project"
```

The result is `/var/lib/pluto-workspace/projects/My Project/`. You can also pass that full path as the destination. Pluto uploads a temporary ZIP and unpacks it as `pluto-tool`. It creates missing parent folders and requires a new destination folder. Hidden files, empty subfolders, and symbolic links are included.

### Download a folder from VM to Mac

Pass the folder’s workspace path and redirect the ZIP to a file on your Mac. The archive starts at the selected folder, so in this example it contains `My Project/` and its contents. Use a fresh ZIP filename to keep an earlier download because `>` overwrites the file at that path.

```sh
pluto/vm/vm export --folder "/var/lib/pluto-workspace/projects/My Project" > "$HOME/Downloads/my-project.zip"
```

Use `unzip -l` to list the archive contents whenever you want to check the download. When you’re ready to unpack it, `unzip -n` keeps existing files at the destination.

```sh
unzip -l "$HOME/Downloads/my-project.zip"
unzip -n "$HOME/Downloads/my-project.zip" -d "$HOME/Downloads"
```

For an existing ZIP file, use the [single-file commands](#run-and-manage-a-vm). For a folder outside the Pluto workspace that your Lima guest login can read, stream its ZIP from a guest shell.

```sh
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"
vm_folder='/path/inside/the/vm/My Project'
limactl shell --tty=false --workdir=/ "$PLUTO_INSTANCE" sh -ec '
  staging=$(mktemp -d)
  trap '\''rm -rf -- "$staging"'\'' EXIT
  cd "$(dirname "$1")"
  zip -qry -MM "$staging/folder.zip" "./$(basename "$1")"
  cat "$staging/folder.zip"
' sh "$vm_folder" > "$HOME/Downloads/my-project.zip"
```

## API

`pluto/vm/vm api` relays newline-delimited JSON over SSH to Pluto’s private Unix socket. Use one connection per request.

| Action | Message |
| --- | --- |
| Read the latest conversation and list saved chats | `{"type":"history"}` |
| Open a saved or archived chat | `{"type":"open_chat","chat_id":"…"}` |
| Archive or restore a chat | `{"type":"move_chat","chat_id":"…","archive":true}`. Use `false` to restore. |
| Send to a saved chat or start a fresh one | `{"type":"send_chat","chat_id":"…","prompt":"…"}`. Use `null` for a fresh chat. |
| List registered skills and discover MCP tools | `{"type":"list_skills_and_mcp_tools"}` returns `skills_and_mcp_tools`. |
| Read thinking options and context limits for the configured model | `{"type":"model_capabilities"}` |
| List or forget a saved approval | `{"type":"saved_approvals"}` or `{"type":"forget_approval","rule":{…}}` with a returned rule. |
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

In Pluto Desktop, connect to the VM and open **Background jobs**. Choose **New run**, give it a short ID such as `weekly-notes`, and describe what Pluto should do. Choose **Run now in background** to save and start it, or use **Schedule runs** to save it for later. **Save goal** keeps the goal available for later use. Pick a saved goal from the menu to edit or run it again.

Select a run to see its latest status, result, and run ID. **Stop run** cancels a queued or running job. Actions that already completed can still have effects in the guest or a connected service. Desktop refreshes the list while the page is open. The VM keeps the runs and results on its disk, so reopening Desktop shows work started while you were away.

Choose **Continue in Chat** on any finished run, including a scheduled run, to open a conversation with the original prompt and the result or final status. Opening the same run again returns to the same conversation. Choose **Open goal in Chat** to start a new draft from the goal editor.

Each run executes one agent turn with the VM’s model and tool settings. Saved approval rules and **Auto-approve tool calls** apply. Calls requiring an interactive approval are declined. Two runs can execute concurrently per VM, and additional runs wait in the queue. After a service restart, queued runs are picked up again and previously active runs show **Interrupted**. Check those results and any tool effects before starting another run.

### Schedule a saved goal

On **New run** or a saved goal, turn on **Schedule runs**. Choose **One time** and enter a date and time, or choose **Recurring** and pick the time and weekdays. Select all seven days for a daily run. **Save schedule** saves the goal and applies the schedule. Turn off **Schedule runs** and save to stop future starts. Each goal can have one Desktop-managed schedule.

The VM runs in UTC. Desktop shows timestamps on your Mac’s clock. A one-time schedule uses the Mac’s time zone when you enter it and keeps the selected instant when you travel. A recurring schedule saves the Mac’s named time zone when you create it and keeps the same wall-clock time in that zone. A recurring time skipped by a daylight-saving transition does not run that day. A repeated time runs on its first occurrence.

BusyBox cron submits scheduled goals through the same service used by **Run now in background**. Pluto manages its own entries in the `pluto-api` crontab and preserves manual entries. An upgrade carries the previous guest time zone forward for existing Pluto recurring schedules and keeps existing one-time instants. Manual cron entries now use UTC. Update Desktop and the VM service together. [Desktop updates](../../docs/installation.md#update-the-mac-app) · [VM updates](#update-pluto-vm) · [VM architecture](../../docs/architecture.md)

Recurring submissions for the same goal and UTC minute are deduplicated. If that goal is already queued or running, the occurrence shows **Skipped**. When the VM is off, recurring runs resume at the next scheduled time after boot. An overdue one-time run queues on the next cron tick after startup. Pluto removes its trigger after saving the run.

### Run a saved goal through the API

Save and submit a prompt by ID. A submitted run keeps the prompt as it was when queued.

```sh
printf '%s\n' '{"type":"save_goal","goal_id":"notes","prompt":"Summarize the Markdown files in the workspace."}' | pluto/vm/vm api
printf '%s\n' '{"type":"submit_goal","goal_id":"notes"}' | pluto/vm/vm api
```

The second request returns a `goal_run` event containing the queued run ID. Use `{"type":"goal_run","run_id":"…"}` for a single run, `{"type":"background_jobs"}` to list saved goal IDs and runs, `{"type":"saved_goal","goal_id":"notes"}` to read the saved prompt, or `{"type":"cancel_goal_run","run_id":"…"}` to stop a run. The job store lives under `/var/lib/pluto/autopilot`. [Foundation architecture](../../research/AUTONOMOUS_RESEARCH.md#implemented-alpine-foundation)

Use `{"type":"continue_goal_run","run_id":"…"}` to open a finished run as a chat. The request returns a `history` event with the chat ID for follow-up messages.

Use `{"type":"goal_schedule","goal_id":"notes"}` to read a schedule and the VM time zone. This example schedules the goal at 09:00 Berlin time on Mondays and Fridays.

```json
{"type":"save_goal_schedule","goal_id":"notes","schedule":{"hour":9,"minute":0,"weekdays":["Mon","Fri"],"timezone":"Europe/Berlin"}}
```

Use an empty `weekdays` list for every day. The recurring `timezone` is an IANA name and defaults to UTC. Set `schedule` to `null` to disable the managed schedule.

For a one-time schedule, use a future UTC instant such as `{"utc_at":"2030-05-20T07:00:00Z"}` as the `schedule` value. The `background_jobs` response includes the VM’s current UTC time in `vm_time`.

## Verify

The smoke test replaces the model configuration and imports files. Use a disposable VM.

```sh
export PLUTO_INSTANCE=pluto-smoke
pluto/vm/vm install
python3 -B pluto/tests/vm_smoke.py
pluto/vm/vm stop
```

The fixture checks folder transfers, model settings, skill and MCP selection, tool accounts, context usage, approval decisions, cron submissions, and terminal child cancellation. A cold restart verifies the saved report, recent and archived chats, saved approvals, and stored background job results. Run the [Desktop tests](../../DEVELOPMENT.md#verify-a-change) for the shared controls.

## Long-term memory database

VM provisioning installs Alpine's `sqlite` package, which provides the `sqlite3`
CLI. The LTM database is stored at `/var/lib/pluto/ltm_store.sqlite`. To inspect
it, replace `pluto` below with the Lima instance name:

```sh
limactl shell pluto sudo -u pluto-api sqlite3 /var/lib/pluto/ltm_store.sqlite
```

Useful commands at the SQLite prompt include `.tables`, `.schema ltm_facts`, and
SQL queries such as `SELECT fact_id, fact_key, content FROM ltm_facts LIMIT 20;`.
The `vm install` and `vm setup` flows both run the shared provisioning script, so
the CLI is installed on new VMs and added when an existing VM is updated.

## Short-term memory

VM chat short-term memory is off by default. Update the VM's Pluto installation
to get automatic provisioning. Then enable **Short-term memory** in the VM's
**Settings → Model** and save. Pluto allows up to 1,000 tokens of rendered
STM, counted with the local memory model's tokenizer.

The first enable provisions Alpine's `llama-server` and `llama.cpp-cpu` packages
and downloads the pinned 696 MB LFM2.5-1.2B-Instruct QAD Q4_0 checkpoint. Pluto verifies
the SHA-256 before caching the model in `/var/lib/pluto/memory`. It starts the
server as the Pluto service account on guest loopback at `127.0.0.1:18092`, using
one CPU inference thread and a 4,096-token context. This setup runs in the
background and needs guest network access on the first install. Lima port
forwarding is unnecessary.

To check the endpoint after setup, run:

```sh
limactl shell --workdir=/ pluto curl -fsS http://127.0.0.1:18092/health
```

Replace `pluto` with the VM instance name if needed. If you have a manually started
server on that port, stop it before using the managed server. The updater
reports setup failures in the Pluto service log and the worker retries on
subsequent chat activity. Chat continues using available history while setup
runs.

Disabling STM stops the managed server and clears the RAM snapshots. The
downloaded packages and verified model stay available. A VM restart starts
the server again if STM is enabled, and the saved transcript remains the
source for rebuilding the summaries.

## Memory Explorer

Memory Explorer is served by Pluto on guest loopback at `127.0.0.1:18093`.
The outer ring opens the complete archive. Related topics sit around the clock.
Select a topic to see its current memory, earlier versions, and the original
messages or tool results linked as evidence. Older details remain inspectable
after they drop out of routine recall. Search also exposes legacy facts from
before the clock upgrade.

Update an existing VM from this checkout, then start the temporary SSH tunnel:

```sh
PLUTO_INSTANCE=pluto pluto/vm/vm install
PLUTO_INSTANCE=pluto pluto/vm/vm memory-ui
```

Replace `pluto` with the VM name. After the tunnel connects, open
`http://127.0.0.1:18093` in the Mac browser. Leave the command running while
using the page; press Ctrl-C to close the tunnel. The web server only listens
inside the VM on loopback; the SSH tunnel binds to host loopback. If host port
18093 is already in use, pass another host port, such as
`pluto/vm/vm memory-ui 18193`.

The explorer reads the same SQLite memory store as `recall_memory`. Newly
indexed messages and extracted facts appear after the next refresh. The source
archive shows saved message and tool-result records; long records can be paged
through in the detail view. Search uses SQLite full-text indexes and does not
make an LLM inference call.

Open **Memory logs** in the explorer to search STM and LTM events across chats
and goal runs. The page reads the current and previous VM diagnostics files.
Filter to failures and retries, then expand an event to inspect its JSON.
Search by chat ID or source reference to follow related events. **Refresh**
reloads the newest matching events. Memory Explorer shows the current LTM
state and how many source chunks in the active batch have been checked.
Use **Clear memory logs** to remove memory events from current and rotated
logs. Saved memories, source records, and unrelated diagnostics are preserved.

STM tokenization and completion calls and LTM extraction attempts record their
raw request and response bodies in the VM logs alongside the token metrics.
Choose **Model inputs and outputs** and expand an event to read the decoded
prompt or generated text. STM completion requests use token IDs directly.
Open **Raw HTTP body** to inspect the original JSON, output constraints, or
an error response. **Show events for this call** finds the input, output,
and any recorded request failure for newer calls.
Use **Retry pending LTM source** in a chat’s Desktop Diagnostics to request a
retry for a saved chat with pending LTM work. Earlier events only have the
details saved when they were written.

### Background jobs and schedules

When STM is enabled, manual, one-time, and recurring goal runs use the latest
published shared summary at startup. After a run saves its outcome, the memory
worker can summarize its prompt, result, and recorded tool activity. Each run
has a `job-<run-id>` bookmark. **Continue in Chat** uses the same ID, so a run
already covered by STM can continue from its existing bookmark.

### Memory diagnostics

Open a VM chat's **Diagnostics** to see whether the memory server is
**Disabled**, **Setting up or starting**, **Running**, or **Unavailable**.
Expand **Current short-term memory** to read the shared summary and inspect the
active chat's bookmark or the full bookmark map. Use **Refresh** to check again.
A new chat can read the published summary before it contributes any events.

Choose **Memory diagnostics** in the event filter and **All messages** to follow
updates across turns.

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
main-model requests. [Memory harness architecture](../../docs/architecture.md#memory-harness)
