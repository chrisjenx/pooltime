"""Terminal pictures: cells as HTML, pages of them, and PNGs by headless Chrome."""
import os, subprocess, tempfile, html as _html, unicodedata

CW, LH, PAD = 8.4, 18, 14
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
CSS = """
html,body{margin:0;background:#e9eaee;font-family:-apple-system,Helvetica,Arial,sans-serif;color:#1b1d23}
.term{background:#141414;border-radius:8px;padding:%dpx;display:inline-block;box-shadow:0 2px 10px rgba(0,0,0,.25);position:relative}
.term pre{margin:0;font:14px/%dpx Menlo,monospace;color:#d8d8d8}
.term pre b{display:inline-block;width:%.1fpx;height:%dpx;font-weight:normal;vertical-align:top;overflow:visible;white-space:pre}
h1{font-size:22px;margin:0 0 4px 0} h2{font-size:17px;margin:0 0 8px 0;font-weight:600}
p{margin:0 0 10px 0;font-size:15px;line-height:1.4;color:#3b3f4a}
.col{display:inline-block;vertical-align:top;margin-right:28px}
.wrap{padding:24px 28px;white-space:nowrap}
.mark{position:absolute;border:2px solid #ff9f0a;border-radius:6px;box-sizing:border-box;pointer-events:none}
.num{position:absolute;background:#ff9f0a;color:#141414;font:bold 13px/20px -apple-system,Helvetica;width:20px;height:20px;border-radius:10px;text-align:center}
.legend{font-size:15px;line-height:1.5;color:#1b1d23;white-space:normal;margin-top:12px}
.legend b.n{display:inline-block;background:#ff9f0a;color:#141414;font:bold 13px/20px -apple-system,Helvetica;width:20px;height:20px;border-radius:10px;text-align:center;margin-right:6px}
""" % (PAD, LH, CW, LH)

def term_size(cols, rows):
    return (cols * CW + 2 * PAD, rows * LH + 2 * PAD)

def read_cells(path):
    """The per-cell HTML that the Rust test wrote."""
    return open(path, encoding="utf-8").read()

def term(cells, marks=()):
    """A terminal; marks are (x, y, w, h, n) in cells, drawn as numbered frames."""
    extra = ""
    for m in marks:
        (x, y, w, h, n), side = m[:5], (m[5] if len(m) > 5 else "left")
        left, top = PAD + x * CW - 4, PAD + y * LH - 2
        wide = w * CW + 8
        extra += '<div class="mark" style="left:%.1fpx;top:%.1fpx;width:%.1fpx;height:%.1fpx"></div>' % (left, top, wide, h * LH + 4)
        if n:
            nx = left - 22 if side == "left" else left + wide + 2
            extra += '<div class="num" style="left:%.1fpx;top:%.1fpx">%s</div>' % (nx, top - 1, n)
    return '<div class="term"><pre>%s</pre>%s</div>' % (cells, extra)

def page(body):
    return '<!doctype html><meta charset="utf-8"><style>%s</style><div class="wrap">%s</div>' % (CSS, body)

def shot(doc, out, width, height, scale=2):
    out = os.path.abspath(out)
    src = out[:-4] + ".html"
    open(src, "w", encoding="utf-8").write(doc)
    with tempfile.TemporaryDirectory() as prof:
        subprocess.run([CHROME, "--headless=new", "--use-mock-keychain", "--password-store=basic",
            "--user-data-dir=" + prof, "--no-first-run", "--disable-gpu", "--hide-scrollbars",
            "--force-device-scale-factor=%d" % scale, "--window-size=%d,%d" % (width, height),
            "--screenshot=" + out, "file://" + src], check=True, capture_output=True, timeout=120)
    return out

# Colours of the view.
GREY, AMBER, GREEN, RED, WHITE, DARK, BLUE = "#999999", "#ffaf00", "#5fd75f", "#ff5f5f", "#ffffff", "#5a5a5a", "#8787ff"

def wide(ch):
    return unicodedata.east_asian_width(ch) in ("W", "F")

class Screen:
    """A made-up screen of cols x rows, written by hand."""
    def __init__(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.c = [[(" ", None, None, False) for _ in range(cols)] for _ in range(rows)]
    def put(self, x, y, text, fg=None, bold=False, bg=None):
        for ch in text:
            if 0 <= x < self.cols and 0 <= y < self.rows:
                self.c[y][x] = (ch, fg, bg, bold)
            x += 1
        return x
    def line(self, y, parts, x=0):
        """parts: strings or (text, fg[, bold[, bg]])"""
        for p in parts:
            if isinstance(p, str):
                p = (p,)
            x = self.put(x, y, *p)
        return x
    def right(self, y, parts, end=None):
        end = self.cols if end is None else end
        n = sum(len(p if isinstance(p, str) else p[0]) for p in parts)
        return self.line(y, parts, end - n)
    def text(self):
        return "\n".join("".join(c[0] for c in row).rstrip() for row in self.c)
    def cells(self):
        out = []
        for row in self.c:
            for (ch, fg, bg, bold) in row:
                out.append('<b style="color:%s;background:%s;font-weight:%s">%s</b>' % (
                    fg or "#d8d8d8", bg or "transparent", "bold" if bold else "normal", _html.escape(ch)))
            out.append("\n")
        return "".join(out)
