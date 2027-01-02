//! What starting an assistant would do, and what is missing for it, said before its owner presses
//! anything: `POST /fleet/v1/assistants/check`. It starts and changes nothing. The words are from here, so
//! that every screen says the same.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Instant;

use super::super::lists::{bad, owner, with};
use super::super::{ApiError, Shared};
use super::split_project;
use crate::fleet::list::Running;
use crate::fleet::proto::{
    capability, Command, CommandResult, Github, MachineInfo, MachineLocation, MachineReport,
    Prepare, SetupFound,
};
use crate::fleet::server::placement::{self, Target, Work};

/// What a machine's agent has to be able to do.
const NEEDS: [&str; 5] = [
    capability::DISPATCH,
    capability::PROFILES,
    capability::PEERS_INBOUND,
    capability::ASSISTANTS,
    capability::ASSISTANT_CHECK,
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct Check {
    /// `owner/repo` on GitHub.
    project: String,
    /// Left out: the one that the machine starts sessions in.
    #[serde(default)]
    profile: Option<String>,
    /// One that the owner chose; else the one that fits best.
    #[serde(default)]
    machine: Option<String>,
}

/// Something that is missing. Each screen has the same shape for it: what and why, then the one thing to do.
#[derive(Debug, Serialize)]
struct Missing {
    what: &'static str,
    /// Nothing can start while it is missing.
    stops: bool,
    says: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    todo: Option<String>,
}

fn missing(what: &'static str, says: impl Into<String>, todo: &str) -> Missing {
    Missing {
        what,
        stops: true,
        says: says.into(),
        todo: (!todo.is_empty()).then(|| todo.to_owned()),
    }
}

/// Whether the owner's assistants can run there, were it there and up to date.
fn is_for_it(m: &MachineInfo) -> bool {
    m.effective_location() == MachineLocation::Remote && can(m, capability::PEERS_INBOUND)
}

fn can(m: &MachineInfo, what: &str) -> bool {
    m.capabilities.iter().any(|c| c == what)
}

fn is_ready(m: &MachineInfo) -> bool {
    m.online && is_for_it(m) && NEEDS.iter().all(|n| can(m, n))
}

/// Why no machine can run it.
fn no_machine(all: &[MachineInfo], repo: &str, profile: Option<&str>) -> Missing {
    let names = |of: &dyn Fn(&&MachineInfo) -> bool| {
        let its: Vec<&str> = all.iter().filter(of).map(|m| m.name.as_str()).collect();
        its.join(" and ")
    };
    let is = |names: &str| if names.contains(" and ") { "are" } else { "is" };
    let away = |m: &&MachineInfo| m.effective_location() == MachineLocation::Remote;
    const ADD: &str = "Add a Mac: pooltime fleet onboard you@that-mac";
    if !all.iter().any(|m| away(&m)) {
        let says = "An assistant runs on a second Mac that stays on, so that it goes on while the one you \
                    work at sleeps. You have no other machine in pooltime yet.";
        return missing("no_machine", says, ADD);
    }
    let its = all.iter().filter(|m| is_for_it(m));
    if its.clone().next().is_none() {
        let others = names(&away);
        let says = format!(
            "An assistant needs a Mac that takes messages between sessions, and {others} {} not one.",
            is(&others)
        );
        return missing("no_mac", says, ADD);
    }
    if !its.clone().any(|m| m.online) {
        let off = names(&|m| is_for_it(m));
        let says = format!(
            "{off} {} offline, and an assistant can't run on the machine you work at.",
            is(&off)
        );
        return missing("offline", says, "Turn it on: this goes on by itself then.");
    }
    if !all.iter().any(is_ready) {
        let old = names(&|m| is_for_it(m) && m.online);
        let says = format!(
            "pooltime on {old} is too old: only a newer one can hold an assistant to reading."
        );
        return missing(
            "too_old",
            says,
            "Update all machines: pooltime fleet update",
        );
    }
    match profile {
        Some(p) if !all.iter().any(|m| is_ready(m) && serves(m, p)) => {
            let says = format!("No Mac that could run it has your Claude Code profile {p}.");
            missing(
                "profile",
                says,
                "Add it on that Mac: pooltime agent set --profile DIR",
            )
        }
        _ => missing(
            "no_copy",
            format!("No Mac that could run it has {repo}, or can get it from GitHub."),
            "Clone it there, then look again.",
        ),
    }
}

fn serves(m: &MachineInfo, profile: &str) -> bool {
    m.profiles.iter().any(|p| p.id == profile)
}

/// What a machine found that it lacks; the first that stops comes first.
fn from(found: &SetupFound, m: &str, has: bool) -> Vec<Missing> {
    let mut out = Vec::new();
    if let (false, Some(port)) = (found.reaches, found.alone) {
        out.push(missing(
            "relay",
            format!("{}.", crate::fleet::setup::relay_gone(port)),
            "Close the program that uses it: this goes on by itself then.",
        ));
    } else if !found.reaches {
        out.push(missing(
            "address",
            "An assistant can't reach pooltime's server yet: that needs a public https address, as Claude Code \
             calls no other.",
            "How to give it one: https://github.com/chrisjenx/pooltime/blob/main/docs/remote-access.md",
        ));
    }
    let terminal = |with: &str| match found.alone {
        Some(_) => format!("In another terminal on this Mac{with}: gh auth login"),
        None => {
            format!("In a terminal{with}: pooltime ssh {m}, then gh auth login --insecure-storage")
        }
    };
    let github = match found.github {
        Github::Seen | Github::Unknown => None,
        Github::SignedOut => Some(Missing {
            stops: !has,
            ..missing(
                "github",
                format!(
                    "GitHub isn't signed in on {m}. Without it the assistant can't see your issues and \
                     pull requests, or whether something is merged."
                ),
                &terminal(""),
            )
        }),
        Github::NotSeen => Some(Missing {
            stops: !has,
            ..missing(
                "github",
                format!(
                    "The GitHub account on {m} can't see this repository. Without that the assistant \
                     can't see your issues and pull requests, or whether something is merged."
                ),
                &terminal(", with an account that can"),
            )
        }),
    };
    out.extend(github);
    if let Some(folder) = &found.untrusted {
        out.push(Missing {
            what: "trust",
            stops: false,
            says: format!(
                "Claude Code on {m} doesn't trust the folder {folder} yet, and starts sessions only in \
                 folders it trusts. Starting trusts it: sessions there may then run what is in the \
                 repository."
            ),
            todo: None,
        });
    }
    if !found.plugin {
        out.push(Missing {
            what: "plugin",
            stops: false,
            says: format!("Starting also adds the pooltime plugin to Claude Code on {m}."),
            todo: None,
        });
    }
    out.sort_by_key(|m| !m.stops);
    out
}

const AWAKE: &str = "works only while this Mac is awake";

fn says(has: bool) -> &'static str {
    match has {
        true => "online, has the repository",
        false => "online, gets the repository from GitHub first",
    }
}

pub(in super::super) async fn check(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<Check>,
) -> Result<Json<Value>, ApiError> {
    owner(&state, &headers)?;
    let (repo, _) = split_project(&req.project.to_lowercase()).map_err(bad)?;
    if !repo.contains('/') {
        return Err(bad(
            "an assistant is for a repository on GitHub: owner/repo",
        ));
    }
    if let Some(p) = &req.profile {
        if !crate::fleet::sync::valid_profile(p) {
            return Err(bad("that is no profile's id"));
        }
    }
    let machines = state.snapshot().machines;
    let wanted = req.profile.as_deref();
    let ready: Vec<&MachineInfo> = (machines.iter())
        .filter(|m| is_ready(m) && wanted.is_none_or(|p| serves(m, p)))
        .collect();
    let place = |chosen: Option<&str>| {
        let is = |r: &MachineReport| {
            ready.iter().any(|m| m.name == r.machine) && chosen.is_none_or(|c| c == r.machine)
        };
        let at = Target::Location(MachineLocation::Remote);
        let mut reg = state.registry();
        let placed = reg.place_among(&repo, at, Work::Light, &NEEDS, Instant::now(), &is);
        placed.ok().map(|p| p.machine)
    };
    // Where the one they chose can't, another may.
    let chosen = req.machine.as_deref();
    let placed = place(chosen).or_else(|| chosen.and_then(|_| place(None)));
    let mut v = json!({ "project": repo });
    let has = |m: &str| {
        let reg = state.registry();
        let report = reg.report_of(m);
        report.is_some_and(|r| placement::has_repo(r, &repo))
    };
    let Some(machine) = placed else {
        v["missing"] = json!([no_machine(&machines, &repo, wanted)]);
        return Ok(Json(v));
    };
    let m = ready.iter().find(|m| m.name == machine);
    let default = m.and_then(|m| m.profiles.iter().find(|p| p.default).or(m.profiles.first()));
    let Some(profile) = (req.profile.clone()).or_else(|| default.map(|p| p.id.clone())) else {
        return Err(bad(format!("{machine} serves no Claude Code profile")));
    };
    let there = has(&machine);
    let command = Command::SetupCheck {
        repo: (state.registry().repo_name(&machine, &repo)).unwrap_or_default(),
        project: repo.clone(),
        profile: profile.clone(),
    };
    let wait = state.settings.command_wait;
    let (found, all) = match state.call(&machine, command, wait).await {
        Ok(CommandResult {
            setup: Some(found), ..
        }) => {
            let all = from(&found, &machine, there);
            (found, all)
        }
        r => {
            let why = r.ok().and_then(|r| r.error);
            let why = why.unwrap_or_else(|| format!("{machine} did not answer"));
            let one = missing("answer", format!("{}.", why.trim_end_matches('.')), "");
            (SetupFound::default(), vec![one])
        }
    };
    let prepare = Prepare {
        trust: found.untrusted.clone(),
        plugin: !found.plugin,
    };
    v["profile"] = json!(profile);
    v["machine"] = json!(machine);
    v["says"] = json!(says(there));
    if found.alone.is_some() {
        // It is the machine they work at, which sleeps when they close it.
        v["says"] = json!(match there {
            true => AWAKE,
            false => "works only while this Mac is awake, gets the repository from GitHub first",
        });
        v["asleep"] = json!("asleep, nothing is lost: it goes on after");
    }
    v["has"] = json!(there);
    v["missing"] = json!(all);
    if prepare != Prepare::default() {
        v["prepare"] = json!(prepare);
    }
    v["machines"] = (ready.iter())
        .map(|m| json!({ "name": m.name, "says": says(has(&m.name)) }))
        .collect();
    v["before"] = before(&state, &profile, &repo).await?;
    Ok(Json(v))
}

/// An assistant that was turned off and whose list is still there: how much is open on it.
async fn before(state: &Shared, profile: &str, project: &str) -> Result<Value, ApiError> {
    let (profile, project) = (profile.to_owned(), project.to_owned());
    with(state, move |l| {
        let all = l.all()?;
        let its =
            |h: &crate::fleet::server::lists::Head| h.profile == profile && h.project == project;
        let off = |(h, a): &&(_, crate::fleet::list::About)| its(h) && a.running == Running::Off;
        let Some((head, _)) = all.iter().find(off) else {
            return Ok(Value::Null);
        };
        let (_, whole) = l.read(&head.id)?;
        let open = whole.requests.values().filter(|r| r.closed_at.is_none());
        Ok(json!({ "list": head.id, "open": open.count() }))
    })
    .await
}
