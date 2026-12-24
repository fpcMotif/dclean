#!/bin/sh
# Copies ../tasks.default.toml into the program. With --check, only says whether the copy is current.
set -eu
cd "$(dirname "$0")/.."
new=$(mktemp)
trap 'rm -f "$new"' EXIT
{
    echo '/// A copy of ../tasks.default.toml, because Blood cannot read a file into the program at build time.'
    echo '/// Run tools/sync-default-tasks.sh after changing that file.'
    echo 'namespace dclean'
    echo
    printf 'pub const DEFAULT_MANIFEST: str = r#"'
    cat ../tasks.default.toml
    echo '"#'
} > "$new"
if [ "${1-}" = "--check" ]; then
    cmp -s "$new" src/default_tasks.blood || { echo "src/default_tasks.blood is out of date" >&2; exit 1; }
else
    cp "$new" src/default_tasks.blood
fi
