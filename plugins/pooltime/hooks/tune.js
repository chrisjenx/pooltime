// fleet_tune: sends the main conversation's requests on the model and effort that the fleet set
// for this session. Two files in the session's job folder, each written by one side only:
// - pooltime-tune.json, by the machine's agent (src/fleet/claude/tune.rs): what was set, when, and
//   which `--model` and `--effort` the session had then;
// - pooltime-tune.hook.json, by this hook: its process, the model and effort the session had
//   before, when the owner last picked one in the session, and when what was set went unanswered.
// Both sides take what was set only while nothing newer says otherwise. Without the first file, or
// when anything here fails, a request goes out as Claude Code made it. The profile's settings and
// the session's own flags are never touched.
//
// Claude Code versions without function hooks skip `modules` in hooks.json.

const TUNE = "pooltime-tune.json";
const HOOK = "pooltime-tune.hook.json";
// Requests in a row that go unanswered while the session's own choice answers.
const MISSES = 2;

// This process's job folder and what HOOK says; null when the process isn't the job's own: one
// that a session starts (`claude -p` in Bash) has its $CLAUDE_JOB_DIR, and may have its id.
let job;
let writing = Promise.resolve();

async function json($, file) {
  try {
    const value = JSON.parse(await $.fs.read(file));
    return value && typeof value === "object" ? value : {};
  } catch {
    return {};
  }
}

async function ours($) {
  if (job !== undefined) return job;
  const dir = await $.env.get("CLAUDE_JOB_DIR");
  if (!dir) return (job = null);
  const { stdout } = await $.process.run(["sh", "-c", "echo $PPID"]);
  const pid = Number(stdout);
  // Claude Code's own record of this process.
  const process = await json($, `${dir}/../../sessions/${pid}.json`);
  // Not to be read just now: asked again at the next event.
  if (!process.pid) return null;
  const own = process.jobId === dir.split("/").pop();
  return (job = own ? { dir, pid, says: await json($, `${dir}/${HOOK}`) } : null);
}

// Whether it is on the disk now; kept in memory either way.
function say($, { dir, says }, more) {
  Object.assign(says, more);
  const text = JSON.stringify(says);
  writing = writing.then(async () => {
    try {
      await $.fs.write(`${dir}/${HOOK}.tmp`, text);
      await $.fs.rename(`${dir}/${HOOK}.tmp`, `${dir}/${HOOK}`);
      return true;
    } catch {
      return false;
    }
  });
  return writing;
}

async function picked($, keys) {
  const mine = await ours($);
  if (!mine) return;
  const tune = await json($, `${mine.dir}/${TUNE}`);
  const now = await $.clock.now();
  // Not before what it is to win over, also when the clocks differ.
  const at = keys.map((key) => [key, Math.max(now, tune[key]?.at ?? 0)]);
  await say($, mine, { picked: { ...mine.says.picked, ...Object.fromEntries(at) } });
  if (keys.includes("model")) await switched($, mine);
}

async function switched($, mine) {
  const { own } = mine.says;
  if (own) await say($, mine, { own: { ...own, model: await $.session.model() } });
}

function flag(flags, name) {
  let value = null;
  flags.forEach((f, i) => {
    if (f === name) value = flags[i + 1] ?? null;
    else if (String(f).startsWith(`${name}=`)) value = f.slice(name.length + 1);
  });
  return value;
}

// What the fleet set and still holds: `effective` in tune.rs is the same.
function effective(tune, says, flags) {
  const set = { at: 0 };
  for (const key of ["model", "effort"]) {
    const { value, at, own = null } = tune[key] ?? {};
    if (typeof value !== "string") continue;
    if (at <= Math.max(says.picked?.[key] ?? 0, says.failed?.at ?? 0)) continue;
    // Picked while this hook was off: Claude Code keeps picks in these flags. It adds a
    // `--model` by itself to a session that had none.
    const unknown = !flags || (key === "model" && own === null);
    if (!unknown && flag(flags, `--${key}`) !== own) continue;
    set[key] = value;
    set.at = Math.max(set.at, at);
  }
  return set;
}

// Keep the model and effort the session had before; whether they are on the disk. Once known, the
// model changes only with a pick, a switch by Claude Code or the `--model` flag: a session that
// wakes up takes the model of its last answer for its own, which may be one that was set here.
async function noteOwn($, mine, model, effort, flags) {
  const was = mine.says.own;
  const now = flags ? flag(flags, "--model") : (was?.flag ?? null);
  const own = { model: was && was.flag === now ? was.model : model, effort, flag: now };
  return JSON.stringify(own) === JSON.stringify(was) || (await say($, mine, { own }));
}

export const register = (on) => {
  on("session.start", async ($, e, next) => {
    const mine = await ours($);
    if (mine) await say($, mine, { pid: mine.pid });
    return next(e);
  });

  on("turn.step", async function* ($, e, next) {
    const mine = await ours($);
    const tune = mine ? await json($, `${mine.dir}/${TUNE}`) : {};
    // Never set: nothing to do or to put right.
    if (!tune.model && !tune.effort && !mine?.says.own) return yield* next(e);
    const { says } = mine;
    const main = e.agentId === undefined;
    const model = await $.session.model();
    const { respawnFlags } = await json($, `${mine.dir}/state.json`);
    const flags = Array.isArray(respawnFlags) ? respawnFlags : null;
    const isKept = main && (await noteOwn($, mine, model, e.effort, flags));
    // Claude Code's own fallback, or the model a subagent was given: that stands.
    if (e.model !== model) return yield* next(e);
    const own = { ...e, model: says.own?.model ?? model };
    const { at, ...set } = isKept ? effective(tune, says, flags) : {};
    if (!set.model && !set.effort) return yield* next(own);

    // What comes before an answer is held back: without one, the request goes out again on the
    // session's own choice.
    const held = [];
    const stream = next({ ...own, ...set });
    let ended = false;
    let begun = false;
    try {
      for (;;) {
        const { done, value } = await stream.next();
        ended = done;
        if (done && !begun && value.stopReason === null && !next.signal.aborted) break;
        if (done || value.kind !== "engine") {
          begun = true;
          yield* held.splice(0);
        }
        if (done) {
          if (value.stopReason !== null && says.misses) await say($, mine, { misses: undefined });
          return value;
        }
        if (begun) yield value;
        else held.push(value);
      }
    } finally {
      if (!ended) await stream.return?.();
    }
    const answer = yield* next(own);
    if (answer.stopReason !== null) {
      // Kept in the file: a session may be woken anew for each message.
      const count = (says.misses?.of === at ? says.misses.count : 0) + 1;
      const failed = { at: Math.max(await $.clock.now(), at) };
      await say($, mine, count < MISSES ? { misses: { of: at, count } } : { misses: undefined, failed });
    }
    return answer;
  });

  // What /model, /effort and their pickers print once something was picked. Printed also when the
  // pick is what the session had, which nothing else tells.
  on("session.append", { door: "command" }, async ($, e, next) => {
    for (const { text } of e.message.content) {
      const said = /^<local-command-stdout>(Set model|Set effort level|Effort(?: level)? set) to (.*)/;
      const [, what, to] = said.exec(text ?? "") ?? [];
      if (what === "Set model") {
        await picked($, / with `\w+` effort/.test(to) ? ["model", "effort"] : ["model"]);
      } else if (what) {
        await picked($, ["effort"]);
      }
    }
    return next(e);
  });

  on("classic.PostModelSwitch", async ($, e, next) => {
    if (["command", "picker", "sdk"].includes(e.source)) await picked($, ["model"]);
    else if (e.source === "auto") {
      const mine = await ours($);
      if (mine) await switched($, mine);
    }
    return next(e);
  });
};
