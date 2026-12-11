#!/usr/bin/env bash
# Check that every third-party action in .github/workflows is pinned to a full
# commit SHA, not a tag or branch. A tag can be moved to different code; a
# commit cannot, and the release workflow holds the crates.io token.
# Usage: scripts/check-action-pins.sh [DIR]   (default: .github/workflows)
# Local workflows (uses: ./...) are exempt. Put the version in a trailing
# comment, as in `uses: owner/name@<40 hex> # v1.2.3`, so Dependabot can
# keep the pin up to date.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
dir="${1:-.github/workflows}"

status=0
count=0
while IFS= read -r hit; do
  file="${hit%%:*}"
  rest="${hit#*:}"
  line="${rest%%:*}"
  ref="$(sed -E 's/^[^:]*:[0-9]+:[[:space:]]*(-[[:space:]]*)?uses:[[:space:]]*//; s/[[:space:]]*(#.*)?$//' <<< "$hit")"
  ref="${ref%\"}"
  ref="${ref#\"}"
  ref="${ref%\'}"
  ref="${ref#\'}"
  [[ "$ref" == ./* ]] && continue
  count=$((count + 1))
  if [[ ! "$ref" =~ @[0-9a-f]{40}$ ]]; then
    echo "::error file=${file},line=${line},title=Unpinned action::'${ref}' is not pinned to a full commit SHA. Use owner/name@<40 hex characters> # vX.Y.Z."
    status=1
  fi
done < <(grep -nHE '^[[:space:]]*(-[[:space:]]*)?uses:' "$dir"/*.yml || true)

if [[ "$count" -eq 0 ]]; then
  echo "::error title=Action pins::No 'uses:' lines found in ${dir}; the check would pass on nothing."
  exit 1
fi
if [[ "$status" -ne 0 ]]; then
  exit 1
fi
echo "All ${count} third-party action references in ${dir} are pinned to a commit SHA."
