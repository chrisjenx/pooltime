# Assistant sessions: the experiment

Throwaway. See `docs/superpowers/plans/2026-12-27-assistant-sessions-experiment.md`. This branch is never merged.

- `assistant start FOLDER --title shop --backup other-mini` starts one; `replace`, `stop`, `status`.
- The machines come from the fleet (`lib/fleet.py`, with `pooltime ssh config`, before each look, once a minute). Nothing to
  do when one joins, is renamed (this one too) or leaves: a machine is known by its host key, and dropped once the fleet hasn't listed it for a day.
  `machines.json` has them, `settings.json` only their names. `--machines a,b` keeps to those: for a test.
- The safety copy follows a rename, and goes to another machine after 5 hours without one. `copy.json` and `assistant status` say where it lies;
  `backup_on` in `settings.json` is only where it began. Without this machine: look for `~/pooltime-sessions/assistants-copy` on the others.
- They start again by themselves. launchd runs `assistant keep` once a minute (`dev.pooltime.assistants-keep`; `start` puts it there, `stop` of the
  last one takes it away, `keep on` and `keep off` do it by hand). A session that is gone, stopped or removed is started again with its
  conversation. So end one with `assistant stop`, or it comes back. A newer `agents/assistant.md`, `hooks.json` or `plugin.json` gets there by
  itself at a quiet moment: no turn, no dialog, nothing typed, the owner away for 10 minutes. After three starts that didn't help, the owner is
  told, by the other assistant or by a session of its own. `assistant status` says how each is; `keep.log` in its folder says what was done.
- After any start the session's own part (`listen` in `hooks/register.tsx`) has it wait for news again.
- To test: `ASSISTANTS_DIR=/some/folder assistant start …` keeps to that folder and to a launchd entry of its own.
- `plugin/`: the role, the hooks, the pane, and the assistant's two tools, `asks` (the list) and `sessions` (the other sessions).
- `mender` in `settings.json` names the session that gets faults of these tools from another project (`start --mender NAME`, `sessions mender`). Rename that session: change it there.
- The data is in `~/pooltime-sessions/assistants/<title>/` and never belongs in this repository.
- Tests: `python3 -m unittest discover tests`
- Requests are followed up (`lib/steps.py`): each open one has a session on it, an open question to the owner, or a next step (`next` in `list.json`, set with
  `asks set R next="…" look=3d after=R12,#12,release`). What is due, has none, or stands at the owner's stage with no question comes up in `sessions next`: all in one, at
  most every half hour, and again after four hours until it is dealt with. GitHub is asked every ten minutes, only for what is waited for. Not between 22 and 8, on this
  machine's clock (`night` in `settings.json`, `[22, 8]`; `[]` is none), but for a time of the clock the assistant gave.
- Open pull requests that stand still for a day with no session on them come up in `sessions next`, and again after four days (`lib/prs.py`). GitHub is asked once an hour,
  with one call per project. `prs.json` has when, what was told, and what the assistant left on purpose (`sessions leave-pr N "why"`, until it moves).
- The page of a question (`lib/look.py`) has the question first, with its pictures, then only what belongs to it: at most one message of its session, whole. All it said since the owner's last word
  (typed, or an answer in a dialog) comes from its conversation (`before_asking` in `lib/remote_read.py`) and is kept in `about_it.said`; more than 40,000 characters: the oldest messages are only counted.
  `lib/belongs.py` chooses: long or laid out, and about the same things as the question by its words; the last one, or one that itself asks the owner; one that ended its turn without a question is a report
  and doesn't count. None is an answer too. The other notes are behind one
  folded line at the end of a page that is there anyway. The pane, the phone's list and `board.json` go by the same choice (`belonging` in `lib/store.py`).
- Since Opus 5.5 the text right before a tool or a dialog mostly comes back from the API as a summary in a `thinking` block (`thinkingDisplay: "updates"`); the text and its links are written nowhere.
  `said_since` takes the summary (`short`; `led`: written together with the dialog), the page says that it is one, and news sends the assistant to `sessions pictures NAME`, which has what the session
  linked or drew by name first and what it downloaded in heaps last (`listed` in `lib/remote_read.py`). Links in the question itself are kept and come along.
- What the assistant adds with `asks show-with` is apart in `gave`: links add up, pictures replace those given before, `--says` names the message that belongs (or `none`), `--context` is its own two sentences.
  A page is made again whenever one of these changes. After a change to the choice or the layout, raise `MADE` in `lib/look.py`: the questions that wait get new pages.
