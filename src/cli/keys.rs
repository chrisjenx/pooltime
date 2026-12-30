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
    /// The keys, when each was last used and how much in the last 24 hours and 7 days.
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
             pooltime keys add NAME | gh secret set POOLTIME_KEY --repo OWNER/REPO\n"
        )
    } else {
        format!(
            "the key went to the pipe and is not shown again\n\
             the client also needs ANTHROPIC_BASE_URL={url}{unknown}\n\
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

fn compact(n: i64) -> String {
    match n {
        ..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}K", n / 1_000),
        1_000_000..1_000_000_000 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.1}B", n as f64 / 1e9),
    }
}

fn table(v: &Value, now: OffsetDateTime) -> String {
    let keys = entries(v);
    if keys.is_empty() {
        return "no client keys (add one with `pooltime keys add <name>`)\n".to_string();
    }
    let name = |k: &Value| k["name"].as_str().unwrap_or("?").to_string();
    let w = keys.iter().map(|k| name(k).len()).max().unwrap_or(0).max(8);
    let mut out = format!(
        "{:<w$}  {:<14}  {:>7}  {:>4}  {:>6}  {:>7}  {:>4}  {:>6}  CREATED\n",
        "KEY", "LAST USED", "REQ 24H", "ERR", "TOK", "REQ 7D", "ERR", "TOK"
    );
    for k in keys {
        let n = |win: &str, f: &str| k[win][f].as_i64().unwrap_or(0);
        out += &format!(
            "{:<w$}  {:<14}  {:>7}  {:>4}  {:>6}  {:>7}  {:>4}  {:>6}  {}\n",
            name(k),
            ago(&k["last_used"], now).unwrap_or_else(|| "never".into()),
            n("last_24h", "requests"),
            n("last_24h", "errors"),
            compact(n("last_24h", "tokens")),
            n("last_7d", "requests"),
            n("last_7d", "errors"),
            compact(n("last_7d", "tokens")),
            k["created_at"]
                .as_str()
                .and_then(|s| s.get(..10))
                .unwrap_or("?"),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_lines_up() {
        let now = OffsetDateTime::parse("2026-12-30T12:00:00Z", &Rfc3339).unwrap();
        assert!(table(&json!({"keys": []}), now).starts_with("no client keys"));
        let t = table(
            &json!({"keys": [
                {"name": "ci-app", "created_at": "2026-12-23T00:00:00Z",
                 "last_used": "2026-12-30T11:57:00Z",
                 "last_24h": {"requests": 412, "errors": 3, "tokens": 1_200_000},
                 "last_7d": {"requests": 2960, "errors": 11, "tokens": 9_800_000}},
                {"name": "nightly", "created_at": "2026-12-28T00:00:00Z", "last_used": null,
                 "last_24h": {"requests": 0, "errors": 0, "tokens": 0},
                 "last_7d": {"requests": 0, "errors": 0, "tokens": 0}},
            ]}),
            now,
        );
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 3);
        let created = lines[0].find("CREATED").unwrap();
        assert_eq!(&lines[1][created..], "2026-12-23");
        assert_eq!(&lines[2][created..], "2026-12-28");
        assert!(
            lines[1].contains("3m ago") && lines[1].contains("9.8M"),
            "{t}"
        );
        assert!(lines[2].contains("never"), "{t}");
        assert!(lines.iter().all(|l| l.len() <= 88), "{t}");
    }

    #[test]
    fn after_adding_it_says_what_the_client_needs_but_never_the_key() {
        let url = "https://fleet.example.com/fleet/v1/inference";
        for shown in [true, false] {
            let s = after_add("ci", Some(url), shown);
            assert!(s.contains(&format!("ANTHROPIC_BASE_URL={url}")), "{s}");
            assert!(!s.contains("ptc_"));
            let s = after_add("ci", None, shown);
            assert!(s.contains("join-url"), "{s}");
        }
    }
}
