//! `fleet onboard` against a fake machine and a fake fleet server: what runs where, and that the
//! join code only ever travels on stdin.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use super::*;
use crate::fleet::proto::{ProfileInfo, Repo};
use crate::fleet::setup::RepoSpec;

const CODE: &str =
    "ptj1.eyJ1cmwiOiJodHRwczovL2ZsZWV0LmV4YW1wbGUubGFuOjM0NzAiLCJjb2RlIjoiczNjcjN0In0";

#[derive(Debug, Clone)]
struct Call {
    command: String,
    stdin: Option<String>,
    tty: bool,
}

#[derive(Default)]
struct Fake {
    calls: Vec<Call>,
    ssh_fails: bool,
    /// The exit status of the setup script's runs, in turn (then 0).
    script_status: Vec<i32>,
    upload_path: Option<String>,
}

impl Remote for Fake {
    fn run(&mut self, command: &str, stdin: Option<&[u8]>) -> anyhow::Result<RemoteOutput> {
        self.calls.push(Call {
            command: command.into(),
            stdin: stdin.map(|s| String::from_utf8(s.to_vec()).unwrap()),
            tty: false,
        });
        if self.ssh_fails {
            return Ok(RemoteOutput {
                status: remote::SSH_FAILED,
                stdout: String::new(),
                stderr: "me@mini-1.example.lan: Permission denied (publickey).\n".into(),
            });
        }
        let stdout = if command == UPLOAD {
            self.upload_path
                .clone()
                .unwrap_or_else(|| "/var/folders/xy/T/pooltime-setup.Ab12Cd\n".into())
        } else {
            String::new()
        };
        Ok(RemoteOutput {
            status: 0,
            stdout,
            stderr: String::new(),
        })
    }

    fn run_interactive(&mut self, command: &str) -> anyhow::Result<i32> {
        self.calls.push(Call {
            command: command.into(),
            stdin: None,
            tty: true,
        });
        Ok(if self.script_status.is_empty() {
            0
        } else {
            self.script_status.remove(0)
        })
    }
}

struct FakeApi {
    admin: bool,
    url: String,
    others: Vec<MachineInfo>,
    online: Cell<bool>,
    scripts: RefCell<Vec<SetupOptions>>,
}

impl FakeApi {
    fn new() -> FakeApi {
        FakeApi {
            admin: true,
            url: "https://fleet.example.lan:3470".into(),
            others: Vec::new(),
            online: Cell::new(true),
            scripts: RefCell::default(),
        }
    }
}

fn machine(name: &str, online: bool, repos: &[&str], profiles: &[&str]) -> MachineInfo {
    MachineInfo {
        update: None,
        ssh_open: None,
        restart: None,
        name: name.into(),
        host: format!("{name}.example.lan"),
        user: "me".into(),
        ssh: Some(format!("me@{name}.example.lan")),
        claude_cmd: None,
        cc_version: Some("2.1.0".into()),
        online,
        repos: repos
            .iter()
            .map(|r| Repo {
                name: r.to_string(),
                path: format!("/Users/me/git/{r}"),
                project: None,
            })
            .collect(),
        load: Default::default(),
        capabilities: Vec::new(),
        resources: Default::default(),
        pooltime_version: Some("1.9.0".into()),
        role: None,
        location: None,
        capacity: None,
        profiles: profiles
            .iter()
            .map(|id| ProfileInfo {
                id: id.to_string(),
                label: id.to_string(),
                default: false,
                pooled: true,
                missing: false,
                claude_version: None,
                commands: Vec::new(),
                default_model: None,
                takes_messages: None,
            })
            .collect(),
    }
}

impl FleetApi for FakeApi {
    async fn check(&self, _name: &str, _opts: &SetupOptions) -> anyhow::Result<String> {
        if self.admin {
            Ok(self.url.clone())
        } else {
            anyhow::bail!("this view (laptop) isn't an admin of the fleet server")
        }
    }

    async fn setup_script(&self, name: &str, opts: &SetupOptions) -> anyhow::Result<SetupScript> {
        self.scripts.borrow_mut().push(opts.clone());
        Ok(SetupScript(setup::script(
            name,
            CODE,
            opts,
            &setup::Render::default(),
            None,
        )))
    }

    async fn machines(&self) -> anyhow::Result<Vec<MachineInfo>> {
        let mut all = self.others.clone();
        all.push(machine(
            "mini-1",
            self.online.get(),
            &["app", "web"],
            &["claude-personal"],
        ));
        Ok(all)
    }
}

fn plan() -> Plan {
    Plan {
        target: "me@mini-1.example.lan".into(),
        name: "mini-1".into(),
        opts: SetupOptions {
            repos: vec![
                RepoSpec {
                    name: "app".into(),
                    url: "https://github.com/example/app.git".into(),
                },
                RepoSpec {
                    name: "web".into(),
                    url: "https://github.com/example/web.git".into(),
                },
            ],
            ssh: Some("me@mini-1.example.lan".into()),
            ..Default::default()
        },
        dry_run: false,
        verify_wait: Duration::ZERO,
        verify_every: Duration::from_millis(1),
    }
}

async fn go(plan: &Plan, fake: &mut Fake, api: &FakeApi) -> (Outcome, String) {
    let mut lines = Vec::new();
    let outcome = onboard(plan, fake, api, &mut |l| lines.push(l.to_string()))
        .await
        .unwrap();
    (outcome, lines.join("\n"))
}

fn assert_code_only_on_stdin(fake: &Fake, out: &str) {
    for c in &fake.calls {
        assert!(!c.command.contains(CODE), "code in {:?}", c.command);
    }
    assert!(!out.contains(CODE), "code printed:\n{out}");
}

#[tokio::test]
async fn the_setup_script_goes_over_on_stdin_and_runs_on_a_terminal() {
    let plan = plan();
    let mut fake = Fake::default();
    let api = FakeApi::new();
    let (outcome, out) = go(&plan, &mut fake, &api).await;
    assert_eq!(outcome, Outcome::Done, "{out}");
    assert_eq!(fake.calls.len(), 3, "{:?}", fake.calls);
    // SSH works; the script is copied to a private file (on stdin); then run on a terminal
    // (sudo), and removed.
    assert_eq!(fake.calls[0].command, "true");
    assert_eq!(fake.calls[1].command, UPLOAD);
    assert!(fake.calls[1].command.starts_with("umask 077;"));
    let sent = fake.calls[1].stdin.as_deref().unwrap();
    assert!(sent.contains(&format!("P_CODE='{CODE}'")));
    assert!(sent.contains("P_NAME='mini-1'"));
    assert!(fake.calls[2].tty);
    assert_eq!(
        fake.calls[2].command,
        "sh '/var/folders/xy/T/pooltime-setup.Ab12Cd'; rc=$?; rm -f '/var/folders/xy/T/pooltime-setup.Ab12Cd'; exit $rc"
    );
    assert_code_only_on_stdin(&fake, &out);
    // The script carries what was asked for; views attach with the same target.
    let opts = &api.scripts.borrow()[0];
    assert_eq!(opts.ssh.as_deref(), Some("me@mini-1.example.lan"));
    assert_eq!(opts.repos.len(), 2);
    assert!(out.contains("not through this computer"), "{out}");
    assert!(out.contains("✓ mini-1 is online"), "{out}");
    assert!(out.contains("repos: app, web"), "{out}");
}

#[tokio::test]
async fn a_stopped_script_stops_and_the_next_run_starts_it_again_with_a_new_code() {
    let plan = plan();
    let mut fake = Fake {
        script_status: vec![1],
        ..Default::default()
    };
    let api = FakeApi::new();
    let (outcome, out) = go(&plan, &mut fake, &api).await;
    assert_eq!(outcome, Outcome::Stopped);
    assert!(out.contains("the setup script stopped (exit 1)"), "{out}");
    assert!(!out.contains("Verify"), "{out}");
    // Its copy, with the code in it, is removed even if ssh dropped before the script could.
    assert_eq!(
        fake.calls.last().unwrap().command,
        "rm -f '/var/folders/xy/T/pooltime-setup.Ab12Cd'"
    );
    let (outcome, out) = go(&plan, &mut fake, &api).await;
    assert_eq!(outcome, Outcome::Done, "{out}");
    assert_eq!(api.scripts.borrow().len(), 2);
    assert_eq!(fake.calls.iter().filter(|c| c.tty).count(), 2);
}

#[tokio::test]
async fn no_ssh_says_how_to_turn_it_on_and_makes_no_code() {
    let plan = plan();
    let mut fake = Fake {
        ssh_fails: true,
        ..Default::default()
    };
    let api = FakeApi::new();
    let (outcome, out) = go(&plan, &mut fake, &api).await;
    assert_eq!(outcome, Outcome::Stopped);
    assert!(api.scripts.borrow().is_empty());
    assert_eq!(fake.calls.len(), 1);
    assert!(out.contains("Remote Login"), "{out}");
    assert!(out.contains("ssh-copy-id me@mini-1.example.lan"), "{out}");
    assert!(out.contains("Permission denied"), "{out}");
    assert!(out.contains("add-machine"), "{out}");
}

#[tokio::test]
async fn a_view_that_is_not_an_admin_stops_before_ssh() {
    let plan = plan();
    let mut fake = Fake::default();
    let mut api = FakeApi::new();
    api.admin = false;
    let (outcome, out) = go(&plan, &mut fake, &api).await;
    assert_eq!(outcome, Outcome::Stopped);
    assert!(fake.calls.is_empty());
    assert!(out.contains("isn't an admin"), "{out}");
}

#[tokio::test]
async fn a_server_url_only_the_server_reaches_stops_before_ssh() {
    let plan = plan();
    let mut fake = Fake::default();
    let mut api = FakeApi::new();
    for url in [
        "https://127.0.0.1:3470",
        "https://localhost:3470",
        "https://[::1]:3470",
    ] {
        api.url = url.into();
        let (outcome, out) = go(&plan, &mut fake, &api).await;
        assert_eq!(outcome, Outcome::Stopped, "{url}");
        assert!(out.contains("join-url"), "{out}");
    }
    assert!(fake.calls.is_empty());
}

#[tokio::test]
async fn a_dry_run_prints_the_script_without_a_code_and_touches_nothing() {
    let mut plan = plan();
    plan.dry_run = true;
    plan.opts.role = Some("heavy".into());
    let mut fake = Fake::default();
    let api = FakeApi::new();
    let (outcome, out) = go(&plan, &mut fake, &api).await;
    assert_eq!(outcome, Outcome::Done, "{out}");
    assert!(fake.calls.is_empty());
    assert!(api.scripts.borrow().is_empty());
    assert!(out.contains("P_CODE='<join code>'"), "{out}");
    assert!(out.contains("P_ROLE='heavy'"), "{out}");
    assert!(out.contains("P_PROFILE='~/.claude-personal'"), "{out}");
    assert!(out.contains("# (the project's install.sh)"), "{out}");
    assert!(
        !out.contains("pooltime-install:"),
        "install.sh body shown:\n{out}"
    );
}

#[tokio::test]
async fn an_odd_upload_path_is_never_run() {
    let plan = plan();
    for path in [
        "",
        "/tmp/x; rm -rf ~",
        "relative/pooltime-setup.x",
        "/tmp/other.x",
    ] {
        let mut fake = Fake {
            upload_path: Some(path.into()),
            ..Default::default()
        };
        let api = FakeApi::new();
        let (outcome, out) = go(&plan, &mut fake, &api).await;
        assert_eq!(outcome, Outcome::Stopped, "{path}");
        assert!(out.contains("copying the setup script"), "{out}");
        assert!(fake.calls.iter().all(|c| !c.tty), "{path}");
    }
}

#[tokio::test]
async fn an_agent_that_never_shows_online_stops_with_where_to_look() {
    let plan = plan();
    let mut fake = Fake::default();
    let api = FakeApi::new();
    api.online.set(false);
    let (outcome, out) = go(&plan, &mut fake, &api).await;
    assert_eq!(outcome, Outcome::Stopped);
    assert!(out.contains("mini-1 is offline"), "{out}");
    assert!(out.contains("pooltime agent doctor"), "{out}");
}

#[tokio::test]
async fn a_profile_no_other_machine_serves_is_warned_about_but_not_refused() {
    let mut plan = plan();
    plan.opts.profile = Some("~/.claude-fleet".into());
    let mut fake = Fake::default();
    let mut api = FakeApi::new();
    api.others = vec![machine(
        "laptop-agent",
        true,
        &[],
        &["claude-personal", "default"],
    )];
    let (outcome, out) = go(&plan, &mut fake, &api).await;
    assert_eq!(outcome, Outcome::Done, "{out}");
    assert!(
        out.contains(
            "\"claude-fleet\", which no other machine serves (they serve claude-personal, default)"
        ),
        "{out}"
    );
    // The fleet's default profile, ~/.claude-personal: nothing to say.
    plan.opts.profile = None;
    let (_, out) = go(&plan, &mut Fake::default(), &api).await;
    assert!(!out.contains("no other machine serves"), "{out}");
}

#[test]
fn profile_ids_and_remote_folders() {
    assert_eq!(profile_id("~/.claude-personal"), "claude-personal");
    assert_eq!(profile_id("~/.claude-personal/"), "claude-personal");
    assert_eq!(profile_id("/srv/claude/.claude-work"), "claude-work");
    assert_eq!(profile_id("~/.claude"), "default");
    assert_eq!(profile_id("~/.."), "profile");
    let home = std::path::Path::new("/Users/laptop-user");
    assert_eq!(
        remote_profile("/Users/laptop-user/.claude-x", home),
        "~/.claude-x"
    );
    assert_eq!(remote_profile("~/.claude-x", home), "~/.claude-x");
    assert_eq!(
        remote_profile("/Users/laptop-user", home),
        "/Users/laptop-user"
    );
}

#[test]
fn plans_refuse_what_the_shell_could_misread() {
    assert!(plan().validate().is_ok());
    type Change = Box<dyn Fn(&mut Plan)>;
    let bad: Vec<Change> = vec![
        Box::new(|p| p.target = "-oProxyCommand=evil".into()),
        Box::new(|p| p.name = "mini 1".into()),
        Box::new(|p| p.opts.repos[0].name = "../x".into()),
        Box::new(|p| p.opts.repos[0].name = "..".into()),
        Box::new(|p| p.opts.repos[0].url = "--upload-pack=evil".into()),
        Box::new(|p| p.opts.repos[0].url = "https://x\nrm -rf ~".into()),
        Box::new(|p| p.opts.repos[0].url = "https://x/$(id)".into()),
        Box::new(|p| p.opts.repos[1].name = "app".into()),
        Box::new(|p| p.opts.profile = Some("a b".into())),
        Box::new(|p| p.opts.role = Some("huge".into())),
        Box::new(|p| p.opts.capacity = Some(0)),
    ];
    for change in bad {
        let mut p = plan();
        change(&mut p);
        assert!(p.validate().is_err(), "{p:?}");
    }
}
