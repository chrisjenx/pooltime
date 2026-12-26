# Safe upgrades: two slots, and one machine first

Status: approved 2026-12-25 (issue #422, which includes #407). The owner picked: a launcher with
two slots, a Homebrew bottle, one machine at a time for every update, one phone alert per failure.

## Intent

On 2026-12-25 an upgrade took machines offline. Owner: "Man that was scary everything went
offline, we need to handle that much better with some sort of fallback if upgrade fails", and on
how: "Can we do something similar to what we did with the pool where it switches over. Or like
chrome it duel boots and changes so its seamless for falls back?"

An upgrade that goes wrong must leave a machine online on the version it had, by itself.

## What was measured (2026-12-25)

- **launchd ties a service to one exact binary on some Macs.** `launchctl print` then shows
  `managed LWCR`, a requirement on the binary's `cdhash`. Release binaries are ad-hoc signed, so
  each release has another `cdhash`. When launchd starts the job again after the file changed, it
  can refuse: `needs LWCR update`, exit 78 `EX_CONFIG`. Two of three Macs had a managed job. A
  made-up job, also one in `~/Library/LaunchAgents`, did not get one, so the refusal could not be
  reproduced and what makes a job managed is not known. `bootout` and `bootstrap` cleared it.
- **An in-place re-execution hides this**: launchd is not asked, so the agent runs, but its next
  crash or restart may be refused.
- **The Homebrew hang, reproduced in a separate Homebrew** by making `build.rb` sleep: today's
  formula loses its command and stays stuck. A formula with a bottle doesn't run `build.rb`, but
  two other sandboxed children (`sandbox_operation.rb`), which could hang the same way. Made to
  hang while unpacking, before the old version is unlinked, the command kept working. Made to hang
  in the short `relocate` step after it, the command was gone. So a bottle makes this rarer and
  shorter; the time limit and the link-back are what a machine relies on.
- **An upgrade that finds the old version unlinked doesn't link the new one.** With the old one
  linked back first (also in brew's own record), the next upgrade links as it should.
- **Ending brew's process group is not enough** (as #407 proposed): the stuck child is in a process
  group of its own and survived it. The whole process tree has to be ended.
- **Every agent moves at once** because each follows the version the server names, whether or not
  someone runs `pooltime fleet update`. So "one first" has to be decided in the server.

## Goals

- The old agent keeps running until the new one has signed in to the fleet server.
- A new version the server doesn't hear from within 3 minutes, or that keeps crashing later, is
  replaced by the previous one without anyone's help, also when it never starts.
- The `pooltime` command is missing for no longer than the swap of a link, and comes back after a
  failed, stuck or killed upgrade.
- One machine first. A failure stops the rest.
- The owner is told once, in words that say which version runs and what to do.

## Non-goals and anti-goals

- No second service per machine, and no permanent watchdog.
- No Developer ID signing. (It would give releases a stable identity; a separate decision.)
- The pool and the fleet server keep their own update and fallback.
- Not a fallback that causes outages: a fleet server that is down is no reason to go back.

## Approaches

1. **A watcher per update.** The agent still replaces itself; a temporary process puts the old
   version back. Small, but the machine is offline while it waits, and later crashes are missed.
2. **A permanent watchdog service.** Catches later crashes, but is one more thing to keep working.
3. **A launcher with two slots (picked).** Falls back in seconds, catches later crashes, and gives
   launchd a file that doesn't change. Costs a bigger change and a one-time move of each service.

## Design

### Launcher and slots

    <fleet dir>/launcher/pooltime         what launchd or systemd starts: `agent launch`
    <fleet dir>/slots/1.68.0/pooltime     previous
    <fleet dir>/slots/1.69.0/pooltime     current
    <fleet dir>/slots.json                current, previous, the version on trial, refused versions

- The launcher is a copy of a pooltime binary. It holds no fleet logic, tokens or network code. It
  starts a worker (`agent run`) from a slot, passes signals on, and restarts it with a back-off.
- It is replaced only when the protocol between it and its workers needs it, never with each
  release. Its messages are lines on a socket pair, like the pool supervisor's
  (`src/supervisor/proto.rs`); both sides ignore what they don't know.
- **Switch:** the running agent installs the release, copies the binary into a slot and asks for a
  trial. The launcher starts the new worker on standby. It loads its config, signs in to the
  server, changes nothing, and says `ready`. The old worker lets relayed answers finish, stops its
  loops, gives up the instance lock and the relay port, and says `released`. The new one becomes
  `active`. The old version stays parked until the trial ends. (Built as: the old worker exits and
  a fresh one of its version waits on standby, so that nothing it left running can act twice.)
- **Trial:** passed once the server has accepted a report from the new worker. Failed when it exits,
  or has no accepted report after 3 minutes while the server answers. While the server does not
  answer, the clock stops. On failure the new worker is ended and the parked one is active again;
  if that one is gone, it is started from its slot.
- **Later crashes:** 5 exits in a row, each within a minute of its start, go back to the previous
  slot in the same way.
- **Refused versions** are not tried again until `pooltime fleet update` is run or the target is
  another version.
- Going back also puts the `pooltime` command back on that version, so hooks and agent match.
- A reboot during a trial starts the version on trial again, with a fresh 3 minutes.

### Moving a service to the launcher

Done by the agent once, after it has run a version that has the launcher and the server has heard
from it. A helper outside the service's own process group keeps the old definition, boots the
service out, writes the new one and bootstraps it. With no report within 3 minutes it puts the old
definition back. A headless launchd daemon needs root: it stays as it is, and `agent doctor` prints
the command. Until moved, an agent updates in place as before.

### Homebrew

- Each release ships a macOS bottle, `cellar: :any_skip_relocation`, and the tap's formula names it.
  The formula keeps its `install` for Linux and older macOS (the hang is a launchd lookup).
- The agent runs `brew fetch` first, then `brew upgrade` with cleanup off, limited to 5 minutes.
- At the limit it ends the whole process tree, collected before the first signal: `TERM`, then `KILL`.
- After any failure: if the command is gone or doesn't run, it is linked to the newest version in
  the Cellar that runs. The links are written directly, since `brew` may be what is stuck.
- The agent looks every minute whether the command is there, and links it back when it is not,
  ending an install of pooltime that has been stuck for 5 minutes. Stopped in the middle of an
  upgrade, it links its own version back before it exits. (A machine that loses power in those
  seconds is covered by the launcher, part 3.)
- One older keg stays to go back to, and is removed at the next upgrade.

### One machine first

- The server names the new version to one machine at a time. The others are told the version they
  already run, which older agents understand too, plus why they wait.
- Order: remote machines before local ones, then the fewest running turns. A machine that is
  offline, can't update or has auto-update off is passed over. One that waits for its turns lets the next go first.
- The next goes when the last is online on the new version and its trial has passed.
- A machine that doesn't begin, or that Homebrew doesn't offer the version to yet, is passed over
  and tried again later. A laptop that is closed before it began goes when it is back.
- The first failure, or a machine not back within 10 minutes of its restart, stops the rollout. It
  goes on with another target version, or when `pooltime fleet update` is run.
- The state is kept in the fleet dir, so a restart of the server continues it.

### Restarting an agent by hand

`pooltime agent restart` boots the service out and bootstraps it on macOS, from a helper outside
the service so that it also works over `pooltime ssh`. The fleet server's restart uses the same
steps instead of `kickstart -k`. `agent doctor` names a job launchd refuses (`EX_CONFIG` or `needs
LWCR update`), a missing command and a stuck upgrade, each with the command that fixes it.

### Telling the owner

The view, the app, `fleet update` and `agent doctor` say "update failed, still on 1.68.0" or
"offline since its update to 1.69.0", with what to do. One push per machine and version, under the
quiet rules. The owner sees pictures before these screens are built.

## Order of work

Each part is its own pull request, with a fresh review; the owner is asked before each merge.

1. Homebrew safety, the bottle, `agent restart` and doctor. Useful alone, and protects the next update.
2. One machine first, in the server.
3. The launcher and slots, proved with a made-up agent before any real service moves.
4. The words, and the push.

## Testing

Temporary homes, made-up kegs and made-up launchd labels only. The launcher's decisions are a pure
state machine tested over every event. End-to-end tests run real child processes: a new version
that exits at once, hangs before `ready`, never reports, or crashes later; a server that is down
during the trial; a killed launcher. The bottle is poured in a separate Homebrew.

## Open risk

macOS may ask for local network access for a new binary path, and nobody is at a remote machine to
answer. Part 3 checks this first, on one remote machine with a made-up agent.
