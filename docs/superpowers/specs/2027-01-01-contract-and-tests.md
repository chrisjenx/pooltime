# A message contract and better tests: the proposal

**Accepted on 1 January 2027,** as the project's assistant passed on: all four, one after the other, the faster
releases first. 1 gets a pull request of its own; the others are the issues [#949](https://github.com/chrisjenx/pooltime/issues/949) for 2, [#950](https://github.com/chrisjenx/pooltime/issues/950) for 3 and [#951](https://github.com/chrisjenx/pooltime/issues/951) for 4.

Written before any of it was built. Numbers, sources and doubts: [the evidence](2027-01-01-contract-and-tests-evidence.md).

## Recommended: keep today's messages, make deploys faster, and add two checks

**The bugs that shipped were not about the shape of messages.** By the descriptions of the 162 fixes since
15 December, none was the app and the server disagreeing about a field or its type. gRPC or FlatBuffers
would have caught none of them, and would mean rewriting every message while older apps and machines
are in use.

There is also half a contract already: the server writes example messages, and the app's tests read
them. So finish that, and test the real app and a real server together.

**Two pull requests for speed, two for checks. Each is useful by itself:**

1. **Faster releases.** One line in the build settings. In a trial on a development machine, held to as many
   cores as GitHub's Macs have, the program was built in 5 minutes instead of 16.
2. **Macs test a change only if it touches Mac code.** All the rest is still tested on Macs after the merge,
   before a release.
3. **Finish the contract.** A test fails when the server sends something the app silently ignores, when the
   app sends something the server doesn't take, or when a field that older apps read goes away.
4. **The app and a real server together, each night.** Random sequences of moves, restarts and lost connections.
   They stay out of pull requests for now, so that checks don't get longer.

## What it costs

| | Today | After (estimate) |
|---|---|---|
| A release, once it is started | 37 min; the last one 55 | about 15, perhaps 25, plus any wait for a Mac |
| Checks of a pull request that uses Macs | 17 min, of which 7 waiting for a Mac | about 9 for half of them, the others wait less |
| Added by 3 | – | seconds |
| Added by 4 | – | nothing, it runs at night |

- **1 makes the program about a quarter bigger.** It was no slower in a test, and the build needs less memory than
  today. Tried on GitHub since then: the Mac build took 16 min instead of 48 (#957).
- **2 moves some risk:** a fault that only a Mac shows can come up after the merge. Five checks failed only
  on a Mac in the 19 hours looked at; whether those were real faults is open.
- Changes to the phone app still wait for the iPhone check (11 min, now and then 27).

## What it would have caught

- **The contract: none of the 162.** It is cheap insurance, not the cure.
- **The app with a real server: perhaps 1 of the 162 as the test is now, up to 4 with pictures, assistants and screens
  added.** But it shows 5 of the 8 faults the audit found, some by random sequences, some by a test
  written for that fault. At night it finds them after the merge, not before.
- **The rest, neither:** an input nobody thought of (41), Claude Code behaving differently than assumed (36),
  looks and wording (24), and others (57, of which 18 were no faults a test could find). No single test
  closes that gap.

The contract also can't say *who decides* whether a session waits for you. That takes a habit: the
server decides, and the app only shows it.

## The alternatives

- **serialkompat** (I took "SerialCompat" for this, your own library): good at comparing the app with its older
  self, but it can't see the server's side, and the app would need an extra build for it.
- **gRPC, or its simpler relative Connect:** the strictest, but neither is finished for Android and iPhone together,
  and every message would change.

## First small step

Pull request 1 alone. It can be tried on GitHub without releasing anything, and the next release shows
what it brings.
