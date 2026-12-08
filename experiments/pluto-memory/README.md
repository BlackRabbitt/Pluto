# Experimental Pluto memory harness

This standalone Python 3.10+ experiment implements the short-term summarization loop from the original design at commit `345ac22`. See the [current Rust architecture](../../docs/architecture.md#memory-harness). It has no production chat integration. Each instance owns one in-memory chat. The typed `ingest(*EventInput) -> int` returns the raw head and `read() -> MemoryView` returns a consistent snapshot and pending events. The background thread publishes the summary and its sequence watermark together. Inference failures preserve both the prior snapshot and the pending input for an explicit retry. The prototype uses an approximate byte limit with backpressure. Persistence, disk spill, long-term consolidation and foreground prompt assembly are outside this experiment.

## CPU replay

The checked-in Lima profile uses VZ, Alpine ARM64, two vCPUs, 512 MiB RAM, 4 GiB disk and no host mounts. Both runs used llama.cpp 9564 (`3b3da01dc21dc68e958efb898ab739c65ed08ca2`), a single CPU inference and batch thread, one slot with 4096 configured tokens, and greedy decoding with a 384-token output cap. The same prompt and four synthetic event batches were used for each run. After the first update the input also includes each model's own previous summary, so token counts and generation lengths vary.

From this directory, create a fresh guest and provision the runtime and pinned weights.

```sh
export LIMA_HOME="$PWD/.lima"
limactl start --tty=false --name=stm-bench lima.yaml

limactl shell --tty=false --workdir=/ stm-bench sh -ec '
sudo -n apk add --no-progress python3 llama-server=0.0.9564-r0 llama.cpp-cpu=0.0.9564-r0 curl
mkdir -p ~/stm-bench
cd ~/stm-bench
for item in 230M:0350206 350M:657e078; do
  size=${item%:*}
  revision=${item#*:}
  file=LFM2.5-$size-QAD-Q4_0.gguf
  curl -fL --retry 2 -o "$file.part" "https://huggingface.co/LiquidAI/LFM2.5-$size-GGUF/resolve/$revision/$file"
  mv "$file.part" "$file"
done
sha256sum *.gguf
llama-server --version
'

tar -cf - harness.py benchmark.py fixtures.json |
  limactl shell --tty=false --workdir=/ stm-bench sh -ec 'cd ~/stm-bench; tar -xf -'
run_dir=$(mktemp -d)
for size in 230M 350M; do
  limactl shell --tty=false --workdir=/ stm-bench sh -ec "cd ~/stm-bench; python3 benchmark.py LFM2.5-$size-QAD-Q4_0.gguf --server-log $size.llama.log" >"$run_dir/$size.jsonl" 2>"$run_dir/$size.stderr"
  result=$?
  limactl shell --tty=false --workdir=/ stm-bench sh -ec "cd ~/stm-bench; cat $size.llama.log" >"$run_dir/$size.llama.log"
  echo "$size exit $result"
done
echo "$run_dir"
limactl stop stm-bench
```

The measured GGUF SHA-256 digests were `e75f83268de11b2a1bcfab5f3b5c5c0c97569ddbbc0990aad88437e45b8ba292` (230M) and `3d10b6ab8fc91a919534b9558e266255aca0bbc7f6d015963599aa9e74e05b1d` (350M). For the worker failure and retry test, run `python3 -m unittest -v` from this directory.

## Results

Both runs completed at the baseline with zero swap and no resource changes. The kernel reported 464.1 MiB of guest RAM after reservations.

| QAD Q4_0 model | Weight bytes | Peak guest used | Peak server RSS | Time to ready | Update times in seconds | Median update |
|---|---:|---:|---:|---:|---|---:|
| [230M](results/230M.jsonl) | 149,081,056 | 305.1 MiB | 383.0 MiB | 0.516 s | 0.904, 0.977, 1.319, 1.338 | 1.148 s |
| [350M](results/350M.jsonl) | 219,312,832 | 377.0 MiB | 396.0 MiB | 0.544 s | 1.407, 1.180, 1.238, 1.441 | 1.323 s |

Guest used memory is the maximum sampled Linux `MemTotal - MemAvailable` at 50 ms intervals. Server RSS uses Linux `VmHWM`. These counters account for reclaimable file-backed pages differently and cannot be added. Times include tokenization, inference and publication. Three events entered the queue at each update and zero remained after publication. This paced replay measures snapshot read time but gives no sustained backlog or production chat latency estimate.

Manual scoring against the transcript follows. A plus means retained, a minus means missing or stale, and an em dash means the requirement had yet to enter the fixture.

| Model | Through event | Orchard inventory prototype | Scoped PostgreSQL correction and production SQLite | UTC replaces pending timezone | Email excluded | Retry policy open | Sign-off open |
|---|---:|---|---|---|---|---|---|
| 230M | 3 | + | — | — | — | — | — |
| 230M | 6 | + | − | — | — | − | — |
| 230M | 9 | + | − | + | + | + | + |
| 230M | 12 | + | − | + | + | + | + |
| 350M | 3 | + | — | — | — | — | — |
| 350M | 6 | + | + | — | — | − | — |
| 350M | 9 | + | + | − | − | − | − |
| 350M | 12 | + | + | − | − | − | − |

The 230M consistently carried forward the obsolete SQLite choice for the prototype. The 350M repeated its event-6 summary verbatim through the end, preserving the database correction while dropping later scope and work. Both skipped the final successful dry run. These results cover one synthetic chat and one run per model. The raw [230M llama.cpp log](results/230M.llama.log) and [350M llama.cpp log](results/350M.llama.log) include the runtime configuration and request diagnostics.
