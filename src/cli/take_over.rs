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
    /// Once all of it is there: start an assistant for the list and switch it on. Give it the same
    /// `--area` and `--without` as before.
    #[arg(long, conflicts_with_all = ["back", "off"])]
    pub start: bool,
    /// Switch the list's assistant off, for good; the list stays.
    #[arg(long, conflicts_with_all = ["back", "areas", "without"])]
    pub off: bool,
}

fn rule_area(s: &str) -> Result<(String, String), String> {
    let (rule, area) = s.split_once('=').ok_or("give it as L3=merge")?;
    Ok((rule.trim().to_uppercase(), area.trim().to_owned()))
}

const AT_WORK: &str =
    "nothing was changed: its assistant still works on these files. End it first \
    (`assistant stop FOLDER`), or what it notes from now on is missing here";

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

/// The list that these files were taken over into: its id and all of it.
async fn theirs(client: &Client, files: &Files) -> anyhow::Result<(String, Value)> {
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
    if list["taken_over"]["from"] != json!(files.from()) {
        anyhow::bail!(none);
    }
    Ok((id, list))
}

/// Whether the list has an assistant that isn't off.
fn has_one(list: &Value) -> bool {
    let about = &list["about"];
    about["running"] != "off" && (about["running"] != "setting_up" || list["setup"].is_object())
}

/// The list as it is named to its owner.
fn named(files: &Files) -> String {
    format!(
        "{} ({}, profile {})",
        line(&format!("{:?}", files.title), 100),
        line(&files.project, 200),
        line(&files.profile, 100),
    )
}

/// Start an assistant for the list and switch it on.
async fn start(client: &Client, files: &Files, dry_run: bool) -> anyhow::Result<i32> {
    let (id, list) = theirs(client, files).await?;
    let failed = list["setup"]["state"] == "failed";
    if has_one(&list) && !failed {
        anyhow::bail!(
            "nothing was changed: this list has an assistant already, or one is being set up"
        );
    }
    let open = list["changes"].as_object().into_iter().flatten();
    let open = open.filter(|(_, c)| c["open"] == true).count();
    if open > 0 {
        anyhow::bail!(
            "nothing was changed: {open} proposals wait for your yes or no on the list's page. Answer them, \
             then run the take-over again without --start: the scripts come only after your yes to the stages"
        );
    }
    println!(
        "Starts a new session on a remote machine as the assistant of {}, and switches it on. It gets all tools, \
         reads the list and starts sessions for what is on it. What it may decide, as you set it:",
        named(files)
    );
    for a in list["areas"].as_array().into_iter().flatten() {
        let text = |k: &str| line(a[k].as_str().unwrap_or_default(), 200);
        let offered = a["offered"].as_array().into_iter().flatten();
        let does = offered.filter(|o| o["level"] == a["level"]);
        let does = does.filter_map(|o| o["does"].as_str()).next();
        println!("  - {}: {}", text("name"), line(does.unwrap_or("?"), 300));
    }
    let rules = list["rules"].as_object().into_iter().flatten();
    let rules = rules.filter(|(_, r)| r["ended_at"].is_null()).count();
    println!("Rules on the list's page that it goes by: {rules}.\n");
    if dry_run {
        println!("Nothing was changed (--dry-run).");
        return Ok(0);
    }
    if !agreed("Start it and switch it on?").await? {
        return Ok(1);
    }
    let body = json!({
        "profile": list["profile"], "project": list["project"], "title": list["about"]["title"],
        "again": failed, "taken_over": list["areas"],
    });
    let done = client.assistant_start(body).await.map_err(|e| {
        // Of a gateway's error nobody knows whether the start arrived.
        let refused = e.downcast_ref::<Refused>().is_some_and(Refused::is_an_answer);
        let e = plain(e);
        match refused {
            true => e,
            false => e.context("the fleet server didn't say whether it did, so it may still start: --off switches it off"),
        }
    })?;
    println!(
        "Started on {}. To switch it off: this command with --off.",
        line(done["machine"].as_str().unwrap_or_default(), 100)
    );
    match done["waits"].as_str() {
        None => println!("The assistant of list {} is on.", line(&id, 40)),
        Some(why) => println!(
            "It can only read so far: {}. pooltime tries again by itself.",
            line(why, 300)
        ),
    }
    Ok(0)
}

/// Switch the assistant of `list` off, as the owner said, and say what is still to come.
async fn turn_off(client: &Client, id: &str, list: &Value) -> anyhow::Result<()> {
    let waits = client.assistant_off(id).await.map_err(plain)?;
    if !list["setup"].is_object() {
        println!(
            "Its assistant is off. Its session was named by hand and keeps its own tools: end it yourself."
        );
    } else if let Some(why) = waits {
        println!(
            "Its assistant is off: the fleet server refuses it everything. Its machine has not confirmed that \
             it can only read: {}.",
            line(&why, 300)
        );
    } else {
        println!("Its assistant is off.");
    }
    Ok(())
}

/// What a machine says can't move the cursor or hide anything.
fn plain(e: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!(line(&format!("{e:#}"), 600))
}

async fn off(client: &Client, files: &Files, dry_run: bool) -> anyhow::Result<i32> {
    let (id, list) = theirs(client, files).await?;
    if !has_one(&list) {
        println!("It has no assistant that is on. Nothing to do.");
        return Ok(0);
    }
    println!("Switches off the assistant of {}.", named(files));
    if dry_run {
        println!("Nothing was changed (--dry-run).");
        return Ok(0);
    }
    if !agreed("Switch it off? The list and the sessions it started stay.").await? {
        return Ok(1);
    }
    turn_off(client, &id, &list).await?;
    Ok(0)
}

/// Delete the list of the files' profile and project, if it has something from them.
async fn back(client: &Client, files: &Files, dry_run: bool) -> anyhow::Result<i32> {
    let (id, list) = theirs(client, files).await?;
    if list["taken_over"]["made"] != true {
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
        "The list {}: {from} things from the files, {} that came since. Your answers to \
         what was proposed, and its levels, go too.",
        named(files),
        all.len() - from,
    );
    let on = has_one(&list);
    if on {
        println!("Its assistant is switched off first.");
    }
    if dry_run {
        println!("Nothing was changed (--dry-run).");
        return Ok(0);
    }
    if !agreed("Delete it, with all of that? It can't be undone; the files stay.").await? {
        return Ok(1);
    }
    if on {
        turn_off(client, &id, &list).await?;
    }
    // Refused as long as its machine may still let it work.
    let gone = client.list_delete(&id).await.map_err(plain);
    gone.context("the list was not deleted: run this again later")?;
    println!("Deleted. The files are as they were: their assistant can go on with them.");
    Ok(0)
}

pub async fn run(client: &Client, args: TakeOverArgs) -> anyhow::Result<i32> {
    let now = crate::util::now_ms() as f64 / 1000.0;
    let read::Folder { files, at_work } = read::folder(&args.folder, now)?;
    if args.back {
        return back(client, &files, args.dry_run).await;
    }
    if args.off {
        return off(client, &files, args.dry_run).await;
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
    if args.start {
        if a.changes {
            anyhow::bail!(
                "nothing was changed: not all of it is on the list yet. Run this without --start first, and \
                 give --start the same --area and --without"
            );
        }
        if at_work && !args.dry_run {
            anyhow::bail!(AT_WORK);
        }
        return start(client, &files, args.dry_run).await;
    }
    println!(
        "{}\n",
        shown(&files.title, &files.project, &files.profile, &a)
    );
    if !a.changes {
        println!("All of it is there already. Nothing to do. To start its assistant: --start.");
        return Ok(0);
    }
    if args.dry_run {
        println!("Nothing was changed (--dry-run).");
        return Ok(0);
    }
    if at_work {
        anyhow::bail!(AT_WORK);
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
    // The page of a list whose assistant was switched off opens another way.
    let off = client
        .list(id)
        .await
        .is_ok_and(|l| l["about"]["running"] == "off");
    if files.project.contains('/') && !off {
        println!(
            "To answer what it proposes, run `pooltime assistant --profile {}` in a folder of {}: it opens the list's page.",
            line(&files.profile, 100),
            line(&files.project, 200)
        );
    }
    if !a.plan.left.is_empty() {
        println!("What was left out, and why, stands above.");
    }
    println!(
        "The files are unchanged. To go back: delete the list, and start its assistant again."
    );
    Ok(0)
}
