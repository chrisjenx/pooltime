# Load-aware placement: project weights, machine roles, live load

## Why

The owner is adding Mac minis to the fleet (2 × 18-core, 64 GB) and keeping the laptop. Today
one laptop runs ~28 sessions, 13 working, at a load average of ~185 on 16 cores. The fix is not
more disk or a queue: it is **never putting more work on a machine than its CPU and memory can
carry**, and sending each new session where it fits best.

Sessions differ a lot in cost. A mobile-app session (KMP: Gradle and Kotlin daemons, Android
emulator, iOS simulators, Xcode) is far heavier than an route-planner or pooltime session (cargo).
The laptop should take short, light sessions; long compute-heavy ones belong on the minis.

## Goals

- A new session the server places goes to the machine with the most room for **that** session:
  the project's predicted cost against the machine's live load and capacity.
- Heavy projects avoid the laptop while a mini has room; light ones may go anywhere.
- Every placement says why ("mini-a: least loaded, load 6/18, 22 GB free"), in the app, the TUI
  and the dispatch result.
- The fleet learns what projects really cost and **suggests** weight changes; the owner confirms.
- Cleanup keeps every machine's disk healthy by default (build output of merged work, Xcode and
  Gradle caches), whatever the disk size.

## Non-goals

- No queue. When every machine is busy, the session still starts on the least-bad machine, with
  a warning (the owner's choice).
- No moving running sessions between machines, no throttling a running session's builds.
- Weights are never changed automatically.
- No per-session cost attribution: Gradle, Kotlin and Xcode daemons are shared, long-lived
  processes that are not children of a session, so per-session CPU/memory can't be measured
  reliably. Machine-level load is what's measured.

## Anti-goals (a failure even if it works)

- A placement the owner can't explain from what the app shows.
- Heavy work silently landing on the laptop while a mini is idle.
- A machine choice that ignores an explicit request (`--machine`, a picked machine in the app):
  a requested machine is always honoured, with a warning if it is over capacity.

## Approaches considered

- **A. Configured weights only.** Project weights and machine capacity in config; place by
  summed weights. Predictable, but blind to a machine that is struggling right now, and the
  weights go stale.
- **B. Measured per-session cost.** Automatic, but per-session attribution is unreliable (shared
  build daemons), which is exactly what makes mobile-app heavy.
- **C. Weights to predict, live machine load to decide, suggestions to keep weights honest.**
  **Chosen by the owner.**

## Design (C)

### Weights and roles (config)

- Server config gets project weights, matched by repo name or GitHub project (the same keys
  placement already uses): `heavy` = 3, `medium` = 2, `light` = 1 (also a number). A project
  without one is `medium`. Defaults shipped empty; the owner's starting values: mobile-app heavy,
  route-planner medium, pooltime light.
- Each agent gets a **role**: `heavy` (minis, the default) or `light` (the laptop). Set with
  `pooltime agent set --role light`, reported in `MachineReport`.
- Each agent's **capacity** in weight units: `pooltime agent set --capacity N`; otherwise derived
  from hardware: `min(cores / 1.5, mem_gb / 5)` (an 18-core 64 GB mini → 12; a 16-core 128 GB
  laptop → 10, then halved for `light` role → 5; an explicit `--capacity` is never halved).
  Reported as a new `capacity` field. `max_sessions` (written as 8 in every existing
  agent.toml) is treated as unset when it is the default 8 and as an explicit capacity
  otherwise; new agents still send `max_sessions = capacity` for older servers, and an old
  agent's `max_sessions` is read as its capacity.

### Placement

For a server-placed session of project P (weight w):

1. Candidates as today: online, has the repo, can dispatch, disk not low (unless all are).
2. **Busy weight** per machine: the sum of the weights of **all** its working sessions (same
   working/blocked-not-parked rule as today's `score`), whoever started them (hand-started and
   other-profile sessions use real resources too), plus sessions placed there in the last
   provisional window that haven't reported yet, plus `w` for the new one. A session's project
   is the repo whose path holds its cwd/project dir; none matched → `medium`.
3. **Score** = busy weight / capacity + today's live terms (load per core, memory used, swap,
   disk, custom probe). Lower wins.
4. **Role rule** (the owner: heavy work on the minis, short light sessions on the laptop):
   - P `heavy` (weight ≥ 3): `light` machines are skipped while any `heavy` machine has room
     (busy weight ≤ capacity and not under pressure); with none, they compete with a +0.5
     penalty.
   - P `light` (weight ≤ 1): a `light` machine with room is **preferred** (−0.5); a mini still
     wins when the laptop is full or under pressure.
   - P `medium`: no role adjustment; least loaded wins.
5. **Pressure rule**: a machine **under memory pressure** is skipped unless every candidate is.
   Pressure is a new additive `Load.mem_pressure` the agent reports: macOS
   `kern.memorystatus_vm_pressure_level` (warn or critical = pressure), Linux PSI
   `/proc/pressure/memory` `some avg10 > 10`. Used swap alone is not pressure: macOS keeps swap
   allocated long after the pressure ends, so today's `swap_used_mb > 0 → +1` term becomes a
   small term (+0.25) and only `mem_pressure` drives skipping.
6. Ties rotate as today. If the winner's score says it is over capacity, the session still
   starts there and the result carries a warning.

A requested machine is used as is (after today's checks), with the same over-capacity warning.

### Explanations

`placement::choose` returns the chosen machine **and** a reason: the deciding numbers (busy
weight/capacity, load/cores, free memory, swap) and the rule that applied ("least loaded",
"heavy project kept off the laptop", "all busy: least bad", "requested"). The dispatch result
carries it; the app shows it on the new session ("Placed on mini-a: least loaded · load 6/18 ·
22 GB free") and in its details; the TUI shows it on the new-session line.

### Suggested weights

The server samples on each report tick, for every machine, its load per core and memory used,
and splits that among the machine's working sessions **by their current weights** (so a
project's sample is its share). Samples are kept per project in `fleet.db` (survive restarts;
last 7 days, bounded). A project's observed cost is its median share × the machine's capacity,
in weight units; the class it implies is the nearest of 1/2/3. When a project's observed cost is clearly off
its weight class (e.g. a `medium` project behaving like `heavy` over ≥ 5 placements), the server
records a suggestion. Shown in `pooltime server weights` (list current, observed, suggested) and
in the app's fleet settings, with a one-tap "Apply" that writes the config. Never applied
automatically.

### Cleanup defaults

The agent already removes merged, clean, pushed worktrees after `worktree_idle_hours` (24) and
trims configured caches over a cap. Add, on by default:

- **Build output of finished worktrees**: `target/`, `build/` dirs under a worktree whose branch
  is merged (or whose worktree is removed) are deleted at the next cleanup pass, without the
  24 h wait (the source stays until the worktree's own idle rule).
- **Built-in cache caps** (only if the dir exists): Xcode `DerivedData` (cap 40 GB, oldest
  first), Gradle `caches/` build-cache and transforms (cap 20 GB), cargo registry cache (10 GB).
  Overridable in `[cleanup] caches`.
- **Disk floor**: when free disk falls under the existing low-disk floor, run a cleanup pass now
  instead of waiting for the interval.

## Constraints

- Protocol changes are additive (`role`, `capacity`, placement `reason`); old agents and views
  keep working (an old agent is `heavy` role with `max_sessions` as capacity).
- No network in tests; placement stays a pure function of reports + config, unit-tested.
- Never touch the owner's live profiles in tests.

## Left to the builder

- Exact numbers for thresholds and penalties (start with the values above; tune with tests that
  pin the owner's scenarios: heavy goes to a mini; light may go to the laptop; all busy → least
  bad with a warning; requested honoured).
- Where in the app the reason and the weight suggestions live (follow the existing settings and
  session-detail patterns).
- How cache caps evict (oldest first by mtime is fine).
