#!/bin/sh
# The learned forecast on production demand: Microsoft's public Azure LLM inference traces
# (one week each of a conversation and a code service, May 2024, CC-BY, from the DynamoLLM
# paper, HPCA 2025). The demand is theirs; the capacity of one GPU is the curve this repo
# measured for Qwen2.5 7B on an A10G (lab/aws/results/curve-7b-a10g.json), which only sets
# the scale. "Now" is a fleet sized once for the week's peak plus the same headroom.
# Downloads 1.1 GB on the first run. No cluster, no GPU, no model calls.
set -eu
cd "$(dirname "$0")"
BIN="${BIN:-../target/release/tokengrid}"
D=.cache/azure; mkdir -p "$D/curves"
BASE=https://github.com/Azure/AzurePublicDataset/releases/download/dataset-llm-2024
for s in conv code; do
  [ -s "$D/$s.csv" ] || curl -sfL -o "$D/$s.csv" "$BASE/AzureLLMInferenceTrace_${s}_1week.csv"
  sed "s|\"model\": \"[^\"]*\"|\"model\": \"azure/$s\"|" aws/results/curve-7b-a10g.json > "$D/curves/$s.json"
done
python3 - "$D" <<'PY'
import csv, json, math, sys, datetime, collections, pathlib
d = pathlib.Path(sys.argv[1]); STEP = 300; HEADROOM = 0.2
rows = []
for s in ("conv", "code"):
    curve = json.loads((d / "curves" / f"{s}.json").read_text())
    per_step = collections.Counter(); n = 0
    with open(d / f"{s}.csv") as f:
        r = csv.reader(f); next(r)
        for ts, _, generated in r:
            t = datetime.datetime.fromisoformat(ts[:19] + "+00:00").timestamp()
            per_step[(int(t) // STEP + 1) * STEP] += int(generated); n += 1
    peak = max(per_step.values()) / STEP
    gpus = math.ceil(peak * (1 + HEADROOM) / curve["capacity_tokens_per_sec"])
    print(f"azure/{s}: {n} requests, {sum(per_step.values())} generated tokens, "
          f"peak {peak:.0f} tokens/s, {gpus} GPUs when sized once for the peak")
    for t in sorted(per_step):
        for g in range(gpus):
            rows.append((t, f"node/{s}-{g}", curve["gpu_type"], f"{s}-{g}", f"azure/{s}", per_step[t] / gpus, ""))
    (d / f"{s}.static").write_text(str(gpus))
with open(d / "samples.csv", "w", newline="") as f:
    w = csv.writer(f); w.writerow(["ts", "gpu", "gpu_type", "pod", "model", "tokens", "ttft_ok"]); w.writerows(rows)
PY
for mins in 5 15; do
  $BIN --advise "$D/curves" --forecast-mins $mins --backtest csv "$D/samples.csv" > "$D/backtest-$mins.json" || [ $? = 4 ]
  python3 - "$D" $mins <<'PY'
import json, sys, pathlib
d = pathlib.Path(sys.argv[1]); b = json.loads((d / f"backtest-{sys.argv[2]}.json").read_text())
print(f"forecast {sys.argv[2]} minutes ahead")
for learned, fixed in zip(b["groups"], b["fixed"]["groups"]):
    static = int((d / (learned["model"].split("/")[1] + ".static")).read_text()) * learned["steps"]
    for name, g in (("learned season and margin", learned), ("fixed day and headroom", fixed)):
        print(f"  {g['model']:<11} {name:<26} short in {g['over_proposed']:>3} of {g['steps']} steps "
              f"({100 * g['over_proposed'] / g['steps']:.1f}%), {100 * g['gpu_steps'] / static:.0f}% of the GPU-hours of sizing once for the peak")
PY
done
