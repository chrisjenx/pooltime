// fleet_tune: sends the main conversation's requests on the model and effort the fleet set for
// this session, which its machine's agent writes to `pooltime-tune.json` in the session's job
// folder. Without that file, or when anything here fails, a request goes out as Claude Code made
// it. A subagent's requests are never touched, nor are the profile's settings.
//
// Loaded only by Claude Code versions with function hooks; older ones skip `modules` in
// hooks.json. The agent's half: src/fleet/claude/tune.rs.

const TUNE = "pooltime-tune.json";
// Written when a session starts: tells the agent that this process has the hook.
const READY = "pooltime-tune.ready";

async function file($, name) {
  const dir = await $.env.get("CLAUDE_JOB_DIR");
  return dir ? `${dir}/${name}` : undefined;
}

async function read($) {
  try {
    const tune = JSON.parse(await $.fs.read(await file($, TUNE)));
    return tune && typeof tune === "object" ? tune : {};
  } catch {
    return {};
  }
}

async function write($, tune) {
  await $.fs.write(await file($, TUNE), JSON.stringify(tune));
}

// The owner picked it in the session: that wins over what the fleet set before.
async function drop($, keys) {
  const tune = await read($);
  if (!keys.some((key) => key in tune)) return;
  for (const key of keys) delete tune[key];
  await write($, tune);
}

// A model that has answered here: its requests stream straight through.
let answered;

export const register = (on) => {
  on("session.start", async ($, e, next) => {
    const ready = await file($, READY);
    if (ready) await $.fs.write(ready, "1");
    return next(e);
  });

  on("turn.step", async function* ($, e, next) {
    if (e.agentId !== undefined) return yield* next(e);
    const tune = await read($);
    const set = {};
    if (typeof tune.model === "string" && tune.model !== tune.failed) set.model = tune.model;
    if (typeof tune.effort === "string") set.effort = tune.effort;
    if (set.model === undefined || set.model === answered) return yield* next({ ...e, ...set });

    // The first request on another model: when no answer comes, the session's own model gets
    // the request, and keeps the session if it does answer.
    const held = [];
    let begun = false;
    const stream = next({ ...e, ...set });
    for (;;) {
      const { done, value } = await stream.next();
      if (done) {
        if (begun || value.stopReason !== null || next.signal.aborted) {
          yield* held;
          return value;
        }
        break;
      }
      if (!begun && value.kind === "engine") {
        held.push(value);
        continue;
      }
      if (!begun) {
        begun = true;
        answered = set.model;
        yield* held.splice(0);
      }
      yield value;
    }
    const own = yield* next({ ...e, effort: set.effort ?? e.effort });
    if (own.stopReason !== null) await write($, { ...(await read($)), failed: set.model });
    return own;
  });

  // What `/model` and `/effort` print once something was picked ("Kept model as" otherwise).
  on("session.append", { door: "command" }, async ($, e, next) => {
    for (const { text } of e.message.content) {
      const said = /^<local-command-stdout>Set (model|effort level) to (.*)/.exec(text ?? "");
      if (said?.[1] === "effort level") await drop($, ["effort"]);
      else if (said) await drop($, / with `\w+` effort/.test(said[2]) ? ["model", "effort"] : ["model"]);
    }
    return next(e);
  });

  on("classic.PostModelSwitch", async ($, e, next) => {
    if (["command", "picker", "sdk"].includes(e.source)) await drop($, ["model"]);
    return next(e);
  });
};
