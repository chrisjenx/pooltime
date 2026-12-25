//! Block Kit: the per-session card (only while a session needs the owner), the Answer… / Reply… /
//! launch modals, the loading modal every modal opens with, the live watch message and the Home
//! tab. Action ids and button values match the standalone notifier it replaces.

use std::collections::BTreeMap;

use pooltime_plugin::{OpenQuestion, Peek, Question, QuestionOption, Repo, Session, ToolCall};
use serde_json::{json, Map, Value};

use crate::mrkdwn::{self, esc, Links};
use crate::redact::{cut, one_line};

pub const LOADING_TEXT: &str = ":hourglass_flowing_sand: Loading…";

fn plain(s: &str, max: usize) -> Value {
    json!({"type": "plain_text", "text": cut(s, max), "emoji": true})
}

fn section(s: &str) -> Value {
    json!({"type": "section", "text": {"type": "mrkdwn", "text": cut(s, 3000)}})
}

fn context(s: &str) -> Value {
    json!({"type": "context", "elements": [{"type": "mrkdwn", "text": cut(s, 3000)}]})
}

fn button(text: &str, action: &str, value: Value) -> Value {
    json!({"type": "button", "text": plain(text, 75), "action_id": action, "value": value.to_string()})
}

fn primary(mut b: Value) -> Value {
    b["style"] = json!("primary");
    b
}

/// The session's display name.
pub fn name(s: &Session) -> String {
    if !s.name.trim().is_empty() {
        s.name.clone()
    } else if !s.job_id.is_empty() {
        s.job_id.clone()
    } else {
        cut(&s.session_id, 12)
    }
}

/// The repo folder it runs in (`app`), else its project.
pub fn repo(s: &Session) -> String {
    let dir = if s.project_dir.is_empty() {
        &s.cwd
    } else {
        &s.project_dir
    };
    dir.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| s.project.clone())
}

fn attach_id(s: &Session) -> &str {
    if s.job_id.is_empty() {
        &s.session_id
    } else {
        &s.job_id
    }
}

fn stop_button(s: &Session) -> Value {
    let mut b = button("Stop job", "stop", json!({"s": s.session_id}));
    b["style"] = json!("danger");
    b["confirm"] = json!({
        "title": plain("Stop this job?", 100),
        "text": {"type": "mrkdwn", "text": format!("Stops *{}* on `{}` (`claude stop {}`). Its conversation is kept.",
            esc(&name(s)), esc(&s.machine), esc(attach_id(s)))},
        "confirm": plain("Stop", 30), "deny": plain("Cancel", 30), "style": "danger",
    });
    b
}

fn is_recommended(o: &QuestionOption) -> bool {
    o.label.to_ascii_lowercase().contains("(recommended)")
}

fn label(o: &QuestionOption) -> &str {
    if o.label.is_empty() {
        "?"
    } else {
        &o.label
    }
}

fn header(q: &Question) -> &str {
    q.header
        .as_deref()
        .filter(|h| !h.is_empty())
        .unwrap_or("Question")
}

/// A question's options as (original index, option), recommended first.
fn ordered(q: &Question) -> Vec<(usize, &QuestionOption)> {
    let mut opts: Vec<(usize, &QuestionOption)> = q.options.iter().enumerate().collect();
    opts.sort_by_key(|(_, o)| !is_recommended(o));
    opts
}

/// Slack cuts option and button text at 75 chars, so the full options go in the message text,
/// numbered to match the `n. label` buttons and radio rows.
fn option_lines(q: &Question, md: &dyn Fn(&str) -> String) -> String {
    ordered(q)
        .into_iter()
        .enumerate()
        .map(
            |(n, (_, o))| match o.description.as_deref().filter(|d| !d.trim().is_empty()) {
                Some(d) => format!("    *{}.* {} — {}\n", n + 1, md(label(o)), md(d)),
                None => format!("    *{}.* {}\n", n + 1, md(label(o))),
            },
        )
        .collect()
}

fn numbered(n: usize, o: &QuestionOption) -> String {
    format!("{}. {}", n + 1, label(o))
}

/// The answer that picks every question's recommended option, if each question has one.
pub fn recommended_answer(qs: &[Question]) -> Option<String> {
    let mut parts = Vec::new();
    for q in qs {
        let picks: Vec<&str> = ordered(q)
            .into_iter()
            .filter(|(_, o)| is_recommended(o))
            .map(|(_, o)| label(o))
            .collect();
        let picks: Vec<&str> = if q.multi_select {
            picks
        } else {
            picks.into_iter().take(1).collect()
        };
        if picks.is_empty() {
            return None;
        }
        parts.push((q.question.as_str(), picks.join(", ")));
    }
    match parts.as_slice() {
        [] => None,
        [(_, a)] => Some(a.clone()),
        _ => Some(
            parts
                .iter()
                .map(|(q, a)| format!("{} = {a}", if q.is_empty() { "Question" } else { q }))
                .collect::<Vec<_>>()
                .join("; "),
        ),
    }
}

fn waited(secs: u64) -> String {
    match secs {
        s if s >= 86_400 => format!(" · {}d", s / 86_400),
        s if s >= 3_600 => format!(" · {}h", s / 3_600),
        _ => String::new(),
    }
}

/// What a card shows besides the session.
pub struct CardView<'a> {
    pub links: &'a Links,
    /// Seconds the session has been waiting on the owner.
    pub waited_secs: u64,
    /// How many profiles the fleet's sessions span ([`profile_count`]): with 2 or more the card
    /// names the session's profile.
    pub profiles: usize,
}

/// How many distinct Claude Code profiles `sessions` span (sessions without one don't count).
pub fn profile_count<'a>(sessions: impl IntoIterator<Item = &'a Session>) -> usize {
    sessions
        .into_iter()
        .filter_map(|s| s.profile.as_deref())
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// The profile a card names: the session's label (else its id), only when the fleet spans
/// `profiles` ≥ 2.
fn profile_tag(s: &Session, profiles: usize) -> Option<&str> {
    if profiles < 2 {
        return None;
    }
    s.profile_label
        .as_deref()
        .filter(|l| !l.trim().is_empty())
        .or(s.profile.as_deref())
}

fn state_label(state: &str) -> (&'static str, &'static str) {
    match state {
        "blocked" => (":double_vertical_bar:", "needs you"),
        "done" | "failed" | "stopped" => (":checkered_flag:", "finished"),
        "" => (":white_circle:", "ended"),
        _ => (":gear:", "working"),
    }
}

/// The session's card: status, plus what it said and asked when it's waiting on the owner.
/// Returns the blocks and the notification text.
pub fn card(s: &Session, peek: Option<&Peek>, v: &CardView) -> (Vec<Value>, String) {
    let sid = s.session_id.as_str();
    let waiting = s.waiting();
    let finished = s.finished() || s.state.is_empty();
    let (emoji, state) = state_label(&s.state);
    let age = if waiting {
        waited(v.waited_secs)
    } else {
        String::new()
    };
    let tag = profile_tag(s, v.profiles);
    let profile = tag.map(|p| format!("{} · ", esc(p))).unwrap_or_default();
    let mut blocks = vec![section(&format!(
        "{emoji} *{}* · {} · `{}` · {profile}_{state}{age}_",
        esc(&name(s)),
        esc(&repo(s)),
        esc(&s.machine)
    ))];
    let md = |t: &str| mrkdwn::mrkdwn(t, v.links);
    let mut asks = String::new();
    let mut actions = Vec::new();
    let question = peek.and_then(|p| p.question.as_ref());
    match (waiting, question) {
        (true, Some(oq)) => {
            let list = &oq.questions;
            for q in list {
                asks.push_str(&format!("• *{}* {}\n", esc(header(q)), md(&q.question)));
                asks.push_str(&option_lines(q, &md));
            }
            let single = list.len() == 1 && !list[0].multi_select;
            if single {
                for (n, (oi, o)) in ordered(&list[0]).into_iter().take(20).enumerate() {
                    let b = button(
                        &numbered(n, o),
                        &format!("answer_{oi}"),
                        json!({"s": sid, "t": oq.tool_use_id, "o": oi}),
                    );
                    actions.push(if is_recommended(o) { primary(b) } else { b });
                }
                actions.push(button("Other…", "reply", json!({"s": sid})));
            } else if recommended_answer(list).is_some() {
                actions.push(primary(button(
                    "Go with recommended",
                    "recommended",
                    json!({"s": sid, "t": oq.tool_use_id}),
                )));
                actions.push(button("Answer…", "reply", json!({"s": sid})));
            } else {
                actions.push(primary(button("Answer…", "reply", json!({"s": sid}))));
            }
        }
        (true, None) => {
            let needs = s
                .needs
                .as_deref()
                .or(s.detail.as_deref())
                .filter(|n| !n.trim().is_empty())
                .unwrap_or("Waiting on you.");
            asks.push_str(&format!("*{}*", md(needs)));
            actions.push(primary(button("Reply…", "reply", json!({"s": sid}))));
            if let Some(r) = peek
                .and_then(|p| p.suggested_reply.as_deref())
                .filter(|r| !r.trim().is_empty())
            {
                actions.push(button(
                    &format!("Send “{}”", cut(r, 60)),
                    "suggest",
                    json!({"s": sid, "a": cut(r, 1500)}),
                ));
            }
        }
        (false, _) => {
            if let Some(l) = s.detail.as_deref().filter(|_| !finished) {
                blocks.push(section(&esc(&cut(l, 300))));
            }
        }
    }
    if waiting {
        if let Some(lead) = peek.and_then(|p| p.said.last()) {
            blocks.push(section(&md(&mrkdwn::tail(lead, 1800))));
        }
        if !asks.is_empty() {
            blocks.push(section(asks.trim_end()));
        }
    }
    if !actions.is_empty() {
        blocks.push(json!({"type": "actions", "block_id": "answer", "elements": actions}));
    }
    if !finished {
        let mut controls = Vec::new();
        if !waiting {
            controls.push(button("Reply…", "reply", json!({"s": sid})));
        }
        controls.push(button("Watch", "watch", json!({"s": sid})));
        controls.push(stop_button(s));
        if waiting {
            controls.push(button("Dismiss", "dismiss", json!({"s": sid})));
        }
        blocks.push(json!({"type": "actions", "block_id": "controls", "elements": controls}));
    }
    blocks.push(context(&format!(
        "Reply in the thread to message this job · on `{}` · `claude attach {}`",
        esc(&s.machine),
        esc(attach_id(s))
    )));
    let prefix = tag.map(|p| format!("{p} · ")).unwrap_or_default();
    (
        blocks,
        format!("{prefix}{} {state} on {}", name(s), s.machine),
    )
}

/// A modal that opens at once (Slack trigger ids expire after 3 s) and is filled in later with
/// `views.update`.
pub fn loading_modal(title: &str) -> Value {
    json!({
        "type": "modal",
        "title": plain(title, 24),
        "close": plain("Cancel", 24),
        "blocks": [section(LOADING_TEXT)],
    })
}

/// A modal that only says something (the session went away, a call failed).
pub fn notice_modal(title: &str, text: &str) -> Value {
    json!({
        "type": "modal",
        "title": plain(title, 24),
        "close": plain("Close", 24),
        "blocks": [section(text)],
    })
}

/// Answer… modal mirroring the question dialog: each question's options plus own words.
pub fn answer_modal(s: &Session, oq: &OpenQuestion) -> Value {
    let mut blocks = vec![section(&format!(
        "*{}* · `{}`",
        esc(&name(s)),
        esc(&s.machine)
    ))];
    let links = Links::default();
    let md = |t: &str| mrkdwn::mrkdwn(t, &links);
    for (qi, q) in oq.questions.iter().enumerate() {
        let options: Vec<Value> = ordered(q)
            .into_iter()
            .take(9)
            .enumerate()
            .map(
                |(n, (oi, o))| json!({"text": plain(&numbered(n, o), 75), "value": oi.to_string()}),
            )
            .collect();
        let kind = if q.multi_select {
            "checkboxes"
        } else {
            "radio_buttons"
        };
        let element = json!({"type": kind, "action_id": "v", "options": options});
        blocks.push(section(&format!(
            "*{}* {}\n{}",
            esc(header(q)),
            md(&q.question),
            option_lines(q, &md)
        )));
        blocks.push(json!({"type": "input", "block_id": format!("q{qi}"), "optional": true,
            "label": plain(if q.multi_select { "Pick any" } else { "Pick one" }, 2000), "element": element}));
        blocks.push(
            json!({"type": "input", "block_id": format!("o{qi}"), "optional": true,
            "label": plain("Or answer in your own words", 2000),
            "element": {"type": "plain_text_input", "action_id": "v", "multiline": true}}),
        );
    }
    json!({
        "type": "modal", "callback_id": "answer_modal", "notify_on_close": true,
        "private_metadata": json!({"s": s.session_id, "t": oq.tool_use_id}).to_string(),
        "title": plain("Answer", 24), "submit": plain("Send", 24), "close": plain("Cancel", 24),
        "blocks": blocks,
    })
}

/// Text to send for the modal's answers ("Q = A; …" for several), or per-block errors.
pub fn compose_answers(qs: &[Question], values: &Value) -> Result<String, Map<String, Value>> {
    let mut parts = Vec::new();
    let mut errors = Map::new();
    for (qi, q) in qs.iter().enumerate() {
        let picked = values.pointer(&format!("/q{qi}/v"));
        let mut idx: Vec<usize> = Vec::new();
        if let Some(v) = picked
            .and_then(|p| p.pointer("/selected_option/value"))
            .and_then(Value::as_str)
        {
            idx.extend(v.parse::<usize>().ok());
        }
        for o in picked
            .and_then(|p| p.get("selected_options"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(v) = o.get("value").and_then(Value::as_str) {
                idx.extend(v.parse::<usize>().ok());
            }
        }
        let labels: Vec<&str> = idx
            .iter()
            .filter_map(|i| q.options.get(*i))
            .map(|o| o.label.as_str())
            .collect();
        let own = values
            .pointer(&format!("/o{qi}/v/value"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let answer = match (labels.is_empty(), own.is_empty()) {
            (true, true) => {
                errors.insert(
                    format!("q{qi}"),
                    json!("Pick an option or type your own answer below."),
                );
                continue;
            }
            (false, true) => labels.join(", "),
            (true, false) => own.to_string(),
            (false, false) => format!("{}, {own}", labels.join(", ")),
        };
        let question = if q.question.is_empty() {
            "Question"
        } else {
            &q.question
        };
        parts.push((question.to_string(), answer));
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(match parts.as_slice() {
        [(_, a)] => a.clone(),
        _ => parts
            .iter()
            .map(|(q, a)| format!("{q} = {a}"))
            .collect::<Vec<_>>()
            .join("; "),
    })
}

pub fn reply_modal(s: &Session) -> Value {
    let line = s
        .needs
        .as_deref()
        .or(s.detail.as_deref())
        .unwrap_or_default();
    json!({
        "type": "modal", "callback_id": "reply_modal", "private_metadata": s.session_id,
        "title": plain("Reply to job", 24), "submit": plain("Send", 24), "close": plain("Cancel", 24),
        "blocks": [
            section(&format!("*{}* · `{}`\n{}", esc(&name(s)), esc(&s.machine), esc(line))),
            {"type": "input", "block_id": "reply", "label": plain("Your reply", 2000),
             "element": {"type": "plain_text_input", "action_id": "text", "multiline": true}},
        ],
    })
}

/// One tool call as `✓ Bash · run tests`.
pub fn tool_line(t: &ToolCall) -> String {
    let mark = match t.status {
        pooltime_plugin::ToolStatus::Running => "⏳",
        pooltime_plugin::ToolStatus::Ok => "✓",
        pooltime_plugin::ToolStatus::Error => "✗",
    };
    if t.summary.is_empty() {
        format!("{mark} {}", t.name)
    } else {
        format!("{mark} {} · {}", t.name, t.summary)
    }
}

/// The live (or final) watch message: latest text and the last tool calls.
pub fn watch(s: &Session, peek: &Peek, footer: &str, live: bool) -> (Vec<Value>, String) {
    let emoji = match s.state.as_str() {
        "blocked" => ":double_vertical_bar:",
        "done" | "failed" | "stopped" | "" => ":checkered_flag:",
        _ => ":eyes:",
    };
    let mut blocks = vec![section(&format!(
        "{emoji} Watching *{}* · `{}` · {}",
        esc(&name(s)),
        esc(&s.machine),
        esc(&s.state)
    ))];
    if let Some(t) = peek.last_text.as_deref().filter(|t| !t.trim().is_empty()) {
        let quoted: String = cut(t, 600)
            .lines()
            .map(|l| format!("> {}\n", esc(l)))
            .collect();
        blocks.push(section(&quoted));
    }
    if !peek.tools.is_empty() {
        let lines: String = peek
            .tools
            .iter()
            .map(|t| format!("{}\n", esc(&tool_line(t)).replace('`', "'")))
            .collect();
        blocks.push(section(&format!("```{lines}```")));
    }
    blocks.push(context(footer));
    if live {
        blocks.push(json!({"type": "actions", "elements": [button("Stop watching", "unwatch", json!({"s": s.session_id}))]}));
    }
    (blocks, format!("Watching {}", name(s)))
}

/// The Home tab: every live session on every machine, waiting ones first.
pub fn home(sessions: &[Session], updated: &str) -> Value {
    let mut live: Vec<&Session> = sessions.iter().filter(|s| !s.finished()).collect();
    let machines: std::collections::BTreeSet<&str> =
        live.iter().map(|s| s.machine.as_str()).collect();
    let mut blocks = vec![
        json!({"type": "header", "text": plain("Claude jobs", 150)}),
        context(&format!(
            "Claude Code sessions on {} · updated {updated}",
            match machines.len() {
                0 | 1 => "your machine".to_string(),
                n => format!("{n} machines"),
            }
        )),
        json!({"type": "actions", "elements": [primary(button("Start a job…", "launch", json!({})))]}),
        json!({"type": "divider"}),
    ];
    if live.is_empty() {
        blocks.push(section("_No running jobs._"));
    }
    live.sort_by(|a, b| {
        (!a.waiting(), &a.machine, &a.name).cmp(&(!b.waiting(), &b.machine, &b.name))
    });
    for s in live.into_iter().take(30) {
        let (emoji, line) = if s.waiting() {
            (
                ":double_vertical_bar:",
                s.needs.as_deref().unwrap_or("Waiting on you"),
            )
        } else {
            (":gear:", s.state.as_str())
        };
        blocks.push(section(&format!(
            "{emoji} *{}* · {} · `{}`\n{}",
            esc(&name(s)),
            esc(&repo(s)),
            esc(&s.machine),
            esc(&cut(&one_line(line), 300))
        )));
        if let Some(d) = s.detail.as_deref().filter(|d| !d.trim().is_empty()) {
            blocks.push(context(&esc(&cut(&one_line(d), 300))));
        }
        let reply = button("Reply…", "reply", json!({"s": s.session_id}));
        let reply = if s.waiting() { primary(reply) } else { reply };
        blocks.push(json!({"type": "actions", "elements": [reply,
            button("Watch", "watch", json!({"s": s.session_id})), stop_button(s)]}));
    }
    json!({"type": "home", "blocks": blocks})
}

/// The repo picker's value for a repo on `machine` (`None` = let the fleet place it).
pub fn repo_value(machine: Option<&str>, repo: &str) -> String {
    json!({"m": machine, "r": repo}).to_string()
}

/// (machine, repo) from a repo picker value.
pub fn parse_repo_value(v: &str) -> Option<(Option<String>, String)> {
    let v: Value = serde_json::from_str(v).ok()?;
    let repo = v.get("r")?.as_str()?.to_string();
    let machine = v.get("m").and_then(Value::as_str).map(str::to_string);
    Some((machine, repo))
}

/// "Start a job…": prompt, repo (`the fleet picks` entries, then `machine · repo` per machine),
/// model and an optional name. `channel` is where the confirmation goes.
pub fn launch_modal(repos: &[Repo], models: &[String], channel: &str) -> Value {
    let opt = |label: &str, value: String| json!({"text": plain(label, 75), "value": value});
    let mut names: Vec<&str> = repos.iter().map(|r| r.name.as_str()).collect();
    names.sort();
    names.dedup();
    let mut by_machine: BTreeMap<&str, Vec<&Repo>> = BTreeMap::new();
    for r in repos {
        by_machine
            .entry(r.machine.as_deref().unwrap_or("local"))
            .or_default()
            .push(r);
    }
    let mut groups = Vec::new();
    let mut first: Option<Value> = None;
    if by_machine.len() > 1 {
        let any: Vec<Value> = names
            .iter()
            .take(100)
            .map(|n| opt(&format!("{n} · the fleet picks"), repo_value(None, n)))
            .collect();
        first = any.first().cloned();
        groups.push(json!({"label": plain("The fleet picks the machine", 75), "options": any}));
    }
    for (machine, rs) in by_machine.iter().take(99) {
        let mut rs = rs.clone();
        rs.sort_by(|a, b| a.name.cmp(&b.name));
        let options: Vec<Value> = rs
            .iter()
            .take(100)
            .map(|r| {
                opt(
                    &format!("{machine} · {}", r.name),
                    repo_value(Some(machine), &r.name),
                )
            })
            .collect();
        if first.is_none() {
            first = options.first().cloned();
        }
        groups.push(json!({"label": plain(machine, 75), "options": options}));
    }
    let mut repo = json!({"type": "static_select", "action_id": "v", "option_groups": groups});
    if let Some(f) = first {
        repo["initial_option"] = f;
    }
    let models: Vec<Value> = models
        .iter()
        .map(|m| json!({"text": plain(m, 75), "value": m}))
        .collect();
    let mut model = json!({"type": "static_select", "action_id": "v", "options": models});
    if let Some(m) = models.first() {
        model["initial_option"] = m.clone();
    }
    let mut blocks = vec![
        json!({"type": "input", "block_id": "prompt", "label": plain("Prompt", 2000),
               "element": {"type": "plain_text_input", "action_id": "v", "multiline": true}}),
    ];
    if repos.is_empty() {
        blocks.push(section(
            "_No repos found on your machines. Add repos to the fleet agents' config to start jobs from here._",
        ));
    } else {
        blocks.push(json!({"type": "input", "block_id": "repo", "label": plain("Repo", 2000), "element": repo}));
    }
    blocks.push(json!({"type": "input", "block_id": "model", "label": plain("Model", 2000), "element": model}));
    blocks.push(json!({"type": "input", "block_id": "name", "optional": true, "label": plain("Name", 2000),
        "element": {"type": "plain_text_input", "action_id": "v", "placeholder": plain("Shown in agent view", 150)}}));
    let mut view = json!({
        "type": "modal", "callback_id": "launch_modal", "private_metadata": channel,
        "title": plain("Start a Claude job", 24), "close": plain("Cancel", 24),
        "blocks": blocks,
    });
    if !repos.is_empty() {
        view["submit"] = plain("Start", 24);
    }
    view
}

/// The self-check's problem message.
pub fn health_text(problems: &[String]) -> String {
    format!(
        ":warning: *Claude Jobs needs a look*\n{}",
        problems
            .iter()
            .map(|p| format!("• {p}\n"))
            .collect::<String>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use insta::assert_json_snapshot;
    use pooltime_plugin::ToolStatus;

    fn session(state: &str) -> Session {
        Session {
            session_id: "sess-1".into(),
            job_id: "job1".into(),
            machine: "mini-1".into(),
            name: "Fix login".into(),
            cwd: "/Users/me/git/app".into(),
            project: "acme/app".into(),
            state: state.into(),
            needs: Some("Pick a mock".into()),
            detail: Some("Running tests".into()),
            ..Session::default()
        }
    }

    fn q(question: &str, header: &str, multi: bool, labels: &[&str]) -> Question {
        Question {
            question: question.into(),
            header: Some(header.into()),
            multi_select: multi,
            options: labels
                .iter()
                .map(|l| QuestionOption {
                    label: l.to_string(),
                    description: None,
                    preview: None,
                })
                .collect(),
        }
    }

    fn peek_with(questions: Vec<Question>) -> Peek {
        Peek {
            session_id: "sess-1".into(),
            machine: "mini-1".into(),
            question: Some(OpenQuestion {
                tool_use_id: "tu1".into(),
                at: None,
                questions,
            }),
            transcript: true,
            ..Peek::default()
        }
    }

    fn two_questions() -> Vec<Question> {
        vec![
            q("Pick a fruit", "Fruit", false, &["Apple", "Pear"]),
            q("Pick sizes", "Size", true, &["Small", "Large"]),
        ]
    }

    fn view(links: &Links) -> CardView<'_> {
        CardView {
            links,
            waited_secs: 0,
            profiles: 1,
        }
    }

    #[test]
    fn card_names_the_profile_only_with_several() {
        let work = |id: &str, label: Option<&str>| Session {
            profile: Some(id.into()),
            profile_label: label.map(str::to_owned),
            ..session("blocked")
        };
        let fleet = [
            work("claude-work", Some("Work")),
            work("claude-work", Some("Work")),
            session("blocked"),
        ];
        assert_eq!(profile_count(&fleet), 1);
        let links = Links::default();
        let one = CardView {
            profiles: profile_count(&fleet),
            ..view(&links)
        };
        let (blocks, text) = card(&fleet[0], None, &one);
        assert_eq!(text, "Fix login needs you on mini-1");
        assert!(!serde_json::to_string(&blocks).unwrap().contains("Work"));

        let fleet = [
            work("claude-work", Some("Work")),
            work("claude-personal", None),
            session("blocked"),
        ];
        assert_eq!(profile_count(&fleet), 2);
        let two = CardView {
            profiles: profile_count(&fleet),
            ..view(&links)
        };
        let (blocks, text) = card(&fleet[0], None, &two);
        assert_eq!(text, "Work · Fix login needs you on mini-1");
        let header = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(header.contains("`mini-1` · Work ·"), "{header}");
        // No label: the id. No profile at all (an old agent): nothing.
        let (_, text) = card(&fleet[1], None, &two);
        assert_eq!(text, "claude-personal · Fix login needs you on mini-1");
        let (blocks, text) = card(&fleet[2], None, &two);
        assert_eq!(text, "Fix login needs you on mini-1");
        assert!(!serde_json::to_string(&blocks).unwrap().contains("claude-"));
    }

    #[test]
    fn card_with_one_question_snapshot() {
        let mut p = peek_with(vec![Question {
            options: vec![
                QuestionOption {
                    label: "A".into(),
                    description: Some("the first".into()),
                    preview: None,
                },
                QuestionOption {
                    label: "B (Recommended)".into(),
                    description: None,
                    preview: None,
                },
            ],
            ..q("Which way?", "Approach", false, &[])
        }]);
        p.said = vec!["Two **options**, see #1234.".into()];
        let links = Links::new(Some("acme/app".into()), None, None);
        let (blocks, text) = card(
            &session("blocked"),
            Some(&p),
            &CardView {
                links: &links,
                waited_secs: 4 * 3600,
                profiles: 1,
            },
        );
        assert_eq!(text, "Fix login needs you on mini-1");
        assert_json_snapshot!(blocks);
    }

    #[test]
    fn card_with_two_questions_snapshot() {
        let (blocks, _) = card(
            &session("blocked"),
            Some(&peek_with(two_questions())),
            &view(&Links::default()),
        );
        let all = serde_json::to_string(&blocks).unwrap();
        assert!(all.contains("Answer…") && !all.contains("answer_0"));
        assert_json_snapshot!(blocks);
    }

    #[test]
    fn card_with_needs_and_suggested_reply_snapshot() {
        let p = Peek {
            suggested_reply: Some("yes, ship it".into()),
            ..Peek::default()
        };
        let (blocks, _) = card(&session("blocked"), Some(&p), &view(&Links::default()));
        assert_json_snapshot!(blocks);
    }

    #[test]
    fn card_without_a_peek_falls_back_to_needs() {
        let (blocks, _) = card(&session("blocked"), None, &view(&Links::default()));
        let all = serde_json::to_string(&blocks).unwrap();
        assert!(all.contains("*Pick a mock*") && all.contains("\"dismiss\""));
    }

    #[test]
    fn working_card_is_status_only() {
        let mut p = peek_with(vec![]);
        p.said = vec!["old text".into()];
        let all =
            serde_json::to_string(&card(&session("working"), Some(&p), &view(&Links::default())).0)
                .unwrap();
        assert!(!all.contains("old text"));
        assert!(
            all.contains("_working_") && all.contains("Running tests") && all.contains("Reply…")
        );
        assert!(!all.contains("answer_") && !all.contains("dismiss"));
    }

    #[test]
    fn recommended_option_comes_first_as_primary_and_one_tap_answers_all() {
        let one = vec![q("Q?", "H", false, &["A", "B (Recommended)"])];
        let (blocks, _) = card(
            &session("blocked"),
            Some(&peek_with(one.clone())),
            &view(&Links::default()),
        );
        let first = &blocks.iter().find(|b| b["block_id"] == "answer").unwrap()["elements"][0];
        assert_eq!(first["action_id"], "answer_1");
        assert_eq!(first["style"], "primary");
        assert_eq!(first["value"], r#"{"s":"sess-1","t":"tu1","o":1}"#);
        assert_eq!(recommended_answer(&one).as_deref(), Some("B (Recommended)"));
        let two = vec![
            q("Fruit?", "F", false, &["Apple (Recommended)", "Pear"]),
            q(
                "Sizes?",
                "S",
                true,
                &["S (Recommended)", "M", "L (Recommended)"],
            ),
        ];
        assert_eq!(
            recommended_answer(&two).as_deref(),
            Some("Fruit? = Apple (Recommended); Sizes? = S (Recommended), L (Recommended)")
        );
        let all = serde_json::to_string(
            &card(
                &session("blocked"),
                Some(&peek_with(two)),
                &view(&Links::default()),
            )
            .0,
        )
        .unwrap();
        assert!(all.contains("Go with recommended") && all.contains("\"recommended\""));
        assert_eq!(recommended_answer(&two_questions()), None);
    }

    #[test]
    fn answer_modal_snapshot() {
        let m = answer_modal(
            &session("blocked"),
            peek_with(two_questions()).question.as_ref().unwrap(),
        );
        assert_eq!(
            m.to_string().matches("Or answer in your own words").count(),
            2
        );
        assert_json_snapshot!(m);
    }

    #[test]
    fn compose_answers_mixes_options_and_own_words() {
        let values = json!({
            "q0": {"v": {"type": "radio_buttons", "selected_option": {"value": "1"}}},
            "o0": {"v": {"value": ""}},
            "q1": {"v": {"type": "checkboxes", "selected_options": [{"value": "0"}]}},
            "o1": {"v": {"value": " but tiny "}},
        });
        assert_eq!(
            compose_answers(&two_questions(), &values).unwrap(),
            "Pick a fruit = Pear; Pick sizes = Small, but tiny"
        );
    }

    #[test]
    fn compose_answers_own_words_only_and_missing() {
        let one = vec![q("Q?", "H", false, &["A"])];
        let own = json!({"q0": {"v": {"selected_option": null}}, "o0": {"v": {"value": "neither, do X"}}});
        assert_eq!(compose_answers(&one, &own).unwrap(), "neither, do X");
        let label =
            json!({"q0": {"v": {"selected_option": {"value": "0"}}}, "o0": {"v": {"value": null}}});
        assert_eq!(compose_answers(&one, &label).unwrap(), "A");
        let errs = compose_answers(&two_questions(), &json!({})).unwrap_err();
        assert!(errs.contains_key("q0") && errs.contains_key("q1"));
    }

    #[test]
    fn reply_and_loading_modals_snapshot() {
        assert_json_snapshot!("reply_modal", reply_modal(&session("blocked")));
        assert_json_snapshot!("loading_modal", loading_modal("Answer"));
    }

    #[test]
    fn watch_snapshot() {
        let p = Peek {
            last_text: Some("Running the suite\nthen `deploy`".into()),
            tools: vec![
                ToolCall {
                    name: "Bash".into(),
                    summary: "cargo test".into(),
                    status: ToolStatus::Error,
                },
                ToolCall {
                    name: "Edit".into(),
                    summary: "main.rs".into(),
                    status: ToolStatus::Running,
                },
                ToolCall {
                    name: "Read".into(),
                    summary: String::new(),
                    status: ToolStatus::Ok,
                },
            ],
            ..Peek::default()
        };
        let (blocks, text) = watch(&session("working"), &p, "Live · updated 10:00", true);
        assert_eq!(text, "Watching Fix login");
        assert_json_snapshot!(blocks);
        let (ended, _) = watch(&session("done"), &p, "Watch ended", false);
        assert!(!serde_json::to_string(&ended).unwrap().contains("unwatch"));
    }

    #[test]
    fn home_snapshot() {
        let mut other = session("working");
        other.session_id = "sess-2".into();
        other.machine = "laptop".into();
        other.name = "Refactor".into();
        let mut done = session("done");
        done.session_id = "sess-3".into();
        assert_json_snapshot!(home(&[other, session("blocked"), done], "10:00"));
        let empty = home(&[], "10:00").to_string();
        assert!(empty.contains("No running jobs") && empty.contains("\"launch\""));
    }

    #[test]
    fn launch_modal_snapshot() {
        let repos = vec![
            Repo {
                machine: Some("mini-1".into()),
                name: "app".into(),
                path: "/Users/me/git/app".into(),
                project: Some("acme/app".into()),
            },
            Repo {
                machine: Some("laptop".into()),
                name: "app".into(),
                path: "/Users/me/git/app".into(),
                project: None,
            },
            Repo {
                machine: Some("laptop".into()),
                name: "site".into(),
                path: "/Users/me/git/site".into(),
                project: None,
            },
        ];
        let m = launch_modal(&repos, &["opus".into(), "sonnet".into()], "D0123456789");
        assert_json_snapshot!(m);
        let v = m["blocks"][1]["element"]["initial_option"]["value"]
            .as_str()
            .unwrap();
        assert_eq!(parse_repo_value(v), Some((None, "app".into())));
        let v = m["blocks"][1]["element"]["option_groups"][1]["options"][0]["value"]
            .as_str()
            .unwrap();
        assert_eq!(
            parse_repo_value(v),
            Some((Some("laptop".into()), "app".into()))
        );
    }

    #[test]
    fn launch_modal_on_one_machine_has_no_any_machine_group() {
        let repos = vec![Repo {
            machine: Some("local".into()),
            name: "app".into(),
            ..Repo::default()
        }];
        let m = launch_modal(&repos, &["opus".into()], "D1");
        let groups = m["blocks"][1]["element"]["option_groups"]
            .as_array()
            .unwrap();
        assert_eq!(groups.len(), 1);
        assert!(launch_modal(&[], &["opus".into()], "D1")
            .get("submit")
            .is_none());
    }

    #[test]
    fn long_options_are_shown_in_full_beside_numbered_buttons() {
        let long = "Keep the reminder but cap it at one re-post per wait so idle jobs stop pinging every three hours forever";
        let qs = vec![Question {
            options: vec![
                QuestionOption {
                    label: long.into(),
                    description: Some("Also a long description that would never fit inside Slack's seventy-five character option limit".into()),
                    preview: None,
                },
                QuestionOption {
                    label: "B".into(),
                    description: None,
                    preview: None,
                },
            ],
            ..q("Which way?", "H", false, &[])
        }];
        let all = serde_json::to_string(
            &card(
                &session("blocked"),
                Some(&peek_with(qs)),
                &view(&Links::default()),
            )
            .0,
        )
        .unwrap();
        assert!(all.contains(long) && all.contains("seventy-five character option limit"));
        assert!(
            all.contains("\"text\":\"1. Keep the reminder") && all.contains("\"text\":\"2. B\"")
        );
    }
}
