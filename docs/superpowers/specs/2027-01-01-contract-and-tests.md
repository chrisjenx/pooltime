# A message contract and better tests: the proposal

1 January 2027. Nothing is built yet. Numbers, sources and doubts: [the evidence](2027-01-01-contract-and-tests-evidence.md).

## Recommended: keep JSON, add two small checks, and make deploys faster first

**The bugs that shipped were not about the shape of messages.** Of the 162 fixes since 15 December, none
was the app and the server disagreeing about a field or its type. gRPC or FlatBuffers would have
caught 0 of them, and would mean rewriting every message while older apps and machines are in use.

There is also half a contract already: the server writes example messages, and the app's tests read
them. So finish that, and test the real app and a real server together.

**Four small pull requests, each useful by itself:**

1. **Faster releases.** One line in the build settings. In a trial the same program was built in 5 minutes
   instead of 16.
2. **Macs test a change only if it touches Mac code.** All the rest is still tested on Macs after the merge,
   before a release.
3. **Finish the contract.** A test fails when the server sends something the app silently ignores, when the
   app sends something the server doesn't take, or when a field that older apps read goes away.
4. **The app and a real server together.** 12 random sequences (moves, restarts, lost connections) for each
   change to the app or the fleet, and more of them each night.

## What it costs

| | Today | After (estimate) |
|---|---|---|
| A release | 37 min; the last one 55 | about 15, plus any wait for a Mac |
| A pull request's checks | 17 min, of which 7 waiting for a Mac | about 9 for more than half of them, the others wait less |
| Added by 3 | – | seconds |
| Added by 4 | – | nothing: done after about 7 min, beside checks that take 9 |

The price: the program gets about a quarter bigger and perhaps a little slower, and a fault that only
a Mac shows can come up after the merge instead of before.

## What it would have caught

- **The contract: 0 of the 162.** It is cheap insurance, not the cure.
- **The sequences: 4 of the 162, perhaps 7, and 5 of the 8 faults the audit found** in the version in use.
- **The rest, neither:** an input nobody thought of (41), Claude Code behaving differently than assumed (36),
  looks and wording (24), and others (57). No single test closes that gap.

The contract also can't say *who decides* whether a session waits for you. That takes a habit: the
server decides, and the app only shows it.

## The alternatives

- **serialkompat** (I took "SerialCompat" for this, your own library): good at comparing the app with its older
  self, but it can't see the server's side, and the app's code would first need a plain JVM build.
- **Protobuf with gRPC or Connect:** the strictest, but for Android and iPhone together gRPC is still a preview,
  and every message would change.

## First small step

Pull request 1 alone. It can be tried on GitHub without releasing anything, and the next release shows
what it brings.
