//! `pooltime view`: the fleet's sessions on this terminal.

use anyhow::Context as _;
use clap::{Args, Subcommand};

use crate::config::Paths;
use crate::fleet::proto::StartOn;
use crate::fleet::view;
use crate::fleet::view::client::{Client, ViewConfig};

#[derive(Debug, Args)]
pub struct ViewArgs {
    #[command(subcommand)]
    pub cmd: Option<ViewCmd>,
    /// Print the fleet snapshot as JSON and exit.
    #[arg(long)]
    pub json: bool,
    /// Show one Claude Code profile (`claude-work`, `default`); by default the view follows
    /// `CLAUDE_CONFIG_DIR`, and shows every profile when it is unset.
    #[arg(
        long,
        value_name = "ID",
        conflicts_with = "all_profiles",
        global = true
    )]
    pub profile: Option<String>,
    /// Show every profile, whatever `CLAUDE_CONFIG_DIR` says.
    #[arg(long, global = true)]
    pub all_profiles: bool,
    /// Say by the exit code whether the view would start with these arguments (an open view asks
    /// this of a newer version before it lets that take its place).
    #[arg(long, hide = true)]
    pub start_check: bool,
}

#[derive(Debug, Subcommand)]
pub enum ViewCmd {
    /// Join a fleet server with a code from `pooltime server add-view`.
    Join { code: String },
    /// The status of the pool the fleet server runs in (admin token).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Sign an account of the fleet server's pool in from here (admin token): open the URL in
    /// any browser and paste the code it shows. Creates the account when new.
    Login {
        name: String,
        /// Email to pre-fill on the sign-in page.
        #[arg(long)]
        email: Option<String>,
        #[command(flatten)]
        signin: crate::cli::accounts::SignInFlags,
    },
    /// Removed: says so, whatever follows it.
    #[command(hide = true, disable_help_flag = true)]
    Assistant {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<std::ffi::OsString>,
    },
    /// Start a session in REPO with PROMPT and print its id (for scripts and smoke tests). The
    /// server places it unless `--machine` says where; `--profile` starts it in that profile.
    Start {
        /// A repo name a machine reports, a GitHub project (`owner/repo`), or `@home` for a
        /// session with no project (in a new folder of its own).
        repo: String,
        /// The task.
        prompt: String,
        /// The machine to start it on, or `@remote` / `@local` for the server to pick one there.
        /// By default, where `pooltime view start-on` says.
        #[arg(long, value_name = "M")]
        machine: Option<String>,
        /// Its name; by default the prompt's first words.
        #[arg(long)]
        name: Option<String>,
        /// A folder inside the repo to start in.
        #[arg(long, value_name = "DIR")]
        subdir: Option<String>,
        /// Print the server's answer as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show or set where new sessions start when nobody names a machine, for the whole fleet:
    /// yours from the view, the phone app and Slack, and those agents start.
    StartOn {
        /// `remote`: a machine you reach over the network; `local`: one you work at; `any`:
        /// whichever has the most headroom. When none at that location can take a session, it
        /// starts on another.
        #[arg(value_name = "remote|local|any", value_parser = StartOn::parse)]
        place: Option<StartOn>,
    },
    /// Send TEXT to a session as the user's next message.
    Reply {
        /// The session id (or a unique start of one).
        id: String,
        text: String,
        #[arg(long)]
        json: bool,
    },
    /// What a session shows now: its open question, latest text and recent tool calls.
    Peek {
        /// The session id (or a unique start of one).
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Stop a session.
    Stop {
        /// The session id (or a unique start of one).
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Remove a session from the fleet's list (as the view's remove does).
    Remove {
        /// The session id (or a unique start of one).
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Bring the list that a try-out kept in a folder of files into pooltime, after your yes.
    TakeOver(crate::cli::take_over::TakeOverArgs),
    /// Open a session on MACHINE through the fleet server, in this terminal (what the view runs
    /// in place of ssh). Exits with the session's code.
    #[command(hide = true)]
    AttachPty {
        #[arg(long)]
        machine: String,
        /// The session's id.
        #[arg(long, conflicts_with = "spare", required_unless_present = "spare")]
        session: Option<String>,
        /// Connect first, then read the session id as one line from stdin.
        #[arg(long)]
        spare: bool,
        /// Give up reconnecting after this many seconds.
        #[arg(long, hide = true, default_value_t = view::attach_pty::GIVE_UP.as_secs())]
        give_up_secs: u64,
    },
}

const ASSISTANT_REMOVED: &str = "the Assistant and `pooltime view assistant` were removed:\n\
     https://github.com/chrisjenx/pooltime/issues/482";

pub async fn run(paths: &Paths, args: ViewArgs) -> anyhow::Result<i32> {
    if let Some(ViewCmd::Assistant { .. }) = args.cmd {
        eprintln!("{ASSISTANT_REMOVED}");
        return Ok(1);
    }
    let inside = || std::env::var_os("CLAUDECODE").is_some_and(|v| !v.is_empty());
    if matches!(args.cmd, Some(ViewCmd::Reply { .. })) && inside() {
        anyhow::bail!(
            "this sends the text as your own message, so it doesn't run inside a Claude Code \
             session: run it in a terminal of your own (a session has SendMessage)"
        );
    }
    let dir = paths.fleet_dir();
    if let Some(ViewCmd::Join { code }) = args.cmd {
        let cfg = view::join(&dir, &code).await?;
        println!("joined {} as {}", cfg.server, cfg.name);
        println!("next: pooltime view");
        return Ok(0);
    }
    if args.start_check {
        return view::upgrade::start_check(|| Client::new(&ViewConfig::load(&dir)?).map(drop));
    }
    let interactive = args.cmd.is_none() && !args.json;
    let before = interactive.then(|| view::upgrade::take(&dir)).flatten();
    let _screen = view::upgrade::GiveBack;
    let cfg = ViewConfig::load(&dir)?;
    if interactive && !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        anyhow::bail!("the view needs a terminal: `pooltime view --json` prints the sessions");
    }
    if let Some(ViewCmd::AttachPty {
        machine,
        session,
        give_up_secs,
        ..
    }) = &args.cmd
    {
        let give_up = std::time::Duration::from_secs(*give_up_secs);
        return view::attach_pty::run(cfg, machine, session.as_deref(), give_up).await;
    }
    match args.cmd {
        Some(ViewCmd::Status { json }) => {
            return crate::cli::status::run(&pool_client(&cfg)?, json).await;
        }
        Some(ViewCmd::Login {
            name,
            email,
            mut signin,
        }) => {
            // The pool's callback listener is on the server, not here.
            signin.mode = Some(crate::cli::accounts::Mode::Paste);
            let c = pool_client(&cfg)?;
            let saved =
                crate::cli::accounts::login(paths, Some(&c), &name, email.as_deref(), &signin)
                    .await?;
            return Ok(if saved { 0 } else { 1 });
        }
        _ => {}
    }
    let home = crate::config::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR");
    let profile = view::Profile::new(
        env_dir.as_deref(),
        args.profile.as_deref(),
        args.all_profiles,
        &home,
    );
    let cmd = match args.cmd {
        Some(ViewCmd::TakeOver(a)) => {
            return crate::cli::take_over::run(&Client::new(&cfg)?, a).await
        }
        Some(ViewCmd::StartOn { place }) => {
            let client = Client::new(&cfg)?;
            let was = client.snapshot().await?.start_on;
            if let (Some(on), Some(_)) = (place, was) {
                client.set_start_on(on).await?;
            }
            println!("{}", start_on_words(was, place)?);
            return Ok(0);
        }
        Some(
            cmd @ (ViewCmd::Start { .. }
            | ViewCmd::Reply { .. }
            | ViewCmd::Peek { .. }
            | ViewCmd::Stop { .. }
            | ViewCmd::Remove { .. }),
        ) => {
            return run_session(
                &Client::new(&cfg)?.passing_on("command"),
                args.profile.as_deref(),
                cmd,
            )
            .await
        }
        cmd => cmd,
    };
    debug_assert!(cmd.is_none());
    if args.json {
        let snap = Client::new(&cfg)?.snapshot().await?;
        let snap = view::model::filter_snapshot(snap, &profile.filter);
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(0);
    }
    view::run(cfg, &dir, paths, profile, before, false).await?;
    Ok(0)
}

/// What `pooltime view start-on` says: `was` is the server's setting before (`None`: an older
/// server has none), `set` the one just made.
fn start_on_words(was: Option<StartOn>, set: Option<StartOn>) -> anyhow::Result<String> {
    let on = |o: StartOn| match o {
        StartOn::Remote => "a remote machine",
        StartOn::Local => "a local machine",
        StartOn::Any => "any machine",
    };
    let was = was.context("the fleet server is too old for this setting: update pooltime there")?;
    Ok(match set {
        None => {
            let others: Vec<&str> = StartOn::ALL
                .into_iter()
                .filter(|o| *o != was)
                .map(StartOn::as_str)
                .collect();
            format!(
                "New sessions start on {}. Change it: pooltime view start-on {}",
                on(was),
                others.join("|")
            )
        }
        Some(new) if new == was => format!("New sessions already start on {}.", on(was)),
        Some(new) => format!(
            "New sessions now start on {} (was: {}).",
            on(new),
            was.as_str()
        ),
    })
}

/// `pooltime view start|reply|peek|stop|remove`, through the same fleet API the view uses. `profile`
/// is `--profile` as given (never the one `CLAUDE_CONFIG_DIR` implies). Exits 1 when the
/// machine refuses.
async fn run_session(client: &Client, profile: Option<&str>, cmd: ViewCmd) -> anyhow::Result<i32> {
    use serde_json::json;
    let (json, answer) = match cmd {
        ViewCmd::Start {
            repo,
            prompt,
            machine,
            name,
            subdir,
            json,
        } => {
            if prompt.trim().is_empty() {
                anyhow::bail!("describe the task: the prompt is empty");
            }
            if let Some(p) = profile {
                profile_refusal(&client.snapshot().await?, machine.as_deref(), p)
                    .map_or(Ok(()), |why| Err(anyhow::anyhow!(why)))?;
            }
            let name = name.unwrap_or_else(|| default_name(&prompt));
            let (machine, r) = client
                .dispatch(&view::client::NewSession {
                    repo: &repo,
                    subdir: subdir.as_deref(),
                    name: &name,
                    prompt: &prompt,
                    machine: machine.as_deref(),
                    attach: false,
                    images: &[],
                    client_ref: None,
                    profile,
                })
                .await?;
            let text = format!(
                "started {} on {machine}",
                r.session_id
                    .as_deref()
                    .or(r.job_id.as_deref())
                    .unwrap_or("a session")
            );
            let v = json!({
                "ok": r.ok, "machine": machine, "session_id": r.session_id,
                "job_id": r.job_id, "name": name, "error": r.error,
            });
            (json, Answer::of(r.ok, r.error, text, v))
        }
        ViewCmd::Reply { id, text, json } => {
            let id = resolve_session(client, &id).await?;
            let (machine, r) = client.reply(&id, &text, &[], None).await?;
            let v = json!({ "ok": r.ok, "machine": machine, "session_id": id, "error": r.error });
            let said = format!("sent to {id} on {machine}");
            (json, Answer::of(r.ok, r.error, said, v))
        }
        ViewCmd::Peek { id, json } => {
            let id = resolve_session(client, &id).await?;
            match client.peek(&id, None).await {
                Ok((machine, peek)) => {
                    let text = peek_text(&peek);
                    let v =
                        json!({ "ok": true, "machine": machine, "session_id": id, "peek": peek });
                    (json, Answer::of(true, None, text, v))
                }
                Err(e) => {
                    let error = format!("{e:#}");
                    let v = json!({ "ok": false, "session_id": id, "error": error });
                    (json, Answer::of(false, Some(error), String::new(), v))
                }
            }
        }
        ViewCmd::Stop { id, json } => {
            let id = resolve_session(client, &id).await?;
            let (machine, r) = client.session_action(&id, "stop").await?;
            let v = json!({ "ok": r.ok, "machine": machine, "session_id": id, "error": r.error });
            let said = format!("stopped {id} on {machine}");
            (json, Answer::of(r.ok, r.error, said, v))
        }
        ViewCmd::Remove { id, json } => {
            let id = resolve_session(client, &id).await?;
            let (machine, r) = client.session_action(&id, "remove").await?;
            let v = json!({ "ok": r.ok, "machine": machine, "session_id": id, "error": r.error, "note": r.note });
            let said = match &r.note {
                Some(note) => format!("removed {id}: {note}"),
                None => format!("removed {id} on {machine}"),
            };
            (json, Answer::of(r.ok, r.error, said, v))
        }
        _ => unreachable!("run_session takes start, reply, peek, stop and remove"),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&answer.json)?);
    } else if answer.ok {
        println!("{}", answer.text);
    }
    if !answer.ok {
        eprintln!(
            "{}",
            answer.error.as_deref().unwrap_or("the machine refused")
        );
        return Ok(1);
    }
    Ok(0)
}

/// Why a session can't be started in `profile` (on `machine`, else wherever the server places
/// it), the view's own rule: the server must forward a profile and the machine (or, placed by the
/// server, some online machine) take one. Otherwise the profile would be dropped silently and the
/// session start in the machine's default.
fn profile_refusal(
    snap: &crate::fleet::proto::Snapshot,
    machine: Option<&str>,
    profile: &str,
) -> Option<String> {
    use crate::fleet::proto::{capability, server_capability};
    if !snap
        .server_capabilities
        .iter()
        .any(|c| c == server_capability::PROFILES)
    {
        return Some(format!(
            "can't start in profile {profile}: the fleet server's pooltime is too old to pass a \
             profile on"
        ));
    }
    let takes = |m: &crate::fleet::proto::MachineInfo| {
        m.capabilities.iter().any(|c| c == capability::PROFILES)
    };
    match machine {
        Some(name) => match snap.machines.iter().find(|m| m.name == name) {
            Some(m) if takes(m) => None,
            Some(_) => Some(format!(
                "can't start in profile {profile}: {name}'s agent is too old to take a profile"
            )),
            // Unknown machine: the server says so.
            None => None,
        },
        None => (!snap.machines.iter().any(|m| m.online && takes(m))).then(|| {
            format!("can't start in profile {profile}: no online machine's agent takes a profile")
        }),
    }
}

/// What one of `start|reply|peek|stop|remove` answers.
struct Answer {
    ok: bool,
    error: Option<String>,
    text: String,
    json: serde_json::Value,
}

impl Answer {
    fn of(ok: bool, error: Option<String>, text: String, json: serde_json::Value) -> Answer {
        Answer {
            ok,
            error,
            text,
            json,
        }
    }
}

/// The session name the view would give `prompt`: its first few words.
fn default_name(prompt: &str) -> String {
    view::model::NewSession {
        machine: None,
        location: None,
        repo: None,
        subdir: None,
        folder: false,
        prompt: prompt.to_owned(),
    }
    .name()
}

/// `id`, or the one session in the fleet whose id starts with it.
async fn resolve_session(client: &Client, id: &str) -> anyhow::Result<String> {
    let id = id.trim();
    if id.is_empty() {
        anyhow::bail!("give a session id");
    }
    let snap = client.snapshot().await?;
    match_session(&snap, id)
}

fn match_session(snap: &crate::fleet::proto::Snapshot, id: &str) -> anyhow::Result<String> {
    let ids: Vec<&str> = snap
        .sessions
        .iter()
        .map(|s| s.info.session_id.as_str())
        .collect();
    if ids.contains(&id) {
        return Ok(id.to_owned());
    }
    let found: Vec<&str> = ids.into_iter().filter(|s| s.starts_with(id)).collect();
    match found.as_slice() {
        [one] => Ok((*one).to_owned()),
        // Not listed (yet): the server decides.
        [] => Ok(id.to_owned()),
        many => anyhow::bail!("{id} matches {} sessions: {}", many.len(), many.join(", ")),
    }
}

/// A peek for the terminal: the open question, then the latest text and tool calls.
fn peek_text(p: &pooltime_plugin::Peek) -> String {
    let mut out = Vec::new();
    if let Some(q) = &p.question {
        for q in &q.questions {
            out.push(format!("? {}", q.question));
            for o in &q.options {
                out.push(format!("  - {}", o.label));
            }
        }
    }
    if let Some(t) = &p.last_text {
        out.push(t.trim().to_owned());
    }
    for t in &p.tools {
        let status = match t.status {
            pooltime_plugin::ToolStatus::Running => "…",
            pooltime_plugin::ToolStatus::Ok => "✓",
            pooltime_plugin::ToolStatus::Error => "✗",
        };
        out.push(
            format!("{status} {} {}", t.name, t.summary)
                .trim_end()
                .to_owned(),
        );
    }
    if out.is_empty() {
        out.push("(nothing to show yet)".into());
    }
    out.join("\n")
}

/// The management API of the server's pool, reached with this view's token.
pub(super) fn pool_client(cfg: &ViewConfig) -> anyhow::Result<crate::cli::client::Client> {
    let http =
        crate::fleet::route::Http::new(&cfg.server, cfg.trust, &cfg.cert, &cfg.token, |b| b)?;
    Ok(crate::cli::client::Client::via_fleet(
        &cfg.server,
        http,
        cfg.token.clone(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        view: ViewArgs,
    }

    #[test]
    fn the_assistant_is_said_to_be_removed_whatever_follows_it() {
        use clap::CommandFactory;
        for rest in [
            &[][..],
            &["--json"],
            &["--help"],
            &["level", "o/shop", "safe", "--care", "strict"],
            &["no-such-thing", "--profile", "x"],
        ] {
            let argv = ["pooltime", "assistant"].iter().chain(rest);
            let cmd = Cli::try_parse_from(argv).unwrap().view.cmd;
            assert!(matches!(cmd, Some(ViewCmd::Assistant { .. })), "{rest:?}");
        }
        let help = Cli::command().render_long_help().to_string();
        assert!(!help.to_lowercase().contains("assistant"), "{help}");
    }

    #[test]
    fn start_on_parses_and_says_what_it_did() {
        let parse = |args: &[&str]| {
            let argv = [&["pooltime", "start-on"], args].concat();
            Cli::try_parse_from(argv).map(|c| match c.view.cmd {
                Some(ViewCmd::StartOn { place }) => place,
                other => panic!("not start-on: {other:?}"),
            })
        };
        assert_eq!(parse(&[]).unwrap(), None);
        assert_eq!(parse(&["local"]).unwrap(), Some(StartOn::Local));
        assert_eq!(parse(&["@remote"]).unwrap(), Some(StartOn::Remote));
        assert!(parse(&["moon"]).is_err());
        use StartOn::{Any, Local, Remote};
        let say = |was, set| start_on_words(was, set).unwrap();
        assert_eq!(
            say(Some(Remote), None),
            "New sessions start on a remote machine. Change it: pooltime view start-on local|any"
        );
        assert_eq!(
            say(Some(Remote), Some(Local)),
            "New sessions now start on a local machine (was: remote)."
        );
        assert_eq!(
            say(Some(Any), Some(Any)),
            "New sessions already start on any machine."
        );
        assert!(start_on_words(None, Some(Any)).is_err(), "an older server");
    }

    #[test]
    fn profile_may_come_before_or_after_a_subcommand() {
        let work = ["--profile", "claude-work"];
        let start = ["start", "app", "fix it"];
        for args in [
            [&work[..], &start].concat(),
            [&start[..1], &work, &start[1..]].concat(),
            [&start[..], &work].concat(),
        ] {
            let argv = [&["pooltime"], &args[..]].concat();
            let v = Cli::try_parse_from(argv).unwrap().view;
            assert_eq!(v.profile.as_deref(), Some("claude-work"), "{args:?}");
            assert!(matches!(v.cmd, Some(ViewCmd::Start { .. })), "{args:?}");
        }
        let all = [&["pooltime"], &start[..], &["--all-profiles"]].concat();
        assert!(Cli::try_parse_from(&all).unwrap().view.all_profiles);
        assert!(Cli::try_parse_from([&all[..], &work].concat()).is_err());
    }

    #[test]
    fn attach_pty_takes_a_session_or_spare() {
        let v = Cli::try_parse_from([
            "pooltime",
            "attach-pty",
            "--machine",
            "mini-1",
            "--session",
            "abc-1",
        ])
        .unwrap()
        .view;
        assert!(matches!(
            v.cmd,
            Some(ViewCmd::AttachPty { ref machine, session: Some(ref s), spare: false, give_up_secs: 120 })
                if machine == "mini-1" && s == "abc-1"
        ));
        let v = Cli::try_parse_from(["pooltime", "attach-pty", "--machine", "m", "--spare"])
            .unwrap()
            .view;
        assert!(matches!(
            v.cmd,
            Some(ViewCmd::AttachPty {
                session: None,
                spare: true,
                ..
            })
        ));
        for argv in [
            &["pooltime", "attach-pty", "--machine", "m"][..],
            &[
                "pooltime",
                "attach-pty",
                "--machine",
                "m",
                "--spare",
                "--session",
                "s",
            ],
        ] {
            assert!(Cli::try_parse_from(argv).is_err(), "{argv:?}");
        }
        // As the view passes them: joined, so a value starting with `-` is still a value.
        let v = Cli::try_parse_from(["pooltime", "attach-pty", "--machine=-m", "--session=-x1"])
            .unwrap()
            .view;
        assert!(matches!(
            v.cmd,
            Some(ViewCmd::AttachPty { ref machine, session: Some(ref s), .. })
                if machine == "-m" && s == "-x1"
        ));
    }

    #[test]
    fn session_commands_parse_and_ids_match_by_a_unique_start() {
        let v = Cli::try_parse_from([
            "pooltime",
            "start",
            "app",
            "fix it",
            "--machine",
            "mini-1",
            "--profile",
            "claude-work",
            "--json",
        ])
        .unwrap()
        .view;
        assert_eq!(v.profile.as_deref(), Some("claude-work"));
        assert!(matches!(
            v.cmd,
            Some(ViewCmd::Start { ref repo, ref prompt, machine: Some(ref m), json: true, .. })
                if repo == "app" && prompt == "fix it" && m == "mini-1"
        ));
        for sub in ["reply", "peek", "stop", "remove"] {
            let mut argv = vec!["pooltime", sub, "abc"];
            if sub == "reply" {
                argv.push("ok");
            }
            assert!(Cli::try_parse_from(argv).is_ok(), "{sub}");
        }
        assert!(Cli::try_parse_from(["pooltime", "reply", "abc"]).is_err());

        let mut snap = crate::fleet::proto::Snapshot::default();
        for id in ["abc-1", "abc-2", "xyz-1"] {
            let mut s = crate::fleet::proto::FleetSession {
                machine: "m".into(),
                info: Default::default(),
                offline_since: None,
                placement: None,
            };
            s.info.session_id = id.into();
            snap.sessions.push(s);
        }
        assert_eq!(match_session(&snap, "xyz").unwrap(), "xyz-1");
        assert_eq!(match_session(&snap, "abc-1").unwrap(), "abc-1");
        assert!(match_session(&snap, "abc")
            .unwrap_err()
            .to_string()
            .contains("matches 2 sessions"));
        // A profile goes only where the server and the machine pass it on.
        use crate::fleet::proto::{capability, server_capability, MachineInfo};
        let m = |name: &str, caps: &[&str]| MachineInfo {
            name: name.into(),
            online: true,
            capabilities: caps.iter().map(|c| (*c).to_owned()).collect(),
            ..MachineInfo::default()
        };
        let mut fleet = crate::fleet::proto::Snapshot {
            machines: vec![m("new", &[capability::PROFILES]), m("old", &[])],
            ..Default::default()
        };
        assert!(profile_refusal(&fleet, Some("new"), "w")
            .unwrap()
            .contains("server"));
        fleet.server_capabilities = vec![server_capability::PROFILES.into()];
        assert_eq!(profile_refusal(&fleet, Some("new"), "w"), None);
        assert_eq!(profile_refusal(&fleet, None, "w"), None);
        assert!(profile_refusal(&fleet, Some("old"), "w")
            .unwrap()
            .contains("old's agent is too old"));
        fleet.machines.remove(0);
        assert!(profile_refusal(&fleet, None, "w").is_some());
        // Not listed yet: passed on as given.
        assert_eq!(match_session(&snap, "new-1").unwrap(), "new-1");
        assert_eq!(
            default_name("fix the flaky login test now please"),
            "fix the flaky login test"
        );
    }
}
