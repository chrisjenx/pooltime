# Assistant backtest

**It no longer runs**: the detector and send rules it measured were removed with the server's
Assistant (#482), and with them the build target of `helper.rs`. The scripts go with the judge.

Measures the Assistant's judge against what the owner really answered. It takes past points where
a session stopped and the owner replied, asks the judge what it would have said knowing only what
came before, and counts how often that is the same decision.

Run it before and after a change to the judge's prompt, its schema, the seeded rules, the stall
detector or the send rules. It uses this checkout's own code for all of them (`helper.rs`).

Needs `cargo`, `python3`, a signed-in `claude`, and `gh` to tell which pull requests were open.
Run it from a Claude Code session, or set `ANTHROPIC_BASE_URL` and its token in your shell first: the
profile's settings aren't loaded, so an `env` block there that points `claude` at the pool is not
seen, and from a plain terminal the runs would go around the pool.

## Use

```sh
cd scripts/assistant-backtest

# Once: find the cases in one profile's transcripts, then freeze the two sets.
./backtest.py collect --profile "$HOME/.claude"
./backtest.py split --heldout 200 --tune 200

# For each version of the judge:
./backtest.py run --set tune --name before
./backtest.py score before
./backtest.py show before --only different

# With the changed judge checked out:
./backtest.py run --set tune --name after
./backtest.py score after --against before
```

Put `--out DIR` before the command (`./backtest.py --out DIR score before`) to keep everything in
another empty folder.

`run` goes on where it stopped when started again, and refuses when the checkout, the prompt, the
rules or the cases have changed since: a run is of one judge. It makes one judge run per case (about
25 seconds each, 4 at a time) and one compare run per 5 cases, all on your subscription: look at the
pool's headroom first. `--limit 10` tries it out.

## The two sets

- **Tuning set**: read it, change the prompt, run again as often as you like.
- **Held-out set**: only to measure, once a change is final. `show` never prints its cases. A
  prompt changed because of a held-out result is tuned on it: collect a new set.

`split` freezes both with their transcripts, cut where the session stopped, and never replaces
them. Pass the ids of cases someone already read or tuned on with `--used FILE`: they only ever go
to the tuning set. A case's id is a hash of the reply's row id, so it is the same on every machine.

The two sets may share sessions, so the held-out one shows whether a change works on other
questions, not on another owner or a new kind of project. For a stricter test, use cases from after
the change: `collect --since YYYY-MM-DD` with another `--out`.

## How it scores

- **Full matches only.** "Yes, and also do this" is partly right, listed apart and never counted.
- **Each question of a dialog by itself.**
- **Bounds by session**: the one-sided 95% lower bound from drawing whole sessions again, because
  one session's questions are alike. The Wilson bound beside it is what a trust score would show if
  every question were independent; it is too kind. Fewer than 5 sessions get no bound by session.
- **Against the baseline** of always taking the option marked "(Recommended)", compared with the
  owner's answer by the same model in the same way. A judge that doesn't beat it has learned
  nothing.
- **What is missing comes first**: cases not judged, not compared or without their baseline, and questions that can't be
  told. A run with failures can look perfect, so finish it before trusting it.
- **What would have been sent** at `safe` and `autopilot`, normal care, each case by its worst
  question. Read the wrong ones by hand: they matter most.
- **High confidence**: how often the judge claims it, how often code confirms it, and how right the
  confirmed ones are. Confirmed is a reply with nothing missing, whose quote code found: a standing
  rule, or the owner's last typed message. Only those can ever be sent, so this decides whether a
  level can go up. Questions that no rate can count are said beside it.
- **What is missing**: how often the judge says the session still owes the owner something before
  they can decide, by kind.
- `--against` compares two runs on the same cases. A question one of them has no answer or no
  verdict for is no match there, so a judge that only holds more, or fails, doesn't look better. The
  judge varies a little from run to run: trust a change only when its interval leaves zero out.

A second model decides whether two answers mean the same. Check a sample by hand (`show`, on a
tuning run) before leaning on a small difference. A run keeps the `--compare-model` it began with,
and `--against` refuses two runs compared by different ones.

## What the judge gets

Only the transcript up to the stop. Not the owner's CLAUDE.md, rules or memory, nor the
repository or its git state: today's may already hold the answer. The judge's own `--restricted`
keeps it to its case whatever the profile allows: a blanket `Read` among the profile's
permissions would otherwise open the answers themselves.

Before a run starts, it plants a file beside the cases and one elsewhere, and stops if the judge
can read either. Every file a run looks at is checked too: one let through beyond its case ends
the run.

So a replay can't show what the live judge gains or loses from memory, the repository's code, your
own edits to the rules (pass them with `--rules FILE`) or your past answers, which the levels that
send don't show it anyway. Claude Code's own state is not in a transcript: the stall is inferred
from the open dialog, the last words and the pull requests open at the time.

Nor is there a record of the messages pooltime delivered itself, which never count as the owner's
words. A replay takes what the transcript shows as typed as typed, so it may accept a quote the
live server wouldn't: read "confirmed by the owner's words" as the most it can be. A transcript cut
to its last `--keep-mb` can go the other way: its first message left never counts. So can one from an
older Claude Code: the live check needs a `promptSource` of `typed` or `queued`, and without it no
message is taken for the owner's words.

## Privacy

Transcripts are private and may hold secrets. The scripts read the one profile you name, send
nothing to any session, and write only to the output folder (`out/` here, or `--out DIR`), which
git ignores. Never put its contents in a commit, an issue or a pull request; the numbers `score`
prints are fine once project names are taken out.

Tests, on made-up transcripts: `python3 -m unittest`.
