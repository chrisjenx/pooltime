use super::*;
use crate::fleet::server::sync::SyncStore;

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: SyncStore,
    homes: [PathBuf; 2],
}

const MACHINES: [&str; 2] = ["laptop", "mini"];

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let store = SyncStore::open(&root.join("server")).unwrap();
    let homes = [root.join("Users/me"), root.join("Users/runner")];
    for h in &homes {
        std::fs::create_dir_all(h.join(".claude-personal")).unwrap();
    }
    Fx {
        _tmp: tmp,
        root,
        store,
        homes,
    }
}

fn engine(f: &Fx, i: usize, seed: bool) -> Engine {
    let home = &f.homes[i];
    let dir = home.join(".claude-personal");
    Engine::new(Ctx {
        profile: "claude-personal".into(),
        claude_json: dir.join(".claude.json"),
        config_dir: dir,
        home: home.clone(),
        machine: MACHINES[i].into(),
        cfg: ShareConfig {
            server: true,
            seed,
            ..Default::default()
        },
        pooltime_bin: Some(home.join("bin/pooltime")),
        state_dir: home.join(".pooltime/fleet"),
    })
    .unwrap()
}

/// One sync pass of `e` against the store.
fn pass(f: &Fx, e: &mut Engine) {
    let local = e.collect();
    let idx = f.store.since(e.profile(), e.since()).unwrap();
    let changes = e.reconcile(&local, idx);
    if !changes.is_empty() {
        let machine = e.ctx.machine.clone();
        let out = f
            .store
            .push(e.profile(), &machine, &changes, crate::util::now_ms())
            .unwrap();
        e.settle(&local, &changes, out);
    }
    e.finish(true, None);
    assert!(e.status.problems.is_empty(), "{:?}", e.status);
}

fn write(p: &Path, t: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, t).unwrap();
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

fn json(p: &Path) -> Value {
    serde_json::from_str(&read(p)).unwrap()
}

/// Every body the server holds for the profile, as text.
fn server_text(f: &Fx) -> String {
    f.store
        .since("claude-personal", 0)
        .unwrap()
        .files
        .iter()
        .map(|x| String::from_utf8_lossy(&rules::decode(&x.body).unwrap()).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn settings(f: &Fx, i: usize) -> PathBuf {
    f.homes[i].join(".claude-personal/settings.json")
}

#[test]
fn settings_travel_without_credentials_secrets_or_the_laptops_pooltime() {
    let f = fx();
    let lh = f.homes[0].display().to_string();
    write(
        &settings(&f, 0),
        &serde_json::json!({
            "theme": "dark",
            "apiKeyHelper": "/bin/lap-helper",
            "env": {
                "ANTHROPIC_BASE_URL": "http://127.0.0.1:3460",
                "ANTHROPIC_AUTH_TOKEN": "lap-key",
                "GH_SECRET": "lap-secret",
                "X": "1"
            },
            "statusLine": {"type": "command", "command": "POOLTIME_HOME=/opt/lap /opt/homebrew/bin/pooltime statusline --wrap claude-personal"},
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": format!("{lh}/.claude-personal/notify.sh")}]}]},
            "enabledPlugins": {"github@claude-plugins-official": true}
        })
        .to_string(),
    );
    write(
        &settings(&f, 1),
        r#"{"theme":"light","env":{"ANTHROPIC_AUTH_TOKEN":"mini-key","GH_SECRET":"mini-secret"}}"#,
    );
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    for e in [&mut a, &mut b] {
        e.set_extra_keys(secret_keys(&["GH_SECRET".into()]));
    }
    pass(&f, &mut a);
    let on_server = server_text(&f);
    for leak in [
        "lap-key",
        "lap-helper",
        "lap-secret",
        "127.0.0.1",
        "/opt/lap",
        "/opt/homebrew",
        &lh,
    ] {
        assert!(!on_server.contains(leak), "{leak} reached the server");
    }
    assert!(on_server.contains(BIN_MARK) && on_server.contains(HOME_MARK));

    pass(&f, &mut b);
    let m = json(&settings(&f, 1));
    assert_eq!(m["theme"], "dark");
    assert_eq!(m["env"]["ANTHROPIC_AUTH_TOKEN"], "mini-key");
    assert_eq!(m["env"]["GH_SECRET"], "mini-secret");
    assert_eq!(m["env"]["X"], "1");
    assert!(m.get("apiKeyHelper").is_none() && m["env"].get("ANTHROPIC_BASE_URL").is_none());
    assert_eq!(
        m["statusLine"]["command"],
        format!(
            "{} statusline --wrap claude-personal",
            f.homes[1].join("bin/pooltime").display()
        )
    );
    assert_eq!(
        m["hooks"]["Stop"][0]["hooks"][0]["command"],
        format!("{}/.claude-personal/notify.sh", f.homes[1].display())
    );
    // The mini's first copy is backed up, not lost.
    assert!(f.homes[1].join(".pooltime/fleet/sync-backup").is_dir());

    // A change on the mini comes back to the laptop, which keeps its own credentials and wrapper.
    let mut m2 = m.clone();
    m2["theme"] = "light".into();
    write(&settings(&f, 1), &m2.to_string());
    pass(&f, &mut b);
    pass(&f, &mut a);
    let l = json(&settings(&f, 0));
    assert_eq!(l["theme"], "light");
    assert_eq!(l["env"]["ANTHROPIC_AUTH_TOKEN"], "lap-key");
    assert_eq!(l["env"]["GH_SECRET"], "lap-secret");
    assert_eq!(l["apiKeyHelper"], "/bin/lap-helper");
    assert_eq!(
        l["statusLine"]["command"],
        format!(
            "{} statusline --wrap claude-personal",
            f.homes[0].join("bin/pooltime").display()
        )
    );
    // Steady state: nothing moves.
    let seq = f.store.since("claude-personal", 0).unwrap().seq;
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(f.store.since("claude-personal", 0).unwrap().seq, seq);
}

#[test]
fn without_pooltime_a_machine_keeps_its_own_status_line() {
    let f = fx();
    write(
        &settings(&f, 0),
        r#"{"statusLine":{"type":"command","command":"/opt/homebrew/bin/pooltime statusline --wrap claude-personal"}}"#,
    );
    write(
        &settings(&f, 1),
        r#"{"statusLine":{"type":"command","command":"echo mine"}}"#,
    );
    let mut a = engine(&f, 0, true);
    let mut b = engine(&f, 1, false);
    b.ctx.pooltime_bin = None;
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(json(&settings(&f, 1))["statusLine"]["command"], "echo mine");
}

#[test]
fn memory_follows_the_repo_wherever_it_is_cloned_and_deletes_spread() {
    let f = fx();
    let (lap, mini) = (&f.homes[0], &f.homes[1]);
    let lap_repo = lap.join("git/personal/app");
    let mini_repo = mini.join("git/app");
    let mem = |h: &Path, r: &Path| memory_dir(&h.join(".claude-personal"), r);
    write(&mem(lap, &lap_repo).join("MEMORY.md"), "- [a](a.md)\n");
    write(
        &mem(lap, &lap_repo).join("a.md"),
        &format!("see {}/x", lap.display()),
    );
    // A repo the mini hasn't got: its memory stays off the mini, and isn't deleted anywhere.
    let other = lap.join("git/personal/other");
    write(&mem(lap, &other).join("MEMORY.md"), "other");
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    let key = "git__github.com__acme__app".to_owned();
    a.set_repo_places(vec![
        RepoPlace {
            path: lap_repo.clone(),
            key: key.clone(),
        },
        RepoPlace {
            path: other.clone(),
            key: "git__github.com__acme__other".into(),
        },
    ]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key,
    }]);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(
        read(&mem(mini, &mini_repo).join("MEMORY.md")),
        "- [a](a.md)\n"
    );
    assert_eq!(
        read(&mem(mini, &mini_repo).join("a.md")),
        format!("see {}/x", mini.display())
    );
    assert!(!mini
        .join(".claude-personal/projects")
        .join("other")
        .exists());

    // Learned on the mini: shows on the laptop.
    write(&mem(mini, &mini_repo).join("b.md"), "from mini");
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!(read(&mem(lap, &lap_repo).join("b.md")), "from mini");

    // Deleted on the laptop: deleted on the mini.
    std::fs::remove_file(mem(lap, &lap_repo).join("a.md")).unwrap();
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert!(!mem(mini, &mini_repo).join("a.md").exists());
    assert_eq!(read(&mem(lap, &other).join("MEMORY.md")), "other");
}

#[test]
fn an_edit_on_both_machines_keeps_the_older_one_as_a_conflict_copy() {
    let f = fx();
    let md = |i: usize| f.homes[i].join(".claude-personal/CLAUDE.md");
    write(&md(0), "v1\n");
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    write(&md(1), "mini edit\n");
    std::thread::sleep(Duration::from_millis(20));
    write(&md(0), "laptop edit\n");
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!(a.status.conflicts.len(), 1, "{:?}", a.status);
    pass(&f, &mut b);
    assert_eq!(read(&md(0)), "laptop edit\n");
    assert_eq!(read(&md(1)), "laptop edit\n");
    let kept = f.store.conflicts("claude-personal");
    assert_eq!(kept.len(), 1, "{kept:?}");
    let copy = f
        .root
        .join("server/sync-conflicts/claude-personal")
        .join(&kept[0]);
    assert_eq!(read(&copy), "mini edit\n");
}

#[test]
fn settings_changed_in_different_places_on_two_machines_merge() {
    let f = fx();
    write(
        &settings(&f, 0),
        r#"{"theme":"dark","model":"opus","permissions":{"allow":["A","B"]}}"#,
    );
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    write(
        &settings(&f, 0),
        r#"{"theme":"light","model":"opus","permissions":{"allow":["A","B","C"]}}"#,
    );
    write(
        &settings(&f, 1),
        r#"{"theme":"dark","model":"sonnet","permissions":{"allow":["B","D"]}}"#,
    );
    pass(&f, &mut b);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert!(f.store.conflicts("claude-personal").is_empty());
    for i in 0..2 {
        let v = json(&settings(&f, i));
        assert_eq!(v["theme"], "light");
        assert_eq!(v["model"], "sonnet");
        assert_eq!(
            v["permissions"]["allow"],
            serde_json::json!(["B", "D", "C"])
        );
    }
}

#[test]
fn user_mcp_servers_merge_into_claude_json_without_local_entries_or_literal_secrets() {
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    write(
        &cj(0),
        &serde_json::json!({
            "numStartups": 5,
            "projects": {"/Users/me/x": {"allowedTools": []}},
            "mcpServers": {
                "pooltime": {"type": "http", "url": "http://127.0.0.1:3460/mcp", "headers": {"Authorization": "Bearer lap-mcp"}},
                "devserver": {"type": "http", "url": "http://localhost:9000/mcp"},
                "context7": {"command": "npx", "args": ["-y", "@upstash/context7-mcp"]},
                "withkey": {"command": "npx", "args": ["-y", "some-mcp", "--api-key", "lap-argkey"]},
                "withkey2": {"command": "some-mcp --token=lap-cmdkey"},
                "urlkey": {"type": "http", "url": "https://mcp.example.com/mcp?apikey=lap-urlkey"},
                "refkey": {"command": "npx", "args": ["some-mcp", "--api-key", "${SOME_KEY}"]},
                "api": {"type": "http", "url": "https://api.example.com/mcp",
                        "headers": {"Authorization": "Bearer ${API_TOKEN}", "X-Key": "lap-literal"}}
            }
        })
        .to_string(),
    );
    write(
        &cj(1),
        &serde_json::json!({
            "numStartups": 1,
            "userID": "mini-id",
            "mcpServers": {
                "pooltime": {"type": "http", "url": "http://127.0.0.1:3460/mcp", "headers": {"Authorization": "Bearer mini-mcp"}}
            }
        })
        .to_string(),
    );
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    let on_server = server_text(&f);
    for leak in [
        "lap-mcp",
        "lap-literal",
        "127.0.0.1",
        "localhost",
        "numStartups",
    ] {
        assert!(!on_server.contains(leak), "{leak} reached the server");
    }
    pass(&f, &mut b);
    let m = json(&cj(1));
    assert_eq!(m["numStartups"], 1);
    assert_eq!(m["userID"], "mini-id");
    assert!(m.get("projects").is_none());
    let s = &m["mcpServers"];
    assert_eq!(s["pooltime"]["headers"]["Authorization"], "Bearer mini-mcp");
    assert_eq!(s["context7"]["command"], "npx");
    assert_eq!(s["api"]["headers"]["Authorization"], "Bearer ${API_TOKEN}");
    assert!(s["api"]["headers"].get("X-Key").is_none());
    assert!(s.get("devserver").is_none());
    for local in ["withkey", "withkey2", "urlkey"] {
        assert!(s.get(local).is_none(), "{local} stays on the laptop");
    }
    assert_eq!(s["refkey"]["args"][2], "${SOME_KEY}");

    // Removed on the mini: removed on the laptop, whose literal header and own entries stay.
    let mut m2 = m.clone();
    m2["mcpServers"]
        .as_object_mut()
        .unwrap()
        .shift_remove("context7");
    write(&cj(1), &m2.to_string());
    pass(&f, &mut b);
    pass(&f, &mut a);
    let l = json(&cj(0));
    let s = &l["mcpServers"];
    assert!(s.get("context7").is_none(), "{s}");
    assert_eq!(s["api"]["headers"]["X-Key"], "lap-literal");
    assert_eq!(s["pooltime"]["headers"]["Authorization"], "Bearer lap-mcp");
    assert_eq!(s["devserver"]["url"], "http://localhost:9000/mcp");
    assert_eq!(s["withkey"]["args"][3], "lap-argkey");
    assert_eq!(l["numStartups"], 5);
}

#[test]
fn skills_sync_file_by_file_with_the_exec_bit_and_plugin_marketplaces_are_published() {
    let f = fx();
    let c0 = f.homes[0].join(".claude-personal");
    write(&c0.join("skills/tidy/SKILL.md"), "tidy");
    write(&c0.join("skills/tidy/run.sh"), "#!/bin/sh\n");
    let mut p = std::fs::metadata(c0.join("skills/tidy/run.sh"))
        .unwrap()
        .permissions();
    p.set_mode(0o755);
    std::fs::set_permissions(c0.join("skills/tidy/run.sh"), p).unwrap();
    write(&c0.join("skills/.DS_Store"), "junk");
    write(
        &c0.join("plugins/known_marketplaces.json"),
        r#"{"acme":{"source":{"source":"github","repo":"acme/plugins"},"installLocation":"/Users/me/x","lastUpdated":"t"}}"#,
    );
    let c1 = f.homes[1].join(".claude-personal");
    write(&c1.join("skills/mine/SKILL.md"), "mini only");
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!(read(&c1.join("skills/tidy/SKILL.md")), "tidy");
    let mode = std::fs::metadata(c1.join("skills/tidy/run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(mode & 0o100, 0, "exec bit kept");
    assert!(!c1.join("skills/.DS_Store").exists());
    assert_eq!(read(&c0.join("skills/mine/SKILL.md")), "mini only");
    // The laptop's marketplaces reach the mini's cache without install paths.
    let cache = cache_dir(&f.homes[1].join(".pooltime/fleet"), "claude-personal");
    assert_eq!(
        market_source(&c1, &cache, "acme").as_deref(),
        Some("acme/plugins")
    );
    assert!(!server_text(&f).contains("installLocation"));
}

#[test]
fn secrets_are_written_as_env_and_removed_when_the_server_drops_them() {
    let f = fx();
    let s = settings(&f, 1);
    let state = f.homes[1].join(".pooltime/fleet");
    write(&s, r#"{"env":{"OTHER":"1"},"theme":"dark"}"#);
    let mut secrets = BTreeMap::new();
    secrets.insert("GH_TOKEN".to_owned(), "v1".to_owned());
    secrets.insert("ANTHROPIC_AUTH_TOKEN".to_owned(), "never".to_owned());
    let names = apply_secrets(&s, &state, "claude-personal", &secrets).unwrap();
    assert_eq!(names, ["GH_TOKEN"]);
    let v = json(&s);
    assert_eq!(v["env"]["GH_TOKEN"], "v1");
    assert!(v["env"].get("ANTHROPIC_AUTH_TOKEN").is_none());
    assert_eq!(written_secrets(&state, "claude-personal"), ["GH_TOKEN"]);
    // Only names are remembered.
    let kept = read(&state.join("secrets-claude-personal.json"));
    assert!(!kept.contains("v1"));
    apply_secrets(&s, &state, "claude-personal", &BTreeMap::new()).unwrap();
    let v = json(&s);
    assert!(v["env"].get("GH_TOKEN").is_none());
    assert_eq!(v["env"]["OTHER"], "1");
}

#[test]
fn remotes_normalise_to_one_identity() {
    for url in [
        "git@github.com:Acme/App.git",
        "ssh://git@github.com/Acme/App",
        "https://github.com/Acme/App.git",
        "https://user@GitHub.com/Acme/App/",
        "ssh://git@github.com:22/Acme/App.git",
    ] {
        assert_eq!(
            normalize_remote(url).as_deref(),
            Some("github.com/Acme/App"),
            "{url}"
        );
    }
    assert_eq!(normalize_remote("/local/path"), None);
    assert_eq!(normalize_remote("https://h/../x"), None);
    let roots = [PathBuf::from("/Users/me/git")];
    assert_eq!(
        path_key(Path::new("/Users/me/git"), &roots).as_deref(),
        Some("path__.")
    );
    assert_eq!(
        path_key(Path::new("/Users/me/git/notes/a"), &roots).as_deref(),
        Some("path__notes__a")
    );
    assert_eq!(path_key(Path::new("/elsewhere"), &roots), None);
}

#[test]
fn a_repo_and_a_plain_folder_get_keys_from_git_or_their_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        assert!(crate::fleet::git::git(&repo, args)
            .unwrap()
            .status
            .success());
    };
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", "git@github.com:acme/app.git"]);
    let roots = [root.clone()];
    assert_eq!(
        repo_key(&repo, &roots).as_deref(),
        Some("git__github.com__acme__app")
    );
    // A folder inside the repo is not the repo.
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    assert_eq!(
        repo_key(&repo.join("sub"), &roots).as_deref(),
        Some("path__app__sub")
    );
    assert_eq!(repo_key(&root, &roots).as_deref(), Some("path__."));
}

#[test]
fn memory_folders_use_claude_codes_slug() {
    let c = Path::new("/c");
    assert_eq!(
        memory_dir(c, Path::new("/Users/me/git/my_app.v2")),
        Path::new("/c/projects/-Users-me-git-my-app-v2/memory")
    );
}

#[test]
fn marketplace_sources_from_other_machines_are_checked() {
    let ok = |v: Value| market_source_arg(&v);
    assert_eq!(
        ok(serde_json::json!({"source":"github","repo":"acme/plugins"})).as_deref(),
        Some("acme/plugins")
    );
    assert_eq!(
        ok(serde_json::json!({"source":"git","url":"https://git.example.com/p.git"})).as_deref(),
        Some("https://git.example.com/p.git")
    );
    for bad in [
        serde_json::json!({"source":"github","repo":"--evil"}),
        serde_json::json!({"source":"github","repo":"a b/c"}),
        serde_json::json!({"source":"git","url":"file:///etc"}),
        serde_json::json!({"source":"directory","path":"/x"}),
    ] {
        assert_eq!(ok(bad.clone()), None, "{bad}");
    }
}

#[test]
fn memory_of_a_repo_cloned_later_still_arrives() {
    let f = fx();
    let (lap, mini) = (&f.homes[0], &f.homes[1]);
    let lap_repo = lap.join("git/app");
    let mini_repo = mini.join("work/app");
    let mem = |h: &Path, r: &Path| memory_dir(&h.join(".claude-personal"), r);
    write(&mem(lap, &lap_repo).join("MEMORY.md"), "index");
    let key = "git__example.com__acme__app".to_owned();
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo,
        key: key.clone(),
    }]);
    pass(&f, &mut a);
    // The mini syncs before it has the repo, and again after cloning it.
    pass(&f, &mut b);
    pass(&f, &mut b);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key,
    }]);
    pass(&f, &mut b);
    assert_eq!(read(&mem(mini, &mini_repo).join("MEMORY.md")), "index");
}
