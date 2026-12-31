//! What a machine's last restart came to, on the machines screen and above the list.

use super::*;
use crate::fleet::proto::{Load, NotResumed, RestartResult, Usage};
use crate::fleet::view::model::ViewMode;

const MIN: u64 = 60_000;

fn not_resumed(name: &str, was: &str, why: &str, next: Option<&str>) -> NotResumed {
    NotResumed {
        session_id: format!("mini-1-{name}"),
        name: name.into(),
        was: was.into(),
        why: why.into(),
        next: next.map(Into::into),
    }
}

fn ended(name: &str) -> NotResumed {
    let why = "started 3 times, ended each time";
    not_resumed(name, "in a turn", why, Some("message it to try again"))
}

fn folder_gone(name: &str) -> NotResumed {
    not_resumed(
        name,
        "at a question",
        "its folder is gone",
        Some("remove it"),
    )
}

fn result(ago: u64, resumed: u32, to_come: u32, failed: Vec<NotResumed>) -> RestartResult {
    RestartResult {
        at: NOW - ago,
        rebooted: true,
        down_ms: Some(7 * MIN),
        others: 8,
        resumed,
        to_come,
        failed,
    }
}

fn with(restart: Option<RestartResult>) -> App {
    let mut snap = fleet();
    snap.machines.truncate(2);
    for m in &mut snap.machines {
        m.cc_version = Some("2.1.358".into());
        m.pooltime_version = Some("1.83.0".into());
        m.load = Load {
            cores: 10,
            load1: Some(1.2),
            mem_free: Some(0.7),
            usage: Some(Usage {
                cores: 1.2,
                secs: 60,
                other_cores: 1.2,
                groups: vec![],
            }),
            ..Default::default()
        };
        m.resources.disk_free_bytes = Some(620 << 30);
        m.resources.disk_total_bytes = Some(994 << 30);
    }
    // Those that did not resume are in the list, like the rest of its sessions.
    for f in restart.iter().flat_map(|r| &r.failed) {
        let mut s = sess("mini-1", &f.name, SessionState::Failed, 7 * 3600, "");
        s.info.session_id.clone_from(&f.session_id);
        snap.sessions.push(s);
    }
    snap.machines[1].restart = restart;
    let mut a = app();
    a.set_snapshot(snap);
    a
}

/// The lines under mini-1's own, down to what uses it.
fn said(r: RestartResult, width: usize) -> Vec<String> {
    let lines = machines_page(&with(Some(r)), width);
    let at = lines.iter().position(|l| l.contains("● mini-1")).unwrap();
    let of_it = lines[at + 1..].iter();
    of_it
        .take_while(|l| !l.contains("everything else"))
        .cloned()
        .collect()
}

#[test]
fn a_restart_is_one_line_when_all_went_well() {
    let well = result(420 * MIN, 5, 0, vec![]);
    for w in [80, 140] {
        assert_eq!(
            said(well.clone(), w),
            ["    restarted 7h ago, down 7m · 5 of 5 sessions resumed · 8 others idle or done"]
        );
    }
    let cases = [
        (
            result(20_000, 2, 3, vec![]),
            "restarted 20s ago, down 7m · 2 of 5 sessions resumed, 3 to come · 8 others idle or done",
        ),
        (
            RestartResult { others: 1, down_ms: None, ..result(420 * MIN, 1, 0, vec![]) },
            "restarted 7h ago · 1 of 1 session resumed · 1 other idle or done",
        ),
        (
            result(420 * MIN, 0, 0, vec![]),
            "restarted 7h ago, down 7m · no session to resume · 8 idle or done",
        ),
        (
            RestartResult { rebooted: false, others: 0, ..result(420 * MIN, 2, 0, vec![]) },
            "sessions were cut off 7h ago · 2 of 2 sessions resumed",
        ),
    ];
    for (r, line) in cases {
        assert_eq!(said(r, 120), [format!("    {line}")]);
    }
    let a = with(Some(well));
    assert!(!screen(&a, 120, 30).contains("resume"));
}

#[test]
fn what_did_not_resume_is_named_with_why_and_what_to_do() {
    let r = result(
        420 * MIN,
        3,
        0,
        vec![ended("Fix the login flow"), folder_gone("old spike")],
    );
    let head = "    restarted 7h ago, down 7m · 3 of 5 sessions resumed · 2 did not";
    assert_eq!(
        said(r.clone(), 80),
        [
            head,
            "    Fix the login flow",
            "      was in a turn · started 3 times, ended each time · message it to try again",
            "    old spike · was at a question · its folder is gone · remove it",
        ]
    );
    let wide = said(r.clone(), 140);
    assert_eq!(wide[0], format!("{head} · 8 others idle or done"));
    assert_eq!(wide.len(), 3);
    // What to do is never cut.
    for w in [60, 70, 80, 100] {
        let text = said(r.clone(), w).join("\n");
        assert!(!text.contains('…'), "{text}");
        assert!(text.contains("message it to try again"), "{text}");
    }

    let line = |a: &App, w: u16| {
        let s = screen(a, w, 30);
        let all: Vec<&str> = s.lines().filter(|l| l.contains("mini-1: ")).collect();
        assert_eq!(all.len(), 1, "{s}");
        all[0].trim().to_owned()
    };
    let mut a = with(Some(r));
    assert_eq!(
        line(&a, 80),
        "mini-1: 2 sessions did not resume · ctrl+s to see the machines"
    );
    let mut snap = a.snap.clone();
    snap.machines[1].online = false;
    a.set_snapshot(snap);
    assert!(!screen(&a, 80, 30).contains("did not resume"));
    // One alone is named, cut before what to do is.
    let long = "Migrate the billing exporter to the new ledger tables and backfill December";
    let a = with(Some(result(420 * MIN, 3, 0, vec![ended(long)])));
    let l = line(&a, 80);
    assert!(
        l.contains("… did not resume · message it to try again"),
        "{l}"
    );
    // Not where it isn't listed, or nothing can be done about it there.
    let generic = "mini-1: 1 session did not resume · ctrl+s to see the machines";
    let mut other = a;
    other.profile = crate::fleet::view::model::ProfileFilter::Only("work".into());
    for s in &mut other.snap.sessions {
        s.info.profile = Some("claude".into());
    }
    assert_eq!(line(&other, 80), generic);
    let why = "its profile is not on this machine any more";
    let gone = not_resumed("old spike", "in a turn", why, None);
    let a = with(Some(result(420 * MIN, 3, 0, vec![gone])));
    assert_eq!(line(&a, 80), generic);
}

#[test]
fn many_that_did_not_resume_are_added_up() {
    let many = |n: usize| (0..n).map(|i| folder_gone(&format!("s{i}"))).collect();
    let six = said(result(MIN, 0, 0, many(6)), 100);
    assert_eq!(six.len(), 7);
    let nine = said(result(MIN, 0, 0, many(9)), 100);
    assert_eq!(nine.len(), 7);
    assert_eq!(
        nine[6],
        "    + 4 more · pooltime agent doctor on mini-1 lists them"
    );
}

/// The screens as html, to look at, in `.scratch/term`: `cargo test view::tests::restart -- --ignored`.
#[test]
#[ignore]
fn pictures() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".scratch/term");
    std::fs::create_dir_all(&dir).unwrap();
    let long = "Migrate the billing exporter to the new ledger tables and backfill December";
    let trouble = vec![ended("Fix the login flow"), folder_gone("old spike")];
    let cases = [
        ("today", None),
        ("well", Some(result(420 * MIN, 5, 0, vec![]))),
        ("trouble", Some(result(420 * MIN, 3, 0, trouble))),
        (
            "one",
            Some(result(420 * MIN, 4, 0, vec![ended("Fix the login flow")])),
        ),
        ("starting", Some(result(MIN / 3, 2, 3, vec![]))),
        (
            "long",
            Some(result(
                420 * MIN,
                9,
                0,
                vec![ended(long), folder_gone(long)],
            )),
        ),
        ("none", Some(result(420 * MIN, 0, 0, vec![]))),
    ];
    for (name, r) in cases {
        for w in [80u16, 120] {
            for mode in [ViewMode::State, ViewMode::Machines] {
                let mut a = with(r.clone());
                a.mode = mode;
                let h = 21;
                let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                term.draw(|f| {
                    render(f, &a, Instant::now(), NOW);
                })
                .unwrap();
                let buf = term.backend().buffer();
                let css = |c: Color, d: &str| match c {
                    Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
                    _ => d.to_owned(),
                };
                let mut out = String::new();
                for y in 0..h {
                    for x in 0..w {
                        let c = &buf[(x, y)];
                        let bold = c.modifier.contains(Modifier::BOLD);
                        out.push_str(&format!(
                            "<b style='color:{};background:{};font-weight:{}'>{}</b>",
                            css(c.fg, "#e8e8e8"),
                            css(c.bg, "transparent"),
                            if bold { 700 } else { 400 },
                            c.symbol().replace('<', "&lt;")
                        ));
                    }
                    out.push('\n');
                }
                std::fs::write(dir.join(format!("{name}-{w}-{mode:?}.html")), out).unwrap();
            }
        }
    }
}

#[test]
fn a_server_name_that_leads_outside_is_said_under_its_machine() {
    let mut a = with(None);
    a.snap.machines[1].server_outside = true;
    for w in [60, 80, 140] {
        let lines = machines_page(&a, w);
        let said: Vec<&String> = lines
            .iter()
            .filter(|l| l.contains("the same network"))
            .collect();
        assert_eq!(said.len(), 1, "{lines:#?}");
        let at = lines.iter().position(|l| l.contains("● mini-1")).unwrap();
        assert!(
            lines[at + 1].contains("the fleet server is in the same network"),
            "{lines:#?}"
        );
        assert!(lines.join(" ").contains("agent doctor"), "{lines:#?}");
        assert!(lines.iter().all(|l| l.chars().count() <= w));
    }
}
