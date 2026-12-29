"""What the owner needs to see to answer a question: one page with the pictures, what was written about them and what they said before.
It lies in the assistant's own worktree, the only place `pooltime view` opens files of a session from."""
import base64, html, os, re, shutil, time

from collect import run_on
from store import Refused, now

CSS = """body{margin:0;background:#16171d;color:#ddd;font:17px/1.5 -apple-system,system-ui,sans-serif}main{max-width:1100px;margin:auto;padding:24px}
h1{font-size:24px;line-height:1.3;margin:0 0 12px}h2{font-size:18px;margin:36px 0 8px}ol{padding-left:24px}li{margin:4px 0}.pick{color:#7d7}
.dim{color:#999;font-size:15px}img,video{max-width:100%;max-height:90vh;border-radius:6px;background:#fff}blockquote{border-left:3px solid #fd7;margin:8px 0;padding:2px 14px}
pre{white-space:pre-wrap;font:inherit;border-left:3px solid #444;padding:2px 14px;margin:8px 0}a{color:#7bf}"""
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
    who = "" if q["who"] == "assistant" else f" · asked by {q['who']}"
    out.append(f"<h1>{e(q['text'])}</h1>")
    if q["options"]:
        more = {o["label"]: o for o in q.get("told", [])}
        out.append("<ol>" + "".join(f"<li{' class=pick' if q.get('pick') == n else ''}>{e(o)}{' ✦' if q.get('pick') == n else ''}"
                                    f"<div class=dim>{e(more.get(o, {}).get('description') or '')}</div></li>" for n, o in enumerate(q["options"], 1)) + "</ol>")
    if q.get("command"):
        out.append(f"<p>In Terminal, on {e(q['command']['on'])}:</p><pre>{e(q['command']['text'])}</pre>")
    if q.get("why"):
        out.append(f"<p>✦ {e(q['why'])}</p>")
    out.append(f"<p class=dim>{day(q['at'])}{e(who)}</p>")
    for n, item in enumerate(items, 1):
        got = files[item["machine"], item["path"]]
        out.append(f"<h2>{e(item.get('caption') or os.path.basename(item['path']))}</h2>")
        if isinstance(got, str):
            missing.append(f"{item['path']}: {got}")
            out.append(f"<p class=dim>Not here: {e(got)}</p>")
        else:
            name = f"{n}{os.path.splitext(item['path'])[1].lower()}"
            with open(os.path.join(new, name), "wb") as f:
                f.write(got)
            shown_as.append({"path": os.path.join(folder, name), "caption": item.get("caption") or "", "said": item.get("said") or ""})
            shown = f"<video controls src={name}></video>" if name.endswith(".mp4") else f"<img src={name}>" if not name.endswith((".pdf", ".html")) else "Open the page" if name.endswith(".html") else "Open the document"
            out.append(f"<a href={name}>{shown}</a>")
            for gone in lacking[item["machine"], item["path"]]:
                missing.append(f"{item['path']}: the owner can't see {gone} in it. Give the pictures themselves with --show.")
                out.append(f"<p class=dim>Not in the page: {e(gone)}</p>")
        if item.get("session"):
            out.append(f"<div class=dim>{e(item['session'])}{', ' + day(item['at']) if item.get('at') else ''}</div>")
        if item.get("said"):
            out.append(f"<blockquote>You: {e(item['said'])}</blockquote>")
    if wrote:
        out.append(f"<h2>What {e(q['who'])} wrote</h2><pre>{e(plain(wrote))}</pre>")
    if links:
        out.append("<h2>More</h2><ul>" + "".join(f"<li><a href=\"{e(u, quote=True)}\">{e(u)}</a></li>" for u in links if re.match(r"https?://", u)) + "</ul>")
    with open(os.path.join(new, "index.html"), "w", encoding="utf-8", errors="replace") as f:
        f.write(f"<!doctype html><meta charset=utf8><meta name=viewport content='width=device-width'><title>{e(q['id'])}</title><style>{CSS}</style><main>{''.join(out)}</main>")
    shutil.rmtree(folder, ignore_errors=True)
    os.replace(new, folder)
    return {"path": os.path.join(folder, "index.html"), "pictures": len(shown_as), "shown": shown_as, "items": items, "at": now()}, missing


def plain(text):
    return re.sub(r"\[([^\]]+)\]\([^)]+\)", r"\1", text).replace("**", "")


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
