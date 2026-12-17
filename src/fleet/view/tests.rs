//! The screen as text, from a fixed fleet.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;

use super::app::App;
use super::model::RowId;
use super::ui::render;
use crate::fleet::proto::{
    FleetSession, MachineInfo, PrInfo, Repo, SessionInfo, SessionState, SessionStatus, Snapshot,
};

const NOW: u64 = 1_800_000_000_000;

fn machine(name: &str, host: &str, online: bool) -> MachineInfo {
    MachineInfo {
        name: name.into(),
        host: host.into(),
        user: "x".into(),
        ssh: Some(format!("x@{host}")),
        claude_cmd: Some("claude".into()),
        cc_version: None,
        online,
        repos: vec![Repo {
            name: "app".into(),
            path: "/r/app".into(),
            project: None,
        }],
        load: Default::default(),
        capabilities: vec![],
        resources: Default::default(),
        pooltime_version: None,
        profiles: vec![],
    }
}

fn sess(machine: &str, name: &str, state: SessionState, ago_s: u64, text: &str) -> FleetSession {
    let (needs, detail) = if state == SessionState::Blocked {
        (Some(text.to_owned()), None)
    } else {
        (None, Some(text.to_owned()).filter(|t| !t.is_empty()))
    };
    FleetSession {
        machine: machine.into(),
        info: SessionInfo {
            session_id: format!("{machine}-{name}"),
            job_id: name.into(),
            name: name.into(),
            state,
            status: matches!(state, SessionState::Working | SessionState::Blocked)
                .then_some(SessionStatus::Busy),
            started_at: Some(NOW - ago_s * 1000),
            needs,
            detail,
            ..Default::default()
        },
    }
}

fn fleet() -> Snapshot {
    let mut pr = sess("laptop", "SSE:RVRoutes", SessionState::Blocked, 10 * 86400,
        "Do you approve the design? Tell me anything to change; once it's approved I'll write the plan and start building it");
    pr.info.prs = vec![PrInfo {
        number: 3771,
        title: "Fix the route table".into(),
        state: "open".into(),
        checks_passed: 3,
        ..Default::default()
    }];
    let mut sessions = vec![
        pr,
        sess(
            "mini-1",
            "mac studio speedup",
            SessionState::Working,
            2 * 3600,
            "Writing ~/tmp/capture.py",
        ),
        sess(
            "laptop",
            "api refactor",
            SessionState::Working,
            40 * 60,
            "Running the backend tests",
        ),
        sess(
            "mini-1",
            "Docs: tidy README",
            SessionState::Done,
            120,
            "Tightened every compare-chart cell to one short sentence",
        ),
        sess(
            "laptop",
            "flaky test hunt",
            SessionState::Failed,
            3 * 86400,
            "Gave up after 3 reruns",
        ),
    ];
    sessions.extend((0..6).map(|i| {
        sess(
            "laptop",
            &format!("old-{i}"),
            SessionState::Stopped,
            86400 * (5 + i),
            "",
        )
    }));
    Snapshot {
        machines: vec![
            machine("laptop", "laptop.local", true),
            machine("mini-1", "mini-1.local", true),
            machine("mini-04", "mini-04.local", false),
        ],
        sessions,
        ..Default::default()
    }
}

fn screen(app: &App, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| {
        render(f, app, Instant::now(), NOW);
    })
    .unwrap();
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn app() -> App {
    let mut a = App::new(Some("laptop".into()));
    a.connected = true;
    a.local_cc = Some("2.1.333 (Claude Code)".into());
    a.set_snapshot(fleet());
    a
}

#[test]
fn list_screen_at_120x30() {
    let expected = r#"
 ▐▛███▛█   Claude Code fleet · pooltime vVERSION · Claude Code v2.1.333
▝▜██████▀  New sessions: placed automatically
 ▝▝   ▝▝   1 awaiting input · 2 working · 8 completed

  mini-04 offline

  Needs input
❯ ✻ SSE:RVRoutes        Do you approve the design? Tell me anything to change; once it's approved I…  laptop  #3771  10d

  Working
  ✻ api refactor        Running the backend tests                                                     laptop         40m
  ✻ mac studio speedup  Writing ~/tmp/capture.py                                                      mini-1          2h

  Completed
  ∙ Docs: tidy README   Tightened every compare-chart cell to one short sentence                      mini-1          2m
  ∙ flaky test hunt     Gave up after 3 reruns                                                        laptop          3d
  ∙ old-0                                                                                             laptop          5d
  ∙ old-1                                                                                             laptop          6d
  ∙ old-2                                                                                             laptop          7d
  ∙ old-3                                                                                             laptop          8d
  ∙ old-4                                                                                             laptop          9d
  ∙ old-5                                                                                             laptop         10d



────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
❯ describe a task for a new session
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  enter to open · space to reply · ctrl+x to remove · ? for shortcuts                   on any machine in app · ctrl+o"#
        .replace("VERSION", env!("CARGO_PKG_VERSION"));
    assert_eq!(screen(&app(), 120, 30), expected);
}

fn rendered(app: &App, w: u16, h: u16) -> ratatui::buffer::Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| {
        render(f, app, Instant::now(), NOW);
    })
    .unwrap();
    term.backend().buffer().clone()
}

fn find(buf: &ratatui::buffer::Buffer, text: &str) -> (u16, u16) {
    find_below(buf, text, 0)
}

/// Like [`find`], from row `top` down.
fn find_below(buf: &ratatui::buffer::Buffer, text: &str, top: u16) -> (u16, u16) {
    let w = buf.area.width as usize;
    for y in top..buf.area.height {
        let row: Vec<&str> = (0..w as u16).map(|x| buf[(x, y)].symbol()).collect();
        let line = row.concat();
        if let Some(at) = line.find(text) {
            return (line[..at].chars().count() as u16, y);
        }
    }
    panic!("{text:?} not on screen");
}

#[test]
fn colours_follow_claude_codes_agent_view() {
    let rgb = |r, g, b| Color::Rgb(r, g, b);
    let mut a = app();
    a.snap.sessions[2].info.color = Some("green".into());
    let buf = rendered(&a, 120, 30);

    let (x, y) = find(&buf, "❯ ✻ SSE");
    assert_eq!(buf[(x, y)].fg, rgb(0xb1, 0xb9, 0xf9), "cursor");
    assert_eq!(
        buf[(x + 2, y)].fg,
        rgb(0xff, 0xc1, 0x07),
        "needs input glyph"
    );
    let name = &buf[(x + 4, y)];
    assert_eq!(name.fg, rgb(0xb1, 0xb9, 0xf9), "selected name is lavender");
    assert!(!name.modifier.contains(Modifier::BOLD));
    let (x, y) = find(&buf, "∙ Docs: tidy");
    assert_eq!(buf[(x, y)].fg, rgb(0x4e, 0xba, 0x65), "done glyph");
    assert_eq!(buf[(x + 2, y)].fg, rgb(0x99, 0x99, 0x99), "unselected name");
    let (x, y) = find(&buf, "∙ flaky");
    assert_eq!(buf[(x, y)].fg, rgb(0xe5, 0x53, 0x4b), "failed glyph");
    let (x, y) = find(&buf, "∙ old-0");
    assert_eq!(buf[(x, y)].fg, rgb(0x99, 0x99, 0x99), "stopped glyph");

    // Session "mini-1 mac studio speedup" has the first working row; "api refactor" is green.
    let (x, y) = find(&buf, "api refactor");
    let cell = &buf[(x, y)];
    assert_eq!(cell.bg, rgb(0x16, 0xa3, 0x4a), "colour badge background");
    assert_eq!(cell.fg, rgb(0, 0, 0), "badge text");
    assert_ne!(
        buf[(x + 12, y)].bg,
        rgb(0x16, 0xa3, 0x4a),
        "badge ends with the name"
    );
    let (x, y) = find(&buf, "laptop  #3771");
    assert_eq!(buf[(x, y)].fg, rgb(0x66, 0x66, 0x66), "machine column");
    let (x, y) = find(&buf, "#3771");
    assert_eq!(buf[(x, y)].fg, rgb(0x4e, 0xba, 0x65), "open passing PR");
    let (x, y) = find(&buf, "Needs input");
    assert!(
        buf[(x, y)].modifier.contains(Modifier::BOLD),
        "group header"
    );
    let (x, y) = find(&buf, "❯ describe");
    assert_eq!(buf[(x, y)].fg, rgb(0x99, 0x99, 0x99), "input prompt");
}

#[test]
fn pinned_sessions_get_their_own_group_and_several_prs_count() {
    let mut a = app();
    a.snap.sessions[4].info.pinned = true;
    a.snap.sessions[4].info.pin_order = Some(1);
    a.snap.sessions[3].info.pinned = true;
    a.snap.sessions[3].info.pin_order = Some(0);
    a.snap.sessions[3].info.status = Some(SessionStatus::Idle);
    let pr = |n, state: &str| PrInfo {
        number: n,
        state: state.into(),
        ..Default::default()
    };
    a.snap.sessions[1].info.prs = vec![pr(1, "merged"), pr(2, "open")];
    a.selected = None;
    a.set_snapshot(a.snap.clone());
    let text = screen(&a, 120, 30);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[7].trim(), "Pinned", "{text}");
    // Pin order, not age; a done session with a live process keeps the ✻ shape in green.
    assert!(lines[8].contains("✻ Docs: tidy README"), "{text}");
    assert!(lines[9].contains("∙ flaky test hunt"), "{text}");
    assert!(text.contains("2 PRs"));
    let buf = rendered(&a, 120, 30);
    let (x, y) = find(&buf, "✻ Docs: tidy");
    assert_eq!(
        buf[(x, y)].fg,
        Color::Rgb(0x4e, 0xba, 0x65),
        "done, process alive"
    );
    let (x, y) = find(&buf, "2 PRs");
    assert_eq!(buf[(x, y)].fg, Color::Rgb(0x99, 0x99, 0x99));
}

#[test]
fn peek_box_and_help_grid() {
    let mut a = app();
    a.snap.sessions[0].info.needs =
        Some("Run `cargo test` and tell me which of the `failing` cases to skip first".into());
    a.snap.sessions[0].info.prs = vec![
        PrInfo {
            number: 12,
            title: "Newer change".into(),
            state: "merged".into(),
            ..Default::default()
        },
        PrInfo {
            number: 9,
            title: "Older change".into(),
            state: "open".into(),
            checks_failed: 1,
            ..Default::default()
        },
    ];
    a.peek = true;
    let text = screen(&a, 60, 24);
    assert!(text.contains("╭") && text.contains("╯"));
    assert!(text.contains("❯ reply"));
    assert!(
        !text.contains("describe a task"),
        "the peek box replaces the input"
    );
    assert!(text.contains("enter to open · space to close · ctrl+x to remove"));
    assert!(text.contains("Run cargo test and tell me which"), "{text}");
    let merged = text
        .lines()
        .position(|l| l.contains("#12 Newer change"))
        .unwrap();
    let open = text
        .lines()
        .position(|l| l.contains("#9 Older change"))
        .unwrap();
    assert!(merged < open, "newest first");
    assert!(
        text.lines().nth(merged).unwrap().contains("merged │"),
        "padded like Claude Code"
    );
    let buf = rendered(&a, 60, 24);
    let (_, top) = find(&buf, "╭");
    let (x, y) = find_below(&buf, "cargo test", top);
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    let (x, y) = find(&buf, "#12");
    assert_eq!(buf[(x, y)].fg, Color::Rgb(0xaf, 0x87, 0xff), "merged");
    let (x, y) = find(&buf, "#9 ");
    assert_eq!(
        buf[(x, y)].fg,
        Color::Rgb(0xff, 0xc1, 0x07),
        "failing checks"
    );

    a.peek = false;
    a.help = true;
    let text = screen(&a, 100, 24);
    assert!(text.contains("ctrl+r to rename"));
    assert!(text.contains("opt+↑/↓ to jump groups"));
    assert!(text.contains("ctrl+s to switch views"));
    assert!(!text.contains("? for shortcuts"));
}

#[test]
fn a_long_list_keeps_the_selection_mid_screen() {
    let mut a = app();
    a.snap.sessions.extend((0..40).map(|i| {
        sess(
            "laptop",
            &format!("w-{i:02}"),
            SessionState::Working,
            1000 + i,
            "",
        )
    }));
    a.set_snapshot(a.snap.clone());
    a.page = 5;
    let now = Instant::now();
    for _ in 0..30 {
        a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), now);
    }
    let text = screen(&a, 100, 24);
    let lines: Vec<&str> = text.lines().collect();
    let sel = lines.iter().position(|l| l.starts_with('❯')).unwrap();
    assert!((8..=16).contains(&sel), "row {sel}\n{text}");
}

#[test]
fn input_picks_the_placement_and_offline_machines_are_noted() {
    let mut a = app();
    a.input.set("fix it @mini-1");
    let text = screen(&a, 100, 24);
    assert!(text.contains("New sessions: on mini-1"));
    assert!(text.contains("❯ fix it @mini-1"));
    a.connected = false;
    assert!(screen(&a, 100, 24).contains("reconnecting…"));
}

#[test]
fn ctrl_c_clears_the_prompt_then_needs_a_second_press_to_quit() {
    use super::app::Action;
    let mut a = app();
    let now = Instant::now();
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    a.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE), now);
    assert!(matches!(a.handle_key(ctrl_c, now), Action::None));
    assert!(a.input.is_empty(), "typed text is cleared first");
    assert!(matches!(a.handle_key(ctrl_c, now), Action::None));
    assert_eq!(
        a.status_now(now).map(|s| s.text.as_str()),
        Some("Press Ctrl-C again to exit")
    );
    assert!(matches!(a.handle_key(ctrl_c, now), Action::Quit));
    let later = now + std::time::Duration::from_secs(5);
    let mut b = app();
    b.handle_key(ctrl_c, now);
    assert!(
        matches!(b.handle_key(ctrl_c, later), Action::None),
        "a late second press only arms again"
    );
}

#[test]
fn a_long_quick_reply_wraps_inside_the_peek_box() {
    let mut a = app();
    a.peek = true;
    a.reply
        .set("please run the whole test suite again and tell me which ones still fail today");
    let text = screen(&a, 60, 24);
    assert!(
        text.contains("❯ please run the whole test suite again"),
        "{text}"
    );
    assert!(
        text.contains("still fail today"),
        "the end wraps onto its own line:\n{text}"
    );
}

#[test]
fn the_quick_replys_completions_show_in_the_peek_box_under_it() {
    let mut a = app();
    a.peek = true;
    a.reply.set("/compa");
    let text = screen(&a, 80, 24);
    let lines: Vec<&str> = text.lines().collect();
    let reply = lines.iter().position(|l| l.contains("❯ /compa")).unwrap();
    let pick = lines
        .iter()
        .position(|l| l.contains("❯ /compact"))
        .unwrap_or_else(|| panic!("{text}"));
    let bottom = lines.iter().position(|l| l.contains("╰")).unwrap();
    assert!(
        reply < pick && pick < bottom,
        "inside the box, under the reply:\n{text}"
    );
    assert!(lines[pick].starts_with("│"), "{text}");

    // A long list keeps the reply line on screen and says how many more there are.
    a.reply.set("/");
    let text = screen(&a, 80, 24);
    assert!(text.contains("❯ /"), "{text}");
    assert!(text.contains("more"), "{text}");
    assert!(text.contains("╰"), "{text}");
}

#[test]
fn the_mouse_hovers_selects_opens_and_scrolls() {
    use super::app::{Action, Pointer};
    use crossterm::event::{MouseButton, MouseEventKind};
    let size = ratatui::layout::Rect::new(0, 0, 120, 30);
    let mut a = app();
    let now = Instant::now();
    let buf = rendered(&a, 120, 30);
    let (_, y) = find(&buf, "api refactor");
    let row = super::ui::hit(&a, size, now, NOW).at(10, y);
    assert_eq!(row, Pointer::Row(RowId::session("laptop-api refactor")));

    // Hovering shades the row; leaving the list clears it.
    a.handle_mouse(MouseEventKind::Moved, row.clone(), now);
    assert_eq!(
        rendered(&a, 120, 30)[(10, y)].bg,
        Color::Rgb(0x30, 0x30, 0x30)
    );
    a.handle_mouse(
        MouseEventKind::Moved,
        super::ui::hit(&a, size, now, NOW).at(10, 0),
        now,
    );
    assert_eq!(a.hover, None);

    // One click on a row selects and opens it.
    let down = MouseEventKind::Down(MouseButton::Left);
    assert_ne!(a.selected, Some(RowId::session("laptop-api refactor")));
    assert!(
        matches!(a.handle_mouse(down, row, now), Action::Attach(s) if s.info.name == "api refactor")
    );
    assert_eq!(a.selected, Some(RowId::session("laptop-api refactor")));

    // The wheel moves the cursor.
    a.handle_mouse(MouseEventKind::ScrollDown, Pointer::Nothing, now);
    assert_eq!(
        a.selected,
        Some(RowId::session("mini-1-mac studio speedup"))
    );

    // A click on a PR number opens its link.
    let buf = rendered(&a, 120, 30);
    let (x, y) = find(&buf, "#3771");
    let mut with_url = fleet();
    with_url.sessions[0].info.prs[0].url = "https://example.com/pr/3771".into();
    a.set_snapshot(with_url);
    assert_eq!(
        a.handle_mouse(down, super::ui::hit(&a, size, now, NOW).at(x + 1, y), now),
        Action::OpenUrl("https://example.com/pr/3771".into())
    );
    // Blank lines between groups are not rows.
    let (_, working) = find(&buf, "Working");
    assert_eq!(
        super::ui::hit(&a, size, now, NOW).at(10, working - 1),
        Pointer::Nothing
    );
}

#[test]
fn suggestion_rows_are_not_list_rows_for_the_mouse_or_page_keys() {
    use super::app::Pointer;
    let mut a = app();
    let full = super::ui::hit(
        &a,
        ratatui::layout::Rect::new(0, 0, 120, 30),
        Instant::now(),
        NOW,
    )
    .list_rows();
    a.input.set("@");
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let mut hit = None;
    term.draw(|f| hit = Some(render(f, &a, Instant::now(), NOW)))
        .unwrap();
    let hit = hit.unwrap();
    let (_, y) = find(term.backend().buffer(), "  ❯ ");
    assert_eq!(hit.at(10, y), Pointer::Nothing);
    assert!(hit.list_rows() < full);
}

#[test]
fn ctrl_r_puts_the_terminal_cursor_at_the_end_of_the_name_being_renamed() {
    let now = Instant::now();
    let mut a = app();
    a.select(&RowId::session("laptop-api refactor"));
    a.handle_key(
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        now,
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| {
        render(f, &a, now, NOW);
    })
    .unwrap();
    let (x, y) = find(term.backend().buffer(), "api refactor");
    let cursor = term.get_cursor_position().unwrap();
    assert_eq!((cursor.x, cursor.y), (x + "api refactor".len() as u16, y));
    // Moving the cursor inside the name moves the terminal cursor with it.
    a.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), now);
    term.draw(|f| {
        render(f, &a, now, NOW);
    })
    .unwrap();
    let cursor = term.get_cursor_position().unwrap();
    assert_eq!((cursor.x, cursor.y), (x + "api refacto".len() as u16, y));
}

#[test]
fn a_start_answer_offers_its_row_only_when_it_is_that_session() {
    use crate::fleet::proto::CommandResult;
    let row = |sid: &str| SessionInfo {
        session_id: sid.into(),
        job_id: "abcd1234".into(),
        ..Default::default()
    };
    let msg = |sid: Option<&str>, session: SessionInfo| {
        let res = CommandResult {
            ok: true,
            job_id: Some("abcd1234".into()),
            session_id: sid.map(str::to_owned),
            session: Some(session),
            ..Default::default()
        };
        match super::started_msg("v1-1".into(), Ok(("m".into(), res)), true) {
            super::Msg::Started { new, error, .. } => {
                assert!(!error);
                new.unwrap().row
            }
            _ => panic!("not a start answer"),
        }
    };
    assert!(msg(Some("s1"), row("s1")).is_some());
    assert!(msg(None, row("s1")).is_some());
    assert!(
        msg(Some("s1"), row("s2")).is_none(),
        "another session's row"
    );
    let mut other_job = row("s1");
    other_job.job_id = "ffff0000".into();
    assert!(msg(Some("s1"), other_job).is_none(), "another job's row");
}

fn opening_screen(app: &App, s: &FleetSession, w: &super::relay::Waiting) -> String {
    let (width, height) = (100, 24);
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| super::ui::render_opening(f, app, s, w))
        .unwrap();
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_opening_screen_shows_what_is_known_and_how_the_opening_goes() {
    use super::relay::{Phase, Waiting};
    use std::time::Duration;
    let a = app();
    let mut s = a.snap.sessions[0].clone();
    s.info.cwd = "/r/app".into();
    let quick = Waiting {
        since: Duration::from_millis(300),
        phase: Phase::Connecting,
    };
    let got = opening_screen(&a, &s, &quick);
    for want in [
        "SSE:RVRoutes",
        "laptop · /r/app",
        "Needs input",
        "Do you approve the design?",
        "#3771",
        "Connecting to laptop…",
        "esc to go back",
    ] {
        assert!(got.contains(want), "{want:?} in\n{got}");
    }
    assert!(!got.contains("0s"), "no time before a second:\n{got}");
    let slow = Waiting {
        since: Duration::from_millis(3400),
        phase: Phase::Attaching,
    };
    let got = opening_screen(&a, &s, &slow);
    assert!(got.contains("Attaching on laptop… 3s"), "{got}");
    let fitting = Waiting {
        phase: Phase::Fitting,
        ..slow
    };
    assert!(opening_screen(&a, &s, &fitting).contains("Fitting it to this window…"));
}

#[test]
fn sessions_doing_nothing_list_apart_from_working_and_say_why() {
    use crate::fleet::proto::{Activity, ActivityKind};
    let act = |kind, label: &str, since_s: u64| {
        Some(Activity {
            kind,
            label: label.into(),
            since: Some(NOW - since_s * 1000),
            ..Default::default()
        })
    };
    let mut snap = fleet();
    snap.sessions.truncate(3);
    let mut bg = sess("laptop", "fan out", SessionState::Working, 600, "Reviewing");
    bg.info.status = Some(SessionStatus::Idle);
    bg.info.activity = act(ActivityKind::Background, "waiting on 2 subagents", 60);
    let mut parked = sess("laptop", "nightly check", SessionState::Working, 7200, "");
    parked.info.status = Some(SessionStatus::Idle);
    parked.info.activity = act(ActivityKind::Scheduled, "next wake-up daily 08:17", 300);
    let mut stalled = sess(
        "mini-1",
        "stalled",
        SessionState::Working,
        3600,
        "Ran the tests",
    );
    stalled.info.status = Some(SessionStatus::Idle);
    stalled.info.activity = act(ActivityKind::Idle, "idle", 1200);
    snap.sessions.extend([bg, parked, stalled]);
    let mut a = App::new(Some("laptop".into()));
    a.connected = true;
    a.set_snapshot(snap);
    let text = screen(&a, 120, 30);
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let at = |prefix: &str| {
        lines
            .iter()
            .position(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix:?} in\n{text}"))
    };
    assert!(text.contains("1 awaiting input · 3 working · 1 idle · 0 completed · 1 scheduled"));
    assert!(lines
        .iter()
        .any(|l| l.contains("fan out") && l.contains("waiting on 2 subagents · Reviewing")));
    assert!(at("Idle") > at("Working"));
    assert!(lines[at("Idle") + 1].starts_with("◦ stalled"));
    assert!(lines[at("Idle") + 1].contains("idle · Ran the tests"));
    assert!(lines[at("Idle") + 1].ends_with("20m"));
    assert!(at("Scheduled") > at("Idle"));
    assert!(lines[at("Scheduled") + 1].starts_with("↻ nightly check"));
    assert!(lines[at("Scheduled") + 1].contains("next wake-up daily 08:17"));
}

// Claude Code profiles.

use super::app::Action;
use super::model::{filter_snapshot, profile_filter_in, ProfileFilter};
use crate::fleet::proto::{capability, server_capability, ProfileInfo};

fn only(id: &str) -> ProfileFilter {
    ProfileFilter::Only(id.into())
}

fn in_profile(mut s: FleetSession, id: &str, label: &str) -> FleetSession {
    s.info.profile = Some(id.into());
    s.info.profile_label = Some(label.into());
    s
}

/// Two machines; `laptop` serves the personal and work profiles, `mini-1` is an old agent
/// whose sessions carry no profile.
fn profiled_fleet() -> Snapshot {
    let mut laptop = machine("laptop", "laptop.local", true);
    laptop.capabilities = vec![capability::PROFILES.into()];
    laptop.profiles = vec![
        ProfileInfo {
            id: "claude-personal".into(),
            label: "Personal".into(),
            default: true,
            pooled: true,
            ..ProfileInfo::default()
        },
        ProfileInfo {
            id: "claude-work".into(),
            label: "Work".into(),
            pooled: false,
            ..ProfileInfo::default()
        },
    ];
    Snapshot {
        machines: vec![laptop, machine("mini-1", "mini-1.local", true)],
        server_capabilities: vec![],
        assistant: None,
        sessions: vec![
            in_profile(
                sess(
                    "laptop",
                    "home-chores",
                    SessionState::Blocked,
                    60,
                    "Pick one",
                ),
                "claude-personal",
                "Personal",
            ),
            in_profile(
                sess(
                    "laptop",
                    "work-ticket",
                    SessionState::Working,
                    120,
                    "Testing",
                ),
                "claude-work",
                "Work",
            ),
            sess("mini-1", "old-agent", SessionState::Working, 30, "Building"),
        ],
    }
}

/// The view behind a server that forwards a dispatch's profile.
fn profiled_app(filter: ProfileFilter) -> App {
    let mut a = App::new(Some("laptop".into()));
    a.connected = true;
    a.profile = filter;
    let mut snap = profiled_fleet();
    snap.server_capabilities = vec![server_capability::PROFILES.into()];
    a.set_snapshot(snap);
    a
}

fn shown(a: &App) -> Vec<String> {
    let mut names: Vec<String> = a
        .entries()
        .into_iter()
        .filter_map(|e| match e {
            super::model::Entry::Session(i) => Some(a.snap.sessions[i].info.name.clone()),
            _ => None,
        })
        .collect();
    names.sort();
    names
}

#[test]
fn env_dir_variants_resolve_to_the_same_id() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let dir = home.join(".claude-x");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join("sub")).unwrap();
    let link = tmp.path().join("linked");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let f = |env: &str, cwd: &std::path::Path| {
        profile_filter_in(Some(std::ffi::OsStr::new(env)), None, false, &home, cwd)
    };
    let abs = dir.to_string_lossy().into_owned();
    for (env, cwd) in [
        ("~/.claude-x/", tmp.path()),
        ("~/.claude-x", tmp.path()),
        (abs.as_str(), tmp.path()),
        (&format!("{abs}/"), tmp.path()),
        (".claude-x", home.as_path()),
        ("./sub/../.claude-x/", home.as_path()),
        ("linked", tmp.path()),
        (&link.to_string_lossy(), home.as_path()),
    ] {
        assert_eq!(f(env, cwd), only("claude-x"), "{env} in {}", cwd.display());
    }
    // `~/.claude` is the default profile, however it is written.
    for env in ["~/.claude", "~/.claude/", "./.claude"] {
        assert_eq!(f(env, &home), only("default"), "{env}");
    }
    // A folder that isn't there (yet) still names its profile.
    assert_eq!(f("~/.claude-gone/", tmp.path()), only("claude-gone"));
    // Flags win over the environment.
    let env = Some(std::ffi::OsStr::new("~/.claude-x"));
    assert_eq!(
        profile_filter_in(env, Some("claude-work"), false, &home, &home),
        only("claude-work")
    );
    assert_eq!(
        profile_filter_in(env, None, true, &home, &home),
        ProfileFilter::All
    );
}

#[test]
fn unset_env_shows_all() {
    let home = std::path::Path::new("/nonexistent/home");
    assert_eq!(
        profile_filter_in(None, None, false, home, home),
        ProfileFilter::All
    );
    assert_eq!(
        profile_filter_in(Some(std::ffi::OsStr::new("")), None, false, home, home),
        ProfileFilter::All,
        "an empty CLAUDE_CONFIG_DIR is unset"
    );
    let a = profiled_app(ProfileFilter::All);
    assert_eq!(shown(&a), ["home-chores", "old-agent", "work-ticket"]);
    assert!(screen(&a, 120, 20).contains("All profiles"));
}

#[test]
fn p_cycles_all_then_each_profile() {
    let mut a = profiled_app(ProfileFilter::All);
    let now = Instant::now();
    let p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE);
    a.handle_key(p, now);
    assert_eq!(a.profile, only("claude-personal"));
    assert!(screen(&a, 120, 20).contains("Personal ▾"));
    a.handle_key(p, now);
    assert_eq!(a.profile, only("claude-work"));
    assert!(screen(&a, 120, 20).contains("Work ▾"));
    a.handle_key(p, now);
    assert_eq!(a.profile, ProfileFilter::All);
    assert!(a.input.is_empty(), "p switched, it didn't type");
    // While typing a prompt, p is a letter.
    a.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), now);
    a.handle_key(p, now);
    assert_eq!(
        (a.input.text.as_str(), &a.profile),
        ("ap", &ProfileFilter::All)
    );
    // A filter naming a profile the fleet doesn't list yet (from `CLAUDE_CONFIG_DIR`) is shown
    // and cycles on from its place; once left, only the profiles the fleet knows remain.
    let mut a = profiled_app(only("claude-new"));
    assert!(screen(&a, 120, 20).contains("New ▾"));
    for want in [
        only("claude-personal"),
        only("claude-work"),
        ProfileFilter::All,
        only("claude-personal"),
    ] {
        a.handle_key(p, now);
        assert_eq!(a.profile, want);
    }
}

#[test]
fn profileless_sessions_show_in_every_filter() {
    for (filter, want) in [
        (
            ProfileFilter::All,
            vec!["home-chores", "old-agent", "work-ticket"],
        ),
        (only("claude-work"), vec!["old-agent", "work-ticket"]),
        (only("claude-personal"), vec!["home-chores", "old-agent"]),
        (only("claude-none"), vec!["old-agent"]),
    ] {
        let a = profiled_app(filter.clone());
        assert_eq!(shown(&a), want, "{filter:?}");
    }
    // Counts follow the filter, the profile-less session included.
    let work = screen(&profiled_app(only("claude-work")), 120, 20);
    assert!(work.contains("0 awaiting input · 2 working"), "{work}");
    // In All, rows name their profile; one without says `?`.
    let all = screen(&profiled_app(ProfileFilter::All), 120, 20);
    assert!(all.contains("laptop · Work"), "{all}");
    assert!(all.contains("mini-1 · ?"), "{all}");
    // A fleet of old agents only: no switcher, no tags, nothing breaks.
    let mut a = App::new(Some("laptop".into()));
    a.set_snapshot(fleet());
    assert!(a.profiles().is_empty());
    a.handle_key(
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE),
        Instant::now(),
    );
    assert_eq!(a.profile, ProfileFilter::All);
    let old = screen(&a, 120, 30);
    assert!(
        !old.contains("All profiles") && !old.contains(" · ?"),
        "{old}"
    );
}

#[test]
fn dispatch_carries_the_filters_profile() {
    let now = Instant::now();
    let start = |a: &mut App, text: &str| {
        for c in text.chars() {
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
        }
        match a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now) {
            Action::Dispatch { profile, .. } => profile,
            other => panic!("{other:?}"),
        }
    };
    let mut a = profiled_app(only("claude-work"));
    assert_eq!(start(&mut a, "fix it @laptop"), Some("claude-work".into()));
    // A machine without the `profiles` capability starts in its own default.
    assert_eq!(start(&mut a, "fix it @mini-1"), None);
    // Placed by the server: only profile-capable machines take it.
    assert_eq!(start(&mut a, "fix it"), Some("claude-work".into()));
    let mut a = profiled_app(ProfileFilter::All);
    assert_eq!(
        start(&mut a, "fix it @laptop"),
        None,
        "All: the machine's default"
    );
}

#[test]
fn an_old_server_never_gets_a_dispatch_profile() {
    let now = Instant::now();
    let mut a = profiled_app(only("claude-work"));
    // A server that would drop `profile` and start the session in the default profile.
    let mut snap = a.snap.clone();
    snap.server_capabilities.clear();
    a.set_snapshot(snap);
    assert!(!a.server_profiles());
    for c in "fix it @laptop".chars() {
        a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
    }
    match a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now) {
        Action::Dispatch { profile, .. } => assert_eq!(profile, None),
        other => panic!("{other:?}"),
    }
}

#[test]
fn attach_prefers_the_sessions_command() {
    let snap = profiled_fleet();
    let m = &snap.machines[0];
    let mut s = snap.sessions[1].clone();
    s.info.attach_cmd = Some("env CLAUDE_CONFIG_DIR=/p/.claude-work claude".into());
    assert_eq!(
        super::attach_claude(&s, m),
        "env CLAUDE_CONFIG_DIR=/p/.claude-work claude"
    );
    // An old agent's session: the machine's command.
    s.info.attach_cmd = None;
    assert_eq!(super::attach_claude(&s, m), "claude");
    s.info.attach_cmd = Some("  ".into());
    assert_eq!(super::attach_claude(&s, m), "claude");
    let mut bare = m.clone();
    bare.claude_cmd = None;
    assert_eq!(super::attach_claude(&s, &bare), "claude");
}

#[test]
fn json_output_honours_the_filter() {
    let names =
        |s: &Snapshot| -> Vec<String> { s.sessions.iter().map(|s| s.info.name.clone()).collect() };
    let snap = profiled_fleet();
    assert_eq!(filter_snapshot(snap.clone(), &ProfileFilter::All), snap);
    let work = filter_snapshot(snap.clone(), &only("claude-work"));
    assert_eq!(names(&work), ["work-ticket", "old-agent"]);
    assert_eq!(work.machines, snap.machines, "machines are all kept");
}

#[test]
fn the_pool_line_shows_for_pooled_or_unknown_profiles() {
    let pooled = |f: ProfileFilter| profiled_app(f).pool_shown();
    assert!(pooled(ProfileFilter::All), "All: as today");
    assert!(pooled(only("claude-personal")));
    assert!(!pooled(only("claude-work")), "no machine pools it");
    assert!(pooled(only("claude-unknown")), "unknown: as today");
    // Pooled on any machine is enough.
    let mut a = profiled_app(only("claude-work"));
    let mut snap = a.snap.clone();
    let mut other = snap.machines[0].clone();
    other.name = "mini-2".into();
    other.profiles[1].pooled = true;
    snap.machines.push(other);
    a.set_snapshot(snap);
    assert!(a.pool_shown());
}
