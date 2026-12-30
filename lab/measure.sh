#!/bin/sh
# The operator agent's measurement command for the lab (`operate --measure-cmd lab/measure.sh`):
# load-test one model and print its capacity curve. Called as: measure.sh <model> <gpu_type>.
set -eu
cd "$(dirname "$0")"
MODEL=$1; GPU=$2
NAME=${MODEL#lab/}
case "$NAME" in *[!a-z0-9-]*|'') echo "unexpected model name" >&2; exit 2 ;; esac
./sweep.sh "$NAME" "agent-$NAME" >&2
"${BIN:-../target/release/tokengrid}" curve --model "$MODEL" --gpu-type "$GPU" ".cache/sweep/agent-$NAME"
