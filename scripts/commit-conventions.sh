#!/usr/bin/env bash
set -euo pipefail

if (( $# < 1 || $# > 2 )); then
    echo "Usage: $0 BASE [HEAD]" >&2
    exit 2
fi

# Keep git's exit status separate from the loop, including for an empty range.
commits=$(git log --no-merges --format='%h %s' --end-of-options "$1..${2:-HEAD}" --)
[[ -n $commits ]] || exit 0

pattern='^(feat|fix|docs|test|refactor|perf|build|ci|chore|style|revert)(\([^()]*[^()[:space:]][^()]*\))?!?: [[:space:]]*[^[:space:]]'
status=0
while IFS= read -r commit; do
    if [[ ! ${commit#* } =~ $pattern ]]; then
        printf 'Invalid commit subject (expected type(scope): description): %s\n' "$commit" >&2
        status=1
    fi
done <<< "$commits"
exit "$status"
