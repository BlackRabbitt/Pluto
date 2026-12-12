#!/bin/sh
set -eu

checkout=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
destination="${1:-$HOME/.local/bin}"
mkdir -p -- "$destination"
destination=$(CDPATH='' cd -- "$destination" && pwd)
cli="$destination/plutovm"
source_cli="$checkout/vm/plutovm"

if [ -L "$cli" ] && [ "$(readlink "$cli")" = "$source_cli" ]; then
    :
elif [ -e "$cli" ] || [ -L "$cli" ]; then
    printf 'A different command already exists at %s. Choose another install directory.\n' "$cli" >&2
    exit 1
else
    ln -s "$source_cli" "$cli"
fi

legacy_cli="$destination/pluto"
if [ -L "$legacy_cli" ] && [ "$(readlink "$legacy_cli")" = "$checkout/vm/pluto" ]; then
    unlink "$legacy_cli"
fi

printf 'Pluto host CLI is available at %s\n' "$cli"
if [ "$(command -v plutovm || true)" != "$cli" ]; then
    printf 'Put %s first on your PATH, or use the full path above.\n' "$destination"
fi
