//! Slash commands and skills a new session could start with: the user's, plugins', and each
//! repo's own (`.claude/commands`, `.claude/skills`). Only names and descriptions are read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::fleet::proto::CommandInfo;

const MAX_DESCRIPTION: usize = 200;

/// Everything installed for `config_dir` and in `repos` (name to path), sorted by name.
pub fn scan(config_dir: &Path, repos: &BTreeMap<String, String>) -> Vec<CommandInfo> {
    let mut out = Vec::new();
    collect(config_dir, None, None, &mut out);
    for (plugin, root, project) in installed_plugins(config_dir) {
        let repo = match project {
            None => None,
            Some(dir) => match repos.iter().find(|(_, path)| Path::new(path) == dir) {
                Some((name, _)) => Some(name),
                None => continue,
            },
        };
        collect(&root, Some(&plugin), repo, &mut out);
    }
    for (name, path) in repos {
        collect(&Path::new(path).join(".claude"), None, Some(name), &mut out);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.repo.cmp(&b.repo)));
    out.dedup_by(|a, b| a.name == b.name && a.repo == b.repo);
    out
}

/// `skills/*/SKILL.md` and `commands/**/*.md` under `base`.
fn collect(base: &Path, plugin: Option<&str>, repo: Option<&String>, out: &mut Vec<CommandInfo>) {
    let prefix = plugin.map(|p| format!("{p}:")).unwrap_or_default();
    if let Ok(dir) = std::fs::read_dir(base.join("skills")) {
        for e in dir.flatten() {
            let file = e.path().join("SKILL.md");
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let fm = front_matter(&text);
            let name = fm
                .get("name")
                .cloned()
                .unwrap_or_else(|| e.file_name().to_string_lossy().into_owned());
            out.push(CommandInfo {
                name: format!("{prefix}{name}"),
                kind: "skill".into(),
                description: describe(&fm, &text),
                repo: repo.cloned(),
            });
        }
    }
    let commands = base.join("commands");
    for file in md_files(&commands, 3) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let rel = file
            .strip_prefix(&commands)
            .unwrap_or(&file)
            .with_extension("");
        let name = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(":");
        out.push(CommandInfo {
            name: format!("{prefix}{name}"),
            kind: "command".into(),
            description: describe(&front_matter(&text), &text),
            repo: repo.cloned(),
        });
    }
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

/// Installed plugins from `plugins/installed_plugins.json`: name, install folder, and the
/// project it is installed for (`None` for the user's own).
fn installed_plugins(config_dir: &Path) -> Vec<(String, PathBuf, Option<PathBuf>)> {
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
            out.push((name.clone(), PathBuf::from(path), project));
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
}
