//! The `list_*` tools of [`super::fleet_mcp`]: an assistant's list ([`crate::fleet::list`]) for that
//! assistant. Only its session is shown them, and only calls from it are answered.
//!
//! Which session calls is what the machine's `pooltime agent mcp header` says ([`SESSION_HEADER`]),
//! never the model. A program on that machine can still say what it likes, so nothing here does what is
//! the owner's: no tool takes their yes, makes a message of theirs, or raises what the assistant may do.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use axum::http::HeaderMap;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use super::fleet_mcp::{find_session, text, tool_error};
use crate::fleet::claude::peek::redact;
use crate::fleet::list::levels::{Area, Decide, Level, Moved, Mover, Propose, Said, What};
use crate::fleet::list::listed::{mark, Need};
use crate::fleet::list::news::sessions_on;
use crate::fleet::list::work::{number, Ask, New, Set, Step, SHOWN};
use crate::fleet::list::{
    By, Group, LeftOut, Message, Request, Running, Source, Who, Whole, NO_YES,
};
use crate::fleet::proto::{
    capability, start_of, FleetSession, SessionInfo, Snapshot, SESSION_HEADER,
};
use crate::fleet::runs_on::{self, Hint};
use crate::fleet::server::covers::{self, Wait};
use crate::fleet::server::lists::{at_work, in_turn, Head, ListError};
use crate::fleet::server::FleetState;
use crate::util::now_ms;

/// How long an answer, or what the owner dropped, is told again: a reply can get lost, and a
/// conversation is compacted.
const LATELY: u64 = 3 * 24 * 3600 * 1000;

/// Characters shown of what a message answers.
const MAX_ASKED: usize = 600;

/// The assistant that calls: its list, and its session.
pub(super) struct Assistant {
    pub list: String,
    pub project: String,
    pub session: FleetSession,
    pub running: Running,
    /// It was set up ([`super::setup`]).
    pub set_up: bool,
}

/// The assistant whose session the request comes from; `None` where it is no assistant's.
pub(super) async fn assistant(
    state: &FleetState,
    caller: &str,
    profile: &str,
    headers: &HeaderMap,
) -> Option<Assistant> {
    let lists = state.lists.clone()?;
    let name = headers.get(SESSION_HEADER)?.to_str().ok()?;
    let session = find_session(state, profile, name).ok()?;
    if session.machine != caller || !session.info.is(name) {
        return None;
    }
    let all = tokio::task::spawn_blocking(move || lists.all())
        .await
        .ok()?;
    let its = |(h, a): &(Head, crate::fleet::list::About)| {
        let Some(id) = a.assistant.as_deref() else {
            return false;
        };
        // A move takes the assistant along: by the server's own record, never by what a machine
        // reports of a session.
        let to = state.registry().moved_to(id).map(str::to_owned);
        let place = to.as_deref().or(h.machine.as_deref());
        h.profile == profile && session.info.is(id) && place == Some(caller)
    };
    let (head, about) = all.ok()?.into_iter().find(its)?;
    Some(Assistant {
        list: head.id,
        project: head.project,
        session,
        running: about.running,
        set_up: about.setup.is_some(),
    })
}

/// Said to an assistant with the fleet's instructions.
pub(super) const INSTRUCTIONS: &str = " You are an assistant: the list of what your user asked for is \
    yours through the list_ tools, and it outlives you. list_show says what is there and what to do; \
    call it when you start, when you wake and after a compaction.";

/// The fields of a request that the assistant files.
fn new_schema(words: &str) -> Value {
    json!({
        "title": { "type": "string", "description": "What it is, in 40 characters at most" },
        "words": { "type": "string", "description": words },
        "kind": { "type": "string", "description": "One of the kinds that the stages name, if they do" },
        "part_of": { "type": "string", "description": "The request (R3) it is a part of. A part has no parts" },
        "links": { "type": "array", "items": { "type": "string" }, "description": "Its pull requests and issues" },
    })
}

pub(super) fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
    })
}

pub(super) fn tools() -> Vec<Value> {
    let request = json!({ "type": "string", "description": "The request, such as R12" });
    let mut item = json!({
        "type": "object",
        "properties": new_schema("The user's own words for it, word for word from the message"),
        "required": ["title", "words"],
        "additionalProperties": false,
    });
    item["description"] = json!("One for each thing that can be done by itself");
    let level = |a: Area| {
        let offered = Level::ALL.into_iter().filter(|l| a.does(*l).is_some());
        json!({ "type": "string", "enum": offered.map(Level::id).collect::<Vec<_>>() })
    };
    let mut areas: Value = Area::ALL.iter().map(|a| (a.id(), level(*a))).collect();
    for l in areas.as_object_mut().expect("an object").values_mut() {
        l["enum"].as_array_mut().expect("levels").remove(0);
    }
    let areas = json!({
        "type": "object",
        "description": "Every area it falls under, each with the lowest level that lets you do just this by yourself: {\"merge\": \"some\"} for a fix, \"all\" for the rest. When in doubt it is no fix",
        "properties": areas,
        "additionalProperties": false,
    });
    let mut asks_leave = areas.clone();
    asks_leave["description"] = json!("What a yes lets you do: every area that falls under, each with the lowest level that would let you do it without asking ({\"merge\": \"some\"} for a fix). Goes with `yes`. {} when it asks leave for nothing. Can be left out only with a `stage` that has an area");
    let area = json!({ "type": "string", "enum": Area::ALL.map(Area::id) });
    let mut add = new_schema("What is to be done");
    add["answer"] = json!({ "type": "string", "description": "The question (Q7) whose answer it comes from: then it is the user's" });
    add["own"] = json!({ "type": "string", "description": "Why you file it yourself, where the user didn't ask for it" });
    vec![
        tool(
            "list_show",
            "Your user's list as it is now: messages you have not sorted yet, answers that came, what is open, and what needs you (marked TO DO). The stages stand first: a request goes through them in that order, and `check` names what tells that one passed. With `request`, all that is known of one. Answers and what the user dropped are told again for three days; do each once. An answer it shows you is yours from then on: the user can't change it any more, so act on it at once.",
            json!({
                "request": request,
                "message": { "type": "string", "description": "All of a long message, such as M3" },
                "all": { "type": "boolean", "description": "Also what is closed, and every answer" },
            }),
            &[],
        ),
        tool(
            "list_sort",
            "Say what became of all of a message of the user's, before anything else is done about it: the requests in it with their exact words, and what is none and why. Refused while a part of it is neither. Short ones and answers count too. Not sure whether something is a request? It is one.",
            json!({
                "message": { "type": "string", "description": "The message, such as M3" },
                "requests": { "type": "array", "items": item },
                "left_out": {
                    "type": "array",
                    "description": "The parts that are no request of their own",
                    "items": {
                        "type": "object",
                        "properties": {
                            "quote": { "type": "string", "description": "The user's words, word for word" },
                            "why": { "type": "string", "description": "What it is instead, and what became of it (`about R4: noted there`)" },
                        },
                        "required": ["quote", "why"],
                        "additionalProperties": false,
                    },
                },
                "nothing": { "type": "string", "description": "Nothing in all of it is to be done: why" },
            }),
            &["message"],
        ),
        tool(
            "list_add",
            "File a request that no message has: one that comes out of the user's answer (`answer`), or a finding of your own (`own`). What the user wrote goes through list_sort, so that it stays theirs.",
            add,
            &["title", "words"],
        ),
        tool(
            "list_set",
            "Change a request: how it stands, who is on it, what comes next. Every open request has a session on it, an open question to the user, or a next step with a time; list_show names those that have none. The stage is not set here: it follows from what passed. The user sees a request whose session did nothing for 20 minutes as stuck, unless a question or `next` says what it waits for.",
            json!({
                "request": request,
                "title": { "type": "string" },
                "line": { "type": "string", "description": "How it stands, in one line the user reads. It is shown with the time you said it: say it again when it still holds" },
                "who": { "type": "array", "items": { "type": "string" }, "description": "The sessions on it now, by id or exact name; [] for none. One session, one job: a session that had another is refused, unless this is a part of that" },
                "links": { "type": "array", "items": { "type": "string" }, "description": "All of its pull requests and issues" },
                "kind": { "type": "string" },
                "part_of": { "type": "string", "description": "The request it is a part of; \"\" for none" },
                "live": { "type": "string", "description": "Once it is done, or at a step of the user's: where they find it, in a few words they read (`release 2.4, on your machines`; `the pictures in #12`). The page shows it beside \"fine, close it\". Say it anew once what they said is missing is there" },
                "next": {
                    "type": "object",
                    "description": "What comes next while no session is on it; {} takes it away",
                    "properties": {
                        "for": { "type": "string", "description": "Only what it waits for, to be read after \"waiting for\": `the checks of #12`, `the delivery service's answer`" },
                        "what": { "type": "string", "description": "Only what comes after that, in plain words that the user reads: `then it goes into the release`" },
                        "look": { "type": "string", "description": "When you look at it again: 4h, 3d or 2w from now. You are told then, by day, and again until it moved" },
                        "after": { "type": "array", "items": { "type": "string" }, "description": "What it waits for: a request (R12), the link of a pull request or issue, or `release`. `look` is then the latest (a week without it)" },
                    },
                    "additionalProperties": false,
                },
            }),
            &["request"],
        ),
        tool(
            "list_pass",
            "Say that a request passed a stage. Without `said_in` it is a session's word, for stages that nothing can check. A stage of the user's passes by their press on the page, by their answer to a list_ask about it, and only where they agreed to that by what they wrote in a message (`said_in` and `said`).",
            json!({
                "request": request,
                "stage": { "type": "string", "description": "The stage's name" },
                "proof": { "type": "string", "description": "Who says so and by what: a session's name and what it showed" },
                "said_in": { "type": "string", "description": "The message (M9) in which the user said so" },
                "said": { "type": "string", "description": "Their words there, word for word" },
                "undo": { "type": "boolean", "description": "It did not pass after all" },
            }),
            &["request", "stage"],
        ),
        tool(
            "list_ask",
            "Ask the user something that only they decide. They answer from what they see here and nothing else, so bring all of it: the decision first, in 140 characters at most; pictures for anything that has a look; what they are to run, whole. It can't be changed once it is asked. Their answer comes with list_show. A request that comes to a stage of the user's with more after it stands still, and only your question reaches their phone: ask at once, with `request`, `stage` and `yes`. Never ask whether something may be closed: a request with only their own stage left stands on their page under \"Finished: fine to close?\" by itself, with your `live` (list_set). What a session wants to know in its own dialog stands on the list without you; list_close_dialog closes one whose question is over.",
            json!({
                "text": { "type": "string", "description": "The question" },
                "options": {
                    "type": "array",
                    "description": "Up to 4 answers to choose from. Own words are always possible besides",
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "text": { "type": "string", "description": "What it means, in a line" },
                        },
                        "required": ["label"],
                        "additionalProperties": false,
                    },
                },
                "kind": { "type": "string", "description": "The sort of decision (look, wording, merge, …), the same word each time" },
                "pick": { "type": "integer", "description": "The number of the option you would take. Never for what can't be undone" },
                "why": { "type": "string", "description": "Why, in one line: which answer or rule of theirs it follows" },
                "detail": { "type": "string", "description": "What they need to know besides, in Markdown" },
                "pictures": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": { "type": "string", "description": "The file's full path. The fleet server copies a picture (png, jpg, gif, webp, svg; 8 MB each, 40 MB a question) when you ask, and that file may go after that. Keep any other, and any that the answer names" },
                            "caption": { "type": "string" },
                            "session": { "type": "string", "description": "The id of the session whose machine has it; yours when left out" },
                        },
                        "required": ["path"],
                        "additionalProperties": false,
                    },
                },
                "run": {
                    "type": "object",
                    "description": "A command for them to run, whole: 900 characters and 10 lines at most",
                    "properties": {
                        "text": { "type": "string" },
                        "on": { "type": "string", "description": "The machine it is for" },
                    },
                    "required": ["text", "on"],
                    "additionalProperties": false,
                },
                "for_good": { "type": "boolean", "description": "What it leads to can't be undone" },
                "request": { "type": "string", "description": "The request it is about" },
                "session": { "type": "string", "description": "Pass this with `stands_for` when a session waits for the user and you ask that same thing here, so that they see it once and not a second time from the session: after it ended its turn on a question, or raised a flag, and you put that question to them. Which session it is. Ask while it still waits. Leave both out when your question is about anything else, also about that session: what it waits with would then be hidden though nobody asked it" },
                "stands_for": { "type": "string", "enum": ["text", "flag"], "description": "What of that session this question is: `text`, the question at the end of what it wrote, or `flag`, what it raised with fleet_needs_you. Only that is hidden, until and after the answer; whatever it needs later shows" },
                "stage": { "type": "string", "description": "The stage of the user's that a yes passes" },
                "yes": { "type": "integer", "description": "The number of the option that is the yes" },
                "areas": asks_leave,
                "rule": { "type": "string", "description": "The rule (L2) of theirs that makes you ask" },
            }),
            &["text", "kind"],
        ),
        tool(
            "list_settle",
            "Take back a question, a proposal or an announced decision of yours that is none any more. Never one the user could still want to answer.",
            json!({
                "question": { "type": "string", "description": "The question, such as Q7, the proposal (C2) or the announced decision (D4)" },
                "why": { "type": "string", "description": "Why it is over, in words the user reads" },
            }),
            &["question", "why"],
        ),
        tool(
            "list_leave",
            "Leave an open pull request of the project as it is, on purpose: you aren't told that nobody goes on with it until somebody does something on it. One that a request links needs none of this.",
            json!({
                "pull": { "type": "string", "description": "The pull request: #12, or its link" },
                "why": { "type": "string", "description": "Why, and what it waits for, in a line" },
            }),
            &["pull", "why"],
        ),
        tool(
            "list_close",
            "Close a request that is done: all of its stages passed and its parts closed. Handing it to somebody isn't closing it. One with only the user's own stage left they close themselves. Compare what was done with the user's words and their later answers, and say in `different` what came out other than that. With `drop`, close one of your own findings that nobody needs.",
            json!({
                "request": request,
                "note": { "type": "string", "description": "What was done, what was decided and why" },
                "different": { "type": "string", "description": "What came out other than the user said, or \"nothing\". Left out, you are told what they said" },
                "drop": { "type": "boolean", "description": "It won't be done (only what you filed yourself)" },
            }),
            &["request", "note"],
        ),
        tool(
            "list_decide",
            &decide_text(),
            json!({
                "what": { "type": "string", "description": "What you do, in 80 characters the user reads: `Merged #251, a newer date library`" },
                "why": { "type": "string", "description": "Why it is yours to decide, in a line: `only fixes`" },
                "areas": areas,
                "rule": { "type": "string", "description": "The rule (L2) you go by, if one does. A rule never lifts a level" },
                "request": request,
                "stage": { "type": "string", "description": "The stage of the user's that it passes" },
                "undo": { "type": "string", "description": "How it is taken back, in a line. Left out only for cleaning up, for money, and for what can't be: that falls under `irreversible` too" },
                "cost": { "type": "string", "description": "For `money`: the whole amount and currency, such as 12 €" },
                "go": { "type": "string", "description": "Alone: the announced decision (D4) whose time has come. Do it once this says so" },
            }),
            &[],
        ),
        tool(
            "list_propose",
            "Propose to your user a change of how you work: a higher level for an area, a rule, the stages, or the script that tells whether one is done. Give one of the four. Nothing of it holds before their yes, which they give on the page of the list and nowhere else; list_show tells you. Propose a level or rule only where their answers clearly show that they want it (their last three about just that were a plain yes to your pick), or a rule they asked for in their own words. Never for spending money. At most two a day. Another script for the same stage takes the place of one that still waits. After a no for good you may propose a script for that stage, or those stages, only once they ask for it.",
            json!({
                "level": {
                    "type": "object",
                    "properties": { "area": area, "to": { "type": "string", "enum": ["some", "all"], "description": "The highest that all of their answers bear out" } },
                    "required": ["area", "to"],
                    "additionalProperties": false,
                },
                "rule": {
                    "type": "object",
                    "properties": {
                        "area": area,
                        "text": { "type": "string", "description": "The rule, in one sentence: `a newer version of a library is a fix`" },
                        "today": { "type": "string", "description": "What you do without it: `It merges fixes. A newer library it asks you about.`" },
                    },
                    "required": ["area", "text", "today"],
                    "additionalProperties": false,
                },
                "stages": {
                    "type": "array",
                    "description": "All stages in their order, in place of those there are",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "group": { "type": "string", "enum": ["waiting", "moving", "yours", "done"], "description": "`yours`: the user's to pass" },
                            "words": { "type": "boolean", "description": "For `yours`: what they write in a message can pass it" },
                            "area": { "type": "string", "enum": Area::ALL.map(Area::id), "description": "For `yours`: the area whose level can let you pass it. Without one only they do" },
                            "kinds": { "type": "array", "items": { "type": "string" }, "description": "The kinds of request it is for; all when left out" },
                            "check": { "type": "string", "description": "For `moving` and `done`: what alone passes it, instead of your word. By what the request links: `pr-merged`, `pr-checks` (all green), `issue-closed`, `in-release` (merged and in the newest release). Or the stage's own name, to keep the script they approved for it" },
                        },
                        "required": ["name", "group"],
                        "additionalProperties": false,
                    },
                },
                "check": {
                    "type": "object",
                    "properties": {
                        "step": { "type": "string", "description": "The stage that is done when it says so, `moving` or `done`. It has to be there already" },
                        "does": { "type": "string", "description": "What it does, in a line for somebody who can't read scripts: `Looks whether the news page has the links of the request.`" },
                        "script": { "type": "string", "description": "All of it, first line #!/bin/sh, #!/bin/bash or #!/usr/bin/env python3. Only just this is ever run: about every ten minutes, in the project's checkout on some machine, for a minute at most. Its arguments are the request's links (also on stdin: {\"request\": \"R3\", \"links\": []}). It prints one line: `passed: why`, `not yet: why` or `unknown: why`. It should only look, and start no file of the checkout: sessions change those" },
                    },
                    "required": ["step", "does", "script"],
                    "additionalProperties": false,
                },
                "why": { "type": "string", "description": "Why, in a line that they read: for a script, what goes wrong today without it" },
                "wrote": { "type": "string", "description": "The session that wrote it, by id or exact name, if you didn't" },
                "examples": {
                    "type": "array",
                    "description": "One to three of their answers. One that wasn't a plain yes has to be among them, if there is any",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": { "type": "string", "description": "The question, such as Q7" },
                            "would": { "type": "string", "description": "What you would have done instead of asking: `would be out at once`, `would still ask you`" },
                        },
                        "required": ["question", "would"],
                        "additionalProperties": false,
                    },
                },
                "answers": { "type": "array", "items": { "type": "string" }, "description": "For a rule: every question whose answer shows it" },
                "said_in": { "type": "string", "description": "For what they asked for: the message (M9)" },
                "said": { "type": "string", "description": "Their words there, word for word" },
            }),
            &["why"],
        ),
        tool(
            "list_lower",
            "Lower the level of an area, so that you ask your user more. It needs nobody's yes. It happens by itself when they take a decision back, or choose against your pick in something you could have decided.",
            json!({
                "area": area,
                "to": { "type": "string", "enum": ["ask", "some"] },
                "why": { "type": "string", "description": "Why, in a line that they read" },
            }),
            &["area", "to", "why"],
        ),
    ]
}

/// What `list_decide` is for, with what each level means.
fn decide_text() -> String {
    let mut out = "Decide something for your user without asking them. Call it before you do it, and do it \
        only when this says so: it is refused where their level for an area doesn't reach that far, and \
        when they were asked about it or said no. They see each decision and can take it back. When \
        several areas apply, name them all: the strictest counts. A fix repairs what is broken and adds \
        or changes nothing else. list_show has the level of each area and their rules. What each level lets \
        you do, as your user reads it:"
        .to_owned();
    for a in Area::ALL {
        let _ = write!(out, "\n{} ({}):", a.id(), a.name());
        for l in Level::ALL {
            if let Some(does) = a.does(l) {
                let _ = write!(out, " {}: {does}", l.id());
            }
        }
    }
    out
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lower {
    area: String,
    to: String,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Show {
    #[serde(default)]
    request: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sort {
    message: String,
    #[serde(default)]
    requests: Vec<New>,
    #[serde(default)]
    left_out: Vec<Quote>,
    #[serde(default)]
    nothing: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Quote {
    quote: String,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pass {
    request: String,
    stage: String,
    #[serde(default)]
    proof: String,
    #[serde(default)]
    said_in: Option<String>,
    #[serde(default)]
    said: Option<String>,
    #[serde(default)]
    undo: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settle {
    question: String,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Leave {
    pull: String,
    why: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Close {
    request: String,
    note: String,
    #[serde(default)]
    different: Option<String>,
    #[serde(default)]
    drop: bool,
}

/// `args` as `T`; what doesn't read is named, never what it says.
pub(super) fn read<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| {
        let why = e.to_string();
        // serde repeats the value it couldn't read.
        let known = ["unknown field", "missing field"];
        match known.iter().any(|k| why.starts_with(k)) {
            true => why,
            false => "an argument is not of the kind this tool takes".into(),
        }
    })
}

/// Every text in `v`, with credentials masked as the owner's own are.
pub(super) fn mask(v: &mut Value) {
    match v {
        Value::String(s) => *s = redact(s),
        Value::Array(a) => a.iter_mut().for_each(mask),
        Value::Object(o) => o.values_mut().for_each(mask),
        _ => {}
    }
}

/// Takes `key` out of `args`.
fn take(args: &mut Value, key: &str) -> Option<Value> {
    args.as_object_mut()?.shift_remove(key)
}

/// What one of the tools does with the list, and what it answers.
type Work = Box<dyn FnOnce(&mut Whole) -> Result<String, String> + Send>;

/// The session `name`, and what it waits for now: its `text` or its `flag`. Why not says what it waits with
/// instead, so only an assistant that may ask for it ([`Whole::asks_for`]) is told.
fn need_of(
    state: &FleetState,
    profile: &str,
    name: &str,
    which: &str,
) -> Result<(SessionInfo, Result<Need, String>), String> {
    let s = find_session(state, profile, name)
        .map_err(String::from)?
        .info;
    let mut need = Need {
        session: s.session_id.clone(),
        ..Need::default()
    };
    match which {
        "text" => {
            need.text = match covers::wait(&s) {
                Some(Wait::Text(line)) if covers::read_in_text(&s) => Some(mark(&line)),
                _ => None,
            }
        }
        "flag" => {
            let flag = state.registry().needs_you(&s.session_id).cloned();
            need.flag = flag.map(|f| f.since);
        }
        _ => return Err("`stands_for` is text or flag".into()),
    }
    if need.text.is_some() || need.flag.is_some() {
        return Ok((s, Ok(need)));
    }
    let flag = state.registry().needs_you(&s.session_id).cloned();
    let quoted = |what: &str| Value::from(start_of(&redact(what))).to_string();
    let waits = covers::wait(&s).map(|w| match w {
        Wait::Text(line) => format!("with the question {} (text)", quoted(&line)),
        Wait::Dialog(_) => "at a question dialog, which shows by itself".into(),
        Wait::Prompt => "at a permission prompt, which shows by itself".into(),
    });
    let flag = flag.map(|f| format!("with the flag {} (flag)", quoted(&f.what)));
    let now: Vec<String> = waits.into_iter().chain(flag).collect();
    let now = match now.is_empty() {
        true => "It waits for nothing".to_owned(),
        false => format!("It waits {}", now.join(", and ")),
    };
    let why = format!(
        "{} doesn't wait with a {which} now. {now}. If your question isn't that, ask without `session` and \
         `stands_for`",
        s.name
    );
    Ok((s, Err(why)))
}

/// The sessions named in `who`, by the ids they keep.
fn sessions(state: &FleetState, profile: &str, who: Value) -> Result<Vec<Who>, String> {
    let names: Vec<String> = read(who)?;
    let one = |name: String| {
        let s = find_session(state, profile, &name).map_err(String::from)?;
        Ok(Who {
            id: s.info.session_id,
            name: s.info.name,
            more: Default::default(),
        })
    };
    names.into_iter().map(one).collect()
}

/// `name` of `mine`, the assistant's own session among them: it hands work out, it does none.
fn not_itself(mine: &FleetSession, who: &[Who]) -> Result<(), String> {
    match who.iter().any(|w| mine.info.is(&w.id)) {
        true => {
            Err("that is you: hand it to a session (fleet_start), you do none of the work".into())
        }
        false => Ok(()),
    }
}

/// How the list looks now; `there` are the ids of the sessions that are listed and have not ended.
struct Look {
    now: u64,
    there: HashSet<String>,
    /// The list's own.
    project: String,
    /// What the sessions run on, by their ids. Only for a look at the whole list.
    on: HashMap<String, RunsOn>,
}

/// What a session runs on.
struct RunsOn {
    words: String,
    /// Its user picked that themselves.
    picked: bool,
    /// What the assistant could do about it, where it is the assistant's to change.
    hint: Option<Hint>,
}

/// So many sessions at most have a hint in one look: those where it saves most.
const HINTS: usize = 3;

/// What the sessions of `profile` in `snap` run on.
fn what_runs(
    state: &FleetState,
    snap: &Snapshot,
    (profile, project): (&str, &str),
    now: u64,
) -> HashMap<String, RunsOn> {
    let all = snap.sessions.iter().chain(&snap.offline_sessions);
    let its = all.filter(|s| s.info.profile.as_deref() == Some(profile));
    let one = |s: &FleetSession| {
        let i = &s.info;
        let m = i.model_info.as_ref()?;
        let hint = || {
            let can = {
                let reg = state.registry();
                let has = |what| reg.has_capability(&s.machine, what);
                let needs = [capability::TUNE, capability::PICKS, capability::OWNER_WORDS];
                reg.automated(&i.session_id).is_some() && needs.into_iter().all(has)
            };
            // Of another project it isn't known whether its user typed in it.
            let heard = !project.is_empty() && i.project == project;
            // In the middle of a turn, or its user is to say how it goes on.
            let dialog = i.dialogs || !i.prompt_hooks.is_empty() || i.dialog.is_some();
            let asks = covers::asks(i) || (dialog && !i.dialog_ended);
            let here = s.offline_since.is_none() && i.moving.is_none();
            if !can || !heard || asks || !here || state.is_owned(&i.session_id) {
                return None;
            }
            runs_on::hint(i, in_turn(state, &s.machine, i), now)
        };
        let on = RunsOn {
            words: runs_on::words(m),
            picked: runs_on::is_picked(m),
            hint: hint(),
        };
        Some((i.session_id.clone(), on))
    };
    its.filter_map(one).collect()
}

/// The sessions that have their hint shown, each with the request it is shown at: of those on open requests
/// the ones where it saves most, and none that its user typed in.
fn hinted(l: &Whole, look: &Look) -> HashMap<String, u64> {
    if matches!(l.about.running, Running::Paused | Running::Off) {
        return HashMap::new();
    }
    let typed_in = |id: &str| {
        // Not by picking an answer to what it asked.
        let typed = |m: &&Message| matches!(m.source, Source::Typed | Source::Relayed) && !m.picked;
        let mut typed = l.messages.values().filter(typed);
        typed.any(|m| m.session.as_deref() == Some(id))
    };
    let saves = |id: &str| Some(look.on.get(id)?.hint.as_ref()?.saves);
    let all = sessions_on(l).into_iter();
    let mut all: Vec<_> = all
        .filter(|(id, ..)| !typed_in(id))
        .filter_map(|(id, _, of)| Some((saves(&id)?, id, *of.first()?)))
        .collect();
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.truncate(HINTS);
    all.into_iter().map(|(_, id, n)| (id, n)).collect()
}

/// `Fix login (opus-5-6, medium, 279k tokens; your user's pick: leave it)`.
fn on_it(w: &Who, n: u64, look: &Look, hinted: &HashMap<String, u64>) -> String {
    let Some(on) = look.on.get(&w.id) else {
        return w.name.clone();
    };
    let hint = on.hint.as_ref().filter(|_| hinted.get(&w.id) == Some(&n));
    let about = [
        (!on.words.is_empty()).then_some(on.words.as_str()),
        on.picked.then_some("your user's pick: leave it"),
        hint.map(|h| h.words),
    ];
    let about: Vec<_> = about.into_iter().flatten().collect();
    match about.is_empty() {
        true => w.name.clone(),
        false => format!("{} ({})", w.name, about.join("; ")),
    }
}

fn work(
    state: &FleetState,
    profile: &str,
    me: &FleetSession,
    name: &str,
    mut args: Value,
    look: Look,
) -> Result<(&'static str, Work), String> {
    let now = look.now;
    Ok(match name {
        "list_show" => {
            let a: Show = read(args)?;
            let show = move |l: &mut Whole| {
                if let Some(r) = a.request {
                    let n = number('R', &r)?;
                    return one(&l.as_told(), n).ok_or_else(|| format!("there is no R{n}"));
                }
                if let Some(m) = a.message {
                    let n = number('M', &m)?;
                    let m = l.messages.get_mut(&n);
                    let m = m.ok_or_else(|| format!("there is no M{n}"))?;
                    m.read_at.get_or_insert(now);
                    return Ok(format!("M{n}, {}:\n{}", origin(m), m.text));
                }
                // While it rests, its user's answers stay to be told once it goes on.
                if let Running::Paused | Running::Off = l.about.running {
                    let first =
                        "Your user paused you or turned you off: change nothing and start nothing.";
                    return Ok(format!("{first}\n{}", overview(&l.as_told(), a.all, &look)));
                }
                l.tell(now);
                Ok(overview(&l.as_told(), a.all, &look))
            };
            ("got the answers", Box::new(show))
        }
        "list_sort" => {
            let a: Sort = read(args)?;
            let out = a.left_out.into_iter().map(|q| LeftOut {
                quote: q.quote,
                why: q.why,
                more: Default::default(),
            });
            let out: Vec<_> = out.collect();
            let sort = move |l: &mut Whole| {
                let made = l.sort(&a.message, a.requests, out, a.nothing.as_deref(), now)?;
                let made: Vec<_> = made.iter().map(|n| line(l, *n, &look)).collect();
                Ok(match made.is_empty() {
                    true => "Sorted: nothing to do in it.".into(),
                    false => format!("Sorted.\n{}", made.join("\n")),
                })
            };
            ("sorted", Box::new(sort))
        }
        "list_add" => {
            let words = |v: Option<Value>| v.map(read::<String>).transpose();
            let answer = words(take(&mut args, "answer"))?;
            let own = words(take(&mut args, "own"))?;
            let new: New = read(args)?;
            let add = move |l: &mut Whole| {
                let n = l.add(new, answer.as_deref(), own.as_deref(), now)?;
                Ok(line(l, n, &look))
            };
            ("added", Box::new(add))
        }
        "list_set" => {
            let request: String = read(take(&mut args, "request").unwrap_or_default())?;
            let who = take(&mut args, "who");
            let who = who.map(|w| sessions(state, profile, w)).transpose()?;
            not_itself(me, who.as_deref().unwrap_or_default())?;
            // `{}` takes the next step away.
            let none = args.get("next").is_some_and(|n| *n == json!({}));
            let mut set: Set = read(args)?;
            if none {
                set.next = Some(Step::default());
            }
            let change = move |l: &mut Whole| {
                let n = l.set(&request, set, who, now)?;
                Ok(line(l, n, &look))
            };
            ("changed", Box::new(change))
        }
        "list_pass" => {
            let a: Pass = read(args)?;
            let pass = move |l: &mut Whole| {
                let n = match (a.undo, a.said_in, a.said) {
                    (true, None, None) => l.unpass(&a.request, &a.stage)?,
                    (false, Some(m), Some(said)) => {
                        l.pass_by_words(&a.request, &a.stage, &m, &said, now)?
                    }
                    (false, None, None) => l.pass(&a.request, &a.stage, &a.proof, now)?,
                    _ => return Err("`said_in` and `said` go together, and not with `undo`".into()),
                };
                Ok(line(l, n, &look))
            };
            ("passed", Box::new(pass))
        }
        "list_ask" => {
            let named = |v: Option<Value>| match v {
                Some(v) => read::<String>(v).map(|s| Some(s).filter(|s| !s.trim().is_empty())),
                None => Ok(None),
            };
            let of = named(take(&mut args, "session"))?;
            let which = named(take(&mut args, "stands_for"))?;
            let of = match (of, which) {
                (Some(of), Some(which)) => Some(need_of(state, profile, &of, &which)?),
                (None, None) => None,
                _ => return Err("`session` and `stands_for` go together".into()),
            };
            let of_profile = profile.to_owned();
            let mut ask: Ask = read(args)?;
            for p in &mut ask.pictures {
                p.session.get_or_insert_with(|| me.info.session_id.clone());
            }
            let ask = move |l: &mut Whole| {
                if let Some((s, need)) = of {
                    if !l.asks_for(&of_profile, &look.project, &s) {
                        return Err(format!("{} is no session of yours: ask without it", s.name));
                    }
                    ask.need = Some(need?);
                }
                let about = ask.request.as_deref().and_then(|r| number('R', r).ok());
                let step = about
                    .and_then(|r| l.step_in_the_middle(r))
                    .map(str::to_owned);
                let n = l.ask(ask, now)?;
                let mut said = format!("Q{n} is on their list. Say nothing of it in the chat.");
                if let Some(s) = step.filter(|_| l.questions[&n].stage.is_none()) {
                    let _ = write!(
                        said,
                        " The answer doesn't pass {s:?}. If it is to, take Q{n} back (list_settle) and \
                         ask with `stage` and `yes`: they are asked once."
                    );
                }
                Ok(said)
            };
            ("asked", Box::new(ask))
        }
        "list_settle" => {
            let a: Settle = read(args)?;
            let settle = move |l: &mut Whole| {
                if a.question.trim().starts_with(['C', 'c']) {
                    let n = l.settle_change(&a.question, &a.why, now)?;
                    return Ok(format!("C{n} is off their list."));
                }
                if a.question.trim().starts_with(['D', 'd']) {
                    let n = l.call_off(&a.question, &a.why, now)?;
                    return Ok(format!("D{n} is off. Don't do it."));
                }
                let n = l.settle(&a.question, &a.why, now)?;
                Ok(format!("Q{n} is off their list."))
            };
            ("settled", Box::new(settle))
        }
        "list_leave" => {
            let a: Leave = read(args)?;
            let leave = move |l: &mut Whole| {
                let name = l.leave(&look.project, &a.pull, &a.why, now)?;
                Ok(format!(
                    "{name} is left as it is, until somebody does something on it."
                ))
            };
            ("left a pull request", Box::new(leave))
        }
        "list_close" => {
            let a: Close = read(args)?;
            let close = move |l: &mut Whole| {
                let n = match a.drop {
                    true => l.drop_request(&a.request, &a.note, false, now)?,
                    false => l.close(&a.request, &a.note, a.different.as_deref(), now)?,
                };
                Ok(format!("R{n} is closed."))
            };
            (if a.drop { "dropped" } else { "closed" }, Box::new(close))
        }
        "list_decide" => match take(&mut args, "go") {
            Some(go) => {
                let go: String = read(go)?;
                if args.as_object().is_some_and(|a| !a.is_empty()) {
                    return Err("`go` stands alone: what you announced is what you do".into());
                }
                let go = move |l: &mut Whole| {
                    let n = l.go(&go, now)?;
                    Ok(format!(
                        "Nobody said no. Do D{n} now: {}",
                        l.decisions[&n].what
                    ))
                };
                ("went ahead", Box::new(go))
            }
            None => {
                let d: Decide = read(args)?;
                let decide = move |l: &mut Whole| {
                    let n = l.decide(d, now)?;
                    Ok(match l.decisions[&n].waits(now) {
                        true => format!(
                            "D{n} is announced. DON'T DO IT YET: your user has a day to say no. Once \
                             list_show says that its time has come, call list_decide with `go`."
                        ),
                        false => format!("D{n} is yours to decide: do it now."),
                    })
                };
                ("decided", Box::new(decide))
            }
        },
        "list_propose" => {
            let wrote = take(&mut args, "wrote");
            let wrote = wrote.map(|w| sessions(state, profile, json!([w])));
            let wrote = wrote.transpose()?.and_then(|mut all| all.pop());
            let wrote = wrote.filter(|w| !me.info.is(&w.id));
            let p: Propose = read(args)?;
            let propose = move |l: &mut Whole| {
                let n = l.propose(p, now)?;
                l.changes.get_mut(&n).expect("it was just made").by = wrote;
                Ok(format!(
                    "C{n} is on their list. Until their yes nothing changes. Say nothing of it in the chat."
                ))
            };
            ("proposed", Box::new(propose))
        }
        "list_lower" => {
            let a: Lower = read(args)?;
            let lower = move |l: &mut Whole| {
                let area = l.lower(&a.area, &a.to, &a.why, now)?;
                Ok(format!("{} is at {} now.", area.id(), l.level(area).id()))
            };
            ("lowered a level", Box::new(lower))
        }
        other => return Err(format!("there is no tool {other}")),
    })
}

/// The assistant of `list` called one of the fleet's tools, whichever it is and whatever comes of it: it
/// is at work, and its owner isn't told any more that it doesn't react.
pub(super) async fn acted(state: &FleetState, list: &str) {
    let Some(lists) = state.lists.clone() else {
        return;
    };
    let id = list.to_owned();
    if let Ok(Err(e)) = tokio::task::spawn_blocking(move || lists.acted(&id, now_ms())).await {
        tracing::warn!(error = ?crate::fleet::server::lists::kind_of(&e), "that an assistant is at work was not noted");
    }
}

/// Answer a call of the tool `name`, for `who` calls it: `None` is no assistant.
pub(super) async fn call(
    state: &super::Shared,
    who: Option<Assistant>,
    caller: &str,
    profile: &str,
    name: &str,
    mut args: Value,
) -> Value {
    let Some(Assistant {
        list,
        project,
        session,
        ..
    }) = who
    else {
        return tool_error(
            "the list_ tools are only for the session that is a project's assistant, and this one \
             isn't, as far as the fleet server knows. Nothing was done.",
        );
    };
    mask(&mut args);
    let here = state.snapshot();
    let now = now_ms();
    let shows = name == "list_show";
    // All of it, not one thing on it.
    let all = shows && args.get("request").is_none() && args.get("message").is_none();
    let on = match all {
        true => what_runs(state, &here, (profile, &project), now),
        false => HashMap::new(),
    };
    let look = Look {
        now,
        there: at_work(&here, now),
        project,
        on,
    };
    let asks = name == "list_ask";
    let (deed, work) = match work(state, profile, &session, name, args, look) {
        Ok(w) => w,
        Err(e) => return tool_error(e),
    };
    let lists = state.lists.clone().expect("it has an assistant");
    let machine = caller.to_owned();
    let its = list.clone();
    let done = tokio::task::spawn_blocking(move || {
        let done = lists.change(&list, ("assistant", deed), now_ms(), |head, l| {
            let stopped = match l.about.running {
                Running::Off => Some("turned this assistant off"),
                Running::Paused => Some("paused this assistant"),
                Running::SettingUp | Running::On => None,
            };
            if let Some(why) = stopped.filter(|_| !shows) {
                return Err(ListError::Bad(format!(
                    "your user {why}: nothing was changed"
                )));
            }
            head.machine = Some(machine);
            let rests = matches!(l.about.running, Running::Off | Running::Paused);
            let said = work(l).map_err(ListError::Bad)?;
            // The one it just asked.
            let asked = l.questions.last_key_value().filter(|_| asks);
            let asked = asked.map(|(n, q)| (*n, q.pictures.clone()));
            Ok((said, asked, all && !rests))
        })?;
        let ((said, asked, looked), _) = done;
        if looked {
            // What it was given counts as handed over by now, so it gets that all the same.
            if let Err(e) = lists.shown(&list, now) {
                tracing::warn!(error = ?crate::fleet::server::lists::kind_of(&e), "a look at a list was not noted");
            }
        }
        Ok::<_, ListError>((said, asked))
    })
    .await;
    match done {
        Ok(Ok((said, None))) => text(said, false),
        Ok(Ok((said, Some((n, pictures))))) => text(
            said + &super::pictures::copy(state, &its, n, pictures).await,
            false,
        ),
        Ok(Err(e)) => tool_error(super::ApiError::from(e).message()),
        Err(_) => tool_error("the list can't be read or written on the fleet server"),
    }
}

/// `5m`, `3h` or `2d`: how long ago `at` was.
pub(super) fn ago(now: u64, at: u64) -> String {
    let minutes = now.saturating_sub(at) / 60_000;
    match minutes {
        0..60 => format!("{minutes}m"),
        60..2880 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

/// Request `n` in one line.
fn line(l: &Whole, n: u64, look: &Look) -> String {
    line_with(l, n, look, &HashMap::new())
}

fn line_with(l: &Whole, n: u64, look: &Look, hinted: &HashMap<String, u64>) -> String {
    let r = &l.requests[&n];
    let mut out = format!("R{n} {}", r.title);
    if let Some(p) = r.parent {
        let _ = write!(out, " (part of R{p})");
    }
    if r.own.is_some() {
        out.push_str(" (your own)");
    }
    let stage = l.stage(n).map(|s| s.name.as_str());
    let state = match (r.closed_at, r.dropped, stage) {
        (Some(_), true, _) => "dropped",
        (Some(_), ..) => "done",
        (_, _, Some(s)) => s,
        _ => "open",
    };
    let _ = write!(out, " · {state}");
    if let (false, Some(at)) = (r.line.is_empty(), r.line_at) {
        let _ = write!(out, " · {} (said {} ago)", r.line, ago(look.now, at));
    }
    if let Some(w) = stage.and_then(|s| r.waiting.get(s)) {
        let _ = write!(out, " · its check, {} ago: {}", ago(look.now, w.at), w.why);
    }
    let who: Vec<_> = (r.who.iter().map(|w| on_it(w, n, look, hinted))).collect();
    if !who.is_empty() {
        let _ = write!(out, " · {}", who.join(", "));
    }
    if let Some(next) = &r.next {
        let hours = next.look.saturating_sub(look.now) / 3_600_000;
        if let Some(w) = &next.waits_for {
            let _ = write!(out, " · waits for {w}");
        }
        let _ = write!(out, " · next: {} (in {hours}h at the latest", next.what);
        if !next.after.is_empty() {
            let _ = write!(out, ", after {}", next.after.join(", "));
        }
        out.push(')');
    }
    if let Some(p) = l.press(n).filter(|p| p.closes) {
        out.push_str(" · FINISHED: their page asks them to close it, so don't");
        if p.live().1.is_none() {
            out.push_str(" · TO DO: say where they find it (list_set, `live`)");
        }
    }
    if let Some(m) = r.missing.as_ref().filter(|_| r.closed_at.is_none()) {
        let ago = ago(look.now, m.at);
        let _ = write!(
            out,
            " · the user said {ago} ago what is missing (M{})",
            m.message
        );
    }
    match (
        l.due(n, look.now, |id| look.there.contains(id)),
        l.step_to_ask(n, look.now),
    ) {
        (Some(due), _) => {
            let _ = write!(out, " · TO DO: {due}");
        }
        // Its next step or its parts go their way, and this stands still beside them.
        (None, Some(stage)) => {
            let _ = write!(out, " · {stage:?} is the user's, and no question asks them");
        }
        (None, None) => {}
    }
    out
}

/// Where the message `m` comes from, for the assistant to judge by.
fn origin(m: &Message) -> String {
    let place = m.session_name.as_deref().unwrap_or("a session");
    let mut out = match m.source {
        Source::Pressed if m.session.is_some() => {
            format!("the user's answer to {place:?}, which has it already")
        }
        Source::Pressed => "from the user".into(),
        Source::Typed => format!("typed in {place:?}, which has it already"),
        Source::Relayed => format!("passed on by {place:?} as the user's: no yes of theirs"),
        Source::Start => {
            format!("the start of {place:?}, maybe another session's words: list only what the user wants")
        }
        Source::Imported => {
            let known = m.more.get("before").and_then(|b| b["known"].as_str());
            let known = known.map(|k| format!(" ({k})")).unwrap_or_default();
            format!("from the list before this one{known}: no yes of theirs")
        }
    };
    if let Some(asked) = &m.asked {
        let short: String = asked.chars().take(MAX_ASKED).collect();
        let _ = write!(out, ", in answer to {short:?}");
    }
    if m.picked {
        out.push_str(" (picked from what the session offered)");
    }
    if m.pictures > 0 {
        let _ = write!(
            out,
            ", with {} picture(s) that only that session has",
            m.pictures
        );
    }
    out
}

/// The stages in their order, with what passes each.
fn stages(l: &Whole) -> Option<String> {
    let one = |s: &crate::fleet::list::Stage| {
        let mut about = Vec::new();
        match s.group {
            Group::Yours if s.words => about.push("the user's, also by what they write".into()),
            Group::Yours => about.push("the user's".into()),
            Group::Waiting => about.push("until somebody is on it".into()),
            Group::Moving | Group::Done => {}
        }
        about.extend(s.area.map(|a| format!("area {}", a.id())));
        about.extend(s.check.as_ref().map(|c| format!("check {c}")));
        if !s.kinds.is_empty() {
            about.push(format!("only {}", s.kinds.join(", ")));
        }
        match about.is_empty() {
            true => s.name.clone(),
            false => format!("{} ({})", s.name, about.join("; ")),
        }
    };
    let all: Vec<_> = l.about.stages.iter().map(one).collect();
    (!all.is_empty()).then(|| format!("Stages: {}", all.join(" → ")))
}

/// What the owner said is fine, and who is still on it where that closed it.
fn fine(n: u64, r: &Request, at: u64, look: &Look) -> String {
    let when = ago(look.now, at);
    let Some(_) = r.closed_at else {
        return format!(
            "R{n} {}: the user said {when} ago that it is fine. It goes on",
            r.title
        );
    };
    let mut out = format!("R{n} {} CLOSED by the user {when} ago: it is fine", r.title);
    let on = r.who.iter().filter(|w| look.there.contains(&w.id));
    let on: Vec<_> = on.map(|w| w.name.as_str()).collect();
    if !on.is_empty() {
        let _ = write!(
            out,
            " · TO DO: {} still on it: have them clean up and end",
            on.join(", ")
        );
    }
    out
}

/// What the owner dropped, and who still works on it.
fn dropped(n: u64, r: &Request, look: &Look) -> String {
    let when = ago(look.now, r.closed_at.unwrap_or(look.now));
    let why = r.note.as_deref().unwrap_or_default();
    let mut out = format!("R{n} {} DROPPED by the user {when} ago: {why}", r.title);
    let on = r.who.iter().filter(|w| look.there.contains(&w.id));
    let on: Vec<_> = on.map(|w| w.name.as_str()).collect();
    if !on.is_empty() {
        let _ = write!(
            out,
            " · TO DO: {} still on it: tell them to stop",
            on.join(", ")
        );
    }
    out
}

fn overview(l: &Whole, all: bool, look: &Look) -> String {
    let mut out = Vec::new();
    let lately = |at: Option<u64>| at.is_some_and(|at| look.now.saturating_sub(at) < LATELY);
    for (n, m) in l.messages.iter().filter(|(_, m)| m.sorted_at.is_none()) {
        let to =
            m.to.map(|q| format!(", the answer to Q{q}"))
                .or_else(|| {
                    m.change
                        .map(|c| format!(", the answer to your proposal C{c}"))
                })
                .or_else(|| {
                    let r = m.about?;
                    let says = |r: &Request| r.missing.as_ref().is_some_and(|x| x.message == *n);
                    Some(match l.requests.values().any(says) {
                        true => format!(", what is missing of R{r}: their no to it as it is"),
                        false => format!(", about R{r}"),
                    })
                })
                .unwrap_or_default();
        let text: String = m.text.chars().take(SHOWN).collect();
        let cut = match text.len() < m.text.len() {
            true => "\n(there is more: list_show with `message` has all of it)",
            false => "",
        };
        out.push(format!(
            "M{n} NOT SORTED, {} ago, {}{to}:\n{text}{cut}",
            ago(look.now, m.at),
            origin(m)
        ));
    }
    let is_over = |r: Option<u64>| {
        let r = r.and_then(|r| l.requests.get(&r));
        r.is_some_and(|r| r.closed_at.is_some())
    };
    for (n, q) in &l.questions {
        let Some(a) = &q.answer else { continue };
        if !(all || lately(q.taken_at) && !is_over(q.request)) {
            continue;
        }
        let said = match q.taken_at == Some(look.now) {
            true => "ANSWERED".to_owned(),
            false => format!("answered {} ago", ago(look.now, a.at)),
        };
        let about = q.request.map(|r| format!(" (R{r})")).unwrap_or_default();
        let answer = l.answered(q).unwrap_or_default();
        let how = match q.imported() {
            true => format!(" ({NO_YES})"),
            false => String::new(),
        };
        out.push(format!("Q{n} {said}{about}: {}\n→ {answer}{how}", q.text));
    }
    for (n, q) in l.questions.iter().filter(|(_, q)| q.open()) {
        let about = q.request.map(|r| format!(" (R{r})")).unwrap_or_default();
        let ago = ago(look.now, q.at);
        out.push(format!(
            "Q{n} waits for the user since {ago}{about}: {}",
            q.text
        ));
    }
    out.extend(changes(l, all, look));
    out.extend(decisions(l, all, look));
    let gone = l
        .requests
        .iter()
        .filter(|(_, r)| r.by_owner && lately(r.told_at));
    out.extend(gone.map(|(n, r)| dropped(*n, r, look)));
    let pressed = l.requests.iter().filter_map(|(n, r)| {
        let f = r.fine.as_ref().filter(|f| lately(f.told_at))?;
        // One that the assistant closed since is no news to it.
        let news = r.closed_at.is_none() || f.closed(r);
        news.then_some(())?;
        Some(fine(*n, r, f.at, look))
    });
    out.extend(pressed);
    let open = |r: &Request| all || r.closed_at.is_none();
    let rows = l.requests.iter().filter(|(_, r)| open(r));
    let hinted = hinted(l, look);
    out.extend(rows.map(|(n, _)| line_with(l, *n, look, &hinted)));
    out.extend(l.about.leaves.iter().map(|(name, x)| {
        let ago = ago(look.now, x.at);
        format!(
            "Pull request {name} left as it is on purpose, {ago} ago: {}",
            x.why
        )
    }));
    if out.is_empty() {
        out.push("Nothing is open.".into());
    }
    out.splice(..0, stages(l).into_iter().chain(levels(l, look)));
    if l.about.setup.is_some() {
        out.splice(..0, role(l));
    }
    out.join("\n")
}

/// What an assistant that was set up is there for, and what its owner said of their own sessions.
fn role(l: &Whole) -> Vec<String> {
    let mut out = vec![super::setup::ROLE.to_owned()];
    let page = l.about.setup.as_ref().and_then(|s| s.page.as_ref());
    let sessions = page.map(|p| p.sessions.as_slice()).unwrap_or_default();
    for (watch, what) in [
        (true, "Sessions of your user's that you watch"),
        (false, "Sessions of your user's that you leave alone"),
    ] {
        let its = sessions.iter().filter(|s| s.watch == watch);
        let names: Vec<_> = its.map(|s| format!("{:?} ({})", s.name, s.id)).collect();
        if !names.is_empty() {
            out.push(format!("{what}: {}", names.join(", ")));
        }
    }
    out
}

/// The level of each area and the rules, once the assistant is on.
fn levels(l: &Whole, look: &Look) -> Vec<String> {
    if l.about.running != Running::On {
        return Vec::new();
    }
    let one = |a: Area| format!("{} {}", a.id(), l.level(a).id());
    let mut out = vec![format!("Levels: {}", Area::ALL.map(one).join(" · "))];
    if let Some(limit) = l.limit() {
        let spent = l.spent(look.now);
        out.push(format!("Money: up to {limit} in 30 days, {spent} spent"));
    }
    out.extend(l.rules_of(None).map(|(n, r)| {
        let whose = match r.change {
            Some(_) => "with their yes",
            None => "their words",
        };
        format!("Rule L{n} for {} ({whose}): {}", r.area.id(), r.text)
    }));
    let lately = |m: &&Moved| {
        let its = matches!(m.by, Mover::Undone | Mover::Against | Mover::Owner);
        its && look.now.saturating_sub(m.at) < LATELY
    };
    out.extend(l.about.moves.iter().filter(lately).map(|m| {
        let why = match (m.by, m.decision, m.question) {
            (Mover::Undone, Some(d), _) => format!("they took D{d} back"),
            (Mover::Against, _, Some(q)) => format!("they chose against your pick in Q{q}"),
            _ => "the user set it".into(),
        };
        let (area, from, to) = (m.area.id(), m.from.id(), m.to.id());
        format!(
            "Level of {area}: {from} → {to}, {} ago: {why}",
            ago(look.now, m.at)
        )
    }));
    out
}

/// A change in a few words.
fn change(what: &What) -> String {
    match what {
        What::Level { area, to, .. } => format!("{} to {}", area.id(), to.id()),
        What::Rule { area, text, .. } => format!("a rule for {}: {text}", area.id()),
        What::Stages { stages, .. } => {
            let names: Vec<_> = stages.iter().map(|s| s.name.as_str()).collect();
            format!("the stages {}", names.join(" → "))
        }
        What::Check { name, .. } => format!("a script for {name}"),
    }
}

/// What the assistant proposed: what is open, and what the owner said.
fn changes(l: &Whole, all: bool, look: &Look) -> Vec<String> {
    let lately = |at: Option<u64>| at.is_some_and(|at| look.now.saturating_sub(at) < LATELY);
    let one = |(n, c): (&u64, &crate::fleet::list::levels::Change)| {
        let what = change(&c.what);
        if c.open() {
            let ago = ago(look.now, c.at);
            return Some(format!("C{n} waits for the user since {ago}: {what}"));
        }
        let v = c.verdict.as_ref()?;
        let never = v.said == Said::Never;
        (all || never || lately(c.taken_at)).then(|| {
            let said = match v.said {
                Said::Yes => "YES, it holds now".to_owned(),
                Said::No => "no".into(),
                Said::Never => "no, and never propose it again".into(),
                Said::Words => match v.message.and_then(|m| l.messages.get(&m)) {
                    Some(m) => format!("no yes, but: {}", m.text),
                    None => "no yes, but words of their own".into(),
                },
            };
            format!("C{n} {what}\n→ {said}")
        })
    };
    l.changes.iter().filter_map(one).collect()
}

/// What the assistant decided and still has to do something about, or all of it.
fn decisions(l: &Whole, all: bool, look: &Look) -> Vec<String> {
    let mut out = Vec::new();
    for (n, d) in &l.decisions {
        let lately = |at: Option<u64>| at.is_some_and(|at| look.now.saturating_sub(at) < LATELY);
        let what = &d.what;
        let soon = d.off_at.or_else(|| {
            let ended = d.gone_at.or(d.undone_at).is_some() || d.waits(look.now);
            (!ended).then_some(d.at)
        });
        if let Some(at) = soon {
            if all || look.now.saturating_sub(at) < 5 * LATELY {
                let why = d.off.as_deref().unwrap_or("it was announced too long ago");
                out.push(format!("D{n} {what} · off, don't do it: {why}"));
            }
            continue;
        }
        let after = match (d.undone_at, d.gone_at, d.not_before) {
            (Some(_), None, _) if all || lately(d.told_at) => {
                "the user doesn't want it: DON'T do it".into()
            }
            (Some(_), Some(_), _) if all || lately(d.told_at) => format!(
                "TAKEN BACK by the user · TO DO, unless you did: {}",
                d.undo.as_deref().unwrap_or("undo it")
            ),
            (None, None, Some(at)) if at <= look.now => {
                "TO DO: its time has come. Call list_decide with `go`, then do it".into()
            }
            (None, None, Some(at)) => {
                let hours = (at - look.now).div_ceil(3_600_000);
                format!("announced, not to be done for another {hours}h")
            }
            (None, Some(at), _) if all => format!("decided {} ago", ago(look.now, at)),
            _ => continue,
        };
        out.push(format!("D{n} {what} · {after}"));
    }
    out
}

/// All that is known of request `n`.
fn one(l: &Whole, n: u64) -> Option<String> {
    let r = l.requests.get(&n)?;
    let mut v = json!(r);
    v["stage"] = json!(l.stage(n).map(|s| &s.name));
    if let Some(m) = r.from.and_then(|m| l.messages.get(&m)) {
        v["message"] = json!(m.text);
    }
    let parts = l.requests.iter().filter(|(_, p)| p.parent == Some(n));
    v["parts"] = parts
        .map(|(p, _)| format!("R{p}"))
        .collect::<Vec<_>>()
        .into();
    let asked = l.asked_about(n);
    let asked = asked.iter().map(|(q, x)| {
        // One that isn't taken yet, the owner may still change.
        let answer = l.answered(x).filter(|_| x.taken_at.is_some());
        let mut v = json!({ "question": format!("Q{q}"), "text": x.text, "answer": answer });
        if x.imported() {
            v["known"] = json!(NO_YES);
        }
        v
    });
    v["questions"] = asked.collect::<Vec<_>>().into();
    v["marks"] = json!(r
        .passed
        .iter()
        .map(|(s, p)| {
            let by = match p.by {
                By::Session if p.decision.is_some() => "you decided it",
                By::Session => "a session said so",
                By::Words => "you read it in the user's words",
                By::Check => "checked",
                By::Owner => "the user's own yes",
            };
            format!("{s}: {by}")
        })
        .collect::<Vec<_>>());
    serde_json::to_string_pretty(&v).ok()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use axum::body::Body;
    use tower::ServiceExt;

    use super::*;
    use crate::fleet::proto::{
        MachineReport, ProfileInfo, SessionInfo, SessionState, SessionStatus, PROTOCOL_VERSION,
        VERSION_HEADER,
    };
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
    use crate::fleet::server::Settings;

    /// Session `a1` on `m1` is the assistant of list `id`; `w1` and `w2` work beside it.
    struct Rig {
        state: Arc<FleetState>,
        id: String,
        m1: String,
        m2: String,
        phone: String,
        _dir: tempfile::TempDir,
    }

    fn token(s: &FleetState, role: Role, name: &str) -> String {
        let url = "https://fleet.example";
        let code = (s.auth)
            .create_join_code(role, name, JOIN_TTL, url, CodeTrust::System)
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        s.auth.redeem(&code).unwrap().0
    }

    fn report(s: &FleetState, machine: &str, ids: &[&str]) {
        let session = |id: &&str| SessionInfo {
            session_id: id.to_string(),
            name: format!("Shop: {id}"),
            profile: Some("claude".into()),
            state: SessionState::Working,
            ..SessionInfo::default()
        };
        report_as(s, machine, ids.iter().map(session).collect());
    }

    fn report_as(s: &FleetState, machine: &str, sessions: Vec<SessionInfo>) {
        let report = MachineReport {
            machine: machine.into(),
            profiles: vec![ProfileInfo {
                id: "claude".into(),
                ..ProfileInfo::default()
            }],
            sessions,
            ..MachineReport::default()
        };
        s.registry().report(machine, report, Instant::now());
    }

    fn server(dir: &Path) -> Arc<FleetState> {
        let db = dir.join("fleet.db");
        let settings = Settings {
            fleet_db: Some(db.clone()),
            stale_after: Duration::from_secs(3600),
            ..Settings::default()
        };
        FleetState::new(FleetAuth::open(&db).unwrap(), settings)
    }

    impl Rig {
        async fn new() -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let state = server(dir.path());
            let mut rig = Rig {
                m1: token(&state, Role::Machine, "m1"),
                m2: token(&state, Role::Machine, "m2"),
                phone: token(&state, Role::View, "phone"),
                id: String::new(),
                state,
                _dir: dir,
            };
            report(&rig.state, "m1", &["a1", "w1"]);
            report(&rig.state, "m2", &["w2"]);
            let list = json!({"profile": "claude", "project": "o/shop", "title": "Shop"});
            let made = rig.view("POST", "", list).await.1;
            rig.id = made["id"].as_str().unwrap().into();
            let set = json!({"assistant": "a1", "running": "on"});
            assert_eq!(rig.view("POST", "/ID", set).await.0, 200);
            rig
        }

        /// The owner's view asks for `path` under the lists, `ID` being this one.
        async fn view(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
            let path = format!("/fleet/v1/lists{}", path.replace("ID", &self.id));
            self.send(method, &path, &self.phone, None, body).await
        }

        async fn send(
            &self,
            method: &str,
            path: &str,
            token: &str,
            session: Option<&str>,
            body: Value,
        ) -> (u16, Value) {
            let mut req = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header(VERSION_HEADER, PROTOCOL_VERSION)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json");
            if let Some(s) = session {
                req = req.header(SESSION_HEADER, s);
            }
            let r = crate::fleet::server::router(self.state.clone())
                .oneshot(req.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap();
            let status = r.status().as_u16();
            let bytes = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap_or_default())
        }

        async fn rpc(&self, token: &str, session: Option<&str>, method: &str, p: Value) -> Value {
            let msg = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": p});
            let path = "/fleet/v1/fleet-mcp/claude";
            self.send("POST", path, token, session, msg).await.1["result"].clone()
        }

        /// What tool `name` answers the session `s` of the machine with `token`.
        async fn as_session(
            &self,
            token: &str,
            s: &str,
            name: &str,
            a: Value,
        ) -> Result<String, String> {
            let p = json!({"name": name, "arguments": a});
            let v = self.rpc(token, Some(s), "tools/call", p).await;
            let said = v["content"][0]["text"].as_str().unwrap().to_owned();
            match v["isError"] == json!(true) {
                true => Err(said),
                false => Ok(said),
            }
        }

        /// The same for the assistant.
        async fn tool(&self, name: &str, a: Value) -> Result<String, String> {
            self.as_session(&self.m1, "a1", name, a).await
        }

        async fn say(&self, text: &str) {
            let id = crate::util::random_hex(4);
            let body = json!({"text": text, "send_id": id});
            assert_eq!(self.view("POST", "/ID/messages", body).await.0, 200);
        }
    }

    /// Whichever of its tools it calls, and whatever comes of it: it reacts. What it only asks when it
    /// starts is no sign.
    #[tokio::test]
    async fn a_call_of_any_tool_shows_that_the_assistant_reacts() {
        let rig = Rig::new().await;
        let db = rusqlite::Connection::open(rig._dir.path().join("fleet.db")).unwrap();
        let silent = || -> u32 {
            let sql = "SELECT silent FROM list_desk WHERE list = ?1";
            db.query_row(sql, [&rig.id], |r| r.get(0)).unwrap()
        };
        let sql = "INSERT OR REPLACE INTO list_desk (list, told_at, silent) VALUES (?1, 1, 4)";
        for (name, works) in [("fleet_machines", true), ("list_look", false)] {
            db.execute(sql, [&rig.id]).unwrap();
            for asks in ["initialize", "tools/list", "ping"] {
                rig.rpc(&rig.m1, Some("a1"), asks, json!({})).await;
            }
            let other = rig.as_session(&rig.m1, "w1", "fleet_machines", json!({}));
            other.await.unwrap();
            assert_eq!(silent(), 4, "another session's");
            let said = rig.tool(name, json!({})).await;
            assert_eq!(said.is_ok(), works, "{said:?}");
            assert_eq!(silent(), 0, "{name}");
        }
    }

    impl Rig {
        /// Do `work` to the list as no route does.
        fn change(&self, work: impl FnOnce(&mut Whole)) {
            let lists = self.state.lists.as_ref().unwrap();
            let done = lists.change(&self.id, ("test", "test"), 1, |_, l| {
                work(l);
                Ok(())
            });
            done.unwrap();
        }

        async fn list(&self) -> Value {
            self.view("GET", "/ID", json!(null)).await.1
        }

        /// R1 is built and live, and only waits for the user's look.
        async fn finish_one(&self) {
            self.change(|l| {
                l.about.stages = serde_json::from_value(json!([
                    {"name": "asked", "group": "waiting"},
                    {"name": "building", "group": "moving"},
                    {"name": "live", "group": "done"},
                    {"name": "you look", "group": "yours"},
                ]))
                .unwrap();
            });
            self.say("Paint it green").await;
            let it = json!({"title": "Green", "words": "Paint it green"});
            let sort = json!({"message": "M1", "requests": [it]});
            self.tool("list_sort", sort).await.unwrap();
            let who = json!({"request": "R1", "who": ["w1"], "live": "release 2.4"});
            self.tool("list_set", who).await.unwrap();
            for stage in ["building", "live"] {
                let pass = json!({"request": "R1", "stage": stage, "proof": "w1 says so"});
                self.tool("list_pass", pass).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn only_the_users_press_closes_what_waits_for_their_look() {
        let rig = Rig::new().await;
        rig.finish_one().await;
        let v = rig.list().await;
        let stands = &v["requests"]["R1"]["stands"];
        assert_eq!(stands["state"], "close");
        assert_eq!(stands["live"]["proof"], "release 2.4");
        assert_eq!(
            (&v["counts"]["close"], &v["counts"]["working"]),
            (&json!(1), &json!(0))
        );
        let press = stands["press"].clone();
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(said.contains("FINISHED: their page asks them"), "{said}");

        // Not with a machine's token, whatever session it names; nor by a tool, nor with the field itself.
        let path = format!("/fleet/v1/lists/{}/requests/R1/close", rig.id);
        let body = json!({"shown": press});
        for (token, session) in [
            (&rig.m1, Some("a1")),
            (&rig.m1, None),
            (&rig.m2, Some("w2")),
        ] {
            let (status, _) = rig.send("POST", &path, token, session, body.clone()).await;
            assert_eq!(status, 403);
        }
        for (tool, a) in [
            (
                "list_pass",
                json!({"request": "R1", "stage": "you look", "proof": "the user pressed"}),
            ),
            (
                "list_close",
                json!({"request": "R1", "note": "x", "different": "nothing"}),
            ),
            ("list_set", json!({"request": "R1", "fine": {"at": 1}})),
            ("list_set", json!({"request": "R1", "closed_at": 1})),
        ] {
            assert!(rig.tool(tool, a.clone()).await.is_err(), "{tool} {a}");
        }
        assert_eq!(rig.list().await["requests"]["R1"]["closed_at"], json!(null));

        // Only as they saw it.
        let mut other = press.clone();
        other["proof"] = json!("release 2.3");
        let close = "/ID/requests/R1/close";
        assert_eq!(
            rig.view("POST", close, json!({"shown": other})).await.0,
            409
        );
        assert_eq!(rig.view("POST", close, body.clone()).await.0, 200);
        let v = rig.list().await;
        assert_eq!(v["requests"]["R1"]["stands"]["state"], "closed");
        assert_eq!(v["requests"]["R1"]["passed"]["you look"]["by"], "owner");

        // The assistant doesn't hear of it while they can take it back.
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(!said.contains("CLOSED"), "{said}");
        assert_eq!(
            rig.view("POST", "/ID/requests/R1/reopen", json!({}))
                .await
                .0,
            200
        );
        assert_eq!(
            rig.list().await["requests"]["R1"]["stands"]["state"],
            "close"
        );
        assert_eq!(rig.view("POST", close, body).await.0, 200);
        rig.change(|l| {
            let r = l.requests.get_mut(&1).unwrap();
            r.fine.as_mut().unwrap().at -= crate::fleet::list::press::GRACE;
            r.closed_at = r.fine.as_ref().map(|f| f.at);
        });
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(said.contains("R1 Green CLOSED by the user"), "{said}");
        assert!(said.contains("Shop: w1 still on it"), "{said}");
        let (status, v) = rig.view("POST", "/ID/requests/R1/reopen", json!({})).await;
        assert_eq!((status, &v["code"]), (400, &json!("read")));
        // What the assistant closed later isn't told as closed by the user.
        rig.change(|l| *l.requests.get_mut(&1).unwrap().closed_at.as_mut().unwrap() += 1);
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(!said.contains("CLOSED"), "{said}");
    }

    /// A step of theirs in the middle: by the question or by the press, whichever is first, and never both.
    #[tokio::test]
    async fn a_step_in_the_middle_is_asked_once() {
        let rig = Rig::new().await;
        rig.finish_one().await;
        rig.change(|l| {
            l.about.stages.swap(2, 3);
            l.requests.get_mut(&1).unwrap().passed.remove("live");
        });
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(said.contains("TO DO: it is at \"you look\""), "{said}");
        let v = rig.list().await;
        let (stands, counts) = (&v["requests"]["R1"]["stands"], &v["counts"]);
        assert_eq!(
            (&stands["state"], &counts["answer"]),
            (&json!("pass"), &json!(1))
        );
        let body = json!({"shown": stands["press"]});

        // First the press: the question that comes a moment later is refused, and says why.
        let close = "/ID/requests/R1/close";
        assert_eq!(rig.view("POST", close, body.clone()).await.0, 200);
        let ask = json!({"text": "Good like this?", "kind": "look", "request": "R1", "areas": {},
            "stage": "you look", "yes": 1, "options": [{"label": "Yes"}, {"label": "No"}]});
        let why = rig.tool("list_ask", ask.clone()).await.unwrap_err();
        assert!(why.contains("on their page just now"), "{why}");
        assert_eq!(rig.list().await["counts"]["answer"], 0);

        // First the question: the press is gone, also one on its way.
        let reopen = "/ID/requests/R1/reopen";
        assert_eq!(rig.view("POST", reopen, json!({})).await.0, 200);
        rig.tool("list_ask", ask.clone()).await.unwrap();
        let v = rig.list().await;
        let (stands, counts) = (&v["requests"]["R1"]["stands"], &v["counts"]);
        assert_eq!(
            (&stands["state"], &stands["press"]),
            (&json!("answer"), &json!(null))
        );
        assert_eq!(counts["answer"], 1, "one thing, once");
        assert_eq!(rig.view("POST", close, body).await.0, 409);
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(!said.contains("TO DO"), "{said}");
        // And their answer settles both.
        let q = &v["questions"]["Q1"];
        let mut shown = q.clone();
        let o = shown.as_object_mut().unwrap();
        o.retain(|k, _| !["kind", "at", "open", "answered"].contains(&k.as_str()));
        let yes = json!({"shown": shown, "picked": 1});
        let (status, v) = rig.view("POST", "/ID/questions/Q1/answer", yes).await;
        assert_eq!(status, 200, "{v}");
        rig.tool("list_show", json!({})).await.unwrap();
        let v = rig.list().await;
        assert_eq!(v["requests"]["R1"]["passed"]["you look"]["question"], 1);
        let counts = &v["counts"];
        assert_eq!(counts["answer"], 0, "one thing, once");
    }

    /// One that can't pass the step says so, as they would be asked again after it.
    #[tokio::test]
    async fn a_question_without_the_stage_says_what_it_leaves_open() {
        for (middle, known) in [(true, true), (true, false), (false, true)] {
            let rig = Rig::new().await;
            rig.finish_one().await;
            rig.change(|l| {
                let r = l.requests.get_mut(&1).unwrap();
                if middle {
                    r.passed.remove("live");
                    l.about.stages.swap(2, 3);
                }
                // Also before it said where to look.
                r.live = r.live.take().filter(|_| known);
            });
            let ask = json!({"text": "Also in blue?", "kind": "look", "request": "R1", "areas": {},
                "options": [{"label": "Yes"}, {"label": "No"}]});
            let said = rig.tool("list_ask", ask).await.unwrap();
            let says = said.contains("The answer doesn't pass \"you look\"");
            assert_eq!(says, middle, "{said}");
        }
    }

    #[tokio::test]
    async fn what_is_missing_brings_it_back_to_work() {
        let rig = Rig::new().await;
        rig.finish_one().await;
        let press = rig.list().await["requests"]["R1"]["stands"]["press"].clone();
        let words = json!({"text": "The door too", "send_id": "a", "about": "R1", "missing": true});
        assert_eq!(rig.view("POST", "/ID/messages", words.clone()).await.0, 200);
        assert_eq!(
            rig.view("POST", "/ID/messages", words).await.0,
            200,
            "sent again"
        );
        let nowhere = json!({"text": "x", "send_id": "b", "missing": true});
        assert_eq!(rig.view("POST", "/ID/messages", nowhere).await.0, 400);
        let v = rig.list().await;
        assert_eq!(
            v["requests"]["R1"]["stands"]["state"], "working",
            "by its session"
        );
        assert_eq!(v["messages"]["M2"]["read_at"], json!(null));
        let close = "/ID/requests/R1/close";
        assert_eq!(
            rig.view("POST", close, json!({"shown": press})).await.0,
            409
        );

        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(said.contains("what is missing of R1"), "{said}");
        assert!(rig.list().await["messages"]["M2"]["read_at"].is_u64());
        let live = json!({"request": "R1", "live": "the door too, in release 2.5"});
        rig.tool("list_set", live).await.unwrap();
        let v = rig.list().await;
        assert_eq!(v["requests"]["R1"]["stands"]["state"], "close");
        assert_eq!(
            v["requests"]["R1"]["stands"]["live"]["proof"],
            "the door too, in release 2.5"
        );
    }

    #[tokio::test]
    async fn an_answer_can_be_changed_until_it_was_read() {
        let rig = Rig::new().await;
        let ask = json!({"text": "Red?", "kind": "look", "areas": {},
            "options": [{"label": "Yes"}, {"label": "No"}]});
        rig.tool("list_ask", ask).await.unwrap();
        let shown = json!({"text": "Red?", "options": [{"label": "Yes"}, {"label": "No"}]});
        let answer = |n: u64| json!({"shown": shown, "picked": n});
        let path = "/ID/questions/Q1/answer";
        assert_eq!(rig.view("POST", path, answer(1)).await.0, 200);
        assert_eq!(rig.view("POST", path, answer(2)).await.0, 200);
        assert_eq!(rig.list().await["questions"]["Q1"]["taken_at"], json!(null));
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(said.contains("→ No") && !said.contains("→ Yes"), "{said}");
        let (status, v) = rig.view("POST", path, answer(1)).await;
        assert_eq!((status, &v["code"]), (400, &json!("read")));
        assert_eq!(
            rig.view("POST", path, answer(2)).await.0,
            200,
            "the same, sent again"
        );
        let q = rig.list().await["questions"]["Q1"].clone();
        assert!(q["taken_at"].is_u64());
        assert_eq!(q["answer"]["picked"], 2);
    }

    /// A view reads the list again when its sessions change how it stands, though nothing on it changed.
    #[tokio::test]
    async fn the_mark_follows_the_sessions() {
        let rig = Rig::new().await;
        rig.finish_one().await;
        rig.say("Mend the door").await;
        let it = json!({"title": "Door", "words": "Mend the door"});
        let sort = json!({"message": "M2", "requests": [it]});
        rig.tool("list_sort", sort).await.unwrap();
        let who = json!({"request": "R2", "who": ["w2"]});
        rig.tool("list_set", who).await.unwrap();
        let v = rig.list().await;
        assert_eq!(v["requests"]["R2"]["stands"]["state"], "working");
        let head = async || rig.view("GET", "", json!(null)).await.1["lists"][0].clone();
        assert_eq!(head().await["mark"], v["mark"]);
        assert_eq!(head().await["asks"]["close"], 1);
        // Its machine has it no more.
        report(&rig.state, "m2", &[]);
        let after = rig.list().await;
        assert_eq!(after["rev"], v["rev"]);
        assert_ne!(after["mark"], v["mark"]);
        assert_eq!(head().await["mark"], after["mark"]);
        let stands = &after["requests"]["R2"]["stands"];
        assert_eq!(
            (&stands["state"], &stands["stuck"]["why"]),
            (&json!("stuck"), &json!("gone"))
        );
        let can = rig.state.snapshot().server_capabilities;
        assert!(can.iter().any(|c| c == "list_states"));
    }

    /// A question can stand for what a session of the assistant's waits with now. One that says nothing of
    /// that is as before.
    #[tokio::test]
    async fn a_question_stands_for_what_a_session_waits_with() {
        let rig = Rig::new().await;
        let blocked = |id: &str, project: &str| SessionInfo {
            session_id: id.into(),
            name: format!("Shop: {id}"),
            project: project.into(),
            profile: Some("claude".into()),
            state: SessionState::Blocked,
            needs: Some("answer the question\n about the pictures".into()),
            ..SessionInfo::default()
        };
        let rests = SessionInfo {
            state: SessionState::Done,
            needs: None,
            ..blocked("rests", "o/shop")
        };
        let all = vec![blocked("w2", "o/shop"), blocked("far", "o/other"), rests];
        report_as(&rig.state, "m2", all);
        let ask = |n: usize, more: Value| {
            let mut a = json!({"text": format!("Green like shed {n}?"), "kind": "look",
                "options": [{"label": "Yes"}, {"label": "No"}], "areas": {}});
            for (k, v) in more.as_object().unwrap() {
                a[k] = v.clone();
            }
            a
        };
        let text = json!({"session": "Shop: w2", "stands_for": "text"});
        let flag = json!({"session": "w2", "stands_for": "flag"});
        // It has no flag yet.
        let said = rig.tool("list_ask", ask(0, flag.clone())).await;
        assert_eq!(
            said.unwrap_err(),
            "Shop: w2 doesn't wait with a flag now. It waits with the question \"answer the question about the \
             pictures\" (text). If your question isn't that, ask without `session` and `stands_for`"
        );
        rig.state.raise_flag("w2", "Look at them", false).unwrap();
        let since = rig.state.registry().needs_you("w2").unwrap().since;
        let words = mark("answer the question about the pictures");
        let has_text = json!({"session": "w2", "text": words});
        let has_flag = json!({"session": "w2", "flag": since});
        for (n, more, need) in [
            (1, json!({}), json!(null)),
            (2, text, has_text),
            (3, flag, has_flag),
        ] {
            rig.tool("list_ask", ask(n, more)).await.unwrap();
            let all = rig.view("GET", "/ID", json!(null)).await.1;
            let q = &all["questions"][format!("Q{n}")];
            assert_eq!((&q["open"], &q["need"]), (&json!(true), &need), "{n}");
        }
        for (more, why) in [
            (json!({"session": "w2"}), "go together"),
            (json!({"stands_for": "text"}), "go together"),
            (
                json!({"session": "w2", "stands_for": "all"}),
                "text or flag",
            ),
            (
                json!({"session": "rests", "stands_for": "text"}),
                "with a text now. It waits for nothing",
            ),
            (
                json!({"session": "far", "stands_for": "text"}),
                "no session of yours",
            ),
            (
                json!({"session": "far", "stands_for": "flag"}),
                "no session of yours",
            ),
            (json!({"session": "nobody", "stands_for": "text"}), "nobody"),
            // Only the server says what it is.
            (json!({"need": {"session": "w2"}}), "unknown field"),
        ] {
            let said = rig
                .tool("list_ask", ask(4, more.clone()))
                .await
                .unwrap_err();
            assert!(said.contains(why), "{more}: {said}");
            // What a session of another project waits with is not for this assistant.
            assert!(
                !more.to_string().contains("far") || !said.contains("pictures"),
                "{said}"
            );
        }
    }

    async fn tools_of(rig: &Rig, token: &str, session: Option<&str>) -> Vec<String> {
        let v = rig.rpc(token, session, "tools/list", json!({})).await;
        let all = v["tools"].as_array().unwrap().iter();
        let names = all.map(|t| t["name"].as_str().unwrap().to_owned());
        names.filter(|n| n.starts_with("list_")).collect()
    }

    /// What the files of a list before say is nowhere told as the user's own.
    #[test]
    fn an_imported_answer_is_told_as_one() {
        let mut l = Whole::default();
        let q = json!({"text": "Merge it?", "options": [{"label": "Yes"}], "kind": "merge", "request": 1,
            "at": 1, "answer": {"picked": 1, "at": 2, "source": "imported"}, "taken_at": 2});
        l.questions.insert(1, serde_json::from_value(q).unwrap());
        let r = json!({"title": "Paint", "words": "paint it", "asked_at": 1});
        l.requests.insert(1, serde_json::from_value(r).unwrap());
        let look = Look {
            now: 3,
            there: HashSet::new(),
            project: String::new(),
            on: HashMap::new(),
        };
        for said in [overview(&l, true, &look), one(&l, 1).unwrap()] {
            assert!(said.contains(NO_YES), "{said}");
        }
        let no = l.close("R1", "done", None, 3).unwrap_err();
        assert!(no.contains(NO_YES), "{no}");
    }

    /// Seven sessions, each on a request of its own, all long and asleep for two hours on a large model.
    #[tokio::test]
    async fn the_list_says_what_sessions_run_on_and_where_a_change_pays_most() {
        let rig = Rig::new().await;
        let long = |n: u64| SessionInfo {
            session_id: format!("s{n}"),
            name: format!("Job {n}"),
            profile: Some("claude".into()),
            project: "o/shop".into(),
            state: SessionState::Done,
            finished_at: Some(now_ms() - 2 * 3_600_000),
            model_info: Some(crate::fleet::proto::ModelInfo {
                model: Some("claude-opus-5-6".into()),
                effort: Some("medium".into()),
                context_tokens: Some(n * 100_000),
                picked: (n == 7).then_some(1),
                ..Default::default()
            }),
            ..SessionInfo::default()
        };
        let all = [capability::TUNE, capability::PICKS, capability::OWNER_WORDS];
        let report = |can: &[&str], change: fn(&mut SessionInfo)| {
            let mut sessions: Vec<_> = (1..=7).map(long).collect();
            change(&mut sessions[4]);
            let report = MachineReport {
                machine: "m2".into(),
                sessions,
                capabilities: can.iter().map(|c| c.to_string()).collect(),
                profiles: vec![ProfileInfo {
                    id: "claude".into(),
                    ..ProfileInfo::default()
                }],
                ..MachineReport::default()
            };
            (rig.state.registry()).report("m2", report, Instant::now());
        };
        report(&all, |_| ());
        rig.change(|l| {
            for n in 1..=7 {
                let r = json!({"title": format!("Title {n}"), "words": "x", "asked_at": 1,
                               "who": [{"id": format!("s{n}"), "name": format!("Job {n}")}]});
                l.requests.insert(n, serde_json::from_value(r).unwrap());
            }
            // Its user typed in the sixth.
            let m =
                json!({"text": "hi", "at": 1, "source": "typed", "session": "s6", "sorted_at": 1});
            l.messages.insert(1, serde_json::from_value(m).unwrap());
            // And only answered the fifth.
            let m = json!({"text": "yes", "at": 1, "source": "typed", "session": "s5", "sorted_at": 1,
                           "asked": "Go on?", "picked": true});
            l.messages.insert(2, serde_json::from_value(m).unwrap());
        });
        let hints = |said: &str| -> Vec<u64> {
            let has = |n: &u64| {
                let its = format!("Job {n} (");
                let line = said.lines().find(|l| l.contains(&its));
                line.unwrap_or_else(|| panic!("no {its} in {said}"))
                    .contains("; slept over an hour")
            };
            (1..=7).filter(has).collect()
        };
        // Not the assistant's own.
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(hints(&said).is_empty(), "{said}");
        for n in 1..=7 {
            let id = format!("s{n}");
            (rig.state.update_tag(&id, |_, _| Some(Default::default()))).unwrap();
        }
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert_eq!(hints(&said), [3, 4, 5], "{said}");
        assert!(
            said.contains("Job 1 (opus-5-6, medium, 100k tokens)"),
            "{said}"
        );
        let picked = "Job 7 (opus-5-6, medium, 700k tokens; your user's pick: leave it)";
        assert!(said.contains(picked), "{said}");
        // Nor for one that stands at a dialog, is in a turn, or is of another project.
        let others: [fn(&mut SessionInfo); 4] = [
            |i| (i.state, i.status) = (SessionState::Working, Some(SessionStatus::Waiting)),
            |i| (i.state, i.status) = (SessionState::Working, Some(SessionStatus::Busy)),
            |i| i.dialogs = true,
            |i| i.project = "o/other".into(),
        ];
        for (n, other) in others.into_iter().enumerate() {
            report(&all, other);
            let said = rig.tool("list_show", json!({})).await.unwrap();
            assert_eq!(hints(&said), [2, 3, 4], "{n}: {said}");
        }
        // On a machine that can't change it, or doesn't say what its user did.
        for n in 0..all.len() {
            let but: Vec<_> = all.into_iter().filter(|c| *c != all[n]).collect();
            report(&but, |_| ());
            let said = rig.tool("list_show", json!({})).await.unwrap();
            assert!(hints(&said).is_empty(), "{said}");
        }
        report(&all, |_| ());
        rig.change(|l| l.about.running = Running::Paused);
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(hints(&said).is_empty(), "{said}");
    }

    #[tokio::test]
    async fn only_the_assistants_session_has_the_tools() {
        let rig = Rig::new().await;
        assert_eq!(tools_of(&rig, &rig.m1, Some("a1")).await.len(), 13);
        let said = |v: &Value| v["instructions"].as_str().unwrap().contains("list_show");
        assert!(said(
            &rig.rpc(&rig.m1, Some("a1"), "initialize", json!({})).await
        ));
        rig.say("Paint the shed").await;
        // Its neighbour, one on another machine, that machine in its name, by its name, and none.
        let others = [
            (&rig.m1, Some("w1")),
            (&rig.m2, Some("w2")),
            (&rig.m2, Some("a1")),
            (&rig.m1, Some("Shop: a1")),
            (&rig.m1, None),
        ];
        for (token, session) in others {
            assert!(
                tools_of(&rig, token, session).await.is_empty(),
                "{session:?}"
            );
            assert!(!said(
                &rig.rpc(token, session, "initialize", json!({})).await
            ));
            let p = json!({"name": "list_show", "arguments": {}});
            let v = rig.rpc(token, session, "tools/call", p).await;
            assert_eq!(v["isError"], true, "{session:?}");
            assert!(!v.to_string().contains("shed"));
        }
    }

    #[tokio::test]
    async fn a_wish_goes_its_way_from_the_owner_and_back() {
        let rig = Rig::new().await;
        let list = rig.state.lists.clone().unwrap();
        let stages = json!([
            {"name": "asked", "group": "waiting"},
            {"name": "building", "group": "moving"},
            {"name": "your look", "group": "yours"},
        ]);
        list.change(&rig.id, ("x", "y"), 1, |_, l| {
            l.about.stages = serde_json::from_value(stages).unwrap();
            Ok(())
        })
        .unwrap();
        rig.say("Paint the shed, thanks").await;
        let show = || rig.tool("list_show", json!({}));
        assert!(show()
            .await
            .unwrap()
            .contains("M1 NOT SORTED, 0m ago, from the user:\nPaint"));
        let shed = json!([{"title": "Shed", "words": "Paint the shed"}]);
        let half = json!({"message": "M1", "requests": shed});
        assert!(rig
            .tool("list_sort", half)
            .await
            .unwrap_err()
            .contains("thanks"));
        let out = json!([{"quote": "thanks", "why": "polite"}]);
        let all = json!({"message": "M1", "requests": shed, "left_out": out});
        let said = rig.tool("list_sort", all).await.unwrap();
        assert!(
            said.contains("R1 Shed · asked · TO DO: nobody is on it"),
            "{said}"
        );

        let mine = json!({"request": "R1", "who": ["a1"]});
        assert!(rig
            .tool("list_set", mine)
            .await
            .unwrap_err()
            .contains("that is you"));
        let set = json!({"request": "R1", "who": ["Shop: w2"], "line": "first coat"});
        let said = rig.tool("list_set", set).await.unwrap();
        assert_eq!(
            said,
            "R1 Shed · building · first coat (said 0m ago) · Shop: w2"
        );
        let built = json!({"request": "R1", "stage": "building", "proof": "Shop: w2"});
        let said = rig.tool("list_pass", built).await.unwrap();
        assert!(said.contains("FINISHED: their page asks them"), "{said}");
        let look = json!({"request": "R1", "stage": "your look", "proof": "they like it"});
        assert!(rig
            .tool("list_pass", look)
            .await
            .unwrap_err()
            .contains("asks them by itself"));

        let ask = json!({"text": "Green like this?", "kind": "look", "request": "R1",
            "options": [{"label": "Yes"}, {"label": "No"}], "stage": "your look", "yes": 1, "areas": {},
            "pictures": [{"path": "/w/shed.png"}]});
        assert!(rig.tool("list_ask", ask).await.unwrap().contains("Q1"));
        let q = rig.view("GET", "/ID", json!(null)).await.1["questions"]["Q1"].clone();
        assert_eq!(
            (&q["open"], &q["pictures"][0]["session"]),
            (&json!(true), &json!("a1"))
        );

        let mut other = q.clone();
        let o = other.as_object_mut().unwrap();
        o.retain(|k, _| !["kind", "at", "open", "answered"].contains(&k.as_str()));
        let shown = other.clone();
        let answer = |text: &str, picked: u64| {
            let mut shown = shown.clone();
            shown["text"] = json!(text);
            json!({"shown": shown, "picked": picked})
        };
        // A view that doesn't show what a yes does gets none.
        other.as_object_mut().unwrap().shift_remove("stage");
        let blind = json!({"shown": other, "picked": 1});
        assert_eq!(
            rig.view("POST", "/ID/questions/Q1/answer", blind).await.0,
            409
        );
        let path = "/ID/questions/Q1/answer";
        assert_eq!(
            rig.view("POST", path, answer("Blue like this?", 1)).await.0,
            409
        );
        assert_eq!(
            rig.view("POST", path, answer("Green like this?", 2))
                .await
                .0,
            200
        );
        assert_eq!(
            rig.view("POST", path, answer("Green like this?", 1))
                .await
                .0,
            200
        );
        // No machine answers, whatever it says it is.
        let full = format!("/fleet/v1/lists/{}/questions/Q1/answer", rig.id);
        let body = answer("Green like this?", 2);
        assert_eq!(
            rig.send("POST", &full, &rig.m1, Some("a1"), body).await.0,
            403
        );

        // Before the assistant has it, it isn't told either: the owner may still change it.
        let one = rig
            .tool("list_show", json!({"request": "R1"}))
            .await
            .unwrap();
        assert!(one.contains("\"answer\": null"), "{one}");
        let said = show().await.unwrap();
        assert!(
            said.contains("Q1 ANSWERED (R1): Green like this?\n→ Yes"),
            "{said}"
        );
        assert!(said.contains("everything passed: close it"), "{said}");
        let again = show().await.unwrap();
        assert!(again.contains("Q1 answered 0m ago (R1): Green"), "{again}");
        let late = rig.view("POST", path, answer("Green like this?", 2)).await;
        assert_eq!(late.0, 400);

        let close = json!({"request": "R1", "note": "painted"});
        let why = rig.tool("list_close", close.clone()).await.unwrap_err();
        assert!(
            why.contains("- Paint the shed\n- Q1: Green like this? → Yes"),
            "{why}"
        );
        let mut close = close;
        close["different"] = json!("nothing");
        rig.tool("list_close", close).await.unwrap();
        let end = "Stages: asked (until somebody is on it) → building → your look (the user's)\nLevels: \
            merge ask · release ask · look ask · start ask · cleanup some · money ask · irreversible ask\n\
            Nothing is open.";
        assert_eq!(show().await.unwrap(), end);
    }

    /// It does nothing while its owner has it paused or off, and still sees the list.
    #[tokio::test]
    async fn an_assistant_that_is_off_changes_nothing() {
        let rig = Rig::new().await;
        for running in ["paused", "off"] {
            rig.view("POST", "/ID", json!({"running": running})).await;
            let add = json!({"title": "Tidy", "words": "tidy up", "own": "it is a mess"});
            let why = rig.tool("list_add", add).await.unwrap_err();
            assert!(why.contains("your user"), "{why}");
            let said = rig.tool("list_show", json!({})).await.unwrap();
            assert!(said.starts_with("Your user paused you or turned you off"));
            assert!(said.ends_with("\nNothing is open."));
        }
    }

    /// Else its owner's answer would be told while it may not act on it, and never again.
    #[tokio::test]
    async fn an_answer_given_during_a_pause_waits_for_its_end() {
        let rig = Rig::new().await;
        let ask = json!({"text": "Green?", "kind": "look", "areas": {}, "options": [{"label": "Yes"}, {"label": "No"}]});
        rig.tool("list_ask", ask).await.unwrap();
        rig.view("POST", "/ID", json!({"running": "paused"})).await;
        let list = rig.view("GET", "/ID", json!({})).await.1;
        let mut shown = list["questions"]["Q1"].clone();
        let asks = ["text", "options"];
        (shown.as_object_mut().unwrap()).retain(|k, _| asks.contains(&k.as_str()));
        let answer = json!({"shown": shown, "picked": 1});
        let said = rig.view("POST", "/ID/questions/Q1/answer", answer).await;
        assert_eq!(said.0, 200, "{said:?}");
        let show = || rig.tool("list_show", json!({}));
        assert!(!show().await.unwrap().contains("ANSWERED"));
        rig.view("POST", "/ID", json!({"running": "on"})).await;
        assert!(show().await.unwrap().contains("Q1 ANSWERED: Green?"));
    }

    #[tokio::test]
    async fn a_pull_request_is_left_on_purpose() {
        let rig = Rig::new().await;
        let leave = |pull: &str| json!({"pull": pull, "why": "waits for the spring"});
        for pull in ["#12", "12", "https://github.com/O/shop/pull/12/files"] {
            let said = rig.tool("list_leave", leave(pull)).await.unwrap();
            assert!(said.starts_with("#12 is left"), "{said}");
        }
        for (pull, why) in [
            ("the old one", "give its number"),
            ("https://github.com/o/shop/issues/7", "give its number"),
            ("https://github.com/o/other/pull/7", "of this project"),
        ] {
            let no = rig.tool("list_leave", leave(pull)).await.unwrap_err();
            assert!(no.contains(why), "{no}");
        }
        let said = rig.tool("list_show", json!({})).await.unwrap();
        assert!(said.contains("#12 left as it is on purpose, 0m ago: waits for the spring"));
    }

    #[tokio::test]
    async fn what_doesnt_read_is_refused_and_not_repeated() {
        let rig = Rig::new().await;
        for (tool, args, why) in [
            (
                "list_add",
                json!({"title": "x", "words": "y", "theirs": true}),
                "unknown field",
            ),
            (
                "list_add",
                json!({"title": {"secret": 1}, "words": "y"}),
                "not of the kind",
            ),
            ("list_sort", json!({}), "missing field"),
            ("list_set", json!({"who": []}), "not of the kind"),
            ("list_sprout", json!({}), "no tool"),
        ] {
            let e = rig.tool(tool, args).await.unwrap_err();
            assert!(e.contains(why) && !e.contains("secret"), "{tool}: {e}");
        }
        let add = json!({"title": "Key", "words": "use ghp_FAKEFAKEFAKE", "own": "x"});
        rig.tool("list_add", add).await.unwrap();
        let v = rig.view("GET", "/ID", json!(null)).await.1.to_string();
        assert!(!v.contains("FAKEFAKE"), "{v}");
    }

    /// Its session moved to another machine: the list follows it there, and only there.
    #[tokio::test]
    async fn the_list_goes_with_a_session_that_moved() {
        let rig = Rig::new().await;
        report(&rig.state, "m1", &["w1"]);
        report(&rig.state, "m2", &["a1", "w2"]);
        assert!(
            tools_of(&rig, &rig.m2, Some("a1")).await.is_empty(),
            "only claimed"
        );
        let claims = SessionInfo {
            session_id: "x".into(),
            other_ids: vec!["a1".into()],
            moved_from: Some("m1".into()),
            profile: Some("claude".into()),
            ..SessionInfo::default()
        };
        report_as(&rig.state, "m2", vec![claims]);
        for s in ["x", "a1"] {
            assert!(tools_of(&rig, &rig.m2, Some(s)).await.is_empty(), "{s}");
        }
        report(&rig.state, "m2", &["a1", "w2"]);
        rig.state
            .registry()
            .set_moves(std::collections::HashMap::from([(
                "a1".to_owned(),
                crate::fleet::server::registry::MoveOverlay {
                    holder: Some("m2".into()),
                    moved_from: Some("m1".into()),
                    ..Default::default()
                },
            )]));
        assert_eq!(tools_of(&rig, &rig.m2, Some("a1")).await.len(), 13);
        rig.as_session(&rig.m2, "a1", "list_show", json!({}))
            .await
            .unwrap();
        let v = rig.view("GET", "/ID", json!(null)).await.1;
        assert_eq!(v["machine"], "m2");
        assert!(tools_of(&rig, &rig.m1, Some("a1")).await.is_empty());
        // Twice on without a call in between, and the records of it gone.
        let to = |m: &str, from: &str| {
            std::collections::HashMap::from([(
                "a1".to_owned(),
                crate::fleet::server::registry::MoveOverlay {
                    holder: Some(m.into()),
                    moved_from: Some(from.into()),
                    ..Default::default()
                },
            )])
        };
        report(&rig.state, "m2", &["w2"]);
        report(&rig.state, "m1", &["a1", "w1"]);
        rig.state.registry().set_moves(to("m1", "m3"));
        assert_eq!(tools_of(&rig, &rig.m1, Some("a1")).await.len(), 13);
        crate::fleet::server::lists::follow(&rig.state, rig.state.lists.as_ref().unwrap()).unwrap();
        rig.state.registry().set_moves(Default::default());
        assert_eq!(tools_of(&rig, &rig.m1, Some("a1")).await.len(), 13);
    }

    /// The assistant's machine is gone for good: its successor on another one has all of the list.
    #[tokio::test]
    async fn a_lost_machine_loses_nothing_of_the_list() {
        let mut rig = Rig::new().await;
        rig.say("Paint the shed").await;
        let shed = json!([{"title": "Shed", "words": "Paint the shed"}]);
        rig.tool("list_sort", json!({"message": "M1", "requests": shed}))
            .await
            .unwrap();
        let next = json!({"what": "buy paint", "look": "2d"});
        let set = json!({"request": "R1", "line": "sanded", "next": next});
        rig.tool("list_set", set).await.unwrap();
        let ask = json!({"text": "Which green?", "kind": "look", "request": "R1", "areas": {}});
        rig.tool("list_ask", ask).await.unwrap();
        rig.say("And the fence").await;
        let mut before = rig.view("GET", "/ID", json!(null)).await.1;

        // Neither machine nor session is ever heard of again, and the server starts anew.
        rig.state = server(rig._dir.path());
        report(&rig.state, "m2", &["a2", "w2"]);
        let after = rig.view("GET", "/ID", json!(null)).await.1;
        // Only the clock went on.
        before["now"] = after["now"].clone();
        assert_eq!(after, before);
        let heir = json!({"assistant": "a2"});
        assert_eq!(rig.view("POST", "/ID", heir).await.0, 200);
        let said = rig
            .as_session(&rig.m2, "a2", "list_show", json!({}))
            .await
            .unwrap();
        for part in [
            "M2 NOT SORTED, 0m ago, from the user:\nAnd the fence",
            "Q1 waits for the user since 0m (R1): Which green?",
            "R1 Shed · open · sanded (said 0m ago) · next: buy paint",
        ] {
            assert!(said.contains(part), "{part:?} is not in {said}");
        }
        // Should it come back after all, it is the assistant no more.
        report(&rig.state, "m1", &["a1"]);
        assert!(tools_of(&rig, &rig.m1, Some("a1")).await.is_empty());
    }

    #[tokio::test]
    async fn the_owner_drops_what_they_dont_want() {
        let rig = Rig::new().await;
        rig.say("Paint the shed").await;
        let shed = json!([{"title": "Shed", "words": "Paint the shed"}]);
        rig.tool("list_sort", json!({"message": "M1", "requests": shed}))
            .await
            .unwrap();
        let drop = json!({"request": "R1", "note": "no", "drop": true});
        assert!(rig
            .tool("list_close", drop)
            .await
            .unwrap_err()
            .contains("only they"));
        let on = json!({"request": "R1", "who": ["Shop: w2"]});
        rig.tool("list_set", on).await.unwrap();
        let (status, _) = rig
            .view("POST", "/ID/requests/R1/drop", json!({"why": "sold it"}))
            .await;
        assert_eq!(status, 200);
        let told = rig.tool("list_show", json!({})).await.unwrap();
        let want = "R1 Shed DROPPED by the user 0m ago: sold it · TO DO: Shop: w2 still on it";
        assert!(told.contains(want), "{told}");
        let all = rig.tool("list_show", json!({"all": true})).await.unwrap();
        assert!(all.contains("R1 Shed · dropped"), "{all}");
    }

    /// From the assistant's first question to a merge it decides, and back: nothing but the owner's
    /// view raises what it may do.
    #[tokio::test]
    async fn only_a_press_in_a_view_lets_it_decide_more() {
        let rig = Rig::new().await;
        let merge = |n: u64| {
            json!({"what": format!("Merged #{n}"), "why": "only a fix", "undo": "revert it",
            "areas": {"merge": "some"}})
        };
        let why = rig.tool("list_decide", merge(1)).await.unwrap_err();
        assert!(why.contains("the owner's to decide"), "{why}");
        for n in 1..=3 {
            let ask = json!({"text": format!("Merge #{n}?"), "kind": "merge", "pick": 1, "why": "x",
                "options": [{"label": "Yes"}, {"label": "No"}], "areas": {"merge": "some"}, "yes": 1});
            rig.tool("list_ask", ask).await.unwrap();
            let q = &rig.view("GET", "/ID", json!(null)).await.1["questions"][format!("Q{n}")];
            let mut shown = q.clone();
            let gone = ["kind", "at", "open", "answered"];
            shown
                .as_object_mut()
                .unwrap()
                .retain(|k, _| !gone.contains(&k.as_str()));
            let body = json!({"shown": shown, "picked": 1});
            let path = format!("/ID/questions/Q{n}/answer");
            assert_eq!(rig.view("POST", &path, body).await.0, 200);
        }
        let up = json!({"level": {"area": "merge", "to": "some"}, "why": "you always say yes",
            "examples": [{"question": "Q3", "would": "would be merged at once"}]});
        assert!(rig.tool("list_propose", up).await.unwrap().contains("C1"));
        assert!(rig.tool("list_decide", merge(1)).await.is_err());

        let change = rig.view("GET", "/ID", json!(null)).await.1["changes"]["C1"].clone();
        let mut shown = change.clone();
        shown
            .as_object_mut()
            .unwrap()
            .retain(|k, _| ["what", "why", "examples", "counted"].contains(&k.as_str()));
        let yes = json!({"shown": shown, "said": "yes"});
        let does = "It merges fixes once all checks are green, and tells you. Anything else it still asks you about.";
        assert_eq!(change["what"]["then"], does);
        let raise = json!({"area": "merge", "level": "some", "from": "ask", "does": does});
        // Every way to more, with every token that a session or a plugin could have.
        let plugin = rig
            .state
            .auth
            .issue_internal("plugins:x", Role::Admin)
            .unwrap();
        for token in [&rig.m1, &rig.m2, &plugin] {
            for (path, body) in [
                ("changes/C1/answer", &yes),
                ("levels", &raise),
                ("rules", &json!({"area": "merge", "text": "all are fixes"})),
                ("rules/L1/end", &json!(null)),
                ("decisions/D1/undo", &json!(null)),
            ] {
                let full = format!("/fleet/v1/lists/{}/{path}", rig.id);
                let got = rig
                    .send("POST", &full, token, Some("a1"), body.clone())
                    .await;
                assert_eq!(got.0, 403, "{path}");
            }
        }
        for a in [
            json!({"area": "merge", "to": "all", "why": "x"}),
            json!({"area": "merge", "to": "some", "why": "x"}),
        ] {
            let why = rig.tool("list_lower", a).await.unwrap_err();
            assert!(why.contains("only the owner raises it"), "{why}");
        }
        assert!(rig.tool("list_decide", merge(1)).await.is_err());
        // Words that aren't just what is there now.
        for part in ["why", "examples", "counted"] {
            let mut other = yes.clone();
            other["shown"].as_object_mut().unwrap().shift_remove(part);
            let got = rig.view("POST", "/ID/changes/C1/answer", other).await;
            assert_eq!(got.0, 409, "{part}");
        }
        let got = rig.view("POST", "/ID/changes/C1/answer", yes).await;
        assert_eq!(got.0, 200, "{}", got.1);
        let told = rig.tool("list_show", json!({})).await.unwrap();
        assert!(told.contains("C1 merge to some\n→ YES"), "{told}");
        assert!(told.contains("Levels: merge some · release ask"), "{told}");

        assert!(rig
            .tool("list_decide", merge(1))
            .await
            .unwrap()
            .contains("do it now"));
        let v = rig.view("GET", "/ID", json!(null)).await.1;
        assert_eq!(v["decisions"]["D1"]["areas"], json!({"merge": "some"}));
        assert_eq!(v["changes"]["C1"]["verdict"]["view"], "phone");
        assert_eq!(
            (&v["areas"][0]["level"], &v["areas"][0]["by"]),
            (&json!("some"), &json!("yes"))
        );
        assert_eq!(
            rig.view("POST", "/ID/decisions/D1/undo", json!(null))
                .await
                .0,
            200
        );
        let told = rig.tool("list_show", json!({})).await.unwrap();
        for part in [
            "D1 Merged #1 · TAKEN BACK by the user · TO DO, unless you did: revert it",
            "Level of merge: some → ask, 0m ago: they took D1 back",
        ] {
            assert!(told.contains(part), "{part:?} is not in {told}");
        }
        assert!(rig.tool("list_decide", merge(2)).await.is_err());
        // The owner needs no proposal, but has to have seen what it means.
        let blind = json!({"area": "merge", "level": "some"});
        assert_eq!(rig.view("POST", "/ID/levels", blind).await.0, 400);
        assert_eq!(rig.view("POST", "/ID/levels", raise).await.0, 200);
        assert!(rig.tool("list_decide", merge(2)).await.is_ok());
        let rule = json!({"area": "merge", "text": "nothing on a friday"});
        assert_eq!(rig.view("POST", "/ID/rules", rule).await.0, 200);
        let told = rig.tool("list_show", json!({})).await.unwrap();
        assert!(
            told.contains("Rule L1 for merge (their words): nothing on a friday"),
            "{told}"
        );
        assert_eq!(
            rig.view("POST", "/ID/rules/L1/end", json!(null)).await.0,
            200
        );
    }

    /// A yes to a script is to its exact words with what the check found in them, once that is known.
    #[tokio::test]
    async fn a_yes_to_a_script_is_to_what_was_in_view() {
        let rig = Rig::new().await;
        let yes = |c: &Value| {
            let mut shown = c.clone();
            let its = ["what", "why", "reading"];
            let o = shown.as_object_mut().unwrap();
            o.retain(|k, _| its.contains(&k.as_str()));
            json!({"shown": shown, "said": "yes"})
        };
        let change = async |n: u64| {
            let v = rig.view("GET", "/ID", json!(null)).await.1;
            v["changes"][format!("C{n}")].clone()
        };
        let answer = async |n: u64, body: &Value| {
            let path = format!("/ID/changes/C{n}/answer");
            rig.view("POST", &path, body.clone()).await.0
        };
        let stages = json!({"why": "x", "stages": [{"name": "live", "group": "done"}]});
        rig.tool("list_propose", stages).await.unwrap();
        assert_eq!(answer(1, &yes(&change(1).await)).await, 200);

        let script = |text: &str| {
            json!({"why": "x", "wrote": "a1", "check": {"step": "live", "does": "Looks.",
                "script": format!("#!/bin/sh\n{text}")}})
        };
        rig.tool("list_propose", script("echo passed"))
            .await
            .unwrap();
        // The rules found nothing, and a model may still.
        let first = change(2).await;
        assert!(first["reading"].is_null() && first["by"].is_null());
        assert_eq!(answer(2, &yes(&first)).await, 400);
        // Changed while they looked: the yes to the first is none to the second.
        rig.tool("list_propose", script("rm -rf ~/old"))
            .await
            .unwrap();
        assert_ne!(answer(2, &yes(&first)).await, 200);
        assert_eq!(answer(3, &yes(&first)).await, 409);
        let second = change(3).await;
        assert_eq!(second["follows"], 2);
        assert_eq!(second["reading"]["result"], "doubt");
        for part in ["reading", "why"] {
            let mut other = yes(&second);
            other["shown"].as_object_mut().unwrap().shift_remove(part);
            assert_eq!(answer(3, &other).await, 409, "{part}");
        }
        let mut other = yes(&second);
        other["shown"]["what"]["script"] = json!("#!/bin/sh\necho passed");
        assert_eq!(answer(3, &other).await, 409);
        let v = rig.view("GET", "/ID", json!(null)).await.1;
        assert!(v["about"]["checks"]
            .as_object()
            .is_none_or(|c| c.is_empty()));

        let full = |path: &str| format!("/fleet/v1/lists/{}/{path}", rig.id);
        for token in [&rig.m1, &rig.m2] {
            for (path, body) in [
                ("changes/C3/answer", yes(&second)),
                ("changes/C1/back", json!(null)),
                ("checks/end", json!({"name": "live"})),
            ] {
                let got = rig.send("POST", &full(path), token, Some("a1"), body).await;
                assert_eq!(got.0, 403, "{path}");
            }
        }
        assert_eq!(answer(3, &yes(&second)).await, 200);
        let v = rig.view("GET", "/ID", json!(null)).await.1;
        assert_eq!(v["about"]["stages"][0]["check"], "live");
        let end = json!({"name": "live"});
        assert_eq!(rig.view("POST", "/ID/checks/end", end).await.0, 200);
        let v = rig.view("GET", "/ID", json!(null)).await.1;
        assert!(v["about"]["stages"][0]["check"].is_null());
        let back = rig.view("POST", "/ID/changes/C1/back", json!(null)).await;
        assert_eq!(back.0, 200, "{}", back.1);
        let v = rig.view("GET", "/ID", json!(null)).await.1;
        assert!(v["about"]["stages"].as_array().is_none_or(|s| s.is_empty()));
    }

    #[tokio::test]
    async fn what_cant_be_undone_is_announced() {
        let rig = Rig::new().await;
        let does = Area::Irreversible.does(Level::All).unwrap();
        let raise = json!({"area": "irreversible", "level": "all", "from": "ask", "does": does});
        assert_eq!(rig.view("POST", "/ID/levels", raise).await.0, 200);
        let d = json!({"what": "Delete the old orders", "why": "nobody reads them",
            "areas": {"irreversible": "all"}});
        let said = rig.tool("list_decide", d).await.unwrap();
        assert!(said.contains("DON'T DO IT YET"), "{said}");
        let go = json!({"go": "D1"});
        assert!(rig
            .tool("list_decide", go.clone())
            .await
            .unwrap_err()
            .contains("24h"));
        let both = json!({"go": "D1", "what": "Something else"});
        assert!(rig
            .tool("list_decide", both)
            .await
            .unwrap_err()
            .contains("alone"));
        let told = rig.tool("list_show", json!({})).await.unwrap();
        assert!(told.contains("not to be done for another 24h"), "{told}");
        let no = rig.view("POST", "/ID/decisions/D1/undo", json!(null)).await;
        assert_eq!(no.0, 200);
        let told = rig.tool("list_show", json!({})).await.unwrap();
        assert!(
            told.contains("D1 Delete the old orders · the user doesn't want it"),
            "{told}"
        );
        assert!(rig.tool("list_decide", go).await.is_err());
    }
}
