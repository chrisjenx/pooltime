"""The new page, drawn: `python3 design.py <out folder> [only]`. Design only: nothing here is built."""
import sys, os
sys.path.insert(0, os.path.dirname(__file__))
from mocks import *
import term

def top(cols, what="list", answer=5, close=3):
    left = [b("shop"), g(" assistant")]
    if what == "assistant":
        return (left + [g(" › "), b("its settings and sessions")], [])
    if cols >= 120:
        left += [g("   on · ctrl+x: its settings, pause")]
        right = [ab("%d to answer · %d to close" % (answer, close)), g("  ·  "), r("2 stuck"), g(" · 9 being worked on · 7 waiting · 18 queued")]
    else:
        left = [b("shop")]
        right = [ab("%d to answer · %d to close" % (answer, close)), g(" · "), r("2 stuck"), g(" · 9 worked on · 7 waiting · 18 queued")]
    return (left, right)

def widths(cols):
    """Title, session and last-active columns."""
    if cols >= 130: return 34, 14, 11
    if cols >= 110: return 31, 13, 10
    return 26, 10, 8

def question(cols, open_=True, cursor="pictures"):
    rows = [Row([" ", a("?"), " ", b("Show the delivery day in the cart like this?") if open_ else "Show the delivery day in the cart like this?"], [g("cart    3h")], tag="q1")]
    if not open_:
        return rows
    rows.append(Row(["   ", w(cut("Today the cart says “2 to 4 days”. 9 customers asked for the day last month.", cols - 4))]))
    if cols >= 100:
        rows.append(Row())
    def lead(k): return (" ❯ ", LIT) if cursor == k else "   "
    def st(k, t): return (t, LIT) if cursor == k else t
    rows.append(Row([lead("pictures"), ("▣ See 2 pictures: today, new", LIT), g("   in your browser")]))
    rows.append(Row([lead(1), st(1, "1 Yes"), gr("  ✦ the assistant's pick: you wanted less to read, and this is one line" if cols >= 100 else "  ✦ the assistant's pick: less to read")]))
    rows.append(Row([lead(2), st(2, "2 Yes, but only on phones")]))
    rows.append(Row([lead(3), st(3, "3 No, leave it as it is")]))
    rows.append(Row([lead(4), st(4, "4 ✎ In my own words")]))
    if cols >= 100:
        rows.append(Row())
    return rows

DONE = [("Postcode check", "live in the shop since yesterday 18:10 · release 2.4"),
        ("Faster search", "live in the shop since yesterday 18:10 · release 2.4"),
        ("Wish list", "live in the shop since Monday · release 2.3")]

def needs(cols, first=None, cursor="pictures", on_done=None, closed=None, second=None, count=3):
    T, S, L = widths(cols)
    rows = [band("Needs you", cols, "who asks · since", AMBER)]
    rows += first if first is not None else question(cols, cursor=cursor)
    def q(sign, text, who, age, tag=None):
        return Row([" ", a(sign), " ", text], [g("%s%6s" % (who, age))], tag=tag)
    rows += second if second is not None else [q("?", "Delete the 340 test orders from last spring?", "clean orders", "1h", "q2")]
    rows.append(q("?", "images wants to run a command", "images", "40m"))
    rows.append(q("?", "Pay for the address service? About 12 € a month", "the assistant", "20m"))
    ask = "May it stop asking about changes that match pictures you approved?" if cols >= 100 else "May it skip asking about looks you approved?"
    rows.append(Row([" ", a("?"), " ", ask], [g("%s%6s" % ("the assistant", "5m"))], tag="change"))
    if cols >= 100:
        rows.append(Row())
    rows.append(Row([" ", a("✓"), " ", ("Finished: fine to close?", TEXT, True), g("  %d" % count)], tag="finished"))
    for i, (t, says) in enumerate(DONE):
        if closed == i:
            rows.append(Row([(" ❯ ", LIT), g(pad(t, T)), " ", gr("closed"), g(" just now")]))
            continue
        on = on_done == i
        lead = (" ❯ ", LIT) if on else "   "
        says = says if cols >= 100 else says.replace("live in the shop", "live")
        rows.append(Row([lead, (pad(t, T), LIT if on else TEXT), " ", g(cut(says, cols - T - 6))], tag="done%d" % i))
    return rows

WORKING = [
    ("Coupons can be combined", "coupons", "now", "tests are running · 3 of 5 parts done"),
    ("Vouchers that expire", "vouchers", "now", "writes the reminder mail · 2 of 4 parts done"),
    ("Refund without a call", "refund", "40s ago", "the form is done, the mail is still to do"),
    ("Search suggests products", "search", "now", "the index is built, the search box is still to do"),
    ("Login with a code by mail", "login", "now", "its 2 subagents run the tests"),
    ("Export of the order history", "export", "now", "started 50 minutes ago"),
    ("Sort by delivery time", "sorting", "1m ago", "started 25 minutes ago"),
    ("Faster checkout on phones", "checkout", "now", "answers the review of #244"),
    ("Address step", "address", "now", "second review of #240, one remark left"),
]
WAITING = [
    ("Cart remembers you", "the checks of #241", "in 50m", "in 50m"),
    ("Fewer steps to pay", "the checks of #238", "in 50m", "in 50m"),
    ("Dark footer", "a review of #246", "in 2h", "in 2h"),
    ("Order mails go out twice", "the next release: #236 is merged", "tomorrow, 08:00", "tomorrow"),
    ("Footer links to the returns page", "the next release: #243 is merged", "tomorrow, 08:00", "tomorrow"),
    ("Receipt as a PDF", "the next release: #239 is merged", "tomorrow, 08:00", "tomorrow"),
    ("Phone number is asked for again", "the delivery service's answer", "tomorrow, 09:00", "tomorrow"),
]
STUCK = [
    ("Search by colour", "nobody is on it: its session ended 6h ago", "40m ago"),
    ("Sizes in a table", "its session sizes did nothing for 3h", "2h ago"),
]

def work(cols, cursor=None, opened=None):
    T, S, L = widths(cols)
    wide = cols >= 100
    rows = [band("Work", cols)]
    rows.append(Row([" ", r("!"), " ", ("stuck", TEXT, True), g("  2"), g("   the assistant has to get these going again" if wide else "   the assistant's to get going")], [g("it was told")] if wide else [], tag="head:stuck"))
    for i, (t, says, told) in enumerate(STUCK):
        rows.append(Row(["   ", pad(t, T), " ", cut(says, cols - T - 6)], [g(told)] if wide else [], tag="stuck%d" % i))
    rows.append(head("●", GREEN, "being worked on", 9, cols, "session · last active · what it says" if wide else "session · last active"))
    for i, (t, who, life, says) in enumerate(WORKING):
        if opened == i:
            rows += request_open(cols)
            continue
        on = cursor == ("working", i)
        lead = (" ❯ ", LIT) if on else "   "
        left = [lead, (pad(t, T), LIT if on else TEXT), " ", g(pad(who, S)), (pad(life, L), GREEN if life == "now" else GREY), " "]
        left += [g(cut(says, cols - plen(left) - 1))]
        rows.append(Row(left, tag="working%d" % i))
    rows.append(head("◷", GREY, "waiting", 7, cols, "for what · next look"))
    for i, (t, what, when, short) in enumerate(WAITING):
        end = when if wide else short
        left = ["   ", pad(t, T), " ", g("for "), cut(what, cols - T - 10 - len(end) - 2)]
        rows.append(Row(left, [g(end)], tag="waiting%d" % i))
    more = "   nobody has begun these · next: Gift cards, Shop in French, …" if cols >= 110 else "   not begun · next: Gift cards"
    rows.append(Row([" ", g("▸ "), ("queued", TEXT, True), g("  18"), g(cut(more, cols - 14))], tag="head:queued"))
    return rows

def request_open(cols):
    T, S, L = widths(cols)
    k = 13
    def line(label, parts):
        return Row(["     ", g(pad(label, k))] + parts)
    rows = [Row([("❯", LIT), g("▾ "), b(pad("Coupons can be combined", T))], tag="open")]
    rows.append(line("You asked", [w(cut("“people should be able to use two coupons at once, but never below zero”", cols - k - 20)), g("   yesterday")]))
    far = [gr("✓ planned"), g(" → "), b("● building"), g(" → ○ in review → ○ merged → ○ live → ○ you look")]
    rows.append(line("How far", far))
    parts = [gr("✓ two fields  ✓ the sum  ✓ never below zero"), "  ", w("● mail"), g("  ○ refund")]
    if cols < 100:
        parts = [gr("✓ 3 done"), "  ", w("● mail"), g("  ○ refund")]
    rows.append(line("Its 5 parts", parts))
    rows.append(line("Who", ["the session coupons", g(", last active "), gr("now"), g(": "), "tests are running"]))
    rows.append(line("You wrote", [w("“is the mail part in this release?”"), g("   not read by the assistant yet")]))
    rows.append(Row())
    rows.append(Row(["     → Open its session, coupons"]))
    rows.append(Row(["     ▣ Pull request #229", g("   in your browser")]))
    rows.append(Row(["     ✎ Tell the assistant something about this"]))
    rows.append(Row(["     Drop it…", g("   says first what happens to the session and #229")]))
    rows.append(Row())
    return rows

def happened(cols):
    wide = cols >= 100
    rows = [band("Since you were here yesterday, 11:00" if wide else "Since you were here (yesterday 11:00)", cols)]
    rows.append(Row([" ", g("▸ "), "it decided without you", g("  2   "), g(cut("Released 2.5: 3 fixes · Merged #251, a newer date library", cols - 40))], [g("3h ago")], tag="decided"))
    rows.append(Row(["   ", g("you asked: "), w("“can people pick a saturday?”")], [g("answered 4h ago")]))
    ans = "Not today: the delivery service has it for 2 € more per parcel, but it is off in your contract."
    rows.append(Row(["     ", w(cut(ans, cols - 7))] + ([] if wide else [])))
    return rows

def assistant_line(cols, on=False):
    rows = [band("The assistant", cols)]
    says = "It is on and runs 13 sessions.   Its settings, its sessions, pause or turn off" if cols >= 100 else "It is on, 13 sessions.   Settings, sessions, pause"
    lead = ("❯", LIT) if on else " "
    rows.append(Row([lead, g("▸ "), (cut(says, cols - 5), LIT if on else TEXT)], tag="assistant"))
    return rows

def whole(cols, **k):
    gap = [Row()] if cols >= 100 else []
    n = {x: k[x] for x in ("first", "cursor", "on_done", "closed", "second", "count") if x in k}
    wk = {x: k[x] for x in ("opened",) if x in k}
    return needs(cols, **n) + gap + happened(cols) + gap + work(cols, **wk) + gap + assistant_line(cols, k.get("on_assistant", False))

BACK = "← or esc: back to your sessions"
BELOW = "opt+↓ next part: more work · the assistant"

def hint_q(cols):
    if cols >= 100:
        return ("enter to see the pictures · 1–4, then enter, to answer · → opens the session cart · tab for the chat", "← or esc: fold it, then leave")
    return ("enter: pictures · 1–4, enter: answer · tab: chat", "esc folds it")

def main(cols, rows):
    return page(cols, rows, top(cols), whole(cols), 0, BELOW if cols >= 100 else "work · the assistant", FIELD, True, hint_q(cols))

def pressed(cols, rows):
    body = whole(cols, cursor=1)
    return page(cols, rows, top(cols), body, 0, BELOW, FIELD, True, ("enter to answer: Yes · → opens the session cart · tab for the chat", "← or esc: fold it, then leave"))

def answered(cols, rows):
    first = [Row([(" ❯", LIT), gr("✓"), g(" Show the delivery day in the cart like this?  "), w("Yes")], [g("sent to the session cart · not read yet")], tag="q1")]
    second = [
        Row([" ", a("?"), " ", b("Delete the 340 test orders from last spring?"), r("   can't be undone")], [g("clean orders    1h")], tag="q2"),
        Row(["   ", w("All have the mail address of the test account. None was paid. They distort the sales figures.")]),
        Row(),
        Row(["   1 Delete the 340 orders for good"]),
        Row(["   2 Keep them, and leave them out of the sales figures"]),
        Row(["   3 ✎ In my own words"]),
        Row(),
    ]
    body = whole(cols, first=first, second=second)
    hint = ("enter on your answer changes it, until cart has read it · ↓ the next question · tab for the chat", "← or esc: fold it, then leave")
    return page(cols, rows, top(cols, answer=4), body, 0, BELOW, FIELD, True, hint)

def after(cols, rows):
    """The session has read the answer: its line says so for a moment, then leaves."""
    first = [Row([" ", gr("✓"), g(" Show the delivery day in the cart like this?  Yes")], [g("cart has read it")], tag="q1")]
    second = [
        Row([" ", a("?"), " ", b("Delete the 340 test orders from last spring?"), r("   can't be undone")], [g("clean orders    1h")], tag="q2"),
        Row(["   ", w("All have the mail address of the test account. None was paid. They distort the sales figures.")]),
        Row(),
        Row(["   1 Delete the 340 orders for good"]),
        Row(["   2 Keep them, and leave them out of the sales figures"]),
        Row(["   3 ✎ In my own words"]),
        Row(),
    ]
    body = whole(cols, first=first, second=second)
    hint = ("1–3, then enter, to answer · → opens the session clean orders · tab for the chat", "← or esc: fold it, then leave")
    return page(cols, rows, top(cols, answer=4), body, 0, BELOW, FIELD, True, hint)

def closing(cols, rows):
    body = whole(cols, first=question(cols, open_=False), on_done=0)
    hint = ("1 fine, close it · 2 something is missing · enter opens it · opt+↑↓ next part · tab for the chat", BACK)
    return page(cols, rows, top(cols), body, 0, BELOW, FIELD, True, hint)

def closed(cols, rows):
    body = whole(cols, first=question(cols, open_=False), closed=0, count=2)
    hint = ("enter takes it back · ↓ the next one: 1 fine, close it · 2 something is missing · tab for the chat", BACK)
    return page(cols, rows, top(cols, close=2), body, 0, BELOW, FIELD, True, hint)

def request(cols, rows):
    body = whole(cols, first=question(cols, open_=False), opened=0)
    at = find(body, "band:Work")
    hint = ("↓ for what you can do · opt+↑↓ next part · tab for the chat", "← or esc closes it")
    return page(cols, rows, top(cols), body, at, "the assistant", FIELD, True, hint)

def lower(cols, rows):
    body = whole(cols, first=question(cols, open_=False), on_assistant=True)
    at = max(0, len(body) - (rows - 6))
    hint = ("enter opens the assistant's settings and sessions · opt+↑ the part before · tab for the chat", BACK)
    if cols < 100:
        hint = ("enter opens it · opt+↑ part before · tab: chat", "← esc: sessions")
    return page(cols, rows, top(cols), body, at, "", FIELD, True, hint)

def wish(cols, rows, sent=False):
    body = whole(cols)
    text = "gift wrapping should cost 2 euro"
    if not sent:
        hint = ("enter to tell the assistant", "esc twice clears what you typed")
        return page(cols, rows, top(cols), body, 0, BELOW, text, False, hint)
    tray = [[" ", g("sent just now: "), w("“gift wrapping should cost 2 euro”"), g("   it becomes work, or is answered under Since you were here")]]
    return page(cols, rows, top(cols), body, 0, BELOW, FIELD, True, hint_q(cols), tray)

AREAS = [
    ("Merging", 2, "merges fixes, once all checks are green", "you set it on 18 December", "4 decisions in 30 days"),
    ("Releases", 2, "releases fixes, once all checks are green", "your yes, yesterday", "1 decision in 30 days"),
    ("Visible changes", 1, "shows you pictures first, also for a fix", "unchanged since the set-up", ""),
    ("Starting work", 1, "what it finds waits for you", "unchanged since the set-up", ""),
    ("Cleaning up", 2, "removes its own finished sessions", "unchanged since the set-up", "1 decision in 30 days"),
    ("Spending money", 1, "anything beyond your Claude plan", "unchanged since the set-up", ""),
    ("Can't be undone", 1, "before it deletes data or the like", "unchanged since the set-up", ""),
]
LEVELS = ["ask me", "ask about some", "don't ask"]

def level(n):
    return [("●" * n), g("○" * (3 - n)), " " + pad(LEVELS[n - 1], 15)]

SESSIONS = [
    ("coupons", "Coupons can be combined", "at work", "now"),
    ("vouchers", "Vouchers that expire", "at work", "now"),
    ("refund", "Refund without a call", "at work", "40s ago"),
    ("search", "Search suggests products", "at work", "now"),
    ("login", "Login with a code by mail", "at work", "now"),
    ("export", "Export of the order history", "at work", "now"),
    ("sorting", "Sort by delivery time", "at work", "1m ago"),
    ("checkout", "Faster checkout on phones", "at work", "now"),
    ("address", "Address step", "at work", "now"),
    ("cart", "Delivery day in the cart", "asks you", "3h ago"),
    ("clean orders", "Old test orders", "asks you", "1h ago"),
    ("images", "Slow product images", "asks you", "40m ago"),
    ("sizes", "Sizes in a table", "idle", "3h ago"),
]

def itself(cols, opened=None, at=None, cursor=("area", 0), changed=False, sessions=False):
    wide = cols >= 100
    body = []
    body.append(Row([" ", gr("●"), " ", b("It is on"), g("   on the machine mini-1 · set up on 1 December" if wide else "   on mini-1, since 1 December")]))
    on = cursor == ("turn", 0)
    body.append(Row([("❯", LIT) if on else " ", "▸ ", ("Pause it or turn it off…", LIT if on else TEXT)], tag="turn"))
    if wide:
        body.append(Row())
    body.append(band("What it may decide by itself", cols))
    for i, (name, n, does, who, count) in enumerate(AREAS):
        if changed and i == 1:
            n, does, who = 3, "makes every release, once all checks are green", "you set it just now"
        on = cursor == ("area", i) and opened is None
        lead = ("❯", LIT) if on else " "
        sign = g("▾ ") if opened == i else "  "
        left = [lead, sign, (pad(name, 17), LIT if on else TEXT)] + level(n)
        if wide:
            left += [" ", g(pad(does, 44)), " ", (who, GREEN if "just now" in who else GREY)]
            right = [g(count)] if count else []
        else:
            left += [" ", g(cut(does, cols - 42))]
            right = []
        body.append(Row(left, right, tag="area%d" % i))
        if opened == i:
            texts = [["It asks you before every release."],
                     ["It releases fixes once all checks are green, and tells you.", "Anything new it still asks you about."],
                     ["It makes every release once all checks are green, and tells you."]]
            for j in range(3):
                here = at == j + 1
                lead = ("   ❯ ", LIT) if here else "     "
                now = []
                body.append(Row([lead, ("%d " % (j + 1), LIT if here else TEXT)] + level(j + 1) + [" ", (texts[j][0], WHITE if here else GREY)] + (now if len(texts[j]) == 1 else [])))
                for more in texts[j][1:]:
                    body.append(Row([" " * 27, (more, WHITE if here else GREY)] + now))
            body.append(Row(["     ✎ Tell the assistant how to decide here", g("   a rule in your own words")]))
            body.append(Row(["     ", g("It decided here, 3h ago:  "), "Released 2.5: 3 fixes", g("   enter to see it or take it back")]))
    body.append(Row(["   ", pad("Your rules", 17), g("2   "), g(cut("a newer version of a library is a fix · nothing is merged on a Friday evening", cols - 28))], tag="rules"))
    body.append(Row([" ", g("▸ You said never to suggest  1   "), g("raising Cleaning up to “don't ask”")]))
    if wide:
        body.append(Row(["   ", g("When two of these apply, the stricter one counts.")]))
        body.append(Row())
    body.append(band("How work gets done here", cols, "each step, and what shows that it is done" if wide else ""))
    flow = "planned → building → in review → merged → live → you look"
    body.append(Row(["   ", cut(flow, cols - 4)]))
    steps = [("building", "its session says so"), ("in review", "its session says so"),
             ("merged", "GitHub says the pull request is merged"),
             ("live", "a script you approved looks at the shop"), ("you look", "only you: “fine, close it” on the list")]
    for name, how in steps:
        body.append(Row(["   ", pad(name, 17), g(cut(how, cols - 22))]))
    if wide:
        body.append(Row())
    body.append(band("Its sessions", cols, "works on · is · last active" if sessions else ""))
    if not sessions:
        on = cursor == ("sessions", 0)
        body.append(Row([("❯", LIT) if on else " ", g("▸ "), ("13", LIT if on else TEXT), g("   9 at work · 3 ask you · 1 idle for 3h")], tag="sessions"))
    for i, (name, on_, state, life) in enumerate(SESSIONS if sessions else []):
        colour = GREEN if state == "at work" else (AMBER if state == "asks you" else RED)
        here = cursor == ("session", i)
        lead = (" ❯ ", LIT) if here else "   "
        body.append(Row([lead, (pad(name, 14), LIT if here else TEXT), " ", pad(on_, 32 if wide else 28), " ", (state, colour)], [g(life)]))
    return body

BACK2 = "← or esc: back to shop assistant"

def settings(cols, rows, hint=None, below="", scroll=0, **k):
    body = itself(cols, **k)
    if scroll < 0:
        scroll = max(0, len(body) - (rows - 6))
    hint = hint or ("↑↓ to choose · enter on an area shows its three levels · opt+↑↓ next part · tab for the chat", BACK2)
    return page(cols, rows, top(cols, "assistant"), body, scroll, below, FIELD, True, hint)

SHOTS = {}

def all_():
    S = SHOTS
    S["140_main"] = main(140, 40)
    S["120_main"] = main(120, 30)
    S["80_main"] = main(80, 24)
    S["140_pressed"] = pressed(140, 40)
    S["140_answered"] = answered(140, 40)
    S["140_after"] = after(140, 40)
    S["140_closing"] = closing(140, 40)
    S["140_closed"] = closed(140, 40)
    S["140_request"] = request(140, 40)
    S["140_lower"] = lower(140, 40)
    S["80_lower"] = lower(80, 24)
    S["140_wish"] = wish(140, 40)
    S["140_wish_sent"] = wish(140, 40, True)
    S["140_itself"] = settings(140, 40)
    stay = "esc changes nothing: Releases stays at “ask about some”"
    S["140_level"] = settings(140, 40, opened=1, at=2, hint=("↑↓ or 1–3 move · enter sets the one at ❯", stay))
    S["140_level_3"] = settings(140, 40, opened=1, at=3, hint=("enter sets it: from now on it makes every release without asking you", stay))
    S["140_level_esc"] = settings(140, 40, cursor=("area", 1), hint=("Nothing changed: Releases stays at “ask about some”.", BACK2))
    S["140_level_set"] = settings(140, 40, cursor=("area", 1), changed=True, hint=("Set: from now on it makes every release without asking you.", BACK2))
    S["140_sessions"] = settings(140, 40, sessions=True, cursor=("session", 4), scroll=-1, hint=("→ or enter opens the session login · opt+↑ the part before · tab for the chat", BACK2))
    S["80_itself"] = settings(80, 24, below="how work gets done · its sessions", hint=("↑↓ · enter: an area's three levels · tab: chat", "← esc: back"))

if __name__ == "__main__":
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    all_()
    only = sys.argv[2] if len(sys.argv) > 2 else ""
    for name, s in SHOTS.items():
        open(os.path.join(out, name + ".txt"), "w").write(s.text())
        if only and only not in name:
            continue
        w_, h_ = term.term_size(s.cols, s.rows)
        term.shot(term.page(term.term(s.cells())), os.path.join(out, name + ".png"), int(w_ + 56), int(h_ + 48))
        print(name)
