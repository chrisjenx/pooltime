use std::sync::Mutex;

use super::*;

/// Prints whatever `values` holds for the tool, or says it isn't signed in.
#[derive(Default)]
struct FakeReader {
    values: Mutex<BTreeMap<String, String>>,
}

impl FakeReader {
    fn set(&self, tool: &str, v: &str) {
        self.values.lock().unwrap().insert(tool.into(), v.into());
    }
}

#[async_trait]
impl Reader for FakeReader {
    async fn read(&self, tool: &Tool) -> Result<String, String> {
        self.values
            .lock()
            .unwrap()
            .get(&tool.name)
            .cloned()
            .ok_or_else(|| "not signed in".into())
    }
}

/// Records what it was sent; fails while `fail` is set.
#[derive(Default)]
struct FakeSender {
    sent: Mutex<Vec<SecretAdoptRequest>>,
    fail: Mutex<Option<String>>,
}

#[async_trait]
impl Sender for FakeSender {
    async fn send(&self, req: &SecretAdoptRequest) -> Result<SecretAdoptAnswer, String> {
        if let Some(e) = self.fail.lock().unwrap().clone() {
            return Err(e);
        }
        self.sent.lock().unwrap().push(req.clone());
        Ok(SecretAdoptAnswer {
            changed: req.values.keys().cloned().collect(),
            unchanged: vec![],
            kept: vec![],
        })
    }
}

fn tool(name: &str, env: &[&str]) -> Tool {
    Tool {
        name: name.into(),
        command: vec![name.into()],
        env: env.iter().map(|s| s.to_string()).collect(),
        unset: vec![],
    }
}

async fn pass(
    dir: &Path,
    tools: Vec<Tool>,
    r: &FakeReader,
    s: &FakeSender,
    now_ms: u64,
    force: bool,
) -> Vec<(String, Outcome)> {
    run(&Pass {
        tools,
        state_dir: dir,
        reader: r,
        sender: s,
        now_ms,
        dry_run: false,
        force,
    })
    .await
}

#[test]
fn gh_is_built_in_and_agent_toml_adds_replaces_and_skips() {
    let names =
        |c: &CredentialsConfig| -> Vec<String> { tools(c).into_iter().map(|t| t.name).collect() };
    let gh = &builtin()[0];
    assert_eq!(gh.command, ["gh", "auth", "token"]);
    assert!(gh.unset.contains(&"GITHUB_TOKEN".to_owned()));
    assert_eq!(gh.env, ["GH_TOKEN", "GITHUB_PERSONAL_ACCESS_TOKEN"]);
    assert_eq!(names(&CredentialsConfig::default()), ["gh"]);

    let cfg: CredentialsConfig = toml::from_str(
        r#"
        adopt = true
        [[tools]]
        name = "stripe"
        command = ["stripe-key"]
        env = ["STRIPE_API_KEY"]
        [[tools]]
        name = "gh"
        command = ["gh", "auth", "token", "--hostname", "github.example.com"]
        env = ["GH_TOKEN"]
        "#,
    )
    .unwrap();
    let ts = tools(&cfg);
    assert_eq!(ts.len(), 2);
    assert_eq!(
        ts[0].env,
        ["GH_TOKEN"],
        "agent.toml's gh replaces the built-in one"
    );
    assert_eq!(ts[1].name, "stripe");

    let cfg = CredentialsConfig {
        skip: vec!["gh".into()],
        ..cfg
    };
    assert_eq!(names(&cfg), ["stripe"]);
    assert!(CredentialsConfig::default().is_default());
}

#[test]
fn a_tool_that_would_set_a_dangerous_variable_is_refused() {
    assert_eq!(invalid(&builtin()[0]), None);
    assert!(invalid(&tool("x", &["PATH"])).unwrap().contains("PATH"));
    assert!(invalid(&tool("x", &["ANTHROPIC_BASE_URL"])).is_some());
    assert!(invalid(&tool("x", &[])).is_some());
    assert!(invalid(&tool("bad name", &["X_TOKEN"])).is_some());
    let mut t = tool("x", &["X_TOKEN"]);
    t.command.clear();
    assert!(invalid(&t).unwrap().contains("no command"));
}

#[tokio::test]
async fn a_sign_in_is_published_once_and_again_only_when_it_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (r, s) = (FakeReader::default(), FakeSender::default());
    let gh = || builtin();

    // Not signed in: nothing sent.
    let out = pass(dir.path(), gh(), &r, &s, 1_000, false).await;
    assert!(matches!(&out[0].1, Outcome::NotSignedIn(_)), "{out:?}");
    assert!(s.sent.lock().unwrap().is_empty());

    r.set("gh", "gho_first");
    let out = pass(dir.path(), gh(), &r, &s, 2_000, false).await;
    assert_eq!(
        out[0].1,
        Outcome::Published {
            changed: vec!["GH_TOKEN".into(), "GITHUB_PERSONAL_ACCESS_TOKEN".into()],
            kept: vec![],
        }
    );
    {
        let sent = s.sent.lock().unwrap();
        assert_eq!(sent[0].tool, "gh");
        assert_eq!(sent[0].values["GH_TOKEN"], "gho_first");
        assert_eq!(sent[0].values["GITHUB_PERSONAL_ACCESS_TOKEN"], "gho_first");
    }

    // The same again: not sent, unless asked from the terminal.
    let out = pass(dir.path(), gh(), &r, &s, 3_000, false).await;
    assert_eq!(out[0].1, Outcome::Unchanged);
    assert_eq!(s.sent.lock().unwrap().len(), 1);
    pass(dir.path(), gh(), &r, &s, 3_500, true).await;
    assert_eq!(s.sent.lock().unwrap().len(), 2);

    // Signed in again (a new token): sent.
    r.set("gh", "gho_second");
    pass(dir.path(), gh(), &r, &s, 4_000, false).await;
    assert_eq!(s.sent.lock().unwrap().len(), 3);
    assert_eq!(s.sent.lock().unwrap()[2].values["GH_TOKEN"], "gho_second");

    // Unchanged for six hours: sent again, in case the server lost it.
    pass(dir.path(), gh(), &r, &s, 4_000 + RESEND_AFTER_MS, false).await;
    assert_eq!(s.sent.lock().unwrap().len(), 4);

    // The state file holds a digest, never the value.
    let state = std::fs::read_to_string(dir.path().join(STATE_FILE)).unwrap();
    assert!(!state.contains("gho_"), "{state}");
    assert_eq!(
        published(dir.path())["gh"],
        (4_000 + RESEND_AFTER_MS, gh()[0].env.clone())
    );
}

#[tokio::test]
async fn a_refused_send_is_tried_again_next_pass_and_dry_run_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (r, s) = (FakeReader::default(), FakeSender::default());
    r.set("gh", "gho_x");

    let out = run(&Pass {
        tools: builtin(),
        state_dir: dir.path(),
        reader: &r,
        sender: &s,
        now_ms: 1,
        dry_run: true,
        force: true,
    })
    .await;
    assert!(matches!(&out[0].1, Outcome::WouldPublish(n) if n.len() == 2));
    assert!(s.sent.lock().unwrap().is_empty());

    *s.fail.lock().unwrap() = Some("laptop may not publish its sign-ins".into());
    let out = pass(dir.path(), builtin(), &r, &s, 2, false).await;
    assert!(matches!(&out[0].1, Outcome::Failed(e) if e.contains("may not")));
    assert!(describe(&out)[0].starts_with("gh: not published: "));

    *s.fail.lock().unwrap() = None;
    let out = pass(dir.path(), builtin(), &r, &s, 3, false).await;
    assert!(matches!(&out[0].1, Outcome::Published { .. }), "{out:?}");
}

#[tokio::test]
async fn describe_never_shows_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let (r, s) = (FakeReader::default(), FakeSender::default());
    r.set("gh", "gho_secretvalue");
    let out = pass(dir.path(), builtin(), &r, &s, 1, false).await;
    for l in describe(&out) {
        assert!(!l.contains("gho_secretvalue"), "{l}");
    }
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[tokio::test]
async fn the_command_reports_its_own_sign_in_not_a_published_one() {
    let dir = tempfile::tempdir().unwrap();
    let reader = CommandReader {
        extra_dirs: vec![dir.path().to_path_buf()],
    };
    // A tool that, like gh, prefers GH_TOKEN when it is set.
    script(
        dir.path(),
        "pt-test-tool",
        r#"if [ -n "$GH_TOKEN" ]; then echo "$GH_TOKEN"; else echo "  own_token  "; fi"#,
    );
    let t = Tool {
        name: "t".into(),
        command: vec!["pt-test-tool".into()],
        env: vec!["GH_TOKEN".into()],
        unset: vec![],
    };
    // The variable is taken out of the command's environment whatever the agent's holds.
    let v = reader.read(&t).await.unwrap();
    assert_eq!(v, "own_token");

    script(dir.path(), "pt-test-out", "exit 1");
    let mut t2 = t.clone();
    t2.command = vec!["pt-test-out".into()];
    assert!(reader
        .read(&t2)
        .await
        .unwrap_err()
        .contains("not signed in"));

    script(dir.path(), "pt-test-words", "echo two words");
    t2.command = vec!["pt-test-words".into()];
    assert!(reader
        .read(&t2)
        .await
        .unwrap_err()
        .contains("didn't print one credential"));

    t2.command = vec!["pt-test-missing-xyz".into()];
    assert!(reader
        .read(&t2)
        .await
        .unwrap_err()
        .contains("isn't installed"));

    // An absolute path is used as it is.
    let abs = script(dir.path(), "pt-test-abs", "echo abs_token");
    t2.command = vec![abs.to_string_lossy().into_owned()];
    assert_eq!(reader.read(&t2).await.unwrap(), "abs_token");
}
