//! What `backtest.py` asks of pooltime itself, so a backtest uses the code that runs live: the
//! transcript peek, the stall detector, the judge's prompt and flags, and the send rules.
//!
//! One JSON request per line on stdin, one JSON answer per line on stdout.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use pooltime::config::{AssistantCfg, Care, Level};
use pooltime::fleet::agent::grounds as quotes;
use pooltime::fleet::agent::judge::{self, JudgeInput};
use pooltime::fleet::claude::peek;
use pooltime::fleet::proto::{
    FleetSession, JudgeVerdict, PrInfo, SessionInfo, SessionState, StallKind,
};
use pooltime::fleet::server::assistant::rules::Rules;
use pooltime::fleet::server::assistant::store::{AskedOf, AskedOption, AskedQuestion};
use pooltime::fleet::server::assistant::{act, dialogs, grounds, run, stall};
use serde_json::{json, Map, Value};

fn text(r: &Value, key: &str) -> String {
    r[key].as_str().unwrap_or_default().to_owned()
}

/// The session as it stood at the end of the transcript at `path`: its stall, and what the judge
/// is told of it. Claude Code's own state is not in a transcript, so it is inferred: blocked at
/// an open dialog or on a question to the owner, else done, with its open pull requests.
fn look(r: &Value) -> Result<Value> {
    let mut p = peek::parse(&std::fs::read_to_string(text(r, "path"))?, 12);
    p.transcript = true;
    let needs = p
        .question
        .as_ref()
        .and_then(|q| q.questions.first())
        .map(|q| {
            let labels: Vec<&str> = q.options.iter().map(|o| o.label.as_str()).collect();
            format!("answer: {} ({})", q.question, labels.join(" / "))
        });
    let mut s = FleetSession {
        machine: String::new(),
        info: SessionInfo {
            state: if needs.is_some() {
                SessionState::Blocked
            } else {
                SessionState::Done
            },
            needs,
            prs: (r["open_pr"] == true)
                .then(|| PrInfo {
                    state: "open".into(),
                    ..PrInfo::default()
                })
                .into_iter()
                .collect(),
            ..SessionInfo::default()
        },
        placement: None,
        offline_since: None,
    };
    let mut kind = stall::confirm(&s, &p);
    let asks = p
        .said
        .last()
        .is_some_and(|last| !stall::owner_questions(std::slice::from_ref(last)).is_empty());
    if p.question.is_none() && asks && kind != Some(StallKind::Offer) {
        s.info.state = SessionState::Blocked;
        kind = Some(StallKind::Question);
    }
    Ok(json!({
        "stall": kind,
        "state": s.info.state,
        "needs": s.info.needs,
        "said": p.said,
        "asks_in": kind.and_then(|k| Some(stall::asking_message(Some(&s), &p, k)?.0)),
        "question": judge::question_text(&p),
        "dialog": p.question.as_ref().map(|q| &q.questions),
        "own_question": kind.and_then(|k| run::own_question(&s, &p, k)),
    }))
}

/// The profile's rules as the server gives them to the judge; seeded when `dir` has none.
fn rules(dir: &str) -> Result<Rules> {
    Rules::load_or_seed(Path::new(dir), "backtest", true)
}

/// What the judge is told of the case, with no past answers shown (the form a level that sends
/// uses).
fn input(r: &Value) -> Result<JudgeInput> {
    let transcript = PathBuf::from(text(r, "transcript"));
    Ok(JudgeInput {
        name: text(r, "name"),
        project: text(r, "project"),
        state: text(r, "state"),
        needs: r["needs"].as_str().map(str::to_owned),
        stall: serde_json::from_value(r["stall"].clone())?,
        care: Care::Normal,
        rules: rules(&text(r, "rules_dir"))?.for_judge(),
        said: serde_json::from_value(r["said"].clone())?,
        question: r["question"].as_str().map(str::to_owned),
        dialog: serde_json::from_value(r["dialog"].clone()).unwrap_or_default(),
        transcript_path: Some(transcript),
        ..JudgeInput::default()
    })
}

/// The arguments of the `claude -p` run that judges the case.
fn judge_args(r: &Value) -> Result<Value> {
    let input = input(r)?;
    let transcript = input.transcript_path.as_deref().and_then(Path::parent);
    let dirs: Vec<PathBuf> = transcript.map(Path::to_path_buf).into_iter().collect();
    let policy = AssistantCfg::default().policy(None, true);
    let model = r["model"].as_str().or(policy.model_for(Care::Normal));
    let schema = serde_json::to_string(&judge::verdict_schema())?;
    Ok(json!({
        "args": judge::judge_args(&schema, model, &dirs, &judge::judge_prompt(&input)),
    }))
}

/// The judge's raw answer `verdict` as its agent hands it on, and in `shown` the dialog the owner
/// gets of it: held against the session's words, with the picks that may stand.
fn read(r: &Value) -> Result<Value> {
    let input = input(r)?;
    let v = judge::settled(r["verdict"].clone(), &input)?;
    let option = |o: &pooltime_plugin::QuestionOption| AskedOption {
        label: o.label.clone(),
        description: o.description.clone(),
        ..AskedOption::default()
    };
    let question = |q: &pooltime_plugin::Question| AskedQuestion {
        question: q.question.clone(),
        header: q.header.clone(),
        multi_select: q.multi_select,
        options: q.options.iter().map(option).collect(),
        more: 0,
    };
    let message = text(r, "asks_in");
    let asked = AskedOf {
        text: message.clone(),
        dialog: input.dialog.iter().map(question).collect(),
        ..AskedOf::default()
    };
    // As on the server, but for a rule: `decide` says whether that was found.
    let shown = dialogs::made(&dialogs::Of {
        stall: input.stall,
        asked: Some(&asked),
        message: &message,
        judged: Some((&v, &v.brief)),
        tidied: Some(&v.brief),
    });
    Ok(json!({"verdict": v, "shown": shown}))
}

/// The arguments of a run that compares: no tools and no folders, with the prompt and schema given.
fn compare_args(r: &Value) -> Value {
    json!({
        "args": judge::compare_args(&text(r, "schema"), r["model"].as_str(), &text(r, "prompt")),
    })
}

/// What the send rules do with a verdict at each level that sends, at normal care. The quote under
/// it is looked up as it is live: a rule in the rules file, for the case's `project`; the owner's
/// words in its `transcript` (none given: not found). No record of what was delivered comes with a
/// past transcript, so what it shows as typed is taken as typed. `proof` says what was found, and
/// `missing` what the judge says the session still owes the owner.
fn decide(r: &Value) -> Result<Value> {
    let mut v: JudgeVerdict = serde_json::from_value(r["verdict"].clone())?;
    v.stall = run::acting_stall(serde_json::from_value(r["stall"].clone())?, v.stall);
    v.grounds = quotes::check(v.grounds.take(), r["transcript"].as_str().map(Path::new));
    let typed = v.grounds.as_ref().is_some_and(|g| g.found_at.is_some());
    let rules = rules(&text(r, "rules_dir"))?.list();
    let proof = grounds::proof(&v, &rules, &text(r, "project"), typed);
    let v = grounds::earned(&v, proof);
    let mut out = Map::new();
    let found = match proof {
        grounds::Proof::None => "none",
        grounds::Proof::Rule => "rule",
        grounds::Proof::Owner => "said",
    };
    out.insert("proof".to_owned(), json!(found));
    out.insert("missing".to_owned(), json!(v.missing));
    for (name, level) in [("safe", Level::Safe), ("autopilot", Level::Autopilot)] {
        let asked = r["asked"].as_str();
        let (action, _) = act::decide(&v, level, Care::Normal, asked, proof);
        let answer = match action {
            act::Action::Send { .. } => json!({"sent": true}),
            act::Action::Hold { reason } => json!({"sent": false, "held": reason}),
            act::Action::Nothing => json!({"sent": false}),
        };
        out.insert(name.to_owned(), answer);
    }
    Ok(Value::Object(out))
}

fn answer(line: &str) -> Result<Value> {
    let r: Value = serde_json::from_str(line)?;
    match r["op"].as_str() {
        Some("look") => look(&r),
        Some("judge_args") => judge_args(&r),
        Some("read") => read(&r),
        Some("compare_args") => Ok(compare_args(&r)),
        Some("decide") => decide(&r),
        Some("redact") => Ok(json!({"text": peek::redact(&text(&r, "text"))})),
        _ => bail!("unknown op"),
    }
}

fn main() -> Result<()> {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let a = answer(&line?).unwrap_or_else(|e| json!({"error": format!("{e:#}")}));
        writeln!(out, "{a}")?;
        out.flush()?;
    }
    Ok(())
}
