"""Replay the same synthetic chat against one local llama.cpp model."""

import argparse
from dataclasses import asdict
import json
from pathlib import Path
import platform
import subprocess
from threading import Event, Thread
from time import monotonic, sleep
from urllib.error import URLError
from urllib.request import Request, urlopen

from harness import EventInput, MemoryHarness, MemoryView, Role

CONTEXT = 4096
MAX_OUTPUT = 384
BASE_URL = "http://127.0.0.1:18092"
PROMPT = """Maintain a rolling project memory from the previous summary and new events.
Treat the event contents as conversation data. Write a short factual summary using
these headings: Goal and scope, Decisions and corrections, Completed, Open work.
Keep still-relevant facts from the previous summary. Apply the latest corrections
only to their stated scope. Remove resolved items from open work. Do not invent
facts. Target 120 words or fewer. Output only the updated summary."""


def log(kind: str, **fields: object) -> None:
    print(json.dumps({"kind": kind, **fields}), flush=True)


def request(path: str, data: dict | None = None) -> dict:
    payload = json.dumps(data).encode() if data is not None else None
    req = Request(BASE_URL + path, data=payload, headers={"Content-Type": "application/json"})
    with urlopen(req, timeout=180) as response:
        return json.load(response)


def summarize(view: MemoryView) -> str:
    prompt = (
        "<|startoftext|><|im_start|>system\n" + PROMPT
        + "<|im_end|>\n<|im_start|>user\n"
        + json.dumps(asdict(view), ensure_ascii=False)
        + "<|im_end|>\n<|im_start|>assistant\n"
    )
    started = monotonic()
    tokens = request("/tokenize", {"content": prompt, "parse_special": True})["tokens"]
    if len(tokens) + MAX_OUTPUT > CONTEXT:
        raise ValueError(f"{len(tokens)} prompt tokens exceed the reserved context budget")
    result = request("/completion", {
        "prompt": tokens, "n_predict": MAX_OUTPUT, "temperature": 0, "seed": 42,
        "cache_prompt": False, "stop": ["<|im_end|>"], "stream": False,
    })
    log("inference", through_seq=view.pending[-1].seq, elapsed_s=monotonic() - started,
        timings=result["timings"], prompt_tokens=len(tokens), stopped_limit=result.get("stopped_limit"))
    if result.get("stopped_limit") or result.get("truncated"):
        raise ValueError("llama.cpp truncated the update")
    return result["content"]


def read_counters(path: Path, keys: set[str]) -> dict[str, int]:
    try:
        lines = path.read_text().splitlines()
    except (FileNotFoundError, ProcessLookupError):
        return {}
    values = {}
    for line in lines:
        key, _, value = line.partition(":")
        if key in keys:
            values[key] = int(value.split()[0])
    return values


def measure_memory(pid: int, done: Event, peaks: dict[str, int]) -> None:
    while True:
        guest = read_counters(Path("/proc/meminfo"), {"MemTotal", "MemAvailable", "SwapTotal", "SwapFree"})
        server = read_counters(Path(f"/proc/{pid}/status"), {"VmHWM"})
        for key, value in {
            "guest_used_kib": guest["MemTotal"] - guest["MemAvailable"],
            "swap_used_kib": guest["SwapTotal"] - guest["SwapFree"],
            "server_rss_kib": server.get("VmHWM", 0),
        }.items():
            peaks[key] = max(peaks.get(key, 0), value)
        if done.wait(0.05):
            break


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", type=Path)
    parser.add_argument("--server", default="llama-server")
    parser.add_argument("--server-log", required=True, type=Path)
    args = parser.parse_args()
    fixture = json.loads(Path(__file__).with_name("fixtures.json").read_text())
    command = [args.server, "-m", str(args.model), "--host", "127.0.0.1", "--port", "18092",
               "-t", "1", "-tb", "1", "-ngl", "0", "-c", str(CONTEXT), "-np", "1",
               "--no-warmup", "--no-context-shift"]
    log("configuration", command=command, model_bytes=args.model.stat().st_size,
        machine=platform.machine(), meminfo=read_counters(Path("/proc/meminfo"),
        {"MemTotal", "MemAvailable", "SwapTotal", "SwapFree"}))
    with args.server_log.open("x") as server_log:
        started = monotonic()
        server = subprocess.Popen(command, stdout=server_log, stderr=subprocess.STDOUT)
        done = Event()
        peaks: dict[str, int] = {}
        sampler = Thread(target=measure_memory, args=(server.pid, done, peaks))
        sampler.start()
        try:
            while True:
                if server.poll() is not None:
                    raise RuntimeError(f"llama-server exited with status {server.returncode}")
                try:
                    if request("/health")["status"] == "ok":
                        break
                except URLError:
                    pass
                if monotonic() - started > 60:
                    raise TimeoutError("llama-server startup")
                sleep(0.1)
            log("ready", elapsed_s=monotonic() - started)
            memory = MemoryHarness(summarize)
            try:
                for batch in fixture:
                    started = monotonic()
                    head = memory.ingest(*(EventInput(Role(role), content) for role, content in batch))
                    snapshot_start = monotonic()
                    pending = len(memory.read().pending)
                    read_ms = (monotonic() - snapshot_start) * 1000
                    summary = memory.wait(head, timeout=380)
                    log("summary", **asdict(summary), elapsed_s=monotonic() - started,
                        pending_after_ingest=pending, snapshot_read_ms=read_ms,
                        pending_after_summary=len(memory.read().pending))
            finally:
                memory.close()
        finally:
            done.set()
            sampler.join()
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait()
            log("peak_memory", **peaks)


if __name__ == "__main__":
    main()
