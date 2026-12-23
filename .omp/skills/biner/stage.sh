#!/usr/bin/env bash
# Stage only the Universal Workflow, never project state or provider bindings.
set -euo pipefail
unset CDPATH

if [[ $# != 2 || ( $1 != --plan && $1 != --execute ) ]]; then
    echo 'Usage: bash stage.sh --plan|--execute EMPTY_DIRECTORY' >&2
    exit 2
fi

source_dir=$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")/../../../templates" && pwd -P)
cd -P -- "$2"
shopt -s nullglob dotglob
entries=(*)
if (( ${#entries[@]} )); then
    echo 'Destination is not empty. Inspect and preserve the existing project.' >&2
    exit 3
fi

files=(AGENTS.template.md indiehacker.md manual.md platforms/ios.md platforms/web.md)
printf 'Source: %s\nDestination: %s\n' "$source_dir" "$PWD"
for file in "${files[@]}"; do
    if [[ ! -f $source_dir/$file || ! -s $source_dir/$file || ! -r $source_dir/$file || -L $source_dir/$file ]]; then
        printf 'Missing or unsafe workflow input: %s\n' "$file" >&2
        exit 3
    fi
    printf '  %s -> %s\n' "$file" "${file/AGENTS.template.md/AGENTS.md}"
done
if [[ $1 == --plan ]]; then
    exit 0
fi

umask 077
set -C
mkdir platforms
for file in "${files[@]}"; do
    dest=${file/AGENTS.template.md/AGENTS.md}
    cat "$source_dir/$file" > "$dest"
    cmp "$source_dir/$file" "$dest"
done
printf 'Workflow staged and verified. No workspace or sprint was created.\n'
