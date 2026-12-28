// fleet_tune: sends the main conversation's requests on the model and effort that the fleet set
// for this session. Two files in the session's job folder, each written by one side only:
// - pooltime-tune.json, by the machine's agent (src/fleet/claude/tune.rs): what was set, when, and
//   which `--model` and `--effort` the session had then;
// - pooltime-tune.hook.json, by this hook: its process, when the owner last picked a model or an
//   effort in the session, and a model that doesn't answer.
// Both sides take what was set only while nothing newer says otherwise. Without the first file, or
// when anything here fails, a request goes out as Claude Code made it. A subagent's requests are
// never touched, nor are the profile's settings.
//
// Claude Code versions without function hooks skip `modules` in hooks.json.

const TUNE = "pooltime-tune.json";
const HOOK = "pooltime-tune.hook.json";
// Requests in a row that a model leaves unanswered while the session's own answers.
const MISSES = 2;

// This process's job folder and what HOOK says; null when the process isn't the job's own session:
// one that a session starts (`claude -p` in Bash) has its $CLAUDE_JOB_DIR too.
let job;
let misses = 0;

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
  const state = await json($, `${dir}/state.json`);
  // Not to be read just now: asked again at the next event.
  if (!state.sessionId) return null;
  // The second one is the conversation's id since a /clear or a resume.
  const own = [state.sessionId, state.resumeSessionId].includes(await $.session.id());
  return (job = own ? { dir, says: await json($, `${dir}/${HOOK}`) } : null);
}

async function say($, { dir, says }, more) {
  Object.assign(says, more);
  await $.fs.write(`${dir}/${HOOK}`, JSON.stringify(says));
}

async function picked($, keys) {
  const mine = await ours($);
  if (!mine) return;
  const now = await $.clock.now();
  const at = Object.fromEntries(keys.map((key) => [key, now]));
  await say($, mine, { picked: { ...mine.says.picked, ...at } });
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
async function tuned($, { dir, says }) {
  const tune = await json($, `${dir}/${TUNE}`);
  if (!tune.model && !tune.effort) return {};
  const flags = (await json($, `${dir}/state.json`)).respawnFlags;
  const set = {};
  for (const key of ["model", "effort"]) {
    const { value, at, own = null } = tune[key] ?? {};
    if (typeof value !== "string" || at <= (says.picked?.[key] ?? 0)) continue;
    // Picked while this hook was off: Claude Code keeps picks in these flags. It adds a
    // `--model` by itself to a session that had none.
    const unknown = !Array.isArray(flags) || (key === "model" && own === null);
    if (!unknown && flag(flags, `--${key}`) !== own) continue;
    if (key === "model" && says.failed?.model === value && says.failed.at >= at) continue;
    set[key] = value;
  }
  return set;
}

export const register = (on) => {
  on("session.start", async ($, e, next) => {
    const mine = await ours($);
    if (mine) {
      const { stdout } = await $.process.run(["sh", "-c", "echo $PPID"]);
      await say($, mine, { pid: Number(stdout) });
    }
    return next(e);
  });

  on("turn.step", async function* ($, e, next) {
    const mine = e.agentId === undefined ? await ours($) : null;
    const { model, effort } = mine ? await tuned($, mine) : {};
    const own = effort === undefined ? e : { ...e, effort };
    // A model other than the session's is Claude Code's own fallback: that stands.
    if (model === undefined || e.model !== (await $.session.model())) return yield* next(own);

    // What comes before an answer is held back: without one, the request goes out again as Claude
    // Code made it.
    const held = [];
    const stream = next({ ...own, model });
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
          if (value.stopReason !== null) misses = 0;
          return value;
        }
        if (begun) yield value;
        else held.push(value);
      }
    } finally {
      if (!ended) await stream.return?.();
    }
    const answer = yield* next(e);
    if (answer.stopReason !== null && ++misses >= MISSES) {
      misses = 0;
      await say($, mine, { failed: { model, at: await $.clock.now() } });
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
    return next(e);
  });
};
