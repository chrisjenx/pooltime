//! `pooltime keys`: client keys ([`crate::client_keys`]), thin over `/api/v1/keys`.
//!
//! `add` writes the key, and only the key, to standard output, so it can go straight into
//! whatever keeps it (`pooltime keys add ci | gh secret set NAME`); everything else is said on
//! standard error.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use anyhow::{bail, Context};
use clap::Subcommand;
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::client::{self, seg};
use crate::config::Paths;
use crate::util::human_duration;

#[derive(Debug, Subcommand)]
pub enum KeysCmd {
    /// Make a key and write it to standard output, the only time it is ever shown. Pipe it into
    /// what keeps it, e.g. `pooltime keys add ci | gh secret set POOLTIME_KEY`.
    Add {
        /// What uses it (1-64 letters, digits, `-`, `_` or `.`), e.g. ci-app.
        name: String,
    },
    /// The keys, when each was last used, how much in the last 24 hours and 7 days, and what part of
    /// a subscription that was.
    List {
        /// Print the raw JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a key: it stops working at once.
    Remove {
        name: String,
        /// Don't ask.
        #[arg(long, short)]
        yes: bool,
    },
}

/// What a client that is no Claude Code runs into (#648).
const CLAUDE_CODE_ONLY: &str =
    "only Claude Code gets answers with it: Anthropic refuses other requests (429)";

pub async fn run(paths: &Paths, cmd: KeysCmd) -> anyhow::Result<i32> {
    let c = client::find_for_keys(paths).await?;
    c.check_manage().await?;
    match cmd {
        KeysCmd::Add { name } => {
            if !crate::fleet::server::auth::valid_name(&name) {
                bail!(
                    "'{name}' is not a valid key name: use 1 to 64 letters, digits, '-', '_' or '.'"
                );
            }
            let v = c.post("/api/v1/keys", json!({ "name": name })).await?;
            let key = v["key"].as_str().context("the pool answered no key")?;
            let shown = std::io::stdout().is_terminal();
            eprintln!("added client key '{name}' (inference only: it cannot manage the pool)");
            let mut out = std::io::stdout();
            if let Err(e) = writeln!(out, "{key}").and_then(|()| out.flush()) {
                bail!(
                    "the key could not be written ({e}) and is lost: `pooltime keys remove \
                     {name}`, then add it again"
                );
            }
            eprint!("{}", after_add(&name, v["base_url"].as_str(), shown));
            Ok(0)
        }
        KeysCmd::List { json } => {
            let v = c.get_authed_opt("/api/v1/keys").await?.context(TOO_OLD)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                print!("{}", table(&v, OffsetDateTime::now_utc()));
            }
            Ok(0)
        }
        KeysCmd::Remove { name, yes } => {
            let v = c.get_authed_opt("/api/v1/keys").await?.context(TOO_OLD)?;
            let Some(k) = entries(&v).iter().find(|k| k["name"] == *name) else {
                bail!("no client key named '{name}' (see `pooltime keys list`)");
            };
            if !yes {
                let used = match ago(&k["last_used"], OffsetDateTime::now_utc()) {
                    Some(t) => format!(
                        "It was last used {t}; whatever uses it stops working at once, and this"
                    ),
                    None => "No use of it is recorded. This".to_string(),
                };
                let q = format!(
                    "Remove client key '{name}' from {}? {used} cannot be undone.",
                    c.target()
                );
                if !client::confirm(&q).await? {
                    eprintln!("not removed");
                    return Ok(1);
                }
            }
            c.delete(&format!("/api/v1/keys/{}", seg(&name))).await?;
            println!(
                "removed client key '{name}'; its past requests stay in the journal as key:{name}"
            );
            Ok(0)
        }
    }
}

const TOO_OLD: &str = "this pool has no client keys yet: update pooltime on its machine";

fn entries(v: &Value) -> &[Value] {
    v["keys"].as_array().map_or(&[], Vec::as_slice)
}

/// What `add` says once the key is out.
fn after_add(name: &str, base_url: Option<&str>, shown: bool) -> String {
    let url = base_url.unwrap_or("https://<fleet server>/fleet/v1/inference");
    let unknown = match base_url {
        Some(_) => "",
        None => {
            "\n(the pool knows no public address with a trusted certificate: see \
             `pooltime server join-url`; on its own machine, use its own URL)"
        }
    };
    if shown {
        format!(
            "this is the only time it is shown: pooltime keeps a hash, not the key\n\
             the client needs both:\n  \
             ANTHROPIC_BASE_URL={url}\n  \
             ANTHROPIC_API_KEY=<the key above>{unknown}\n\
             to keep a key off the screen, pipe it:\n  \
             pooltime keys add NAME | gh secret set POOLTIME_KEY --repo OWNER/REPO\n\
             {CLAUDE_CODE_ONLY}\n"
        )
    } else {
        format!(
            "the key went to the pipe and is not shown again\n\
             the client also needs ANTHROPIC_BASE_URL={url}{unknown}\n\
             {CLAUDE_CODE_ONLY}\n\
             if the command after the pipe failed: `pooltime keys remove {name}`, then add it again\n"
        )
    }
}

fn parse(v: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(v.as_str()?, &Rfc3339).ok()
}

/// How long ago `v` (RFC 3339) was; `None` when it is null.
fn ago(v: &Value, now: OffsetDateTime) -> Option<String> {
    let s = (now - parse(v)?).whole_seconds().max(0);
    Some(match s {
        0..=59 => "just now".to_string(),
        _ => format!("{} ago", human_duration(Duration::from_secs(s as u64))),
    })
}

/// A share of one subscription's week, from an estimate in subscriptions: `12%`, `1.4%`, `0.06%`.
/// The dashboard rounds the same way (`subPct` in `web/app.js`).
fn sub_pct(est: f64) -> String {
    let p = est * 100.0;
    let scale = match p {
        ..0.005 => return "<0.01%".to_string(),
        ..1.0 => 100.0,
        ..10.0 => 10.0,
        _ => 1.0,
    };
    format!("{}%", (p * scale).round() / scale)
}

const WEEK: time::Duration = time::Duration::days(7);

fn table(v: &Value, now: OffsetDateTime) -> String {
    let keys = entries(v);
    if keys.is_empty() {
        return "no client keys (add one with `pooltime keys add <name>`)\n".to_string();
    }
    let name = |k: &Value| k["name"].as_str().unwrap_or("?").to_string();
    let w = keys.iter().map(|k| name(k).len()).max().unwrap_or(0).max(8);
    let mut out = format!(
        "{:<w$}  {:<14}  {:>7}  {:>4}  {:>7}  {:>4}  {:>5}  {:>7}  CREATED\n",
        "KEY", "LAST USED", "REQ 24H", "ERR", "REQ 7D", "ERR", "SESS", "SUB 7D"
    );
    let mut young = false;
    for k in keys {
        let n = |win: &str, f: &str| k[win][f].as_i64().unwrap_or(0);
        let mut mark = " ";
        let sub = match k["last_7d"]["est_subs"].as_f64() {
            _ if n("last_7d", "requests") == 0 => "-".to_string(),
            None => "unknown".to_string(),
            Some(est) => {
                if parse(&k["created_at"]).is_some_and(|t| now - t < WEEK) {
                    young = true;
                    mark = "*";
                }
                sub_pct(est)
            }
        };
        out += &format!(
            "{:<w$}  {:<14}  {:>7}  {:>4}  {:>7}  {:>4}  {:>5}  {:>7}{mark} {}\n",
            name(k),
            ago(&k["last_used"], now).unwrap_or_else(|| "never".into()),
            n("last_24h", "requests"),
            n("last_24h", "errors"),
            n("last_7d", "requests"),
            n("last_7d", "errors"),
            // A pool from before 1.87 does not count them.
            k["last_7d"]["sessions"]
                .as_i64()
                .map_or("-".to_string(), |s| s.to_string()),
            sub,
            k["created_at"]
                .as_str()
                .and_then(|s| s.get(..10))
                .unwrap_or("?"),
        );
    }
    // A pool from before the estimate says nothing about itself.
    let Some(accounts) = v["pool"]["accounts"].as_u64() else {
        return out;
    };
    out += "\nSUB 7D: estimated share of one subscription's weekly allowance, last 7 days\n";
    if young {
        out += "* added less than 7 days ago: covers only the time since then\n";
    }
    if let Some(since) = parse(&v["recorded_since"]).filter(|t| now - *t < WEEK) {
        let day = since.date();
        out += &format!("no request from before {day} is recorded: keys count from then\n");
    }
    if let Some(used) = v["pool"]["last_7d"]["est_subs"].as_f64() {
        let s = if accounts == 1 { "" } else { "s" };
        out += &format!("pool: {used:.2} of {accounts} subscription{s} used in the last 7 days\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, created: &str, requests: i64, est: Option<f64>) -> Value {
        json!({"name": name, "created_at": created,
               "last_used": (requests > 0).then_some("2026-12-30T11:57:00Z"),
               "last_24h": {"requests": requests, "errors": 3},
               "last_7d": {"requests": requests, "errors": 11, "sessions": 214, "est_subs": est}})
    }

    #[test]
    fn the_list_lines_up() {
        let now = OffsetDateTime::parse("2026-12-30T12:00:00Z", &Rfc3339).unwrap();
        assert!(table(&json!({"keys": []}), now).starts_with("no client keys"));
        let old = "2026-12-01T00:00:00Z";
        let keys = [
            key("ci-app", old, 2960, Some(0.118)),
            key("ci-new", "2026-12-28T00:00:00Z", 27, Some(0.0009)),
            key("batch", old, 57, None),
            key("nightly", old, 0, Some(0.0)),
        ];
        let t = table(
            &json!({"keys": keys, "pool": {"accounts": 4, "last_7d": {"est_subs": 2.3051}}}),
            now,
        );
        let lines: Vec<&str> = t.lines().collect();
        let created = lines[0].find("CREATED").unwrap();
        let sub: Vec<&str> = lines[1..5]
            .iter()
            .map(|l| {
                assert!(l[created..].starts_with("2026-12-"), "{t}");
                l[..created].split_whitespace().last().unwrap()
            })
            .collect();
        assert_eq!(sub, ["12%", "0.09%*", "unknown", "-"], "{t}");
        assert!(lines[1].contains("3m ago") && lines[4].contains("never"));
        assert_eq!(
            lines[6..],
            [
                "SUB 7D: estimated share of one subscription's weekly allowance, last 7 days",
                "* added less than 7 days ago: covers only the time since then",
                "pool: 2.31 of 4 subscriptions used in the last 7 days",
            ]
        );
        assert!(lines.iter().all(|l| l.len() <= 88), "{t}");
        // The journal holds less than the 7 days.
        let doc = |since: &str| {
            json!({"keys": [keys[0]], "pool": {"accounts": 4, "last_7d": {"est_subs": 2.3}},
                   "recorded_since": since})
        };
        let note = "no request from before 2026-12-27 is recorded: keys count from then";
        assert!(table(&doc("2026-12-27T08:00:00Z"), now).contains(note));
        assert!(!table(&doc("2026-12-20T08:00:00Z"), now).contains("recorded"));
        // No young key, nothing sampled, an older pool.
        let t = table(
            &json!({"keys": [keys[2]], "pool": {"accounts": 1, "last_7d": {"est_subs": null}}}),
            now,
        );
        assert!(!t.contains('*') && !t.contains("pool:"), "{t}");
        assert_eq!(table(&json!({"keys": [keys[2]]}), now).lines().count(), 2);
    }

    #[test]
    fn shares_round_to_what_they_can_say() {
        for (est, said) in [
            (0.0, "<0.01%"),
            (0.00003, "<0.01%"),
            (0.0006, "0.06%"),
            (0.004, "0.4%"),
            (0.03, "3%"),
            (0.0144, "1.4%"),
            (0.0125, "1.3%"),
            (0.00125, "0.13%"),
            (0.0999, "10%"),
            (0.118, "12%"),
            (0.2, "20%"),
            (1.0, "100%"),
            (1.31, "131%"),
        ] {
            assert_eq!(sub_pct(est), said, "{est}");
        }
    }

    #[test]
    fn after_adding_it_says_what_the_client_needs_but_never_the_key() {
        let url = "https://fleet.example.com/fleet/v1/inference";
        for shown in [true, false] {
            let s = after_add("ci", Some(url), shown);
            assert!(s.contains(&format!("ANTHROPIC_BASE_URL={url}")), "{s}");
            assert!(!s.contains("ptc_") && s.contains("only Claude Code"), "{s}");
            let s = after_add("ci", None, shown);
            assert!(s.contains("join-url"), "{s}");
        }
    }
}
