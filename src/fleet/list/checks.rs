//! The checks that pass a stage: four that pooltime knows ([`Fact`]), and scripts that the owner approved
//! ([`Check`]). Here is which of them a list waits for, and what becomes of an answer. Asking GitHub and
//! running a script is a machine's to do, and the server has it done
//! ([`crate::fleet::server::lists`]).
//!
//! Nothing but an answer passes such a stage, and one that can't be had passes nothing.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::levels::{Check, Said, What};
use super::{its_own, left, stages_for, By, Group, Request, Stage, Whole};
use crate::fleet::claude::pulls::item;
use crate::fleet::proto::{hides, Linked};

/// Characters of what a check says.
pub const MAX_SAYS: usize = 160;
/// The most arguments a script gets, and the characters of each.
const MAX_ARGS: usize = 20;
const MAX_ARG: usize = 300;
/// How many links a check names in what it says.
const NAMED: usize = 3;

/// A check that pooltime knows by itself, about what a request links on GitHub.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fact {
    Merged,
    Green,
    Closed,
    Released,
}

impl Fact {
    pub const ALL: [Fact; 4] = [Fact::Merged, Fact::Green, Fact::Closed, Fact::Released];

    /// What a stage names it by.
    pub fn id(self) -> &'static str {
        match self {
            Fact::Merged => "pr-merged",
            Fact::Green => "pr-checks",
            Fact::Closed => "issue-closed",
            Fact::Released => "in-release",
        }
    }

    pub fn of(id: &str) -> Option<Fact> {
        Fact::ALL.into_iter().find(|f| f.id() == id)
    }

    /// What it tells, for the owner.
    pub fn does(self) -> &'static str {
        match self {
            Fact::Merged => "its pull requests are merged",
            Fact::Green => "all checks of its pull requests are green",
            Fact::Closed => "its issues are closed",
            Fact::Released => "its pull requests are in the newest release",
        }
    }
}

/// What a check says, with why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Says {
    Passed(String),
    NotYet(String),
    /// It could not be told: that passes nothing, and takes nothing back.
    Unknown(String),
}

/// Why a stage that a check passes hasn't yet, as the check last said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Waits {
    pub why: String,
    /// Since when it says so, in Unix milliseconds.
    pub at: u64,
    /// For what a script said: what it was about ([`Run::about`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// Whether the check that a stage names `check` is about `link`, going by its address.
pub(super) fn is_about(check: &str, link: &str) -> bool {
    match Fact::of(check) {
        Some(Fact::Closed) => item(link).is_some() && link.contains("/issues/"),
        Some(_) => item(link).is_some() && link.contains("/pull/"),
        None => true,
    }
}

/// One run of an approved script: for which stage of which request, and with what.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Run {
    pub request: u64,
    pub stage: String,
    /// The script's name.
    pub check: String,
    pub script: String,
    pub digest: String,
    /// What the request links.
    pub links: Vec<String>,
}

impl Run {
    /// What its answer is about: this very script, and all that the request links.
    pub fn about(&self) -> String {
        about(&self.digest, &self.links)
    }
}

fn about(digest: &str, links: &[String]) -> String {
    let all = format!("{digest}\n{}", links.join("\n"));
    crate::release::sha256_hex(all.as_bytes())
}

/// The first of `names`, those of other projects before the others, and how many more there are: what
/// went into a pass must not hide behind a long list.
fn named(mut names: Vec<String>) -> String {
    names.sort_by_key(|n| n.starts_with('#'));
    let more = names.len().saturating_sub(NAMED);
    names.truncate(NAMED);
    let first = names.join(", ");
    match more {
        0 => first,
        n => format!("{first} and {n} more"),
    }
}

/// What the owner is shown of a link: `#7` in the list's own project `repo`.
fn name(link: &str, repo: &str) -> String {
    match item(link) {
        Some((project, n)) if project.eq_ignore_ascii_case(repo) => format!("#{n}"),
        Some((project, n)) => format!("{project}#{n}"),
        None => link.to_owned(),
    }
}

/// `text` on one line of at most [`MAX_SAYS`] characters, without any that don't show and with
/// credentials masked: it may come from a script.
pub fn says(text: &str) -> String {
    let shown = |c: &char| !c.is_control() && !hides(*c);
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let one: String = one.chars().filter(shown).collect();
    let one = crate::fleet::claude::peek::redact(&one);
    match one.chars().count() > MAX_SAYS {
        true => one.chars().take(MAX_SAYS - 1).chain(['…']).collect(),
        false => one,
    }
}

/// The links of `r` that are pull requests or issues on GitHub.
fn on_github(r: &Request) -> Vec<&String> {
    r.links.iter().filter(|l| item(l).is_some()).collect()
}

/// The answer of `fact` about `links`, by what GitHub `said` of each. `None`: it was not asked about all
/// of them. `repo` is the list's own project, which needs no naming.
pub fn tells(
    fact: Fact,
    links: &[&String],
    said: &BTreeMap<String, Linked>,
    repo: &str,
) -> Option<Says> {
    let mut all = Vec::new();
    for l in links {
        all.push((name(l, repo), said.get(*l)?));
    }
    let names = |which: &dyn Fn(&Linked) -> bool| {
        let its = all.iter().filter(|(_, l)| which(l));
        let its: Vec<String> = its.map(|(n, _)| n.clone()).collect();
        (!its.is_empty()).then(|| named(its))
    };
    if let Some(n) = names(&|l| l.state.is_empty()) {
        return Some(Says::Unknown(format!("{n} can't be seen on GitHub")));
    }
    let not = |why: String| Some(Says::NotYet(why));
    if fact == Fact::Closed {
        return match (
            names(&|l| !l.pull && l.state != "closed"),
            names(&|l| !l.pull),
        ) {
            (_, None) => not("no issue is linked".into()),
            (Some(open), _) => not(format!("{open} open")),
            (None, Some(all)) => Some(Says::Passed(format!("{all} closed"))),
        };
    }
    if names(&|l| l.pull).is_none() {
        return not("no pull request is linked".into());
    }
    let open = names(&|l| l.pull && l.state == "open");
    if fact == Fact::Green {
        // One closed without a merge is no part of it any more.
        let its = |l: &Linked| l.pull && l.state != "closed";
        let is = |what: &'static str| names(&move |l| its(l) && l.checks == what);
        return match names(&its) {
            None => not("closed without a merge".into()),
            Some(_) if is("red").is_some() => not(format!("checks failed on {}", is("red")?)),
            Some(all) => match names(&|l| its(l) && l.checks != "green") {
                None => Some(Says::Passed(format!("checks green on {all}"))),
                Some(n) if is("none").as_ref() == Some(&n) => {
                    not(format!("no checks have run on {n}"))
                }
                Some(n) => not(format!("checks run on {n}")),
            },
        };
    }
    if let Some(open) = open {
        return not(format!("{open} open"));
    }
    let merged = |l: &Linked| l.pull && l.state == "merged";
    let Some(all_merged) = names(&merged) else {
        return not("closed without a merge".into());
    };
    if fact == Fact::Merged {
        return Some(Says::Passed(format!("{all_merged} merged")));
    }
    if let Some(n) = names(&|l| merged(l) && l.release.as_deref() == Some("")) {
        return Some(Says::Unknown(format!(
            "can't tell whether {n} is in a release"
        )));
    }
    if let Some(n) = names(&|l| merged(l) && l.release.is_none()) {
        return not(format!("{n} not in a release yet"));
    }
    let mut tags: Vec<&str> = (all.iter().filter(|(_, l)| merged(l)))
        .filter_map(|(_, l)| l.release.as_deref())
        .collect();
    tags.dedup();
    Some(Says::Passed(format!("{all_merged} in {}", tags.join(", "))))
}

impl Whole {
    fn open_requests(&self) -> impl Iterator<Item = (u64, &Request)> {
        let open = self.requests.iter().filter(|(_, r)| r.closed_at.is_none());
        open.map(|(n, r)| (*n, r))
    }

    /// The stages of open requests that one of pooltime's own checks passes, also those it has passed:
    /// what it said may be so no more.
    fn facts(&self) -> impl Iterator<Item = (u64, &Request, &Stage, Fact)> {
        self.open_requests().flat_map(|(n, r)| {
            let its = stages_for(&self.about.stages, r.kind.as_deref());
            let fact = |s: &&'_ Stage| s.check.as_deref().and_then(Fact::of);
            (its.into_iter().filter(|s| s.group != Group::Yours))
                .filter_map(move |s| Some((n, r, s, fact(&s)?)))
                .collect::<Vec<_>>()
        })
    }

    /// What GitHub has to be asked about for the checks: by request, whether it waits for that, its
    /// links, and whether it matters what is in a release.
    pub fn to_ask(&self) -> Vec<(bool, Vec<String>, bool)> {
        let mut all: BTreeMap<u64, (bool, Vec<String>, bool)> = BTreeMap::new();
        for (n, r, s, fact) in self.facts() {
            let links = on_github(r);
            if links.is_empty() {
                continue;
            }
            let new = || (false, links.into_iter().cloned().collect(), false);
            let one = all.entry(n).or_insert_with(new);
            one.0 |= !r.passed.contains_key(&s.name);
            one.2 |= fact == Fact::Released;
        }
        all.into_values().collect()
    }

    /// Whether a stage waits for one of pooltime's own checks.
    pub fn waits_for_a_fact(&self) -> bool {
        self.facts()
            .any(|(_, r, s, _)| !r.passed.contains_key(&s.name))
    }

    /// Note what GitHub `said` of the links that were asked about.
    pub fn see_facts(&mut self, said: &BTreeMap<String, Linked>, repo: &str, now: u64) {
        let all = self.facts();
        let told: Vec<_> = all
            .filter_map(|(n, r, s, fact)| {
                let says = tells(fact, &on_github(r), said, repo)?;
                Some((n, s.name.clone(), says, about(fact.id(), &r.links)))
            })
            .collect();
        for (n, stage, says, about) in told {
            self.checked(n, &stage, says, now);
            self.is_of(n, &stage, about);
        }
    }

    /// Note why GitHub can't be asked, on each stage that waits for that.
    pub fn no_facts(&mut self, why: &str, now: u64) {
        let waiting = self.facts();
        let waiting: Vec<_> = waiting
            .filter(|(_, r, s, _)| !r.passed.contains_key(&s.name))
            .map(|(n, _, s, _)| (n, s.name.clone()))
            .collect();
        for (n, stage) in waiting {
            self.checked(n, &stage, Says::Unknown(why.into()), now);
        }
    }

    /// The approved script `name`; else why none of that name may run.
    fn approved(&self, name: &str) -> Result<&Check, String> {
        let Some(c) = self.about.checks.get(name) else {
            return Err(format!("no script {name:?} is approved"));
        };
        // What stands here is what they said yes to, as long as that is still known.
        let yes = self.changes.get(&c.change).is_none_or(|change| {
            let said = change.verdict.as_ref().is_some_and(|v| v.said == Said::Yes);
            said && matches!(&change.what, What::Check { name: n, script, .. }
                if n == name && *script == c.script)
        });
        match yes && crate::release::sha256_hex(c.script.as_bytes()) == c.digest {
            true => Ok(c),
            false => Err(format!(
                "the script {name:?} is not as it was approved: it doesn't run"
            )),
        }
    }

    /// The approved scripts that stages wait for, and for a stage whose script may not run, why. One is
    /// run once nothing before it waits for the owner or for another check, and somebody began the
    /// request.
    pub fn runs(&self) -> Vec<(u64, String, Result<Run, String>)> {
        let mut out = Vec::new();
        for (n, r) in self.open_requests() {
            let (stages, parts) = (&self.about.stages, self.parts(n));
            let holds =
                |s: &&Stage| s.check.is_some() || matches!(s.group, Group::Yours | Group::Waiting);
            let next = its_own(stages, r, &parts).into_iter().find(holds);
            // An open part that is further back holds the whole.
            let place = |s: &Stage| stages.iter().position(|x| x.name == s.name);
            let open = parts.iter().filter(|p| p.closed_at.is_none());
            let back = open.filter_map(|p| left(stages, p, &[]).into_iter().find(holds));
            let back = back.map(place).min();
            let next = next.filter(|s| back.is_none_or(|b| b >= place(s)));
            let Some(s) = next.filter(|s| matches!(s.group, Group::Moving | Group::Done)) else {
                continue;
            };
            let name = s.check.as_deref().unwrap_or_default();
            if Fact::of(name).is_some() {
                continue;
            }
            let run = self.approved(name).and_then(|c| {
                Ok(Run {
                    request: n,
                    stage: s.name.clone(),
                    check: name.to_owned(),
                    script: c.script.clone(),
                    digest: c.digest.clone(),
                    links: arguments(&r.links)?,
                })
            });
            out.push((n, s.name.clone(), run));
        }
        out
    }

    /// What an answer of the check `name` is about when a request links `links`: `None` for a script that
    /// is approved no more.
    fn about_now(&self, name: &str, links: &[String]) -> Option<String> {
        let what = match Fact::of(name) {
            Some(_) => name,
            None => &self.about.checks.get(name)?.digest,
        };
        Some(about(what, links))
    }

    /// Take back what a check said of other links than a request has now, or what another script of that
    /// name said: it is told anew.
    pub(super) fn forget_old_runs(&mut self) {
        let open: Vec<u64> = self.open_requests().map(|(n, _)| n).collect();
        for n in open {
            let r = &self.requests[&n];
            let stages = self.about.stages.iter();
            let now: BTreeMap<String, String> = stages
                .filter_map(|s| {
                    let its = self.about_now(s.check.as_deref()?, &r.links)?;
                    Some((s.name.clone(), its))
                })
                .collect();
            let r = self.requests.get_mut(&n).expect("it is open");
            r.passed.retain(|name, p| {
                let is = |a: &String| p.about.as_ref() == Some(a);
                p.by != By::Check || now.get(name).is_none_or(is)
            });
            r.waiting.retain(|name, w| {
                let is = |a: &String| w.about.as_ref().is_none_or(|x| x == a);
                now.get(name).is_none_or(is)
            });
        }
    }

    /// Note what the script of `run` said: only while the list waits for just that run. `repo` is the
    /// list's own project.
    pub fn ran(&mut self, run: &Run, says: Says, repo: &str, now: u64) {
        if self.waits_for(run) {
            let by = |why: String| format!("{}: {why}", run.check);
            let links: Vec<_> = run.links.iter().map(|l| name(l, repo)).collect();
            let says = match says {
                // What it went by, which the assistant sets, comes first.
                Says::Passed(why) if !links.is_empty() => {
                    Says::Passed(format!("{} on {}: {why}", run.check, named(links)))
                }
                Says::Passed(why) => Says::Passed(by(why)),
                Says::NotYet(why) => Says::NotYet(by(why)),
                Says::Unknown(why) => Says::Unknown(by(why)),
            };
            self.checked(run.request, &run.stage, says, now);
            self.is_of(run.request, &run.stage, run.about());
        }
    }

    /// Note that what stands there of the check of `stage` is `about` this.
    fn is_of(&mut self, n: u64, stage: &str, about: String) {
        let Some(r) = self.requests.get_mut(&n) else {
            return;
        };
        if let Some(p) = r.passed.get_mut(stage).filter(|p| p.by == By::Check) {
            p.about = Some(about.clone());
        }
        if let Some(w) = r.waiting.get_mut(stage) {
            w.about = Some(about);
        }
    }

    fn waits_for(&self, run: &Run) -> bool {
        self.runs().iter().any(|(_, _, r)| r.as_ref() == Ok(run))
    }

    /// Note why nobody can do `run`.
    pub fn nobody_runs(&mut self, run: &Run, why: &str, now: u64) {
        if self.waits_for(run) {
            let says = Says::Unknown(format!("{}: {why}", run.check));
            self.checked(run.request, &run.stage, says, now);
        }
    }

    /// Note what the check of `stage` of request `n` says.
    pub fn checked(&mut self, n: u64, stage: &str, said: Says, now: u64) {
        let Some(r) = self.requests.get_mut(&n).filter(|r| r.closed_at.is_none()) else {
            return;
        };
        let by = r.passed.get(stage).map(|p| p.by);
        let why = match said {
            Says::Passed(proof) => {
                r.waiting.remove(stage);
                // Once is enough, and what the owner said stays theirs.
                if by.is_none_or(|by| by < By::Check) {
                    self.mark(n, stage, By::Check, says(&proof), None, now);
                }
                return;
            }
            Says::NotYet(why) => {
                if by == Some(By::Check) {
                    r.passed.remove(stage);
                }
                why
            }
            Says::Unknown(why) => why,
        };
        let why = says(&why);
        if r.passed.contains_key(stage) || r.waiting.get(stage).is_some_and(|w| w.why == why) {
            return;
        }
        let waits = Waits {
            why,
            at: now,
            about: None,
            more: Map::new(),
        };
        r.waiting.insert(stage.into(), waits);
    }

    /// The steps whose script ends with the one for `name`: those from before each script was for one step,
    /// which hold no longer.
    pub fn ends_with(&self, name: &str) -> Vec<&str> {
        let old = |s: &&Stage| {
            let check = s.check.as_deref().filter(|c| *c != name);
            check.is_some_and(|c| self.is_a_check(&s.name, c).is_err())
        };
        let all = self.about.stages.iter().filter(old);
        all.map(|s| s.name.as_str()).collect()
    }

    /// The owner takes a script back: it runs no more, and for its step a session's word is enough again.
    pub fn end_check(&mut self, name: &str, now: u64) -> Result<(), String> {
        if !self.about.checks.contains_key(name) {
            return Err(format!("no script {name:?} is approved"));
        }
        let mut stages = self.about.stages.clone();
        // With it those from before each script was for one stage, which hold no longer: nothing keeps
        // it running.
        for s in &mut stages {
            let old = |c: &str| self.is_a_check(&s.name, c).is_err();
            if s.check.as_deref().is_some_and(|c| c == name || old(c)) {
                s.check = None;
            }
        }
        self.set_stages(stages)?;
        self.settle_stale(now);
        Ok(())
    }
}

/// What reads `script`, by its first line: the program and what comes before the script itself, which it
/// takes as an argument. So nothing has to be written to a file that somebody could change on the way.
pub fn reads_with(script: &str) -> Option<&'static [&'static str]> {
    Some(match script.lines().next()?.trim_end() {
        "#!/bin/sh" => &["/bin/sh", "-c"],
        "#!/bin/bash" | "#!/usr/bin/env bash" => &["bash", "-c"],
        // Isolated: nothing in the project's folder is loaded in place of a module.
        "#!/usr/bin/env python3" => &["python3", "-I", "-c"],
        _ => return None,
    })
}

/// The links a script gets: all of them, or why it gets none. It has to know of each, and a program
/// would take one that begins with a dash for an option.
fn arguments(links: &[String]) -> Result<Vec<String>, String> {
    let fine = |l: &&String| {
        let plain = l.chars().all(|c| c.is_ascii_graphic());
        l.starts_with("https://") && l.len() <= MAX_ARG && plain
    };
    if let Some(l) = links.iter().find(|l| !fine(l)) {
        let short: String = l.chars().take(60).collect();
        return Err(format!(
            "its script takes whole links only (https://…), not {short:?}"
        ));
    }
    match links.len() > MAX_ARGS {
        true => Err(format!("its script takes {MAX_ARGS} links at most")),
        false => Ok(links.to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    fn link(sort: &str, n: u64) -> String {
        format!("https://github.com/acme/shop/{sort}/{n}")
    }

    /// Each of the four, passing and waiting.
    #[test]
    fn a_fact_follows_from_what_is_linked() {
        let pull = |state: &str, checks: &str, release: Option<&str>| json!({"pull": true, "state": state, "checks": checks, "release": release});
        let issue = |state: &str| json!({"state": state});
        let passed = |s: &str| Says::Passed(s.into());
        let not = |s: &str| Says::NotYet(s.into());
        let unknown = |s: &str| Says::Unknown(s.into());
        let (open, shut) = (pull("open", "running", None), pull("closed", "red", None));
        let merged = pull("merged", "green", None);
        let out = pull("merged", "green", Some("v2"));
        use Fact::*;
        for (fact, linked, want) in [
            (Merged, vec![merged.clone()], passed("#1 merged")),
            (
                Merged,
                vec![merged.clone(), shut.clone()],
                passed("#1 merged"),
            ),
            (
                Merged,
                vec![merged.clone(), issue("open")],
                passed("#1 merged"),
            ),
            (Merged, vec![merged.clone(), open.clone()], not("#2 open")),
            (Merged, vec![shut.clone()], not("closed without a merge")),
            (
                Merged,
                vec![issue("closed")],
                not("no pull request is linked"),
            ),
            (Merged, vec![], not("no pull request is linked")),
            (
                Merged,
                vec![merged.clone(), json!({})],
                unknown("#2 can't be seen on GitHub"),
            ),
            (
                Green,
                vec![pull("open", "green", None)],
                passed("checks green on #1"),
            ),
            (
                Green,
                vec![merged.clone(), shut.clone()],
                passed("checks green on #1"),
            ),
            (
                Green,
                vec![merged.clone(), open.clone()],
                not("checks run on #2"),
            ),
            (
                Green,
                vec![open.clone(), pull("open", "red", None)],
                not("checks failed on #2"),
            ),
            (
                Green,
                vec![pull("open", "none", None)],
                not("no checks have run on #1"),
            ),
            (
                Green,
                vec![pull("open", "new", None)],
                not("checks run on #1"),
            ),
            (Green, vec![shut.clone()], not("closed without a merge")),
            (Green, vec![], not("no pull request is linked")),
            (
                Closed,
                vec![issue("closed"), open.clone()],
                passed("#1 closed"),
            ),
            (Closed, vec![issue("closed"), issue("open")], not("#2 open")),
            (Closed, vec![merged.clone()], not("no issue is linked")),
            (
                Released,
                vec![out.clone(), shut.clone()],
                passed("#1 in v2"),
            ),
            (
                Released,
                vec![out.clone(), merged.clone()],
                not("#2 not in a release yet"),
            ),
            (Released, vec![out.clone(), open], not("#2 open")),
            (
                Released,
                vec![pull("merged", "", Some(""))],
                unknown("can't tell whether #1 is in a release"),
            ),
            (Released, vec![shut], not("closed without a merge")),
        ] {
            let links: Vec<_> = (1..=linked.len() as u64).map(|n| link("pull", n)).collect();
            let links: Vec<&String> = links.iter().collect();
            let said = links.iter().zip(&linked);
            let said =
                said.map(|(l, v)| (l.to_string(), serde_json::from_value(v.clone()).unwrap()));
            let said: BTreeMap<String, Linked> = said.collect();
            let got = tells(fact, &links, &said, "Acme/shop");
            assert_eq!(got.as_ref(), Some(&want), "{fact:?} {linked:?}");
        }
        let one = link("pull", 1);
        assert_eq!(
            tells(Merged, &[&one], &BTreeMap::new(), ""),
            None,
            "not asked"
        );
        let said = [(one.clone(), serde_json::from_value(merged).unwrap())].into();
        let named = tells(Merged, &[&one], &said, "acme/other");
        assert_eq!(named, Some(passed("acme/shop#1 merged")));
    }

    const SCRIPT: &str = "#!/bin/sh\necho passed";

    /// A list whose stages are building, merged, `your word` and live, which goes by a script
    /// that the owner said yes to.
    fn list() -> Whole {
        let mut l = Whole::default();
        l.about.running = super::super::Running::On;
        let stages = json!([
            {"name": "building", "group": "moving"},
            {"name": "merged", "group": "moving", "check": "pr-merged"},
            {"name": "your word", "group": "yours"},
            {"name": "live", "group": "done"},
        ]);
        l.about.stages = serde_json::from_value(stages).unwrap();
        let p =
            json!({"why": "x", "check": {"step": "live", "does": "Is it live?", "script": SCRIPT}});
        l.propose(serde_json::from_value(p).unwrap(), 1).unwrap();
        assert!(l.approved("live").is_err(), "only proposed");
        l.answer_change(1, Said::Yes, None, "desk", 2).unwrap();
        assert_eq!(l.about.stages[3].check.as_deref(), Some("live"));
        let r = json!({"title": "Paint", "words": "paint it", "asked_at": 1, "begun_at": 1,
            "links": [link("pull", 7)]});
        l.requests.insert(1, serde_json::from_value(r).unwrap());
        l
    }

    fn pass(l: &mut Whole, stage: &str, by: By) {
        l.mark(1, stage, by, "x".into(), None, NOW);
    }

    fn at(l: &Whole) -> Option<&str> {
        l.stage(1).map(|s| s.name.as_str())
    }

    #[test]
    fn a_script_runs_when_its_turn_has_come() {
        let mut l = list();
        assert!(l.runs().is_empty(), "it isn't merged");
        pass(&mut l, "merged", By::Check);
        assert!(l.runs().is_empty(), "it waits for the owner");
        pass(&mut l, "your word", By::Owner);
        let runs = l.runs();
        assert_eq!(runs.len(), 1);
        let run = runs[0].2.clone().unwrap();
        assert_eq!(run.script, SCRIPT);
        assert_eq!(run.links, [link("pull", 7)]);
        for bad in ["--help", "https://x.example/a b", "#8"] {
            let mut l = l.clone();
            let r = l.requests.get_mut(&1).unwrap();
            r.links.push(bad.into());
            let why = l.runs().remove(0).2.unwrap_err();
            assert!(why.contains(bad), "{why}");
        }
        l.ran(&run, Says::NotYet("v1 is\nlive".into()), "acme/shop", NOW);
        assert_eq!(l.requests[&1].waiting["live"].why, "live: v1 is live");
        assert_eq!(at(&l), Some("live"));
        l.ran(
            &run,
            Says::Unknown("took over 60 seconds".into()),
            "acme/shop",
            NOW + 1,
        );
        assert_eq!(at(&l), Some("live"));
        l.ran(
            &run,
            Says::Passed("v2 is live".into()),
            "acme/shop",
            NOW + 2,
        );
        assert_eq!(at(&l), None);
        let p = &l.requests[&1].passed["live"];
        assert_eq!(
            (p.by, p.proof.as_str()),
            (By::Check, "live on #7: v2 is live")
        );
        assert!(l.requests[&1].waiting.is_empty() && l.runs().is_empty());
        // One that nobody began has nothing to look at.
        let mut l = list();
        l.about.stages = serde_json::from_value(json!([
            {"name": "asked", "group": "waiting"},
            {"name": "live", "group": "done", "check": "live"},
        ]))
        .unwrap();
        assert_eq!(l.runs().len(), 1);
        l.requests.get_mut(&1).unwrap().begun_at = None;
        assert!(l.runs().is_empty());
    }

    /// "Done when" of part 5: a script that nobody approved, or that changed since, never runs.
    #[test]
    fn only_the_script_that_was_approved_runs() {
        let mut l = list();
        l.about.stages.retain(|s| s.name == "live");
        let runs = |l: &Whole| l.runs().remove(0).2;
        let was = runs(&l).unwrap();
        let mut other = l.clone();
        other.about.checks.get_mut("live").unwrap().script += "\n";
        assert!(runs(&other).unwrap_err().contains("not as it was approved"));
        // Changed together with its digest: it is still not what they said yes to.
        let c = other.about.checks.get_mut("live").unwrap();
        c.digest = crate::release::sha256_hex(c.script.as_bytes());
        assert!(runs(&other).unwrap_err().contains("not as it was approved"));
        // Another one of that name only waits for them. After their yes the old one's answer is none.
        let new = "#!/bin/sh\necho 'passed: yes'";
        let p = json!({"why": "x", "check": {"step": "live", "does": "x", "script": new}});
        l.propose(serde_json::from_value(p).unwrap(), 3).unwrap();
        assert_eq!(runs(&l), Ok(was.clone()));
        l.answer_change(2, Said::Yes, None, "desk", 4).unwrap();
        assert_eq!(runs(&l).unwrap().script, new);
        l.ran(&was, Says::Passed("x".into()), "acme/shop", NOW);
        assert_eq!(at(&l), Some("live"));
        l.end_check("live", 5).unwrap();
        assert!(l.runs().is_empty() && l.about.checks.is_empty());
        assert_eq!(l.about.stages[0].check, None, "a session's word is enough");
        l.pass("R1", "live", "seen by a session", NOW).unwrap();
        assert_eq!(at(&l), None);
        assert!(l.end_check("live", 5).is_err());
    }

    /// An answer is for what was asked: not once the request changed, closed, or the stages did.
    #[test]
    fn a_late_answer_passes_nothing() {
        let mut l = list();
        l.about.stages.retain(|s| s.name == "live");
        let run = l.runs().remove(0).2.unwrap();
        let mut linked = l.clone();
        linked.requests.get_mut(&1).unwrap().links = vec![link("pull", 8)];
        let mut closed = l.clone();
        closed.requests.get_mut(&1).unwrap().closed_at = Some(1);
        let mut staged = l.clone();
        staged.about.stages[0].check = Some("pr-merged".into());
        for mut l in [linked, closed, staged] {
            let was = l.clone();
            l.ran(&run, Says::Passed("x".into()), "acme/shop", NOW);
            assert_eq!(l, was);
        }
    }

    /// A pass is for the links and the script that it was given for.
    #[test]
    fn a_scripts_pass_ends_with_what_it_was_about() {
        let mut l = list();
        l.about.stages.retain(|s| s.name == "live");
        let run = l.runs().remove(0).2.unwrap();
        l.ran(&run, Says::Passed("a\n\u{202e}b".into()), "acme/shop", NOW);
        assert_eq!(l.requests[&1].passed["live"].proof, "live on #7: a b");
        let set = |v: Value| serde_json::from_value(v).unwrap();
        l.set("R1", set(json!({"line": "on its way"})), None, NOW)
            .unwrap();
        assert_eq!(at(&l), None, "nothing of that changed");
        let mut waits = l.clone();
        waits.requests.get_mut(&1).unwrap().passed.clear();
        waits.ran(&run, Says::NotYet("v1".into()), "acme/shop", NOW);
        assert!(waits.requests[&1].waiting.contains_key("live"));
        let new = json!({"links": [link("pull", 8)]});
        waits.set("R1", set(new), None, NOW).unwrap();
        assert!(
            waits.requests[&1].waiting.is_empty(),
            "that was of the other"
        );
        let mut other = l.clone();
        let links = json!({"links": [link("pull", 8)]});
        other.set("R1", set(links), None, NOW).unwrap();
        assert_eq!(at(&other), Some("live"));
        assert_eq!(other.runs().len(), 1);
        // Also once the owner took the script back.
        let mut ended = l.clone();
        ended.end_check("live", 5).unwrap();
        assert_eq!(at(&ended), None);
        let links = json!({"links": [link("pull", 8)]});
        ended.set("R1", set(links), None, NOW).unwrap();
        assert_eq!(at(&ended), Some("live"));
        let p = json!({"why": "x", "check": {"step": "live", "does": "x", "script": "#!/bin/sh"}});
        l.propose(serde_json::from_value(p).unwrap(), 3).unwrap();
        assert_eq!(at(&l), None);
        l.answer_change(2, Said::Yes, None, "desk", 4).unwrap();
        assert_eq!(at(&l), Some("live"));
    }

    /// A whole that nobody was on goes by its parts, and its own script still runs.
    #[test]
    fn a_whole_gets_its_script_run_after_its_parts() {
        let mut l = list();
        pass(&mut l, "merged", By::Check);
        pass(&mut l, "your word", By::Owner);
        let mut part = l.requests[&1].clone();
        part.parent = Some(1);
        part.closed_at = Some(NOW);
        l.requests.insert(2, part);
        let whole = l.requests.get_mut(&1).unwrap();
        whole.passed.clear();
        whole.begun_at = None;
        assert_eq!(at(&l), Some("merged"), "what it links itself is looked at");
        l.requests.get_mut(&1).unwrap().links.clear();
        assert_eq!(at(&l), Some("live"));
        assert_eq!(l.runs().len(), 1);
        // Another part is behind: nothing of the whole can be live yet.
        let mut behind = l.requests[&2].clone();
        behind.closed_at = None;
        behind.passed.clear();
        l.requests.insert(3, behind);
        assert_eq!(at(&l), Some("building"));
        assert!(l.runs().iter().all(|(n, ..)| *n != 1));
        l.requests.remove(&3);
        // One that was dropped got nowhere.
        l.requests.get_mut(&2).unwrap().dropped = true;
        assert_eq!(at(&l), Some("building"));
        assert!(l.runs().is_empty());
    }

    /// No check's pass outlives the links that it saw, and another kind is no way round it.
    #[test]
    fn other_links_and_kinds_take_nothing_past_a_check() {
        let mut l = list();
        let stages = json!([
            {"name": "merged", "group": "moving", "check": "pr-merged", "kinds": ["code"]},
            {"name": "said", "group": "done", "kinds": ["code", "note"]},
        ]);
        l.about.stages = serde_json::from_value(stages).unwrap();
        l.requests.get_mut(&1).unwrap().kind = Some("code".into());
        let v = json!({link("pull", 7): {"pull": true, "state": "merged"}});
        let said = serde_json::from_value(v).unwrap();
        l.see_facts(&said, "acme/shop", NOW);
        assert_eq!(at(&l), Some("said"));
        let set =
            |l: &mut Whole, v: Value| l.set("R1", serde_json::from_value(v).unwrap(), None, NOW);
        let why = set(&mut l, json!({"kind": "note"})).unwrap_err();
        assert!(why.contains("a check tells"), "{why}");
        set(&mut l, json!({"links": [link("pull", 7)], "line": "x"})).unwrap();
        assert_eq!(at(&l), Some("said"), "the same links");
        set(&mut l, json!({"links": [link("pull", 8)]})).unwrap();
        assert_eq!(at(&l), Some("merged"));
        assert!(l.waits_for_a_fact(), "so GitHub is asked soon");
        assert!(l.close("R1", "done", Some("nothing"), NOW).is_err());
        // The first kind it gets says what it is, unless a check passed what that has not.
        let r = l.requests.get_mut(&1).unwrap();
        (r.kind, r.links) = (None, vec![link("pull", 7)]);
        l.see_facts(&said, "acme/shop", NOW);
        assert!(set(&mut l, json!({"kind": "note"})).is_err());
        set(&mut l, json!({"kind": "code"})).unwrap();
    }

    #[test]
    fn links_of_other_projects_are_named_first() {
        let mut links: Vec<_> = (1..20).map(|n| link("pull", n)).collect();
        links.push("https://github.com/other/thing/pull/5".into());
        let merged = Linked {
            pull: true,
            state: "merged".into(),
            ..Default::default()
        };
        let said = links.iter().map(|l| (l.clone(), merged.clone())).collect();
        let links: Vec<_> = links.iter().collect();
        let want = Says::Passed("other/thing#5, #1, #2 and 17 more merged".into());
        assert_eq!(tells(Fact::Merged, &links, &said, "acme/shop"), Some(want));
    }

    #[test]
    fn a_fact_that_is_so_no_more_takes_its_pass_back() {
        let said = |state: &str| -> BTreeMap<String, Linked> {
            let v = json!({link("pull", 7): {"pull": true, "state": state}});
            serde_json::from_value(v).unwrap()
        };
        let mut l = list();
        l.see_facts(&said("merged"), "acme/shop", NOW);
        assert_eq!(at(&l), Some("your word"));
        assert!(!l.waits_for_a_fact());
        // Not being able to look says nothing.
        l.see_facts(&said(""), "acme/shop", NOW);
        l.no_facts("nobody can look", NOW);
        assert_eq!(at(&l), Some("your word"));
        assert!(l.requests[&1].waiting.is_empty());
        let r = l.requests.get_mut(&1).unwrap();
        r.links.push(link("pull", 8));
        l.see_facts(&said("merged"), "acme/shop", NOW);
        assert_eq!(at(&l), Some("your word"), "8 was not asked about");
        l.see_facts(
            &said("merged")
                .into_iter()
                .chain([(
                    link("pull", 8),
                    Linked {
                        pull: true,
                        state: "open".into(),
                        ..Default::default()
                    },
                )])
                .collect(),
            "acme/shop",
            NOW,
        );
        assert_eq!(at(&l), Some("building"));
        assert_eq!(l.requests[&1].waiting["merged"].why, "#8 open");
        // What the owner said stays.
        pass(&mut l, "merged", By::Owner);
        l.see_facts(&said("open"), "acme/shop", NOW);
        l.requests.get_mut(&1).unwrap().links.pop();
        l.see_facts(&said("open"), "acme/shop", NOW);
        assert_eq!(l.requests[&1].passed["merged"].by, By::Owner);
    }

    #[test]
    fn what_a_check_says_is_one_clean_line() {
        assert_eq!(says("a\n\tb\u{202e}c \u{7}d"), "a bc d");
        let long = says(&"x".repeat(999));
        assert!(long.chars().count() == MAX_SAYS && long.ends_with('…'));
    }
}
