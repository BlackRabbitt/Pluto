#!/bin/sh
set -eu

if [ "${1:-}" = install-runtime ] && [ "$#" -eq 1 ] && [ "$(id -u)" -eq 0 ]; then
    exec /sbin/apk add --no-progress llama-server llama.cpp-cpu
fi

if [ "$#" -ne 0 ] || [ "$(id -u)" -eq 0 ]; then
    exit 2
fi

umask 077
directory=/var/lib/pluto/memory
file=LFM2.5-350M-QAD-Q4_0.gguf
digest=3d10b6ab8fc91a919534b9558e266255aca0bbc7f6d015963599aa9e74e05b1d
mkdir -p "$directory"
cd "$directory"

if [ ! -x /usr/bin/llama-server ]; then
    sudo -n /usr/local/libexec/pluto-setup-memory install-runtime
fi

verify() {
    printf '%s  %s\n' "$digest" "$1" | sha256sum -c - >/dev/null
}

if [ -f "$file" ] && verify "$file"; then
    exit 0
fi

partial="$file.part"
trap 'rm -f "$partial"' EXIT
rm -f "$partial"
curl --fail --location --silent --show-error --retry 2 --max-time 300 \
    -o "$partial" "https://huggingface.co/LiquidAI/LFM2.5-350M-GGUF/resolve/657e078/$file"
verify "$partial"
mv -f "$partial" "$file"
