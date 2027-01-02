//! An assistant from the pool alone (#658) with real Claude Code: `pooltime assistant` turns the session list
//! on, its tools reach Claude Code though the server's certificate is its own, its owner approves the page,
//! and `pooltime fleet off` takes all of it out of the profile again.
#![cfg(target_os = "macos")]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use super::gate;
use super::rig::{answer, claude_path, read, tool_call, write};
use crate::alone::{Mac, Terminal};
use crate::support::fake_anthropic::{FakeAnthropic, Recorded};

const LIST_SETUP: &str = "mcp__pooltime-fleet__list_setup";

fn page() -> Value {
    json!({
        "how": "your last merge went this way",
        "stages": [
            {"name": "building", "group": "moving"},
            {"name": "merged", "group": "done", "check": "pr-merged"},
        ],
        "levels": [],
        "found": [{"title": "Coupon", "words": "A coupon counts once"}],
    })
}

/// It proposes its page as soon as it has the tool for it.
fn model(fake: &FakeAnthropic) {
    let n = AtomicU64::new(0);
    fake.route("/v1/messages", move |r: &Recorded, _| {
        let body = r.json();
        let stream = body["stream"].as_bool().unwrap_or(false);
        let offers = |t: &str| {
            let all = body["tools"].as_array().into_iter().flatten();
            all.into_iter().any(|x| x["name"] == t)
        };
        let said = body["messages"].to_string();
        let sets_up = said.contains("pooltime starts you as the assistant of");
        if !offers("Read") || !sets_up || said.contains("has the page now") {
            return answer("ok", stream);
        }
        let (tool, input) = match offers(LIST_SETUP) {
            true => (LIST_SETUP, page()),
            // The tools are there a moment after the session.
            false => ("Glob", json!({"pattern": "*.md"})),
        };
        let id = format!("toolu_{}", n.fetch_add(1, Ordering::Relaxed));
        tool_call(&id, tool, &input, stream).delay_headers(Duration::from_millis(500))
    });
}

/// What it shows, for whoever looks on.
fn seen(t: &mut Terminal, what: &str) {
    eprintln!("--- {what}\n{}", t.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_an_assistant_from_the_pool_alone_and_back() {
    let Some(_turn) = gate().await else { return };
    let fake = FakeAnthropic::start().await;
    model(&fake);
    let claude = claude_path().unwrap();
    // macOS finds the keychain through the home folder, and asks for one where there is none.
    let home = std::env::var("HOME").unwrap();
    let script = format!(
        "#!/bin/sh\nexport HOME='{home}'\nexec '{}' \"$@\"\n",
        claude.display()
    );
    let m = Mac::new(&script);
    let settings = m.profile().join("settings.json");
    let was = json!({"env": {
        "ANTHROPIC_BASE_URL": fake.url(), "ANTHROPIC_AUTH_TOKEN": "e2e",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_AUTOUPDATER": "1",
        "DISABLE_TELEMETRY": "1", "DISABLE_ERROR_REPORTING": "1", "ENABLE_TOOL_SEARCH": "false",
    }});
    write(
        &settings,
        &(serde_json::to_string_pretty(&was).unwrap() + "\n"),
    );
    let before = read(&settings);
    let claude_json = m.profile().join(".claude.json");
    write(
        &claude_json,
        &json!({"hasCompletedOnboarding": true, "projects": {}}).to_string(),
    );
    // Else the start would get the plugin from GitHub.
    let plugins = json!({"version": 2, "plugins": {"pooltime@pooltime": [{"scope": "user"}]}});
    std::fs::create_dir_all(m.profile().join("plugins")).unwrap();
    write(
        &m.profile().join("plugins/installed_plugins.json"),
        &plugins.to_string(),
    );

    // Everything here waits for the program, not for the runtime.
    tokio::task::block_in_place(|| {
        let _stops = Stops(&m);
        m.start_pool();
        let mut t = m.assistant();
        t.shows("Turn it on? [Y/n]");
        seen(&mut t, "asks");
        t.keys("\r");
        t.shows("2. Trust the folder and start reading without GitHub");
        seen(&mut t, "start");
        // Nothing that is pressed right after it came up counts.
        std::thread::sleep(Duration::from_secs(2));
        t.keys("\x1b[B\r");
        t.shows("1. Approve and start");
        t.shows("Coupon");
        seen(&mut t, "page");
        std::thread::sleep(Duration::from_secs(2));
        t.keys("\t");
        t.shows("❯ 1. Approve and start");
        t.keys("\r");
        t.shows("shop assistant");
        t.shows("It is on.");
        seen(&mut t, "approved");
        drop(t);

        let (ok, said) = m.run(&["fleet", "off", "--yes"]);
        eprintln!("--- off\n{said}");
        assert!(ok, "{said}");
        assert!(said.contains("your assistant for shop with it."), "{said}");
        assert!(!said.contains("could not be stopped"), "{said}");
    });
    assert_eq!(read(&settings), before);
    // Claude Code wrote in this one too; of pooltime nothing is left.
    let v: Value = serde_json::from_str(&read(&claude_json)).unwrap();
    assert!(!v.to_string().contains("pooltime-fleet"), "{v}");
}

/// Stops the Claude Code service of the profile, also when a test fails.
struct Stops<'a>(&'a Mac);

impl Drop for Stops<'_> {
    fn drop(&mut self) {
        let mut c = self.0.command(&[]);
        let env: Vec<_> = c
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_owned(), v?.to_owned())))
            .collect();
        c = std::process::Command::new(self.0.at("bin/claude"));
        let _ = c
            .env_clear()
            .envs(env)
            .args(["daemon", "stop", "--any"])
            .status();
    }
}
