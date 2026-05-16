#!/usr/bin/env bash
# Launches the lru-vs-minimoka-vs-senba Pareto benchmark on AWS via SkyPilot,
# fetches arc.csv + zipf.csv + cpu-topology.txt into ./data/, regenerates
# figures/ via plot.py, and tears the cluster down.
#
# Environment overrides:
#   REGION    AWS region (default: us-west-2)
#   USE_SPOT  set to "1" to use spot instead of on-demand (default: on-demand;
#             ARC P1..P14 + Zipf sweep is a multi-hour run, so a spot
#             preemption mid-sweep would waste the whole job)
#   CLUSTER   SkyPilot cluster name (default: senba-pareto-bench)

set -euo pipefail
cd "$(dirname "$0")"

REGION="${REGION:-us-west-2}"
USE_SPOT="${USE_SPOT:-0}"
CLUSTER="${CLUSTER:-senba-pareto-bench}"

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

rsync -Pavz "$CLUSTER":~/arc.csv data/arc.csv
rsync -Pavz "$CLUSTER":~/zipf.csv data/zipf.csv
rsync -Pavz "$CLUSTER":~/cpu-topology.txt data/cpu-topology.txt

echo "wrote $(wc -l < data/arc.csv) lines to data/arc.csv"
echo "wrote $(wc -l < data/zipf.csv) lines to data/zipf.csv"

uv run --project "$REPO_ROOT/scripts" python plot.py
