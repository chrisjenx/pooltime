"""What the owner needs to see to answer a question: one page with the pictures, what was written about them and what they said before.
It lies in the assistant's own worktree, the only place `pooltime view` opens files of a session from."""
import base64, html, os, re, shutil, time

from collect import run_on
from store import Refused, now
from words import Page, question

CSS = """body{margin:0;background:#16171d;color:#ddd;font:17px/1.5 -apple-system,system-ui,sans-serif;overflow-wrap:anywhere}main{max-width:680px;margin:auto;padding:24px 16px 48px}
h2{font-size:19px;margin:40px 0 8px;padding-top:20px;border-top:1px solid #333}h3{font-size:17px;margin:24px 0 4px}p,ul,ol,pre,.table,.pics{margin:12px 0}ul,ol{padding-left:24px}li{margin:6px 0}li>ul,li>ol{margin:0}
b{color:#fff}hr{border:0;border-top:1px solid #333}.dim{color:#999;font-size:15px}.point{display:flex;gap:8px}.point span{flex:none}.choices{margin-top:20px}.choices li{margin:12px 0}.pick{color:#7d7}code,pre{font:15px/1.5 ui-monospace,Menlo,monospace;background:#262830;border-radius:4px}
code{padding:1px 4px}pre{white-space:pre-wrap;padding:10px 12px}blockquote{border-left:3px solid #fd7;margin:8px 0;padding:0 14px}a{color:#7bf}.table{overflow-x:auto}table{border-collapse:collapse}
th,td{text-align:left;vertical-align:top;padding:6px 12px 6px 0;border-bottom:1px solid #333;overflow-wrap:normal}th{color:#999;font-weight:600}
.pics{display:flex;flex-wrap:wrap;gap:16px}figure{margin:0;flex:0 1 auto;max-width:100%}.pics figure:not(:only-child){max-width:calc(50% - 8px)}img,video{display:block;max-width:100%;max-height:70vh;border-radius:6px;background:#fff}
@media(max-width:560px){body{font-size:16px}.pics figure:not(:only-child){max-width:100%}}"""
MOST = 12


def day(stamp):
    try:
        return time.strftime("%-d %b %H:%M", time.localtime(stamp if isinstance(stamp, (int, float)) else time.mktime(time.strptime(stamp[:16], "%Y-%m-%dT%H:%M")) - time.timezone))
    except (TypeError, ValueError):
        return ""


def bring(store, items):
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
        got = run_on(machine, {"profile": settings["profile"], "project": settings["project"], "fetch": paths}, 60)
        for path in paths:
            data = (got or {}).get(path) or {"why": f"{machine} doesn't answer"}
            out[machine, path] = base64.b64decode(data["data"]) if "data" in data else data["why"]
            lacking[machine, path] = data.get("lacking") or []
    return out, lacking


def page(store, q, items, wrote="", links=()):
    """Makes the page of a question and returns its path. A picture that can't be had is said on it."""
    items = [dict(i) for i in items][:MOST]
    files, lacking = bring(store, items)
    folder = os.path.join(os.path.expanduser(store.settings()["repo"]), ".scratch", "show", q["id"])
    new = folder + ".new"
    shutil.rmtree(new, ignore_errors=True)
    os.makedirs(new)
    e, out, missing, shown_as = html.escape, [], [], []
    out.append(f"<p class=dim>{e(q['who'])} asked · {day(q['at'])}</p>" if q["who"] != "assistant" else f"<p class=dim>{day(q['at'])}</p>")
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
    text = Page(figures.get)
    written = text.draw(wrote if len(wrote) < 3000 else f"…{wrote}") if wrote else ""
    apart = [f for path, (_, f) in figures.items() if path not in text.used]
    if apart:
        out.append(f"<div class=pics>{''.join(apart)}</div>")
    if wrote:
        out.append(f"<h2>What {e(q['who'])} wrote</h2>{written}")
    if links:
        out.append("<h2>More</h2><ul>" + "".join(f"<li><a href=\"{e(u, quote=True)}\">{e(u)}</a></li>" for u in links if re.match(r"https?://", u)) + "</ul>")
    with open(os.path.join(new, "index.html"), "w", encoding="utf-8", errors="replace") as f:
        f.write(f"<!doctype html><meta charset=utf8><meta name=viewport content='width=device-width'><title>{e(q['id'])}</title><style>{CSS}</style><main>{''.join(out)}</main>")
    shutil.rmtree(folder, ignore_errors=True)
    os.replace(new, folder)
    return {"path": os.path.join(folder, "index.html"), "pictures": len(shown_as), "shown": shown_as, "items": items, "links": [u for u in links if u], "at": now()}, missing


def plain(option):
    return re.sub(r"\s*\(recommended\)", "", option, flags=re.I)


def attach(store, qid, items, wrote="", links=()):
    q = next((q for q in store.read("questions.json", []) if q["id"] == qid.upper()), None)
    if not q:
        raise Refused(f"There is no {qid}.")
    made, missing = page(store, q, items, wrote, links)
    with store.lock():
        asked = store.read("questions.json", [])
        for x in asked:
            if x["id"] == q["id"]:
                x["page"] = made
        store.write("questions.json", asked)
    return missing
