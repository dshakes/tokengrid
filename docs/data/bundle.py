"""Bundles recorded lab output into run.js for the site.

    python3 docs/data/bundle.py [--prom http://127.0.0.1:19090] [journal.jsonl ...]

Everything the site shows comes from these files: output of real commands
against the lab. With --prom it also records each model's token series.
"""
import json, pathlib, sys, time, urllib.parse, urllib.request

here = pathlib.Path(__file__).parent
args = sys.argv[1:]
prom = args.pop(args.index("--prom") + 1) if "--prom" in args else None
journals = [a for a in args if a != "--prom"]


def load(name):
    p = here / name
    if not p.exists() or not p.read_text().strip():
        return None
    return json.loads(p.read_text()) if p.suffix == ".json" else p.read_text()


out = {k: load(f) for k, f in {
    "report": "report.json", "advice": "advice.json", "ask": "ask.json", "backtest": "backtest.json", "runAgent": "run-agent.json",
    "runWake": "run-wake.json", "place": "place.json", "tune": "tune.json", "start": "start.txt",
    "set": "set.json", "route": "route.json", "series": "series.json", "journal": "journal.json",
    "notes": "notes.json", "operate": "operate.json",
    "status": "status.json", "caught": "caught.json", "facts": "facts.json"}.items()}

if journals:
    out["journal"] = [json.loads(l) for j in journals for l in pathlib.Path(j).read_text().splitlines() if l.strip()]
    (here / "journal.json").write_text(json.dumps(out["journal"], indent=1))
if prom:
    end = int(time.time()) // 300 * 300
    q = urllib.parse.urlencode({"query": 'sum by (model_name) (increase(vllm:generation_tokens_total{model_name=~"lab/(hot|mid|tail-a|tail-b)"}[5m])) / 300',
                                "start": end - 3 * 3600, "end": end, "step": 300})
    with urllib.request.urlopen(f"{prom}/api/v1/query_range?{q}") as r:
        result = json.load(r)["data"]["result"]
    out["series"] = {s["metric"]["model_name"]: [[int(t), round(float(v), 2)] for t, v in s["values"]] for s in result}
    (here / "series.json").write_text(json.dumps(out["series"]))
# The README's status table is this same data, so the site and the README cannot drift.
readme = here.parent.parent / "README.md"
text = readme.read_text()
start, end = text.index("<!-- status:start"), text.index("<!-- status:end -->")
table = "| Piece | Today | Checked in | Not yet |\n|---|---|---|---|\n" + "".join("| " + " | ".join(r) + " |\n" for r in out["status"])
readme.write_text(text[:text.index("-->", start) + 4] + table + text[end:])
out["recorded"] = time.strftime("%Y-%m-%d", time.gmtime())
(here / "run.js").write_text("window.TG = " + json.dumps(out, separators=(",", ":")) + ";\n")
print("bundled:", ", ".join(k for k, v in out.items() if v))
