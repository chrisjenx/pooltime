# Assistant sessions: the experiment

Throwaway. See `docs/superpowers/plans/2026-12-27-assistant-sessions-experiment.md`. This branch is never merged.

- `assistant start FOLDER --title shop --machines other-mini,laptop --backup other-mini` starts one; `replace`, `stop`, `status`.
- They start again by themselves. launchd runs `assistant keep` once a minute (`dev.pooltime.assistants-keep`; `start` puts it there, `stop` of the
  last one takes it away, `keep on` and `keep off` do it by hand). A session that is gone, stopped or removed is started again with its
  conversation. So end one with `assistant stop`, or it comes back. A newer `agents/assistant.md`, `hooks.json` or `plugin.json` gets there by
  itself at a quiet moment: no turn, no dialog, nothing typed, the owner away for 10 minutes. After three starts that didn't help, the owner is
  told, by the other assistant or by a session of its own. `assistant status` says how each is; `keep.log` in its folder says what was done.
- After any start the session's own part (`listen` in `hooks/register.tsx`) has it wait for news again.
- To test: `ASSISTANTS_DIR=/some/folder assistant start …` keeps to that folder and to a launchd entry of its own.
- `plugin/`: the role, the hooks, the pane, and the assistant's two tools, `asks` (the list) and `sessions` (the other sessions).
- The data is in `~/pooltime-sessions/assistants/<title>/` and never belongs in this repository.
- Tests: `python3 -m unittest discover tests`
