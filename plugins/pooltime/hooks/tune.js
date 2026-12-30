// fleet_tune: sends the main conversation's requests on the model and effort that the fleet set
// for this session. Two files in the session's job folder, each written by one side only:
// - pooltime-tune.json, by the machine's agent (src/fleet/claude/tune.rs): what was set, when, and
//   which `--model` and `--effort` the session had then;
// - pooltime-tune.hook.json, by this hook: its process, the model and effort the session has by
//   itself (`own`), the models it ran on here (`ran`), when the owner last picked one in the
//   session, and when what was set went unanswered.
// Both sides take what was set only while nothing newer says otherwise. Without the first file, or
// when anything here fails, a request goes out as Claude Code made it. The profile's settings and
// the session's own flags are never touched.
//
// Claude Code versions without function hooks skip `modules` in hooks.json.

const TUNE = "pooltime-tune.json";
const HOOK = "pooltime-tune.hook.json";
// Requests in a row that go unanswered while the session's own choice answers.
const MISSES = 2;
// How long what the owner picked can't be tuned over (ms). What was set within it crossed with the
// pick: the agent refuses it once it knows. `HOLD_MS` in tune.rs is the same.
const HOLD = 10 * 60_000;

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
  return (job = own ? { dir, pid, says: await json($, `${dir}/${HOOK}`), isSaved: true } : null);
}

// Whether it is on the disk now. Kept in memory either way: a pick holds also when it can't be
// written.
function say($, mine, more) {
  Object.assign(mine.says, more);
  const text = JSON.stringify(mine.says);
  writing = writing.then(async () => {
    try {
      await $.fs.write(`${mine.dir}/${HOOK}.tmp`, text);
      await $.fs.rename(`${mine.dir}/${HOOK}.tmp`, `${mine.dir}/${HOOK}`);
      return (mine.isSaved = true);
    } catch {
      return (mine.isSaved = false);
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
    const picked = says.picked?.[key];
    if ((picked && at <= picked + HOLD) || at <= (says.failed?.at ?? 0)) continue;
    // Picked while this hook was off: Claude Code keeps picks in these flags. It adds a
    // `--model` by itself to a session that had none.
    const unknown = !flags || (key === "model" && own === null);
    if (!unknown && flag(flags, `--${key}`) !== own) continue;
    set[key] = value;
    set.at = Math.max(set.at, at);
  }
  return set;
}

// Whether `name`, an alias such as `sonnet` or a full id, means `model`.
function means(name, model) {
  const [n, m] = [name, model].map((x) => String(x ?? "").replace(/\[.*\]$/, "").replace(/-\d{8}$/, ""));
  return n !== "" && (n === m || m.split("-").includes(n));
}

// The model the session has by itself, where Claude Code takes `model` for it. That is so unless
// the session woke up on a model that was set here: one without a `--model` takes the model of its
// last answer, whatever flag Claude Code then adds from the profile's settings.
function ownModel({ own, ran = [] }, tune, model, flags) {
  if (![...ran, tune.model?.value].some((name) => means(name, model))) return model;
  if (flags && means(flag(flags, "--model"), model)) return model;
  // Without this hook's own note (its file was damaged), what the agent saw.
  const before = own?.model ?? tune.from?.model ?? model;
  return means(before, model) ? model : before;
}

// Keep what the session has by itself, and that it runs on `set` now; whether it is on the disk.
async function note($, mine, own, set) {
  const { says } = mine;
  const ran = [...new Set([...(says.ran ?? []), ...(set ? [set] : [])])];
  const isSame = JSON.stringify([own, ran]) === JSON.stringify([says.own, says.ran ?? []]);
  return (isSame && mine.isSaved) || (await say($, mine, { own, ran }));
}

// A step of a session in the fleet.
async function* step($, e, next) {
  const mine = await ours($);
  const tune = mine ? await json($, `${mine.dir}/${TUNE}`) : {};
  // Never set: nothing to do or to put right.
  if (!tune.model && !tune.effort && !mine?.says.own) return yield* next(e);
  const { says } = mine;
  const model = await $.session.model();
  const { respawnFlags } = await json($, `${mine.dir}/state.json`);
  const flags = Array.isArray(respawnFlags) ? respawnFlags : null;
  const before = ownModel(says, tune, model, flags);
  let set = {};
  let at;
  if (e.agentId === undefined) {
    ({ at, ...set } = effective(tune, says, flags));
    if (!(await note($, mine, { model: before, effort: e.effort }, set.model))) set = {};
  }
  // Claude Code's own fallback, or the model a subagent was given: that stands.
  if (e.model !== model) return yield* next(e);
  const own = before === model ? e : { ...e, model: before };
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
}

export const register = (on) => {
  job = undefined;
  on("session.start", async ($, e, next) => {
    const mine = await ours($);
    if (mine) await say($, mine, { pid: mine.pid });
    // Claude Code hands every piece of an answer through a hook on this, at about 0.1 ms: only
    // where the fleet can set something. `job` is null for sure in any other process.
    if (job !== null) on("turn.step", step);
    return next(e);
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
