# Deploy secrets, phase 1: `pooltime secrets` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `pooltime secrets setup | list | run` gives a command the keys from the owner's Bitwarden
Families "Deploy" collection on an unattended machine. Values stay out of argv, disk, logs and the
command's visible output.

**Architecture:** A new `src/secrets/` module has four parts:
- a `SecretSource` trait, with a `bw` implementation that runs Bitwarden's CLI in a private state
  folder, holding its credentials only in the environment of the `bw` child;
- Keychain storage for those credentials;
- a masker for the command's output;
- the run path.
`src/cli/secrets.rs` wires the subcommands, and `pooltime agent doctor` reports its state.

**Tech Stack:** Rust (std::process, tokio where the CLI already uses it), macOS `security`, the
`bw` CLI.

**Spec:** `docs/specs/2026-12-19-deploy-secrets.md`.

## Global Constraints

- Gates before every commit:
  - `cargo fmt --check`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo test`
  - `PATH=$HOME/.cargo/bin:$PATH bash scripts/check-docs.sh`
- No network in tests. Tests use a stub `bw` script on PATH (a temp dir) and never run the real
  `bw` or `security` against the login Keychain. Keychain access goes through a seam that tests
  replace.
- Never put a value, the `client_secret`, the master password or the account email in argv, logs,
  errors, `Debug` output or files written by pooltime. Use `plugins::secrets::Secret` (or move it
  to a shared place) for every value.
- `bw` always runs with `BITWARDENCLI_APPDATA_DIR=~/.pooltime/secrets/bw`, a folder of mode 0700
  created if missing. Credentials pass only in the child's environment: `BW_CLIENTID`,
  `BW_CLIENTSECRET`, the password variable for `--passwordenv`, and `BW_SESSION`.
- Keychain service: `pooltime-secrets`. Accounts: `bw-client-id`, `bw-client-secret`,
  `bw-password`.
- Masking replaces each value, and its standard base64 and URL-encoded forms, with
  `<redacted:NAME>`. Values shorter than 4 characters are not masked (they would mangle output);
  `run` warns about them by name.
- Mapping:
  - A Login item gives `<item name>=<login password>` when the name is a valid variable
    (`[A-Za-z_][A-Za-z0-9_]*`).
  - Each custom field (text or hidden) gives `<field name>=<value>`.
  - A name that appears twice is an error naming it.
  - An invalid name is skipped, and `list` and `run` say so by name.
- Errors: as listed in the spec's "Errors" section, word for word where it gives the text.
- macOS only. Elsewhere, `pooltime secrets` explains that it needs macOS (Keychain).
- Public repo rules: no real hostnames, emails or tokens. Use `fleet@example.com`.
- PR titles are conventional commits. Commit trailer: `Co-Authored-By: Claude Opus 5.5
  <noreply@anthropic.com>`.

## Review Focus

- A value printed split across two writes, or inside a long line: it is still masked (Task 2 test
  `a_value_split_across_writes_is_masked`).
- The command exits non-zero or is killed by a signal: `run` exits with the same code, or
  128+signal (Task 2 test `the_command_exit_code_is_passed_through`).
- `bw` prints an error containing the email or the password variable's name: the error pooltime
  shows has neither (Task 1 test `bw_errors_are_reported_without_account_or_secrets`).
- Two items map to the same variable: refused, naming it (Task 1 test
  `duplicate_names_are_refused`).
- `setup` run without a terminal: refused unless `--stdin` (Task 3 test
  `setup_without_a_terminal_needs_stdin_flag`).

---

### Task 1: The `bw` source and Keychain store

**Files:**
- Create: `src/secrets/mod.rs` (the `SecretSource` trait and the `Keys` map), `src/secrets/bw.rs`,
  `src/secrets/store.rs` (the Keychain seam)
- Modify: `src/lib.rs` (the module); move `Secret` to `src/secrets/mod.rs`, with
  `plugins::secrets` re-exporting it, if that is cleaner than importing it
- Modify: share `set_keychain` with `claude_code/mcp_oauth.rs` instead of copying it, where that
  is reasonable

**Interfaces:**
- Produces:
  - `pub struct Creds { client_id: Secret, client_secret: Secret, password: Secret }`
  - `pub trait CredStore { fn load(&self) -> Result<Option<Creds>>; fn save(&self, c: &Creds) ->
    Result<()>; }`, with `KeychainStore` the real one
  - `pub struct Keys(BTreeMap<String, Secret>)`
  - `pub trait SecretSource { fn collections(&self) -> Result<Vec<String>>; fn keys(&self,
    collection: &str) -> Result<(Keys, Vec<String> /* skipped names */)>; }`
  - `pub struct BwSource { bw: PathBuf /* "bw" resolved on PATH */, dir: PathBuf, creds: Creds }`
    implementing it:
    - login only if not logged in (`bw status`);
    - `unlock --raw --passwordenv POOLTIME_BW_PASSWORD`;
    - `sync`;
    - `list collections` or `list items --collectionid`;
    - `lock`.
- [ ] Tests (stub `bw` script that records argv and env to a file and prints canned JSON):
  - `credentials_never_reach_argv`: the recorded argv has no secret, and the env has them.
  - `items_and_custom_fields_map_to_keys`
  - `duplicate_names_are_refused`
  - `invalid_names_are_skipped_and_named`
  - `an_unknown_collection_lists_the_visible_ones`
  - `bw_errors_are_reported_without_account_or_secrets`
  - `bw_runs_in_the_private_state_folder` (0700)
  - `it_locks_after_reading`
- [ ] Implement, run the gates, commit: `feat(secrets): read deploy keys from a Bitwarden collection`.

### Task 2: The masker and `run`

**Files:**
- Create: `src/secrets/mask.rs`, `src/secrets/run.rs`

**Interfaces:**
- Produces:
  - `pub struct Masker` built from `&Keys`. Its
    `fn push(&mut self, chunk: &[u8]) -> Vec<u8>` and `fn finish(self) -> Vec<u8>` hold back
    output that could be the start of a value, until it is safe to release.
  - `pub fn run(keys: Keys, only: Option<&[String]>, cmd: &[String]) -> Result<i32>`: spawns
    `cmd` with the keys in its environment, its stdin inherited, and stdout and stderr each piped
    through their own `Masker` to the same stream; returns the exit code (128+signal when killed).
    With `only`, it passes just those names, and an unknown name is an error.
- [ ] Tests:
  - `values_and_their_base64_and_url_forms_are_masked`
  - `a_value_split_across_writes_is_masked`
  - `short_values_are_not_masked_but_named`
  - `the_command_exit_code_is_passed_through` (exit 3, and a signal)
  - `only_limits_the_keys_given`
  - `stdout_and_stderr_both_masked`
  - `nothing_is_written_to_disk`: the temp HOME is unchanged apart from the bw folder
- [ ] Implement, run the gates, commit: `feat(secrets): run a command with deploy keys, masking its output`.

### Task 3: CLI, doctor and docs

**Files:**
- Create: `src/cli/secrets.rs`
- Modify: `src/cli/mod.rs` (the `secrets` subcommand with `setup [--stdin]`, `list [collection]`,
  `run <collection> [--only A,B] -- <cmd…>`); `src/cli/doctor.rs` or the agent doctor (a secrets
  section)
- Create: `docs/secrets.md`, covering owner setup (the spec's three steps), the commands, what is
  never shown, the limits, revocation, and the Secrets Manager fallback
- Link it from `docs/fleet.md` and the README docs list

**Interfaces:**
- `setup` prompts with no echo for the client_id, client_secret and master password, saves them
  through `CredStore`, then calls `collections()` and prints them. `--stdin` reads three lines.
  Without a terminal and without `--stdin` it refuses.
- `list` prints collection names, or `NAME` lines for one collection, never values.
- `run` exits with the command's code.
- The doctor shows: bw installed (and its version), creds present (yes or no), unlock OK, and the
  collections. It never shows values or the account.
- [ ] Tests:
  - `setup_without_a_terminal_needs_stdin_flag`
  - `setup_stdin_saves_creds_and_lists_collections` (fake store and stub bw)
  - `list_shows_names_only`
  - `the_run_args_parse_with_double_dash`
  - a doctor test with a stub bw and a fake store
- [ ] Docs, then a live check on this machine with a stub-free run only if the owner has done the
  setup. Otherwise skip it and say so.
- [ ] Commit: `feat(secrets): pooltime secrets setup, list and run`.
