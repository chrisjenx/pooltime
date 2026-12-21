//! The git ways on one machine: local bare repos for the remote, and an `ssh` stand-in that runs
//! the command here as the other machine's SSH server would.

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::fleet::proto::{GitPlan, MoveSide, MoveStep};

const SID: &str = "d71e0001-1111-4222-8333-444455556666";
const ID: &str = "m0123456789abcdef";

/// An `ssh` for tests: logs its words, skips its options and the host, runs the command here.
pub(crate) const FAKE_SSH: &str = r#"#!/bin/sh
echo "$*" >> "$SSH_LOG"
while [ $# -gt 0 ]; do
  case "$1" in
    -F|-o|-l|-p) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) break ;;
  esac
done
shift
exec sh -c "$*"
"#;

pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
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
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(p: &Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn exe(p: &Path, body: &str) {
    write(p, body);
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// `s` quoted for `sh`.
fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A script that checks it was run as `pooltime agent move-git <action> …` and runs `cmd` as
/// the agent would (its environment too).
pub(crate) fn served_by(cmd: &std::process::Command, action: &str) -> String {
    let mut s = format!(
        "#!/bin/sh\n[ \"$1 $2 $3\" = \"agent move-git {action}\" ] || {{ echo \"odd command: $*\" >&2; exit 2; }}\n"
    );
    for (k, v) in cmd.get_envs() {
        let k = k.to_string_lossy();
        match v {
            Some(v) => s.push_str(&format!("export {k}={}\n", sq(&v.to_string_lossy()))),
            None => s.push_str(&format!("unset {k}\n")),
        }
    }
    s.push_str("exec ");
    s.push_str(&sq(&cmd.get_program().to_string_lossy()));
    for a in cmd.get_args() {
        s.push(' ');
        s.push_str(&sq(&a.to_string_lossy()));
    }
    s.push('\n');
    s
}

/// A source's checkout and a target's clone of one bare origin.
struct Two {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    origin: PathBuf,
    /// The source's main checkout.
    src: PathBuf,
    /// The session's worktree on the source.
    wt: PathBuf,
    tgt: PathBuf,
    src_state: PathBuf,
    tgt_state: PathBuf,
}

impl Two {
    fn new() -> Two {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let origin = root.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare"]);
        let src = root.join("laptop/app");
        std::fs::create_dir_all(&src).unwrap();
        git(&src, &["init", "-q"]);
        write(&src.join("README.md"), "hello\n");
        write(&src.join(".gitignore"), ".claude/worktrees/\n");
        git(&src, &["add", "-A"]);
        git(&src, &["commit", "-qm", "one"]);
        git(&src, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&src, &["push", "-q", "origin", "main"]);
        git(&src, &["fetch", "-q", "origin"]);
        git(
            &src,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat",
                ".claude/worktrees/feat",
            ],
        );
        let wt = src.join(".claude/worktrees/feat");
        write(&wt.join("src/lib.rs"), "fn a() {}\n");
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-qm", "unpushed"]);
        let tgt = root.join("mini/app");
        std::fs::create_dir_all(tgt.parent().unwrap()).unwrap();
        git(
            &root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                tgt.to_str().unwrap(),
            ],
        );
        Two {
            _tmp: tmp,
            src_state: root.join("laptop-state"),
            tgt_state: root.join("mini-state"),
            root,
            origin,
            src,
            wt,
            tgt,
        }
    }

    /// The session's work in progress, captured and pinned as a source does for move [`ID`].
    fn pinned(&self, dirty: bool) -> CodeState {
        if dirty {
            write(&self.wt.join("README.md"), "hello, moved\n");
        }
        let mut code = super::super::git::capture(&self.wt, &self.wt, ID, SID).unwrap();
        super::super::git::pin(&mut code, ID, SID).unwrap();
        code
    }

    /// The source's record of move [`ID`], waiting for its commits to be fetched.
    fn source_record(&self, code: &CodeState, step: MoveStep) {
        let mut rec = record::AgentMove::new(ID, SID, MoveSide::Source, "mini-1");
        rec.step = step;
        rec.workdir = Some(self.wt.clone());
        rec.code = Some(code.clone());
        rec.git = Some(GitPlan {
            way: GitWay::Fetch,
            repo: Some("app".into()),
        });
        record::save(&self.src_state.join(DIR), &rec).unwrap();
    }

    /// An `ssh` stand-in reaching "the other machine" whose `pooltime` is `pooltime`.
    fn ssh(&self, pooltime: &str) -> GitSsh {
        let bin = self.root.join("fake-bin");
        exe(&bin.join("ssh"), FAKE_SSH);
        exe(&bin.join("pooltime"), pooltime);
        GitSsh {
            command: bin.join("ssh").display().to_string(),
            alias: "laptop.pooltime".into(),
            env: vec![
                (
                    "POOLTIME_BIN".into(),
                    bin.join("pooltime").display().to_string(),
                ),
                ("SSH_LOG".into(), bin.join("ssh.log").display().to_string()),
            ],
        }
    }

    fn ssh_log(&self) -> String {
        std::fs::read_to_string(self.root.join("fake-bin/ssh.log")).unwrap_or_default()
    }
}

fn refs(repo: &Path, prefix: &str) -> Vec<String> {
    git(repo, &["for-each-ref", "--format=%(refname)", prefix])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn has_commit(repo: &Path, c: &str) -> bool {
    has(repo, c)
}

#[test]
fn a_clean_tree_is_pinned_at_head_and_bundles_nothing() {
    let t = Two::new();
    let code = t.pinned(false);
    assert_eq!(code.wip, None);
    let pinned = format!("refs/pooltime/moving/{SID}/{ID}");
    assert_eq!(code.wip_ref.as_deref(), Some(pinned.as_str()));
    assert_eq!(git(&t.wt, &["rev-parse", &pinned]), code.head);
    let out = t.root.join("wip.bundle");
    assert!(!super::super::git::bundle_wip(&code, &out).unwrap());
    assert!(!out.exists());
}

#[test]
fn a_dirty_tree_bundles_only_its_work_in_progress() {
    let t = Two::new();
    let code = t.pinned(true);
    let wip = code.wip.clone().unwrap();
    let out = t.root.join("wip.bundle");
    assert!(super::super::git::bundle_wip(&code, &out).unwrap());
    // The bundle needs HEAD (it carries only the WIP commit).
    let verify = crate::fleet::git::command()
        .arg("-C")
        .arg(&t.tgt)
        .args(["bundle", "verify", "-q", out.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!verify.status.success(), "HEAD is not on the target yet");
    let heads = git(&t.src, &["bundle", "list-heads", out.to_str().unwrap()]);
    assert_eq!(heads.lines().count(), 1, "{heads}");
    assert!(heads.starts_with(&wip), "{heads}");
}

#[tokio::test]
async fn the_target_fetches_only_the_pinned_ref_and_the_branch_from_the_source() {
    let t = Two::new();
    let code = t.pinned(true);
    t.source_record(&code, MoveStep::Uploaded);
    // A ref the target must never get.
    git(&t.src, &["branch", "secret", "main"]);
    let serve = upload_pack(&t.src_state, ID).unwrap();
    let ssh = t.ssh(&served_by(&serve, UPLOAD_PACK));
    fetch_from_source(
        &ssh,
        &t.tgt,
        ID,
        code.wip_ref.as_deref().unwrap(),
        code.branch.as_deref(),
    )
    .await
    .unwrap();
    let wip = code.wip.clone().unwrap();
    assert_eq!(git(&t.tgt, &["rev-parse", &incoming_head(ID)]), wip);
    assert_eq!(
        git(
            &t.tgt,
            &["rev-parse", &format!("{}heads/feat", incoming_prefix(ID))]
        ),
        code.head
    );
    assert_eq!(refs(&t.tgt, &incoming_prefix(ID)).len(), 2);
    assert!(refs(&t.tgt, "refs/heads/")
        .iter()
        .all(|r| r == "refs/heads/main"));
    let log = t.ssh_log();
    assert!(log.contains("laptop.pooltime"), "{log}");
    assert!(
        log.contains(&format!("agent move-git upload-pack '{ID}'")),
        "{log}"
    );

    // Asking for any other ref: not served.
    let mut other = over_ssh(&ssh, &t.tgt);
    other
        .args(["fetch", "-q", "--no-tags", "--no-write-fetch-head"])
        .arg(format!("--upload-pack={}", served(UPLOAD_PACK)))
        .arg(format!("laptop.pooltime:{ID}"))
        .arg("+refs/heads/secret:refs/stolen");
    let e = finish(other, "a fetch", PROBE_TIMEOUT).await.unwrap_err();
    assert!(
        format!("{e:#}").contains("couldn't find remote ref"),
        "{e:#}"
    );
    assert!(refs(&t.tgt, "refs/stolen").is_empty());
}

#[test]
fn the_source_serves_only_a_move_it_waits_on() {
    let t = Two::new();
    let code = t.pinned(false);
    // No record, an odd id.
    assert!(upload_pack(&t.src_state, ID).is_err());
    assert!(upload_pack(&t.src_state, "../etc").is_err());
    // Not yet packed, or over.
    for step in [MoveStep::Packing, MoveStep::Done, MoveStep::Aborted] {
        t.source_record(&code, step);
        let e = upload_pack(&t.src_state, ID).unwrap_err();
        assert!(format!("{e}").contains("not waiting"), "{e}");
    }
    // Its pinned ref gone (the move was given up meanwhile).
    t.source_record(&code, MoveStep::Uploaded);
    assert!(upload_pack(&t.src_state, ID).is_ok());
    git(
        &t.wt,
        &["update-ref", "-d", code.wip_ref.as_deref().unwrap()],
    );
    assert!(upload_pack(&t.src_state, ID).is_err());
    // A target's record of the move.
    let mut rec = record::AgentMove::new(ID, SID, MoveSide::Target, "laptop");
    rec.step = MoveStep::Unpacking;
    record::save(&t.src_state.join(DIR), &rec).unwrap();
    assert!(upload_pack(&t.src_state, ID).is_err());
}

#[tokio::test]
async fn the_source_pushes_only_into_the_moves_own_refs_on_the_target() {
    let t = Two::new();
    let code = t.pinned(true);
    let repos = BTreeMap::from([("app".to_owned(), t.tgt.display().to_string())]);
    let serve = receive_pack(&t.tgt_state, &repos, "app", ID).unwrap();
    let ssh = t.ssh(&served_by(&serve, RECEIVE_PACK));
    push_to_target(&ssh, &t.wt, ID, code.wip_ref.as_deref().unwrap(), "app")
        .await
        .unwrap();
    let wip = code.wip.clone().unwrap();
    assert_eq!(git(&t.tgt, &["rev-parse", &incoming_head(ID)]), wip);
    let log = t.ssh_log();
    assert!(
        log.contains(&format!("agent move-git receive-pack --repo app '{ID}'")),
        "{log}"
    );
    // The repo is noted for the undo.
    let mark = t.tgt_state.join(DIR).join(format!("{ID}.{MARK}"));
    assert!(mark.is_file());

    // Any other ref is refused by the move's hook.
    let mut other = over_ssh(&ssh, &t.wt);
    other
        .args(["push", "-q", "--no-verify"])
        .arg(format!(
            "--receive-pack={} --repo app",
            served(RECEIVE_PACK)
        ))
        .arg(format!("laptop.pooltime:{ID}"))
        .arg("HEAD:refs/heads/other");
    let e = finish(other, "a push", PROBE_TIMEOUT).await.unwrap_err();
    assert!(format!("{e:#}").contains("failed to push"), "{e:#}");
    assert!(refs(&t.tgt, "refs/heads/other").is_empty());
    // While another of the move's own goes in (so it was the hook that said no).
    let mut own = over_ssh(&ssh, &t.wt);
    own.args(["push", "-q", "--no-verify"])
        .arg(format!(
            "--receive-pack={} --repo app",
            served(RECEIVE_PACK)
        ))
        .arg(format!("laptop.pooltime:{ID}"))
        .arg(format!("HEAD:{}other", incoming_prefix(ID)));
    finish(own, "a push", PROBE_TIMEOUT).await.unwrap();

    // Given up before the target heard of it: the refs, the note and the hook go.
    forget_push(&t.tgt_state, ID, true);
    assert!(refs(&t.tgt, &incoming_prefix(ID)).is_empty());
    assert!(!mark.exists());
    assert!(!t.tgt_state.join(DIR).join(format!("{ID}.{HOOKS}")).exists());
}

#[test]
fn the_target_takes_a_push_only_for_a_move_it_has_not_heard_of_into_a_repo_it_has() {
    let t = Two::new();
    let repos = BTreeMap::from([("app".to_owned(), t.tgt.display().to_string())]);
    assert!(receive_pack(&t.tgt_state, &repos, "other", ID).is_err());
    assert!(receive_pack(&t.tgt_state, &repos, "app; rm -rf ~", ID).is_err());
    assert!(receive_pack(&t.tgt_state, &repos, "app", "../x").is_err());
    let rec = record::AgentMove::new(ID, SID, MoveSide::Target, "laptop");
    record::save(&t.tgt_state.join(DIR), &rec).unwrap();
    let e = receive_pack(&t.tgt_state, &repos, "app", ID).unwrap_err();
    assert!(format!("{e}").contains("heard of move"), "{e}");
}

#[test]
fn an_orphan_push_goes_after_a_day() {
    let t = Two::new();
    let repos = BTreeMap::from([("app".to_owned(), t.tgt.display().to_string())]);
    receive_pack(&t.tgt_state, &repos, "app", ID).unwrap();
    let head = git(&t.tgt, &["rev-parse", "HEAD"]);
    git(&t.tgt, &["update-ref", &incoming_head(ID), &head]);
    let now = std::time::SystemTime::now();
    let day = Duration::from_secs(24 * 3600);
    orphan_pushes(&t.tgt_state, &|_| false, day, now);
    assert_eq!(refs(&t.tgt, &incoming_prefix(ID)).len(), 1, "too young");
    orphan_pushes(&t.tgt_state, &|_| true, day, now + 2 * day);
    assert_eq!(refs(&t.tgt, &incoming_prefix(ID)).len(), 1, "held");
    orphan_pushes(&t.tgt_state, &|_| false, day, now + 2 * day);
    assert!(refs(&t.tgt, &incoming_prefix(ID)).is_empty());
}

#[test]
fn the_remote_gets_commits_only_on_the_moves_own_branch_and_never_the_wip() {
    let t = Two::new();
    let code = t.pinned(true);
    assert!(!on_remote(&t.wt, &code.head, "origin"));
    push_dry_run(&t.wt, "origin", &code.head, ID).unwrap();
    // A dry run pushes nothing.
    assert!(refs(&t.origin, "refs/heads/pooltime/").is_empty());
    push_temp(&t.src_state, &t.wt, "origin", &code.head, ID).unwrap();
    let branch = format!("refs/heads/pooltime/move/{ID}");
    assert_eq!(git(&t.origin, &["rev-parse", &branch]), code.head);
    // Commits only: the WIP commit is not there, nor any other branch of the session.
    assert!(!has_commit(&t.origin, code.wip.as_deref().unwrap()));
    assert_eq!(
        refs(&t.origin, "refs/heads/"),
        ["refs/heads/main".to_owned(), branch.clone()]
    );
    // The temporary branch alone doesn't count as the commit being on the remote.
    git(&t.wt, &["fetch", "-q", "origin"]);
    assert!(!on_remote(&t.wt, &code.head, "origin"));

    // A sweep deletes only the branches of moves that are over.
    assert_eq!(sweep(&t.src_state, &|_| false), 0);
    assert_eq!(refs(&t.origin, &branch).len(), 1);
    assert_eq!(sweep(&t.src_state, &|id| id == ID), 1);
    assert!(refs(&t.origin, &branch).is_empty());
    assert!(!t.src_state.join(DIR).join(LEDGER).exists());
    // Deleting one that is gone already is done too.
    delete_temp(&t.wt, "origin", ID).unwrap();
}

#[test]
fn a_commit_on_the_remote_needs_no_push_and_a_remote_that_takes_none_is_said() {
    let t = Two::new();
    let code = t.pinned(false);
    git(&t.wt, &["push", "-q", "origin", "feat"]);
    git(&t.wt, &["fetch", "-q", "origin"]);
    assert!(on_remote(&t.wt, &code.head, "origin"));
    // No such remote: no push, said.
    assert!(!on_remote(&t.wt, &code.head, "elsewhere"));
    let e = push_dry_run(&t.wt, "elsewhere", &code.head, ID).unwrap_err();
    assert!(format!("{e:#}").starts_with("git push failed"), "{e:#}");
    assert!(push_temp(&t.src_state, &t.wt, "elsewhere", &code.head, ID).is_err());
    // Noted all the same; the sweep keeps it while it can't be deleted.
    assert_eq!(sweep(&t.src_state, &|_| true), 0);
}

#[tokio::test]
async fn the_source_falls_back_to_the_remote_and_says_why() {
    let t = Two::new();
    let code = t.pinned(true);
    let plan = GitPlan {
        way: GitWay::Push,
        repo: Some("app".into()),
    };
    // No ssh here: pushed to the remote instead.
    let dir = t.root.join("ssh-dir");
    let note = send(None, &dir, &t.src_state, "mini-1", ID, &code, &t.wt, &plan)
        .await
        .unwrap();
    assert!(
        note.starts_with("commits pushed to a temporary branch"),
        "{note}"
    );
    assert!(note.contains("ssh is not set up here"), "{note}");
    assert_eq!(
        git(
            &t.origin,
            &["rev-parse", &format!("refs/heads/pooltime/move/{ID}")]
        ),
        code.head
    );
    // The fetch way leaves it to the target.
    let fetch = GitPlan {
        way: GitWay::Fetch,
        repo: None,
    };
    let note = send(None, &dir, &t.src_state, "mini-1", ID, &code, &t.wt, &fetch)
        .await
        .unwrap();
    assert_eq!(note, "mini-1 fetches the commits from here over ssh");
    // No remote to take it either: an error (the pack's bundle carries them then).
    git(
        &t.wt,
        &[
            "remote",
            "set-url",
            "origin",
            t.root.join("gone.git").to_str().unwrap(),
        ],
    );
    git(&t.wt, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let remote = GitPlan {
        way: GitWay::Remote,
        repo: None,
    };
    assert!(send(
        None,
        &dir,
        &t.src_state,
        "mini-1",
        ID,
        &code,
        &t.wt,
        &remote
    )
    .await
    .is_err());
}

#[tokio::test]
async fn the_target_brings_the_commits_from_the_remote_and_deletes_the_branch() {
    let t = Two::new();
    let code = t.pinned(false);
    push_temp(&t.src_state, &t.wt, "origin", &code.head, ID).unwrap();
    let dir = t.root.join("ssh-dir");
    let b = Bring {
        repo: &t.tgt,
        move_id: ID,
        code: &code,
        way: GitWay::Remote,
        from: "laptop",
        ssh_dir: &dir,
    };
    let how = bring(&b, None).await.unwrap();
    assert_eq!(how, "fetched from the git remote's temporary branch");
    assert!(has_commit(&t.tgt, &code.head));
    assert_eq!(git(&t.tgt, &["rev-parse", &incoming_head(ID)]), code.head);
    // Deleted after the verified fetch.
    assert!(refs(&t.origin, "refs/heads/pooltime/").is_empty());
    // Again (an agent restart): here already.
    assert_eq!(
        bring(&b, None).await.unwrap(),
        "the commits were here already"
    );
}

#[tokio::test]
async fn the_target_fetches_from_the_source_first_and_says_when_nothing_came() {
    let t = Two::new();
    let code = t.pinned(true);
    t.source_record(&code, MoveStep::Uploaded);
    let dir = t.root.join("ssh-dir");
    // No ssh here, and the commit is on no remote: nothing comes.
    let b = Bring {
        repo: &t.tgt,
        move_id: ID,
        code: &code,
        way: GitWay::Fetch,
        from: "laptop",
        ssh_dir: &dir,
    };
    let e = bring(&b, None).await.unwrap_err();
    let said = format!("{e:#}");
    assert!(
        said.starts_with("the session's commits did not come"),
        "{said}"
    );
    assert!(said.contains("ssh is not set up here"), "{said}");
    assert!(!has_commit(&t.tgt, &code.head));
}

#[test]
fn the_check_says_which_way_the_commits_go() {
    let both = GitRoutes {
        fetch: true,
        push: true,
    };
    let ok: Result<(), String> = Ok(());
    let refused: Result<(), String> = Err("ssh failed (exit 255)".into());
    let survey = |push: Option<bool>, on: bool, dry: Option<bool>| GitSurvey {
        push_ssh: push,
        on_remote: on,
        remote_push: dry,
        why: Vec::new(),
    };
    let f = way_finding(
        "laptop",
        "mini-1",
        both,
        Some(&ok),
        Some(&survey(None, false, None)),
    );
    assert_eq!((f.way, f.blocking), (Some(GitWay::Fetch), false));
    assert_eq!(f.kind, CheckKind::GitPath);
    assert!(f
        .text
        .contains("mini-1 fetches the session's commits from laptop over ssh"));

    let f = way_finding(
        "laptop",
        "mini-1",
        both,
        Some(&refused),
        Some(&survey(Some(true), false, None)),
    );
    assert_eq!(f.way, Some(GitWay::Push));
    assert!(
        f.text.contains("mini-1 can't reach laptop over ssh"),
        "{}",
        f.text
    );

    let none = GitRoutes::default();
    let f = way_finding(
        "laptop",
        "mini-1",
        none,
        None,
        Some(&survey(None, true, None)),
    );
    assert_eq!(f.way, Some(GitWay::Remote));
    assert!(f.text.contains("on the git remote already"), "{}", f.text);

    let f = way_finding(
        "laptop",
        "mini-1",
        none,
        None,
        Some(&survey(None, false, Some(true))),
    );
    assert_eq!((f.way, f.blocking), (Some(GitWay::Remote), false));
    assert!(f.text.contains("temporary branch"), "{}", f.text);

    // Nothing works and the commit is on no remote: refused, saying why.
    let mut s = survey(Some(false), false, Some(false));
    s.why
        .push("the git remote takes no push from laptop: denied".into());
    let f = way_finding("laptop", "mini-1", both, Some(&refused), Some(&s));
    assert!(f.blocking && f.way.is_none(), "{f:?}");
    assert!(
        f.text.contains("no way for the session's commits"),
        "{}",
        f.text
    );
    assert!(f.text.contains("denied"), "{}", f.text);

    // The source could not say: a note, the server's default way then.
    let f = way_finding("laptop", "mini-1", both, Some(&refused), None);
    assert!(!f.blocking && f.way.is_none(), "{f:?}");
}

#[test]
fn names_are_checked() {
    assert_eq!(temp_branch(ID), format!("pooltime/move/{ID}"));
    for good in ["app", "my-app.v2", "a_b"] {
        assert!(plain_repo_name(good), "{good}");
    }
    for bad in ["", "-x", "a b", "a;b", "a/b", "$(x)"] {
        assert!(!plain_repo_name(bad), "{bad}");
    }
    assert!(checked_pin(&format!("refs/pooltime/moving/{SID}/{ID}"), ID).is_ok());
    for bad in [
        "refs/heads/main".to_owned(),
        format!("refs/pooltime/moving/{SID}/m1111111111111111"),
        format!("refs/pooltime/moving/../{ID}"),
    ] {
        assert!(checked_pin(&bad, ID).is_err(), "{bad}");
    }
}

#[test]
fn the_probe_says_ok() {
    assert!(probe_line().unwrap().starts_with(PROBE_OK));
}
