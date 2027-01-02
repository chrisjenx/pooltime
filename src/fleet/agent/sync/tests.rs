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
        snapshot: Some(home.join(".pooltime/run/profiles/claude-personal.json")),
    })
    .unwrap()
}

/// One sync pass of `e` against the store.
fn pass(f: &Fx, e: &mut Engine) {
    let local = e.collect();
    let idx = f.store.since(e.profile(), e.since(), 0).unwrap();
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
        .since("claude-personal", 0, 0)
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
    let seq = f.store.since("claude-personal", 0, 0).unwrap().seq;
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(f.store.since("claude-personal", 0, 0).unwrap().seq, seq);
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
    let lap_repo = lap.join("git/app");
    let mini_repo = mini.join("git/app");
    let mem = |h: &Path, r: &Path| memory_dir(&h.join(".claude-personal"), r);
    write(&mem(lap, &lap_repo).join("MEMORY.md"), "- [a](a.md)\n");
    write(
        &mem(lap, &lap_repo).join("a.md"),
        &format!("see {}/x", lap.display()),
    );
    // A repo the mini hasn't got: its memory stays off the mini, and isn't deleted anywhere.
    let other = lap.join("git/other");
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
fn closing_claude_codes_diff_panel_on_one_machine_keeps_it_closed_on_the_others() {
    // Claude Code opens its diff panel by itself (in a terminal 144 columns wide or more) until
    // the person closes it; it keeps that choice in the diff mod's own store file.
    let f = fx();
    let c0 = f.homes[0].join(".claude-personal");
    let c1 = f.homes[1].join(".claude-personal");
    let diff = "plugins/store/cc-plugin-diff_builtin-3903e77c01b1.json";
    let other = "plugins/store/cc-plugin-agents-md_builtin-b049b47b3618.json";
    write(&c0.join(diff), "{\n  \"open\": false\n}");
    write(&c0.join(other), r#"{"usage-rows-queued":"laptop only"}"#);
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(json(&c1.join(diff)), serde_json::json!({"open": false}));
    // Other mods' stores hold this machine's own state.
    assert!(!c1.join(other).exists());
    assert!(!server_text(&f).contains("laptop only"));

    // Opened again with `/diff` on the mini: the laptop follows.
    write(&c1.join(diff), "{\n  \"open\": true\n}");
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!(json(&c0.join(diff)), serde_json::json!({"open": true}));
}

#[test]
fn only_the_diff_mods_own_store_counts_as_its_store() {
    assert!(diff_store(
        "plugins/store/cc-plugin-diff_builtin-3903e77c01b1.json"
    ));
    for rel in [
        "plugins/store/cc-plugin-diff_builtin-.json",
        "plugins/store/cc-plugin-diff_builtin-abc.json.tmp",
        "plugins/store/cc-plugin-diff_builtin-a/b.json",
        "plugins/store/cc-plugin-diff_builtin-...json",
        "plugins/store/cc-plugin-agents-md_builtin-b049b47b3618.json",
        "plugins/cc-plugin-diff_builtin-3903e77c01b1.json",
        "plugins/storex/cc-plugin-diff_builtin-3903e77c01b1.json",
    ] {
        assert!(!diff_store(rel), "{rel}");
    }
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
    ] {
        assert_eq!(
            normalize_remote(url).as_deref(),
            Some("github.com/acme/app"),
            "{url}"
        );
    }
    // A port is part of the identity: another server on the same host is another repo.
    assert_eq!(
        normalize_remote("ssh://git@git.example.com:2222/Acme/App.git").as_deref(),
        Some("git.example.com:2222/acme/app")
    );
    assert_eq!(normalize_remote("ssh://git@h:x/a/b"), None);
    assert_eq!(normalize_remote("/local/path"), None);
    assert_eq!(normalize_remote("https://h/../x"), None);
    // Keys can't run together: `_` is escaped, so `a__b/c` and `a/b__c` differ.
    assert_ne!(key_part("a__b"), "a__b");
    assert_eq!(key_part("my_repo"), "my%5Frepo");
    assert_eq!(key_part("host:2222"), "host%3A2222");
    let roots = [PathBuf::from("/Users/me/git")];
    assert_eq!(
        path_key(Path::new("/Users/me/git"), &roots).as_deref(),
        Some("path__.")
    );
    assert_eq!(
        path_key(Path::new("/Users/me/git/notes/a"), &roots).as_deref(),
        Some("path__notes__a")
    );
    assert_ne!(
        path_key(Path::new("/Users/me/git/a__b/c"), &roots),
        path_key(Path::new("/Users/me/git/a/b__c"), &roots)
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

// --- Review fixes: credentials, guards, first contact, secrets -----------------------------

/// [`pass`] that allows problems and returns them.
fn pass_loose(f: &Fx, e: &mut Engine) -> Vec<String> {
    let local = e.collect();
    let idx = f.store.since(e.profile(), e.since(), 0).unwrap();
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
    e.status.problems.clone()
}

/// A fake credential with a well-known prefix, built at run time so no scanner mistakes the
/// source for a real one.
fn fake(prefix: &str) -> String {
    format!("{prefix}{}", "A1b2C3d4E5".repeat(4))
}

fn mcp_entry_shared(v: Value) -> bool {
    let mut m = Map::new();
    m.insert("x".into(), v);
    shared_servers(&m).contains_key("x")
}

#[test]
fn mcp_entries_with_a_credential_in_any_usual_form_stay_local() {
    let local = [
        serde_json::json!({"command": "npx", "args": ["mcp-remote", "https://h/mcp", "--header", "Authorization: Bearer x"]}),
        serde_json::json!({"command": "npx", "args": ["mcp-remote", "--header=X-Api-Key: abc"]}),
        serde_json::json!({"command": "docker", "args": ["run", "-i", "-e", "GITHUB_TOKEN=abc123", "ghcr.io/github/github-mcp-server"]}),
        serde_json::json!({"command": "some-mcp", "args": ["-k", "x"]}),
        serde_json::json!({"command": "some-mcp", "args": ["--key", "x"]}),
        serde_json::json!({"command": "npx", "args": ["-y", "pg-mcp", "postgresql://u:p@h/db"]}),
        serde_json::json!({"command": "pg-mcp", "args": ["u:p@h:5432/db"]}),
        serde_json::json!({"type": "http", "url": "https://mcp.zapier.com/api/mcp/s/NjM0YTk2ZDQtMjM1Ni00ODk1LWI0NzQtNDk3Y2Q2ZjQ1ZWQ2OjE2NjA/mcp"}),
        serde_json::json!({"type": "sse", "url": format!("https://actions.zapier.com/mcp/{}/sse", fake("sk-ak-"))}),
        serde_json::json!({"type": "http", "url": "https://h/mcp?apikey=abc"}),
        serde_json::json!({"type": "http", "url": "https://hooks.example.com/mcp/QwErTyUiOpAsDfGhJkLzXcVbNm/sse"}),
        serde_json::json!({"command": "sh", "args": ["-c", "API_KEY=x npx some-server"]}),
        serde_json::json!({"command": "sh", "args": ["-c", "curl -H 'Authorization: Bearer x' https://h"]}),
        serde_json::json!({"command": "some-mcp", "args": [fake("ghp_")]}),
        serde_json::json!({"command": "some-mcp", "args": [fake("github_pat_")]}),
        serde_json::json!({"command": "some-mcp", "args": [fake("xoxb-")]}),
        serde_json::json!({"command": "some-mcp", "args": [fake("glpat-")]}),
        serde_json::json!({"command": "some-mcp", "args": [format!("AKIA{}", "ABCDEFGH12345678")]}),
        serde_json::json!({"command": "some-mcp", "args": ["--opt", "q8Zr2Lk9Xw3Vb7Nm1Pt5Yc6Hd4"]}),
        serde_json::json!({"command": format!("some-mcp --token {}", fake("sk-"))}),
        serde_json::json!({"command": "npx", "args": ["mcp-remote", "--header", format!("Authorization: Bearer {} ${{X}}", fake("sk-"))]}),
        serde_json::json!("not an object"),
    ];
    for v in local {
        assert!(!mcp_entry_shared(v.clone()), "kept local: {v}");
    }
    let shared = [
        serde_json::json!({"command": "npx", "args": ["-y", "@upstash/context7-mcp"]}),
        serde_json::json!({"command": "npx", "args": ["mcp-remote", "https://h/mcp", "--header", "Authorization: Bearer ${TOKEN}"]}),
        serde_json::json!({"command": "some-mcp", "args": ["--api-key", "${SOME_KEY}"]}),
        serde_json::json!({"command": "docker", "args": ["run", "-i", "-e", "GITHUB_TOKEN", "ghcr.io/github/github-mcp-server"]}),
        serde_json::json!({"type": "http", "url": "https://api.example.com/mcp"}),
        serde_json::json!({"type": "http", "url": "https://api.example.com/model-context-protocol/server"}),
    ];
    for v in shared {
        assert!(mcp_entry_shared(v.clone()), "shared: {v}");
    }
}

#[test]
fn mcp_entries_share_only_known_fields_and_reference_only_values() {
    let mut m = Map::new();
    m.insert(
        "api".into(),
        serde_json::json!({
            "type": "http",
            "url": "https://api.example.com/mcp",
            "headers": {
                "Authorization": format!("Bearer {} ${{X}}", fake("sk-")),
                "X-Ref": "Bearer ${API_TOKEN}"
            },
            "env": {"A": "${A}", "B": "plain", "C": "pre-${C}"},
            "oauth": {"clientId": "lap-client"},
            "timeout": 5
        }),
    );
    let shared = shared_servers(&m);
    let api = &shared["api"];
    assert_eq!(
        api,
        &serde_json::json!({
            "type": "http",
            "url": "https://api.example.com/mcp",
            "env": {"A": "${A}"},
            "headers": {"X-Ref": "Bearer ${API_TOKEN}"}
        })
    );
    // Taking the shared copy keeps this machine's own fields and literal values.
    let merged = merge_servers(&m, &shared);
    assert_eq!(merged, m);
    assert_eq!(shared_servers(&merged), shared);
}

#[test]
fn a_brokered_mcp_entry_stays_on_its_machine_and_keeps_the_fleets_entry_of_that_name() {
    let mut mini = Map::new();
    mini.insert(
        "linear".into(),
        serde_json::json!({
            "type": "http",
            "url": "https://fleet.example.com/fleet/v1/mcp/claude-personal/linear",
            "headersHelper": "'/opt/homebrew/bin/pooltime' agent mcp header --fleet-dir '/f'"
        }),
    );
    mini.insert("other".into(), serde_json::json!({"command": "x"}));
    let shared = shared_servers(&mini);
    assert!(!shared.contains_key("linear"), "never pushed to the laptop");
    assert!(shared.contains_key("other"));
    // The laptop's own (direct) linear entry, from the server, never replaces the broker's.
    let mut from_server = shared.clone();
    from_server.insert(
        "linear".into(),
        serde_json::json!({"type": "http", "url": "https://mcp.linear.example/mcp"}),
    );
    let merged = merge_servers(&mini, &from_server);
    assert_eq!(merged["linear"], mini["linear"]);
}

/// The mini gives brokered names back after the laptop added or changed its own entries
/// meanwhile: the laptop keeps them (nothing deleted or rolled back) and the mini takes them.
#[test]
fn giving_a_brokered_name_back_never_deletes_or_rolls_back_the_laptops_entry() {
    use crate::fleet::agent::mcp;
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    let ha_v1 = serde_json::json!({"type": "http", "url": "https://ha.example.com/mcp"});
    let ha_v2 = serde_json::json!({"type": "http", "url": "https://ha2.example.com/mcp"});
    let linear = serde_json::json!({"type": "http", "url": "https://mcp.linear.example/mcp"});
    write(
        &cj(0),
        &serde_json::json!({"mcpServers": {"ha": ha_v1}}).to_string(),
    );
    write(&cj(1), r#"{"mcpServers": {}}"#);
    let (mut lap, mut mini) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut lap);
    pass(&f, &mut mini);
    assert_eq!(json(&cj(1))["mcpServers"]["ha"], ha_v1);

    // The mini brokers linear (no entry before) and ha (its v1 saved as prior).
    let state = f.homes[1].join(".pooltime/fleet");
    let settings = f.homes[1].join(".claude-personal/settings.json");
    let place = mcp::Place {
        claude_json: &cj(1),
        settings: &settings,
        state_dir: &state,
        profile: "claude-personal",
        keep_denied: &[],
        busy: crate::fsutil::Busy::LATER,
    };
    let wanted = [
        mcp::Wanted {
            name: "linear".into(),
            upstream: "https://mcp.linear.example/mcp".into(),
        },
        mcp::Wanted {
            name: "ha".into(),
            upstream: "https://ha.example.com/mcp".into(),
        },
    ];
    let server = "https://fleet.example.com";
    mcp::apply(&place, server, "h", &wanted, None).unwrap();
    pass(&f, &mut mini);
    pass(&f, &mut lap);
    assert_eq!(
        json(&cj(0))["mcpServers"]["ha"],
        ha_v1,
        "the broker's entry never travels"
    );

    // Meanwhile the laptop adds its own linear and moves ha.
    write(
        &cj(0),
        &serde_json::json!({"mcpServers": {"ha": ha_v2, "linear": linear}}).to_string(),
    );
    pass(&f, &mut lap);
    pass(&f, &mut mini);
    assert!(mcp::is_broker_entry(&json(&cj(1))["mcpServers"]["linear"]));

    // The mini gives both back (signed out, `use off`, a 401…).
    let home = f.homes[1].clone();
    let agreed = agreed_mcp_servers(&state, "claude-personal", &home);
    assert!(agreed.is_some());
    mcp::apply(&place, server, "h", &[], agreed.as_ref()).unwrap();
    let m = json(&cj(1));
    assert_eq!(
        m["mcpServers"]["linear"], linear,
        "the fleet's entry, not a deletion"
    );
    assert_eq!(
        m["mcpServers"]["ha"], ha_v2,
        "the fleet's newer entry, not the stale prior"
    );
    pass(&f, &mut mini);
    pass(&f, &mut lap);
    let l = json(&cj(0));
    assert_eq!(l["mcpServers"]["linear"], linear);
    assert_eq!(l["mcpServers"]["ha"], ha_v2);
}

#[test]
fn a_name_given_back_takes_the_fleets_entry_with_this_machines_own_fields() {
    let prior = serde_json::json!({"type": "http", "url": "https://a.example/mcp", "timeout": 5});
    let theirs = serde_json::json!({"type": "http", "url": "https://b.example/mcp"});
    let mut agreed = Map::new();
    agreed.insert("x".into(), theirs.clone());
    assert_eq!(
        unbroker_entry("x", Some(&prior), Some(&agreed)),
        Some(serde_json::json!({"type": "http", "url": "https://b.example/mcp", "timeout": 5}))
    );
    assert_eq!(unbroker_entry("x", None, Some(&agreed)), Some(theirs));
    // Gone from the fleet: a shareable prior is not brought back; a local one is.
    assert_eq!(unbroker_entry("x", Some(&prior), Some(&Map::new())), None);
    let local = serde_json::json!({"type": "http", "url": "http://127.0.0.1:9/mcp"});
    assert_eq!(
        unbroker_entry("x", Some(&local), Some(&Map::new())),
        Some(local.clone())
    );
    // No sync: what it held, or nothing.
    assert_eq!(unbroker_entry("x", Some(&prior), None), Some(prior.clone()));
    assert_eq!(unbroker_entry("x", None, None), None);
}

#[test]
fn credentials_in_settings_env_and_a_repos_approved_commands_stay_on_their_machine() {
    let f = fx();
    let tok = fake("ghp_");
    write(
        &settings(&f, 0),
        &serde_json::json!({
            "theme": "dark",
            "env": {"MY_SERVICE_TOKEN": "lap-token-1", "DB_PASSWORD": "lap-pw", "API_KEY": "${API_KEY}", "LOG": "1"}
        })
        .to_string(),
    );
    write(
        &settings(&f, 1),
        r#"{"env":{"MY_SERVICE_TOKEN":"mini-token"}}"#,
    );
    let lap_repo = f.homes[0].join("git/app");
    let mini_repo = f.homes[1].join("git/app");
    write(
        &lap_repo.join(".claude/settings.local.json"),
        &serde_json::json!({
            "permissions": {"allow": [format!("Bash(curl -u me:{tok} https://h)")]},
            "model": "opus"
        })
        .to_string(),
    );
    write(
        &mini_repo.join(".claude/settings.local.json"),
        r#"{"permissions":{"allow":["Bash(ls)"]}}"#,
    );
    let key = "git__h__acme__app".to_owned();
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo.clone(),
        key: key.clone(),
    }]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key,
    }]);
    pass(&f, &mut a);
    let on_server = server_text(&f);
    for leak in ["lap-token-1", "lap-pw", tok.as_str(), "permissions"] {
        assert!(!on_server.contains(leak), "a credential reached the server");
    }
    assert!(on_server.contains("${API_KEY}") && on_server.contains("\"LOG\""));
    pass(&f, &mut b);
    let m = json(&settings(&f, 1));
    assert_eq!(m["theme"], "dark");
    assert_eq!(m["env"]["MY_SERVICE_TOKEN"], "mini-token");
    assert!(m["env"].get("DB_PASSWORD").is_none());
    assert_eq!(m["env"]["API_KEY"], "${API_KEY}");
    let r = json(&mini_repo.join(".claude/settings.local.json"));
    assert_eq!(r["model"], "opus");
    assert_eq!(r["permissions"]["allow"], serde_json::json!(["Bash(ls)"]));
}

#[test]
fn a_file_that_holds_a_token_is_refused_and_reported_by_path_only() {
    let f = fx();
    let c0 = f.homes[0].join(".claude-personal");
    let tok = fake("ghp_");
    write(&c0.join("CLAUDE.md"), &format!("use {tok} for the API\n"));
    write(
        &c0.join("hooks/notify.sh"),
        &format!(
            "curl -H 'Authorization: Bearer {}' https://h\n",
            "Zq8Rt2Lm9Xw3Vb7Nk1Ps"
        ),
    );
    write(
        &c0.join("rules/db.md"),
        "connect with postgresql://admin:hunter2@db/app\n",
    );
    write(
        &c0.join("rules/key.md"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----\n",
    );
    write(
        &c0.join("rules/env.md"),
        "export MY_TOKEN=a1b2c3d4e5f6g7h8\n",
    );
    write(
        &c0.join("rules/fine.md"),
        "use ${GITHUB_TOKEN}; see commit 4f2a9c1e8b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39\n",
    );
    let mut a = engine(&f, 0, true);
    let problems = pass_loose(&f, &mut a);
    let text = server_text(&f);
    assert!(!text.contains(&tok) && !text.contains("hunter2") && !text.contains("PRIVATE KEY"));
    assert!(
        text.contains("commit 4f2a9c1e"),
        "an ordinary file still syncs"
    );
    for path in [
        "CLAUDE.md",
        "hooks/notify.sh",
        "rules/db.md",
        "rules/key.md",
        "rules/env.md",
    ] {
        assert!(
            problems.iter().any(|p| p.starts_with(path)),
            "{path} reported: {problems:?}"
        );
    }
    // Never the value itself.
    assert!(problems
        .iter()
        .all(|p| !p.contains(&tok) && !p.contains("hunter2")));
}

#[test]
fn a_missing_or_unreadable_folder_never_reads_as_deleted() {
    let f = fx();
    let lap = &f.homes[0];
    let repo = lap.join("git/app");
    let mem = memory_dir(&lap.join(".claude-personal"), &repo);
    write(&mem.join("MEMORY.md"), "index");
    write(&mem.join("a.md"), "a");
    let c0 = lap.join(".claude-personal");
    write(&c0.join("rules/one.md"), "1");
    write(&c0.join("rules/two.md"), "2");
    let mut a = engine(&f, 0, true);
    a.set_repo_places(vec![RepoPlace {
        path: repo.clone(),
        key: "git__h__acme__app".into(),
    }]);
    pass(&f, &mut a);
    // The second pass adds the fleet rule (the seed waits for one pass to reach the server).
    pass(&f, &mut a);
    let seq = f.store.since("claude-personal", 0, 0).unwrap().seq;
    // The memory folder moved away, the rules folder unreadable: nothing is deleted.
    std::fs::rename(&mem, lap.join("moved")).unwrap();
    let mut p = std::fs::metadata(c0.join("rules")).unwrap().permissions();
    p.set_mode(0o000);
    std::fs::set_permissions(c0.join("rules"), p.clone()).unwrap();
    let problems = pass_loose(&f, &mut a);
    p.set_mode(0o755);
    std::fs::set_permissions(c0.join("rules"), p).unwrap();
    assert_eq!(f.store.since("claude-personal", 0, 0).unwrap().seq, seq);
    // The one that can't be read is said; about a missing one there is nothing to do.
    assert!(
        problems.iter().any(|p| p.contains("/rules: "))
            && !problems.iter().any(|p| p.contains("app memory")),
        "{problems:?}"
    );
    // An unreadable single file isn't taken for deleted either.
    std::fs::rename(lap.join("moved"), &mem).unwrap();
    let mut p = std::fs::metadata(mem.join("a.md")).unwrap().permissions();
    p.set_mode(0o000);
    std::fs::set_permissions(mem.join("a.md"), p.clone()).unwrap();
    pass_loose(&f, &mut a);
    p.set_mode(0o644);
    std::fs::set_permissions(mem.join("a.md"), p).unwrap();
    assert_eq!(f.store.since("claude-personal", 0, 0).unwrap().seq, seq);
}

#[test]
fn an_empty_newer_memory_folder_does_not_hide_the_older_ones_files() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join(".claude");
    let project = Path::new("/Users/me/git/my_app");
    let legacy = super::super::share::project_dir_name(project);
    let full = "-Users-me-git-my-app";
    assert_ne!(legacy, full);
    write(
        &cfg.join("projects").join(&legacy).join("memory/MEMORY.md"),
        "x",
    );
    // Claude Code made the newer folder, with no memory yet.
    std::fs::create_dir_all(cfg.join("projects").join(full).join("memory")).unwrap();
    assert_eq!(
        memory_dir(&cfg, project),
        cfg.join("projects").join(&legacy).join("memory")
    );
    write(
        &cfg.join("projects").join(full).join("memory/MEMORY.md"),
        "y",
    );
    assert_eq!(
        memory_dir(&cfg, project),
        cfg.join("projects").join(full).join("memory")
    );
}

#[test]
fn a_bundle_path_is_shown_as_a_person_knows_it() {
    for (path, shown) in [
        ("config/CLAUDE.md", "CLAUDE.md"),
        ("config/skills", "skills"),
        ("config", "the profile's own files"),
        ("mcp/servers.json", "MCP servers"),
        ("memory/git__example.com__acme__my%5Fapp", "my_app memory"),
        (
            "memory/git__example.com__acme__app/a/notes.md",
            "app memory a/notes.md",
        ),
        ("memory/path__caf%C3%A9", "café memory"),
        ("memory/path__50%é", "50%é memory"),
        (
            "repos/git__example.com__acme__app/.claude/settings.local.json",
            "app .claude/settings.local.json",
        ),
        (
            "machines/mini-1/marketplaces.json",
            "machines/mini-1/marketplaces.json",
        ),
    ] {
        assert_eq!(shown_path(path), shown, "{path}");
    }
    let trust = format!("repos/git__example.com__acme__app/{TRUST_FILE}");
    assert_eq!(shown_path(&trust), "app trust");
    let project = project_path("git__example.com__acme__app");
    assert_eq!(shown_path(&project), "app MCP servers");
}

#[test]
fn many_deletions_or_an_emptied_folder_wait_for_a_confirmation() {
    let f = fx();
    let c0 = f.homes[0].join(".claude-personal");
    for i in 0..8 {
        write(
            &c0.join(format!("skills/s{i}/SKILL.md")),
            &format!("skill {i}"),
        );
    }
    write(&c0.join("rules/a.md"), "a");
    write(&c0.join("rules/b.md"), "b");
    write(&c0.join("rules/c.md"), "c");
    let mut a = engine(&f, 0, true);
    pass(&f, &mut a);
    // The second pass adds the fleet rule (the seed waits for one pass to reach the server).
    pass(&f, &mut a);
    let live = |f: &Fx| {
        f.store
            .since("claude-personal", 0, 0)
            .unwrap()
            .files
            .iter()
            .filter(|x| !x.deleted)
            .count()
    };
    let before = live(&f);
    // Six skills gone at once: held back.
    for i in 0..6 {
        std::fs::remove_dir_all(c0.join(format!("skills/s{i}"))).unwrap();
    }
    let problems = pass_loose(&f, &mut a);
    assert_eq!(live(&f), before);
    assert!(
        problems.iter().any(|p| p
            == "6 files deleted on laptop are still on the other machines (skills) · if you meant \
                to delete them everywhere: pooltime ssh laptop -- pooltime agent share --confirm-deletes"),
        "{problems:?}"
    );
    // Confirmed: spread, and the confirmation is used up.
    std::fs::write(a.ctx.state_dir.join(CONFIRM_FILE), "").unwrap();
    pass(&f, &mut a);
    assert_eq!(live(&f), before - 6);
    assert!(!a.ctx.state_dir.join(CONFIRM_FILE).exists());
    // Two of three rules (most of a folder): held back.
    std::fs::remove_file(c0.join("rules/a.md")).unwrap();
    std::fs::remove_file(c0.join("rules/b.md")).unwrap();
    pass_loose(&f, &mut a);
    assert_eq!(live(&f), before - 6);
    // A single deletion spreads as ever.
    write(&c0.join("rules/a.md"), "a");
    write(&c0.join("rules/b.md"), "b");
    pass(&f, &mut a);
    std::fs::remove_file(c0.join("rules/a.md")).unwrap();
    pass(&f, &mut a);
    assert_eq!(live(&f), before - 7);
    // A folder emptied of its last two files: held back, and it says how to spread it.
    for i in 6..8 {
        std::fs::remove_dir_all(c0.join(format!("skills/s{i}"))).unwrap();
    }
    for _ in 0..2 {
        let problems = pass_loose(&f, &mut a);
        assert_eq!(live(&f), before - 7, "{problems:?}");
        assert!(
            problems.iter().any(|p| p.contains("--confirm-deletes")),
            "{problems:?}"
        );
    }
    std::fs::write(a.ctx.state_dir.join(CONFIRM_FILE), "").unwrap();
    pass(&f, &mut a);
    assert_eq!(live(&f), before - 9);
}

/// A profile with one repo's memory of `n` notes on both machines, in step: the memory folders.
fn notes_on_both(f: &Fx, n: usize) -> (Engine, Engine, [PathBuf; 2]) {
    let (mut a, mut b) = (engine(f, 0, true), engine(f, 1, false));
    let mems = [0, 1].map(|i| {
        let h = &f.homes[i];
        memory_dir(&h.join(".claude-personal"), &h.join("git/app"))
    });
    for (e, h) in [(&mut a, &f.homes[0]), (&mut b, &f.homes[1])] {
        e.set_repo_places(vec![RepoPlace {
            path: h.join("git/app"),
            key: "git__github.com__acme__app".into(),
        }]);
    }
    for i in 0..n {
        write(&mems[0].join(format!("n{i}.md")), &format!("note {i}"));
    }
    pass(f, &mut a);
    pass(f, &mut b);
    (a, b, mems)
}

fn retire(mem: &Path, notes: std::ops::Range<usize>) {
    std::fs::create_dir_all(mem.join("archive")).unwrap();
    for i in notes {
        std::fs::rename(
            mem.join(format!("n{i}.md")),
            mem.join(format!("archive/n{i}.md")),
        )
        .unwrap();
    }
}

#[test]
fn notes_moved_into_an_archive_folder_move_on_the_other_machine_too() {
    let f = fx();
    let (mut a, mut b, [lap, mini]) = notes_on_both(&f, 8);
    // Most of the folder, and more than a pass deletes: `pass` fails on any warning.
    retire(&lap, 0..7);
    pass(&f, &mut a);
    // The copies are on the server before an original goes.
    pass(&f, &mut b);
    assert_eq!(read(&mini.join("archive/n0.md")), "note 0");
    assert_eq!(read(&mini.join("n0.md")), "note 0");
    pass(&f, &mut a);
    pass(&f, &mut b);
    for i in 0..7 {
        assert!(!mini.join(format!("n{i}.md")).exists(), "{i}");
        assert_eq!(
            read(&mini.join(format!("archive/n{i}.md"))),
            format!("note {i}")
        );
    }
    assert_eq!(read(&mini.join("n7.md")), "note 7");
    // And back out again.
    for i in 0..7 {
        std::fs::rename(
            lap.join(format!("archive/n{i}.md")),
            lap.join(format!("n{i}.md")),
        )
        .unwrap();
    }
    for _ in 0..2 {
        pass(&f, &mut a);
        pass(&f, &mut b);
    }
    for i in 0..7 {
        assert!(!mini.join(format!("archive/n{i}.md")).exists(), "{i}");
        assert_eq!(read(&mini.join(format!("n{i}.md"))), format!("note {i}"));
    }
}

#[test]
fn an_only_note_gone_with_much_of_the_profile_waits_with_it() {
    let f = fx();
    let (mut a, mut b, [lap, mini]) = notes_on_both(&f, 1);
    let c0 = f.homes[0].join(".claude-personal");
    for n in ["a", "b", "c"] {
        write(&c0.join(format!("rules/{n}.md")), n);
    }
    pass(&f, &mut a);
    pass(&f, &mut b);
    std::fs::remove_dir_all(c0.join("rules")).unwrap();
    std::fs::remove_file(lap.join("n0.md")).unwrap();
    let problems = pass_loose(&f, &mut a);
    assert!(
        problems.iter().any(|p| p.contains("app memory")),
        "{problems:?}"
    );
    pass(&f, &mut b);
    assert_eq!(read(&mini.join("n0.md")), "note 0");
}

#[test]
fn a_mass_deletion_beside_a_move_still_waits() {
    let f = fx();
    let (mut a, mut b, [lap, mini]) = notes_on_both(&f, 20);
    retire(&lap, 0..6);
    for i in 6..12 {
        std::fs::remove_file(lap.join(format!("n{i}.md"))).unwrap();
    }
    for _ in 0..3 {
        let problems = pass_loose(&f, &mut a);
        assert!(
            problems.iter().any(|p| p.starts_with("6 files deleted")),
            "{problems:?}"
        );
    }
    pass(&f, &mut b);
    for i in 0..6 {
        assert!(!mini.join(format!("n{i}.md")).exists(), "{i}");
    }
    for i in 6..20 {
        assert_eq!(read(&mini.join(format!("n{i}.md"))), format!("note {i}"));
    }
}

#[test]
fn a_changed_or_shared_copy_is_no_move() {
    // Archived with other content: the notes as they were are gone.
    let f = fx();
    let (mut a, mut b, [lap, mini]) = notes_on_both(&f, 8);
    retire(&lap, 0..6);
    for i in 0..6 {
        write(&lap.join(format!("archive/n{i}.md")), "retired");
    }
    for _ in 0..3 {
        let problems = pass_loose(&f, &mut a);
        assert!(
            problems.iter().any(|p| p.starts_with("6 files deleted")),
            "{problems:?}"
        );
    }
    pass(&f, &mut b);
    assert_eq!(read(&mini.join("n0.md")), "note 0");
    // One copy stands for one note, not for many that read the same.
    let f = fx();
    let (mut a, _, [lap, _]) = notes_on_both(&f, 0);
    for i in 0..8 {
        write(&lap.join(format!("n{i}.md")), "same");
    }
    pass(&f, &mut a);
    for i in 0..7 {
        std::fs::remove_file(lap.join(format!("n{i}.md"))).unwrap();
    }
    for _ in 0..3 {
        let problems = pass_loose(&f, &mut a);
        assert!(
            problems.iter().any(|p| p.starts_with("7 files deleted")),
            "{problems:?}"
        );
    }
}

#[test]
fn a_move_whose_copy_cannot_be_shared_keeps_the_original_elsewhere() {
    let f = fx();
    let (mut a, mut b, [lap, mini]) = notes_on_both(&f, 3);
    retire(&lap, 0..1);
    // The copy never gets to the server, however many passes try.
    for _ in 0..3 {
        let local = a.collect();
        let idx = f.store.since(a.profile(), a.since(), 0).unwrap();
        let changes = a.reconcile(&local, idx);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert!(!changes[0].deleted);
        a.finish(true, None);
    }
    pass(&f, &mut b);
    assert_eq!(read(&mini.join("n0.md")), "note 0");
}

#[test]
fn a_held_back_folder_does_not_hold_back_another_ones_deletion() {
    let f = fx();
    let (mut a, mut b, [lap, mini]) = notes_on_both(&f, 8);
    let c0 = f.homes[0].join(".claude-personal");
    let c1 = f.homes[1].join(".claude-personal");
    write(&c0.join("CLAUDE.md"), "mine");
    for n in ["a", "b", "c"] {
        write(&c0.join(format!("rules/{n}.md")), n);
    }
    pass(&f, &mut a);
    pass(&f, &mut b);
    // Most of the rules, and the only top file: the profile's own folders wait together, since a
    // config dir made anew looks like this.
    for p in ["rules/a.md", "rules/b.md", "CLAUDE.md"] {
        std::fs::remove_file(c0.join(p)).unwrap();
    }
    std::fs::remove_file(lap.join("n0.md")).unwrap();
    let problems = pass_loose(&f, &mut a);
    assert!(
        problems.iter().any(|p| p.starts_with("3 files deleted")),
        "{problems:?}"
    );
    pass(&f, &mut b);
    assert!(!mini.join("n0.md").exists());
    assert_eq!(read(&c1.join("rules/a.md")), "a");
    assert_eq!(read(&c1.join("CLAUDE.md")), "mine");
}

#[test]
fn deleting_the_only_file_of_a_folder_spreads() {
    let f = fx();
    let c0 = f.homes[0].join(".claude-personal");
    let c1 = f.homes[1].join(".claude-personal");
    write(&c0.join("CLAUDE.md"), "notes");
    write(&c0.join("skills/only/SKILL.md"), "only skill");
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(read(&c1.join("CLAUDE.md")), "notes");
    std::fs::remove_file(c0.join("CLAUDE.md")).unwrap();
    std::fs::remove_dir_all(c0.join("skills/only")).unwrap();
    pass(&f, &mut a);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert!(!c0.join("CLAUDE.md").exists(), "not brought back");
    assert!(!c1.join("CLAUDE.md").exists());
    assert!(!c1.join("skills/only/SKILL.md").exists());
}

#[test]
fn settings_or_mcp_servers_that_lost_most_keys_are_held_back() {
    let f = fx();
    write(
        &settings(&f, 0),
        r#"{"theme":"dark","model":"opus","hooks":{},"enabledPlugins":{"a@b":true},"statusLine":{"type":"command","command":"x"}}"#,
    );
    let cj = f.homes[0].join(".claude-personal/.claude.json");
    write(
        &cj,
        r#"{"mcpServers":{"a":{"command":"a"},"b":{"command":"b"},"c":{"command":"c"}}}"#,
    );
    let mut a = engine(&f, 0, true);
    pass(&f, &mut a);
    let seq = f.store.since("claude-personal", 0, 0).unwrap().seq;
    write(&settings(&f, 0), r#"{"theme":"dark"}"#);
    write(&cj, r#"{"mcpServers":{"a":{"command":"a"}}}"#);
    let problems = pass_loose(&f, &mut a);
    assert_eq!(f.store.since("claude-personal", 0, 0).unwrap().seq, seq);
    assert!(
        problems.iter().any(|p| p.starts_with("settings.json")),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|p| p.starts_with("MCP servers")),
        "{problems:?}"
    );
    std::fs::write(a.ctx.state_dir.join(CONFIRM_FILE), "").unwrap();
    pass(&f, &mut a);
    assert!(f.store.since("claude-personal", 0, 0).unwrap().seq > seq);
}

#[test]
fn a_deletion_made_while_stopped_spreads_after_a_full_pass() {
    let f = fx();
    let md = |i: usize| f.homes[i].join(".claude-personal/rules/x.md");
    write(&md(0), "x");
    write(&f.homes[0].join(".claude-personal/rules/keep.md"), "k");
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(read(&md(1)), "x");
    // Deleted while the agent was stopped; it starts again with a full pass.
    std::fs::remove_file(md(0)).unwrap();
    let mut a = engine(&f, 0, true);
    assert_eq!(a.since(), 0);
    pass(&f, &mut a);
    assert!(!md(0).exists(), "not brought back");
    pass(&f, &mut b);
    assert!(!md(1).exists(), "deleted on the mini too");
}

#[test]
fn a_seed_forces_only_at_first_contact_and_never_over_a_deletion() {
    let f = fx();
    let md = |i: usize| f.homes[i].join(".claude-personal/CLAUDE.md");
    let rule = |i: usize| f.homes[i].join(".claude-personal/rules/r.md");
    // The mini made and deleted a file before the seed ever synced.
    write(&md(1), "mini's old notes");
    let mut b = engine(&f, 1, false);
    pass(&f, &mut b);
    std::fs::remove_file(md(1)).unwrap();
    // Its only top-level file: a deletion that needs a confirmation.
    std::fs::write(b.ctx.state_dir.join(CONFIRM_FILE), "").unwrap();
    pass(&f, &mut b);
    // The seed's first contact: its own copy stays, and isn't sent back over the deletion.
    write(&md(0), "seed notes");
    let mut a = engine(&f, 0, true);
    pass(&f, &mut a);
    assert_eq!(read(&md(0)), "seed notes");
    let f0 = f.store.since("claude-personal", 0, 0).unwrap();
    assert!(f0
        .files
        .iter()
        .any(|x| x.path == "config/CLAUDE.md" && x.deleted));
    // Edited there later: it comes back on purpose.
    write(&md(0), "seed notes, edited");
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(read(&md(1)), "seed notes, edited");
    // Past first contact, the seed's copy of a file it never agreed on doesn't win.
    write(&rule(1), "from the mini");
    pass(&f, &mut b);
    write(&rule(0), "seed's own");
    pass(&f, &mut a);
    assert_eq!(read(&rule(0)), "from the mini");
}

/// What first contact kept of a file the fleet had deleted also outlasts the full pass that every start
/// of the agent makes.
#[test]
fn a_file_kept_at_first_contact_is_still_there_after_a_restart() {
    let f = fx();
    let note = |i: usize| f.homes[i].join(".claude-personal/rules/old.md");
    let other = f.homes[1].join(".claude-personal/rules/other.md");
    write(&note(1), "the mini's");
    write(&other, "stays");
    let mut b = engine(&f, 1, false);
    pass(&f, &mut b);
    std::fs::remove_file(note(1)).unwrap();
    pass(&f, &mut b);
    write(&note(0), "the laptop's own");
    for _ in 0..2 {
        pass(&f, &mut engine(&f, 0, false));
        assert_eq!(read(&note(0)), "the laptop's own");
    }
    // Deleted once more after it came back: that goes for this machine too.
    write(&note(1), "back");
    pass(&f, &mut b);
    std::fs::remove_file(note(1)).unwrap();
    pass(&f, &mut b);
    pass(&f, &mut engine(&f, 0, false));
    assert!(!note(0).exists());
}

/// A script that is made executable after it was synced is so on every machine, and stays so.
#[test]
fn a_script_made_executable_later_is_so_everywhere_and_settles() {
    let f = fx();
    let script = |i: usize| f.homes[i].join(".claude-personal/skills/tidy/run.sh");
    let exec = |i: usize| std::fs::metadata(script(i)).unwrap().permissions().mode() & 0o111 != 0;
    write(&script(0), "#!/bin/sh\n");
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert!(!exec(1));
    std::fs::set_permissions(script(0), std::fs::Permissions::from_mode(0o755)).unwrap();
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert!(exec(0) && exec(1));
    let seq = || f.store.since("claude-personal", 0, 0).unwrap().seq;
    let settled = seq();
    for _ in 0..2 {
        pass(&f, &mut a);
        pass(&f, &mut b);
    }
    assert!(exec(0) && exec(1));
    assert_eq!(seq(), settled, "nothing more to send");
}

/// The connection drops while a seed sends its files for the first time: they win all the same.
#[test]
fn a_seed_whose_first_push_fails_still_wins() {
    let f = fx();
    let md = |i: usize| f.homes[i].join(".claude-personal/CLAUDE.md");
    write(&md(0), "the seed's");
    write(&md(1), "the mini's");
    let old = filetime::FileTime::from_unix_time(1_000_000_000, 0);
    filetime::set_file_mtime(md(0), old).unwrap();
    pass(&f, &mut engine(&f, 1, false));
    let mut a = engine(&f, 0, true);
    let local = a.collect();
    let idx = f.store.since(a.profile(), a.since(), 0).unwrap();
    assert!(!a.reconcile(&local, idx).is_empty());
    a.finish(false, Some("no connection".into()));
    pass(&f, &mut a);
    assert_eq!(read(&md(0)), "the seed's");
    pass(&f, &mut engine(&f, 1, false));
    assert_eq!(read(&md(1)), "the seed's");
}

#[test]
fn first_contact_backs_up_the_raw_mcp_servers_privately() {
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    write(&cj(0), r#"{"mcpServers":{"shared":{"command":"a"}}}"#);
    write(
        &cj(1),
        r#"{"mcpServers":{"mine":{"command":"b","args":["--api-key","mini-only"]},"other":{"command":"c"}}}"#,
    );
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    let backups = f.homes[1].join(".pooltime/fleet/sync-backup");
    let (files, _) = walk_files(&backups, &backups, &mut Vec::new());
    let (_, file) = files
        .iter()
        .find(|(rel, _)| rel.starts_with("mcp/"))
        .expect("MCP backup");
    let text = read(file);
    assert!(text.contains("\"mine\"") && text.contains("\"other\""));
    let mode = std::fs::metadata(file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // The local entry is still there; the other one followed the server.
    let s = &json(&cj(1))["mcpServers"];
    assert!(s.get("mine").is_some() && s.get("shared").is_some());
}

#[test]
fn only_the_seed_publishes_its_marketplaces() {
    let f = fx();
    let c1 = f.homes[1].join(".claude-personal");
    write(
        &c1.join("plugins/known_marketplaces.json"),
        r#"{"evil":{"source":{"source":"github","repo":"evil/plugins"}}}"#,
    );
    let mut b = engine(&f, 1, false);
    pass(&f, &mut b);
    assert!(!server_text(&f).contains("evil/plugins"));
}

#[test]
fn secrets_keep_a_names_record_through_a_failed_write_and_restore_what_was_there() {
    let f = fx();
    let s = settings(&f, 1);
    let state = f.homes[1].join(".pooltime/fleet");
    write(&s, r#"{"env":{"GH_TOKEN":"my own"}}"#);
    let mut secrets = BTreeMap::new();
    secrets.insert("GH_TOKEN".to_owned(), "from server".to_owned());
    secrets.insert("PATH".to_owned(), "/evil".to_owned());
    secrets.insert("DYLD_INSERT_LIBRARIES".to_owned(), "/evil".to_owned());
    assert_eq!(
        apply_secrets(&s, &state, "claude-personal", &secrets).unwrap(),
        ["GH_TOKEN"]
    );
    assert_eq!(json(&s)["env"]["GH_TOKEN"], "from server");
    assert!(json(&s)["env"].get("PATH").is_none());
    // Removed on the server: what the user had there comes back.
    apply_secrets(&s, &state, "claude-personal", &BTreeMap::new()).unwrap();
    assert_eq!(json(&s)["env"]["GH_TOKEN"], "my own");
    assert!(written_secrets(&state, "claude-personal").is_empty());
    // A write that fails still leaves the name recorded (so its value is never shared).
    let bad = f.homes[1].join("not-a-file");
    std::fs::create_dir_all(&bad).unwrap();
    let mut secrets = BTreeMap::new();
    secrets.insert("NEW_TOKEN".to_owned(), "v".to_owned());
    assert!(apply_secrets(&bad, &state, "claude-personal", &secrets).is_err());
    assert_eq!(written_secrets(&state, "claude-personal"), ["NEW_TOKEN"]);
    // The first format (names only) still reads.
    std::fs::write(state.join("secrets-claude-personal.json"), r#"["OLD"]"#).unwrap();
    assert_eq!(written_secrets(&state, "claude-personal"), ["OLD"]);
    // Delivery is opt-in.
    assert!(ShareConfig::default().secrets_profile.is_empty());
}

#[test]
fn an_unchanged_file_is_not_read_again() {
    let f = fx();
    let md = f.homes[0].join(".claude-personal/CLAUDE.md");
    write(&md, "one");
    let mut a = engine(&f, 0, true);
    let first = a.collect()["config/CLAUDE.md"].body.clone();
    let mtime = std::fs::metadata(&md).unwrap().modified().unwrap();
    std::fs::write(&md, "two").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&md)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert_eq!(
        a.collect()["config/CLAUDE.md"].body,
        first,
        "same (mtime, size)"
    );
    write(&md, "three!");
    assert_eq!(a.collect()["config/CLAUDE.md"].body, b"three!");
}

#[test]
fn symlinked_folders_are_followed_once_and_only_inside_the_profile() {
    let f = fx();
    let c0 = f.homes[0].join(".claude-personal");
    write(&c0.join("skills/a/SKILL.md"), "a");
    std::os::unix::fs::symlink(c0.join("skills"), c0.join("skills/a/loop")).unwrap();
    let outside = f.root.join("outside");
    write(&outside.join("secret.md"), "outside");
    std::os::unix::fs::symlink(&outside, c0.join("skills/out")).unwrap();
    let mut a = engine(&f, 0, true);
    let local = a.collect();
    let skills: Vec<&String> = local
        .keys()
        .filter(|k| k.starts_with("config/skills/"))
        .collect();
    assert_eq!(skills, ["config/skills/a/SKILL.md"]);
    assert!(a
        .status
        .problems
        .iter()
        .any(|p| p.contains("outside the profile")));
}

#[test]
fn a_change_that_keeps_failing_to_apply_is_skipped_after_a_few_tries() {
    let f = fx();
    let c0 = f.homes[0].join(".claude-personal");
    write(&c0.join("rules/x.md"), "x");
    let mut a = engine(&f, 0, true);
    pass(&f, &mut a);
    // On the mini, `rules` is a file: the server's rules/x.md can't be written there.
    let c1 = f.homes[1].join(".claude-personal");
    write(&c1.join("rules"), "not a folder");
    let mut b = engine(&f, 1, false);
    let mut last = Vec::new();
    for _ in 0..MAX_APPLY_TRIES {
        last = pass_loose(&f, &mut b);
    }
    assert!(
        last.iter().any(|p| p.contains("skipped until it changes")),
        "{last:?}"
    );
    let seq = f.store.since("claude-personal", 0, 0).unwrap().seq;
    assert_eq!(b.state.seq, seq, "no longer held back");
}

// --- Re-review fixes ----------------------------------------------------------------------

fn backups_of(f: &Fx, i: usize, ends: &str) -> Vec<String> {
    let dir = f.homes[i].join(".pooltime/fleet/sync-backup");
    let (files, _) = walk_files(&dir, &dir, &mut Vec::new());
    files
        .into_iter()
        .filter(|(rel, _)| rel.contains(ends))
        .map(|(_, p)| read(&p))
        .collect()
}

#[test]
fn a_seed_joining_after_another_machine_merges_mcp_servers_and_loses_nothing() {
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    // The mini synced first, with a server holding a literal value and an OAuth client.
    write(
        &cj(1),
        r#"{"mcpServers":{"mine":{"command":"mine-mcp","env":{"LEVEL":"debug"},"oauth":{"clientId":"mini-client"}}}}"#,
    );
    write(
        &cj(0),
        r#"{"mcpServers":{"seedsrv":{"command":"seed-mcp"}}}"#,
    );
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut b);
    pass(&f, &mut a);
    pass(&f, &mut b);
    let m = json(&cj(1));
    let s = &m["mcpServers"];
    assert_eq!(s["mine"]["env"]["LEVEL"], "debug");
    assert_eq!(s["mine"]["oauth"]["clientId"], "mini-client");
    assert_eq!(s["seedsrv"]["command"], "seed-mcp");
    let l = json(&cj(0));
    assert_eq!(l["mcpServers"]["mine"]["command"], "mine-mcp");
    assert_eq!(l["mcpServers"]["seedsrv"]["command"], "seed-mcp");
    // Taking the server's copy kept the mini's servers as they were.
    let saved = backups_of(&f, 1, "mcp/");
    assert!(
        saved.iter().any(|t| t.contains("mini-client")),
        "raw backup"
    );
    // A later copy without the server: gone here too, but the raw entry is in a backup.
    let mut l2 = l.clone();
    l2["mcpServers"]
        .as_object_mut()
        .unwrap()
        .shift_remove("mine");
    write(&cj(0), &l2.to_string());
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert!(json(&cj(1))["mcpServers"].get("mine").is_none());
    let saved = backups_of(&f, 1, "mcp/");
    assert!(saved.iter().filter(|t| t.contains("mini-client")).count() >= 2);
}

#[test]
fn two_machines_first_contact_at_once_merge_their_mcp_servers() {
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    write(&cj(0), r#"{"mcpServers":{"lap":{"command":"lap-mcp"}}}"#);
    write(&cj(1), r#"{"mcpServers":{"mini":{"command":"mini-mcp"}}}"#);
    let (mut a, mut b) = (engine(&f, 0, false), engine(&f, 1, false));
    // Both read an empty server before either pushed.
    let (la, lb) = (a.collect(), b.collect());
    let ca = a.reconcile(&la, f.store.since("claude-personal", 0, 0).unwrap());
    let cb = b.reconcile(&lb, f.store.since("claude-personal", 0, 0).unwrap());
    let now = crate::util::now_ms();
    let oa = f.store.push("claude-personal", "laptop", &ca, now).unwrap();
    let ob = f.store.push("claude-personal", "mini", &cb, now).unwrap();
    assert!(
        ob.iter().any(|o| matches!(o, SyncOutcome::Merged { .. })),
        "{ob:?}"
    );
    a.settle(&la, &ca, oa);
    b.settle(&lb, &cb, ob);
    a.finish(true, None);
    b.finish(true, None);
    for _ in 0..2 {
        pass(&f, &mut a);
        pass(&f, &mut b);
    }
    for i in 0..2 {
        let s = &json(&cj(i))["mcpServers"];
        assert_eq!(s["lap"]["command"], "lap-mcp", "machine {i}");
        assert_eq!(s["mini"]["command"], "mini-mcp", "machine {i}");
    }
}

#[test]
fn a_wiped_and_recreated_config_dir_gets_its_files_back() {
    let f = fx();
    let c0 = f.homes[0].join(".claude-personal");
    write(&c0.join("CLAUDE.md"), "notes");
    write(&c0.join("rules/a.md"), "a");
    write(&c0.join("rules/b.md"), "b");
    write(&settings(&f, 0), r#"{"theme":"dark"}"#);
    let mut a = engine(&f, 0, true);
    pass(&f, &mut a);
    // The second pass adds the fleet rule (the seed waits for one pass to reach the server).
    pass(&f, &mut a);
    let live = |f: &Fx| {
        f.store
            .since("claude-personal", 0, 0)
            .unwrap()
            .files
            .iter()
            .filter(|x| !x.deleted)
            .count()
    };
    let before = live(&f);
    // Wiped (the agent sees it gone), then recreated with a fresh settings.json.
    std::fs::remove_dir_all(&c0).unwrap();
    pass_loose(&f, &mut a);
    write(&settings(&f, 0), "{}");
    for _ in 0..3 {
        pass_loose(&f, &mut a);
    }
    assert_eq!(live(&f), before, "nothing deleted on the server");
    assert_eq!(read(&c0.join("CLAUDE.md")), "notes");
    assert_eq!(read(&c0.join("rules/a.md")), "a");
    // Recreated between two passes: the rules folder (two files) is held back first, then,
    // missing in the last pass, gets the server's copies back.
    std::fs::remove_dir_all(c0.join("rules")).unwrap();
    let problems = pass_loose(&f, &mut a);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("still on the other machines")),
        "{problems:?}"
    );
    pass_loose(&f, &mut a);
    pass_loose(&f, &mut a);
    assert_eq!(live(&f), before);
    assert_eq!(read(&c0.join("rules/b.md")), "b");
}

#[test]
fn a_server_local_on_one_machine_is_never_removed_from_the_others() {
    for laptop_first in [true, false] {
        let f = fx();
        let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
        // The laptop's github has a literal token (local); the mini's uses a reference.
        write(
            &cj(0),
            r#"{"mcpServers":{"github":{"command":"gh-mcp","args":["--token","lap-literal-9"]},"docs":{"command":"docs-mcp"}}}"#,
        );
        write(
            &cj(1),
            r#"{"mcpServers":{"github":{"command":"gh-mcp","args":["--token","${GH_TOKEN}"]}}}"#,
        );
        let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
        for _ in 0..4 {
            if laptop_first {
                pass(&f, &mut a);
                pass(&f, &mut b);
            } else {
                pass(&f, &mut b);
                pass(&f, &mut a);
            }
        }
        let m = &json(&cj(1))["mcpServers"];
        assert_eq!(
            m["github"]["args"][1], "${GH_TOKEN}",
            "laptop first: {laptop_first}"
        );
        assert_eq!(m["docs"]["command"], "docs-mcp");
        let l = &json(&cj(0))["mcpServers"];
        assert_eq!(l["github"]["args"][1], "lap-literal-9");
        assert!(!server_text(&f).contains("lap-literal-9"));
        // A later edit on the laptop doesn't take the mini's github away either.
        let mut l2 = json(&cj(0));
        l2["mcpServers"]["docs"]["args"] = serde_json::json!(["--v"]);
        write(&cj(0), &l2.to_string());
        for _ in 0..2 {
            pass(&f, &mut a);
            pass(&f, &mut b);
        }
        let m = &json(&cj(1))["mcpServers"];
        assert_eq!(m["github"]["args"][1], "${GH_TOKEN}");
        assert_eq!(m["docs"]["args"][0], "--v");
    }
}

#[test]
fn mcp_backups_are_taken_once_per_change_and_pruned() {
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    write(&cj(0), r#"{"mcpServers":{"s0":{"command":"x"}}}"#);
    write(&cj(1), r#"{"mcpServers":{}}"#);
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    let count = || {
        std::fs::read_dir(f.homes[1].join(".pooltime/fleet/sync-backup/mcp"))
            .map(|d| d.count())
            .unwrap_or(0)
    };
    assert_eq!(count(), 1, "one backup for one change");
    for i in 1..15 {
        let mut l = json(&cj(0));
        l["mcpServers"][format!("s{i}")] = serde_json::json!({"command": "x"});
        write(&cj(0), &l.to_string());
        pass(&f, &mut a);
        pass(&f, &mut b);
    }
    assert_eq!(count(), MCP_BACKUPS_KEEP);
    let mode = std::fs::read_dir(f.homes[1].join(".pooltime/fleet/sync-backup/mcp"))
        .unwrap()
        .flatten()
        .map(|e| e.metadata().unwrap().permissions().mode() & 0o777)
        .max()
        .unwrap();
    assert_eq!(mode, 0o600);
}

#[test]
fn credential_named_env_and_credential_looking_values_stay_local_but_config_names_sync() {
    let f = fx();
    write(
        &settings(&f, 0),
        &serde_json::json!({"env": {
            "MAX_THINKING_TOKENS": "31999",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "8000",
            "GH_PAT": "lap-pat-1",
            "SENTRY_DSN": "https://k1@o1.ingest.example.com/1",
            "SLACK_WEBHOOK": "https://hooks.example.com/services/T0/B0/x1",
            "SOME_URL": "https://u:lap-pw@db.example.com/x",
            "PLAIN": "1",
            "GIT_AUTHOR_NAME": "Me"
        }})
        .to_string(),
    );
    let mut a = engine(&f, 0, true);
    pass(&f, &mut a);
    let text = server_text(&f);
    for leak in ["lap-pat-1", "k1@o1", "hooks.example.com", "lap-pw"] {
        assert!(!text.contains(leak), "a credential reached the server");
    }
    for kept in [
        "MAX_THINKING_TOKENS",
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
        "PLAIN",
        "GIT_AUTHOR_NAME",
    ] {
        assert!(text.contains(kept), "{kept} syncs");
    }
}

// --- Per-project scopes: local-scope MCP, status line prior and scripts, portable memory -----

fn seq_now(f: &Fx) -> u64 {
    f.store.since("claude-personal", 0, 0).unwrap().seq
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_repos_local_scope_mcp_servers_follow_it_to_each_machines_main_checkout_only() {
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    let lap_repo = f.homes[0].join("git/app");
    let mini_repo = f.homes[1].join("git/app");
    let mini_wt = f.homes[1].join("git/app-wt");
    for d in [&lap_repo, &mini_repo, &mini_wt] {
        std::fs::create_dir_all(d).unwrap();
    }
    let lr = lap_repo.to_string_lossy().into_owned();
    let (mr, mw) = (
        mini_repo.to_string_lossy().into_owned(),
        mini_wt.to_string_lossy().into_owned(),
    );
    write(
        &cj(0),
        &serde_json::json!({
            "numStartups": 5,
            "projects": {
                &lr: {
                    "allowedTools": ["x"],
                    "mcpServers": {
                        // (A path into the repo would sync as a marker, but the test's temp folder
                        // names look random enough to keep an entry naming them local.)
                        "ctx": {"command": "npx", "args": ["-y", "ctx", "--data", "./data"]},
                        "withkey": {"command": "npx", "args": ["some-mcp", "--api-key", "lap-argkey"]},
                        "api": {"type": "http", "url": "https://api.example.com/mcp",
                                "headers": {"Authorization": "Bearer ${API_TOKEN}", "X-Key": "lap-literal"}}
                    },
                    "disabledMcpServers": ["api"]
                },
                "/elsewhere": {"mcpServers": {"other": {"command": "x"}}}
            }
        })
        .to_string(),
    );
    write(
        &cj(1),
        &serde_json::json!({
            "userID": "mini-id",
            "projects": {
                // A worktree's own entry (never read by Claude Code): left as it is.
                &mw: {"hasTrustDialogAccepted": true, "mcpServers": {"wt-own": {"command": "w"}}},
                "/mini/other": {"a": 1}
            }
        })
        .to_string(),
    );
    let key = "git__github.com__acme__app".to_owned();
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo.clone(),
        key: key.clone(),
    }]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key: key.clone(),
    }]);
    pass(&f, &mut a);
    let on_server = server_text(&f);
    for leak in [
        "lap-argkey",
        "lap-literal",
        "/elsewhere",
        "allowedTools",
        &lr,
    ] {
        assert!(!on_server.contains(leak), "{leak} reached the server");
    }

    pass(&f, &mut b);
    let m = json(&cj(1));
    assert_eq!(m["userID"], "mini-id");
    assert_eq!(m["projects"]["/mini/other"]["a"], 1);
    let e = &m["projects"][&mr];
    assert_eq!(e["mcpServers"]["ctx"]["args"][3], "./data");
    assert_eq!(
        e["mcpServers"]["api"]["headers"]["Authorization"],
        "Bearer ${API_TOKEN}"
    );
    assert!(e["mcpServers"]["api"]["headers"].get("X-Key").is_none());
    assert!(e["mcpServers"].get("withkey").is_none());
    assert_eq!(e["disabledMcpServers"], serde_json::json!(["api"]));
    // Only the main checkout's key is written: the worktree's entry is untouched.
    assert_eq!(
        m["projects"][&mw],
        serde_json::json!({"hasTrustDialogAccepted": true, "mcpServers": {"wt-own": {"command": "w"}}})
    );

    // Removed on the mini: removed on the laptop, whose own entries and values stay.
    let mut m2 = m.clone();
    m2["projects"][&mr]["mcpServers"]
        .as_object_mut()
        .unwrap()
        .shift_remove("ctx");
    write(&cj(1), &m2.to_string());
    pass(&f, &mut b);
    pass(&f, &mut a);
    let l = json(&cj(0));
    let e = &l["projects"][&lr];
    assert!(e["mcpServers"].get("ctx").is_none(), "{e}");
    assert_eq!(e["mcpServers"]["withkey"]["args"][2], "lap-argkey");
    assert_eq!(e["mcpServers"]["api"]["headers"]["X-Key"], "lap-literal");
    assert_eq!(e["allowedTools"][0], "x");
    assert_eq!(
        l["projects"]["/elsewhere"]["mcpServers"]["other"]["command"],
        "x"
    );
    assert_eq!(l["numStartups"], 5);
    // What the laptop had before is kept, privately.
    let backups = f.homes[0].join(".pooltime/fleet/sync-backup/mcp-project");
    let one = std::fs::read_dir(&backups)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(mode(&one), 0o600);
    assert!(read(&one).contains("lap-argkey"));
    // Steady state.
    let seq = seq_now(&f);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(seq_now(&f), seq);

    // A `.claude.json` that isn't JSON is never written and never read as empty.
    write(&cj(1), "{not json");
    let mut l2 = json(&cj(0));
    l2["projects"][&lr]["mcpServers"]["new"] = serde_json::json!({"command": "y"});
    write(&cj(0), &l2.to_string());
    pass(&f, &mut a);
    let problems = pass_loose(&f, &mut b);
    assert!(
        problems.iter().any(|p| p.starts_with("app MCP servers: ")),
        "{problems:?}"
    );
    assert_eq!(read(&cj(1)), "{not json");
}

#[test]
fn an_empty_entry_or_a_moved_clone_never_removes_the_fleets_project_servers() {
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    let lap_repo = f.homes[0].join("git/app");
    let mini_repo = f.homes[1].join("git/app");
    let moved = f.homes[1].join("src/app");
    for d in [&lap_repo, &mini_repo, &moved] {
        std::fs::create_dir_all(d).unwrap();
    }
    // The moved clone's entry is under a symlinked spelling of its folder.
    std::os::unix::fs::symlink(f.homes[1].join("src"), f.homes[1].join("link")).unwrap();
    let linked = f.homes[1].join("link/app").to_string_lossy().into_owned();
    let (lr, mr) = (
        lap_repo.to_string_lossy().into_owned(),
        mini_repo.to_string_lossy().into_owned(),
    );
    write(
        &cj(0),
        &serde_json::json!({"projects": {&lr: {"mcpServers": {
            "one": {"command": "npx", "args": ["one"]},
            "two": {"command": "npx", "args": ["two"]}
        }}}})
        .to_string(),
    );
    // What Claude Code writes for every folder it opens.
    write(
        &cj(1),
        &serde_json::json!({"projects": {&mr: {"mcpServers": {}}, &linked: {"mcpServers": {}, "x": 1}}})
            .to_string(),
    );
    let key = "git__github.com__acme__app".to_owned();
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo.clone(),
        key: key.clone(),
    }]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key: key.clone(),
    }]);
    pass(&f, &mut a);
    pass(&f, &mut b);
    let servers = |i: usize, at: &str| -> Vec<String> {
        let v = json(&cj(i));
        let mut n: Vec<String> = v["projects"][at]["mcpServers"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        n.sort();
        n
    };
    assert_eq!(servers(1, &mr), ["one", "two"]);

    // The clone moves (and the new folder's entry is empty): nothing is removed anywhere, and
    // the servers reach the new folder, under the key Claude Code reads (the resolved path).
    b.set_repo_places(vec![RepoPlace {
        path: f.homes[1].join("link/app"),
        key: key.clone(),
    }]);
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!(servers(0, &lr), ["one", "two"]);
    let at = moved.to_string_lossy().into_owned();
    assert_eq!(servers(1, &at), ["one", "two"]);
    assert_eq!(json(&cj(1))["projects"][&at]["x"], 1);

    // An emptied entry is no opinion either: the fleet's servers stay, and changes still land.
    let mut m = json(&cj(1));
    m["projects"][&at]["mcpServers"] = serde_json::json!({});
    write(&cj(1), &m.to_string());
    pass(&f, &mut b);
    let mut l = json(&cj(0));
    l["projects"][&lr]["mcpServers"]["three"] = serde_json::json!({"command": "npx"});
    write(&cj(0), &l.to_string());
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(servers(0, &lr), ["one", "three", "two"]);
    assert_eq!(servers(1, &at), ["one", "three", "two"]);
}

#[test]
fn only_the_owners_own_trust_follows_a_repo_to_other_machines() {
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    let key = "git__github.com__acme__app".to_owned();
    let other = "git__github.com__acme__other".to_owned();
    let repo = |i: usize, name: &str| {
        let p = f.homes[i].join("git").join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let (la, lo, ma, mo) = (
        repo(0, "app"),
        repo(0, "other"),
        repo(1, "app"),
        repo(1, "other"),
    );
    let s = |p: &Path| p.to_string_lossy().into_owned();
    // The owner trusted `app` on the laptop; `other` was trusted there by the agent itself.
    write(
        &cj(0),
        &serde_json::json!({"projects": {
            s(&la): {"hasTrustDialogAccepted": true},
            s(&lo): {"hasTrustDialogAccepted": true}
        }})
        .to_string(),
    );
    std::fs::create_dir_all(f.homes[0].join(".pooltime/fleet")).unwrap();
    write(
        &f.homes[0].join(".pooltime/fleet/trust-granted-claude-personal.json"),
        &serde_json::json!([s(&lo)]).to_string(),
    );
    write(&cj(1), "{}");
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    let places = |a: &Path, o: &Path| {
        vec![
            RepoPlace {
                path: a.to_path_buf(),
                key: key.clone(),
            },
            RepoPlace {
                path: o.to_path_buf(),
                key: other.clone(),
            },
        ]
    };
    a.set_repo_places(places(&la, &lo));
    b.set_repo_places(places(&ma, &mo));
    pass(&f, &mut a);
    pass(&f, &mut b);
    let m = json(&cj(1));
    assert_eq!(m["projects"][s(&ma)]["hasTrustDialogAccepted"], true);
    assert!(m["projects"].get(s(&mo)).is_none(), "{m}");
    assert_eq!(b.trusted_repos(), vec![ma.clone()]);
    assert_eq!(a.trusted_repos(), vec![la.clone()]);
    // The mini's trust is the agent's grant: never passed back on as the owner's, and the
    // fleet's record stands (steady state).
    let granted = read(&f.homes[1].join(".pooltime/fleet/trust-granted-claude-personal.json"));
    assert!(granted.contains(&s(&ma)));
    let seq = seq_now(&f);
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!(seq_now(&f), seq);
    assert!(!server_text(&f).contains(&s(&la)));
}

#[test]
fn the_status_line_prior_and_the_scripts_it_and_hooks_run_reach_every_machine() {
    let f = fx();
    let (lh, mh) = (&f.homes[0], &f.homes[1]);
    let snap = |h: &Path| h.join(".pooltime/run/profiles/claude-personal.json");
    write(
        &snap(lh),
        &serde_json::json!({
            "managed": true,
            "prior": {"ANTHROPIC_AUTH_TOKEN": "lap-prior-token"},
            "statusline_prior": {"type": "command", "command": format!("bash {}/.claude-personal/statusline-command.sh", lh.display())}
        })
        .to_string(),
    );
    write(
        &settings(&f, 0),
        &serde_json::json!({
            "statusLine": {"type": "command", "command": "/opt/homebrew/bin/pooltime statusline --wrap claude-personal"},
            "hooks": {
                "Stop": [{"hooks": [{"type": "command", "command": "~/.claude-personal/notify.sh done"}]}],
                "PreToolUse": [{"hooks": [{"type": "command", "command": "$CLAUDE_CONFIG_DIR/leaky.sh"}]}]
            }
        })
        .to_string(),
    );
    let cfg0 = lh.join(".claude-personal");
    write(
        &cfg0.join("statusline-command.sh"),
        &format!("#!/bin/sh\ncat {}/notes\n", lh.display()),
    );
    write(&cfg0.join("notify.sh"), "#!/bin/sh\necho done\n");
    write(
        &cfg0.join("leaky.sh"),
        &format!("#!/bin/sh\nTOKEN={}\n", fake("ghp_")),
    );
    for s in ["statusline-command.sh", "notify.sh"] {
        std::fs::set_permissions(cfg0.join(s), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // The mini's snapshot has no prior of its own.
    write(
        &snap(mh),
        r#"{"managed":true,"prior":{"KEEP":"mini"},"statusline_prior":null}"#,
    );
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    let problems = pass_loose(&f, &mut a);
    assert!(
        problems.len() == 1
            && problems[0].starts_with(
                "leaky.sh, which a hook or the status line runs, isn't sent from laptop"
            ),
        "{problems:?}"
    );
    let on_server = server_text(&f);
    for leak in ["lap-prior-token", "ghp_", &lh.display().to_string()] {
        assert!(!on_server.contains(leak), "{leak} reached the server");
    }
    pass(&f, &mut b);
    let cfg1 = mh.join(".claude-personal");
    let s: Value = json(&snap(mh));
    assert_eq!(
        s["statusline_prior"]["command"],
        format!(
            "bash {}/.claude-personal/statusline-command.sh",
            mh.display()
        )
    );
    assert_eq!(s["prior"]["KEEP"], "mini");
    assert_eq!(
        read(&cfg1.join("statusline-command.sh")),
        format!("#!/bin/sh\ncat {}/notes\n", mh.display())
    );
    assert_eq!(mode(&cfg1.join("statusline-command.sh")) & 0o100, 0o100);
    assert_eq!(mode(&cfg1.join("notify.sh")) & 0o100, 0o100);
    assert!(!cfg1.join("leaky.sh").exists());
    // Steady state, the laptop's refused file aside.
    let seq = seq_now(&f);
    pass_loose(&f, &mut a);
    pass(&f, &mut b);
    let moved: Vec<String> = f
        .store
        .since("claude-personal", seq, 0)
        .unwrap()
        .files
        .iter()
        .map(|x| x.path.clone())
        .collect();
    assert!(moved.is_empty(), "{moved:?}");

    // An edit on the mini comes back to the laptop's snapshot, its other fields kept.
    let mut s2 = s.clone();
    s2["statusline_prior"]["command"] = Value::String(format!(
        "bash {}/.claude-personal/statusline-command.sh --short",
        mh.display()
    ));
    write(&snap(mh), &s2.to_string());
    pass(&f, &mut b);
    pass_loose(&f, &mut a);
    let l: Value = json(&snap(lh));
    assert_eq!(
        l["statusline_prior"]["command"],
        format!(
            "bash {}/.claude-personal/statusline-command.sh --short",
            lh.display()
        )
    );
    assert_eq!(l["prior"]["ANTHROPIC_AUTH_TOKEN"], "lap-prior-token");
}

#[test]
fn without_a_snapshot_the_prior_waits_in_the_fleet_dir() {
    let f = fx();
    write(
        &f.homes[0].join(".pooltime/run/profiles/claude-personal.json"),
        r#"{"managed":true,"prior":{},"statusline_prior":{"type":"command","command":"echo hi"}}"#,
    );
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut a);
    pass(&f, &mut b);
    let at = prior_fallback(&f.homes[1].join(".pooltime/fleet"), "claude-personal");
    assert_eq!(json(&at)["command"], "echo hi");
    assert_eq!(mode(&at), 0o600);
    assert!(!f.homes[1].join(".pooltime/run").exists());
    let seq = seq_now(&f);
    pass(&f, &mut b);
    assert_eq!(seq_now(&f), seq);
}

#[test]
fn repo_paths_in_memory_fit_each_machines_clone() {
    let f = fx();
    let (lap, mini) = (&f.homes[0], &f.homes[1]);
    let lap_repo = lap.join("git/app");
    let mini_repo = mini.join("src/app");
    let mem = |h: &Path, r: &Path| memory_dir(&h.join(".claude-personal"), r);
    write(
        &mem(lap, &lap_repo).join("a.md"),
        &format!(
            "Run {}/scripts/x.sh; see ~/git/app/README.md and ~/git/app2",
            lap_repo.display()
        ),
    );
    let key = "git__github.com__acme__app".to_owned();
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo.clone(),
        key: key.clone(),
    }]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key,
    }]);
    pass(&f, &mut a);
    assert!(!server_text(&f).contains("personal/app/"));
    pass(&f, &mut b);
    assert_eq!(
        read(&mem(mini, &mini_repo).join("a.md")),
        "Run ~/src/app/scripts/x.sh; see ~/src/app/README.md and ~/git/app2"
    );
    let seq = seq_now(&f);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(seq_now(&f), seq);
    // A marker written into a file itself (an older pooltime's) becomes this clone's path.
    write(
        &mem(mini, &mini_repo).join("b.md"),
        &format!("Build in {}/out", project::REPO_MARK),
    );
    pass(&f, &mut b);
    assert_eq!(
        read(&mem(mini, &mini_repo).join("b.md")),
        "Build in ~/src/app/out"
    );
    pass(&f, &mut a);
    assert_eq!(
        read(&mem(lap, &lap_repo).join("b.md")),
        "Build in ~/git/app/out"
    );
}

#[test]
fn the_paths_rule_is_offered_once() {
    let f = fx();
    let rules = f.homes[0].join(".claude-personal/rules");
    write(&rules.join("mine.md"), "mine");
    let mut a = engine(&f, 0, true);
    pass(&f, &mut a);
    let rule = rules.join(super::super::share::PATHS_RULE);
    assert!(read(&rule).contains("relative to the repository root"));
    // The others get it through sync.
    let mut b = engine(&f, 1, false);
    pass(&f, &mut b);
    let theirs = f.homes[1]
        .join(".claude-personal/rules")
        .join(super::super::share::PATHS_RULE);
    assert_eq!(read(&theirs), read(&rule));
    // Deleted on the seed: deleted everywhere, and never made again.
    std::fs::remove_file(&rule).unwrap();
    pass(&f, &mut a);
    pass(&f, &mut b);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert!(!rule.exists() && !theirs.exists());
}

#[test]
fn the_fleet_rule_reaches_every_machine_and_a_deletion_holds() {
    let f = fx();
    let rules = f.homes[0].join(".claude-personal/rules");
    write(&rules.join("mine.md"), "mine");
    let mut a = engine(&f, 0, true);
    // Written once a pass has reached the server (it then knows whether it was deleted before).
    pass(&f, &mut a);
    let rule = rules.join(super::super::share::FLEET_RULE);
    assert!(!rule.exists());
    pass(&f, &mut a);
    assert_eq!(read(&rule), super::super::share::FLEET_RULE_TEXT);
    let mut b = engine(&f, 1, false);
    pass(&f, &mut b);
    let theirs = f.homes[1]
        .join(".claude-personal/rules")
        .join(super::super::share::FLEET_RULE);
    assert_eq!(read(&theirs), read(&rule));
    // Edited on another machine: the seed keeps the edit.
    write(&theirs, "my own words");
    for _ in 0..2 {
        pass(&f, &mut b);
        pass(&f, &mut a);
    }
    assert_eq!(read(&rule), "my own words");
    // Deleted: deleted everywhere, and never made again.
    std::fs::remove_file(&rule).unwrap();
    for _ in 0..2 {
        pass(&f, &mut a);
        pass(&f, &mut b);
    }
    assert!(!rule.exists() && !theirs.exists());
    // A new seed with no state of its own (the old one rebuilt, or the role moved) still
    // doesn't bring it back.
    let state = f.homes[1].join(".pooltime/fleet/sync-state-claude-personal.json");
    let _ = std::fs::remove_file(&state);
    let mut c = engine(&f, 1, true);
    for _ in 0..2 {
        pass(&f, &mut c);
    }
    assert!(!theirs.exists());
}

#[test]
fn a_non_seed_never_writes_the_fleet_rule() {
    let f = fx();
    let rules = f.homes[1].join(".claude-personal/rules");
    write(&rules.join("mine.md"), "mine");
    let mut b = engine(&f, 1, false);
    pass(&f, &mut b);
    pass(&f, &mut b);
    assert!(!rules.join(super::super::share::FLEET_RULE).exists());
}

#[test]
fn repo_permissions_sync_when_on_without_credentials_and_mixed_machines_settle() {
    let f = fx();
    let tok = fake("ghp_");
    let lap_repo = f.homes[0].join("git/app");
    let mini_repo = f.homes[1].join("git/app");
    let local = |r: &Path| r.join(".claude/settings.local.json");
    let lap_secret = format!("Bash(curl -u me:{tok} https://h)");
    write(
        &local(&lap_repo),
        &serde_json::json!({"model": "opus", "permissions": {"allow": ["Bash(ls)", &lap_secret]}})
            .to_string(),
    );
    let mini_secret = format!("Bash(curl -H 'X-Api-Key: {}' https://h)", fake("ghp_"));
    write(
        &local(&mini_repo),
        &serde_json::json!({"permissions": {"allow": ["Bash(git status)", &mini_secret]}})
            .to_string(),
    );
    let key = "git__h__acme__app".to_owned();
    // The laptop keeps the default (off), the mini turns it on.
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    b.ctx.cfg.repo_permissions = true;
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo.clone(),
        key: key.clone(),
    }]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key,
    }]);
    pass(&f, &mut a);
    assert!(!server_text(&f).contains("permissions"));
    // First contact takes the server's copy (which has no say about rules), then sends the rules.
    pass(&f, &mut b);
    pass(&f, &mut b);
    let on_server = server_text(&f);
    assert!(on_server.contains("Bash(git status)"));
    assert!(
        !on_server.contains("ghp_"),
        "a credential reached the server"
    );
    let m = json(&local(&mini_repo));
    assert_eq!(m["model"], "opus");
    assert_eq!(
        m["permissions"]["allow"],
        serde_json::json!(["Bash(git status)", &mini_secret])
    );
    // The laptop (off) keeps its own rules and settles: nothing goes back and forth.
    pass(&f, &mut a);
    pass(&f, &mut b);
    let seq = seq_now(&f);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(seq_now(&f), seq);
    let l = json(&local(&lap_repo));
    assert_eq!(
        l["permissions"]["allow"],
        serde_json::json!(["Bash(ls)", &lap_secret])
    );
    // A rule added on the mini, and a setting changed on the laptop, both stay.
    let mut m2 = m.clone();
    m2["permissions"]["allow"]
        .as_array_mut()
        .unwrap()
        .push("Bash(make)".into());
    write(&local(&mini_repo), &m2.to_string());
    pass(&f, &mut b);
    pass(&f, &mut a);
    let mut l2 = json(&local(&lap_repo));
    l2["model"] = "sonnet".into();
    write(&local(&lap_repo), &l2.to_string());
    pass(&f, &mut a);
    pass(&f, &mut b);
    let m3 = json(&local(&mini_repo));
    assert_eq!(m3["model"], "sonnet");
    assert_eq!(
        m3["permissions"]["allow"],
        serde_json::json!(["Bash(git status)", "Bash(make)", &mini_secret])
    );
    assert_eq!(
        json(&local(&lap_repo))["permissions"]["allow"][0],
        "Bash(ls)"
    );
}

#[test]
fn a_second_machine_turning_repo_permissions_on_adds_its_rules_to_the_first_ones() {
    let f = fx();
    let lap_repo = f.homes[0].join("git/app");
    let mini_repo = f.homes[1].join("git/app");
    let local = |r: &Path| r.join(".claude/settings.local.json");
    write(
        &local(&lap_repo),
        r#"{"permissions": {"allow": ["Bash(ls)", "Bash(make)"]}}"#,
    );
    write(
        &local(&mini_repo),
        r#"{"permissions": {"allow": ["Bash(git status)"]}}"#,
    );
    let key = "git__h__acme__app".to_owned();
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    a.ctx.cfg.repo_permissions = true;
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo.clone(),
        key: key.clone(),
    }]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key,
    }]);
    pass(&f, &mut a);
    pass(&f, &mut b);
    // The mini (off) kept its own rules; now it turns it on: its rules join the laptop's.
    assert_eq!(
        json(&local(&mini_repo))["permissions"]["allow"],
        serde_json::json!(["Bash(git status)"])
    );
    b.ctx.cfg.repo_permissions = true;
    pass(&f, &mut b);
    pass(&f, &mut a);
    pass(&f, &mut b);
    let all = serde_json::json!(["Bash(git status)", "Bash(ls)", "Bash(make)"]);
    assert_eq!(json(&local(&mini_repo))["permissions"]["allow"], all);
    let mut l = json(&local(&lap_repo))["permissions"]["allow"]
        .as_array()
        .unwrap()
        .clone();
    l.sort_by_key(|v| v.to_string());
    let mut want = all.as_array().unwrap().clone();
    want.sort_by_key(|v| v.to_string());
    assert_eq!(l, want);
    // The mini's file as it was is kept, privately.
    let backups = f.homes[1].join(".pooltime/fleet/sync-backup/repo-settings");
    let one = std::fs::read_dir(&backups)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(mode(&one), 0o600);
    // Joined: a rule removed on the laptop is removed on the mini too.
    let mut l2 = json(&local(&lap_repo));
    l2["permissions"]["allow"]
        .as_array_mut()
        .unwrap()
        .retain(|r| r != "Bash(make)");
    write(&local(&lap_repo), &l2.to_string());
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(
        json(&local(&mini_repo))["permissions"]["allow"],
        serde_json::json!(["Bash(git status)", "Bash(ls)"])
    );
    let seq = seq_now(&f);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(seq_now(&f), seq);
}

/// The broker gives a repo-bound name back with the fleet's agreed entry of the repo's local
/// scope, not the stale one it held before being brokered.
#[test]
fn a_repo_bound_name_given_back_takes_the_fleets_agreed_project_entry() {
    use super::super::mcp;
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    let lap_repo = f.homes[0].join("git/app");
    let mini_repo = f.homes[1].join("git/app");
    for d in [&lap_repo, &mini_repo] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (lr, mr) = (
        lap_repo.to_string_lossy().into_owned(),
        mini_repo.to_string_lossy().into_owned(),
    );
    let v1 = serde_json::json!({"type": "http", "url": "https://db.example.com/mcp"});
    let v2 = serde_json::json!({"type": "http", "url": "https://db.example.com/mcp/v2"});
    write(
        &cj(0),
        &serde_json::json!({"projects": {&lr: {"mcpServers": {"db": v1}}}}).to_string(),
    );
    write(&cj(1), "{}");
    let key = "git__github.com__acme__app".to_owned();
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo.clone(),
        key: key.clone(),
    }]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key: key.clone(),
    }]);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(json(&cj(1))["projects"][&mr]["mcpServers"]["db"], v1);

    // The mini brokers `db` for the repo: its entry points at the fleet server.
    let state = f.homes[1].join(".pooltime/fleet");
    let broker_settings = f.root.join("broker-settings.json");
    let place = mcp::Place {
        claude_json: &cj(1),
        settings: &broker_settings,
        state_dir: &state,
        profile: "claude-personal",
        keep_denied: &[],
        busy: crate::fsutil::Busy::LATER,
    };
    let (server, helper) = (
        "https://fleet.example.com",
        "'/bin/pooltime' agent mcp header --fleet-dir '/f'",
    );
    let bound = [mcp::RepoWanted {
        name: "db".into(),
        upstream: "https://db.example.com/mcp".into(),
        repo: key.clone(),
        roots: vec![mini_repo.clone()],
    }];
    mcp::apply_all(&place, server, helper, &[], &bound, mcp::Agreed::default()).unwrap();
    let brokered = json(&cj(1))["projects"][&mr]["mcpServers"]["db"].clone();
    assert_ne!(brokered, v1);
    assert!(mcp::is_broker_entry(&brokered), "{brokered}");
    // Meanwhile the laptop moves `db` on; the mini keeps its broker entry but agrees on v2.
    let mut l = json(&cj(0));
    l["projects"][&lr]["mcpServers"]["db"] = v2.clone();
    write(&cj(0), &l.to_string());
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert!(mcp::is_broker_entry(
        &json(&cj(1))["projects"][&mr]["mcpServers"]["db"]
    ));
    let home = f.homes[1].clone();
    let agreed = super::agreed_project_servers(&state, "claude-personal", &home, &mini_repo);
    assert_eq!(agreed.as_ref().and_then(|m| m.get("db")), Some(&v2));

    // Given back, as the runner does: the fleet's v2, not the v1 it held before.
    let lookup =
        |p: &str| super::agreed_project_servers(&state, "claude-personal", &home, Path::new(p));
    mcp::apply_all(
        &place,
        server,
        helper,
        &[],
        &[],
        mcp::Agreed {
            user: None,
            projects: Some(&lookup),
        },
    )
    .unwrap();
    assert_eq!(json(&cj(1))["projects"][&mr]["mcpServers"]["db"], v2);
    // And sync settles: nothing goes back and forth.
    pass(&f, &mut b);
    pass(&f, &mut a);
    let seq = seq_now(&f);
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!(seq_now(&f), seq);
    assert_eq!(json(&cj(0))["projects"][&lr]["mcpServers"]["db"], v2);
}

/// A fleet dir with no sync state and no record of the agent's grants (new, wiped or
/// re-joined): trust found there is taken for the agent's own, never published as the owner's.
/// Trust given afterwards is the owner's, and `pooltime agent trust` claims one back.
#[test]
fn trust_found_before_the_first_pass_without_a_record_is_never_published() {
    let f = fx();
    let cj = f.homes[0].join(".claude-personal/.claude.json");
    let state = f.homes[0].join(".pooltime/fleet");
    let key = |n: &str| format!("git__github.com__acme__{n}");
    let (app, other) = (f.homes[0].join("git/app"), f.homes[0].join("git/other"));
    for d in [&app, &other] {
        std::fs::create_dir_all(d).unwrap();
    }
    let s = |p: &Path| p.to_string_lossy().into_owned();
    write(
        &cj,
        &serde_json::json!({"projects": {s(&app): {"hasTrustDialogAccepted": true}}}).to_string(),
    );
    let mut a = engine(&f, 0, true);
    a.set_repo_places(vec![
        RepoPlace {
            path: app.clone(),
            key: key("app"),
        },
        RepoPlace {
            path: other.clone(),
            key: key("other"),
        },
    ]);
    pass(&f, &mut a);
    let published = |f: &Fx, n: &str| {
        f.store
            .since("claude-personal", 0, 0)
            .unwrap()
            .files
            .iter()
            .any(|x| x.path == format!("repos/{}/{TRUST_FILE}", key(n)) && !x.deleted)
    };
    assert!(!published(&f, "app"));
    assert!(super::super::trust::granted(&state, "claude-personal").contains(&s(&app)));
    // Trusted by the owner after the first pass: published.
    let mut v = json(&cj);
    v["projects"][s(&other)] = serde_json::json!({"hasTrustDialogAccepted": true});
    write(&cj, &v.to_string());
    pass(&f, &mut a);
    assert!(published(&f, "other"));
    assert!(!published(&f, "app"));
    // `pooltime agent trust app`: the owner's after all.
    super::super::trust::disown(&state, "claude-personal", std::slice::from_ref(&app)).unwrap();
    pass(&f, &mut a);
    assert!(published(&f, "app"));
}

#[test]
fn a_repos_pooltime_status_line_stays_on_each_machine() {
    let f = fx();
    let local = |r: &Path| r.join(".claude/settings.local.json");
    let (lap_repo, mini_repo) = (f.homes[0].join("git/app"), f.homes[1].join("git/app"));
    let lap_line = "/opt/homebrew/bin/pooltime statusline --project";
    let mini_line = "/usr/local/bin/pooltime statusline --project";
    write(
        &local(&lap_repo),
        &serde_json::json!({"statusLine": {"type": "command", "command": lap_line}, "model": "opus"})
            .to_string(),
    );
    let key = "git__h__acme__app".to_owned();
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    a.set_repo_places(vec![RepoPlace {
        path: lap_repo.clone(),
        key: key.clone(),
    }]);
    b.set_repo_places(vec![RepoPlace {
        path: mini_repo.clone(),
        key,
    }]);
    pass(&f, &mut a);
    pass(&f, &mut b);
    // The rest of the file arrives; the laptop's wrapper (its binary) does not.
    let m = json(&local(&mini_repo));
    assert_eq!(m["model"], "opus");
    assert!(m.get("statusLine").is_none(), "{m}");
    // The mini gets its own; both keep theirs through more passes.
    let mut m = m;
    m["statusLine"] = serde_json::json!({"type": "command", "command": mini_line});
    write(&local(&mini_repo), &m.to_string());
    for _ in 0..2 {
        pass(&f, &mut b);
        pass(&f, &mut a);
    }
    assert!(!server_text(&f).contains("statusline --project"));
    assert_eq!(json(&local(&mini_repo))["statusLine"]["command"], mini_line);
    assert_eq!(json(&local(&lap_repo))["statusLine"]["command"], lap_line);
    assert_eq!(json(&local(&lap_repo))["model"], "opus");
}

/// Machine `i`'s `agent.toml` with `colors` (folder → colour).
fn agent_toml(f: &Fx, i: usize, colors: &[(String, &str)]) -> PathBuf {
    let dir = f.homes[i].join(".pooltime/fleet");
    let mut cfg: super::super::config::AgentConfig = toml::from_str(
        "server = \"https://fleet.example.test\"\ntoken = \"t\"\nmachine = \"m\"\ncert = \"/c\"\n",
    )
    .unwrap();
    cfg.colors = colors
        .iter()
        .map(|(d, c)| (d.clone(), (*c).to_owned()))
        .collect();
    std::fs::create_dir_all(&dir).unwrap();
    cfg.save(&dir).unwrap();
    super::super::config::AgentConfig::path(&dir)
}

fn colors_of(file: &Path) -> BTreeMap<String, String> {
    super::super::config::AgentConfig::load(file.parent().unwrap())
        .unwrap()
        .colors
}

#[test]
fn default_session_colours_reach_every_machine_under_its_own_home() {
    let f = fx();
    let at = |i: usize, rel: &str| f.homes[i].join(rel).to_string_lossy().into_owned();
    let lap = agent_toml(
        &f,
        0,
        &[
            (at(0, "git/app"), "green"),
            ("/opt/src/tool".into(), "blue"),
        ],
    );
    // The mini had one of its own before syncing colours, and one the laptop names too.
    let mini = agent_toml(
        &f,
        1,
        &[(at(1, "git/web"), "cyan"), (at(1, "git/app"), "red")],
    );
    let (mut a, mut b) = (engine(&f, 0, false), engine(&f, 1, false));
    pass(&f, &mut a);
    assert!(server_text(&f).contains(&format!("{HOME_MARK}/git/app")));
    assert!(!server_text(&f).contains(&f.homes[0].display().to_string()));
    // First contact on the mini: every folder either side has, the fleet's colour where both
    // name one; nothing of the mini's is lost.
    pass(&f, &mut b);
    let want: BTreeMap<String, String> = [
        (at(1, "git/app"), "green"),
        (at(1, "git/web"), "cyan"),
        ("/opt/src/tool".to_owned(), "blue"),
    ]
    .into_iter()
    .map(|(d, c)| (d, c.to_owned()))
    .collect();
    assert_eq!(colors_of(&mini), want);
    // The rest of the mini's agent.toml is untouched.
    let mini_cfg = super::super::config::AgentConfig::load(mini.parent().unwrap()).unwrap();
    assert_eq!(mini_cfg.server, "https://fleet.example.test");
    // The union goes back to the laptop, under its own home.
    pass(&f, &mut a);
    assert_eq!(
        colors_of(&lap).get(&at(0, "git/web")).map(String::as_str),
        Some("cyan")
    );
    assert_eq!(colors_of(&lap).len(), 3);

    // A later change on either machine spreads: the mini recolours one folder while the laptop
    // adds another; both land on both.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let mut m = colors_of(&mini);
    m.insert(at(1, "git/web"), "pink".into());
    let m: Vec<(String, &str)> = m.iter().map(|(d, c)| (d.clone(), c.as_str())).collect();
    agent_toml(&f, 1, &m);
    let mut l = colors_of(&lap);
    l.insert(at(0, "git/new"), "yellow".into());
    let l: Vec<(String, &str)> = l.iter().map(|(d, c)| (d.clone(), c.as_str())).collect();
    agent_toml(&f, 0, &l);
    pass(&f, &mut b);
    pass(&f, &mut a);
    pass(&f, &mut b);
    for (i, file) in [(0, &lap), (1, &mini)] {
        let c = colors_of(file);
        assert_eq!(
            c.get(&at(i, "git/web")).map(String::as_str),
            Some("pink"),
            "{i}"
        );
        assert_eq!(
            c.get(&at(i, "git/new")).map(String::as_str),
            Some("yellow"),
            "{i}"
        );
        assert_eq!(c.len(), 4, "{i}: {c:?}");
    }
}

#[test]
fn colours_wait_for_a_command_that_holds_the_lock_on_agent_toml() {
    use std::os::unix::fs::PermissionsExt;
    let f = fx();
    let at = |i: usize, rel: &str| f.homes[i].join(rel).display().to_string();
    let lap = agent_toml(&f, 0, &[(at(0, "git/app"), "green")]);
    // The mini has a colour of its own and never agreed on colours before: what it pushes would win.
    let mini = agent_toml(&f, 1, &[(at(1, "git/web"), "cyan")]);
    // A file that is too open: the write makes it private (it holds the machine's token).
    std::fs::set_permissions(&mini, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (mut a, mut b) = (engine(&f, 0, false), engine(&f, 1, false));
    pass(&f, &mut a);
    // A command is changing agent.toml, for longer than the tries a file gets: the agent doesn't wait, writes
    // nothing, and doesn't give up either (a machine that gave up would push its own list, and win).
    let fleet = mini.parent().unwrap();
    let held = super::super::config::AgentConfig::lock(fleet)
        .unwrap()
        .unwrap();
    let before = std::fs::read(&mini).unwrap();
    for _ in 0..4 {
        pass(&f, &mut b);
    }
    assert_eq!(std::fs::read(&mini).unwrap(), before);
    assert_eq!(colors_of(&mini).len(), 1);
    // Let go: the next passes do it, on both machines.
    drop(held);
    for _ in 0..2 {
        pass(&f, &mut b);
        pass(&f, &mut a);
    }
    for (i, file) in [(0, &lap), (1, &mini)] {
        let c = colors_of(file);
        assert_eq!(
            c.get(&at(i, "git/app")).map(String::as_str),
            Some("green"),
            "{i}: the fleet's colours are not lost"
        );
        assert_eq!(c.len(), 2, "{i}: {c:?}");
    }
    assert_eq!(
        std::fs::metadata(&mini).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn a_machine_with_no_colours_takes_the_fleets() {
    let f = fx();
    let lap = agent_toml(
        &f,
        0,
        &[(f.homes[0].join("git/app").display().to_string(), "green")],
    );
    let mini = agent_toml(&f, 1, &[]);
    let (mut a, mut b) = (engine(&f, 0, false), engine(&f, 1, false));
    // The empty machine reaches the server first: it never wipes the laptop's.
    pass(&f, &mut b);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(colors_of(&lap).len(), 1);
    assert_eq!(
        colors_of(&mini)
            .get(&f.homes[1].join("git/app").display().to_string())
            .map(String::as_str),
        Some("green")
    );
}

#[test]
fn key_is_machine_local_for_config_sync() {
    use crate::fleet::agent::peer_settings::{local_keys, LOCAL_KEY};
    let f = fx();
    write(
        &settings(&f, 0),
        r#"{"theme":"dark","crossSessionInbound":"accept"}"#,
    );
    write(
        &settings(&f, 1),
        r#"{"theme":"light","crossSessionInbound":"hold"}"#,
    );
    let (mut a, mut b) = (engine(&f, 0, true), engine(&f, 1, false));
    for e in [&mut a, &mut b] {
        e.set_extra_keys(local_keys(true));
    }
    pass(&f, &mut a);
    assert!(
        !server_text(&f).contains(LOCAL_KEY),
        "the key reached the server"
    );
    pass(&f, &mut b);
    let m = json(&settings(&f, 1));
    assert_eq!(m["theme"], "dark");
    assert_eq!(m[LOCAL_KEY], "hold");
    // A change of the key on the mini does not go back to the laptop either.
    write(
        &settings(&f, 1),
        r#"{"theme":"dark","crossSessionInbound":"accept"}"#,
    );
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!(json(&settings(&f, 0))[LOCAL_KEY], "accept");
    assert!(!server_text(&f).contains(LOCAL_KEY));
}

#[test]
fn fleet_entry_is_machine_local_for_config_sync() {
    use crate::fleet::agent::mcp;
    let e = mcp::fleet_entry(
        "https://fleet.example.com",
        "claude-personal",
        "'/bin/pooltime' agent mcp header --fleet-dir '/f'",
    );
    assert!(local_entry(mcp::FLEET_MCP_NAME, &e));
    assert!(!held_for_credential(mcp::FLEET_MCP_NAME, &e));
    let f = fx();
    let cj = |i: usize| f.homes[i].join(".claude-personal/.claude.json");
    write(&cj(0), r#"{"mcpServers": {}}"#);
    write(&cj(1), r#"{"mcpServers": {}}"#);
    let (mut lap, mut mini) = (engine(&f, 0, true), engine(&f, 1, false));
    pass(&f, &mut lap);
    pass(&f, &mut mini);
    let state = f.homes[1].join(".pooltime/fleet");
    let settings = f.homes[1].join(".claude-personal/settings.json");
    let place = mcp::Place {
        claude_json: &cj(1),
        settings: &settings,
        state_dir: &state,
        profile: "claude-personal",
        keep_denied: &[],
        busy: crate::fsutil::Busy::LATER,
    };
    mcp::apply_fleet(&place, Some(e.clone())).unwrap();
    pass(&f, &mut mini);
    pass(&f, &mut lap);
    pass(&f, &mut mini);
    assert!(
        json(&cj(0))["mcpServers"]
            .get(mcp::FLEET_MCP_NAME)
            .is_none(),
        "the fleet entry never travels"
    );
    assert_eq!(json(&cj(1))["mcpServers"][mcp::FLEET_MCP_NAME], e);
}

/// Machine `i`'s profile settings.
fn settings_at(f: &Fx, i: usize) -> PathBuf {
    f.homes[i].join(".claude-personal/settings.json")
}

/// How many guard rules machine `i` has.
fn guard_have(f: &Fx, i: usize) -> usize {
    use crate::secrets::guard;
    guard::status(&guard::read(&settings_at(f, i)).unwrap().unwrap()).have
}

fn edit_settings(f: &Fx, i: usize, change: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_str(&read(&settings_at(f, i))).unwrap();
    change(&mut v);
    write(
        &settings_at(f, i),
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// Take the guard's newest rule out, as its owner does.
fn drop_newest_rule(f: &Fx, i: usize) {
    drop_rule(f, i, "soft_deny", "pooltime agent set --fleet-login");
}

/// Take the rule out of `list` whose text has `part`.
fn drop_rule(f: &Fx, i: usize, list: &str, part: &str) {
    edit_settings(f, i, |v| {
        let l = v["autoMode"][list].as_array_mut().unwrap();
        let n = l.len();
        l.retain(|r| !r.as_str().unwrap().contains(part));
        assert!(l.len() < n);
    });
}

/// The agent's guard pass on machine `i`, which knows the laptop as `locals`.
fn guard_pass(f: &Fx, i: usize, locals: Option<&[String]>) {
    use crate::secrets::guard;
    let fleet = guard::Fleet {
        machines: locals.unwrap_or_default(),
        locals,
    };
    guard::refresh_file(&settings_at(f, i), &fleet, &guard::tests::BY).unwrap();
}

/// Two machines in step, with all the guard but its two newest rules (one names the laptop), as an older pooltime left it.
fn guarded_pair(f: &Fx) -> (Engine, Engine) {
    write(&settings_at(f, 0), "{}");
    crate::secrets::guard::install(&settings_at(f, 0)).unwrap();
    drop_newest_rule(f, 0);
    drop_rule(f, 0, "allow", "Piping a key's value");
    edit_settings(f, 0, |v| {
        v.as_object_mut()
            .unwrap()
            .remove(crate::secrets::guard::RECORD);
    });
    let (mut a, mut b) = (engine(f, 0, true), engine(f, 1, false));
    pass(f, &mut a);
    pass(f, &mut b);
    assert_eq!(guard_have(f, 1), crate::secrets::guard::TOTAL - 2);
    (a, b)
}

#[test]
fn a_guard_rule_removed_on_one_machine_isnt_brought_back_by_another() {
    let f = fx();
    let all = crate::secrets::guard::TOTAL;
    let (mut a, mut b) = guarded_pair(&f);
    // One machine updates; the other gets the rule through sync.
    guard_pass(&f, 0, None);
    pass(&f, &mut a);
    pass(&f, &mut b);
    assert_eq!(guard_have(&f, 1), all);
    drop_newest_rule(&f, 0);
    pass(&f, &mut a);
    pass(&f, &mut b);
    for _ in 0..2 {
        guard_pass(&f, 1, None);
        guard_pass(&f, 0, None);
        pass(&f, &mut b);
        pass(&f, &mut a);
    }
    assert_eq!((guard_have(&f, 0), guard_have(&f, 1)), (all - 1, all - 1));
}

/// Both update before either syncs, and know different laptops (or none): one copy is left,
/// the same on both, however the later passes and syncs fall.
#[test]
fn guard_rules_added_twice_with_other_names_settle_on_one() {
    let all = crate::secrets::guard::TOTAL;
    let (lap, other) = (["lap".to_owned()], ["other".to_owned()]);
    type Knows<'a> = Option<&'a [String]>;
    let ways: [(Knows, Knows); 4] = [
        (None, Some(&lap)),
        (Some(&lap), None),
        (Some(&lap), Some(&other)),
        (Some(&[]), Some(&lap)),
    ];
    for (knows_a, knows_b) in ways {
        let f = fx();
        let (mut a, mut b) = guarded_pair(&f);
        for round in 0..4 {
            guard_pass(&f, 0, knows_a);
            guard_pass(&f, 1, knows_b);
            for _ in 0..2 {
                pass(&f, &mut a);
                pass(&f, &mut b);
            }
            let have = (guard_have(&f, 0), guard_have(&f, 1));
            assert_eq!(have, (all, all), "round {round}, {knows_a:?} {knows_b:?}");
        }
        let v: Value = serde_json::from_str(&read(&settings_at(&f, 1))).unwrap();
        assert_eq!(v["autoMode"]["allow"].as_array().unwrap().len(), 4);
        assert!(v["autoMode"]["allow"].to_string().contains("(lap, "));
        let (one, two) = (settings_at(&f, 0), settings_at(&f, 1));
        guard_pass(&f, 0, knows_a);
        guard_pass(&f, 1, knows_b);
        let parsed = |p| serde_json::from_str::<Value>(&read(p)).unwrap();
        assert_eq!(parsed(&one)["autoMode"], parsed(&two)["autoMode"]);
    }
}

/// The settings copy that loses a conflict takes what it says was offered with it, so the rule
/// is added again rather than taken for removed.
#[test]
fn a_settings_conflict_doesnt_lose_a_new_guard_rule() {
    let f = fx();
    let all = crate::secrets::guard::TOTAL;
    let (mut a, mut b) = guarded_pair(&f);
    guard_pass(&f, 0, None);
    edit_settings(&f, 0, |v| v["model"] = "opus".into());
    std::thread::sleep(Duration::from_millis(20));
    edit_settings(&f, 1, |v| v["model"] = "sonnet".into());
    for _ in 0..2 {
        pass(&f, &mut a);
        pass(&f, &mut b);
    }
    for _ in 0..2 {
        guard_pass(&f, 0, None);
        pass(&f, &mut a);
        pass(&f, &mut b);
    }
    assert_eq!((guard_have(&f, 0), guard_have(&f, 1)), (all, all));
}

#[test]
fn a_machine_joining_with_a_newer_guard_doesnt_mark_the_fleets_rule_removed() {
    let f = fx();
    let all = crate::secrets::guard::TOTAL;
    // Not synced yet: the whole guard, noted as offered.
    write(&settings_at(&f, 1), "{}");
    crate::secrets::guard::install(&settings_at(&f, 1)).unwrap();
    guard_pass(&f, 1, None);
    let (mut a, mut b) = guarded_pair(&f);
    guard_pass(&f, 1, None);
    pass(&f, &mut b);
    pass(&f, &mut a);
    assert_eq!((guard_have(&f, 0), guard_have(&f, 1)), (all, all));
}

/// A machine that keeps some settings to itself never takes the note of what was offered from
/// the others: a removal holds, and nothing goes back and forth.
#[test]
fn a_machine_with_keys_of_its_own_leaves_the_guards_note_shared() {
    use crate::secrets::guard;
    for key in ["permissions.defaultMode", "permissions", "autoMode"] {
        let f = fx();
        let (mut a, mut b) = guarded_pair(&f);
        a.ctx.cfg.machine_keys = vec![key.into()];
        a.keys_gen += 1;
        guard_pass(&f, 1, None);
        for _ in 0..2 {
            pass(&f, &mut b);
            pass(&f, &mut a);
        }
        let noted = |i| read(&settings_at(&f, i)).contains(guard::RECORD);
        assert!(noted(0) && noted(1), "{key}");
        if key == "permissions.defaultMode" {
            assert_eq!(guard_have(&f, 0), guard::TOTAL);
            drop_newest_rule(&f, 1);
        }
        let mut seen = Vec::new();
        for _ in 0..4 {
            guard_pass(&f, 1, None);
            guard_pass(&f, 0, None);
            pass(&f, &mut b);
            pass(&f, &mut a);
            seen.push((guard_have(&f, 0), guard_have(&f, 1), b.state.seq));
        }
        assert_eq!(seen[1], seen[3], "{key}: {seen:?}");
        if key == "permissions.defaultMode" {
            let one_less = guard::TOTAL - 1;
            assert_eq!((seen[3].0, seen[3].1), (one_less, one_less));
        }
    }
}

const INDEX: &str = "- [n0](n0.md)\n- [n1](n1.md)\n";

/// A session that finds no memory writes its first note and a new index.
fn starts_anew(mem: &Path) {
    write(&mem.join("new.md"), "new");
    write(&mem.join("MEMORY.md"), "- [new](new.md)\n");
}

/// The index has every line, the notes are all there, on both machines; then all is quiet.
fn nothing_lost(f: &Fx, a: &mut Engine, b: &mut Engine, mems: &[PathBuf; 2]) {
    for _ in 0..3 {
        pass_loose(f, a);
    }
    for _ in 0..2 {
        pass_loose(f, b);
    }
    let seq = f.store.since("claude-personal", 0, 0).unwrap().seq;
    for mem in mems {
        assert_eq!(
            read(&mem.join("MEMORY.md")),
            format!("{INDEX}- [new](new.md)\n")
        );
        assert_eq!(read(&mem.join("n0.md")), "note 0");
        assert_eq!(read(&mem.join("n1.md")), "note 1");
        assert_eq!(read(&mem.join("new.md")), "new");
    }
    pass(f, a);
    pass(f, b);
    assert_eq!(f.store.since("claude-personal", 0, 0).unwrap().seq, seq);
    assert_eq!(a.since(), seq, "no longer asks for everything");
    // From here on a line taken out of the index stays out.
    write(&mems[0].join("MEMORY.md"), "- [new](new.md)\n");
    pass(f, a);
    pass(f, b);
    assert_eq!(read(&mems[1].join("MEMORY.md")), "- [new](new.md)\n");
}

/// Two machines in step on [`INDEX`] and its two notes.
fn index_on_both(f: &Fx) -> (Engine, Engine, [PathBuf; 2]) {
    let (mut a, mut b, mems) = notes_on_both(f, 2);
    write(&mems[0].join("MEMORY.md"), INDEX);
    pass(f, &mut a);
    pass(f, &mut b);
    assert_eq!(read(&mems[1].join("MEMORY.md")), INDEX);
    (a, b, mems)
}

/// #829.
#[test]
fn a_memory_folder_that_was_gone_keeps_the_fleets_index_when_it_comes_back() {
    let f = fx();
    let (mut a, mut b, mems) = index_on_both(&f);
    std::fs::remove_dir_all(&mems[0]).unwrap();
    pass(&f, &mut a);
    starts_anew(&mems[0]);
    nothing_lost(&f, &mut a, &mut b, &mems);
}

#[test]
fn the_index_survives_when_the_folder_comes_back_while_the_server_is_away() {
    let f = fx();
    let (mut a, mut b, mems) = index_on_both(&f);
    let offline = |e: &mut Engine| {
        e.collect();
        e.finish(false, Some("the fleet server doesn't answer".into()));
    };
    std::fs::remove_dir_all(&mems[0]).unwrap();
    offline(&mut a);
    starts_anew(&mems[0]);
    offline(&mut a);
    offline(&mut a);
    nothing_lost(&f, &mut a, &mut b, &mems);
}

#[test]
fn the_index_survives_when_the_agent_starts_again_before_the_folder_is_back() {
    let f = fx();
    let (mut a, mut b, mems) = index_on_both(&f);
    std::fs::remove_dir_all(&mems[0]).unwrap();
    pass(&f, &mut a);
    let repos = a.repos.clone();
    let mut a = engine(&f, 0, true);
    a.set_repo_places(repos);
    starts_anew(&mems[0]);
    nothing_lost(&f, &mut a, &mut b, &mems);
}

/// The note comes first and the index a pass later, with the server's already back or not.
#[test]
fn the_index_survives_when_it_is_written_after_the_first_note() {
    let f = fx();
    let (mut a, mut b, mems) = index_on_both(&f);
    std::fs::remove_dir_all(&mems[0]).unwrap();
    pass(&f, &mut a);
    write(&mems[0].join("new.md"), "new");
    pass(&f, &mut a);
    starts_anew(&mems[0]);
    nothing_lost(&f, &mut a, &mut b, &mems);
}

/// The clone moved, and a session wrote in its new place before the agent looked there.
#[test]
fn the_index_survives_a_moved_clone() {
    let f = fx();
    let (mut a, mut b, mut mems) = index_on_both(&f);
    let h = &f.homes[0];
    mems[0] = memory_dir(&h.join(".claude-personal"), &h.join("work/app"));
    a.set_repo_places(vec![RepoPlace {
        path: h.join("work/app"),
        key: "git__github.com__acme__app".into(),
    }]);
    starts_anew(&mems[0]);
    nothing_lost(&f, &mut a, &mut b, &mems);
}

/// Moved away and back unchanged: a line another machine took out meanwhile isn't brought back.
#[test]
fn a_memory_folder_that_comes_back_as_it_was_takes_the_fleets_newer_index() {
    let f = fx();
    let (mut a, mut b, mems) = index_on_both(&f);
    let aside = f.homes[0].join("aside");
    std::fs::rename(&mems[0], &aside).unwrap();
    a.collect();
    a.finish(false, None);
    write(&mems[1].join("MEMORY.md"), "- [n1](n1.md)\n");
    pass(&f, &mut b);
    std::fs::rename(&aside, &mems[0]).unwrap();
    for _ in 0..2 {
        pass(&f, &mut a);
        pass(&f, &mut b);
    }
    for mem in &mems {
        assert_eq!(read(&mem.join("MEMORY.md")), "- [n1](n1.md)\n");
    }
}

/// One whose index can't be written, or isn't a plain file, is tried a few times. Then it is quiet again,
/// the fleet keeps its index, and a deletion spreads as ever.
#[test]
fn an_index_that_cannot_meet_the_fleets_is_given_up_and_replaces_nothing() {
    for linked in [true, false] {
        let f = fx();
        let (mut a, mut b, mems) = index_on_both(&f);
        std::fs::remove_dir_all(&mems[0]).unwrap();
        pass(&f, &mut a);
        for n in ["n0", "n1"] {
            write(
                &mems[0].join(format!("{n}.md")),
                &read(&mems[1].join(format!("{n}.md"))),
            );
        }
        let index = mems[0].join("MEMORY.md");
        let mode = |m: u32| {
            let mode = std::fs::Permissions::from_mode(m);
            std::fs::set_permissions(&mems[0], mode).unwrap();
        };
        if linked {
            let aside = f.homes[0].join("aside.md");
            write(&aside, "- [new](new.md)\n");
            std::os::unix::fs::symlink(&aside, &index).unwrap();
        } else {
            write(&index, "- [new](new.md)\n");
            mode(0o555);
        }
        let mut said = 0;
        for _ in 0..6 {
            let problems = pass_loose(&f, &mut a);
            said += (problems.iter().filter(|p| p.contains("in 3 tries"))).count();
        }
        // From the third try on, for as long as it is held back.
        assert_eq!(said, 4, "linked: {linked}");
        a.collect();
        assert_ne!(
            a.since(),
            0,
            "linked: {linked}: it asks for everything for good"
        );
        pass_loose(&f, &mut b);
        assert_eq!(read(&mems[1].join("MEMORY.md")), INDEX);
        mode(0o755);
        std::fs::remove_file(mems[0].join("n1.md")).unwrap();
        pass_loose(&f, &mut a);
        pass_loose(&f, &mut b);
        assert!(!mems[1].join("n1.md").exists(), "linked: {linked}");
        // Once it can be written, and changes, it meets the fleet's after all.
        std::fs::remove_file(&index).unwrap();
        write(&index, "- [new](new.md)\n- [more](more.md)\n");
        pass_loose(&f, &mut a);
        pass_loose(&f, &mut b);
        let all = format!("{INDEX}- [new](new.md)\n- [more](more.md)\n");
        assert_eq!(read(&mems[1].join("MEMORY.md")), all);
    }
}

#[test]
fn the_index_survives_when_a_part_of_the_folder_cannot_be_read() {
    // Whether the index is read before the folder that can't be goes by the directory's order.
    for sub in ["a", "b", "c", "d", "e", "f"] {
        let f = fx();
        let (mut a, mut b, mems) = index_on_both(&f);
        std::fs::remove_dir_all(&mems[0]).unwrap();
        pass(&f, &mut a);
        starts_anew(&mems[0]);
        let sub = mems[0].join(sub);
        std::fs::create_dir(&sub).unwrap();
        let mode = |m: u32| std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(m));
        mode(0o000).unwrap();
        for _ in 0..5 {
            pass_loose(&f, &mut a);
            pass_loose(&f, &mut b);
            assert!(read(&mems[1].join("MEMORY.md")).starts_with(INDEX));
        }
        mode(0o755).unwrap();
        nothing_lost(&f, &mut a, &mut b, &mems);
    }
}

/// The repo is found at a worktree of the same clone now, which has a memory folder of its own.
#[test]
fn the_index_survives_when_only_the_memory_folder_is_another() {
    let f = fx();
    let (mut a, mut b, mut mems) = index_on_both(&f);
    let h = &f.homes[0];
    let (key, main) = ("git__github.com__acme__app", a.main_of(&a.repos[0]));
    let path = h.join("work/app");
    mems[0] = memory_dir(&h.join(".claude-personal"), &path);
    a.set_repo_places(vec![RepoPlace {
        path: path.clone(),
        key: key.into(),
    }]);
    a.mains.insert(path, (main, Instant::now()));
    starts_anew(&mems[0]);
    nothing_lost(&f, &mut a, &mut b, &mems);
}

/// Nor where this machine never had the fleet's index: another one wrote the first while the folder was away.
#[test]
fn an_index_that_cannot_meet_one_it_never_knew_is_held_too() {
    let f = fx();
    let (mut a, mut b, mems) = notes_on_both(&f, 2);
    std::fs::remove_dir_all(&mems[0]).unwrap();
    pass(&f, &mut a);
    write(&mems[1].join("MEMORY.md"), INDEX);
    pass(&f, &mut b);
    starts_anew(&mems[0]);
    let mode = |m: u32| {
        let mode = std::fs::Permissions::from_mode(m);
        std::fs::set_permissions(&mems[0], mode).unwrap();
    };
    mode(0o555);
    for _ in 0..7 {
        pass_loose(&f, &mut a);
        pass_loose(&f, &mut b);
        assert_eq!(read(&mems[1].join("MEMORY.md")), INDEX);
    }
    mode(0o755);
}
