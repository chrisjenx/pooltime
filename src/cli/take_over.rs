//! `pooltime view take-over`: the list that a try-out assistant kept in files, taken over into one of
//! pooltime's. It says what it will do and does it only after a typed yes; the files stay as they are.

use std::collections::BTreeMap;
use std::io::IsTerminal as _;
use std::path::PathBuf;

use anyhow::Context as _;
use clap::Args;
use serde_json::{json, Value};

use crate::fleet::list::takeover::{line, read, Files, Plan};
use crate::fleet::retry::Refused;
use crate::fleet::view::client::Client;

#[derive(Debug, Args)]
pub struct TakeOverArgs {
    /// The folder with its files (`list.json`, `messages.jsonl`, …). They are only read.
    pub folder: PathBuf,
    /// Say what it would do, and change nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// The area of a rule that doesn't say it: `L3=merge`. Can be given more than once.
    #[arg(long = "area", value_name = "RULE=AREA", value_parser = rule_area)]
    pub areas: Vec<(String, String)>,
    /// Leave this script out. Can be given more than once.
    #[arg(long, value_name = "SCRIPT")]
    pub without: Vec<String>,
    /// The way back: delete the list that these files were taken over into, with all that is on it.
    #[arg(long, conflicts_with_all = ["areas", "without"])]
    pub back: bool,
}

fn rule_area(s: &str) -> Result<(String, String), String> {
    let (rule, area) = s.split_once('=').ok_or("give it as L3=merge")?;
    Ok((rule.trim().to_uppercase(), area.trim().to_owned()))
}

/// The answer of the server.
struct Answer {
    plan: Plan,
    digest: String,
    new: bool,
    changes: bool,
}

fn read_answer(v: &Value) -> anyhow::Result<Answer> {
    Ok(Answer {
        plan: serde_json::from_value(v["plan"].clone()).context("read the server's answer")?,
        digest: v["digest"].as_str().unwrap_or_default().into(),
        new: v["new"] == true,
        changes: v["changes"] == true,
    })
}

/// The plan as the owner reads it. What comes from the files can't move the cursor or hide anything.
fn shown(title: &str, project: &str, profile: &str, a: &Answer) -> String {
    let to = match a.new {
        true => "a new list",
        false => "the list there is",
    };
    let project = match project {
        "" => "no project",
        p => p,
    };
    let head = format!("{title:?} ({project}, profile {profile}) into {to}");
    let mut out = vec![line(&head, 400)];
    let mut part = |heading: &str, all: &[String]| {
        if !all.is_empty() {
            out.push(format!("\n{heading}"));
            out.extend(all.iter().map(|l| format!("  - {}", line(l, 1000))));
        }
    };
    part("Takes over", &a.plan.takes);
    part(
        "Proposes, for your yes on the list's page",
        &a.plan.proposes,
    );
    part("To know", &a.plan.know);
    part("Left out", &a.plan.left);
    out.join("\n")
}

/// The owner's typed yes, which only a terminal of theirs gives.
async fn agreed(question: &str) -> anyhow::Result<bool> {
    let inside = std::env::var_os("CLAUDECODE").is_some_and(|v| !v.is_empty());
    if inside || !std::io::stdin().is_terminal() {
        anyhow::bail!(
            "nothing was changed: the yes to this is yours alone. Run it in a terminal of your own"
        );
    }
    print!("{question} Type yes: ");
    std::io::Write::flush(&mut std::io::stdout())?;
    let said = crate::cli::client::read_line().await?.unwrap_or_default();
    let yes = said.trim() == "yes";
    if !yes {
        println!("Nothing was changed.");
    }
    Ok(yes)
}

/// Delete the list of the files' profile and project, if it has something from them.
async fn back(client: &Client, files: &Files, dry_run: bool) -> anyhow::Result<i32> {
    let none = "there is no list that these files were taken over into";
    let mut found = None;
    for h in client.lists().await? {
        if h.profile == files.profile {
            let list = client.list(&h.id).await?;
            let project = list["project"].as_str().unwrap_or_default();
            // The server writes `owner/repo` in lower case.
            if project.eq_ignore_ascii_case(files.project.trim()) {
                found = Some((h.id, list));
            }
        }
    }
    let (id, list) = found.context(none)?;
    let taken = &list["taken_over"];
    if taken["from"] != json!(files.from()) {
        anyhow::bail!(none);
    }
    if taken["made"] != true {
        anyhow::bail!(
            "that list was there before these files were taken over into it, so this doesn't delete it. \
             It does nothing while its assistant is off"
        );
    }
    let all = ["messages", "requests", "questions", "rules", "decisions"].into_iter();
    let all = all.filter_map(|k| list[k].as_object());
    let all: Vec<&Value> = all.flat_map(|o| o.values()).collect();
    let from = all.iter().filter(|v| v["before"].is_object()).count();
    println!(
        "The list {} ({}, profile {}): {from} things from the files, {} that came since. Your answers to \
         what was proposed, and its levels, go too.",
        line(&format!("{:?}", files.title), 100),
        line(&files.project, 200),
        line(&files.profile, 100),
        all.len() - from,
    );
    if dry_run {
        println!("Nothing was changed (--dry-run).");
        return Ok(0);
    }
    if !agreed("Delete it, with all of that? It can't be undone; the files stay.").await? {
        return Ok(1);
    }
    client.list_delete(&id).await?;
    println!("Deleted. The files are as they were: their assistant can go on with them.");
    Ok(0)
}

pub async fn run(client: &Client, args: TakeOverArgs) -> anyhow::Result<i32> {
    let now = crate::util::now_ms() as f64 / 1000.0;
    let read::Folder { files, at_work } = read::folder(&args.folder, now)?;
    if args.back {
        return back(client, &files, args.dry_run).await;
    }
    let areas: BTreeMap<String, String> = args.areas.into_iter().collect();
    let mut body = json!({ "files": files, "areas": areas, "without": args.without });
    let first = client.take_over(body.clone()).await.map_err(|e| {
        let status = e.downcast_ref::<Refused>().map(|r| r.status.as_u16());
        match status {
            // What a server answers that doesn't know this yet, or knows older files.
            Some(404 | 413 | 422) => {
                e.context("is the fleet server's pooltime as new as this one?")
            }
            _ => e,
        }
    })?;
    let a = read_answer(&first)?;
    println!(
        "{}\n",
        shown(&files.title, &files.project, &files.profile, &a)
    );
    if !a.changes {
        println!("All of it is there already. Nothing to do.");
        return Ok(0);
    }
    if args.dry_run {
        println!("Nothing was changed (--dry-run).");
        return Ok(0);
    }
    if at_work {
        anyhow::bail!(
            "nothing was changed: its assistant still works on these files. End it first \
             (`assistant stop FOLDER`), or what it notes from now on is missing here"
        );
    }
    if !agreed("Take it over? Its files stay as they are.").await? {
        return Ok(1);
    }
    body["shown"] = json!(a.digest);
    let done = client.take_over(body).await?;
    let id = done["id"].as_str().context("read the server's answer")?;
    println!(
        "Done: list {}. Its assistant is as it was: this switches nothing on.",
        line(id, 40)
    );
    if !a.plan.left.is_empty() {
        println!("What was left out, and why, stands above.");
    }
    println!(
        "The files are unchanged. To go back: delete the list, and start its assistant again."
    );
    Ok(0)
}
