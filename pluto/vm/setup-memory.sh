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
file=LFM2.5-1.2B-Instruct-QAD-Q4_0.gguf
digest=bb741ebb106d543e9de114b843a3d3d73d51c74b5801e69da2abde821a0cb3e1
minimum_memory_kib=1740800 # 1,700 MiB guest-visible RAM; new VMs default to 2 GiB.
available_memory_kib=$(awk '/^MemTotal:/ { print $2 }' /proc/meminfo)
if [ -z "$available_memory_kib" ] || [ "$available_memory_kib" -lt "$minimum_memory_kib" ]; then
    echo "The local memory model requires at least 2 GiB VM RAM. Increase this VM's RAM, then retry." >&2
    exit 1
fi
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
curl --fail --location --silent --show-error --retry 2 --max-time 900 \
    -o "$partial" "https://huggingface.co/LiquidAI/LFM2.5-1.2B-Instruct-GGUF/resolve/8ed288026e23958ad9dfa92d53ed773a8eee7125/$file"
verify "$partial"
mv -f "$partial" "$file"
