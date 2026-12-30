"""Draws the README artwork, light and dark. Run: python3 docs/assets/art.py"""
import json, pathlib, random

OUT = pathlib.Path(__file__).parent
THEMES = {
    "dark": dict(bg="#0A0D12", panel="#121821", line="#27303C", text="#F2F5F8", mute="#8D99A6", acc="#35E0A1", acc2="#6AA8FF", dim="#1A222D"),
    "light": dict(bg="#FFFFFF", panel="#F4F6F9", line="#D9E0E8", text="#0E1319", mute="#5D6875", acc="#089462", acc2="#2463EB", dim="#E9EEF3"),
}
SANS = "-apple-system,BlinkMacSystemFont,'Segoe UI',Inter,Helvetica,Arial,sans-serif"
MONO = "ui-monospace,SFMono-Regular,Menlo,Consolas,monospace"


def svg(w, h, body, t, title):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" role="img" aria-label="{title}">'
            f'<title>{title}</title><rect width="{w}" height="{h}" rx="20" fill="{t["bg"]}"/>'
            f'<rect x=".5" y=".5" width="{w-1}" height="{h-1}" rx="20" fill="none" stroke="{t["line"]}"/>{body}</svg>')


def text(x, y, s, t, size=16, fill="text", weight=400, anchor="start", font=SANS, spacing=0):
    return (f'<text x="{x}" y="{y}" font-family="{font}" font-size="{size}" font-weight="{weight}" '
            f'fill="{t[fill]}" text-anchor="{anchor}" letter-spacing="{spacing}">{s}</text>')


def mark(x, y, t, cell=13, gap=4):
    lit = {(0, 2): "acc", (1, 1): "acc", (1, 2): "acc2", (2, 0): "acc", (2, 1): "acc", (2, 2): "acc"}
    return "".join(f'<rect x="{x+c*(cell+gap)}" y="{y+r*(cell+gap)}" width="{cell}" height="{cell}" rx="3" fill="{t[lit.get((r,c),"line")]}"/>'
                   for r in range(3) for c in range(3))


def hero(t):
    b = "<style>@keyframes p{0%,100%{opacity:.45}50%{opacity:1}}.p{animation:p 4s ease-in-out infinite}@media (prefers-reduced-motion:reduce){.p{animation:none}}</style>"
    b += mark(64, 74, t) + text(128, 114, "tokengrid", t, 54, weight=750, spacing=-1.5)
    b += text(64, 186, "The decision plane for LLM inference.", t, 31, weight=650, spacing=-.5)
    b += text(64, 226, "Measures your GPU fleet, decides what runs where, and drives the", t, 18, "mute")
    b += text(64, 252, "systems you already run. Requests never pass through it.", t, 18, "mute")
    x = 64
    for chip in ["llm-d", "Kueue", "Dynamo", "LiteLLM", "Prometheus", "MCP"]:
        w = 22 + len(chip) * 8.4
        b += f'<rect x="{x}" y="290" width="{w}" height="30" rx="15" fill="{t["panel"]}" stroke="{t["line"]}"/>'
        b += text(x + w / 2, 310, chip, t, 13.5, "mute", 550, "middle", MONO)
        x += w + 10
    # The grid: every cell a reserved GPU. Green is serving, blue is batch, grey is idle.
    rng = random.Random(7)
    for r in range(8):
        for c in range(11):
            # Idle capacity thins out left to right: before and after.
            p = rng.random()
            busy = 0.25 + 0.06 * c
            kind = "acc" if p < busy else "acc2" if p < busy + 0.12 + 0.01 * c else "dim"
            op = 1 if kind == "dim" else round(0.55 + 0.45 * rng.random(), 2)
            pulse = "" if kind == "dim" else f' class="p" style="animation-delay:{round(rng.random()*4,1)}s"'
            b += f'<rect x="{770+c*34}" y="{66+r*34}" width="26" height="26" rx="6" fill="{t[kind]}" opacity="{op}"{pulse}/>'
    b += text(770, 356, "reserved GPUs", t, 12.5, "mute", font=MONO)
    for i, (k, label) in enumerate([("acc", "serving"), ("acc2", "batch"), ("dim", "idle")]):
        b += f'<rect x="{908+i*84}" y="345" width="12" height="12" rx="3" fill="{t[k]}"/>' + text(926 + i * 84, 356, label, t, 12.5, "mute", font=MONO)
    return svg(1200, 390, b, t, "Tokengrid: the decision plane for LLM inference")


def card(x, y, w, h, head, sub, t, accent=False):
    stroke = t["acc"] if accent else t["line"]
    b = f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="14" fill="{t["panel"]}" stroke="{stroke}" stroke-width="{1.5 if accent else 1}"/>'
    b += text(x + 18, y + 34, head, t, 19, weight=650)
    for i, line in enumerate(sub):
        b += text(x + 18, y + 58 + i * 19, line, t, 13.5, "mute")
    return b


def arrow(d, t, colour="mute", dash=False, head=True):
    return (f'<path d="{d}" fill="none" stroke="{t[colour]}" stroke-width="1.6" '
            f'{"stroke-dasharray=\'5 5\' " if dash else ""}{f"marker-end=\'url(#a-{colour})\'" if head else ""}/>')


def how(t):
    b = "<defs>" + "".join(
        f'<marker id="a-{k}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0 0L10 5L0 10z" fill="{t[k]}"/></marker>'
        for k in ("mute", "acc")) + "</defs>"
    b += text(60, 46, "TOKENGRID", t, 12.5, "acc", 700, font=MONO, spacing=2) + text(160, 46, "decides", t, 12.5, "mute", font=MONO)
    cards = [("Observe", ["Where reserved", "GPU-hours go"]), ("Measure", ["Capacity per model", "and GPU type"]),
             ("Decide", ["Replicas, batch quota,", "routes, what to reserve"]), ("Act", ["One change at a time:", "verify, or roll back"])]
    for i, (h, s) in enumerate(cards):
        x = 60 + i * 280
        b += card(x, 64, 240, 104, h, s, t, accent=i == 3)
        if i < 3:
            b += arrow(f"M{x+244} 116H{x+276}", t)
    b += text(60, 300, "YOUR STACK", t, 12.5, "mute", 700, font=MONO, spacing=2) + text(168, 300, "serves, unchanged", t, 12.5, "mute", font=MONO)
    boxes = [(60, 150, "Apps", ""), (270, 190, "Gateway", "LiteLLM"), (520, 210, "Router", "llm-d · Dynamo"), (790, 190, "Model servers", "your reserved GPUs"), (1040, 100, "Batch", "Kueue")]
    for x, w, h, s in boxes:
        b += f'<rect x="{x}" y="318" width="{w}" height="64" rx="12" fill="{t["bg"]}" stroke="{t["line"]}"/>'
        b += text(x + w / 2, 346 if s else 356, h, t, 16, weight=600, anchor="middle")
        if s:
            b += text(x + w / 2, 367, s, t, 12.5, "mute", anchor="middle", font=MONO)
    for x0, x1 in [(210, 266), (460, 516), (730, 786)]:
        b += arrow(f"M{x0+4} 350H{x1}", t, dash=True)
    # What Tokengrid changes: a bus from Act down to each system.
    b += arrow("M1020 168V232H365", t, "acc", head=False)
    for x, label in [(365, "route weights"), (625, "scorer weights"), (885, "replicas"), (1090, "quota")]:
        b += arrow(f"M{x} 232V314" if x < 1020 else f"M1020 232H{x}V314", t, "acc")
        b += text(x + 10, 262, label, t, 12.5, "acc", 600, font=MONO)
    # What it reads: metrics back up to Observe.
    b += arrow("M885 386V420H30V116H56", t)
    b += arrow("M365 386V420", t, head=False) + arrow("M625 386V420", t, head=False)
    b += text(60, 440, "metrics via Prometheus", t, 12.5, "mute", font=MONO)
    b += text(1140, 440, "If Tokengrid stops, the last plan keeps serving.", t, 13.5, "text", 600, "end")
    for begin in (0, 1.4, 2.8):  # requests, on their own path
        b += f'<circle r="4" fill="{t["mute"]}"><animateMotion dur="4.2s" begin="{begin}s" repeatCount="indefinite" path="M135 350H885"/></circle>'
    for begin, path in ((0, "M1020 168V232H365V314"), (1.7, "M1020 168V232H625V314"), (3.4, "M1020 168V232H885V314")):  # decisions
        b += f'<circle r="4.5" fill="{t["acc"]}"><animateMotion dur="5s" begin="{begin}s" repeatCount="indefinite" path="{path}"/></circle>'
    return svg(1200, 462, b, t, "How Tokengrid works: it observes, measures, decides and acts on the systems that serve traffic, without sitting in the request path")


def stats(t):
    idle, note = "55%", "29% unallocated + 26% cold models"  # the first lab run; replaced by the recorded report when present
    try:
        r = json.loads((OUT.parent / "data" / "report.json").read_text())
        un, cold = (round(100 * r["hours"][k] / r["gpu_hours"]) for k in ("unallocated", "cold_model"))
        idle, note = f"{un + cold}%", f"{un}% unallocated + {cold}% cold models"
    except (OSError, KeyError, ValueError):
        pass
    tiles = [("0", "requests proxied", "it sits beside the request path"),
             (idle, "of GPU-hours held but serving nothing", note),
             ("47 : 0", "traffic moved to the cheaper provider", "from 16 : 16, verified, reversible"),
             ("293 / 296", "measured vs true capacity, tokens/s", "one stepped load test")]
    b = ""
    for i, (big, label, note) in enumerate(tiles):
        x = 24 + i * 290
        b += f'<rect x="{x}" y="24" width="274" height="132" rx="14" fill="{t["panel"]}" stroke="{t["line"]}"/>'
        b += text(x + 20, 76, big, t, 38, "acc" if i == 0 else "text", 750, spacing=-1)
        b += text(x + 20, 106, label, t, 14.5, weight=600) + text(x + 20, 130, note, t, 12.5, "mute", font=MONO)
    return svg(1200, 180, b, t, f"Lab results: 0 requests proxied; {idle} of GPU-hours held but serving nothing; traffic moved 47 to 0 to the cheaper provider; measured capacity 293 against a true 296 tokens per second")


def stages(t):
    names = [("Observe", "where hours go"), ("Measure", "capacity curves"), ("Advise", "forecast · replay"),
             ("Act on GPUs", "replicas · quota"), ("Providers", "gateway routes"), ("Global", "clusters · reserve")]
    b = f'<path d="M110 62H1090" stroke="{t["line"]}" stroke-width="2"/>'
    for i, (n, s) in enumerate(names):
        x = 110 + i * 196
        b += f'<circle cx="{x}" cy="62" r="17" fill="{t["bg"]}" stroke="{t["acc"]}" stroke-width="2"/>'
        b += text(x, 67.5, str(i), t, 15, "acc", 700, "middle", MONO)
        b += text(x, 108, n, t, 16, weight=650, anchor="middle") + text(x, 129, s, t, 12.5, "mute", anchor="middle", font=MONO)
    return svg(1200, 156, b, t, "Six stages: observe, measure, advise, act on GPUs, providers, global. Each has a first cut that runs in the lab")


def loop(t):
    """The agent loop: what is read-only, where the gate is, what happens on a miss."""
    b = ("<style>@keyframes on{0%,12%{stroke-opacity:1;stroke-width:2.4}16%,100%{stroke-opacity:0;stroke-width:1}}"
         ".s{animation:on 9s linear infinite;stroke-opacity:0}@media (prefers-reduced-motion:reduce){.s{animation:none}}</style>")
    b += "<defs>" + "".join(
        f'<marker id="l-{k}" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0 0L10 5L0 10z" fill="{t[k]}"/></marker>'
        for k in ("mute", "acc", "acc2")) + "</defs>"
    stations = [("Evidence", ["fleet report", "capacity curves"]), ("Agent", ["reads, replays,", "proposes once"]), ("Gate", ["range, known names,", "backtest"]),
                ("Apply", ["one change,", "then wait"]), ("Verify", ["latency target", "still met?"]), ("Journal", ["hash-chained", "record"])]
    w, gap, y = 160, 32, 96
    b += text(60, 52, "READ-ONLY", t, 12.5, "mute", 700, font=MONO, spacing=2)
    b += f'<path d="M60 64H{60+3*w+2*gap}" stroke="{t["line"]}" stroke-width="2"/>'
    x_apply = 60 + 3 * (w + gap)
    b += text(x_apply, 52, "CHANGES THE CLUSTER", t, 12.5, "acc", 700, font=MONO, spacing=2)
    b += f'<path d="M{x_apply} 64H{x_apply+2*w+gap}" stroke="{t["acc"]}" stroke-width="2"/>'
    for i, (h, sub) in enumerate(stations):
        x = 60 + i * (w + gap)
        b += f'<rect x="{x}" y="{y}" width="{w}" height="96" rx="14" fill="{t["panel"]}" stroke="{t["line"]}"/>'
        b += f'<rect class="s" style="animation-delay:{i*1.5}s" x="{x}" y="{y}" width="{w}" height="96" rx="14" fill="none" stroke="{t["acc"]}"/>'
        b += text(x + 16, y + 32, h, t, 18, weight=650)
        for j, line in enumerate(sub):
            b += text(x + 16, y + 56 + j * 18, line, t, 13, "mute")
        if i < 5:
            b += f'<path d="M{x+w+4} {y+48}H{x+w+gap-4}" stroke="{t["mute"]}" stroke-width="1.6" fill="none" marker-end="url(#l-mute)"/>'
    # Rejections go back, with the reason.
    gate, agent = 60 + 2 * (w + gap) + w / 2, 60 + (w + gap) + w / 2
    b += f'<path d="M{gate} {y+100}V{y+138}H{agent}V{y+102}" stroke="{t["acc2"]}" stroke-width="1.6" fill="none" marker-end="url(#l-acc2)"/>'
    b += text((gate + agent) / 2, y + 158, "rejected, with the reason", t, 12.5, "acc2", 600, "middle", MONO)
    ver, app = 60 + 4 * (w + gap) + w / 2, 60 + 3 * (w + gap) + w / 2
    b += f'<path d="M{ver} {y+100}V{y+138}H{app}V{y+102}" stroke="{t["acc2"]}" stroke-width="1.6" fill="none" marker-end="url(#l-acc2)"/>'
    b += text((ver + app) / 2, y + 158, "missed: roll back, stop", t, 12.5, "acc2", 600, "middle", MONO)
    b += text(60, 290, "The agent has no write tool. Code checks its proposal; code applies it, one verified step at a time.", t, 15, "mute")
    return svg(1200, 318, b, t, "The agent loop: evidence, agent, gate, apply, verify, journal. Rejections return to the agent with a reason; a missed verification rolls back and stops")


for name, draw in [("loop", loop), ("hero", hero), ("how", how), ("stats", stats), ("stages", stages)]:
    for theme, t in THEMES.items():
        drawn = draw(t)
        if drawn:
            (OUT / f"{name}-{theme}.svg").write_text(drawn)
