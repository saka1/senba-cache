#!/usr/bin/env bash
# Launches the senba_concurrent vs moka multi-thread full-sweep on AWS via
# SkyPilot, fetches results.csv + crashes.log + cpu-topology.txt into ./data/,
# and tears the cluster down. Visualisation (plot.py) is intentionally not
# invoked here — variants and figure layout will be revised in a follow-up.
#
# Environment overrides:
#   REGION    AWS region (default: us-west-2)
#   USE_SPOT  "1" to use spot instead of on-demand (default: on-demand; the
#             4-phase sweep is multi-hour and a preemption would discard the
#             whole job)
#   CLUSTER   SkyPilot cluster name (default: senba-concurrent-sweep)

set -euo pipefail
cd "$(dirname "$0")"

REGION="${REGION:-us-west-2}"
USE_SPOT="${USE_SPOT:-0}"
CLUSTER="${CLUSTER:-senba-concurrent-sweep}"

mkdir -p data

REPO_ROOT="$(git rev-parse --show-toplevel)"
SKY=(uv run --project "$REPO_ROOT/scripts" sky)

cleanup() {
  "${SKY[@]}" down --yes "$CLUSTER" || true
}
trap cleanup EXIT

spot_args=()
if [ "$USE_SPOT" = "1" ]; then
  spot_args=(--use-spot)
fi

"${SKY[@]}" launch -c "$CLUSTER" bench.yml \
  --infra "aws/$REGION" \
  "${spot_args[@]}" \
  --idle-minutes-to-autostop 30 \
  --yes

rsync -Pavz "$CLUSTER":~/results.csv data/results.csv
rsync -Pavz "$CLUSTER":~/crashes.log data/crashes.log
rsync -Pavz "$CLUSTER":~/cpu-topology.txt data/cpu-topology.txt

echo "wrote $(wc -l < data/results.csv) lines to data/results.csv"
if [ -s data/crashes.log ]; then
  echo "WARNING: data/crashes.log is non-empty ($(wc -l < data/crashes.log) lines)"
fi
