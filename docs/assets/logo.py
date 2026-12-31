#!/usr/bin/env python3
"""The tokengrid logo: nine GPUs half used, then the work packed onto five and four set free.

Writes logo.svg (animated mark), logo-wordmark-light.svg and -dark.svg (animated, one for
each theme) and logo.gif (the same loop on the site's dark ink, for places that cannot
animate an SVG). Run from anywhere: python3 docs/assets/logo.py. The GIF needs ImageMagick and macOS's Menlo.
"""

import pathlib
import subprocess
import tempfile

HERE = pathlib.Path(__file__).parent
CELL, GAP, PAD, R = 24, 6, 6, 6
KEPT = {(0, 0), (1, 0), (2, 0), (1, 1), (1, 2)}  # the five that keep working spell a T
HALF, FULL, FREE = 0.42, 1.0, 0.13
LOOP = 6.0  # seconds: 15% spread out, pack by 35%, hold to 85%, spread again
FONT = "/System/Library/Fonts/Menlo.ttc"  # the GIF only; the SVGs use the reader's own
BLUE, CYAN, INK, PAPER = "#4A6CFF", "#1FCFC0", "#F3F4F8", "#06070C"


def ease(x):
    return x * x * (3 - 2 * x)


def opacity(kept, t):
    """Opacity of a cell at t in 0..1 of the loop; the same curve the CSS keyframes draw."""
    end = FULL if kept else FREE
    if t < 0.15:
        return HALF
    if t < 0.35:
        return HALF + (end - HALF) * ease((t - 0.15) / 0.20)
    if t < 0.85:
        return end
    return end + (HALF - end) * ease((t - 0.85) / 0.15)


def mix(x, y):
    """The gradient's colour at a cell, for the GIF: ImageMagick does not draw the gradient."""
    a, b = (tuple(int(c[k : k + 2], 16) for k in (1, 3, 5)) for c in (BLUE, CYAN))
    return "#" + "".join(f"{round(p + (q - p) * (x + y) / 4):02X}" for p, q in zip(a, b))


def cells(at=None):
    out = []
    for y in range(3):
        for x in range(3):
            kept = (x, y) in KEPT
            if at is None:
                look = f'fill="url(#g)" class="{"k" if kept else "f"}"'
            else:
                look = f'fill="{mix(x, y)}" opacity="{opacity(kept, at):.3f}"'
            out.append(
                f'<rect x="{PAD + x * (CELL + GAP)}" y="{PAD + y * (CELL + GAP)}" '
                f'width="{CELL}" height="{CELL}" rx="{R}" {look}/>'
            )
    return "".join(out)


STYLE = f"""<style>
.k{{opacity:{FULL};animation:k {LOOP}s ease-in-out infinite}}
.f{{opacity:{FREE};animation:f {LOOP}s ease-in-out infinite}}
@keyframes k{{0%,15%{{opacity:{HALF}}}35%,85%{{opacity:{FULL}}}100%{{opacity:{HALF}}}}}
@keyframes f{{0%,15%{{opacity:{HALF}}}35%,85%{{opacity:{FREE}}}100%{{opacity:{HALF}}}}}
@media (prefers-reduced-motion:reduce){{.k,.f{{animation:none}}}}
.w{{font:650 44px ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;letter-spacing:-1.5px}}
</style>"""
GRAD = (
    f'<defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x1="6" y1="6" x2="90" y2="90">'
    f'<stop stop-color="{BLUE}"/><stop offset="1" stop-color="{CYAN}"/></linearGradient></defs>'
)
TITLE = "<title>tokengrid</title>"


def svg(width, body, style=STYLE, bg=""):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} 96" width="{width}" height="96" '
        f'role="img">{TITLE}{style}{GRAD}{bg}{body}</svg>\n'
    )


def word(fill):
    return f'<text x="112" y="63" class="w" fill="{fill}">tokengrid</text>'


(HERE / "logo.svg").write_text(svg(96, cells()))
for theme, fill in (("light", "#0A0E1C"), ("dark", INK)):
    (HERE / f"logo-wordmark-{theme}.svg").write_text(svg(372, cells() + word(fill)))

# The GIF: 20 frames a second, drawn from the same curve.
frames = int(LOOP * 20)
with tempfile.TemporaryDirectory() as tmp:
    names = []
    for i in range(frames):
        bg = f'<rect width="420" height="144" x="-24" y="-24" fill="{PAPER}"/>'
        frame = (
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="-24 -24 420 144" width="840" height="288">'
            f"{bg}{cells(i / frames)}</svg>"
        )
        name = f"{tmp}/{i:03}.svg"
        pathlib.Path(name).write_text(frame)
        names.append(name)
    subprocess.run(
        [
            "magick",
            "-delay",
            "5",
            "-loop",
            "0",
            *names,
            "-font",
            FONT,
            "-pointsize",
            "88",
            "-fill",
            INK,
            "-annotate",
            "+272+176",
            "tokengrid",
            "+dither",
            "-layers",
            "Optimize",
            str(HERE / "logo.gif"),
        ],
        check=True,
    )
print("wrote logo.svg, logo-wordmark-light.svg, logo-wordmark-dark.svg, logo.gif")
