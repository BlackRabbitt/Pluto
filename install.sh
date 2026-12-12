#!/bin/sh
set -eu

checkout=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
destination="${1:-$HOME/.local/bin}"
mkdir -p -- "$destination"
destination=$(CDPATH='' cd -- "$destination" && pwd)
cli="$destination/pluto"
source_cli="$checkout/vm/pluto"

if [ -L "$cli" ] && [ "$(readlink "$cli")" = "$source_cli" ]; then
    :
elif [ -e "$cli" ] || [ -L "$cli" ]; then
    printf 'A different Pluto command already exists at %s. Choose another install directory.\n' "$cli" >&2
    exit 1
else
    ln -s "$source_cli" "$cli"
fi

printf 'Pluto CLI is available at %s\n' "$cli"
if [ "$(command -v pluto || true)" != "$cli" ]; then
    printf 'Put %s first on your PATH, or use the full path above.\n' "$destination"
fi
