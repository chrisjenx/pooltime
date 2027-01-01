# Retention

pooltime keeps logs, the request journal and usage history on disk and prunes them by itself. Unless the table says otherwise, the
limits are `[retention]` keys in `config.toml` (see [Configuration](configuration.md#retention)).

| What | Default | How it is pruned |
|---|---|---|
| Log files (`logs/pooltime.log.<date>`, one per day) | 7 days, 50 MB | at daemon start and hourly while it runs: files older than `logs_days` go, then oldest first until the log files are under `logs_max_mb` (0 turns either limit off); the file being written (the newest date in its name) is never deleted (if it alone is over the cap, every other log file goes). The service manager's `daemon.out` / `daemon.err` are left alone |
| Request journal (requests + attempts) | 30 days, 200 MB, 100,000 requests | hourly: rows older than `journal_days`, then oldest first while the database is over `journal_max_mb` or the journal over `journal_max_requests` (0 = no row cap) |
| Account timeline (Events view) and alert records | 30 days | hourly, with the journal's `journal_days` |
| Directory projects (Projects view: a working directory's project name and path hash) | as long as the journal holds a request that named the directory | hourly, right after the journal |
| [Assistants' lists](fleet.md#assistants-lists), on the fleet server (none until you make one) | what is open: always; the copies of a question's pictures: as long as the question, 500 MB in all; a closed request: 90 days; a message no request came from: 30 days after it was sorted; a session's question that the assistant closed: 30 days (that you began to answer one, by its id alone: a year); a decision of the assistant's, an answered proposal or an ended rule: 90 days; a script you approved as a check: until you take it back | hourly; `[fleet.lists] keep_days` changes the 90 (for the last three at least 30). Deleting a list deletes all of it at once |
| Usage history (weekly burn) | hourly 30 days → daily 1 year → weekly 2 years | hourly: hourly rows older than `history_hourly_days` roll up into daily rows, daily rows older than `history_daily_days` into weekly, weekly rows older than `history_weekly_days` are deleted |

Claude Code's conversations of sessions that are gone are cleaned up by the fleet agent, on machines
that run one, by `[cleanup]` in its `agent.toml`: see "Old conversations" in [Fleet](fleet.md).

After pruning, the database is compacted (`VACUUM`) once more than 10% of it is free pages.

## Seeing disk use

```sh
pooltime doctor     # storage and retention lines
```

The dashboard's **Requests** view shows storage used (data dir, database, logs). `doctor` shows the
database against `journal_max_mb` and the logs against `logs_max_mb`, and warns only when the
database is above 125% of `journal_max_mb` (pruning is not keeping up).

## Example: keep less

```toml
[retention]
logs_days = 3
journal_days = 7
journal_max_mb = 50
```

Then `pooltime service restart`.

Related: [Debugging](debugging.md).
