#!/usr/bin/env bash
# Run from any directory. No publishing or GitHub credentials required.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ $# -gt 1 || ( $# -eq 1 && $1 != --docker ) ]]; then
  echo "Usage: bash scripts/check.sh [--docker]" >&2
  exit 2
fi

(
  cd console
  npm ci
  npm run build
  npm test
)
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo test --locked -p kalgateway-server --example concurrency
bash scripts/brand-lint.sh
cargo deny check

python3 -m unittest discover -s benchmarks -p 'test_*.py'
python3 benchmarks/validate.py benchmarks/*.json
python3 benchmarks/concurrency_report.py --check
python3 benchmarks/streaming_report.py --check
python3 benchmarks/report.py --check

if [[ ${1:-} == --docker ]]; then
  image="kalgateway:check-$$"
  docker build -t "$image" .
  trap 'docker image rm "$image" >/dev/null || true' EXIT
  KALGATEWAY_SOURCE=0 KALGATEWAY_IMAGE="$image" python3 scripts/start-smoke.py
  python3 scripts/docker-smoke.py --image "$image"
  python3 scripts/edge-smoke.py --image "$image"
fi
