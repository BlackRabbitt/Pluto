#!/usr/bin/env bash
set -euo pipefail

src=BoringParentsVM
dst=pluto
export LIMA_HOME="${PLUTO_LIMA_HOME:-$HOME/.pluto-lima}"

config=$(mktemp)
trap 'rm -f "$config"' EXIT

limactl shell --tty=false --workdir=/ "$src" \
  sudo -n cat /var/lib/pluto/tools.toml > "$config"

for name in FREE_LLM_API_KEY BORINGPARENTS_MCP_TOKEN TAVILY_API_KEY; do
  limactl shell --tty=false --workdir=/ "$src" sudo -n sh -ec '
    . /etc/conf.d/pluto
    printenv "$1"
  ' sh "$name" |
    PLUTO_INSTANCE="$dst" pluto/vm/vm set-env "$name"
done

PLUTO_INSTANCE="$dst" pluto/vm/vm configure "$config"
