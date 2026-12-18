//! Per-project pieces of config sync: a repo's local-scope Claude Code state in `.claude.json`,
//! repo paths in memory made portable, files of the config dir that a status line or hook runs,
//! and Claude memory folders whose project is gone (orphans) and how to adopt them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

use super::super::share::mark_home;

/// Stands for a repo's own folder in its shared memory files, so a path into the repo fits
/// wherever each machine cloned it.
pub const REPO_MARK: &str = "@@POOLTIME_REPO@@";

/// The keys of a `projects[<path>]` entry in `.claude.json` that sync.
pub const PROJECT_KEYS: [&str; 2] = ["mcpServers", "disabledMcpServers"];

/// Folders of the config dir (besides its top) whose files may sync as scripts a status line or
/// hook runs. Claude Code's own folders (`projects`, `plugins`, …) are never among them.
const SCRIPT_DIRS: &[&str] = &["scripts", "bin"];
/// Extensions a script at the top of the config dir may have.
const SCRIPT_EXTS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "py", "js", "mjs", "cjs", "ts", "rb", "pl",
];

/// Whether `rel` (a path inside the config dir, `/`-separated) can sync as a script: a file at the
/// top with a script extension, or any file under `scripts/` or `bin/`; nothing hidden.
pub fn script_rel_ok(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || p.starts_with('.') || *p == "..")
    {
        return false;
    }
    match parts.as_slice() {
        [name] => name
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && SCRIPT_EXTS.contains(&ext)),
        [dir, ..] => SCRIPT_DIRS.contains(dir),
        [] => false,
    }
}

/// The shell commands a settings file runs: its `statusLine` command and every hook command.
pub fn settings_commands(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(c) = v["statusLine"]["command"].as_str() {
        out.push(c.to_owned());
    }
    for matchers in v["hooks"].as_object().into_iter().flatten().map(|(_, m)| m) {
        for m in matchers.as_array().into_iter().flatten() {
            for h in m["hooks"].as_array().into_iter().flatten() {
                if let Some(c) = h["command"].as_str() {
                    out.push(c.to_owned());
                }
            }
        }
    }
    out
}

/// The files inside `config_dir` that `commands` name (as `~/…`, `$HOME/…`, `${HOME}/…`,
/// `$CLAUDE_CONFIG_DIR/…` or an absolute path), as paths relative to it. Only words that look
/// like paths are considered; whether each is a file is left to the caller.
pub fn referenced_files(commands: &[String], config_dir: &Path, home: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let home_s = home.to_string_lossy();
    let dir_s = config_dir.to_string_lossy();
    for cmd in commands {
        for word in
            cmd.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
        {
            let w = word.trim_matches(|c: char| matches!(c, '"' | '\'' | '`'));
            let expanded = if let Some(r) = w.strip_prefix("~/") {
                format!("{home_s}/{r}")
            } else if let Some(r) = w
                .strip_prefix("$HOME/")
                .or_else(|| w.strip_prefix("${HOME}/"))
            {
                format!("{home_s}/{r}")
            } else if let Some(r) = w
                .strip_prefix("$CLAUDE_CONFIG_DIR/")
                .or_else(|| w.strip_prefix("${CLAUDE_CONFIG_DIR}/"))
            {
                format!("{dir_s}/{r}")
            } else if w.starts_with('/') {
                w.to_owned()
            } else {
                continue;
            };
            let p = PathBuf::from(expanded);
            let Ok(rel) = p.strip_prefix(config_dir) else {
                continue;
            };
            let rel = rel.to_string_lossy().into_owned();
            if !rel.is_empty() && !rel.contains("..") {
                out.insert(rel);
            }
        }
    }
    out
}

/// Whether the text after a match (from `end`) doesn't continue the name.
fn whole_after(text: &str, end: usize) -> bool {
    text[end..]
        .chars()
        .next()
        .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')))
}

/// Whether the text before a match (up to `at`) doesn't run into it: `/x/Users/me/app` or
/// `a~/app` are not mentions of `/Users/me/app` or `~/app`.
fn whole_before(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~')))
}

/// `text` with each whole mention of `needle` (not `/a/app` inside `/a/app2` or `/x/a/app`) as
/// `with`.
fn replace_whole(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    let mut from = 0;
    while let Some(i) = text[from..].find(needle) {
        let at = from + i;
        let end = at + needle.len();
        if whole_before(text, at) && whole_after(text, end) {
            out.push_str(&text[done..at]);
            out.push_str(with);
            done = end;
        }
        from = end;
    }
    out.push_str(&text[done..]);
    out
}

/// The forms a repo folder is written in: its absolute path and, under `home`, `~/…`. Nothing
/// for a folder that can't stand for a repo (not absolute, `/`, or home itself).
fn repo_forms(root: &Path, home: &str) -> Vec<String> {
    let Some(abs) = root.to_str().map(|s| s.trim_end_matches('/').to_owned()) else {
        return Vec::new();
    };
    if !abs.starts_with('/') || abs.is_empty() || abs == home {
        return Vec::new();
    }
    let mut forms = vec![abs.clone()];
    if let Some(rel) = abs.strip_prefix(home).and_then(|r| r.strip_prefix('/')) {
        forms.push(format!("~/{rel}"));
    }
    forms
}

/// A memory file's text as the bundle holds it: the repo's own folder (absolute or `~/…`) as
/// [`REPO_MARK`], then the home directory as the home marker.
pub fn mark_repo(text: &str, root: &Path, home: &str) -> String {
    let mut t = text.to_owned();
    for form in repo_forms(root, home) {
        t = replace_whole(&t, &form, REPO_MARK);
    }
    mark_home(&t, home)
}

/// [`mark_repo`] undone for this machine's clone at `root`: written `~/…` when it is under home
/// and `tilde` (text a person or Claude reads), else as the absolute path (a command's argument).
pub fn unmark_repo(text: &str, root: &Path, home: &str, tilde: bool) -> String {
    let forms = repo_forms(root, home);
    let form = if tilde { forms.last() } else { forms.first() };
    let t = match form {
        Some(form) => text.replace(REPO_MARK, form),
        None => text.to_owned(),
    };
    t.replace(super::super::share::HOME_MARK, home)
}

/// The folder Claude Code keys a repo's `projects` entry by (local-scope MCP servers, trust):
/// [`local_scope_root`](super::super::mcp::local_scope_root), the main worktree's physical root
/// in a git checkout, the folder itself (resolved) outside git. `key` is the repo's sync key; with
/// none, `dir` counts as a repo (a configured `--repo`). A folder that is gone, or a plain-folder
/// key inside a git repo, falls back to the folder as given.
pub fn main_root(dir: &Path, key: Option<&str>) -> PathBuf {
    super::super::mcp::local_scope_root(dir, key.unwrap_or("git__"))
        .unwrap_or_else(|| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()))
}

/// The synced part of a `projects[<path>]` entry: its `mcpServers` and `disabledMcpServers`.
/// `None` (no opinion) when it has no server and disables none: Claude Code writes an empty
/// `mcpServers` into every folder it opens, so a new or moved clone must not read as "the repo
/// has no servers".
pub fn project_parts(entry: &Map<String, Value>) -> Option<(Map<String, Value>, Option<Value>)> {
    let servers = entry
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let disabled = entry
        .get("disabledMcpServers")
        .filter(|d| d.as_array().is_some_and(|a| !a.is_empty()))
        .cloned();
    if servers.is_empty() && disabled.is_none() {
        return None;
    }
    Some((servers, disabled))
}

/// The disabled list a machine keeps after taking `shared`: the shared names, then this
/// machine's own disables of servers that never leave it (`local_names`).
pub fn merge_disabled(
    shared: Option<&Value>,
    current: Option<&Value>,
    local_names: &[&str],
) -> Option<Value> {
    let mut out: Vec<Value> = shared
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for x in current.and_then(Value::as_array).into_iter().flatten() {
        if x.as_str().is_some_and(|n| local_names.contains(&n)) && !out.contains(x) {
            out.push(x.clone());
        }
    }
    (shared.is_some() || !out.is_empty()).then_some(Value::Array(out))
}

/// The bundle form of a project's state: `{"mcpServers": {…}, "disabledMcpServers": […]}`, the
/// servers sorted by name.
pub fn project_value(servers: &Map<String, Value>, disabled: Option<&Value>) -> Value {
    let mut names: Vec<&String> = servers.keys().collect();
    names.sort();
    let sorted: Map<String, Value> = names
        .into_iter()
        .map(|n| (n.clone(), servers[n].clone()))
        .collect();
    let mut out = Map::new();
    out.insert("mcpServers".into(), Value::Object(sorted));
    if let Some(d) = disabled {
        out.insert("disabledMcpServers".into(), d.clone());
    }
    Value::Object(out)
}

/// Two bundle copies of a project's state as one, at first contact: every server either has
/// (`theirs` wins a name both have), and both lists of disabled servers. `None` when either isn't
/// a bundle copy.
pub fn union_project(theirs: &[u8], mine: &[u8]) -> Option<Vec<u8>> {
    let t: Value = serde_json::from_slice(theirs).ok()?;
    let m: Value = serde_json::from_slice(mine).ok()?;
    let mut servers = m["mcpServers"].as_object().cloned().unwrap_or_default();
    for (k, v) in t["mcpServers"].as_object()? {
        servers.insert(k.clone(), v.clone());
    }
    let disabled = match (t.get("disabledMcpServers"), m.get("disabledMcpServers")) {
        (None, None) => None,
        (a, b) => {
            let mut all: Vec<Value> = Vec::new();
            for x in a.and_then(Value::as_array).into_iter().flatten() {
                if !all.contains(x) {
                    all.push(x.clone());
                }
            }
            for x in b.and_then(Value::as_array).into_iter().flatten() {
                if !all.contains(x) {
                    all.push(x.clone());
                }
            }
            Some(Value::Array(all))
        }
    };
    let v = project_value(&servers, disabled.as_ref());
    Some((serde_json::to_string_pretty(&v).ok()? + "\n").into_bytes())
}

// --- Orphaned memory ---------------------------------------------------------------------------

/// Memory folders (`projects/<slug>/memory` with at least one file) whose project folder is gone
/// on this machine (a moved or deleted repo), as (slug, file count), sorted. A slug can't be turned
/// back into a path, so where each project was comes from the profile's `.claude.json`
/// (`projects` keys with that slug) and the `cwd` its transcripts recorded; only those paths are
/// looked at. A slug with no known path isn't listed: there is no telling whether it is gone.
pub fn orphaned_memory(config_dir: &Path, claude_json: &Path) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(config_dir.join("projects")) else {
        return out;
    };
    let known = known_projects(claude_json);
    for e in rd.flatten() {
        let slug = e.file_name().to_string_lossy().into_owned();
        let files = count_files(&e.path().join("memory"));
        if files == 0 {
            continue;
        }
        if orphan(&slug, &e.path(), &known) == Some(true) {
            out.push((slug, files));
        }
    }
    out.sort();
    out
}

/// The `projects` keys of `.claude.json` (paths Claude Code has opened).
fn known_projects(claude_json: &Path) -> Vec<String> {
    crate::claude_code::read_top_key(claude_json, "projects")
        .and_then(|p| p.as_object().map(|m| m.keys().cloned().collect()))
        .unwrap_or_default()
}

/// Whether the project of `slug` (its folder `dir` under `projects`) is gone: `Some(true)` when
/// every path known for it is missing, `Some(false)` when one exists, `None` when none is known.
fn orphan(slug: &str, dir: &Path, known: &[String]) -> Option<bool> {
    let mut paths: Vec<String> = known
        .iter()
        .filter(|k| slugged(k).iter().any(|s| s == slug))
        .cloned()
        .collect();
    for cwd in transcript_cwds(dir) {
        if slugged(&cwd).iter().any(|s| s == slug) && !paths.contains(&cwd) {
            paths.push(cwd);
        }
    }
    if paths.is_empty() {
        return None;
    }
    Some(!paths.iter().any(|p| Path::new(p).is_dir()))
}

/// The `cwd` the newest few transcripts in `dir` recorded (from their first lines only).
fn transcript_cwds(dir: &Path) -> Vec<String> {
    use std::io::BufRead;
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for (_, f) in files.iter().rev().take(3) {
        let Ok(file) = std::fs::File::open(f) else {
            continue;
        };
        for line in std::io::BufReader::new(file)
            .lines()
            .take(50)
            .map_while(Result::ok)
        {
            if let Some(cwd) = serde_json::from_str::<Value>(&line)
                .ok()
                .and_then(|v| v.get("cwd")?.as_str().map(str::to_owned))
            {
                if !out.contains(&cwd) {
                    out.push(cwd);
                }
                break;
            }
        }
    }
    out
}

fn count_files(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |rd| {
        rd.flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .count()
    })
}

/// A path as Claude Code's slugs write it: every character but ASCII letters and digits as `-`
/// (the older slug only turned `/` and `.`; both forms).
fn slugged(path: &str) -> [String; 2] {
    [
        path.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect(),
        path.replace(['/', '.'], "-"),
    ]
}

/// What [`adopt_memory`] did, one line each.
pub type Adopted = Vec<String>;

/// Merge an orphaned memory folder into `repo`'s live memory: files the live memory lacks are
/// copied in, lines of the orphan's `MEMORY.md` index missing from the live one are added, and a
/// file both have with different text keeps the live copy. The orphan folder is then moved under
/// `backup` (nothing is deleted). `from` names `<config>/projects/<slug>/memory`: the slug, that
/// folder (or its `projects/<slug>` parent), or the project's old path; anything else, or a
/// project whose folder is still there (or can't be told), is refused. A path inside the
/// orphan's files that names the old project folder is rewritten to the live one when known.
pub fn adopt_memory(
    config_dir: &Path,
    claude_json: &Path,
    from: &str,
    repo: &Path,
    backup: &Path,
) -> Result<Adopted> {
    let (src, old_root) = orphan_dir(config_dir, claude_json, from)?;
    let dst = super::memory_dir(config_dir, repo);
    let same = |a: &Path, b: &Path| {
        std::fs::canonicalize(a)
            .ok()
            .zip(std::fs::canonicalize(b).ok())
            .is_some_and(|(a, b)| a == b)
    };
    if same(&src, &dst) {
        bail!("{} is already the repo's memory", src.display());
    }
    std::fs::create_dir_all(&dst).with_context(|| format!("creating {}", dst.display()))?;
    let mut lines = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(&src)
        .with_context(|| format!("reading {}", src.display()))?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .collect();
    entries.sort_by_key(|e| e.file_name());
    let rewrite = |t: String| match &old_root {
        Some(old) => replace_whole(&t, old, &repo.to_string_lossy()),
        None => t,
    };
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let to = dst.join(&name);
        let theirs = std::fs::read(e.path())?;
        let theirs = match String::from_utf8(theirs) {
            Ok(t) => rewrite(t).into_bytes(),
            Err(e) => e.into_bytes(),
        };
        match std::fs::read(&to) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                crate::fsutil::atomic_write(&to, &theirs, 0o644)?;
                lines.push(format!("added {name}"));
            }
            Err(err) => return Err(err).with_context(|| format!("reading {}", to.display())),
            Ok(mine) if mine == theirs => {}
            Ok(mine) if name == "MEMORY.md" => {
                let mine = String::from_utf8_lossy(&mine).into_owned();
                let have: BTreeSet<&str> = mine.lines().map(str::trim_end).collect();
                let extra: Vec<String> = String::from_utf8_lossy(&theirs)
                    .lines()
                    .map(str::trim_end)
                    .filter(|l| !l.trim().is_empty() && !have.contains(l))
                    .map(str::to_owned)
                    .collect();
                if !extra.is_empty() {
                    let mut out = mine.clone();
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    for l in &extra {
                        out.push_str(l);
                        out.push('\n');
                    }
                    crate::fsutil::atomic_write(&to, out.as_bytes(), 0o644)?;
                    lines.push(format!("added {} lines to MEMORY.md", extra.len()));
                }
            }
            Ok(_) => lines.push(format!(
                "kept the live {name}; the orphan's differs (in the backup)"
            )),
        }
    }
    let slug = src
        .parent()
        .and_then(Path::file_name)
        .map_or_else(|| "memory".into(), |n| n.to_string_lossy().into_owned());
    let to = backup
        .join(crate::util::now_ms().to_string())
        .join(&slug)
        .join("memory");
    crate::fsutil::create_private_dir(to.parent().expect("has a parent"))?;
    if std::fs::rename(&src, &to).is_err() {
        copy_tree(&src, &to)?;
        std::fs::remove_dir_all(&src)?;
    }
    lines.push(format!("moved the orphan folder to {}", to.display()));
    Ok(lines)
}

/// The orphan's memory folder for `from` (always `<config>/projects/<slug>/memory`, its project
/// folder gone), and the old project path when known for certain.
fn orphan_dir(
    config_dir: &Path,
    claude_json: &Path,
    from: &str,
) -> Result<(PathBuf, Option<String>)> {
    let projects = config_dir.join("projects");
    let projects = std::fs::canonicalize(&projects).unwrap_or(projects);
    let given = super::super::config::expand_home(from);
    let (slug, old) = if !from.contains('/') {
        (from.to_owned(), None)
    } else {
        let resolved = std::fs::canonicalize(&given).ok();
        let under = resolved
            .as_ref()
            .and_then(|r| r.strip_prefix(&projects).ok());
        match under.map(|r| r.components().collect::<Vec<_>>()) {
            Some(parts)
                if parts.len() == 1 || (parts.len() == 2 && parts[1].as_os_str() == "memory") =>
            {
                (parts[0].as_os_str().to_string_lossy().into_owned(), None)
            }
            Some(_) => bail!("{from} is not a project's memory folder"),
            None if given.is_absolute() && !given.exists() => {
                let old = given.to_string_lossy().trim_end_matches('/').to_owned();
                (slugged(&old)[0].clone(), Some(old))
            }
            None => bail!(
                "{from} is neither a memory folder under {} nor a project path that is gone",
                projects.display()
            ),
        }
    };
    if slug.is_empty() || slug.contains('/') || slug == "." || slug == ".." {
        bail!("{from} is not a project's memory folder");
    }
    let mut dir = projects.join(&slug);
    if old.is_some() && !dir.join("memory").is_dir() {
        // The older slug form.
        let legacy = slugged(old.as_deref().unwrap_or_default())[1].clone();
        dir = projects.join(legacy);
    }
    let mem = dir.join("memory");
    if !std::fs::symlink_metadata(&mem).is_ok_and(|m| m.is_dir()) {
        bail!("no memory folder for {from} under {}", projects.display());
    }
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut known = known_projects(claude_json);
    if let Some(o) = &old {
        known.push(o.clone());
    }
    match orphan(&name, &dir, &known) {
        Some(true) => {}
        Some(false) => bail!("{from}: its project folder is still there; it is not an orphan"),
        None => bail!("{from}: can't tell where its project was; give the project's old path"),
    }
    Ok((mem, old))
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)?.flatten() {
        let (s, d) = (e.path(), to.join(e.file_name()));
        if e.file_type()?.is_dir() {
            copy_tree(&s, &d)?;
        } else if e.file_type()?.is_file() {
            std::fs::copy(&s, &d)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_are_top_level_with_a_script_extension_or_in_scripts_and_bin() {
        for ok in [
            "statusline-command.sh",
            "notify.sh",
            "x.py",
            "scripts/a",
            "bin/tool",
        ] {
            assert!(script_rel_ok(ok), "{ok}");
        }
        for no in [
            "settings.json",
            ".credentials.json",
            "history.jsonl",
            "CLAUDE.md",
            "projects/x/y.sh",
            "plugins/a.sh",
            ".hidden.sh",
            "scripts/.env",
            "sh",
            ".sh",
        ] {
            assert!(!script_rel_ok(no), "{no}");
        }
    }

    #[test]
    fn commands_name_files_in_the_config_dir_in_every_usual_form() {
        let home = Path::new("/h");
        let dir = Path::new("/h/.claude-personal");
        let v = serde_json::json!({
            "statusLine": {"type": "command", "command": "bash ~/.claude-personal/statusline-command.sh"},
            "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": "\"$CLAUDE_CONFIG_DIR/notify.sh\" done"}]}],
                "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "/h/.claude-personal/scripts/guard.py && echo ok"}, {"type": "command", "command": "${HOME}/elsewhere.sh"}]}]
            }
        });
        let refs = referenced_files(&settings_commands(&v), dir, home);
        assert_eq!(
            refs.into_iter().collect::<Vec<_>>(),
            ["notify.sh", "scripts/guard.py", "statusline-command.sh"]
        );
    }

    #[test]
    fn repo_paths_become_a_marker_and_come_back_for_each_clone() {
        let lap = Path::new("/Users/me/git/personal/app");
        let text = "see /Users/me/git/personal/app/src and ~/git/personal/app/docs, not /Users/me/git/personal/app2 or /Users/me/other";
        let shared = mark_repo(text, lap, "/Users/me");
        assert_eq!(
            shared,
            "see @@POOLTIME_REPO@@/src and @@POOLTIME_REPO@@/docs, not @@POOLTIME_HOME@@/git/personal/app2 or @@POOLTIME_HOME@@/other"
        );
        let mini = Path::new("/home/runner/src/app");
        let local = unmark_repo(&shared, mini, "/home/runner", true);
        assert_eq!(
            local,
            "see ~/src/app/src and ~/src/app/docs, not /home/runner/git/personal/app2 or /home/runner/other"
        );
        // Stable: reading it back gives the same shared text.
        assert_eq!(mark_repo(&local, mini, "/home/runner"), shared);
        let abs = unmark_repo(&shared, mini, "/home/runner", false);
        assert!(abs.starts_with("see /home/runner/src/app/src and /home/runner/src/app/docs"));
        assert_eq!(mark_repo(&abs, mini, "/home/runner"), shared);
        // A folder that is home itself (or not absolute) is never a marker.
        assert_eq!(
            mark_repo("/Users/me/x", Path::new("/Users/me"), "/Users/me"),
            "@@POOLTIME_HOME@@/x"
        );
    }

    #[test]
    fn first_contact_keeps_every_project_server_and_disabled_name() {
        let theirs = br#"{"mcpServers":{"a":{"command":"x"},"b":{"command":"theirs"}},"disabledMcpServers":["a"]}"#;
        let mine = br#"{"mcpServers":{"b":{"command":"mine"},"c":{"command":"z"}},"disabledMcpServers":["c"]}"#;
        let u: Value = serde_json::from_slice(&union_project(theirs, mine).unwrap()).unwrap();
        assert_eq!(u["mcpServers"]["b"]["command"], "theirs");
        assert!(u["mcpServers"].get("a").is_some() && u["mcpServers"].get("c").is_some());
        assert_eq!(u["disabledMcpServers"], serde_json::json!(["a", "c"]));
    }

    #[test]
    fn repo_paths_are_marked_only_where_they_stand_alone() {
        let lap = Path::new("/Users/me/app");
        assert_eq!(
            mark_repo(
                "/x/Users/me/app/a a~/app/b (~/app/c) `/Users/me/app`",
                lap,
                "/Users/me"
            ),
            // (Home is marked wherever it appears, as in settings: it reads back the same.)
            "/x@@POOLTIME_HOME@@/app/a a~/app/b (@@POOLTIME_REPO@@/c) `@@POOLTIME_REPO@@`"
        );
    }

    #[test]
    fn an_empty_project_entry_has_no_opinion_and_local_disables_stay() {
        let e = |v: Value| v.as_object().unwrap().clone();
        assert!(project_parts(&e(serde_json::json!({"mcpServers": {}}))).is_none());
        assert!(project_parts(&e(
            serde_json::json!({"mcpServers": {}, "disabledMcpServers": []})
        ))
        .is_none());
        assert!(project_parts(&e(serde_json::json!({"disabledMcpServers": ["x"]}))).is_some());
        let merged = merge_disabled(
            Some(&serde_json::json!(["a"])),
            Some(&serde_json::json!(["mine", "b"])),
            &["mine"],
        );
        assert_eq!(merged, Some(serde_json::json!(["a", "mine"])));
        assert_eq!(
            merge_disabled(None, Some(&serde_json::json!(["b"])), &["mine"]),
            None
        );
    }

    #[test]
    fn the_main_root_is_the_main_worktree_resolved() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let repo = root.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            assert!(
                crate::fleet::git::git(dir, args).unwrap().status.success(),
                "{args:?}"
            );
        };
        git(&repo, &["init", "-q"]);
        git(
            &repo,
            &[
                "-c",
                "user.email=a@example.com",
                "-c",
                "user.name=a",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
        git(&repo, &["worktree", "add", "-q", "../app-wt"]);
        std::os::unix::fs::symlink(&repo, root.join("link")).unwrap();
        assert_eq!(main_root(&root.join("app-wt"), None), repo);
        assert_eq!(main_root(&root.join("link"), Some("git__h__a__app")), repo);
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(main_root(&plain, Some("path__plain")), plain);
    }

    #[test]
    fn orphaned_memory_is_listed_and_adopted_into_the_live_repo() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let cfg = root.join(".claude-personal");
        let cj = cfg.join(".claude.json");
        let live = root.join("git/app");
        std::fs::create_dir_all(&live).unwrap();
        let old = root.join("git/old-app");
        let old_mem = super::super::memory_dir(&cfg, &old);
        std::fs::create_dir_all(&old_mem).unwrap();
        std::fs::write(old_mem.join("MEMORY.md"), "- [a](a.md)\n- [b](b.md)\n").unwrap();
        std::fs::write(old_mem.join("a.md"), format!("in {}/src", old.display())).unwrap();
        std::fs::write(old_mem.join("b.md"), "theirs").unwrap();
        let live_mem = super::super::memory_dir(&cfg, &live);
        std::fs::create_dir_all(&live_mem).unwrap();
        std::fs::write(live_mem.join("MEMORY.md"), "- [b](b.md)\n").unwrap();
        std::fs::write(live_mem.join("b.md"), "mine").unwrap();
        // Where each project was: `.claude.json` knows the live one, a transcript the old one.
        std::fs::write(
            &cj,
            serde_json::json!({"projects": {live.to_string_lossy(): {}}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            old_mem.parent().unwrap().join("s.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({"type": "user", "cwd": old.to_string_lossy()})
            ),
        )
        .unwrap();
        // A memory folder with no known place is not listed (nor adoptable by slug).
        let unknown = cfg.join("projects/-somewhere/memory");
        std::fs::create_dir_all(&unknown).unwrap();
        std::fs::write(unknown.join("x.md"), "x").unwrap();

        let orphans = orphaned_memory(&cfg, &cj);
        let slug = old_mem
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(orphans, [(slug.clone(), 3)]);
        let backup = root.join("fleet/memory-adopted");
        // Refused: anything but a project's memory folder, a live project, an unknown one.
        for bad in [
            live.to_string_lossy().into_owned(),
            root.join("git").to_string_lossy().into_owned(),
            live_mem.to_string_lossy().into_owned(),
            "-somewhere".to_owned(),
            "../x".to_owned(),
        ] {
            assert!(
                adopt_memory(&cfg, &cj, &bad, &live, &backup).is_err(),
                "{bad}"
            );
        }
        assert!(live.is_dir() && root.join("git").is_dir() && unknown.is_dir());
        let lines = adopt_memory(&cfg, &cj, &old.to_string_lossy(), &live, &backup).unwrap();
        assert!(
            lines.iter().any(|l| l.contains("kept the live b.md")),
            "{lines:?}"
        );
        assert_eq!(
            std::fs::read_to_string(live_mem.join("MEMORY.md")).unwrap(),
            "- [b](b.md)\n- [a](a.md)\n"
        );
        assert_eq!(
            std::fs::read_to_string(live_mem.join("a.md")).unwrap(),
            format!("in {}/src", live.display())
        );
        assert_eq!(
            std::fs::read_to_string(live_mem.join("b.md")).unwrap(),
            "mine"
        );
        assert!(!old_mem.exists());
        assert!(orphaned_memory(&cfg, &cj).is_empty());
        // Nothing lost: the orphan's copy is kept.
        let kept: Vec<_> = walkdir(&backup);
        assert!(kept.iter().any(|p| p.ends_with("memory/b.md")), "{kept:?}");
        // By slug works too (another orphan).
        let old2 = root.join("git/older");
        let m2 = super::super::memory_dir(&cfg, &old2);
        std::fs::create_dir_all(&m2).unwrap();
        std::fs::write(m2.join("c.md"), "c").unwrap();
        let mut j: Value = serde_json::from_slice(&std::fs::read(&cj).unwrap()).unwrap();
        j["projects"][old2.to_string_lossy().as_ref()] = serde_json::json!({});
        std::fs::write(&cj, j.to_string()).unwrap();
        let slug2 = m2
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        adopt_memory(&cfg, &cj, &slug2, &live, &backup).unwrap();
        assert_eq!(std::fs::read_to_string(live_mem.join("c.md")).unwrap(), "c");
    }

    fn walkdir(d: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.file_type().unwrap().is_dir() {
                out.extend(walkdir(&e.path()));
            } else {
                out.push(e.path());
            }
        }
        out
    }
}
