# Assistant sessions: the experiment

Throwaway. See `docs/superpowers/plans/2026-12-27-assistant-sessions-experiment.md`. This branch is never merged.

- `assistant start FOLDER --title shop --machines other-mini,laptop --backup other-mini` starts one; `replace`, `stop`, `status`.
- `plugin/`: the role, the hooks, the pane, and the assistant's two tools, `asks` (the list) and `sessions` (the other sessions).
- The data is in `~/pooltime-sessions/assistants/<title>/` and never belongs in this repository.
- Tests: `python3 -m unittest discover tests`
