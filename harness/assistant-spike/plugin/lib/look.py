"""What the owner needs to see to answer a question: one page with the pictures, what was written about them and what they said before.
It lies in the assistant's own worktree, the only place `pooltime view` opens files of a session from."""
import base64, contextlib, hashlib, html, json, os, re, shutil, tempfile, time

from collect import run_on
from store import Refused, gave, now, said_with
from words import Page, question

CSS = """body{margin:0;background:#16171d;color:#ddd;font:17px/1.5 -apple-system,system-ui,sans-serif;overflow-wrap:anywhere}main{max-width:680px;margin:auto;padding:24px 16px 48px}
h2{font-size:19px;margin:40px 0 8px;padding-top:20px;border-top:1px solid #333}h3{font-size:17px;margin:24px 0 4px}p,ul,ol,pre,.table,.pics{margin:12px 0}ul,ol{padding-left:24px}li{margin:6px 0}li>ul,li>ol{margin:0}
b{color:#fff}hr{border:0;border-top:1px solid #333}.dim{color:#999;font-size:15px}.point{display:flex;gap:8px}.point span{flex:none}.choices{margin-top:20px}.choices li{margin:12px 0}.pick{color:#7d7}code,pre{font:15px/1.5 ui-monospace,Menlo,monospace;background:#262830;border-radius:4px}
code{padding:1px 4px}pre{white-space:pre-wrap;padding:10px 12px}blockquote{border-left:3px solid #fd7;margin:8px 0;padding:0 14px}a{color:#7bf}.table{overflow-x:auto}table{border-collapse:collapse}
th,td{text-align:left;vertical-align:top;padding:6px 12px 6px 0;border-bottom:1px solid #333;overflow-wrap:normal}th{color:#999;font-weight:600}
.pics{display:flex;flex-wrap:wrap;gap:16px}figure{margin:0;flex:0 1 auto;max-width:100%}.pics figure:not(:only-child){max-width:calc(50% - 8px)}img,video{display:block;max-width:100%;max-height:70vh;border-radius:6px;background:#fff}
.msg+.msg{margin-top:24px}details{margin:12px 0}summary{color:#7bf;cursor:pointer}.pics details{flex:1 1 100%;min-width:0;margin:0;border-left:3px solid #333;padding-left:12px}
@media(max-width:560px){body{font-size:16px}.pics figure:not(:only-child){max-width:100%}}"""
MOST, FILES, TOGETHER = 30, 6, 11_500_000  # what `pooltime view` takes beside a page: 40 files, 12 MB
OPEN = 8000  # characters of what it said that stand open; the messages before those are folded


def day(stamp):
    try:
        return time.strftime("%-d %b %H:%M", time.localtime(stamp if isinstance(stamp, (int, float)) else time.mktime(time.strptime(stamp[:16], "%Y-%m-%dT%H:%M")) - time.timezone))
    except (TypeError, ValueError):
        return ""


def bring(store, items, texts=()):
    """The files of the items, from the machines their sessions run on: {(machine, path): bytes or why not}, and what a page among them can't show."""
    settings, found = store.settings(), {}
    sessions = {s["name"]: s for s in store.read("sessions.json", {"sessions": []})["sessions"]}
    for item in items:
        machine = item.get("machine") or (sessions.get(item.get("session")) or {}).get("machine")
        if not machine:
            raise Refused(f"There is no session {item.get('session')!r}. `sessions list` has their names.")
        item["machine"] = machine
        found.setdefault(machine, []).append(item["path"])
    out, lacking = {}, {}
    for machine, paths in found.items():
        got = {}
        for n in range(0, len(paths), 10):
            got.update(run_on(machine, {"profile": settings["profile"], "project": settings["project"], "fetch": paths[n:n + 10], "texts": list(texts)}, 60) or {})
        for path in paths:
            data = got.get(path) or {"why": f"{machine} doesn't answer"}
            out[machine, path] = base64.b64decode(data["data"]) if "data" in data else data["why"]
            lacking[machine, path] = data.get("lacking") or []
    return out, lacking


def mark(q):
    """Stands for what a page is made of besides the question."""
    return hashlib.sha256(json.dumps([q.get("about_it"), q.get("gave")], sort_keys=True).encode("utf-8", "replace")).hexdigest()[:16]


def outdated(q):
    """Whether there is something its page doesn't show yet."""
    about = q.get("about_it")
    return bool(about) and bool(said_with(q) or about.get("items") or q.get("page")) and (q.get("page") or {}).get("of") != mark(q)


def shows(q):
    """The pictures of a question: what the assistant gave, then what its session showed. Given ones stand for those it only guessed at, or named nowhere in its words."""
    about = q.get("about_it") or {}
    given = [x for x in gave(q)["items"] if all(x["path"] != y["path"] for y in about.get("files") or [])]  # a text it named stands there as text already
    theirs = [x for x in about.get("items") or [] if all(x["path"] != y["path"] for y in given)]
    if given:
        theirs = [x for x in theirs if any(x["path"] in m["text"] for m in said_with(q))]
    return [dict(x) for x in [*given, *theirs[-max(0, MOST - len(given)):]][:MOST]]


def as_text(name, markdown, got):
    """A text file it named, folded, where it named it."""
    if isinstance(got, str):
        return f"<div class=dim>{html.escape(name)}: not here: {html.escape(got)}</div>"
    text = got.decode("utf-8", "replace")
    text, cut = text[:100_000], "<p class=dim>It goes on in its session.</p>" * (len(text) > 100_000)
    return f"<details><summary>{html.escape(name)}</summary>{Page(lambda _: None).draw(text) if markdown else f'<pre>{html.escape(text)}</pre>'}{cut}</details>"


def story(q, text):
    """What its session said before it asked, as it said it; the older part of a long story is folded, nothing is left out."""
    said, more = said_with(q), (q.get("about_it") or {}).get("more")
    n, room = len(said), OPEN
    while n and (n == len(said) or len(said[n - 1]["text"]) <= room):
        n -= 1
        room -= len(said[n]["text"])
    drawn = [f"<div class=msg>{text.draw(m['text'])}</div>" for m in said[n:]]  # first: a picture stands where it is named first, and not in the folded part
    out = f"<p class=dim>{more} earlier message{'s are' if more > 1 else ' is'} only in its session.</p>" if more else ""
    if n:
        out += f"<details><summary>Before that: {n} message{'s' * (n > 1)}{f', from {day(said[0]['at'])} on' if said[0]['at'] else ''}</summary>{''.join(f'<div class=msg>{text.draw(m["text"])}</div>' for m in said[:n])}</details>"
    return out + "".join(drawn)


def page(store, q, new):
    """Makes the page of a question in the folder `new`: what was said before it, the question, what belongs to it.
    (The page, what is missing on it); no page where there is nothing but the question."""
    items, said, links = shows(q), said_with(q), [u for u in gave(q)["links"] if u]
    if not (items or said or links):
        return None, ["There is nothing to show with it."]
    named = {x["path"]: x for x in (q.get("about_it") or {}).get("files") or []}
    texts = [x for x in named.values() if all(x["path"] != y["path"] for y in items)][-FILES:]
    files, lacking = bring(store, [*items, *texts], [x["path"] for x in texts])
    folder = os.path.join(os.path.expanduser(store.settings()["repo"]), ".scratch", "show", q["id"])
    had, room = q.get("page") or {}, TOGETHER
    earlier = had.get("files") or [{**x, "name": f"{n}{os.path.splitext(x['path'])[1].lower()}"} for n, x in enumerate(had.get("items") or [], 1)]
    for at in [at for at, got in files.items() if isinstance(got, str)]:  # gone since, or its machine is away: it was fetched before
        for old in (os.path.join(folder, x["name"]) for x in earlier if (x.get("machine"), x["path"]) == at):
            with contextlib.suppress(OSError), open(old, "rb") as f:
                files[at] = f.read()
    first = sum(any(x["path"] == y["path"] for y in gave(q)["items"]) for x in items)
    for item in [*items[:first], *reversed(items[first:])]:  # the newest first where not all fit
        at = item["machine"], item["path"]
        if not isinstance(files[at], str):
            room -= len(files[at])
            if room < 0:
                room, files[at] = room + len(files[at]), "too large beside the others"
    e, out, missing, shown_as, kept = html.escape, [], [], [], []
    out.append(f"<p class=dim>{e(q['who'])} asked · {day(q['at'])}</p>" if q["who"] != "assistant" else f"<p class=dim>{day(q['at'])}</p>")
    asked = len(out)
    out.append(question(q["text"]))
    if q["options"]:
        more = {o["label"]: o for o in q.get("told") or []}
        out.append("<ol class=choices>" + "".join(f"<li><span{' class=pick' if q.get('pick') == n else ''}>{e(plain(o))}{' ✦ my pick' if q.get('pick') == n else ''}</span>"
                                                  f"<div class=dim>{e(more.get(o, {}).get('description') or '')}</div></li>" for n, o in enumerate(q["options"], 1)) + "</ol>")
    if q.get("command"):
        out.append(f"<p>In Terminal, on {e(q['command']['on'])}:</p><pre>{e(q['command']['text'])}</pre>")
    if q.get("why"):
        out.append(f"<p>✦ {e(q['why'])}</p>")
    figures = {}
    for n, item in enumerate(items, 1):
        got = files[item["machine"], item["path"]]
        caption, name, figure = f"<div class=dim>{e(item.get('caption') or os.path.basename(item['path']))}</div>", "", []
        if isinstance(got, str):
            missing.append(f"{item['path']}: {got}")
            figure.append(f"{caption}<div class=dim>Not here: {e(got)}</div>")
        else:
            name = f"{n}{os.path.splitext(item['path'])[1].lower()}"
            with open(os.path.join(new, name), "wb") as f:
                f.write(got)
            kept.append({"machine": item["machine"], "path": item["path"], "name": name})
            shown_as.append({"path": os.path.join(folder, name), "caption": item.get("caption") or "", "said": item.get("said") or ""})
            shown = f"<video controls src={name}></video>" if name.endswith(".mp4") else f"<img src={name}>" if not name.endswith((".pdf", ".html")) else "Open the page" if name.endswith(".html") else "Open the document"
            figure.append(f"<a href={name}>{shown}</a>{caption}")
            for gone in lacking[item["machine"], item["path"]]:
                missing.append(f"{item['path']}: the owner can't see {gone} in it. Give the pictures themselves with --show.")
                figure.append(f"<div class=dim>Not in the page: {e(gone)}</div>")
        shown_by = [x for x in (item.get("session") if item.get("session") != q["who"] else "", day(item.get("at"))) if x]
        if shown_by:
            figure.append(f"<div class=dim>{e(', '.join(shown_by))}</div>")
        if item.get("said"):
            figure.append(f"<blockquote>You: {e(item['said'])}</blockquote>")
        had = figures.get(item["path"], ("", ""))  # the same path on two machines is two pictures
        figures[item["path"]] = (had[0] or name, f"{had[1]}<figure>{''.join(figure)}</figure>")
    for n, x in enumerate(texts, 1):
        if not isinstance(files[x["machine"], x["path"]], str):
            kept.append({"machine": x["machine"], "path": x["path"], "name": f"text{n}.txt"})
            with open(os.path.join(new, kept[-1]["name"]), "wb") as f:
                f.write(files[x["machine"], x["path"]])
        figures.setdefault(x["path"], ("", as_text(f"{x['caption']} ({os.path.basename(x['path'])})" if x["caption"] != os.path.basename(x["path"]) else x["caption"], x["path"].lower().endswith(".md"), files[x["machine"], x["path"]])))
    text = Page(figures.get)
    written = story(q, text) if said else ""
    apart = [f for path, (_, f) in figures.items() if path not in text.used]
    if apart:
        out.append(f"<div class=pics>{''.join(apart)}</div>")
    if said:
        out[asked:asked] = [f"<h2>What {e(q['who'])} said before it asked</h2>{written}<h2>The question</h2>"]
    if links:
        out.append("<h2>More</h2><ul>" + "".join(f"<li><a href=\"{e(u, quote=True)}\">{e(u)}</a></li>" for u in links if re.match(r"https?://", u)) + "</ul>")
    with open(os.path.join(new, "index.html"), "w", encoding="utf-8", errors="replace") as f:
        f.write(f"<!doctype html><meta charset=utf8><meta name=viewport content='width=device-width'><title>{e(q['id'])}</title><style>{CSS}</style><main>{''.join(out)}</main>")
    return {"path": os.path.join(folder, "index.html"), "pictures": len(shown_as), "shown": shown_as, "items": items, "files": kept, "links": links, "said": bool(said), "of": mark(q), "at": now()}, missing


def plain(option):
    return re.sub(r"\s*\(recommended\)", "", option, flags=re.I)


def attach(store, qid, items=(), links=()):
    """Makes the page of a question anew, with what the assistant gives it: links beside those it gave before, pictures in place of those. What its session
    said, and showed in its words, stays."""
    items, links = [dict(i) for i in items], [u.strip() for u in links if u.strip()]
    if items:
        bring(store, items)  # refuses a session nobody knows before anything is kept
    with store.lock():
        asked, q = one(store, qid)
        had = gave(q)
        q["gave"] = {"items": items or had["items"], "links": list(dict.fromkeys([*had["links"], *links]))}  # kept apart: a page made beside this one can't lose it
        store.write("questions.json", asked)
    folder = os.path.join(os.path.expanduser(store.settings()["repo"]), ".scratch", "show", q["id"])
    os.makedirs(os.path.dirname(folder), exist_ok=True)
    for _ in range(3):
        new = tempfile.mkdtemp(prefix=f"{q['id']}.new-", dir=os.path.dirname(folder))
        try:
            os.chmod(new, 0o755)
            made, missing = page(store, q, new)
            with store.lock():  # the page and what is noted of it change together
                asked, now_there = one(store, qid)
                if mark(now_there) == mark(q):
                    now_there["page"] = made
                    shutil.rmtree(folder, ignore_errors=True)
                    if made:
                        os.replace(new, folder)
                    store.write("questions.json", asked)
                    return missing
                q = now_there  # something came meanwhile: once more, with that
        finally:
            shutil.rmtree(new, ignore_errors=True)
    return missing


def one(store, qid):
    asked = store.read("questions.json", [])
    q = next((q for q in asked if q["id"] == qid.upper()), None)
    if not q:
        raise Refused(f"There is no {qid}.")
    return asked, q
