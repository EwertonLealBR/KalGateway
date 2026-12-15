#!/usr/bin/env bash
# brand-lint: fail the build if the tree names the upstream product we must not reference.
# Patterns are assembled at runtime so this file never matches itself.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

declare -a patterns=(
  "ai""six"
  "api""7"
  "api""six"
)

# Lock files are generated from the dependency graph and carry no prose of ours.
declare -a excludes=(
  --exclude=brand-lint.sh
  --exclude=Cargo.lock
  --exclude=package-lock.json
  --exclude=pnpm-lock.yaml
  --exclude=yarn.lock
  --exclude-dir=.git
  --exclude-dir=target
  --exclude-dir=node_modules
  --exclude-dir=dist
  --exclude-dir=.next
  --exclude-dir=vendor
)

status=0
for p in "${patterns[@]}"; do
  if hits=$(grep -rIni "${excludes[@]}" -e "$p" . 2>/dev/null); then
    echo "brand-lint: forbidden reference found for pattern '$p':"
    echo "$hits" | head -50
    status=1
  fi
done

if [ "$status" -ne 0 ]; then
  echo "brand-lint: FAILED"
  exit 1
fi

echo "brand-lint: clean"
