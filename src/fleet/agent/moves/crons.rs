//! A moved session's durable crons: the entries of the project folder's
//! `.claude/scheduled_tasks.json` the session created. Claude Code arms every entry of that file
//! in any session started in the folder, and the file is their only source, so the mover takes
//! the session's entries from the source's file, writes them into the target folder's file under
//! the **same ids** (a different id would fire twice per slot), and removes them from the source
//! at cleanup. Session-only crons need none of this: the transcript brings them back.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::conversation::Ids;

/// One entry of `scheduled_tasks.json`. Fields this version doesn't name are kept as they are.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DurableTask {
    pub id: String,
    #[serde(
        rename = "createdBySessionId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub created_by_session_id: Option<String>,
    #[serde(
        rename = "createdInProject",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub created_in_project: Option<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// The file as a whole; keys besides `tasks` are kept.
#[derive(Debug, Default, Serialize, Deserialize)]
struct TasksFile {
    #[serde(default)]
    tasks: Vec<Value>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

fn file_of(project: &Path) -> PathBuf {
    project.join(".claude").join("scheduled_tasks.json")
}

/// The file in `project`; `None` when there is none. An unreadable or malformed file is an
/// error (writing over it would lose its entries).
fn load(project: &Path) -> Result<Option<TasksFile>> {
    let path = file_of(project);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("reading .claude/scheduled_tasks.json"),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .context("reading .claude/scheduled_tasks.json")
}

fn save(project: &Path, file: &TasksFile) -> Result<()> {
    let path = file_of(project);
    std::fs::create_dir_all(path.parent().unwrap_or(project))
        .context("creating the project's .claude folder")?;
    let mut bytes = serde_json::to_vec_pretty(file)?;
    bytes.push(b'\n');
    crate::fsutil::atomic_write(&path, &bytes, 0o600)
        .context("writing .claude/scheduled_tasks.json")
}

fn id_of(task: &Value) -> Option<&str> {
    task.get("id").and_then(|i| i.as_str())
}

/// The durable crons in `project` that the session `ids` created, under any of its ids (none
/// when the file is missing or unreadable).
pub fn take_for(project: &Path, ids: &Ids) -> Vec<DurableTask> {
    let Ok(Some(file)) = load(project) else {
        return Vec::new();
    };
    file.tasks
        .into_iter()
        .filter_map(|t| serde_json::from_value::<DurableTask>(t).ok())
        .filter(|t| {
            t.created_by_session_id
                .as_deref()
                .is_some_and(|s| ids.has(s))
        })
        .collect()
}

/// The folders whose `.claude/scheduled_tasks.json` may hold a session's durable crons: its
/// own folder `cwd`, its checkout's top `top`, and the main checkout's root (the git common
/// dir's parent, for a linked worktree), each once.
pub fn places(cwd: &Path, top: &Path) -> Vec<PathBuf> {
    let main = super::git_out(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()
    .map(PathBuf::from)
    .filter(|c| c.file_name().is_some_and(|n| n == ".git"))
    .and_then(|c| c.parent().map(Path::to_path_buf));
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let mut out: Vec<PathBuf> = Vec::new();
    for p in [Some(cwd.to_path_buf()), Some(top.to_path_buf()), main]
        .into_iter()
        .flatten()
    {
        if !out.iter().any(|o| canon(o) == canon(&p)) {
            out.push(p);
        }
    }
    out
}

/// The durable crons the session `ids` created in any of `places`, each with the folder whose file
/// holds it; an id in two files counts once (the first).
pub fn take_from(places: &[PathBuf], ids: &Ids) -> Vec<(PathBuf, DurableTask)> {
    let mut out: Vec<(PathBuf, DurableTask)> = Vec::new();
    for p in places {
        for t in take_for(p, ids) {
            if !out.iter().any(|(_, o)| o.id == t.id) {
                out.push((p.clone(), t));
            }
        }
    }
    out
}

/// Put `tasks` back into `project`'s file as they were (one whose id is there already is left).
pub fn restore(project: &Path, tasks: &[DurableTask]) -> Result<()> {
    let mut file = load(project)?.unwrap_or_default();
    let mut changed = false;
    for t in tasks {
        if file.tasks.iter().any(|e| id_of(e) == Some(&t.id)) {
            continue;
        }
        file.tasks.push(serde_json::to_value(t)?);
        changed = true;
    }
    if !changed {
        return Ok(());
    }
    save(project, &file)
}

/// Put `tasks` into `project`'s file (an entry with the same id is replaced, others are kept),
/// each with `createdInProject` set to `new_project`.
pub fn write_into(project: &Path, tasks: &[DurableTask], new_project: &Path) -> Result<()> {
    let mut file = load(project)?.unwrap_or_default();
    for t in tasks {
        let mut t = t.clone();
        t.created_in_project = Some(new_project.to_string_lossy().into_owned());
        let v = serde_json::to_value(&t)?;
        match file.tasks.iter().position(|e| id_of(e) == Some(&t.id)) {
            Some(i) => file.tasks[i] = v,
            None => file.tasks.push(v),
        }
    }
    save(project, &file)
}

/// Remove the entries with these ids from `project`'s file (nothing to do when it has none).
pub fn remove_from(project: &Path, ids: &[String]) -> Result<()> {
    let Some(mut file) = load(project)? else {
        return Ok(());
    };
    let before = file.tasks.len();
    file.tasks
        .retain(|t| !id_of(t).is_some_and(|id| ids.iter().any(|i| i == id)));
    if file.tasks.len() == before {
        return Ok(());
    }
    save(project, &file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SID: &str = "8e1b4946-9a00-4707-9744-fc42659b67c7";

    fn only(sid: &str) -> Ids {
        Ids::of(Path::new("/nowhere"), None, sid).unwrap()
    }

    fn entry(id: &str, sid: &str) -> Value {
        json!({
            "id": id,
            "cron": "*/2 * * * *",
            "prompt": "Reply with the single word TOCK",
            "createdAt": 1797666548055u64,
            "recurring": true,
            "maxAgeMs": 2592000000u64,
            "createdBySessionId": sid,
            "createdByPid": 53677,
            "createdByProcStart": "Sat Dec 19 07:47:15 2026",
            "createdInProject": "/Users/me/git/demo",
            "createdUnderSignIn": "none"
        })
    }

    fn put(project: &Path, tasks: Value) {
        std::fs::create_dir_all(project.join(".claude")).unwrap();
        std::fs::write(file_of(project), tasks.to_string()).unwrap();
    }

    fn tasks(project: &Path) -> Vec<Value> {
        let v: Value = serde_json::from_slice(&std::fs::read(file_of(project)).unwrap()).unwrap();
        v["tasks"].as_array().unwrap().clone()
    }

    #[test]
    fn durable_crons_filtered_by_session_and_ids_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        put(
            &src,
            json!({"tasks": [entry("8a662eff", SID), entry("feed0001", "other-session"),
                             entry("feed0002", SID)]}),
        );
        let mine = take_for(&src, &only(SID));
        assert_eq!(
            mine.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["8a662eff", "feed0002"]
        );
        assert_eq!(take_for(&dst, &only(SID)), Vec::new(), "no file, nothing");

        // The target already has one of its own, and a stale copy of a moved one.
        put(
            &dst,
            json!({"tasks": [entry("beef0001", "local"), entry("feed0002", "stale")],
                   "extra": 1}),
        );
        write_into(&dst, &mine, Path::new("/Users/me/code/demo")).unwrap();
        let got = tasks(&dst);
        let ids: Vec<&str> = got.iter().map(|t| t["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["beef0001", "feed0002", "8a662eff"]);
        let moved = &got[2];
        assert_eq!(moved["createdInProject"], "/Users/me/code/demo");
        assert_eq!(moved["createdBySessionId"], SID);
        // Fields this version doesn't name survive.
        assert_eq!(moved["createdUnderSignIn"], "none");
        assert_eq!(moved["maxAgeMs"], 2592000000u64);
        assert_eq!(got[1]["createdBySessionId"], SID, "replaced by id");
        assert_eq!(
            got[0]["createdInProject"], "/Users/me/git/demo",
            "others kept"
        );
        let whole: Value = serde_json::from_slice(&std::fs::read(file_of(&dst)).unwrap()).unwrap();
        assert_eq!(whole["extra"], 1);

        // A folder without the file gets one.
        let fresh = tmp.path().join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        write_into(&fresh, &mine, &fresh).unwrap();
        assert_eq!(tasks(&fresh).len(), 2);

        // The source loses only the moved ones.
        remove_from(&src, &["8a662eff".into(), "feed0002".into()]).unwrap();
        let left = tasks(&src);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0]["id"], "feed0001");
        remove_from(&tmp.path().join("none"), &["x".into()]).unwrap();
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = crate::fleet::git::command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn durable_crons_are_found_in_the_folder_the_top_and_the_main_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("app");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "one"]);
        git(
            &repo,
            &["worktree", "add", "-q", "-b", "w", ".claude/worktrees/w"],
        );
        let top = repo.join(".claude/worktrees/w");
        let cwd = top.join("sub");
        std::fs::create_dir_all(&cwd).unwrap();
        let places = places(&cwd, &top);
        assert_eq!(places, [cwd.clone(), top.clone(), repo.clone()]);
        // In the main checkout's own folder: one place.
        assert_eq!(super::places(&repo, &repo), std::slice::from_ref(&repo));

        put(&cwd, json!({"tasks": [entry("c-cwd", SID)]}));
        put(
            &top,
            json!({"tasks": [entry("c-top", SID), entry("c-cwd", SID)]}),
        );
        put(
            &repo,
            json!({"tasks": [entry("c-main", SID), entry("x", "other")]}),
        );
        let got = take_from(&places, &only(SID));
        let ids: Vec<(&Path, &str)> = got
            .iter()
            .map(|(p, t)| (p.as_path(), t.id.as_str()))
            .collect();
        assert_eq!(
            ids,
            [
                (cwd.as_path(), "c-cwd"),
                (top.as_path(), "c-top"),
                (repo.as_path(), "c-main")
            ]
        );

        // Taken out and put back as they were.
        let main: Vec<DurableTask> = vec![got[2].1.clone()];
        remove_from(&repo, &["c-main".into()]).unwrap();
        assert_eq!(tasks(&repo).len(), 1);
        restore(&repo, &main).unwrap();
        restore(&repo, &main).unwrap();
        let back = tasks(&repo);
        assert_eq!(back.len(), 2);
        assert_eq!(back[1]["createdInProject"], "/Users/me/git/demo");
    }

    #[test]
    fn a_malformed_file_is_not_written_over() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".claude")).unwrap();
        std::fs::write(file_of(tmp.path()), "{not json").unwrap();
        assert!(take_for(tmp.path(), &only(SID)).is_empty());
        assert!(write_into(tmp.path(), &[], tmp.path()).is_err());
        assert!(remove_from(tmp.path(), &["x".into()]).is_err());
        assert_eq!(std::fs::read(file_of(tmp.path())).unwrap(), b"{not json");
    }
}
