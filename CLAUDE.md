# CLAUDE.md

pooltime pools Claude Max and ChatGPT/Codex accounts behind one local Anthropic-compatible endpoint for Claude Code,
and runs the fleet that serves Claude Code sessions across machines.

**Read [AGENTS.md](AGENTS.md) first**: build, gates, leak check, architecture map, invariants, releasing, docs.
Feature docs live in `docs/*.md` (`docs/fleet.md` for the fleet, `docs/secrets.md` for keys).

## Rules
- Repo `github.com/chrisjenx/pooltime` (public). Work status lives in its issues and PRs.
- Never print, log, or commit tokens/credentials, account names, emails or token fingerprints (use placeholders such
  as `acct-a`, `user@example.com`). Never modify the `~/.claude-work` profile while developing or testing (the fleet
  agent may serve it at runtime when its owner configures it). Ask before changing the live `~/.claude` /
  `~/.claude-personal` profiles.
- Gates before every commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` (no
  network in tests).
- PR titles are conventional commits (`feat(app): ...`, `fix: ...`, `docs: ...`); squash-merged titles become the
  changelog. Releases are release-please PRs: never edit versions or `CHANGELOG.md` by hand (AGENTS.md, "Releasing").
