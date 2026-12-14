"""Run against a disposable, provisioned Pluto Lima VM."""
import json
import os
import signal
import subprocess
import tempfile
import threading
import time
from datetime import datetime, timedelta, timezone
from http.server import ThreadingHTTPServer
from pathlib import Path
from zipfile import ZipFile
from zoneinfo import ZoneInfo

from fixture import Handler, tool_call

VM = os.environ.get("PLUTO_CLI") or Path(__file__).resolve().parents[1] / "vm" / "plutovm"
REPORT = "category,total\nbooks,25\n"
PROMPT = "Summarize vm-smoke.csv and save vm-smoke-report.csv"
ANSWER = "Saved vm-smoke-report.csv with a books total of 25."
FOLLOWUP = "Which report did you save?"
RECALL = "I saved vm-smoke-report.csv."
NEW_PROMPT = "Start a separate conversation."
NEW_ANSWER = "This chat started with an empty history."
JOB_FOLLOWUP = "What did the background run report?"
JOB_RECALL = "It reported that the chat started with an empty history."
CANCEL_PROMPT = "Start the process cancellation fixture."
CHILD_PID = "/var/lib/pluto-workspace/vm-smoke-child.pid"
SKILL_NAME = "vm-smoke-skill"
SKILL_DIR = f"/var/lib/pluto-workspace/skills/{SKILL_NAME}"

REPORT_SCRIPT = """#!/bin/sh
set -eu
test "$(uname -s)" = Linux
test "$(id -un)" = pluto-tool
test ! -r /var/lib/pluto/tools.toml
test ! -x /run/pluto
awk -F, 'NR > 1 { total += $2 } END { printf "category,total\\nbooks,%d\\n", total }' vm-smoke.csv > vm-smoke-report.csv
cat vm-smoke-report.csv
"""

MCP = """#!/bin/sh
while IFS= read -r request; do
    id=$(printf '%s' "$request" | sed -n 's/.*"id":[[:space:]]*\\([0-9][0-9]*\\).*/\\1/p')
    [ -n "$id" ] || continue
    case "$request" in
        *'"initialize"'*)
            version=$(printf '%s' "$request" | sed -n 's/.*"protocolVersion":[[:space:]]*"\\([^"]*\\)".*/\\1/p')
            result=$(printf '{"protocolVersion":"%s","capabilities":{"tools":{}},"serverInfo":{"name":"smoke","version":"1"}}' "$version")
            ;;
        *'"tools/list"'*)
            result='{"tools":[{"name":"vm_user","description":"Read the VM tool account","inputSchema":{"type":"object"}}]}'
            ;;
        *'"tools/call"'*)
            result=$(printf '{"content":[{"type":"text","text":"%s in %s"}]}' "$(id -un)" "$(pwd)")
            ;;
        *) exit 1 ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\\n' "$id" "$result"
done
"""


def response(content):
    return {"choices": [{"message": {"role": "assistant", "content": content}}],
            "usage": {"prompt_tokens": 47, "completion_tokens": 11}}


class Model(Handler):
    def do_GET(self):
        assert self.path == "/v1/models"
        self.respond({"data": [{"id": "updated-vm-fixture", "context_length": 32768},
                               {"id": "another-model"}, {"id": "another-model"}]})

    def do_POST(self):
        if self.path == "/mcp":
            return super().do_POST()
        assert self.path == "/v1/chat/completions"
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert request["model"] == "updated-vm-fixture"
        messages = request["messages"]
        latest = [message["content"] for message in messages if message["role"] == "user"][-1]
        if latest == CANCEL_PROMPT:
            self.respond(tool_call(0, "terminal", {
                "command": "/bin/sh",
                "args": ["-ec", f'sleep 120 & echo "$!" > {CHILD_PID}; wait'],
            }))
            return
        if latest == NEW_PROMPT:
            assert [(message["role"], message["content"]) for message in messages
                    if message["role"] in ("user", "assistant")] == [("user", NEW_PROMPT)]
            self.respond(response(NEW_ANSWER))
            return
        if latest == FOLLOWUP:
            assert [message["content"] for message in messages[-3:]] == [PROMPT, ANSWER, FOLLOWUP]
            self.respond(response(RECALL))
            return
        if latest == JOB_FOLLOWUP:
            assert [message["content"] for message in messages[-3:]] == [NEW_PROMPT, NEW_ANSWER, JOB_FOLLOWUP]
            self.respond(response(JOB_RECALL))
            return
        assert latest == PROMPT
        pos = max(index for index, message in enumerate(messages) if message["role"] == "user")
        clock = dict(line.split(": ", 1) for line in messages[0]["content"].splitlines()
                     if line.startswith(("Current local date and time: ", "Local time zone: ")))
        assert clock["Local time zone"] == "Europe/Berlin"
        local_now = datetime.fromisoformat(clock["Current local date and time"])
        berlin_now = datetime.now(ZoneInfo("Europe/Berlin"))
        assert local_now.utcoffset() == berlin_now.utcoffset()
        assert abs(local_now - berlin_now) < timedelta(minutes=1)
        assert "The user selected these MCP tools for this turn" in messages[0]["content"]
        skill = next(message for message in messages if message.get("tool_call_id") == "call_pluto_selected_skill_0")
        installed = skill["content"].splitlines()[0].removeprefix("Skill directory: ")
        assert installed == SKILL_DIR
        assert "Run scripts/report.sh" in skill["content"]
        results = [message["content"] for message in messages[pos:]
                   if message["role"] == "tool" and message is not skill]
        if not results:
            self.respond(tool_call(0, "terminal", {
                "command": f"{installed}/scripts/report.sh",
                "args": [],
            }))
            return
        terminal = json.loads(results[0])
        assert terminal["exit_code"] == 0 and terminal["stdout"] == REPORT, terminal
        if len(results) == 1:
            alias = next(tool["function"]["name"] for tool in request["tools"]
                         if tool["function"]["name"].endswith("_smoke_vm_user"))
            self.respond(tool_call(1, alias, {}))
            return
        assert "pluto-tool in /var/lib/pluto-workspace" in results[1], results[1]
        if len(results) == 2:
            self.respond(tool_call(2, "terminal", {
                "command": "touch", "args": ["vm-smoke-declined"],
            }))
            return
        assert len(results) == 3 and "user declined" in results[2], results
        self.respond(response(ANSWER))


def vm(*args, **kwargs):
    return subprocess.run([VM, *args], check=True, **kwargs)


def api(request, approvals=(), updates=None):
    approvals = iter(approvals)
    history = None
    chats = None
    with subprocess.Popen([VM, "api"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        def send(message):
            child.stdin.write(json.dumps(message) + "\n")
            child.stdin.flush()

        send(request)
        for line in child.stdout:
            event = json.loads(line)
            kind = event["type"]
            if kind == "approval":
                answer = next(approvals)
                decision = {"type": "decision", "id": event["id"]}
                if isinstance(answer, str):
                    assert event.get("rule")
                    decision.update(accept=True, remember=answer)
                else:
                    decision["accept"] = answer
                send(decision)
            elif updates is not None and ("update" in event or "activity" in event):
                updates.append(event.get("update") or event["activity"])
            elif kind == "history":
                history = event
                chats = event.get("chats", chats)
            elif kind == "error":
                raise AssertionError(event["message"])
            elif kind == "complete":
                assert next(approvals, None) is None
                assert history is not None
                assert child.wait(timeout=10) == 0
                return history.get("chat_id"), history["history"]["messages"], chats
        raise AssertionError("API disconnected before completing the request")


def first_response(request, expected="model_settings"):
    response = vm("api", input=json.dumps(request) + "\n", capture_output=True, text=True)
    events = [json.loads(line) for line in response.stdout.splitlines()]
    assert events[0]["type"] == expected, events
    return events[0]


def guest(*args, **kwargs):
    env = dict(os.environ, LIMA_HOME=os.environ.get("PLUTO_LIMA_HOME", str(Path.home() / ".pluto-lima")))
    instance = env.get("PLUTO_INSTANCE", env.get("PLUTO_MACHINE", "pluto"))
    return subprocess.run(["limactl", "shell", "--tty=false", "--workdir=/", instance, *args],
                          env=env, **kwargs)


def eventually(check, seconds=15):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        result = check()
        if result:
            return result
        time.sleep(1)
    raise AssertionError("Timed out waiting for VM goal fixture")


def verify_goal_runs(suffix):
    goal_id = f"smoke-{suffix}"
    once_id = f"once-{suffix}"
    first_response({"type": "save_goal", "goal_id": goal_id, "prompt": NEW_PROMPT}, "complete")
    first_response({"type": "save_goal", "goal_id": once_id, "prompt": NEW_PROMPT}, "complete")
    crontab = ("sudo", "-n", "crontab", "-u", "pluto-api")
    guest("sudo", "-n", "rc-service", "crond", "status", check=True, capture_output=True)
    previous = guest(*crontab, "-l", text=True, capture_output=True)

    def schedule(id=goal_id):
        return first_response({"type": "goal_schedule", "goal_id": id}, "goal_schedule")["schedule"]

    def save_schedule(value, id=goal_id):
        return first_response({"type": "save_goal_schedule", "goal_id": id, "schedule": value},
                              "goal_schedule")["schedule"]

    def status(run):
        return first_response({"type": "goal_run", "run_id": run}, "goal_run")

    assert schedule() is None
    manual = previous.stdout + "# Smoke test manual entry\n0 0 * * * /bin/true\n"
    try:
        guest(*crontab, "-", input=manual, text=True, check=True)
        weekly = {"hour": 9, "minute": 15, "weekdays": ["Mon", "Fri"], "timezone": "Europe/Berlin"}
        assert save_schedule(weekly) == weekly and schedule() == weekly

        guest_now = int(guest("date", "+%s", check=True, capture_output=True, text=True).stdout)
        jobs = first_response({"type": "background_jobs"}, "background_jobs")
        vm_time = datetime.fromisoformat(jobs["vm_time"])
        assert vm_time.utcoffset() == timedelta(0) and abs(vm_time.timestamp() - guest_now) < 15, jobs
        assert guest("date", "+%z", check=True, capture_output=True, text=True).stdout.strip() == "+0000"
        occurrence = (guest_now + 70) // 60
        utc_at = datetime.fromtimestamp(occurrence * 60, timezone.utc)
        zone = ZoneInfo("Asia/Kathmandu")
        local_at = utc_at.astimezone(zone)
        daily = {"hour": local_at.hour, "minute": local_at.minute, "weekdays": [], "timezone": zone.key}
        assert save_schedule(daily) == daily and schedule() == daily
        run_id = f"cron-{goal_id}-{occurrence}"
        one_time = {"utc_at": utc_at.isoformat().replace("+00:00", "Z")}
        assert save_schedule(one_time, once_id) == one_time and schedule(once_id) == one_time
        once_run_id = f"once-{once_id}-{occurrence * 60}"

        def completed_run():
            jobs = first_response({"type": "background_jobs"}, "background_jobs")
            completed_ids = {run["run_id"] for run in jobs["runs"] if run["state"] == "complete"}
            if {run_id, once_run_id} <= completed_ids:
                return status(run_id)

        completed = eventually(completed_run, 95)
        assert completed["outcome"] == NEW_ANSWER, completed
        assert status(once_run_id)["outcome"] == NEW_ANSWER
        assert schedule(once_id) is None
        first_response({"type": "fire_one_time_goal", "goal_id": once_id, "due": occurrence * 60}, "complete")
        jobs = first_response({"type": "background_jobs"}, "background_jobs")
        assert [run["run_id"] for run in jobs["runs"] if run["goal_id"] == once_id] == [once_run_id]
        assert save_schedule(None) is None and schedule() is None
        assert guest(*crontab, "-l", text=True, check=True, capture_output=True).stdout == manual
    finally:
        if previous.returncode == 0:
            guest(*crontab, "-", input=previous.stdout, text=True, check=True)
        else:
            guest(*crontab, "-r", check=True)
    duplicate = first_response({"type": "submit_goal", "goal_id": goal_id,
                                "scheduled_minute": occurrence}, "goal_run")
    assert duplicate == completed, duplicate

    first_response({"type": "save_goal", "goal_id": goal_id, "prompt": CANCEL_PROMPT}, "complete")
    previous_vm = first_response({"type": "vm_settings"}, "vm_settings")["settings"]
    approved = dict(previous_vm, auto_approve_tools=True)
    first_response({"type": "save_vm_settings", "previous": previous_vm, "settings": approved}, "vm_settings")
    guest("sudo", "-n", "rm", "-f", CHILD_PID, check=True)
    active = first_response({"type": "submit_goal", "goal_id": goal_id}, "goal_run")["run_id"]
    try:
        child_pid = eventually(lambda: guest("sudo", "-n", "cat", CHILD_PID, capture_output=True,
                                             text=True).stdout.strip())
        assert child_pid.isdecimal(), child_pid
        proc_file = f"/proc/{child_pid}/stat"

        def child_running():
            stat = guest("cat", proc_file, capture_output=True, text=True)
            return stat.returncode == 0 and stat.stdout.rsplit(") ", 1)[1].split()[0] != "Z"

        assert child_running()
        assert status(active)["state"] == "running"
        cancelled = first_response({"type": "cancel_goal_run", "run_id": active}, "goal_run")
        assert cancelled["state"] == "cancelled", cancelled
        eventually(lambda: not child_running())
    finally:
        first_response({"type": "cancel_goal_run", "run_id": active}, "goal_run")
        first_response({"type": "save_vm_settings", "previous": approved, "settings": previous_vm}, "vm_settings")
    print("VM local clock, one-time and recurring cron, deduplication, and terminal child cancellation passed.", flush=True)
    return completed


def smoke():
    with tempfile.TemporaryDirectory() as directory, ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        threading.Thread(target=model.serve_forever, daemon=True).start()
        port = str(model.server_port)
        directory = Path(directory)
        csv = directory / "input.csv"
        csv.write_text("category,amount\nbooks,10\nbooks,15\n")
        mcp = directory / "fixture.sh"
        mcp.write_text(MCP)
        config = directory / "tools.toml"
        config.write_text(f"""
[models]
mode = "open_ai_compatible"
[models.openai]
url = "http://127.0.0.1:{port}/v1"
name = "vm-fixture"
""")
        vm("start")
        folder = directory / "source folder"
        (folder / "empty").mkdir(parents=True)
        (folder / ".hidden").write_bytes(b"folder transfer\n")
        (folder / "link").symlink_to(".hidden")
        (folder / "outside").symlink_to("/tmp")
        workspace_name = f"Smoke's folder {directory.name}"
        relative = f"{workspace_name}/projects/Project One"
        absolute = f"/var/lib/pluto-workspace/{workspace_name}/archive/Project Two"
        for destination, export_path, name in (
            (relative, f"/var/lib/pluto-workspace/{relative}/", "Project One"),
            (absolute, f"{workspace_name}/archive/Project Two", "Project Two"),
        ):
            vm("import", "--folder", folder, destination)
            archive = directory / f"{name}.zip"
            with archive.open("wb") as output:
                vm("export", "--folder", export_path, stdout=output)
            with ZipFile(archive) as exported:
                assert exported.read(f"{name}/.hidden") == b"folder transfer\n"
                assert exported.getinfo(f"{name}/empty/").is_dir()
                assert exported.read(f"{name}/link") == b".hidden"
        for command in (("import", "--folder", folder), ("export", "--folder")):
            escape = subprocess.run([VM, *command, f"{relative}/outside/escape"], capture_output=True)
            assert escape.returncode != 0 and b"outside the workspace" in escape.stderr, escape.stderr
        items = vm("list-files", relative, capture_output=True).stdout.split(b"\0")
        assert items.pop() == b""
        assert set(zip(items[::2], items[1::2], strict=True)) == {
            (b"d", b"empty"), (b"f", b".hidden"),
        }
        file_path = f"{relative}/Report with spaces.csv"
        vm("import", "--path", csv, file_path)
        assert vm("export", "--path", file_path, capture_output=True).stdout == csv.read_bytes()
        duplicate = subprocess.run([VM, "import", "--path", mcp, file_path], capture_output=True)
        assert duplicate.returncode != 0
        assert vm("export", "--path", file_path, capture_output=True).stdout == csv.read_bytes()
        for option, path in (
            ("--file", relative),
            ("--folder", file_path),
            ("--folder", f"{relative}/outside"),
            ("--folder", f"{relative}/outside/anything"),
            ("--folder", "/var/lib/pluto-workspace/"),
        ):
            rejected = subprocess.run([VM, "remove", option, path], capture_output=True)
            assert rejected.returncode != 0, path
        vm("remove", "--file", file_path)
        assert b"Report with spaces.csv" not in vm("list-files", relative, capture_output=True).stdout
        vm("remove", "--folder", relative)
        assert b"Project One" not in vm("list-files", f"{workspace_name}/projects", capture_output=True).stdout
        assert b"Project Two" in vm("list-files", f"{workspace_name}/archive", capture_output=True).stdout
        vm("configure", config)
        previous = first_response({"type": "model_settings"})["models"]
        models = {**previous, "openai": {**previous["openai"], "name": "updated-vm-fixture"}}
        update = {"type": "save_model_settings", "previous": previous, "models": models}
        assert first_response(update)["models"] == models
        assert "Reload" in first_response(update, expected="error")["message"]
        bundle = directory / "report skill"
        bundle.mkdir(mode=0o700)
        instructions = bundle / "SKILL.md"
        instructions.write_text(f"---\nname: {SKILL_NAME}\ndescription: Summarize the report\n---\nRun scripts/report.sh.\n")
        instructions.chmod(0o600)
        script = bundle / "scripts" / "report.sh"
        script.parent.mkdir()
        script.write_text(REPORT_SCRIPT)
        script.chmod(0o700)
        vm("import", "--skill", bundle, SKILL_NAME)
        duplicate = subprocess.run([VM, "import", "--skill", bundle, SKILL_NAME], capture_output=True)
        assert duplicate.returncode != 0
        skill = first_response({"type": "inspect_skill", "path": f"{SKILL_DIR}/SKILL.md"}, expected="skill")
        assert skill["name"] == SKILL_NAME and skill["skill"]["path"] == f"{SKILL_DIR}/SKILL.md"
        before = first_response({"type": "vm_settings"}, expected="vm_settings")["settings"]
        fallback = {"url": models["openai"]["url"], "model": "updated-vm-fixture",
                    "token_env": "", "context_limit": 0, "verified_tools": False, "free_open": True}
        settings = {**before,
                    "model_fallbacks": {"enabled": False, "models": [fallback]},
                    "skills": {skill["name"]: skill["skill"]},
                    "mcp": {"smoke": {"transport": "stdio", "command": "/bin/sh", "args": ["vm-smoke-mcp.sh"]}}}
        save = {"type": "save_vm_settings", "previous": before, "settings": settings}
        assert first_response(save, expected="vm_settings")["settings"] == settings
        assert "Reload" in first_response(save, expected="error")["message"]
        vm("import", csv, "vm-smoke.csv")
        vm("import", mcp, "vm-smoke-mcp.sh")
        stdio = {"transport": "stdio", "command": "/bin/sh", "args": ["-ec",
                 'test "$(id -un)" = pluto-tool; test "$(pwd)" = /var/lib/pluto-workspace; exec /bin/sh vm-smoke-mcp.sh']}
        assert first_response({"type": "test_mcp", "server": stdio}, expected="mcp_tools")["names"] == ["vm_user"]
        with subprocess.Popen([VM, "forward-model", port]) as tunnel:
            try:
                time.sleep(1)
                assert tunnel.poll() is None, "Model tunnel exited"
                http = {"transport": "http", "url": f"http://127.0.0.1:{port}/mcp"}
                assert first_response({"type": "test_mcp", "server": http}, expected="mcp_tools")["names"] == ["lookup"]
                catalog = first_response({"type": "list_models", "mode": "open_ai_compatible", "profile": models["openai"]}, expected="models")
                assert catalog["names"] == ["another-model", "updated-vm-fixture"]
                metadata = first_response({"type": "check_fallback_model", "model": fallback}, expected="fallback_model_metadata")
                assert metadata["metadata"]["context_window"] == 32768
                capabilities = first_response({"type": "model_capabilities"}, expected="model_capabilities")
                assert capabilities["context_window"] == 32768, capabilities
                picker = first_response({"type": "list_skills_and_mcp_tools"}, expected="skills_and_mcp_tools")
                legacy = first_response({"type": "picker_catalog"}, expected="picker_catalog")
                assert legacy == {**picker, "type": "picker_catalog"}, legacy
                assert picker["skills"] == ["vm-smoke-skill"], picker
                assert picker["tools"] == [{"server": "smoke", "name": "vm_user"}], picker
                updates = []
                original_id, saved, _ = api({
                    "type": "send_chat", "chat_id": None, "prompt": PROMPT,
                    "timezone": "Europe/Berlin",
                    "selection": {"skills": picker["skills"], "mcp": picker["tools"]},
                }, (True, "exact", False), updates)
                assert {"kind": "skill", "name": "vm-smoke-skill"} in updates, updates
                assert {"kind": "usage", "tokens": {"input": 47, "output": 11},
                        "model": "updated-vm-fixture", "provider": "open_ai_compatible"} in updates, updates
                assert any(update["kind"] == "tool" for update in updates), updates
                results = [update["result"] for update in updates if update["kind"] == "tool_result"]
                assert any(result["loaded_skill"] and result["activity"]["name"] == "vm-smoke-skill" for result in results)
                assert any("books,25" in result["output"] for result in results)
                assert any(update["kind"] == "reviewing_tool_results" for update in updates)
                new_id, new_messages, chats = api({"type": "send_chat", "chat_id": None, "prompt": NEW_PROMPT})
                goal_run = verify_goal_runs(directory.name)
            finally:
                if tunnel.poll() is None:
                    tunnel.terminate()

        assert saved[-2:] == [["user", PROMPT], ["assistant", ANSWER]], saved
        assert original_id and new_id and original_id != new_id
        assert new_messages == [["user", NEW_PROMPT], ["assistant", NEW_ANSWER]]
        assert [chat["id"] for chat in chats[:2]] == [new_id, original_id]
        archive = first_response({"type": "move_chat", "chat_id": original_id, "archive": True}, expected="history")
        assert archive["chat_id"] == original_id
        assert original_id in [chat["id"] for chat in archive["archived"]]
        assert "Restore" in first_response({
            "type": "send_chat", "chat_id": original_id, "prompt": "This is archived",
        }, expected="error")["message"]
        vm("stop")
        started = time.monotonic()
        vm("start")
        latest_id, latest, _ = api({"type": "history"})
        print(f"Cold restart through API response: {time.monotonic() - started:.2f} seconds", flush=True)
        assert (latest_id, latest) == (new_id, new_messages)
        assert first_response({"type": "goal_run", "run_id": goal_run["run_id"]}, "goal_run") == goal_run
        jobs = first_response({"type": "background_jobs", "run_id": goal_run["run_id"]}, "background_jobs")
        assert jobs["selected_run"]["outcome"] == NEW_ANSWER, jobs
        assert goal_run["goal_id"] in jobs["goal_ids"], jobs
        assert any(run["run_id"] == goal_run["run_id"] and run["state"] == "complete" for run in jobs["runs"])
        goal = first_response({"type": "saved_goal", "goal_id": goal_run["goal_id"]}, "saved_goal")
        assert goal["prompt"] == CANCEL_PROMPT, goal
        reopened_id, reopened, chats = api({"type": "open_chat", "chat_id": original_id})
        assert (reopened_id, reopened) == (original_id, saved)
        assert chats[0]["id"] == new_id and original_id not in [chat["id"] for chat in chats]
        rules = first_response({"type": "saved_approvals"}, expected="saved_approvals")["rules"]
        assert len(rules) == 1 and "Mcp" in rules[0], rules
        assert first_response({"type": "forget_approval", "rule": rules[0]}, expected="saved_approvals")["rules"] == []
        restored = first_response({"type": "move_chat", "chat_id": original_id, "archive": False}, expected="history")
        assert restored["chat_id"] == original_id
        assert original_id not in [chat["id"] for chat in restored["archived"]]
        assert "not found" in first_response({"type": "open_chat", "chat_id": "../tools"}, expected="error")["message"]
        assert first_response({"type": "model_settings"})["models"] == models
        assert first_response({"type": "vm_settings"}, expected="vm_settings")["settings"] == settings
        report = vm("export", "vm-smoke-report.csv", capture_output=True, text=True)
        assert report.stdout == REPORT, report.stdout
        declined = subprocess.run([VM, "export", "vm-smoke-declined"], capture_output=True)
        assert declined.returncode != 0
        resume = {"type": "continue_goal_run", "run_id": goal_run["run_id"]}
        run_chat = first_response(resume, "history")
        run_chat_id = run_chat["chat_id"]
        assert run_chat_id not in {None, original_id, new_id}
        assert run_chat["history"]["messages"] == [["user", NEW_PROMPT], ["assistant", NEW_ANSWER]]
        with subprocess.Popen([VM, "forward-model", port]) as tunnel:
            try:
                time.sleep(1)
                assert tunnel.poll() is None, "Model tunnel exited"
                continued_id, continued, _ = api({"type": "send_chat", "chat_id": original_id, "prompt": FOLLOWUP})
                followup_id, followup, _ = api({"type": "send_chat", "chat_id": run_chat_id, "prompt": JOB_FOLLOWUP})
            finally:
                if tunnel.poll() is None:
                    tunnel.terminate()
        assert continued_id == original_id and continued == saved + [["user", FOLLOWUP], ["assistant", RECALL]]
        assert api({"type": "open_chat", "chat_id": new_id})[:2] == (new_id, new_messages)
        assert followup_id == run_chat_id
        assert followup == run_chat["history"]["messages"] + [["user", JOB_FOLLOWUP], ["assistant", JOB_RECALL]]
        first_response({"type": "move_chat", "chat_id": run_chat_id, "archive": True}, "history")
        reopened = first_response(resume, "history")
        assert reopened["chat_id"] == run_chat_id and reopened["history"]["messages"] == followup
        assert run_chat_id in [chat["id"] for chat in reopened["archived"]]
        print("CSV report, tool picker, context updates, saved approvals, and archived chat persistence passed.", flush=True)
        print("Scheduled run continued in Chat with its original prompt and result.", flush=True)


if __name__ == "__main__":
    signal.alarm(300)
    smoke()
