"""The pictures to hand over: `python3 final.py <out folder>`."""
import sys, os
sys.path.insert(0, os.path.dirname(__file__))
import term, design
from term import CW, LH, PAD

def at(s, text, row_from=0):
    rows = s.text().split("\n")
    for y in range(row_from, len(rows)):
        x = rows[y].find(text)
        if x >= 0:
            return x, y
    raise KeyError(text)

def legend_html(legend):
    return "".join('<div><b class="n">%s</b>%s</div>' % (n, t) for n, t in legend)

def doc(title, says, cols_html, width, height, out, scale=2):
    body = '<h1>%s</h1><p style="white-space:normal;max-width:%dpx">%s</p>%s' % (title, width - 80, says, cols_html)
    return term.shot(term.page(body), out, int(width), int(height), scale)

def column(head, s_cells, size, marks=(), legend=(), last=False):
    w, h = term.term_size(*size)
    return '<div class="col"%s><h2>%s</h2>%s<div class="legend" style="max-width:%dpx">%s</div></div>' % (
        ' style="margin-right:0"' if last else "", head, term.term(s_cells, marks), w, legend_html(legend)), w, h

def build(out, today_dir):
    os.makedirs(out, exist_ok=True)
    design.all_()
    S = design.SHOTS
    made = []

    # 1. Today beside new.
    s = S["140_main"]
    x1, y1 = at(s, "5 to answer")
    xf, yf = at(s, "Finished: fine to close?")
    xw, yw = at(s, " Work ")
    xq, yq = at(s, "May it stop asking")
    xb, yb = at(s, "↓ opt+↓ next part")
    xc, yc = at(s, "on · ctrl+x")
    marks = [
        (x1, y1, s.cols - x1, 1, "1"),
        (1, yq, 70, 1, "2", "right"),
        (1, yf, 100, 4, "3", "right"),
        (1, yw, s.cols - 1, yb - yw, "4"),
        (xc - 1, yc, 36, 1, "5", "right"),
    ]
    legend = [
        ("1", "The top row says how things stand: what you have to answer or close, what is stuck, worked on, waiting, queued."),
        ("2", "When the assistant wants to decide more by itself, it asks as a plain question."),
        ("3", "What is built says so and since when. You close it with one key, or say what is missing."),
        ("4", "Work lists each thing once, by what happens with it: stuck, being worked on (by which session, last active when), waiting (for what), queued."),
        ("5", "The assistant's own settings and sessions are off this list, on a page of their own: ctrl+x from anywhere, or the list's last line."),
    ]
    today = term.read_cells(os.path.join(today_dir, "140x40_01_first-look.html"))
    a, w1, h1 = column("Today (1.91.0)", today, (140, 40))
    b, w2, h2 = column("New", s.cells(), (140, 40), marks, legend, last=True)
    made.append(doc("The assistant's page: today and new",
        "The same made-up shop on both. New: what needs you comes first and is only what you can act on, then what happened, then the work by what happens with it.",
        a + b, w1 + w2 + 28 + 56, h1 + 48 + 110 + 26 * len(legend), os.path.join(out, "1-today-and-new.png"), scale=2))

    def one(name, shot_name, title, says, marks_of=None, legend=()):
        s = S[shot_name]
        marks = marks_of(s) if marks_of else []
        c, w, h = column("", s.cells(), (s.cols, s.rows), marks, legend, last=True)
        c = c.replace("<h2></h2>", "")
        made.append(doc(title, says, c, w + 56, h + 48 + 90 + 30 * len(legend), os.path.join(out, name + ".png")))

    one("2-answering", "140_answered", "After an answer",
        "You pressed 1 and Enter. The answer goes out at once, with no wait. Its line stays until the session has read it, and until then Enter on it changes it. The next question is open; the cursor never stands on one of its choices.")
    one("3-closing", "140_closed", "Closing what is finished",
        "The cursor was on “Postcode check” and you pressed 1. It is closed at once; its row stays a few seconds so that Enter can take it back. 2 would let you write what is missing.")
    one("4-a-request", "140_request", "One request, opened",
        "Enter on a row under Work opens it in place: what you asked, how far it is through the project's steps, its parts, what you wrote about it, and what you can do. The steps show only here.")
    one("5-settings", "140_level_3", "The assistant's settings and sessions",
        "Its own page: ctrl+x from anywhere on the list, or the list's last line. Here “Releases” is open and shows its three levels; its row says where it is at now. The bottom row always says what Enter would do, and that Esc changes nothing.")

    # 6. 80 columns: the top and further down.
    a, w1, h1 = column("80 columns, 24 rows", S["80_main"].cells(), (80, 24))
    b, w2, h2 = column("Further down", S["80_lower"].cells(), (80, 24), last=True)
    made.append(doc("In a small window", "The same parts in the same order; the top row still says how things stand.",
        a + b, w1 + w2 + 28 + 56, h1 + 48 + 120, os.path.join(out, "6-small-window.png")))

    # The rest, plain, for whoever wants to see more.
    for name in ("140_closing", "140_after", "140_wish_sent", "140_lower", "140_itself", "140_level_esc", "140_level_set", "140_sessions", "120_main", "80_itself"):
        s = S[name]
        w, h = term.term_size(s.cols, s.rows)
        made.append(term.shot(term.page(term.term(s.cells())), os.path.join(out, "more-" + name + ".png"), int(w + 56), int(h + 48)))
    return made

if __name__ == "__main__":
    for m in build(sys.argv[1], sys.argv[2]):
        print(m)
