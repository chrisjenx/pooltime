//! The list of a made-up shop's try-out is taken over (#742) with `pooltime view take-over` on a terminal and
//! real Claude Code: its owner answers what is proposed, starts its assistant with the same command, the
//! assistant uses its tools on that list, and the command goes back.
//! Assistants run on macOS only, so elsewhere this does nothing.

use std::path::Path;

use serde_json::{json, Value};

use super::gate;
use super::rig::{answer, read, tool_call, write, Rig, Setup, PROFILE, SESSION_WAIT};
use crate::fleet_list_take_over::{all_of, on_a_terminal, shop};
use crate::support::fake_anthropic::Recorded;
use crate::view_ends::View;

const FIRST: &str = "answer with the one word ready";
const ON: &str = "pooltime: your user started you as the assistant of this project";
const SHOW: &str = "mcp__pooltime-fleet__list_show";
const SET: &str = "mcp__pooltime-fleet__list_set";
const LINE: &str = "Its session was asked how far it is";

/// A model that does nothing before it is let work, and then looks at the list and notes something on it.
fn model(rig: &Rig) {
    let readme = rig.mini.repo().join("README.md");
    rig.fake.route("/v1/messages", move |r: &Recorded, _| {
        let body = r.json();
        let stream = body["stream"].as_bool().unwrap_or(false);
        let said = body["messages"].to_string();
        let offered = |name: &str| {
            let mut tools = body["tools"].as_array().into_iter().flatten();
            tools.any(|t| t["name"] == name)
        };
        if !said.contains(ON) || !offered("Read") {
            return answer("ready", stream);
        }
        let n = said.matches("\"tool_result\"").count();
        let (tool, input) = match () {
            // The fleet's server is there a moment after the session.
            () if !offered(SET) && n < 60 => ("Read", json!({"file_path": readme})),
            () if !said.contains("You hand work out") => (SHOW, json!({})),
            () if !said.contains(LINE) => (SET, json!({"request": "R1", "line": LINE})),
            () => return answer("ok", stream),
        };
        let wait = std::time::Duration::from_millis(500);
        tool_call(&format!("toolu_{n}"), tool, &input, stream).delay_headers(wait)
    });
}

/// The profile has the fleet's MCP server, which an agent enters only for a server at a public https URL.
fn has_the_fleets_tools(rig: &Rig) {
    use pooltime::fleet::agent::mcp::{fleet_entry, header_command, FLEET_MCP_NAME};
    let cfg = &rig.mini.cfg;
    let helper = header_command(
        Path::new(env!("CARGO_BIN_EXE_pooltime")),
        cfg.cert.parent().unwrap(),
    );
    let file = rig.mini.config.join(".claude.json");
    let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
    v["mcpServers"][FLEET_MCP_NAME] = fleet_entry(&cfg.server, &PROFILE[1..], &helper);
    write(&file, &v.to_string());
    let file = rig.mini.config.join("settings.json");
    let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
    v["permissions"] = json!({"allow": ["Read", format!("mcp__{FLEET_MCP_NAME}")]});
    write(&file, &v.to_string());
}

async fn ask(rig: &Rig, method: &str, path: &str, body: Value) -> (u16, Value) {
    let r = rig.view.req(method, &format!("/fleet/v1/lists{path}"));
    let r = r.json(&body).send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or_default())
}

/// The command on a terminal of the owner's, with `more` after the folder.
fn run(rig: &Rig, dir: &Path, more: &str) -> View {
    let home = tempfile::tempdir().unwrap();
    let config = json!({"server": rig.view.base, "token": rig.view.token, "name": "laptop",
        "cert": rig.laptop.cfg.cert});
    let lines = config.as_object().unwrap().iter();
    let lines: Vec<String> = lines.map(|(k, v)| format!("{k} = {v}\n")).collect();
    write(&home.path().join("fleet/view.toml"), &lines.concat());
    on_a_terminal(&rig.view.base, home, dir, more)
}

async fn says_yes(mut v: View, then: &str) {
    v.shows("Type yes:").await;
    v.keys(b"yes\r");
    v.shows(then).await;
    eprintln!("{}", v.screen.screen().contents());
    assert!(v.ends().await);
}

/// Its owner answers what is proposed: no to scripts, yes to the rest.
async fn answers(rig: &Rig, list: &str) -> usize {
    let (_, v) = ask(rig, "GET", list, json!({})).await;
    let all = v["changes"].as_object().unwrap().clone();
    let open = all.iter().filter(|(_, c)| c["open"] == true);
    let mut n = 0;
    for (c, change) in open {
        let of = [
            "what", "why", "examples", "counted", "said", "said_in", "reading",
        ];
        let mut shown = change.clone();
        shown
            .as_object_mut()
            .unwrap()
            .retain(|k, _| of.contains(&k.as_str()));
        let said = match change["what"]["kind"] == "check" {
            true => "no",
            false => "yes",
        };
        let body = json!({"shown": shown, "said": said});
        let (code, v) = ask(rig, "POST", &format!("{list}/changes/{c}/answer"), body).await;
        assert_eq!(code, 200, "{change}: {v}");
        n += 1;
    }
    n
}

async fn held(rig: &Rig, sid: &str) {
    rig.wait("it to be held", SESSION_WAIT, async |r| {
        let snap = r.view.snapshot().await?;
        let its = snap.sessions.iter().find(|s| s.info.session_id == sid)?;
        its.info.read_only.then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_list_that_was_taken_over_gets_its_assistant_and_goes_back() {
    let Some(_turn) = gate().await.filter(|_| cfg!(target_os = "macos")) else {
        return;
    };
    let setup = Setup {
        messages: true,
        assistant: true,
        ..Setup::default()
    };
    let rig = Rig::new(setup).await;
    model(&rig);
    has_the_fleets_tools(&rig);
    let d = tempfile::tempdir().unwrap();
    let dir = shop(d.path());
    let file = dir.join("settings.json");
    let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
    v["profile"] = json!(format!("~/{PROFILE}"));
    write(&file, &v.to_string());
    let was = all_of(&dir);

    // Nothing starts before the list is there, and what it proposes is answered.
    let mut v = run(&rig, &dir, "--start");
    v.shows("not all of it is on the list yet").await;
    assert!(!v.ends().await);
    says_yes(run(&rig, &dir, ""), "Done: list").await;
    let (_, all) = ask(&rig, "GET", "", json!({})).await;
    let list = format!("/{}", all["lists"][0]["id"].as_str().unwrap());
    let mut v = run(&rig, &dir, "--start");
    v.shows("wait for your yes or no").await;
    assert!(!v.ends().await);
    assert!(answers(&rig, &list).await > 0);
    says_yes(run(&rig, &dir, ""), "Done: list").await;
    assert!(answers(&rig, &list).await > 0, "the scripts for the stages");

    // The mini reports its checkout a moment after it is up.
    rig.wait("the project's checkout", SESSION_WAIT, async |r| {
        let snap = json!(r.view.snapshot().await?);
        snap["machines"]
            .to_string()
            .contains("acme/shop")
            .then_some(())
    })
    .await;
    says_yes(run(&rig, &dir, "--start"), "is on.").await;

    let l = rig
        .wait(
            "it to note something on the list",
            SESSION_WAIT,
            async |r| {
                let (_, v) = ask(r, "GET", &list, json!({})).await;
                v["requests"]["R1"].to_string().contains(LINE).then_some(v)
            },
        )
        .await;
    assert_eq!(l["about"]["running"], "on");
    let sid = l["about"]["assistant"].as_str().unwrap().to_owned();
    let t = read(&rig.mini.transcript(&sid).unwrap());
    assert!(t.contains("You hand work out"), "what it is there for");
    let heard = rig.fake.requests_to("/v1/messages");
    let early = |r: &&Recorded| {
        let said = r.json()["messages"].to_string();
        said.contains(FIRST) && !said.contains(ON)
    };
    for r in heard.iter().filter(early) {
        let tools = r.json()["tools"].to_string();
        assert!(!tools.contains("\"name\":\"Bash\""), "before it was let");
    }

    // Off, and another goes on with the list.
    says_yes(run(&rig, &dir, "--off"), "Its assistant is off.").await;
    let (_, l) = ask(&rig, "GET", &list, json!({})).await;
    assert_eq!(l["about"]["running"], "off");
    assert!(l["requests"]["R1"].to_string().contains(LINE), "{l}");
    held(&rig, &sid).await;
    says_yes(run(&rig, &dir, "--start"), "is on.").await;
    let (_, l) = ask(&rig, "GET", &list, json!({})).await;
    let other = l["about"]["assistant"].as_str().unwrap().to_owned();
    assert_ne!(other, sid);

    // And back: it is held, the list is gone, and the files are as they were.
    says_yes(run(&rig, &dir, "--back"), "Deleted.").await;
    let (_, all) = ask(&rig, "GET", "", json!({})).await;
    assert_eq!(all["lists"], json!([]));
    held(&rig, &other).await;
    assert_eq!(all_of(&dir), was);
}
