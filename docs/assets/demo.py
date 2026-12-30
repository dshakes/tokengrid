"""Renders the README GIFs from the recorded lab output in docs/data.

    python3 docs/assets/demo.py

demo.gif is a terminal replay: the commands are the ones that were run, with
lab-only flags left out, and the lines under them are their recorded output,
condensed from JSON to one line per event. fleet.gif is the lab's eight GPUs before and after. Needs Chrome and
ImageMagick; the paths below are for macOS.
"""
import html, json, pathlib, re, subprocess, tempfile, textwrap

HERE = pathlib.Path(__file__).parent
DATA = HERE.parent / "data"
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
# The site's palette: serving blue, batch yellow, trouble coral, verified green.
BG, PANEL, LINE, TEXT, MUTE, ACC, ACC2, WARN, OK = "#0C0E13", "#13161D", "#262B36", "#E7EAF0", "#98A1B0", "#7C9BFF", "#D9B45A", "#EC7C62", "#55C492"
MONO = "ui-monospace,SFMono-Regular,Menlo,Consolas,monospace"
SANS = "-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif"


def load(name):
    p = DATA / name
    return json.loads(p.read_text()) if p.exists() and p.read_text().strip() else None


def events(run):
    if run and "changes" in run:  # an operator run
        return [{"event": c["outcome"], "step": c["step"]} for c in run["changes"]]
    return [e for e in (run or {}).get("events", []) if e["event"] != "proposed"]


def render(frames, size, out, colors=48):
    """frames: [(svg, delay in 1/100 s)]"""
    with tempfile.TemporaryDirectory() as tmp:
        args = ["magick"]
        for i, (svg, delay) in enumerate(frames):
            src, png = pathlib.Path(tmp, f"{i}.svg"), pathlib.Path(tmp, f"{i}.png")
            src.write_text(svg)
            subprocess.run([CHROME, "--headless=new", "--disable-gpu", "--hide-scrollbars", f"--window-size={size[0]},{size[1]}",
                            f"--screenshot={png}", f"file://{src}"], check=True, capture_output=True)
            args += ["(", str(png), "-set", "delay", str(delay), ")"]
        subprocess.run(args + ["-loop", "0", "-colors", str(colors), "-layers", "Optimize", str(out)], check=True)
    print(out.name, f"{out.stat().st_size // 1024} KB, {len(frames)} frames")


def terminal():
    op = (load("operate.json") or {}).get("operate")
    if not op:
        return
    wrap = lambda s, n=88: textwrap.wrap(re.sub(r"[`*]", "", s), n)
    script = [("cmd", TEXT, f'tokengrid operate "{op["goal"][:44]}…" --approve')]  # (kind, colour, text)
    changes, last = iter(op["changes"]), None
    for e in op["transcript"]:
        if e["kind"] == "say":
            script += [("out", TEXT, l) for l in wrap(e["text"])]
        elif e["kind"] == "call":
            last, i = e, e["input"]
            if e["tool"] != "finish":
                arg = f'{i["target"]} → {i["to"]}' if e["tool"] == "apply_change" else i.get("target") or (f'headroom {round(i["headroom"] * 100)}%' if "headroom" in i else "")
                script.append(("out", ACC2, f'  → {e["tool"]} {arg}'.rstrip()))
        elif last and last["tool"] == "apply_change":
            c = next(changes, None)
            good = e["ok"] and c and c["outcome"] == "verified"
            script.append(("out", OK if good else WARN, "  ✓ applied and verified, latency target held" if good else "  ✗ " + e["output"][:80]))
        elif not e["ok"]:
            script.append(("out", WARN, "  ✗ " + e["output"][:80]))
    done = sum(c["outcome"] == "verified" for c in op["changes"])
    script.append(("out", OK, f'{"goal met" if op["finish"] and op["finish"]["goal_met"] else "finished"} · {done} changes verified · {op["turns"]} turns · {op["tokens_used"]:,} tokens'))

    W, H, rows = 1000, 580, 21

    def frame(shown, typing=None):
        lines = list(shown) + ([("cmd", TEXT, typing + "▌")] if typing is not None else [])
        body = ""
        for i, (kind, colour, s) in enumerate(lines[-rows:]):
            y = 78 + i * 23
            if kind == "cmd":
                body += f'<text x="28" y="{y}" fill="{OK}">$</text>'
            body += f'<text x="{46 if kind == "cmd" else 28}" y="{y}" fill="{colour}" xml:space="preserve">{html.escape(s)}</text>'
        return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" font-family="{MONO}" font-size="14.5">'
                f'<rect width="{W}" height="{H}" fill="{BG}"/><rect x="8" y="8" width="{W-16}" height="{H-16}" rx="14" fill="{PANEL}" stroke="{LINE}"/>'
                + "".join(f'<circle cx="{32+i*20}" cy="32" r="6" fill="{LINE}"/>' for i in range(3))
                + f'<text x="{W/2}" y="37" fill="{MUTE}" text-anchor="middle" font-size="13">tokengrid · recorded in the lab</text>{body}</svg>')

    frames, shown, i = [], [], 0
    while i < len(script):
        kind, colour, s = script[i]
        if kind == "cmd":
            for cut in (len(s) // 3, 2 * len(s) // 3):
                frames.append((frame(shown, s[:cut]), 22))
            shown.append(script[i])
            frames.append((frame(shown), 60))
            i += 1
        else:
            j = i
            while j < len(script) and script[j][0] == "out" and j - i < 3:
                shown.append(script[j])
                j += 1
            frames.append((frame(shown), 55))
            i = j
    frames[-1] = (frames[-1][0], 450)
    render(frames, (W, H), HERE / "demo.gif")


def fleet():
    advice, run = load("advice.json"), (load("operate.json") or {}).get("operate")
    if not advice:
        return
    base = [dict(model=c["model"].removeprefix("lab/"), type=c["gpu_type"], n=c["current"], idle=c["peak_tokens_per_sec"] <= 0,
                 dep="-".join((c["pods"] or [""])[0].split("-")[:-2])) for c in advice["changes"]]

    def after(state, r):
        groups, batch = [dict(g) for g in state[0]], dict(state[1])
        for e in events(r):
            if e["event"] != "verified":
                continue
            q = re.match(r"clusterqueue/[^/]+/(.+)", e["step"]["target"])
            if q:
                batch[q.group(1)] = e["step"]["to"]
            for g in groups:
                if g["dep"] == e["step"]["target"]:
                    g["n"] = e["step"]["to"]
        return groups, batch

    s0 = (base, {})
    moments = [("Before", "as the agent found it", s0)]
    if events(run):
        moments.append(("After the agent's cycle", "three changes it chose, each verified against the latency target", after(s0, run)))
    short = lambda t: "A100" if "A100" in t else "L40S" if "L40S" in t else t
    W, H, frames = 1000, 380, []
    for n, (title, note, (groups, batch)) in enumerate(moments):
        body = f'<text x="40" y="58" fill="{TEXT}" font-size="26" font-weight="700">{title}</text><text x="40" y="86" fill="{MUTE}" font-size="16">{note}</text>'
        body += "".join(f'<circle cx="{930+i*18-18*len(moments)+18}" cy="52" r="5" fill="{ACC if i == n else LINE}"/>' for i in range(len(moments)))
        for row, (gtype, total) in enumerate(advice["gpus"].items()):
            tiles = [("serving" if not g["idle"] else "cold", g["model"]) for g in groups if g["type"] == gtype for _ in range(g["n"])]
            spare = next((v for k, v in batch.items() if k.lower() == short(gtype).lower()), 0)
            while len(tiles) < total:
                tiles.append(("batch", "batch") if spare > 0 else ("free", "free"))
                spare -= 1
            y = 118 + row * 122
            body += f'<text x="40" y="{y+52}" fill="{MUTE}" font-family="{MONO}" font-size="15">{short(gtype)}</text>'
            for i, (kind, name) in enumerate(tiles):
                colour = {"serving": ACC, "cold": WARN, "batch": ACC2, "free": LINE}[kind]
                x = 120 + i * 215
                body += (f'<rect x="{x}" y="{y}" width="195" height="92" rx="14" fill="{colour}" fill-opacity="{0 if kind == "free" else .14}" stroke="{colour}" '
                         f'stroke-width="1.6" {"stroke-dasharray=\'6 6\'" if kind == "free" else ""}/>'
                         f'<text x="{x+18}" y="{y+40}" fill="{TEXT}" font-size="20" font-weight="650">{name}</text>'
                         f'<text x="{x+18}" y="{y+66}" fill="{MUTE}" font-family="{MONO}" font-size="14">{ {"serving": "serving", "cold": "held, idle", "batch": "handed to batch", "free": ""}[kind] }</text>')
        frames.append((f'<svg xmlns="http://www.w3.org/2000/svg" width="{W}" height="{H}" font-family="{SANS}"><rect width="{W}" height="{H}" fill="{BG}"/>'
                       f'<rect x="8" y="8" width="{W-16}" height="{H-16}" rx="18" fill="{BG}" stroke="{LINE}"/>{body}</svg>', 260))
    render(frames, (W, H), HERE / "fleet.gif", colors=32)


terminal()
fleet()
