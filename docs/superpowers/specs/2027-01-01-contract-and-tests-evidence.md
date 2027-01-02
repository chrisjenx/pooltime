# A message contract and better tests: the evidence

Belongs to [the proposal](2027-01-01-contract-and-tests.md). 1 January 2027, `main` at 7fd6f159.
Each part says whether it was **measured**, **read** (in code or docs) or **guessed**.

## 1. The contract today

### Who writes which types (read, and counted by a script)

| Side | How it has its types |
|---|---|
| Server, agent, terminal view (Rust) | The same ones, `src/fleet/proto.rs` and neighbours. They can differ only between versions |
| Phone app (Kotlin, Android and iPhone) | By hand, `apps/mobile/core/.../proto/`. 48 types; 38 have the name of a Rust one |
| An assistant's list | No type for the answer on either side: the routes build JSON by hand (112 `json!` in `routes/lists.rs`, its tests included), the app picks fields out by name (`OwnerList.kt`, `SetUp.kt`) |
| Browser page of a question, dashboard | JavaScript without types. Each is served by the same program it talks to, so the two are always of one version |

### What holds them together already (read)

`tests/it/mobile_fixtures.rs` builds example messages from the real Rust types and fails when the files
in `apps/mobile/core/src/commonTest/fixtures/` are out of date. The app's tests read those files. It is a
contract by example, and a change to it runs the app's checks. What it leaves open:

- **The app reads leniently**: unknown fields are ignored and missing ones get a default
  (`FleetJson`, `Proto.kt`). That is right in use. In a test it hides a misspelt or forgotten field.
- **At least 18 of about 210 fields** that the app reads are in no example, such as
  `Snapshot.server_capabilities`, `TranscriptPage.more` and `Moving.step` (measured by field name, so
  the true number may be higher).
- **Nothing in the other direction.** No example covers what the app sends.
- **No example of an older version** is read by the newer side, or the other way round.

### Unknown and missing things (read)

| Case | What happens |
|---|---|
| Unknown field, server to app | Ignored |
| Unknown field, app to server | Mostly ignored. The routes for lists, assistants and their set-up, prompts and closing a question refuse the whole request (`deny_unknown_fields`), so a newer app that adds a field there is refused by an older server |
| Missing field | Mostly a default, on both sides. An error where a request needs it, and for the app in the answer to joining |
| Unknown value of a kind | `Unknown` where the type has one (`serde(other)`, and hand-written readers in the app). Else the app takes the field's default. Four Rust kinds (`StartOn`, `NewsOutcome`, `SyncOutcome`, `PromptType`) have none: by serde's rules such a message fails, unless the field is read in its own way (not run) |
| Unknown command to an older agent | It answers that it doesn't support it |
| Abilities | Machines and server list capabilities, and the newer side asks before it uses one |

### Do they differ now? (measured)

- Of the types with the same name, the app reads **no field that Rust doesn't have**.
- A trial read the example list strictly with the app's own code. It names 6 fields the app drops, one
  of them put there on purpose as "from a newer agent". The test took 23 s on a development machine, build included,
  and has to keep a short list of what is dropped knowingly.
- **Across 108 releases (1.6.0 to 1.95.0) no example lost a field or changed a type.** In `proto.rs` no
  field changed its type (1.5.0 on); 219 fields and kinds went, nearly all with features that were removed.

So the habit "only add" works. What is missing is something that notices when it is broken once.

### What a contract would have caught (judged)

The fixes of 15 December to 1 January (162 by title; the audit counted 161) were sorted by the one test most
likely to catch each. A fresh agent did that from the pull requests' descriptions. I had gone through them
before (title and at least the beginning of each) for messages that didn't fit, and searched the full texts.

**Shape of a message: 0, in both readings.** The nearest is #185: an agent's "couldn't connect" was
taken for a refusal. That is a question of meaning that a typed error might have helped with.
Two more (#116, #529) had to do with older versions, but not with messages.

### What a contract of shape can't catch

- Who decides. "Waits for the user" is worked out in several places from fields that are all valid.
- Order and age: an old list after a new one, a stream that stays with a replaced server.
- A message delivered twice or never.
- What Claude Code means by what it writes.

### The ways, by their current docs (read on 1 January 2027)

| Way | For | Against, in this project |
|---|---|---|
| **JSON as it is, checked** (recommended) | Nothing changes on the wire; old and new go on together; two or three tests | Types stay written by hand on both sides |
| **serialkompat** 0.5.0 | Compares the app's types with those on `main` or of every release, in both directions, and knows the JSON settings | Needs a `jvm()` target, and Android modules aren't supported directly; `core` has Android and iPhone only. Compares Kotlin with Kotlin, never with Rust. Hand-written readers (7 in the app) count as "can't be checked". Would fit what the app **stores** on the phone |
| **Protobuf + gRPC** | Field numbers, clear rules, `buf breaking` | `kotlinx.rpc` calls gRPC for Kotlin Multiplatform a preview. Every message, route and the browser page would change, with both ways at once for as long as old apps live |
| **Protobuf + Connect** | Speaks plain HTTP; there is a Rust server that fits axum | `connect-kotlin` is in beta, and its README names only Android and JVM |
| **Protobuf as the schema over today's HTTP** | One source for the types. Square's Wire makes Kotlin for iPhone too | Protobuf's own JSON is not today's: large numbers become strings, names become camelCase by default, and its docs say it evolves less safely than the binary form |
| **FlatBuffers** | Fast reading without parsing | Its Kotlin page still says "Kotlin Native … not supported". A generator and runtime for Kotlin Multiplatform are in its repository; no stable release was found. Speed is not the problem here |
| **Types made from Rust** (typeshare) | One source, no second set by hand | Stops at `serde(flatten)`, and needs tag and content on enums. The list, a session and every command use what it can't do |
| **JSON Schema from Rust** (schemars), then OpenAPI to Kotlin | schemars follows serde, `flatten` included | The Kotlin generator's support for unknown enum values and tagged kinds is recent or optional. About 140 derives in `proto.rs` alone to extend, and the app's types replaced |

**"SerialCompat":** no library has just that name. `serialkompat` is a check of compatibility for
kotlinx.serialization by this repository's maintainer, and fits the sentence. Taken as that.
If its own format of a schema were written by Rust too, its command line could compare server and app.
That is an idea, not tried.

### What "finish the contract" means

1. Every example is read strictly; what the app drops knowingly is on a list in the test.
2. Every field the app reads is in an example.
3. The app's tests write down what it sends, and a Rust test gives that to the real routes.
4. The examples of the last release may only gain. A script compares them; it needs no build.

## 2. The tests

### What takes how long (measured)

From GitHub's records of 31 December and 1 January: 59 green runs of pull requests (first attempts), 15
green runs on `main`, 39 of the app's checks, 7 published releases. Minutes, median and slowest tenth.

| Pull request | Waits | Runs |
|---|---|---|
| Linux build | 0.1 / 0.4 | 3.7–4.1 / 4.5 |
| Linux tests, each of 4 parts | 0.1 / 0.3 | 4.1–4.3 / 4.8 |
| Lint, clippy for macOS | 0.1 / 0.5 | 1.9 / 2.2 |
| Service on Linux | 0.1 / 0.8 | 3.1 / 3.9 |
| macOS build (on Linux) | 0.1 / 0.4 | 3.7 / 4.5 |
| **macOS tests, each of 2 parts** | **5–6 / 17–19** | 4.8–5.0 / 5.4 |
| App: Android | 0.1 / 0.3 | 9.1 / 10.8 (core tests 1.3, screens 4.0, packages 3.1) |
| App: iPhone | 2.4 / 15.7 | 7.1 / 12.3 |

| From push to green | Median | Slowest tenth |
|---|---|---|
| All but macOS | 8.8 | 9.7 |
| With macOS | 16.8 | 29.1 |
| With macOS, had none waited | 9.4 | 10.9 |
| `main` after a merge | 19.9 | 40.8 |

**A release**, once it is started: published after 37 min (31 to 50, seven releases). The Mac build takes 24 to 37 of
them (median 35), and two of the seven waited 6 and 12 min for a Mac first. The same build takes 17 on Linux, the app
5, signing and publishing about 1. Nothing but the Mac build matters. Release 1.95.0, after those seven, took 55 min:
16 waiting for a Mac, 38 building, 1 publishing. Before a release starts, the Mac checks on `main` have to be green.

**The Macs:** five at a time for the account. In 19.4 hours they worked 3,336 minutes, and all five were
busy for 6.3 hours. 1,614 minutes (48 %) were tests of pull requests, 390 the extra build on `main`, 270
the iPhone checks of pull requests, 193 releases.

### How to pay (measured, then replayed)

The same 19 hours were played again with other rules. The replay waits less than reality with five Macs
and more with four, so read it as a range.

| Rule | Mac minutes | Slowest tenth waits, 5 Macs / 4 Macs |
|---|---|---|
| As it is | 3,336 | 9.5 / 51.6 |
| Only pull requests that are ready | 2,903 | 8.9 / 25.3 |
| **Only changes that touch Mac code** | 2,575 | 4.2 / 9.8 |
| Both | 2,354 | 5.5 / 10.6 |

"Ready only" looks better than it is: two thirds of the minutes go to drafts, but 62 of them became ready in
that time and would then have run. "Both" gains nothing over the third rule.

- Of 138 changes merged since 29 December, 117 needed Macs by today's rule and 60 touched a file with code for macOS
  (53 of 769 files; found by words such as `target_os = "macos"` and `launchctl`). The replay picks
  that share at random.
- **The risk.** In the 19 hours of the records 37 runs of pull requests failed, 5 of them only on a Mac: three in tests of the
  terminal view, one in a test of stopping the service, and one because a test was too slow. Whether those were real faults
  or tests that depend on speed was not looked into. Where such a change touches no Mac code, it would have come up on `main` instead.
- `main` runs every test on Macs, and a release already has to wait for that.
- The same rule can hold for the iPhone checks (only for iPhone code). It isn't in the replay. Until then a change to the app still waits for the iPhone job:
  its checks take 11 min at the median and 27 for the slowest tenth.

### Where a release can lose time (measured on a development machine)

`Cargo.toml` has the release built with `codegen-units = 1`: the compiler works on pooltime's own code
with one core, however many there are. The same code, built twice from nothing, both limited to 3 jobs
as GitHub's Macs have 3 cores:

| | Today (1) | 16, the compiler's usual value |
|---|---|---|
| Whole build | 980 s | 314 s |
| Of it pooltime's own code | 902 s | 238 s |
| Size of the program | 49.5 MB | 61.7 MB |

- **Estimate:** at the same rate the Mac build goes from 24–38 min to 8–12, and the Linux ones from 17 to 6;
  with the smaller gain of the second trial (below) to 16–25 and 11. A release would then take about 15 min, or up to 25, plus what it waits for a Mac.
- **Memory and speed**, measured later the same day at c381e185, one build each, all three at once on a busy machine:

  | Parts | Build | Most memory one compiler step takes | Size | Added delay per request, median | Memory with 50 open answers |
  |---|---|---|---|---|---|
  | 1 (today) | 1104 s | 9.3 GB | 49.9 MB | 0.23–0.44 ms (4 runs) | 31–33 MB |
  | 4 | 744 s | 8.7 GB | 56.1 MB | not run | not run |
  | 16 | 723 s | 6.7 GB | 61.9 MB | 0.22–0.33 ms (4 runs) | 35–36 MB |

  Here 16 parts saved a third of the time, against two thirds in the trial above. The work was the same (about 990 s
  of processor time against 960), but on the crowded machine it got 1.4 cores of its 3. So the first trial says more about a
  machine of its own, and the gain on GitHub may still be smaller. The differences in delay are noise (`harness bench`,
  whose output wasn't kept). GitHub's Macs have 7 GB, less than today's setting wants, which may be why
  their builds take so long. That is a guess until it is tried there.
- **Tried on GitHub** (#957, one run by hand against the release of 1.96.0 an hour before, nearly the same code):

  | Build step | 1 part | 16 parts | Download, MB |
  |---|---|---|---|
  | Mac | 47:46 | 15:35 | 22.3 → 25.3 |
  | Linux arm64 | 17:06 | 7:16 | 22.9 → 25.9 |
  | Linux x86_64 | 13:02 | 7:46 | 25.1 → 28.1 |

  So a release takes about 18 min once it has its Mac. With 1 part the Mac build's time varied from 24 to 48 min, so
  one run doesn't say how steady the new one is.
- **How to try it without releasing:** the Release workflow started by hand without a tag builds everything and
  publishes nothing.
- The wait for a Mac (16 min for 1.95.0) gets shorter with the rule above.
- Building the Mac program on Linux, as the tests are, would end that wait. It is the larger change: the project
  builds releases with Apple's tools on purpose, and a Mac is still needed to try the program.
- Cancelled release runs on `main` (16 of 86) cost no time by themselves. Only one may wait while a release builds,
  and the newest one does the work of all. But the next release's pull request stands still that long.

### Which test would have caught what (judged)

| Kind of test | Of 162 | |
|---|---|---|
| An ordinary test with an input nobody thought of | 41 | No new machinery helps |
| Real Claude Code, or files recorded from it | 36 | Partly there (`claude-compat.yml`). Recorded files stop a fault coming back, not the first time |
| Screens: layout, wording, keys | 24 | |
| Server and agent together through restarts and moves | 20 | Mostly needs the real agent |
| Not a fault a test finds (wishes, updates, flaky tests) | 18 | |
| System, network, GitHub, Homebrew | 17 | |
| **The real app and a real server together** | 4 | #148, #458, #773, #864. As the test is now perhaps only #458: it sends no pictures, and runs neither assistants nor screens |
| Old and new versions together | 2 | #116, #529 |
| Shape of a message | 0 | |

One cause each, by judgement; several pull requests held many small faults. 

Of the audit's eight faults, its tests with the real app and server show five: 5 and 6 in random sequences, 3 by
chance, 2 and 4 by a test written for that fault. Faults 1 and 7
have Rust tests of their own, 8 was only read.

### The sequences (measured on a development machine)

The audit's test from #935, with 12 seeds (1 to 10, 12, 13) of about 60 steps each, in a copy of that branch:

| | Result |
|---|---|
| 6 at once | 96 s |
| 12 at once, five runs | 65 s each; **all 60 sequences green**, so no chance failure in these |
| Work for the processor | little: it mostly waits |
| Compiling the server's test program from nothing | 90 s on a fast machine. CI has it already from its Linux build |

**Where they run.** The sequences stay out of the checks of pull requests for now, so that those don't get longer: the
proposal has them at night only. Should that change: by estimate they would be done
after about 7.5 minutes, before the 8.8 of the other checks (3.8 for the Linux build, 0.7 to set up, 1.3 to compile
the app's core, 1 to 1.6 to run). That needs the app's build and the server's test program in one workflow; today they are in two.

**What to mind:**
- The 12 seeds were chosen because they pass today, so they show none of the faults that are open now. They hold what
  works. Those that fail join when #922, #930 and the fixes of #924 and #926 are in. At night, new seeds too.
- A sequence depends on timing, so a red one may not fail again. It must print its log and open an issue.
- The sessions in it are made up. They don't show how Claude Code behaves.

### The smallest set

1. The contract's four points above: one pull request, in checks that run anyway.
2. The sequences and the audit's tests of single faults, at night: one pull request on top of #935.
3. Later, and only if wanted: one set of recorded Claude Code files that all its rules for "a question is
   open" are tried on. The audit names 7 repeated fixes around that. Runs in seconds.

The audit's steps 2 to 5 are then no programme. Its faults are fixed one by one, as is happening, and the
sequences hold them.

## Open

- Whether the five failures on Macs alone were real.
- Why the real waits are longer than the replay with five Macs.
- The sequences' time and steadiness on GitHub's machines.
- iPhone: no sequence runs there.
