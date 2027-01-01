"""Reads the sessions of one project on this machine. Runs there with `python3 -I -`; ASK is put before it. Only reads."""
import base64, calendar, contextlib, glob, hashlib, html, json, os, re, subprocess, sys, time, urllib.parse

os.environ["GIT_OPTIONAL_LOCKS"] = "0"  # a look must not take a lock a session needs

TAIL, FAR = 300_000, 20_000_000


def text_of(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "\n".join(b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text")
    return ""


def rows(data):
    for line in data.split(b"\n"):
        try:
            yield json.loads(line)
        except ValueError:
            pass


# pooltime's own messages in a conversation, told as its src/fleet/ask.rs tells them (`without_pooltimes`); its restart note is from its
# src/fleet/agent/resume/note.rs. They start with the mark, also a kind added later; the move note and the undo request are older than it, and
# the replies of a set-up page (src/fleet/server/routes/setup.rs, which its server knows by its own record) have none.
MARKS = ("[pooltime", "This session is about to move to another machine.", "Please undo the last step you took on my behalf",
         "pooltime: your user approved the page.", "pooltime: your user lets you go on after a pause.", "pooltime: your user says that something on the page is wrong.")
# These quote others, or have more lines with no end of their own: nothing after them can be told apart.
OPEN = ("[pooltime Assistant] This is from the owner's assistant, not from the owner.", "Please undo the last step you took on my behalf",
        "[pooltime] Your schedules did not come back", "[pooltime] This automatic notice ")
NOTE_ENDS = "Your whole work tree came with you, less its git-ignored build output"
CALLED_OFF_ENDS = "Start again what you stopped and carry on."
# The later paragraphs of the restart note.
RESTART = ("When your process ended you were ", "You were in the middle of a turn.", "Your turn was over, but something you had started",
           "A question to your user was open", "Your plan was waiting for your user's approval.", "A permission prompt was open",
           "You had asked your user something and were waiting", "Every process you had then is gone:", "This was due while ",
           "- schedule `", "- the wake-up you had set yourself", "Ask your user first, as said above")


def after_its_own(line, after):
    """What follows the message of pooltime's that starts with `line` in `after`."""
    line = line.lstrip()
    if line.startswith(OPEN):
        return ""

    def past(end):
        at = after.rfind(end)
        return None if at < 0 else after[at:].partition("\n")[2]
    if line.startswith("[pooltime] This session moved from "):
        # It quotes schedules and the session's own handover. Only one with its end and no handover is whole in its first line.
        handover, ends = "Your handover was: " in line, NOTE_ENDS in line
        if ends and not handover:
            return after
        rest = past(NOTE_ENDS)
        return rest if rest is not None else "" if (handover or " schedules " in line) and not ends else after
    if line.startswith("[pooltime] The move to "):  # it quotes why
        return after if line.endswith(CALLED_OFF_ENDS) else past(CALLED_OFF_ENDS) or ""
    restart = line.startswith("[pooltime] ") and (" went down at " in line and " and was back at " in line or "] Your process on " in line and " ended after " in line)
    if not restart:
        return after
    while after:
        line, _, rest = after.partition("\n")
        if line.strip() and not (line.startswith(RESTART) or line.startswith("- and ") and line.endswith(" more: see CronList")):
            break
        after = rest
    return after


def without_pooltimes(text):
    """`text` without pooltime's messages in it: all that waited for a session to start is one message, so the owner's words may stand before or after one.
    As it was where there is none."""
    kept, rest, found = [], text.strip(), False
    while rest:
        line, _, after = rest.partition("\n")
        if line.lstrip().startswith(MARKS):
            found, rest = True, after_its_own(line, after).lstrip("\r\n")
        else:
            kept.append(line)
            rest = after
    return "\n".join(kept).strip() if found else text


def from_owner(row):
    """(key, words) of what a person typed, also while the session was in a turn; or None."""
    if row.get("isSidechain") or row.get("isMeta") or row.get("isCompactSummary"):
        return None
    queued = row.get("attachment") or {}
    if row.get("type") == "user" and (row.get("origin") or {}).get("kind") == "human":
        key, content = row.get("uuid"), (row.get("message") or {}).get("content")
    elif row.get("type") == "attachment" and queued.get("type") == "queued_command" and (queued.get("origin") or {}).get("kind") == "human":
        key, content = queued.get("source_uuid") or row.get("uuid"), queued.get("prompt")
    else:
        return None
    said = text_of(content)
    words = without_pooltimes(said)
    return None if words != said and not words else (key, words)


def git(cwd, *args):
    try:
        done = subprocess.run(["git", "-C", cwd, *args], capture_output=True, text=True, timeout=5)
        return done.stdout.strip() if done.returncode == 0 else None
    except (OSError, subprocess.TimeoutExpired):
        return None


def project_of(cwd):
    try:
        url = subprocess.run(["git", "-C", cwd, "config", "--get", "remote.origin.url"], capture_output=True, text=True, timeout=8).stdout.strip()
    except OSError:
        url = ""
    found = re.search(r"[:/]([^/:]+/[^/]+?)(?:\.git)?/?$", url)
    return found.group(1).lower() if found else None


LINK = re.compile(r"\[([^\]\n]+)\]\(<?((?:/|~/|file:///)[^)>\n]+?\.(?:png|jpe?g|gif|webp|svg|pdf|html|mp4))>?\)", re.I)


FILE = re.compile(LINK.pattern.replace("png|jpe?g|gif|webp|svg|pdf|html|mp4", "md|txt|csv|log|diff|patch"), re.I)


def links_in(text, at, kind=LINK):
    return [{"caption": c.strip("*` "), "path": re.sub("^file://", "", p), "at": at} for c, p in kind.findall(text)]


def pictures(path):
    """The pictures it showed the owner, newest message first, each with what the owner said next."""
    out = []
    with open(path, "rb") as f:
        for raw in f:
            if b'"human"' not in raw and not (b'"assistant"' in raw and b"](" in raw):
                continue
            try:
                row = json.loads(raw)
            except ValueError:
                continue
            said = from_owner(row)
            if said and said[1].strip():
                for m in reversed(out):
                    if m["reply"]:
                        break
                    m["reply"], m["replied"] = said[1][:400], row.get("timestamp")
            elif row.get("type") == "assistant" and not row.get("isSidechain"):
                text = text_of((row.get("message") or {}).get("content"))
                found = links_in(text, row.get("timestamp"))
                if found:
                    out.append({"at": row.get("timestamp"), "text": text[:300], "pictures": found, "reply": "", "replied": None})
    return out[:-41:-1]


HEAP = 30  # more pictures than this in one folder were downloaded or cut by a script, not drawn for somebody
MENTIONED = re.compile(r"[\w@%+=.,/~-]+\.(?:png|jpe?g|gif|webp)\b", re.I)


def lying(cwd):
    """The pictures in a session's scratch folder: [(path, when)], those of a heap last, and the newest first. For a question that names one it never showed."""
    out, seen, heaps = [], 0, {}
    for folder, inner, names in os.walk(os.path.join(cwd, ".scratch")):
        inner[:] = [d for d in inner if d not in ("node_modules", "venv", ".venv", "target", "build", ".git") and not os.path.islink(os.path.join(folder, d))]
        seen += len(names)
        for n in names:
            if n.lower().endswith((".png", ".jpg", ".jpeg", ".gif", ".webp")):
                with contextlib.suppress(OSError):
                    out.append((os.path.join(folder, n), int(os.path.getmtime(os.path.join(folder, n)))))
        if seen > 100_000:
            break
    for p, _ in out:
        heaps[os.path.dirname(p)] = heaps.get(os.path.dirname(p), 0) + 1
    return sorted(out, key=lambda x: (heaps[os.path.dirname(x[0])] > HEAP, -x[1]))


def mentioned(path, files):
    """Which of `files` the session linked in what it wrote, and which it named in its work, to a tool or in what one answered: ({path: when}, {path: when}), as the number of the row."""
    by_name, linked, worked = {}, {}, {}
    for p, _ in files:
        by_name.setdefault(os.path.basename(p), []).append(p)

    def note(into, text, n):
        for said in MENTIONED.findall(text):
            its = by_name.get(os.path.basename(said), [])
            ends = [p for p in its if p.endswith("/" + re.sub(r"^(?:~|\.{1,2})?/+", "", said))] or its
            if len(ends) == 1:  # a name that many have tells nothing
                into[ends[0]] = n
    with open(path, "rb") as f:
        for n, raw in enumerate(f):
            if not re.search(rb"\.(?:png|jpe?g|gif|webp)\b", raw, re.I):
                continue
            for row in rows(raw):
                content = (row.get("message") or {}).get("content") if isinstance(row, dict) else None
                for b in content if isinstance(content, list) else []:
                    if not isinstance(b, dict):
                        continue
                    if b.get("type") == "text" and row.get("type") == "assistant":
                        linked.update({p: n for x in links_in(b.get("text") or "", None) for p in by_name.get(os.path.basename(x["path"]), []) if p == os.path.expanduser(x["path"])})
                    elif b.get("type") == "tool_use":
                        note(worked, json.dumps(b.get("input"), ensure_ascii=False), n)
                    elif b.get("type") == "tool_result":
                        note(worked, text_of(b.get("content")), n)
    return linked, worked


def listed(path, cwd, word="", start=0, most=25):
    """A part of the pictures in its folder whose path has `word`: what it linked, what it drew or used by name, what lies in small folders, then the heaps."""
    files = lying(cwd)
    linked, worked = mentioned(path, files)
    folders = {}
    for p, _ in files:
        folders[os.path.dirname(p)] = folders.get(os.path.dirname(p), 0) + 1

    def order(x):
        heap, named = folders[os.path.dirname(x[0])] > HEAP, x[0] in worked
        return (0 if x[0] in linked else 3 + (not named) if heap else 1 + (not named), -linked.get(x[0], worked.get(x[0], 0)), -x[1])
    files = sorted((x for x in files if word.lower() in os.path.relpath(x[0], cwd).lower()), key=order)
    inside = {}
    for p, _ in files:
        where = os.path.relpath(os.path.dirname(p), os.path.join(cwd, ".scratch"))
        inside[where] = inside.get(where, 0) + 1
    return {"files": files[start:start + most], "all": len(files), "folders": sorted(inside.items(), key=lambda x: -x[1])[:8]}


def named_in(question, files):
    """The files a question means with `1a` or `Picture 2b`: those whose names begin with that."""
    said = " ".join([question.get("question") or "", *(str(o.get(k) or "") for o in question.get("options") or [] for k in ("label", "description"))])
    out = []
    for label in dict.fromkeys(x.lower() for x in re.findall(r"\b(\d{1,2}[a-h])\b", said, re.I)):
        path = next((p for p, _ in files if re.match(re.escape(label) + r"(?![a-z0-9])", os.path.basename(p).lower())), None)
        if path:
            out.append({"caption": re.sub(r"[-_]+", " ", os.path.basename(path).rpartition(".")[0]), "path": path, "at": None})
    return out


KINDS = {"png": "image/png", "jpg": "image/jpeg", "jpeg": "image/jpeg", "gif": "image/gif", "webp": "image/webp", "svg": "image/svg+xml",
         "pdf": "application/pdf", "html": "text/html", "mp4": "video/mp4"}
TEXTS = dict.fromkeys(("md", "txt", "csv", "log", "diff", "patch"), "text/plain")  # what a page shows as text, when a session named it
LOADS = re.compile(r"<(img|video|audio|source|image|input|link|a)\b[^>]*>", re.I)
ATTRIBUTE = re.compile(r"""(\s)(src|poster|srcset|(?:xlink:)?href)\s*=\s*("[^"]*"|'[^']*'|[^\s>]+)""", re.I)
STYLED = re.compile(r"""url\(\s*(&quot;|["']?)([^"')]+?)\1\s*\)""", re.I)


def take(path, project, kinds=KINDS):
    """A file of a kind a page shows, out of a work tree of this project, 5 MB at most: its bytes, or why not."""
    real = os.path.realpath(os.path.expanduser(path))
    try:
        if real.rpartition(".")[2].lower() not in kinds:
            return "not a picture, page or video"
        if project_of(os.path.dirname(real)) != project.lower():
            return "not in a folder of this project, or gone"
        if os.path.getsize(real) > 5_000_000:
            return "larger than 5 MB"
        with open(real, "rb") as f:
            return f.read()
    except (OSError, subprocess.TimeoutExpired) as why:
        return type(why).__name__


def whole(path, data, project):
    """A page with the files it loads put into it, as only the page itself goes to the owner: (page, what it can't show)."""
    folder, had, lacking, room = os.path.dirname(os.path.realpath(os.path.expanduser(path))), {}, [], [12_000_000]

    def inside(ref, kinds):
        ref = html.unescape(ref).strip()
        if not ref or re.match(r"(data:|blob:|about:|#)", ref, re.I):
            return None
        if ref not in had:
            if re.match(r"([a-z][a-z0-9+.-]*:)?//", ref, re.I) and not ref.lower().startswith("file:"):
                got = "it is on the web, which the owner's view doesn't load"
            else:
                file = urllib.parse.unquote(re.sub(r"^file://", "", re.split(r"[?#]", ref)[0], flags=re.I))
                got = take(os.path.join(folder, file), project, kinds)
                if isinstance(got, bytes) and len(got) > room[0]:
                    got = "the page's pictures are larger than 12 MB together"
            if isinstance(got, bytes):
                room[0] -= len(got)
                had[ref] = f"data:{kinds[file.rpartition('.')[2].lower()]};base64,{base64.b64encode(got).decode()}"
            else:
                had[ref] = None
                lacking.append(f"{ref[:120]} ({got})")
        return had[ref]

    def tag(found):
        kind = found.group(1).lower()

        def attribute(a):
            name, ref = a.group(2).lower(), a.group(3).strip("\"'")
            if name == "srcset":
                return ""  # the plain src is what goes along
            if kind == "a":  # a file beside the page isn't there to open
                return a.group(0) if re.match(r"(https?:|mailto:|#)", ref, re.I) else ""
            if kind == "link" and not re.search(r"\.css($|[?#])", ref, re.I):
                return a.group(0)
            new = inside(ref, {"css": "text/css"} if kind == "link" else KINDS)
            return f'{a.group(1)}{a.group(2)}="{new}"' if new else a.group(0)
        return ATTRIBUTE.sub(attribute, found.group(0))

    def styled(found):
        new = inside(found.group(2), KINDS) if re.search(r"\.(png|jpe?g|gif|webp|svg)($|[?#])", found.group(2), re.I) else None
        return f"url({new})" if new else found.group(0)
    text = STYLED.sub(styled, data.decode("utf-8", "surrogateescape"))
    return LOADS.sub(tag, text).encode("utf-8", "surrogateescape"), lacking


def fetch(ask):
    """Files for the owner to look at."""
    out, texts = {}, ask.get("texts") or []
    for path in ask["fetch"][:20]:
        got, lacking = take(path, ask["project"], TEXTS if path in texts else KINDS), []
        if isinstance(got, bytes) and path.lower().endswith(".html"):
            got, lacking = whole(path, got, ask["project"])
        out[path] = {"why": got} if isinstance(got, str) else {"data": base64.b64encode(got).decode(), **({"lacking": lacking} if lacking else {})}
    return out


def answers_in(row, asked):
    """The questions of a dialog the owner answered: [{question, options, answer, at}]."""
    out, content = [], (row.get("message") or {}).get("content")
    for b in content if isinstance(content, list) else []:
        if isinstance(b, dict) and b.get("type") == "tool_result" and b.get("tool_use_id") in asked:
            told = row.get("toolUseResult")
            for text, answer in ((told.get("answers") or {}) if isinstance(told, dict) else {}).items():
                q = next((q for q in asked[b["tool_use_id"]] if q.get("question") == text), {})
                out.append({"key": b["tool_use_id"], "question": text, "options": [o.get("label", "") for o in q.get("options", [])],
                            "answer": answer if isinstance(answer, str) else ", ".join(map(str, answer or [])), "at": row.get("timestamp")})
    return out


def answered_before(ask):
    """Every dialog the owner answered in this project's sessions of this machine since a day."""
    out = []
    for s in read({**ask, "looks": {}, "since": "9", "name": None}).get("sessions", []):
        for path in glob.glob(os.path.join(os.path.expanduser(ask["profile"]), "projects", "*", glob.escape(s["id"]) + ".jsonl"))[:1]:
            asked = {}
            with open(path, "rb") as f:
                for raw in f:
                    if b"AskUserQuestion" not in raw and b'"answers"' not in raw:
                        continue
                    for row in rows(raw):
                        content = (row.get("message") or {}).get("content")
                        for b in content if isinstance(content, list) else []:
                            if isinstance(b, dict) and b.get("type") == "tool_use" and b.get("name") == "AskUserQuestion":
                                asked[b["id"]] = (b.get("input") or {}).get("questions", [])
                        if (row.get("timestamp") or "") >= ask["answers"]:
                            out += [{**a, "session": s["name"]} for a in answers_in(row, asked)]
    return {"answers": out}


def last_of(path):
    """The last lines of a conversation, `TAIL` bytes of them. Pictures a tool read back don't count, nor come along: a few screenshots would push out all that was said."""
    size, back = os.path.getsize(path), TAIL
    with open(path, "rb") as f:
        while True:
            f.seek(max(0, size - back))
            lines = f.read(size - f.tell()).split(b"\n")
            if back < size:
                lines = lines[1:]  # begins in the middle
            kept = [x for x in lines if len(x) < 100_000 or b'"tool_result"' not in x]
            if back >= size or back >= FAR or sum(map(len, kept)) >= TAIL * 0.8:
                return b"\n".join(kept)
            back = min(back * 4, FAR)


def tail_of(path):
    """What it said last, the questions of a dialog that is open, and the pictures it showed since the owner last wrote."""
    data = last_of(path)
    said, asked, shown, looked, answered, every, flag = "", {}, [], [], [], {}, None
    for row in rows(data):
        if row.get("isSidechain"):
            continue
        if from_owner(row):
            shown, looked = [], []
        content = (row.get("message") or {}).get("content")
        if flag and (from_owner(row) or "peer" in ((o.get("origin") or {}).get("kind") for o in (row, row.get("attachment") or {}))):
            flag = {**flag, "fresh": False}  # raised before it was told something: maybe not for what it asks now
        if row.get("type") == "assistant" and isinstance(content, list):
            said = text_of(content).strip() or said
            shown += links_in(text_of(content), row.get("timestamp"))
            for b in content:
                if b.get("type") == "tool_use" and b.get("name") == "Read" and re.search(r"\.(png|jpe?g|gif|webp)$", str(b["input"].get("file_path")), re.I):
                    seen = b["input"]["file_path"]
                    name = re.sub(r"[-_]+", " ", os.path.basename(seen).rpartition(".")[0])
                    looked = [x for x in looked if x["path"] != seen] + [{"caption": f"{name} (it looked at this before it asked, and didn't show it)", "path": seen, "at": row.get("timestamp"), "looked": True}]
                if b.get("type") == "tool_use" and b.get("name") == "AskUserQuestion":
                    asked[b["id"]] = every[b["id"]] = b["input"].get("questions", [])
                elif b.get("type") == "tool_use" and (b.get("name") or "").endswith("fleet_needs_you"):
                    what = b["input"].get("what")
                    flag = {"what": what, "fresh": True} if isinstance(what, str) and not b["input"].get("settled") else None
        elif row.get("type") == "user" and isinstance(content, list):
            new = answers_in(row, every)
            answered, looked = answered + new, [] if new else looked
            for b in content:
                if isinstance(b, dict) and b.get("type") == "tool_result":
                    asked.pop(b.get("tool_use_id"), None)
    return said, [{"key": key, "questions": q} for key, q in asked.items()], shown[-12:] or (looked[-8:] if asked else []), answered[-8:], flag


def answered_behind(path, far=FAR):
    """The answers further back than `tail_of` sees: a session that reads much right after one pushes it out of the tail before the next look, and its question would end
    without it. The same rule as there: only the result of a dialog of its own, in its main conversation."""
    asked, out = {}, []
    with open(path, "rb") as f:
        f.seek(max(0, os.path.getsize(path) - far))  # a line cut in the middle is no row
        for raw in f:
            if b'"AskUserQuestion"' not in raw and b'"answers"' not in raw:
                continue
            for row in rows(raw):
                if not isinstance(row, dict) or row.get("isSidechain"):
                    continue
                content = (row.get("message") or {}).get("content")
                if row.get("type") == "assistant" and isinstance(content, list):
                    asked.update({b["id"]: b["input"].get("questions", []) for b in content if isinstance(b, dict) and b.get("type") == "tool_use" and b.get("name") == "AskUserQuestion"})
                elif row.get("type") == "user":
                    out += answers_in(row, asked)
    return out


JUST = 120  # seconds: the list takes an answer as given when a look finds it, so a late look leaves an older one to `asks pass … --answer`, which goes by its own time


WHOLE = 40_000  # characters kept of what it said before it asked; the messages before that are only counted


def before_asking(path, keys):
    """{dialog: what it said to the owner before it, since their last word}, and under "" what it said up to now. Their word is what they typed or an answer
    in a dialog. It is all there, also behind other messages, much work and a conversation that was cut down: the file keeps it. Read from the end, as far as needed."""
    size, back = os.path.getsize(path), 2_000_000
    while True:
        out, whole = said_since(path, max(0, size - back), keys)
        if whole or back >= size:
            return out
        back *= 8


def said_since(path, start, keys):
    """That, from a place in the file on, and whether the owner's last word before each of them lies behind that place."""
    every, said, out, known, had, noted = {}, [], {}, start == 0, set(), False
    whole = {"": known}
    with open(path, "rb") as f:
        f.seek(start)
        if start:
            f.readline()  # begins in the middle
        for raw in f:
            if not (b'"human"' in raw or b'"answers"' in raw or b'"assistant"' in raw and (b'"text"' in raw or b'"updates"' in raw or b"AskUserQuestion" in raw or noted)):
                continue
            try:
                row = json.loads(raw)
            except ValueError:
                continue
            message = row.get("message") if isinstance(row, dict) else None
            if not isinstance(row, dict) or row.get("isSidechain") or row.get("isApiErrorMessage") or message is not None and not isinstance(message, dict):
                continue
            if row.get("uuid"):
                if row["uuid"] in had:
                    continue  # a move can write one twice
                had.add(row["uuid"])
            typed, content = from_owner(row), (message or {}).get("content")
            if typed and not typed[1].startswith("[Request interrupted") or answers_in(row, every):
                said, known = [], True
            for b in content if row.get("type") == "assistant" and isinstance(content, list) else []:
                if not isinstance(b, dict):
                    continue
                if b.get("type") == "text" and isinstance(b.get("text"), str) and b["text"].strip():
                    said.append({"at": row.get("timestamp"), "text": b["text"].strip().encode("utf-8", "replace").decode(), **({"ends": True} if message.get("stop_reason") == "end_turn" else {})})
                elif b.get("type") == "thinking" and row.get("thinkingDisplay") == "updates" and isinstance(b.get("thinking"), str) and b["thinking"].strip():
                    # What it wrote right before a tool or a dialog mostly comes back from the API so (since Opus 5.5): a summary in a few sentences. The text itself and its
                    # links are written nowhere. With this display the thinking itself is empty, so what has words is never that.
                    said.append({"at": row.get("timestamp"), "text": b["thinking"].strip().encode("utf-8", "replace").decode(), "short": True, "in": message.get("id")})
                    noted = True  # for the tool that comes next: another one before the dialog, and it isn't about that
                elif b.get("type") == "tool_use" and b.get("name") == "AskUserQuestion" and b.get("id"):
                    asked = (b.get("input") or {}).get("questions")
                    every[b["id"]] = [q for q in asked if isinstance(q, dict)] if isinstance(asked, list) else []
                    if b["id"] in keys:
                        led = noted and said and said[-1].get("short") and said[-1]["in"] and said[-1]["in"] == message.get("id")  # written together with the dialog
                        out[b["id"]], whole[b["id"]] = kept([*said[:-1], {**said[-1], "led": True}] if led else said), known
                if b.get("type") == "tool_use":
                    noted = False
    whole[""] = known
    return {**out, "": kept(said)}, all(whole.get(k) for k in ("", *keys))


def kept(said):
    """The last messages that fit, the last one always, and how many came before them."""
    n, room = len(said), WHOLE
    while n and (n == len(said) or len(said[n - 1]["text"]) <= room):
        n -= 1
        room -= len(said[n]["text"])
    return {"read": True, "said": [{k: v for k, v in m.items() if k != "in"} for m in said[n:]], "more": n, "files": [x for m in said[n:] for x in links_in(m["text"], m["at"], FILE)]}


def unwritten(job, answered, sid=""):
    """The dialog a session stands at by its own state, where its conversation doesn't have it: Claude Code writes some only once they are answered.
    Not in the first moments (the conversation may be a little behind), nor once it was answered."""
    asked = (job.get("block") or {}).get("questions") if isinstance(job.get("block"), dict) else None
    at = str(job.get("updatedAt") or "")
    if job.get("tempo") != "blocked" or not str(job.get("needs") or "").startswith("answer: ") or not isinstance(asked, list) or not asked:
        return []
    asked = [q for q in asked if isinstance(q, dict) and q.get("question")]
    try:
        old = time.time() - calendar.timegm(time.strptime(at[:19], "%Y-%m-%dT%H:%M:%S"))
    except ValueError:
        return []
    if not asked or old < 90 or any(a["question"] == q["question"] and str(a["at"] or "") >= at for a in answered for q in asked):
        return []
    # pooltime's own id for it (src/fleet/claude/unwritten.rs), with `-` for its `:`, as keys here are cut at those. A wrong one is refused there, nothing is sent.
    names, keys = [q["question"] for q in asked], list(dict.fromkeys(a["key"] for a in answered if a.get("key")))
    before = next((k for k in reversed(keys) if {a["question"] for a in answered if a.get("key") == k} == set(names)), None)
    parts = json.dumps([sid, names, before], ensure_ascii=False, separators=(",", ":"))
    return [{"key": "unwritten-" + hashlib.sha256(parts.encode("utf-8", "replace")).hexdigest()[:24], "questions": asked}]


def mark_at(f, offset):
    """The bytes before an offset: when they change, the file was rewritten."""
    f.seek(max(0, offset - 200))
    return hashlib.sha256(f.read(min(200, offset))).hexdigest()[:16]


def tags():
    """{session id: whether it is tagged automated} for the whole fleet, from pooltime's own command, where a view is joined on this machine; else None."""
    if not os.path.exists(os.path.expanduser("~/.pooltime/fleet/view.toml")):
        return None
    try:
        done = subprocess.run(["pooltime", "view", "--json", "--all-profiles"], capture_output=True, text=True, timeout=6)
        return {s["session_id"]: s.get("automated") is not None for s in json.loads(done.stdout)["sessions"]} if done.returncode == 0 else None
    except (OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired):
        return None


TAGGED = re.compile(r'".*" \(session ([0-9a-f-]{36})\) is (no longer )?tagged automated\b')


NOT_TAGGED = "Tagging it automated failed"  # said by a start that worked otherwise


def tags_in(row, starts):
    """What the fleet answered about tags: [{session, on, at}], for a tag set or taken off by a call, and for a session started with one. `starts` keeps the calls that wait for their answer."""
    out, content = [], (row.get("message") or {}).get("content")
    for b in content if isinstance(content, list) else []:
        if not isinstance(b, dict):
            continue
        if b.get("type") == "tool_use" and str(b.get("name")).endswith("__fleet_start") and (b.get("input") or {}).get("automated") is True:
            starts.add(b.get("id"))
        elif b.get("type") == "tool_result" and not b.get("is_error"):
            text = text_of(b.get("content"))
            said = TAGGED.match(text)
            begun = re.search(r"\(session ([0-9a-f-]{36})\)", text) if b.get("tool_use_id") in starts and NOT_TAGGED not in text else None
            if said or begun:
                out.append({"session": (said or begun)[1], "on": bool(begun or not said[2]), "at": row.get("timestamp")})
    return out


def new_from_owner(path, before, since, tagging=None):
    """What the owner typed after `since` and past the last look, whole. Lines that can't be theirs aren't parsed. What was done to tags goes into `tagging`."""
    out, begun, starts = [], False, set()

    def tag_news(line):
        if tagging is not None and (b"tagged automated" in line or b"__fleet_start" in line or starts and b'"tool_result"' in line):
            with contextlib.suppress(ValueError):
                tagging.extend(tags_in(json.loads(line), starts))
    with open(path, "rb") as f:
        offset, compacted = (before or {}).get("offset") or 0, (before or {}).get("compacted") or 0
        if offset > os.path.getsize(path) or offset and mark_at(f, offset) != before.get("mark"):
            offset = compacted = 0
        begun = offset > 0
        f.seek(0)
        while tagging is not None and not (before or {}).get("tags") and f.tell() < offset:  # looked at before tags were
            tag_news(f.readline())
        f.seek(offset)
        for line in f:
            if not line.endswith(b"\n"):
                break
            offset += len(line)
            compacted += b'"isCompactSummary":true' in line
            tag_news(line)
            if b'"human"' not in line and (begun or b'"user"' not in line):
                continue
            try:
                row = json.loads(line)
            except ValueError:
                continue
            said = from_owner(row)
            first, begun = not begun, begun or row.get("type") == "user"
            if said and said[1].strip() and not said[1].startswith("[Request interrupted") and (row.get("timestamp") or "9") > since:
                out.append({"key": said[0], "at": row.get("timestamp"), "text": said[1], "first": first})
        return out, {"offset": offset, "mark": mark_at(f, offset), **({"compacted": compacted} if compacted else {}), **({"tags": True} if tagging is not None else {})}


def processes():
    """{pid: (parent, command)}, or None when that can't be told."""
    try:
        said = subprocess.run(["ps", "-axo", "pid=,ppid=,command="], capture_output=True, text=True, timeout=5).stdout
    except (OSError, subprocess.TimeoutExpired):
        return None
    return {int(a[0]): (int(a[1]), a[2]) for a in (line.split(None, 2) for line in said.splitlines()) if len(a) == 3}


def takes_answers(home, sid, running):
    """Whether pooltime's hook waits beside the session's open dialog: without it an answer can only be given there. None: can't be told."""
    top = None
    for path in glob.glob(os.path.join(home, "sessions", "*.json")):
        try:
            with open(path, encoding="utf-8") as f:
                one = json.load(f)
        except (OSError, ValueError):
            continue
        if one.get("sessionId") == sid and one.get("pid") in (running or {}):
            top = one["pid"]
    if top is None:
        return None
    for pid in [p for p, (_, command) in running.items() if "agent dialog-hook" in command]:
        for _ in range(12):
            if pid == top:
                return True
            pid = running.get(pid, (0, ""))[0]
    return False


def straight(dialogs, running, since=(1, 80)):
    """Whether pooltime can put an answer into the dialog without its hook: from 1.80.0, where one question is all that is open."""
    return len(dialogs) == 1 and len(dialogs[0]["questions"]) == 1 and runs(running, since)


def runs(running, since):
    """Whether pooltime's agent here is of that version or a newer one."""
    for _, command in (running or {}).values():
        agent = re.match(r"\S*/slots/(\d+)\.(\d+)\.\d+/pooltime agent run\b", command)
        if agent and (int(agent[1]), int(agent[2])) >= since:
            return True
    return False


def read(ask):
    home, out, known = os.path.expanduser(ask["profile"]), [], {}
    if not os.path.isdir(os.path.join(home, "projects")):
        return {"sessions": [], "bare": True}  # it has no such profile
    told = tags() if ask.get("tags") else None  # before the conversations: a tag taken off in between is seen there first
    for state in glob.glob(os.path.join(home, "jobs/*/state.json")):
        try:
            with open(state, encoding="utf-8") as f:
                job = json.load(f)
        except (OSError, ValueError):
            continue
        if ask.get("name") and ask["name"] not in (job.get("name"), job.get("sessionId"), os.path.basename(os.path.dirname(state))):
            continue
        cwd = job.get("worktreePath") or job.get("cwd") or ""
        where = cwd if os.path.isdir(cwd) else job.get("cwd") or ""
        try:
            known.setdefault(where, None if where in known else project_of(where))
        except subprocess.TimeoutExpired:  # no answer is not "another project"
            return {"error": "git is too slow here"}
        sid = job.get("sessionId")
        if known[where] != ask["project"].lower() or not sid:
            continue
        kinds = (job.get("inFlight") or {}).get("kinds") or []
        found = {"id": sid, "job": os.path.basename(os.path.dirname(state)), "name": job.get("name") or sid[:8],
                 "state": job.get("state"), "tempo": job.get("tempo"), "needs": job.get("needs"), "detail": job.get("detail"),
                 "updated": job.get("updatedAt"), "cwd": cwd, "branch": job.get("worktreeBranch"), "running": kinds,
                 "prs": [c["href"] for c in job.get("children") or [] if c.get("kind") == "pr" and c.get("href")][-8:],
                 "said": "", "dialogs": [], "shown": [], "answered": [], "flag": None, "before": {}, "owner": [], "look": None, "there": False, "tag_calls": []}
        paths = glob.glob(os.path.join(home, "projects", "*", glob.escape(sid) + ".jsonl"))
        if paths:
            path = max(paths, key=os.path.getmtime)
            found["written"] = int(os.path.getmtime(path))
            found["said"], found["dialogs"], found["shown"], found["answered"], found["flag"] = tail_of(path)
            found["said"] = found["said"][-3000:]
            hidden = not found["dialogs"]
            if hidden:
                found["dialogs"] = unwritten(job, found["answered"], sid)
            if found["dialogs"] or found["needs"] or found["state"] == "blocked":
                try:
                    found["before"] = before_asking(path, {d["key"] for d in found["dialogs"] if not d["key"].startswith("unwritten-")})
                except Exception:  # noqa: BLE001 - a row nobody thought of: the rest of the machine is still read
                    found["before"] = {}
                named = [x for b in found["before"].values() for m in b["said"] for x in links_in(m["text"], m["at"])]
                named += [x for d in found["dialogs"] for q in d["questions"] if isinstance(q, dict)
                          for t in (q.get("question"), *(o.get("description") for o in q.get("options") or [] if isinstance(o, dict))) for x in links_in(str(t or ""), None)]
                if any(m.get("led") for b in found["before"].values() for m in b["said"]):  # whether it showed them is lost
                    found["shown"] = [{**x, "caption": x["caption"].replace(", and didn't show it)", ")")} if x.get("looked") else x for x in found["shown"]]
                if named:
                    shown = [x for x in found["shown"] if not x.get("looked")] + named
                    found["shown"] = [x for n, x in enumerate(shown) if all(x["path"] != y["path"] for y in shown[n + 1:])][-40:]
            if found["dialogs"]:
                if all(x.get("looked") for x in found["shown"]):  # it linked none
                    files = lying(cwd)
                    for q in (q for d in found["dialogs"] for q in d["questions"] if isinstance(q, dict)):
                        q["named"] = named_in(q, files)
                known["ps"] = known.get("ps") or processes()
                found["takes"] = takes_answers(home, sid, known["ps"])
                if found["takes"] is False:
                    found["takes"] = straight(found["dialogs"], known["ps"])
                if hidden:  # pooltime knows such a dialog from 1.81.0
                    found["takes"] = bool(found["takes"]) and runs(known["ps"], (1, 81))
                    found["there"] = not found["takes"]
            if ask.get("pictures"):
                found["messages"], found["lying"] = pictures(path), listed(path, cwd, ask.get("word") or "", ask.get("from") or 0)
            look = (ask.get("looks") or {}).get(sid)
            if ask.get("far") or look and look.get("offset") != os.path.getsize(path):  # it wrote since the last look
                with contextlib.suppress(Exception):  # a row nobody thought of, far back: the rest of the machine is still read
                    far = answered_behind(path, sys.maxsize if ask.get("far") else FAR)
                    just = time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(time.time() - JUST))
                    found["answered"] = [a for a in far if ask.get("far") or str(a["at"] or "") >= just] + found["answered"]
            if not ask.get("name"):
                found["owner"], found["look"] = new_from_owner(path, ask["looks"].get(sid), ask["since"], found["tag_calls"] if ask.get("tags") else None)
        out.append(found)
    return {"sessions": out, **({"tags": told} if ask.get("tags") else {})}


MADE = {"target", "node_modules", "build", "dist", ".gradle", ".kotlin", "__pycache__", ".venv", "venv", ".next", ".turbo", ".cache", ".pytest_cache", ".DS_Store",
        ".worktrees", "coverage"}


def folder_state(cwd, nested=True):
    """What would be lost with this folder, with the worktrees in it where they go too. A question git doesn't answer is a reason to keep it."""
    lost, gone_with = [], []
    status = git(cwd, "status", "--porcelain", "--ignored", "--untracked-files=normal")
    unpushed = git(cwd, "log", "--oneline", "HEAD", "--not", "--remotes")
    trees = git(cwd, "worktree", "list", "--porcelain")
    stashes = git(cwd, "stash", "list")
    branch = git(cwd, "branch", "--show-current")
    if None in (status, unpushed, trees, stashes, branch):
        lost.append("git gave no answer")
    changed = [x for x in (status or "").splitlines() if not x.startswith("!!")]
    ignored = [x[3:].strip('"') for x in (status or "").splitlines() if x.startswith("!!")]
    if changed:
        lost.append(f"{len(changed)} files are not committed")
    if unpushed:
        lost.append(f"{len(unpushed.splitlines())} commits are not pushed")
    if branch and any(f"on {branch}:" in x.lower() or f"on {branch.lower()}:" in x.lower() for x in (stashes or "").splitlines()):
        lost.append("a stash of its branch")
    real = os.path.realpath(cwd)
    for line in (trees or "").splitlines():
        inner = line[9:] if line.startswith("worktree ") else ""
        if nested and inner and os.path.realpath(inner).startswith(real + os.sep):
            below = folder_state(inner)
            lost += [f"{os.path.relpath(inner, cwd)}: {x}" for x in below["lost"]]
    for path in ignored:
        parts = path.rstrip("/").split("/")
        if parts[0] in (".scratch", ".superpowers", ".claude"):
            gone_with.append(path)
        elif not MADE & set(parts) and not path.endswith((".pyc", ".log")):
            lost.append(f"{path} is not in git")
    return {"branch": branch, "changed": changed, "unpushed": (unpushed or "").splitlines(), "lost": lost[:8], "gone_with": gone_with[:8],
            "last": git(cwd, "log", "-1", "--format=%h %s (%cr)")}


def peek(ask):
    for s in read(ask).get("sessions", []):
        if ask["name"] in (s["name"], s["id"], s["job"]):
            if ask.get("pictures"):
                return s
            s["main"] = os.path.isdir(os.path.join(s["cwd"], ".git"))  # the project's own checkout, which stays: the worktrees in it are others'
            s["git"] = folder_state(s["cwd"], not s["main"]) if os.path.isdir(s["cwd"]) and git(s["cwd"], "rev-parse", "--is-inside-work-tree") == "true" else None
            return s
    return None


if __name__ == "__main__":
    json.dump((fetch if ASK.get("fetch") else answered_before if ASK.get("answers") else peek if ASK.get("name") else read)(ASK), sys.stdout)  # noqa: F821 - put before this text
