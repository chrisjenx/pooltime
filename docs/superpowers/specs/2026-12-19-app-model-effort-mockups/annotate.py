"""Caption each mockup with its space cost and build overview.png. Usage: annotate.py RAW_DIR OUT_DIR"""
import sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

raw, out = Path(sys.argv[1]), Path(sys.argv[2])
out.mkdir(parents=True, exist_ok=True)
F = "/System/Library/Fonts/Supplemental/Arial.ttf"
FB = "/System/Library/Fonts/Supplemental/Arial Bold.ttf"


def meta(name):
    d = {}
    for line in (raw / f"{name}.txt").read_text().splitlines():
        k, v = line.split("=", 1)
        d[k] = v
    return d


TITLES = {
    "today": "TODAY (baseline)",
    "a": "A: model button in composer row",
    "b": "B: model in top-bar subtitle",
    "c": "C: tonal chip, pending inside chip",
}


def caption(name):
    m = meta(name)
    parts = name.split("-")
    if parts[0] in TITLES:
        v, size, kb = parts[0], parts[1], parts[2]
        pending = "pending" in parts
        base = meta(f"today-{size}-{kb}")
        t, bt = float(m["transcript"]), float(base["transcript"])
        d = t - bt
        title = TITLES[v] + (" - switching" if pending else "")
        sub = f"{m['window']} dp, keyboard {'OPEN (2-line draft)' if kb == 'open' else 'closed'}"
        if v == "today":
            cost = f"transcript {t:.0f} dp (baseline)"
        else:
            cost = f"transcript {t:.0f} dp = {d:+.0f} dp vs today ({d / bt * 100:+.1f}%)"
        if v == "b" and kb == "open":
            title = "B: subtitle - HIDDEN while typing"
        return title, sub, cost
    if name.startswith("sheet"):
        dark = "dark" in name
        return ("Sheet: model and effort" + (" (dark)" if dark else ""), f"{m['window']} dp",
                f"sheet {float(m['sheet']):.0f} dp tall (modal; no permanent cost)")
    if name.startswith("list"):
        return ("Session list" + (" + model pill" if "pill" in name else " (today)"), f"{m['window']} dp",
                "pill sits in the existing meta row: +0 dp per row")
    if name.startswith("new-session"):
        b = float(m["startButtonBottom"])
        return ("New session" + (" + Model/Effort pickers" if "pickers" in name else " (today)"), f"{m['window']} dp",
                f"Start button bottom at {b:.0f} dp" + (" (+152 dp vs today)" if "pickers" in name else ""))
    return name, "", ""


def annotate(img, title, sub, cost, scale):
    f1 = ImageFont.truetype(FB, int(15 * scale))
    f2 = ImageFont.truetype(F, int(12 * scale))
    band = int(66 * scale)
    w, h = img.size
    canvas = Image.new("RGB", (w, h + band), (32, 33, 36))
    canvas.paste(img.convert("RGB"), (0, band))
    d = ImageDraw.Draw(canvas)
    pad = int(8 * scale)
    d.text((pad, pad), title, font=f1, fill=(255, 255, 255))
    d.text((pad, pad + int(20 * scale)), sub, font=f2, fill=(189, 193, 198))
    d.text((pad, pad + int(37 * scale)), cost, font=f2, fill=(255, 214, 102))
    return canvas


for png in sorted(raw.glob("*.png")):
    name = png.stem
    img = Image.open(png)
    scale = img.size[0] / 412 * (412 / 360 if img.size[0] < 800 else 1)
    title, sub, cost = caption(name)
    annotate(img, title, sub, cost, img.size[0] / 412).save(out / f"{name}.png", optimize=True)

# Overview: typical phone, keyboard open, side by side.
cols = ["today-typical-open", "a-typical-open", "a-typical-open-pending", "b-typical-open", "b-typical-closed",
        "c-typical-open", "c-typical-open-pending", "sheet-typical"]
tiles = []
for name in cols:
    img = Image.open(raw / f"{name}.png").convert("RGB")
    img = img.resize((412, round(img.size[1] * 412 / img.size[0])), Image.LANCZOS)
    tiles.append(annotate(img, *caption(name), 1.0))
gap = 16
W = sum(t.size[0] for t in tiles) + gap * (len(tiles) + 1)
H = max(t.size[1] for t in tiles) + gap * 2 + 40
sheet = Image.new("RGB", (W, H), (18, 18, 20))
d = ImageDraw.Draw(sheet)
d.text((gap, 12), "Model/effort control: space cost on a 412x915 dp phone (keyboard stand-in 300 dp). "
       "Transcript height today with keyboard open: 459 dp.", font=ImageFont.truetype(FB, 20), fill=(255, 255, 255))
x = gap
for t in tiles:
    sheet.paste(t, (x, gap + 40))
    x += t.size[0] + gap
sheet.save(out / "overview.png", optimize=True)
print("ok", len(list(out.glob('*.png'))))
