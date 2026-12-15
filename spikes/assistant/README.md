# Assistant spike (throwaway)

Trying out the always-on assistant before designing it properly. Not for merge.

`watcher.py` reads `pooltime view --json` every few minutes. It picks background sessions that are stuck: blocked on a
question or a permission prompt, or finished on an offer or with loose ends. For each one it asks a read-only
`claude -p` judge what the owner would say. The judge works from a standing-rules file, memory and past history.

- Dry run (the default): writes decisions to `$POOLTIME_ASSISTANT_HOME/decisions.md` (default
  `~/.pooltime-assistant-spike`).
- `--act`: sends high-confidence replies through the hidden `pooltime view reply <session>` (text on stdin). It uses
  the binary built from this branch, at `$POOLTIME_SPIKE_BIN`.
- `POOLTIME_ASSISTANT_WATCH_ONLY=dir1:dir2`: sessions under these folders are only ever logged, never replied to.

Rules, logs and the seen-set are private and live outside the repo.
