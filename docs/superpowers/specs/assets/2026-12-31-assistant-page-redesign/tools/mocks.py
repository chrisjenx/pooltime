"""The redrawn page of an assistant's list, as made-up screens. Design only: nothing here is built."""
import sys, os
sys.path.insert(0, os.path.dirname(__file__))
from term import *

AMBER, GREY, DIM, WHITE, TEXT, LIT, GREEN, RED = "#ffc107", "#999999", "#666666", "#ffffff", "#d8d8d8", "#b1b9f9", "#4eba65", "#e5534b"

def g(t): return (t, GREY)
def d(t): return (t, DIM)
def w(t): return (t, WHITE)
def b(t): return (t, WHITE, True)
def a(t): return (t, AMBER)
def ab(t): return (t, AMBER, True)
def gr(t): return (t, GREEN)
def l(t): return (t, LIT)
def r(t): return (t, RED)

def plen(parts):
    return sum(len(p if isinstance(p, str) else p[0]) for p in parts)

def cut(text, n):
    return text if len(text) <= n else text[: max(n - 1, 0)] + "…"

def pad(text, n):
    return cut(text, n).ljust(n)

class Row:
    def __init__(self, left=(), right=(), tag=None):
        self.left, self.right, self.tag = list(left), list(right), tag

def band(title, cols, label="", colour=WHITE):
    """A part of the page: its name, and a rule to the edge with what the columns are."""
    left = [(title, colour, True), " "]
    end = [g(" " + label + " "), d("──")] if label else []
    n = cols - 1 - plen(left) - plen(end)
    return Row([" "] + left + [d("─" * (n - 1))] + end, tag="band:" + title)

def head(sign, colour, name, count, cols, label=""):
    """A group inside Work."""
    left = [" ", (sign, colour), " ", (name, TEXT, True), g("  %s" % count)]
    return Row(left, [g(label)] if label else [], tag="head:" + name)

def screen(cols, rows, top, body, scroll=0, below="", field=None, hint=("", ""), tray=(), cursor_in_field=True):
    s = Screen(cols, rows)
    s.line(0, top[0])
    s.right(0, top[1])
    low = rows - 3 - len(tray)
    room = low - 2
    for i, row in enumerate(body[scroll: scroll + room]):
        y = 2 + i
        s.line(y, row.left)
        if row.right:
            s.put(cols - plen(row.right) - 2, y, "  ")
            s.right(y, row.right)
    for i, t in enumerate(tray):
        s.line(low - 0 + i - 0, t) if False else None
    # The rule over the field says what is further down.
    y = rows - 3 - len(tray)
    end = [g(" ↓ " + below + " "), d("──")] if below else []
    s.line(y, [d("─" * (cols - plen(end)))] + end)
    for i, t in enumerate(tray):
        s.line(y + 1 + i, t)
    fy = rows - 2
    if field is None:
        s.line(fy - 0, [])
    y = rows - 3 + 0
    # field, rule, hint: the last three rows are rule/field/hint when there is no tray
    s2 = rows - 2
    return s, (y, s2)

def page(cols, rows, top, body, scroll=0, below="", field="", placeholder=True, hint=("", ""), tray=()):
    """top: (left parts, right parts); body: rows; then rule, tray, field, rule, hint."""
    s = Screen(cols, rows)
    s.line(0, top[0])
    s.right(0, top[1])
    bottom = 4 + len(tray)
    room = rows - 2 - bottom
    shown = body[scroll: scroll + room]
    # A part's name never stands alone at the end of the window.
    while shown and len(body) > scroll + room and (shown[-1].tag or "").startswith(("band:", "head:")):
        shown = shown[:-1]
    for i, row in enumerate(shown):
        y = 2 + i
        s.line(y, row.left)
        if row.right:
            x = cols - plen(row.right)
            s.put(x - 2, y, "  ")
            s.line(y, row.right, x)
    y = rows - bottom
    end = [g(" ↓ " + below + " "), d("──")] if below else []
    s.line(y, [d("─" * (cols - plen(end)))] + end)
    for i, t in enumerate(tray):
        s.line(y + 1 + i, t)
    y = rows - 3
    if placeholder:
        s.line(y, [g("❯ "), (field[:1], "#141414", False, TEXT), g(field[1:])])
    else:
        x = s.line(y, [g("❯ "), w(field)])
        s.put(x, y, " ", "#141414", False, TEXT)
    s.line(rows - 2, [d("─" * cols)])
    s.line(rows - 1, ["  ", g(hint[0])])
    s.right(rows - 1, [g(hint[1] + " ")])
    return s

def find(body, tag):
    for i, row in enumerate(body):
        if row.tag == tag:
            return i
    raise KeyError(tag)

FIELD = "a wish, an idea or a question for the assistant"
