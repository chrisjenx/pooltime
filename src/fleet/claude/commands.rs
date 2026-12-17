//! Slash commands and skills a new session could start with: the user's, plugins', and each
//! repo's own (`.claude/commands`, `.claude/skills`). Only names and descriptions are read.
//!
//! What counts follows Claude Code's own `/` menu: a plugin only while `enabledPlugins` turns it
//! on (the user's settings, then the repo's `.claude/settings.json` and `settings.local.json`),
//! with its manifest's `skills` and `commands` paths and a lone root `SKILL.md`; commands nested
//! at any depth; and no skill marked `user-invocable: false` or turned `off` by `skillOverrides`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use crate::fleet::proto::CommandInfo;

const MAX_DESCRIPTION: usize = 200;
/// How deep `commands/` folders are followed (Claude Code names `a/b/c.md` `a:b:c`).
const MAX_DEPTH: usize = 8;

/// Everything installed for `config_dir` and in `repos` (name to path), sorted by name.
pub fn scan(config_dir: &Path, repos: &BTreeMap<String, String>) -> Vec<CommandInfo> {
    let user = Settings::read(config_dir);
    let repos: Vec<(&String, &Path, Settings)> = repos
        .iter()
        .map(|(name, path)| {
            let root = Path::new(path);
            let mut s = user.clone();
            s.overlay(Settings::read_file(&root.join(".claude/settings.json")));
            s.overlay(Settings::read_file(
                &root.join(".claude/settings.local.json"),
            ));
            (name, root, s)
        })
        .collect();
    let mut out = Vec::new();
    collect(config_dir, None, None, &user, &mut out);
    // A plugin installed for many worktrees of one repo is read once for it.
    let mut wanted: BTreeSet<(PathBuf, String, Option<&String>)> = BTreeSet::new();
    for p in installed_plugins(config_dir) {
        match &p.project {
            None if user.enabled(&p.id) => {
                wanted.insert((p.root.clone(), p.name.clone(), None));
            }
            // Off for the user, but a repo may turn it on for itself.
            None => {
                for (name, _, s) in &repos {
                    if s.enabled(&p.id) {
                        wanted.insert((p.root.clone(), p.name.clone(), Some(*name)));
                    }
                }
            }
            // Installed for a repo, one of its worktrees, or a folder inside it.
            Some(dir) => {
                for (name, root, s) in &repos {
                    if dir.starts_with(root) && s.enabled(&p.id) {
                        wanted.insert((p.root.clone(), p.name.clone(), Some(*name)));
                    }
                }
            }
        }
    }
    for (root, plugin, repo) in wanted {
        let s = repo
            .and_then(|r| repos.iter().find(|(n, _, _)| *n == r))
            .map_or(&user, |(_, _, s)| s);
        collect_plugin(&root, &plugin, repo, s, &mut out);
    }
    for (name, root, s) in &repos {
        collect(&root.join(".claude"), None, Some(name), s, &mut out);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.repo.cmp(&b.repo)));
    out.dedup_by(|a, b| a.name == b.name && a.repo == b.repo);
    out
}

/// The parts of a settings file that decide what the `/` menu lists.
#[derive(Clone, Default)]
struct Settings {
    enabled_plugins: BTreeMap<String, bool>,
    skill_overrides: BTreeMap<String, String>,
}

impl Settings {
    fn read(config_dir: &Path) -> Self {
        Self::read_file(&config_dir.join("settings.json"))
    }

    fn read_file(path: &Path) -> Self {
        let json = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .unwrap_or_default();
        let map = |key: &str| json[key].as_object().cloned().unwrap_or_default();
        Self {
            enabled_plugins: map("enabledPlugins")
                .into_iter()
                .filter_map(|(k, v)| v.as_bool().map(|b| (k, b)))
                .collect(),
            skill_overrides: map("skillOverrides")
                .into_iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_owned())))
                .collect(),
        }
    }

    /// `other`'s entries win (a repo's settings over the user's).
    fn overlay(&mut self, other: Settings) {
        self.enabled_plugins.extend(other.enabled_plugins);
        self.skill_overrides.extend(other.skill_overrides);
    }

    /// A plugin with no entry stays off, as in Claude Code.
    fn enabled(&self, id: &str) -> bool {
        self.enabled_plugins.get(id).copied().unwrap_or(false)
    }

    /// Whether `/name` is listed: not turned `off` by `skillOverrides`.
    fn listed(&self, name: &str) -> bool {
        self.skill_overrides.get(name).map(String::as_str) != Some("off")
    }
}

/// `skills/*/SKILL.md` and `commands/**/*.md` under `base`.
fn collect(
    base: &Path,
    plugin: Option<&str>,
    repo: Option<&String>,
    s: &Settings,
    out: &mut Vec<CommandInfo>,
) {
    skills_in(&base.join("skills"), plugin, repo, s, out);
    commands_in(&base.join("commands"), plugin, repo, s, out);
}

/// A plugin's skills and commands: the default folders, or what its manifest names instead
/// (`commands` replaces `commands/`, `skills` adds to `skills/`), or a lone root `SKILL.md`.
fn collect_plugin(
    root: &Path,
    id_name: &str,
    repo: Option<&String>,
    s: &Settings,
    out: &mut Vec<CommandInfo>,
) {
    let manifest = std::fs::read_to_string(root.join(".claude-plugin/plugin.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_default();
    let name = manifest["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .unwrap_or(id_name);
    let plugin = Some(name);
    let paths = |key: &str| -> Vec<PathBuf> {
        let v = &manifest[key];
        v.as_str()
            .into_iter()
            .chain(
                v.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p.as_str()),
            )
            .filter_map(|p| inside(root, p))
            .collect()
    };
    let skills_dir = root.join("skills");
    skills_in(&skills_dir, plugin, repo, s, out);
    let extra = paths("skills");
    for dir in &extra {
        if dir.join("SKILL.md").is_file() {
            skill_at(dir, plugin, repo, s, out);
        } else {
            skills_in(dir, plugin, repo, s, out);
        }
    }
    if !skills_dir.is_dir() && manifest.get("skills").is_none() {
        skill_at(root, plugin, repo, s, out);
    }
    match manifest.get("commands") {
        None => commands_in(&root.join("commands"), plugin, repo, s, out),
        Some(serde_json::Value::Object(named)) => {
            for (cmd, spec) in named {
                let file = spec["source"].as_str().and_then(|p| inside(root, p));
                let text = file
                    .and_then(|f| std::fs::read_to_string(f).ok())
                    .or_else(|| spec["content"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                let mut fm = front_matter(&text);
                if let Some(d) = spec["description"].as_str() {
                    fm.insert("description".into(), d.to_owned());
                }
                push(out, plugin, cmd, "command", &fm, &text, repo, s);
            }
        }
        Some(_) => {
            for p in paths("commands") {
                if p.is_dir() {
                    commands_in(&p, plugin, repo, s, out);
                } else if let Ok(text) = std::fs::read_to_string(&p) {
                    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
                    push(
                        out,
                        plugin,
                        &stem,
                        "command",
                        &front_matter(&text),
                        &text,
                        repo,
                        s,
                    );
                }
            }
        }
    }
}

/// `p` (a manifest's `./path`) under `root`; `None` for absolute paths or ones leaving it.
fn inside(root: &Path, p: &str) -> Option<PathBuf> {
    let rel = Path::new(p);
    rel.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        .then(|| root.join(rel))
}

/// Every `*/SKILL.md` in `dir`.
fn skills_in(
    dir: &Path,
    plugin: Option<&str>,
    repo: Option<&String>,
    s: &Settings,
    out: &mut Vec<CommandInfo>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        skill_at(&e.path(), plugin, repo, s, out);
    }
}

/// The skill in `dir/SKILL.md`, named by its front matter or else the folder.
fn skill_at(
    dir: &Path,
    plugin: Option<&str>,
    repo: Option<&String>,
    s: &Settings,
    out: &mut Vec<CommandInfo>,
) {
    let Ok(text) = std::fs::read_to_string(dir.join("SKILL.md")) else {
        return;
    };
    let fm = front_matter(&text);
    let name = fm.get("name").cloned().unwrap_or_else(|| {
        dir.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    });
    push(out, plugin, &name, "skill", &fm, &text, repo, s);
}

/// `**/*.md` in `dir`, each named by its path with `:` between folders.
fn commands_in(
    dir: &Path,
    plugin: Option<&str>,
    repo: Option<&String>,
    s: &Settings,
    out: &mut Vec<CommandInfo>,
) {
    for file in md_files(dir, MAX_DEPTH) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let rel = file.strip_prefix(dir).unwrap_or(&file).with_extension("");
        let name = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(":");
        push(
            out,
            plugin,
            &name,
            "command",
            &front_matter(&text),
            &text,
            repo,
            s,
        );
    }
}

/// Add `name` unless Claude Code leaves it out of the `/` menu.
#[allow(clippy::too_many_arguments)]
fn push(
    out: &mut Vec<CommandInfo>,
    plugin: Option<&str>,
    name: &str,
    kind: &str,
    fm: &BTreeMap<String, String>,
    text: &str,
    repo: Option<&String>,
    s: &Settings,
) {
    let name = match plugin {
        Some(p) => format!("{p}:{name}"),
        None => name.to_owned(),
    };
    let hidden = fm
        .get("user-invocable")
        .is_some_and(|v| v.eq_ignore_ascii_case("false"));
    if name.is_empty() || hidden || !s.listed(&name) {
        return;
    }
    out.push(CommandInfo {
        name,
        kind: kind.into(),
        description: describe(fm, text),
        repo: repo.cloned(),
    });
}

fn md_files(dir: &Path, depth: usize) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() && depth > 1 {
            out.extend(md_files(&p, depth - 1));
        } else if ft.is_file() && p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
    out
}

/// One install of a plugin from `plugins/installed_plugins.json`.
struct Installed {
    /// `name@marketplace`, the `enabledPlugins` key.
    id: String,
    name: String,
    root: PathBuf,
    /// The project it is installed for (`None` for the user's own).
    project: Option<PathBuf>,
}

fn installed_plugins(config_dir: &Path) -> Vec<Installed> {
    let Ok(text) = std::fs::read_to_string(config_dir.join("plugins/installed_plugins.json"))
    else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, installs) in json["plugins"].as_object().into_iter().flatten() {
        let name = id.split('@').next().unwrap_or(id).to_owned();
        for i in installs.as_array().into_iter().flatten() {
            let Some(path) = i["installPath"].as_str() else {
                continue;
            };
            let project = match i["scope"].as_str() {
                Some("user") => None,
                _ => match i["projectPath"].as_str() {
                    Some(p) => Some(PathBuf::from(p)),
                    None => continue,
                },
            };
            out.push(Installed {
                id: id.clone(),
                name: name.clone(),
                root: PathBuf::from(path),
                project,
            });
        }
    }
    out
}

/// `key: value` lines of a leading `---` block.
fn front_matter(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return out;
    }
    let mut block: Option<String> = None;
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if line.starts_with([' ', '\t']) {
            if let Some(k) = &block {
                let v = out.entry(k.clone()).or_default();
                if !v.is_empty() {
                    v.push(' ');
                }
                v.push_str(line.trim());
            }
            continue;
        }
        block = None;
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            if matches!(v, "|" | ">" | "|-" | ">-") {
                block = Some(k.trim().to_owned());
            } else if !v.is_empty() {
                out.insert(k.trim().to_owned(), v.trim_matches(['"', '\'']).to_owned());
            }
        }
    }
    out
}

/// The front matter's description, else the first line of text after it.
fn describe(fm: &BTreeMap<String, String>, text: &str) -> String {
    let d = fm.get("description").cloned().unwrap_or_else(|| {
        let body = text
            .strip_prefix("---")
            .and_then(|t| t.split_once("\n---").map(|(_, rest)| rest))
            .unwrap_or(text);
        body.lines()
            .map(|l| l.trim().trim_start_matches('#').trim())
            .find(|l| !l.is_empty())
            .unwrap_or_default()
            .to_owned()
    });
    d.chars().take(MAX_DESCRIPTION).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn user_plugin_and_repo_commands_and_skills_are_found() {
        let cfg = tempfile::tempdir().unwrap();
        let c = cfg.path();
        write(
            &c.join("skills/tidy/SKILL.md"),
            "---\nname: tidy\ndescription: Clean up code\n---\nbody",
        );
        write(
            &c.join("commands/ship.md"),
            "---\ndescription: \"Push it\"\n---\n",
        );
        write(&c.join("commands/git/sync.md"), "# Sync with origin\n");
        let plugin = c.join("plugins/cache/mkt/linear/1.2.0");
        write(
            &plugin.join("skills/issue/SKILL.md"),
            "---\nname: issue\ndescription: |\n  File an\n  issue\n---\n",
        );
        let other = c.join("plugins/cache/mkt/lint/abc");
        write(&other.join("commands/fix.md"), "Fix lint\n");
        write(
            &c.join("plugins/cache/mkt/unused/1.0/commands/x.md"),
            "Not installed\n",
        );
        let repo = tempfile::tempdir().unwrap();
        let registry = serde_json::json!({"version": 2, "plugins": {
            "linear@mkt": [{"scope": "user", "installPath": plugin}],
            "lint@mkt": [
                {"scope": "project", "projectPath": repo.path(), "installPath": other},
                {"scope": "project", "projectPath": "/elsewhere", "installPath": other},
            ],
        }});
        write(
            &c.join("plugins/installed_plugins.json"),
            &registry.to_string(),
        );
        write(
            &c.join("settings.json"),
            r#"{"enabledPlugins": {"linear@mkt": true, "lint@mkt": true, "unused@mkt": true}}"#,
        );
        write(
            &repo.path().join(".claude/commands/deploy.md"),
            "Deploy the app\n",
        );
        let repos =
            BTreeMap::from([("app".to_owned(), repo.path().to_string_lossy().into_owned())]);
        let got: Vec<(String, String, String, Option<String>)> = scan(c, &repos)
            .into_iter()
            .map(|c| (c.name, c.kind, c.description, c.repo))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "deploy".into(),
                    "command".into(),
                    "Deploy the app".into(),
                    Some("app".into())
                ),
                (
                    "git:sync".into(),
                    "command".into(),
                    "Sync with origin".into(),
                    None
                ),
                (
                    "linear:issue".into(),
                    "skill".into(),
                    "File an issue".into(),
                    None
                ),
                (
                    "lint:fix".into(),
                    "command".into(),
                    "Fix lint".into(),
                    Some("app".into())
                ),
                ("ship".into(), "command".into(), "Push it".into(), None),
                ("tidy".into(), "skill".into(), "Clean up code".into(), None),
            ]
        );
    }

    fn names(got: Vec<CommandInfo>) -> Vec<(String, Option<String>)> {
        got.into_iter().map(|c| (c.name, c.repo)).collect()
    }

    fn named(list: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        list.iter()
            .map(|(n, r)| ((*n).to_owned(), r.map(str::to_owned)))
            .collect()
    }

    /// `enabledPlugins` decides, as in Claude Code: no entry is off, the repo's settings win
    /// over the user's, and an install for a worktree or folder of a repo counts for the repo.
    #[test]
    fn only_enabled_plugins_count_and_repos_can_turn_them_on() {
        let cfg = tempfile::tempdir().unwrap();
        let c = cfg.path();
        let repo = tempfile::tempdir().unwrap();
        let r = repo.path();
        let mut plugins = serde_json::Map::new();
        for p in ["on", "off", "unset", "repo-on", "wt", "away"] {
            let root = c.join(format!("plugins/cache/mkt/{p}/1.0"));
            write(&root.join("commands/go.md"), "Go\n");
            let install = match p {
                "wt" => serde_json::json!({"scope": "project", "installPath": root,
                    "projectPath": r.join(".claude/worktrees/x")}),
                "away" => serde_json::json!({"scope": "project", "installPath": root,
                    "projectPath": "/elsewhere"}),
                _ => serde_json::json!({"scope": "user", "installPath": root}),
            };
            plugins.insert(format!("{p}@mkt"), serde_json::json!([install]));
        }
        write(
            &c.join("plugins/installed_plugins.json"),
            &serde_json::json!({"version": 2, "plugins": plugins}).to_string(),
        );
        write(
            &c.join("settings.json"),
            r#"{"enabledPlugins": {"on@mkt": true, "off@mkt": false, "repo-on@mkt": false,
                "away@mkt": true}}"#,
        );
        write(
            &r.join(".claude/settings.json"),
            r#"{"enabledPlugins": {"repo-on@mkt": true, "wt@mkt": true, "off@mkt": true}}"#,
        );
        write(
            &r.join(".claude/settings.local.json"),
            r#"{"enabledPlugins": {"off@mkt": false}}"#,
        );
        let repos = BTreeMap::from([("app".to_owned(), r.to_string_lossy().into_owned())]);
        assert_eq!(
            names(scan(c, &repos)),
            named(&[
                ("on:go", None),
                ("repo-on:go", Some("app")),
                ("wt:go", Some("app")),
            ])
        );
    }

    /// The layouts Claude Code reads: a manifest's name, its `commands` (replacing
    /// `commands/`, as paths or named entries) and extra `skills`, a lone root `SKILL.md`, and
    /// commands nested deeper than three folders.
    #[test]
    fn plugin_manifests_root_skills_and_deep_commands() {
        let cfg = tempfile::tempdir().unwrap();
        let c = cfg.path();
        write(&c.join("commands/a/b/c/deep.md"), "Deep\n");
        let p = c.join("plugins/cache/mkt");
        write(
            &p.join("root/1.0/SKILL.md"),
            "---\nname: rooty\ndescription: Root skill\n---\n",
        );
        let man = p.join("man/1.0");
        write(
            &man.join(".claude-plugin/plugin.json"),
            r#"{"name": "tools", "commands": ["./cmds/", "./one.md", "../escape.md"],
                "skills": ["./extra/", "./single"]}"#,
        );
        write(
            &man.join("commands/ignored.md"),
            "Replaced by the manifest\n",
        );
        write(&man.join("cmds/viaman.md"), "Via the manifest\n");
        write(&man.join("one.md"), "Just one\n");
        write(&man.join("skills/base/SKILL.md"), "Still read\n");
        write(&man.join("extra/xs/SKILL.md"), "Extra skill\n");
        write(
            &man.join("single/SKILL.md"),
            "---\nname: solo\n---\nA single one\n",
        );
        write(&man.join("SKILL.md"), "Not a root skill: it has skills/\n");
        let obj = p.join("obj/1.0");
        write(
            &obj.join(".claude-plugin/plugin.json"),
            r#"{"commands": {"status": {"source": "./s.md", "description": "Show status"},
                "about": {"content": "Describe it"}}}"#,
        );
        write(&obj.join("s.md"), "From the file\n");
        write(&p.join("nest/1.0/commands/sub/c2.md"), "Nested\n");
        let mut plugins = serde_json::Map::new();
        let mut enabled = serde_json::Map::new();
        for n in ["root", "man", "obj", "nest"] {
            plugins.insert(
                format!("{n}@mkt"),
                serde_json::json!([{"scope": "user", "installPath": p.join(format!("{n}/1.0"))}]),
            );
            enabled.insert(format!("{n}@mkt"), true.into());
        }
        write(
            &c.join("plugins/installed_plugins.json"),
            &serde_json::json!({"version": 2, "plugins": plugins}).to_string(),
        );
        write(
            &c.join("settings.json"),
            &serde_json::json!({"enabledPlugins": enabled}).to_string(),
        );
        let got: Vec<(String, String)> = scan(c, &BTreeMap::new())
            .into_iter()
            .map(|c| (c.name, c.description))
            .collect();
        let want = [
            ("a:b:c:deep", "Deep"),
            ("nest:sub:c2", "Nested"),
            ("obj:about", "Describe it"),
            ("obj:status", "Show status"),
            ("root:rooty", "Root skill"),
            ("tools:base", "Still read"),
            ("tools:one", "Just one"),
            ("tools:solo", "A single one"),
            ("tools:viaman", "Via the manifest"),
            ("tools:xs", "Extra skill"),
        ];
        assert_eq!(
            got,
            want.map(|(n, d)| (n.to_owned(), d.to_owned())).to_vec()
        );
    }

    /// Skills only Claude may run, and ones `skillOverrides` turns off (the user's, or a repo's
    /// for its own), are not in the `/` menu.
    #[test]
    fn hidden_and_overridden_skills_are_left_out() {
        let cfg = tempfile::tempdir().unwrap();
        let c = cfg.path();
        write(
            &c.join("skills/bg/SKILL.md"),
            "---\nname: bg\nuser-invocable: false\n---\n",
        );
        write(&c.join("skills/offme/SKILL.md"), "Off\n");
        write(&c.join("skills/named/SKILL.md"), "Named only\n");
        write(&c.join("skills/keep/SKILL.md"), "Kept\n");
        write(
            &c.join("settings.json"),
            r#"{"skillOverrides": {"offme": "off", "named": "name-only"}}"#,
        );
        let repo = tempfile::tempdir().unwrap();
        write(&repo.path().join(".claude/skills/rs/SKILL.md"), "Repo\n");
        write(&repo.path().join(".claude/skills/gone/SKILL.md"), "Gone\n");
        write(
            &repo.path().join(".claude/settings.local.json"),
            r#"{"skillOverrides": {"gone": "off"}}"#,
        );
        let repos =
            BTreeMap::from([("app".to_owned(), repo.path().to_string_lossy().into_owned())]);
        assert_eq!(
            names(scan(c, &repos)),
            named(&[("keep", None), ("named", None), ("rs", Some("app")),])
        );
    }
}
