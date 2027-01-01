//! The agent's own small model runs, for [`super::shell_waits`] and [`super::reads`]: a `claude -p` without tools in the
//! session's own Claude profile, started in a work folder named `pooltime-assistant` so the pool's
//! usage by project shows them under that name.
//!
//! Nothing here logs or returns session text in an error: a failed run says what failed, not
//! what the session said.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::fleet::claude::{ClaudeCli, CLI_TIMEOUT};

/// Name of the work folder (last path component), which the pool reports as the project.
pub const WORK_DIR_NAME: &str = "pooltime-assistant";

/// Tools a run is refused even if some setting would offer them, and every MCP tool (`--tools`
/// names built-in tools only).
const REFUSED_TOOLS: &str = "Bash,Edit,Write,NotebookEdit,WebFetch,WebSearch,mcp__*";

/// What a run keeps of its profile's `settings.json`, apart from `env` and the rules that refuse
/// (see [`run_settings`]): which model answers and how, how the profile signs in, and how long
/// its transcripts are kept (so a run can never clear them out sooner than the owner said).
/// Anything not named here is left out, so a setting that widens reads stays out until someone
/// adds it. Not `effortLevel`: Claude Code applies it to a `-p` run from `--settings` but not from
/// the profile's own file, so keeping it would change the effort of every run.
const KEPT_SETTINGS: &[&str] = &[
    "model",
    "modelSettings",
    "modelOverrides",
    "availableModels",
    "enforceAvailableModels",
    "fallbackModel",
    "maxEffortLevel",
    "alwaysThinkingEnabled",
    "fastMode",
    "language",
    "apiKeyHelper",
    "proxyAuthHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "forceLoginMethod",
    "forceLoginOrgUUID",
    "cleanupPeriodDays",
];

/// Those of [`KEPT_SETTINGS`] that change which model answers, or how.
const PICKS: &[&str] = &[
    "model",
    "modelSettings",
    "modelOverrides",
    "availableModels",
    "enforceAvailableModels",
    "fallbackModel",
    "maxEffortLevel",
    "alwaysThinkingEnabled",
    "fastMode",
    "language",
];

/// The tools whose permission rules name a path.
const PATH_RULE_TOOLS: &[&str] = &["Read", "Edit", "Write", "NotebookEdit", "Glob", "Grep"];

/// The settings of every run: no hook fires. [`run_claude`] puts what the profile adds in their
/// place.
const NO_HOOKS: &str = r#"{"disableAllHooks":true}"#;

/// Variables that pick the profile: a run's is picked already, whatever its settings say.
const PROFILE_VARS: &[&str] = &["CLAUDE_CONFIG_DIR", "HOME"];

/// The work folder under the agent's own state folder.
pub fn work_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(WORK_DIR_NAME)
}

/// The newest part of `said`, at most `max` bytes, oldest first.
pub(super) fn newest(said: &[String], max: usize) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0;
    let mut cut = false;
    for text in said.iter().rev() {
        let room = max.saturating_sub(used);
        if text.len() <= room {
            kept.push(text);
            used += text.len();
            continue;
        }
        cut = true;
        if room > 0 {
            let mut from = text.len() - room;
            while !text.is_char_boundary(from) {
                from += 1;
            }
            kept.push(&text[from..]);
        }
        break;
    }
    kept.reverse();
    let body = kept.join("\n\n");
    if cut {
        format!("[earlier text left out]\n{body}")
    } else {
        body
    }
}

/// A fresh fence for the session's text in one prompt: it cannot be guessed, so text inside a
/// block cannot close it.
pub fn new_fence() -> String {
    crate::util::random_hex(8)
}

/// `text` between the `label` fence lines; the fence itself is taken out of the text.
pub(super) fn fenced(label: &str, fence: &str, text: &str) -> String {
    let text = text.replace(fence, "[fence]");
    format!(
        "<<<{label} {fence}\n{}\n>>>{label} {fence}\n",
        text.trim_end()
    )
}

/// The arguments of a stateless run that reads nothing but its prompt: `-p`, no tool, no MCP
/// server, no folder, JSON out, the schema, the model, and the prompt after `--`. [`run_claude`]
/// adds what it needs of the profile's settings.
///
/// With `--restricted` Claude Code loads no user, project or local settings file, so none can allow
/// it more. A Claude Code without the flag refuses to start.
pub fn run_args(schema: &str, model: &str, prompt: &str) -> Vec<String> {
    [
        "-p",
        "--output-format",
        "json",
        "--json-schema",
        schema,
        "--tools",
        "",
        "--permission-mode",
        "default",
        "--disallowedTools",
        REFUSED_TOOLS,
        // No `--mcp-config`: no MCP server of the profile, its plugins or `~/.claude.json`
        // starts.
        "--strict-mcp-config",
        "--restricted",
        "--settings",
        NO_HOOKS,
        "--no-session-persistence",
        "--model",
        model,
        "--",
        prompt,
    ]
    .map(String::from)
    .to_vec()
}

/// The answer in `claude -p --output-format json`'s output: its `structured_output` when it has
/// one, else its `result` text read as JSON.
pub fn parse_output<T: DeserializeOwned>(stdout: &str) -> Result<T> {
    let out: Value =
        serde_json::from_str(stdout.trim()).map_err(|_| anyhow!("claude printed no JSON"))?;
    // Some versions print every event as an array: the answer is the last `result`.
    let out = match out {
        Value::Array(items) => items
            .into_iter()
            .rev()
            .find(|i| i["type"] == "result")
            .ok_or_else(|| anyhow!("claude printed no result"))?,
        v => v,
    };
    if out["is_error"] == true {
        bail!("claude reported an error");
    }
    let mismatch = |_| anyhow!("the answer did not match the schema");
    if let Some(s) = out.get("structured_output").filter(|s| s.is_object()) {
        return serde_json::from_value(s.clone()).map_err(mismatch);
    }
    match out.get("result") {
        Some(Value::String(text)) => {
            let text = text.trim();
            let text = text
                .strip_prefix("```json")
                .or_else(|| text.strip_prefix("```"))
                .and_then(|t| t.strip_suffix("```"))
                .unwrap_or(text);
            serde_json::from_str(text.trim())
                .map_err(|_| anyhow!("the answer was not the JSON asked for"))
        }
        Some(v) if v.is_object() => serde_json::from_value(v.clone()).map_err(mismatch),
        _ => bail!("claude gave no answer"),
    }
}

/// What a run is given of its profile's settings, which `--restricted` keeps it from loading.
pub(super) struct RunSettings {
    /// For `--settings`.
    json: String,
    /// The settings' `env`, for the process: it may hold a key, which must not show in the
    /// arguments or be copied to a file. All but `PATH`, which is in `json`: Claude Code gives it
    /// to what it starts, while in the process it would pick which `claude` runs.
    env: Vec<(String, String)>,
}

impl RunSettings {
    /// These without [`PICKS`] and without variables that pick a model, an effort or how it thinks.
    fn without_picks(mut self) -> RunSettings {
        if let Ok(Value::Object(mut all)) = serde_json::from_str(&self.json) {
            all.retain(|k, _| !PICKS.contains(&k.as_str()));
            self.json = Value::Object(all).to_string();
        }
        let picks = |k: &str| {
            ["MODEL", "EFFORT", "THINKING"]
                .iter()
                .any(|p| k.contains(p))
        };
        self.env.retain(|(k, _)| !picks(k));
        self
    }
}

/// The [`RunSettings`] from the `settings.json` in `config_dir`: [`KEPT_SETTINGS`], `env`, and the
/// `permissions.deny` and `permissions.ask` rules (`-p` refuses what it would have to ask).
/// `permissions.allow` and `permissions.additionalDirectories` would widen what the run may read,
/// and hooks could do so or sound for it: they are left out.
///
/// No file is no settings. One that can't be read or understood is an error, as its rules would
/// be lost; the error never quotes it.
fn run_settings(config_dir: &Path) -> Result<RunSettings> {
    let config_dir = std::path::absolute(config_dir).context("finding the profile's folder")?;
    let text = match std::fs::read_to_string(config_dir.join("settings.json")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => bail!("reading the profile's settings.json: {}", e.kind()),
    };
    // Some editors start a file with a byte order mark.
    let text = match text.trim_start_matches('\u{feff}').trim() {
        "" => "{}",
        t => t,
    };
    let odd = |what: &str| anyhow!("the profile's settings.json has {what}");
    let all: serde_json::Map<String, Value> =
        serde_json::from_str(text).map_err(|_| odd("no JSON object"))?;

    let mut kept = serde_json::Map::new();
    kept.insert("disableAllHooks".into(), true.into());
    for k in KEPT_SETTINGS {
        if let Some(v) = all.get(*k) {
            kept.insert((*k).into(), v.clone());
        }
    }
    let permissions = match all.get("permissions") {
        None | Some(Value::Null) => &serde_json::Map::new(),
        Some(v) => v.as_object().ok_or_else(|| odd("odd permissions"))?,
    };
    let mut rules = serde_json::Map::new();
    let unnameable = config_dir.to_str().is_none_or(|d| d.contains(['[', '\\']))
        || config_dir
            .components()
            .any(|c| c == std::path::Component::ParentDir);
    for kind in ["deny", "ask"] {
        let Some(list) = permissions.get(kind).filter(|v| !v.is_null()) else {
            continue;
        };
        let mut spelled: Vec<Value> = Vec::new();
        for rule in list.as_array().ok_or_else(|| odd("odd permission rules"))? {
            let rule = rule.as_str().ok_or_else(|| odd("odd permission rules"))?;
            let full = rooted(rule, &config_dir);
            // Written in a rule, such a path would not read as itself: it would refuse nothing.
            if unnameable && full != rule {
                bail!(
                    "the profile's folder {} has a `..`, `[` or backslash in its path, so the \
                     `/…` permission rules in its settings.json can't be kept: use a plain path",
                    config_dir.display()
                );
            }
            spelled.push(full.into());
        }
        rules.insert(kind.into(), spelled.into());
    }
    if !rules.is_empty() {
        kept.insert("permissions".into(), rules.into());
    }

    let mut env = Vec::new();
    match all.get("env") {
        None | Some(Value::Null) => {}
        Some(v) => {
            for (k, v) in v.as_object().ok_or_else(|| odd("an odd env"))? {
                if PROFILE_VARS.contains(&k.as_str()) {
                    continue;
                }
                let v = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(_) | Value::Bool(_) => v.to_string(),
                    _ => return Err(odd("an odd env")),
                };
                if k == "PATH" {
                    kept.insert("env".into(), json!({ "PATH": v }));
                } else {
                    env.push((k.clone(), v));
                }
            }
        }
    }
    Ok(RunSettings {
        json: Value::Object(kept).to_string(),
        env,
    })
}

/// A permission rule of the settings file in `config_dir`, for `--settings`: `Read(/x)` means `x`
/// beside the file it is written in, so it is spelled out as `Read(//<config_dir>/x)`. Every other
/// spelling means the same from both.
fn rooted(rule: &str, config_dir: &Path) -> String {
    match rule.split_once('(') {
        Some((tool, path))
            if PATH_RULE_TOOLS.contains(&tool.trim())
                && path.starts_with('/')
                && !path.starts_with("//") =>
        {
            format!("{tool}(/{}{path}", config_dir.display())
        }
        _ => rule.to_owned(),
    }
}

/// What a run in `cli`'s profile is given of its settings, or why no run can work there: settings
/// that can't be used, or a command that picks a profile folder of its own.
pub(super) async fn ready(cli: &ClaudeCli, work_dir: &Path) -> Result<RunSettings> {
    std::fs::create_dir_all(work_dir).context("creating the work folder of model runs")?;
    let settings = run_settings(&cli.resolved_config_dir())?;
    if super::profiles::may_pick_folder(&cli.argv) {
        keeps_folder(cli, work_dir).await?;
    }
    Ok(settings)
}

/// Fail unless `cli`'s command runs Claude Code in the profile folder it is told to. One that sets
/// `CLAUDE_CONFIG_DIR` itself would sign in as one profile with the rules of another. Told by
/// listing the sessions of an empty folder: Claude Code writes its `.claude.json` in the folder it
/// uses.
async fn keeps_folder(cli: &ClaudeCli, work_dir: &Path) -> Result<()> {
    let empty = tempfile::tempdir_in(work_dir).context("making a folder to check with")?;
    let mut cli = cli.clone();
    cli.config_dir = Some(empty.path().to_owned());
    cli.env.insert(
        "CLAUDE_CONFIG_DIR".into(),
        empty.path().to_string_lossy().into_owned(),
    );
    let ran = cli
        .run_capture(&["agents", "--json"], Some(work_dir), CLI_TIMEOUT)
        .await
        .context("checking which folder the claude command uses")?;
    if !empty.path().join(".claude.json").exists() {
        if !ran.status.success() {
            bail!("the claude command failed ({})", ran.status);
        }
        bail!(
            "the claude command doesn't use the CLAUDE_CONFIG_DIR it is given: have the script \
             keep one that is set, or point `pooltime agent set --claude` at the claude binary"
        );
    }
    Ok(())
}

/// Run `claude -p` with `args` in `work_dir`, with what [`run_settings`] keeps of the profile's
/// settings; errors never carry the prompt.
pub(super) async fn run_claude<T: DeserializeOwned>(
    cli: &ClaudeCli,
    work_dir: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<T> {
    let settings = ready(cli, work_dir).await?;
    let mut cli = cli.clone();
    cli.env.extend(settings.env);
    let mut args = args.to_vec();
    let at = args
        .iter()
        .position(|a| a == "--settings")
        .ok_or_else(|| anyhow!("a run without settings"))?;
    args[at + 1] = settings.json;
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = cli
        .run_for(&refs, Some(work_dir), timeout)
        .await
        .map_err(|e| anyhow!(failure(&format!("{e:#}"), &args)))?;
    parse_output(&out)
}

/// [`run_claude`] without what of the profile's settings picks another model or effort ([`PICKS`]): what it
/// printed, whatever its status.
pub(super) async fn run_as_told(
    cli: &ClaudeCli,
    work_dir: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<String> {
    let settings = ready(cli, work_dir).await?.without_picks();
    let mut cli = cli.clone();
    cli.env.extend(settings.env);
    let mut args = args.to_vec();
    let at = args
        .iter()
        .position(|a| a == "--settings")
        .ok_or_else(|| anyhow!("a run without settings"))?;
    args[at + 1] = settings.json;
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let ran = cli.run_capture(&refs, Some(work_dir), timeout).await;
    Ok(ran
        .map_err(|e| anyhow!(failure(&format!("{e:#}"), &args)))?
        .stdout)
}

/// What to say of a failed run: the failure line names every argument (the prompt, so the
/// session's text) and the program's first line of stderr, and neither is passed on.
fn failure(line: &str, args: &[String]) -> String {
    let mut msg = line.to_owned();
    let mut long: Vec<&String> = args.iter().filter(|a| a.len() > 16).collect();
    long.sort_by_key(|a| std::cmp::Reverse(a.len()));
    for a in long {
        msg = msg.replace(a.as_str(), "[arg]");
    }
    match msg.find(" failed (") {
        Some(i) => {
            // Up to the parenthesis that closes it: `signal: 9 (SIGKILL)` has one of its own.
            let rest = &msg[i + " failed (".len()..];
            let mut depth = 1;
            let end = rest
                .char_indices()
                .find(|&(_, c)| {
                    match c {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .map_or(rest.len(), |(at, _)| at);
            format!("claude -p failed ({})", &rest[..end])
        }
        None => msg,
    }
}

/// Folders a session's own folder must not be, hold or sit in for a script in it to be read: the
/// home folder, and every Claude profile folder and the agent's own folder (its token and
/// config). The root holds them all.
#[derive(Clone, Debug)]
pub struct Guard {
    pub home: PathBuf,
    pub protected: Vec<PathBuf>,
}

impl Guard {
    /// The guard for a run: `home` is the user's home folder (the root, which refuses every
    /// folder holding it, when unknown), and `pooltime_home` (its accounts hold credentials)
    /// is guarded with `protected`.
    pub fn new(
        home: Option<PathBuf>,
        pooltime_home: PathBuf,
        protected: impl IntoIterator<Item = PathBuf>,
    ) -> Guard {
        Guard {
            home: home.unwrap_or_else(|| PathBuf::from("/")),
            protected: std::iter::once(pooltime_home).chain(protected).collect(),
        }
    }

    /// Whether files in `dir` may be read.
    pub fn readable(&self, dir: &Path) -> bool {
        let dir = canon(dir);
        if dir.parent().is_none() {
            return false;
        }
        let home = canon(&self.home);
        if home.starts_with(&dir) {
            return false;
        }
        !self.protected.iter().map(|p| canon(p)).any(|p| {
            // An ancestor of a guarded folder holds it; one inside it is part of it.
            p.starts_with(&dir) || dir.starts_with(&p)
        })
    }
}

/// `p` with its links and `..` resolved, as far as it exists (a folder not made yet is resolved
/// through its nearest existing parent), so two spellings of one folder compare equal.
fn canon(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) => canon(parent).join(name),
        _ => p.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run(cli: &ClaudeCli, work: &Path) -> Result<Value> {
        let args = run_args("{}", "haiku", "PRIVATE prompt text");
        run_claude(cli, work, &args, Duration::from_secs(20)).await
    }

    #[test]
    fn a_run_has_no_tools_and_no_folders() {
        let a = run_args("{}", "sonnet", "P");
        let at = a.iter().position(|x| x == "--tools").unwrap();
        assert_eq!(a[at + 1], "", "an empty list is no tools");
        let s = a.join(" ");
        for want in [
            "--permission-mode default",
            "--disallowedTools Bash,Edit,Write,NotebookEdit,WebFetch,WebSearch,mcp__*",
            "--no-session-persistence",
            "--output-format json",
            "--model sonnet",
        ] {
            assert!(s.contains(want), "missing {want}: {s}");
        }
        assert!(!s.contains("--add-dir") && !s.contains("--allowedTools"));
        no_mcp_and_restricted(&a);
        assert_eq!(&a[a.len() - 2..], ["--", "P"]);
    }

    /// No MCP server is started (`--strict-mcp-config` with no `--mcp-config`), every MCP tool
    /// is refused, and no settings file is loaded.
    fn no_mcp_and_restricted(a: &[String]) {
        let prompt_at = a.iter().position(|x| x == "--").unwrap();
        let flags = &a[..prompt_at];
        assert!(flags.iter().any(|x| x == "--strict-mcp-config"), "{a:?}");
        assert!(
            !flags.iter().any(|x| x.starts_with("--mcp-config")),
            "{a:?}"
        );
        let refused = flags.iter().position(|x| x == "--disallowedTools").unwrap();
        assert!(
            flags[refused + 1].split(',').any(|t| t == "mcp__*"),
            "{a:?}"
        );
        assert!(flags.iter().any(|x| x == "--restricted"), "{a:?}");
        let settings = flags.iter().position(|x| x == "--settings").unwrap();
        let settings: Value = serde_json::from_str(&flags[settings + 1]).unwrap();
        assert_eq!(settings["disableAllHooks"], true);
        assert!(!flags.iter().any(|x| x == "--setting-sources"), "{a:?}");
    }

    fn settings_of(file: &str) -> (Value, Vec<(String, String)>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), file).unwrap();
        let s = run_settings(dir.path()).unwrap();
        (serde_json::from_str(&s.json).unwrap(), s.env)
    }

    #[test]
    fn a_run_keeps_the_model_sign_in_and_refusals_and_nothing_that_widens() {
        let (v, env) = settings_of(
            r#"{"model":"opus","maxEffortLevel":"low","effortLevel":"high","apiKeyHelper":"print-key",
                "cleanupPeriodDays":3650,"disableAllHooks":false,
                "hooks":{"PreToolUse":[]},"enabledPlugins":{"p@m":true},"sandbox":{},
                "someNewSetting":true,
                "env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:1","ANTHROPIC_AUTH_TOKEN":"KEY",
                       "N":5,"B":true,"CLAUDE_CONFIG_DIR":"/elsewhere","HOME":"/elsewhere"},
                "permissions":{"allow":["Read"],"additionalDirectories":["/"],
                    "defaultMode":"bypassPermissions","deny":["Read(.env)"],"ask":["Read(k)"]}}"#,
        );
        assert_eq!(
            v,
            json!({"disableAllHooks": true, "model": "opus", "maxEffortLevel": "low",
                "apiKeyHelper": "print-key", "cleanupPeriodDays": 3650,
                "permissions": {"deny": ["Read(.env)"], "ask": ["Read(k)"]}})
        );
        let mut env: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        env.sort();
        assert_eq!(
            env,
            [
                "ANTHROPIC_AUTH_TOKEN=KEY",
                "ANTHROPIC_BASE_URL=http://127.0.0.1:1",
                "B=true",
                "N=5"
            ]
        );
    }

    #[test]
    fn a_rule_beside_the_settings_file_still_names_the_same_path() {
        let dir = Path::new("/p/.claude-work");
        assert_eq!(
            rooted("Read(/projects/**)", dir),
            "Read(//p/.claude-work/projects/**)"
        );
        for same in [
            "Read",
            "Read(//etc/**)",
            "Read(~/.ssh/**)",
            "Read(.env)",
            "Read(./k)",
            "Bash(/bin/rm:*)",
            "mcp__x",
        ] {
            assert_eq!(rooted(same, dir), same);
        }
    }

    #[test]
    fn no_settings_file_is_fine_and_a_broken_one_fails_without_quoting_it() {
        let dir = tempfile::tempdir().unwrap();
        let none = run_settings(dir.path()).unwrap();
        assert_eq!(none.json, r#"{"disableAllHooks":true}"#);
        assert!(none.env.is_empty());
        for bad in [
            "{SECRET",
            r#"["SECRET"]"#,
            r#"{"permissions":"SECRET"}"#,
            r#"{"permissions":{"deny":"SECRET"}}"#,
            r#"{"permissions":{"deny":["Read(.env)",{"SECRET":1}]}}"#,
            r#"{"env":["SECRET"]}"#,
            r#"{"env":{"K":["SECRET"]}}"#,
        ] {
            std::fs::write(dir.path().join("settings.json"), bad).unwrap();
            let e = run_settings(dir.path()).err().expect(bad);
            let e = format!("{e:#}");
            assert!(e.contains("settings.json") && !e.contains("SECRET"), "{e}");
        }
    }

    #[test]
    fn settings_that_cant_be_read_fail_the_run_and_a_byte_order_mark_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, "\u{feff}{\"model\":\"opus\"}").unwrap();
        let s = run_settings(dir.path()).unwrap();
        assert!(s.json.contains(r#""model":"opus""#), "{}", s.json);
        std::fs::write(&file, "\u{feff}").unwrap();
        assert!(run_settings(dir.path()).is_ok());

        std::fs::write(&file, b"{\"model\":\"\xff\"}").unwrap();
        assert!(run_settings(dir.path()).is_err(), "not UTF-8");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(run_settings(dir.path()).is_err(), "there, but unreadable");
    }

    #[test]
    fn rules_beside_the_settings_file_are_spelled_out_or_the_run_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = |name: &str, rules: &str| {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("settings.json"),
                format!(r#"{{"permissions":{rules}}}"#),
            )
            .unwrap();
            dir
        };
        let both = r#"{"deny":["Read(/projects/**)"],"ask":["Read(/k)"]}"#;
        let dir = profile("plain", both);
        let v: Value = serde_json::from_str(&run_settings(&dir).unwrap().json).unwrap();
        let at = dir.display();
        assert_eq!(
            v["permissions"],
            json!({"deny": [format!("Read(/{at}/projects/**)")], "ask": [format!("Read(/{at}/k)")]})
        );
        // A folder that would not read as itself in a rule: such a rule would match nothing.
        let elsewhere = r#"{"deny":["Read(.env)"]}"#;
        for odd in ["a[b]", "a\\b", "plain/../dots"] {
            let e = run_settings(&profile(odd, both)).err().expect(odd);
            // The folder is what is wrong, and what to change.
            let e = e.to_string();
            assert!(e.contains(odd) && e.contains("`..`"), "{e}");
            assert!(run_settings(&profile(odd, elsewhere)).is_ok(), "{odd}");
        }
    }

    /// A script at `dir`/`name` that anyone may run.
    fn script(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        crate::test_scripts::script(&path, format!("#!/bin/sh\n{text}\n"));
        path
    }

    const YES: &str = r#"{"structured_output":{"yes":true}}"#;

    /// Whatever finds `claude` (the agent, `env`, a wrapper) finds it on the agent's own `PATH`;
    /// the profile's reaches only what Claude Code itself starts, through its settings.
    #[tokio::test]
    async fn a_path_in_the_profiles_env_does_not_pick_another_claude() {
        let state = tempfile::tempdir().unwrap();
        let work = work_dir(state.path());
        for argv in [
            &["claude"][..],
            &["env", "X=1", "claude"],
            &["env", "-u", "NAME", "X=1", "claude"],
            &["my-wrapper"],
        ] {
            let ours = Fake::new(YES);
            let bin = ours.dir.path();
            for end in ["", ".body"] {
                let from = bin.join(format!("claude.sh{end}"));
                std::fs::rename(from, bin.join(format!("claude{end}"))).unwrap();
            }
            script(bin, "my-wrapper", "exec claude \"$@\"");
            let other = tempfile::tempdir().unwrap();
            script(other.path(), "claude", "exit 9");
            let mut cli = ours.cli();
            cli.argv = argv.iter().map(|w| w.to_string()).collect();
            let path = |d: &Path| format!("{}:/usr/bin:/bin", d.display());
            cli.env.insert("PATH".into(), path(bin));
            let profile = cli.resolved_config_dir();
            std::fs::create_dir_all(&profile).unwrap();
            let theirs = path(other.path());
            std::fs::write(
                profile.join("settings.json"),
                json!({"env": {"PATH": theirs, "A_KEY": "KEY-1"}}).to_string(),
            )
            .unwrap();
            run(&cli, &work)
                .await
                .unwrap_or_else(|e| panic!("{argv:?}: {e:#}"));
            assert_eq!(ours.read("path").trim(), path(bin), "{argv:?}");
            let args = ours.read("args");
            let given: Value =
                serde_json::from_str(args.lines().nth(settings_at(&args)).unwrap()).unwrap();
            assert_eq!(given["env"], json!({"PATH": theirs}), "{argv:?}");
        }
    }

    /// The line after `--settings` in a fake's recorded arguments.
    fn settings_at(args: &str) -> usize {
        args.lines().position(|l| l == "--settings").unwrap() + 1
    }

    /// A command that picks its own profile folder would sign in as one profile with another's
    /// rules: nothing runs, whatever the command is called.
    #[tokio::test]
    async fn a_command_that_picks_its_own_folder_runs_nothing() {
        let state = tempfile::tempdir().unwrap();
        let work = work_dir(state.path());
        for name in ["my-wrapper", "claude"] {
            let fake = Fake::new(YES);
            let own = tempfile::tempdir().unwrap();
            let real = fake.dir.path().join("claude.sh");
            let with = |set: &str| {
                let text = format!("{set}\nexec '{}' \"$@\"", real.display());
                let mut cli = fake.cli();
                cli.argv = vec![script(own.path(), name, &text).display().to_string()];
                cli
            };
            let own_dir = own.path().display();
            let ask = |cli: ClaudeCli| {
                let work = work.clone();
                async move { run(&cli, &work).await }
            };
            let picks = format!("export CLAUDE_CONFIG_DIR='{own_dir}'");
            // The second one also leaves something in the folder it is given.
            let touches = format!("mkdir -p \"$CLAUDE_CONFIG_DIR/logs\"\n{picks}");
            for set in [&picks, &touches] {
                let e = ask(with(set)).await.unwrap_err();
                assert!(format!("{e:#}").contains("CLAUDE_CONFIG_DIR"), "{e:#}");
                assert!(!fake.dir.path().join("args").exists(), "{name}: {set}");
            }
            // One that keeps the folder it is given is fine.
            let keeps = format!("export CLAUDE_CONFIG_DIR=\"${{CLAUDE_CONFIG_DIR:-{own_dir}}}\"");
            assert!(ask(with(&keeps)).await.unwrap()["yes"] == true, "{name}");
            assert_eq!(
                std::fs::read_dir(&work).unwrap().count(),
                0,
                "nothing is left in the work folder"
            );
        }
    }

    /// Started as the agent does: held to its folder, without the profile's blanket allow, with its
    /// `env` in the process and never in the arguments.
    #[tokio::test]
    async fn a_run_is_restricted_and_keeps_the_profiles_env_out_of_its_arguments() {
        let state = tempfile::tempdir().unwrap();
        let work = work_dir(state.path());
        let fake = Fake::new(YES);
        let cli = fake.cli();
        std::fs::create_dir_all(cli.resolved_config_dir()).unwrap();
        std::fs::write(
            cli.resolved_config_dir().join("settings.json"),
            r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:1/POOL","ANTHROPIC_AUTH_TOKEN":"KEY-1"},
                "permissions":{"allow":["Read"],"deny":["Read(.env)"]}}"#,
        )
        .unwrap();
        run(&cli, &work).await.unwrap();
        let cwd = fake.read("cwd");
        assert_eq!(Path::new(cwd.trim()), work.canonicalize().unwrap());
        assert!(cwd.trim().ends_with("/pooltime-assistant"), "{cwd}");
        assert_eq!(fake.read("env"), "http://127.0.0.1:1/POOL KEY-1\n");
        let args: Vec<String> = fake.read("args").lines().map(String::from).collect();
        no_mcp_and_restricted(&args);
        assert!(!args.iter().any(|a| a.contains("KEY-1")), "{args:?}");
        let at = args.iter().position(|a| a == "--settings").unwrap();
        let given: Value = serde_json::from_str(&args[at + 1]).unwrap();
        assert_eq!(
            given,
            json!({"disableAllHooks": true, "permissions": {"deny": ["Read(.env)"]}})
        );
        assert_eq!(args.iter().filter(|a| *a == "--settings").count(), 1);

        // Settings it can't make sense of: nothing runs.
        std::fs::remove_file(fake.dir.path().join("args")).unwrap();
        std::fs::write(cli.resolved_config_dir().join("settings.json"), "{").unwrap();
        assert!(run(&cli, &work).await.is_err());
        assert!(!fake.dir.path().join("args").exists());
    }

    #[test]
    fn a_session_folder_that_holds_too_much_is_not_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let profile = home.join(".claude-work");
        let state = home.join(".pooltime/fleet");
        let repo = home.join("git/shop-app");
        for d in [&profile, &state, &repo] {
            std::fs::create_dir_all(d).unwrap();
        }
        let guard = Guard {
            home: home.clone(),
            protected: vec![profile.clone(), state.clone()],
        };
        assert!(guard.readable(&repo));
        assert!(guard.readable(&home.join("git")));
        for bad in [
            PathBuf::from("/"),
            home.clone(),
            tmp.path().to_path_buf(),
            home.join(".pooltime"),
            state.clone(),
            profile.clone(),
            profile.join("projects"),
            state.join("pooltime-assistant"),
        ] {
            assert!(!guard.readable(&bad), "{}", bad.display());
        }
        // Spelled another way (a `..` or a symlink), it is still the same folder.
        assert!(!guard.readable(&repo.join("../..")));
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        assert!(!guard.readable(&link));
        assert!(guard.readable(&link.join("git/shop-app")));
    }

    #[test]
    fn a_failure_reports_the_status_only() {
        let args = vec![
            "-p".to_owned(),
            "--".to_owned(),
            "PRIVATE prompt text here".to_owned(),
        ];
        let line = "claude -p -- PRIVATE prompt text here failed (exit status: 3): PRIVATE stderr";
        assert_eq!(failure(line, &args), "claude -p failed (exit status: 3)");
        let killed = "claude -p -- PRIVATE prompt text here failed (signal: 9 (SIGKILL)): (x)";
        assert_eq!(
            failure(killed, &args),
            "claude -p failed (signal: 9 (SIGKILL))"
        );
        assert_eq!(failure("claude -p timed out", &args), "claude -p timed out");
    }

    /// A shape of answer, for what does not match it.
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Yes {
        yes: bool,
    }

    #[test]
    fn parse_prefers_structured_output_then_result() {
        let v = r#"{"yes":true}"#;
        let quoted = |t: &str| serde_json::to_string(t).unwrap();
        for out in [
            format!(r#"{{"structured_output":{v},"result":"{{}}"}}"#),
            format!(r#"{{"result":{}}}"#, quoted(v)),
            // Fenced JSON in `result`, and the array form with the answer as the last result.
            format!(r#"{{"result":{}}}"#, quoted(&format!("```json\n{v}\n```"))),
            format!(r#"[{{"type":"system"}},{{"type":"result","structured_output":{v}}}]"#),
        ] {
            assert_eq!(
                parse_output::<Yes>(&out).unwrap(),
                Yes { yes: true },
                "{out}"
            );
        }
    }

    #[test]
    fn parse_rejects_garbage() {
        for out in [
            "",
            "not json",
            r#"{"result":"I think you should merge"}"#,
            r#"{"is_error":true,"result":"{\"yes\":true}"}"#,
            r#"{"structured_output":{"no":true}}"#,
        ] {
            assert!(parse_output::<Yes>(out).is_err(), "{out}");
        }
    }

    #[test]
    fn the_oldest_of_what_was_said_is_left_out_first() {
        let said = ["OLDEST".to_owned(), "é".repeat(20), "NEWEST".to_owned()];
        let cut = newest(&said, 21);
        assert!(cut.starts_with("[earlier text left out]\n"), "{cut}");
        assert!(cut.ends_with("NEWEST") && !cut.contains("OLDEST"), "{cut}");
        assert_eq!(newest(&said[..1], 21), "OLDEST");
        assert_ne!(new_fence(), new_fence());
    }

    /// A fake `claude` that records its cwd and arguments and prints a canned answer.
    struct Fake {
        dir: tempfile::TempDir,
    }

    impl Fake {
        fn new(answer: &str) -> Fake {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("answer.json"), answer).unwrap();
            crate::test_scripts::script(&dir.path().join("claude.sh"), "#!/bin/sh\n\
                 [ \"$1\" = agents ] && { [ -n \"$CLAUDE_CONFIG_DIR\" ] && : > \"$CLAUDE_CONFIG_DIR/.claude.json\"; exit; }\n\
                 pwd -P > \"$FAKE_DIR/cwd\"\n\
                 for a in \"$@\"; do printf '%s\\n' \"$a\"; done > \"$FAKE_DIR/args\"\n\
                 echo \"$ANTHROPIC_BASE_URL $ANTHROPIC_AUTH_TOKEN\" > \"$FAKE_DIR/env\"\n\
                 echo \"$PATH\" > \"$FAKE_DIR/path\"\n\
                 [ -f \"$FAKE_DIR/fail\" ] && { echo \"$*\" >&2; exit 3; }\n\
                 cat \"$FAKE_DIR/answer.json\"\n");
            Fake { dir }
        }

        fn cli(&self) -> ClaudeCli {
            let mut cli = ClaudeCli::new(vec![self
                .dir
                .path()
                .join("claude.sh")
                .display()
                .to_string()]);
            cli.env
                .insert("FAKE_DIR".into(), self.dir.path().display().to_string());
            cli.config_dir = Some(self.dir.path().join("profile"));
            cli
        }

        fn read(&self, f: &str) -> String {
            std::fs::read_to_string(self.dir.path().join(f)).unwrap()
        }
    }

    #[test]
    fn the_guard_refuses_the_pooltime_home_and_the_user_home() {
        let user_home = tempfile::tempdir().unwrap();
        let pooltime = user_home.path().join(".pooltime");
        let accounts = pooltime.join("accounts");
        std::fs::create_dir_all(&accounts).unwrap();
        let repo = user_home.path().join("git").join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let guard = Guard::new(
            Some(user_home.path().to_path_buf()),
            pooltime.clone(),
            [user_home.path().join(".claude")],
        );
        assert!(!guard.readable(&accounts));
        assert!(!guard.readable(&pooltime));
        assert!(!guard.readable(user_home.path()));
        assert!(guard.readable(&repo));
    }

    #[tokio::test]
    async fn a_failure_hides_the_prompt() {
        let fake = Fake::new(YES);
        let state = tempfile::tempdir().unwrap();
        std::fs::write(fake.dir.path().join("fail"), "").unwrap();
        let e = run(&fake.cli(), &work_dir(state.path())).await.unwrap_err();
        // The fake printed the arguments on stderr: neither they nor stderr are passed on.
        assert_eq!(format!("{e:#}"), "claude -p failed (exit status: 3)");
    }
}
