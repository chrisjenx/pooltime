# CLAUDE.md

pooltime pools Claude Max and ChatGPT/Codex accounts behind one local Anthropic-compatible endpoint for Claude Code,
and runs the fleet that serves Claude Code sessions across machines.

**Read [AGENTS.md](AGENTS.md) first**: build, gates, leak check, architecture map, invariants, releasing, docs.
Feature docs live in `docs/*.md` (`docs/fleet.md` for the fleet, `docs/secrets.md` for keys).

## Rules
- Repo `github.com/chrisjenx/pooltime` (public). Work status lives in its issues and PRs.
- Never print, log, or commit tokens/credentials, account names, emails or token fingerprints (use placeholders such
  as `acct-a`, `user@example.com`). This repository, its issues and its PRs are public: never put private
  details of its owner's machines, hosts, other projects or personal setup in files, commit messages, issues or PRs.
- Never modify the developer's real Claude Code profiles (`~/.claude`, `~/.claude.json`, `~/.claude-*`) while
  developing or testing, and ask before changing a live one for any other reason.
- Gates before every commit: all five in AGENTS.md, "Gates" (docs and private-information checks included), plus the
  harness run when that section asks for it. No network in tests.
- PR titles are conventional commits (`feat(app): ...`, `fix: ...`, `docs: ...`); squash-merged titles become the
  changelog. Releases are release-please PRs: never edit versions or `CHANGELOG.md` by hand (AGENTS.md, "Releasing").
