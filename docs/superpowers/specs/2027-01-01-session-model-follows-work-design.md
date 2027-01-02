# A session's model and effort follow its work

**Why.** Sessions run on a larger model and effort than their work needs. Assistants can change both (`fleet_tune`) but
see neither what their sessions run on nor when a change pays.

**What it costs.** API prices per million tokens (Opus 5.6 / Sonnet 5.6 / Haiku 5.5 over 100k tokens): cached read
$0.20 / $0.10 / $0.05, one-hour cache write $8 / $4 / $1, output $20 / $10 / $2.50. Claude Code wrote all its cache for an hour in the 451 local transcripts measured. In them:

- A new **effort** kept the cache (8 of 8 changes). A new **model** lost it (8 of 9): it reads the conversation anew.
- After its last "create/ready the pull request", a session that never paused for an hour had 279k tokens of conversation
  and made 16 more requests (medians; a quarter made over 34). Worked out from those medians, that end costs:

| The end of the work, at 279k tokens | Cost |
|---|---|
| Stays on Opus | $1.40 |
| Lower effort | at best $0.17 less: that is all its output |
| Sonnet, cache still warm | $1.79: pays only after some 26 requests |
| Haiku, cache still warm | about $0.60: pays after some 4, where Haiku is up to it |
| A new Sonnet session with a short hand-over | about $0.50 (a new one starts at 32k tokens) |
| Asleep over an hour, next message: the first read alone | $2.23 on Opus, $1.12 on Sonnet |
| Up from Sonnet to Opus, warm | $2.23 once |

So waiting for checks is no reason for Sonnet in the same session. An hour's sleep is.

**Signs pooltime has.**

- Down: its pull request's checks (running, green, red), merged, its turn ended, how long it slept, its request closed.
- Up: checks red again. Not known: whether for the same reason, what a review said, "can't find the cause". The assistant
  reads those in the session's reports, so they stay its judgement.

**Who decides.** pooltime shows facts, the assistant tunes. pooltime changes nothing itself: it can't tell a small rest
from a hard one. No notice for "down" either: waking an assistant that slept an hour (100k tokens: $0.80 on Opus) can
cost more than the change saves. It reads the facts when it looks at its list anyway.

**Leave alone.** A hint only for a session tagged automated that the user neither untagged, typed in, nor picked a model
or effort for. Their pick, in the session or a view, is the "leave this one alone": the list says so for as long as it
stands, not only for the 10 minutes that `fleet_tune` refuses. The view shows model and effort as today.

**No flapping.** Hints are worked out when the list is shown, never sent. One that was tuned gets no further hint down.
A last answer not from a Claude model (Codex): the facts, no hint, as neither its prices nor its cache are known here.

**First step.**

1. Agents report when the user last picked a model or effort (`model_info.picked`); older agents leave it out.
2. `list_show` says behind each session on an open request what it runs on and how long its conversation is:
   `Fix login (opus-5-6, medium, 279k tokens)`, and `your user's pick: leave it`.
3. A hint there, for the three sessions at most where it saves most: *slept over an hour: a smaller model costs nothing
   extra now*; or, its turn ended and its checks running or green: *little left? Hand it to a small new session or lower
   its effort*. Only on Opus or Fable, from 100k tokens.
4. `fleet_tune`'s answer says after how many more requests another model pays.

**Later, if the first step proves useful** ([#920](https://github.com/chrisjenx/pooltime/issues/920))**.** Up: one line of news, once per pull request, when its checks went red a third
time (the server has to count). Who changed a session's model, shown in the view.

**Other ways.** *pooltime tunes plain cases itself*: the plain case (waits for checks) is the one where a smaller model
costs more. *Notices for each sign*: wakes assistants for cents, and repeats what the list can show.
