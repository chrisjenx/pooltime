"""The machines of the fleet, from pooltime's own command. A machine is known by its host key, which it keeps when it gets another name."""
import os, re, subprocess

from store import now

LEFT = 24 * 3600  # how long the fleet must list a machine no more before it is dropped: just after the fleet server started, some are missing
STEP = 600  # the most that one look-up adds to that: what nobody looked at doesn't count


def listed(limit=20):
    """{name: {key, local}} of every other machine that takes shells, also one that is away; or None when nobody could say."""
    try:
        done = subprocess.run(["pooltime", "ssh", "config"], capture_output=True, text=True, timeout=limit)
        wrote = re.match(r"wrote (/.+)", done.stdout)
        if done.returncode or not wrote:
            return None
        with open(wrote[1], encoding="utf-8") as f:
            local = next((line.split(":", 1)[1].split() for line in f if line.startswith("# pooltime local machines:")), [])
        with open(os.path.join(os.path.dirname(wrote[1]), "known_hosts"), encoding="utf-8") as f:
            rows = [line.split() for line in f if line.strip()]
        return {name: {"key": r[2], "local": name in local} for r in rows for name in [r[0].removesuffix(".pooltime")]}
    except (OSError, ValueError, IndexError, subprocess.TimeoutExpired):
        return None


def match(known, there, same, gap):
    """What became of the machines: those to go on with, {old name: new name}, and the names of those that left."""
    free, now_called = dict(there), {}
    for n, k in enumerate(known):
        if k.get("key") and k["key"] == there.get(k["name"], {}).get("key"):
            now_called[n] = k["name"]
            free.pop(k["name"])
    for n, k in enumerate(known):
        new = None if n in now_called else next((name for name, t in free.items() if t["key"] == k.get("key")), None)
        if new:
            now_called[n] = new
            free.pop(new)
    for n, k in enumerate(known):  # set up anew, or never looked up before
        if n not in now_called and k["name"] in free:
            now_called[n] = k["name"]
            free.pop(k["name"])
    for n, k in enumerate(known):
        new = None if n in now_called or k.get("key") else next((name for name in free if same(k["name"], name)), None)
        if new:
            now_called[n] = new
            free.pop(new)
    stay, renamed, left = [], {}, []
    for n, k in enumerate(known):
        if n in now_called:
            stay.append({"name": now_called[n], **there[now_called[n]]})
            if now_called[n] != k["name"]:
                renamed[k["name"]] = now_called[n]
        elif k.get("key") and any(t["key"] == k["key"] for t in there.values()):  # it joined under a new name, and had both for a while
            renamed[k["name"]] = next(name for name, t in there.items() if t["key"] == k["key"])
        elif k["name"] in now_called.values() or k.get("lacking", 0) + gap >= LEFT:
            left.append(k["name"])
        else:
            stay.append({**k, "lacking": k.get("lacking", 0) + gap})
    return stay + [{"name": name, **t} for name, t in free.items()], renamed, left


def rename(store, state, names):
    """Everything that is kept under a machine's name goes on under its new one."""
    def new(name):
        return names.get(name, name)
    for seen in [*state["seen"].values(), *([state["me"]] if state.get("me") else [])]:
        seen["machine"] = new(seen.get("machine"))
    state["missed"] = {new(m): n for m, n in state.get("missed", {}).items()}
    state["said"] = {f"away:{new(k[5:])}" if k.startswith("away:") else k: at for k, at in state["said"].items()}
    state["met"] = sorted(set(map(new, state.get("met", []))))
    shown = store.read("sessions.json", None)
    if shown:
        store.write("sessions.json", {**shown, "sessions": [{**s, "machine": new(s["machine"])} for s in shown["sessions"]]})
    with store.lock():
        asked, changed = store.read("questions.json", []), False
        for item in (i for q in asked for part in (q.get("about_it"), q.get("page"), q.get("gave")) for kind in ("items", "files") for i in (part or {}).get(kind) or []):
            if item.get("machine") in names:
                item["machine"], changed = new(item["machine"]), True
        if changed:
            store.write("questions.json", asked)
        lies = store.read("copy.json", None) or {"on": store.settings().get("backup_on")}
        if {lies["on"], *lies.get("before", [])} & set(names):
            store.write("copy.json", {**lies, "on": new(lies["on"]), "before": [new(m) for m in lies.get("before", [])]})


def drop(state, name):
    """Forgets a machine that left the fleet. The names of the sessions that went with it."""
    went = [seen for seen in state["seen"].values() if seen["machine"] == name and not seen["gone"]]
    for seen in went:
        seen["gone"] = True
    state.get("missed", {}).pop(name, None)
    state["said"].pop(f"away:{name}", None)
    state["met"] = [m for m in state.get("met", []) if m != name]
    return [seen["name"] for seen in went if not seen.get("mine")]


def follow(store, state, same, tell):
    """Brings the machines up to date with the fleet, before each look: a name may be another machine's by now. When it can't be asked, the last known ones count. Whether `state` changed."""
    had = store.read("machines.json", {})
    there = listed()
    if there is None:
        return False
    known = had.get("machines") or [{"name": m} for m in store.settings()["machines"] if m != "."]
    stay, renamed, left = match(known, there, same, min(now() - had.get("at", now()), STEP))
    for name in left:  # before the renames: another may have its name now
        went = drop(state, name)
        if went:
            tell(f"{name} is no longer in the fleet, and what ran there is gone: {', '.join(went)}", f"left:{name}:{now()}")
    if renamed:
        rename(store, state, renamed)
    if left or renamed:
        store.write("collect.json", state)
    store.write("machines.json", {"at": now(), "machines": stay})
    machines = [".", *(m["name"] for m in stay)]
    if machines != store.settings()["machines"]:
        store.set(machines=machines)
    return bool(left or renamed)


def others(store, but):
    """Where the safety copy can go instead: machines that answer, the owner's own last."""
    away = store.read("collect.json", {}).get("missed", {})
    known = store.read("machines.json", {}).get("machines") or [{"name": m} for m in store.settings()["machines"] if m != "."]
    return [m["name"] for m in sorted(known, key=lambda m: (bool(m.get("local")), m["name"])) if m["name"] not in (*away, but) and not m.get("lacking")]
