//! The screen as text, from a fixed fleet.

use std::time::{Duration, Instant};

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

mod allow;
mod flags;
mod news;
mod upgrade;

const NOW: u64 = 1_800_000_000_000;

fn machine(name: &str, host: &str, online: bool) -> MachineInfo {
    MachineInfo {
        update: None,
        ssh_open: None,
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
        capacity: None,
        role: None,
        location: None,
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
        offline_since: None,
        placement: None,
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
▝▜██████▀  New sessions: any machine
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
    assert!(text.contains("on mini-1 (@mention)"));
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
        match super::started_msg("v1-1".into(), Ok(("m".into(), res, None)), true) {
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

#[test]
fn a_start_says_where_it_went_and_why() {
    use crate::fleet::proto::{CommandResult, Placement};
    let res = CommandResult {
        ok: true,
        job_id: Some("abcd1234".into()),
        session_id: Some("s1".into()),
        session: Some(SessionInfo {
            session_id: "s1".into(),
            job_id: "abcd1234".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let text = |p: Option<Placement>| match super::started_msg(
        "v1-1".into(),
        Ok(("mini-a".into(), res.clone(), p)),
        false,
    ) {
        super::Msg::Started { text, new, .. } => (text, new.unwrap().row.unwrap().placement),
        _ => panic!("not a start answer"),
    };
    assert_eq!(text(None).0, "started on mini-a", "an older server");
    let p = Placement {
        machine: "mini-a".into(),
        summary: "mini-a: least loaded · busy 6/12".into(),
        ..Default::default()
    };
    let (t, row) = text(Some(p.clone()));
    assert_eq!(t, "started on mini-a: least loaded · busy 6/12");
    assert_eq!(row, Some(p.clone()), "the row carries it for its details");
    let warned = Placement {
        warning: Some("mini-a is over capacity (busy 14/12): started anyway".into()),
        ..p
    };
    assert_eq!(
        text(Some(warned)).0,
        "started on mini-a: least loaded · busy 6/12 (warning: mini-a is over capacity (busy 14/12): started anyway)"
    );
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
    assert!(lines[at("Idle") + 1].contains("  Ran the tests  "));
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
        offline_sessions: Vec::new(),
        owner_active: false,
        ssh_sessions: Vec::new(),
        start_on: None,
        update_problem: None,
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
fn a_machine_that_does_not_serve_the_profile_is_flagged_before_enter() {
    let now = Instant::now();
    let mut a = profiled_app(only("claude-work"));
    let mut snap = a.snap.clone();
    snap.machines[1].capabilities = vec![capability::PROFILES.into()];
    snap.machines[1].profiles = vec![ProfileInfo {
        id: "default".into(),
        label: "Default".into(),
        default: true,
        ..ProfileInfo::default()
    }];
    a.set_snapshot(snap);
    let typed = |a: &mut App, text: &str| {
        a.input.clear();
        for c in text.chars() {
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
        }
    };
    typed(&mut a, "fix it @mini-1");
    let w = a.placement_warning().unwrap();
    assert!(w.contains("mini-1 doesn't serve profile Work"), "{w}");
    let shown = screen(&a, 140, 30);
    assert!(
        shown.contains("mini-1 doesn't serve profile Work"),
        "{shown}"
    );
    // A machine serving it, or All profiles (the machine's default): nothing to say.
    typed(&mut a, "fix it @laptop");
    assert_eq!(a.placement_warning(), None);
    let shown = screen(&a, 140, 30);
    assert!(shown.contains("enter to create"), "{shown}");
    let mut all = profiled_app(ProfileFilter::All);
    all.set_snapshot(a.snap.clone());
    typed(&mut all, "fix it @mini-1");
    assert_eq!(all.placement_warning(), None);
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
fn a_pasted_image_goes_through_the_fleet_server_before_the_machines_own_ssh() {
    use super::relay::ImageRoute;
    use std::path::Path;
    let exe = Path::new("/Users/me/bin/pooltime");
    let mut m = machine("mini-1", "mini-1", true);
    m.capabilities = vec![capability::SSH.into()];
    let server = [server_capability::SSH.to_string()];
    let direct = ImageRoute::Direct {
        mux: super::relay::ssh_mux_opts(),
        target: "x@mini-1".into(),
    };
    let fleet = ImageRoute::Fleet {
        exe: exe.into(),
        machine: "mini-1".into(),
    };
    assert_eq!(
        super::image_routes(&server, &m, exe),
        [fleet.clone(), direct.clone()]
    );
    // An older server, or no binary to run: the machine's own target, as before.
    assert_eq!(
        super::image_routes(&[], &m, exe),
        std::slice::from_ref(&direct)
    );
    assert_eq!(super::image_routes(&server, &m, Path::new("")), [direct]);
    m.ssh = None;
    assert_eq!(super::image_routes(&server, &m, exe), [fleet]);
}

#[test]
fn remote_launch_prefers_attach_then_ssh() {
    use super::relay;
    use std::path::Path;
    let exe = Path::new("/Users/me/bin/pooltime");
    let mut m = machine("mini-1", "mini-1", true);
    m.capabilities = vec![capability::ATTACH.into()];
    let mut s = sess("mini-1", "job-1", SessionState::Done, 60, "");
    s.info.session_id = "s-1".into();
    s.info.cwd = "/Users/me/app".into();
    let server = [server_capability::ATTACH.to_string()];
    let older_server: [String; 0] = [];
    // The machine reports `attach`: through the fleet server, ssh target or not.
    let attach: Vec<String> = [
        "/Users/me/bin/pooltime",
        "view",
        "attach-pty",
        "--machine=mini-1",
        "--session=s-1",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(
        super::remote_launch(&server, &m, &s, false, exe),
        Ok(attach.clone())
    );
    let mut no_ssh = m.clone();
    no_ssh.ssh = None;
    assert_eq!(
        super::remote_launch(&server, &no_ssh, &s, false, exe),
        Ok(attach)
    );
    // A session id that is not plain never reaches the helper's command line.
    let mut odd = s.clone();
    odd.info.session_id = "s 1".into();
    assert!(super::remote_launch(&server, &m, &odd, false, exe).is_err());
    // An older agent: ssh, as before.
    m.capabilities.clear();
    let ssh = relay::ssh_argv(
        &relay::ssh_mux_opts(),
        "x@mini-1",
        "/Users/me/app",
        "claude",
        "job-1",
    )
    .unwrap();
    assert_eq!(
        super::remote_launch(&server, &m, &s, false, exe),
        Ok(ssh.clone())
    );
    // A newer agent behind an older fleet server (no attach relay there): ssh, as before.
    m.capabilities = vec![capability::ATTACH.into()];
    assert_eq!(
        super::remote_launch(&older_server, &m, &s, false, exe),
        Ok(ssh)
    );
    m.capabilities.clear();
    // Neither: the status says what to do.
    m.ssh = None;
    assert_eq!(
        super::remote_launch(&server, &m, &s, false, exe),
        Err("it reports no ssh target (pooltime agent set --ssh)")
    );
    // This machine's own session: run here, whatever it reports.
    m.capabilities = vec![capability::ATTACH.into()];
    assert_eq!(
        super::remote_launch(&server, &m, &s, true, exe),
        Ok(relay::local_argv("claude", "job-1").unwrap())
    );
    // A job id that is not plain is refused before anything else.
    s.info.job_id = "-x".into();
    assert_eq!(
        super::remote_launch(&server, &m, &s, false, exe),
        Err("its job id is not plain")
    );
}

#[test]
fn only_ssh_machines_are_warmed_and_closed_after_sleep() {
    use std::path::Path;
    let exe = Path::new("/Users/me/bin/pooltime");
    let mux = vec!["-o".to_string(), "ControlMaster=auto".to_string()];
    let mut attach = machine("mini-1", "mini-1", true);
    attach.capabilities = vec![capability::ATTACH.into()];
    let ssh = machine("mini-2", "mini-2", true);
    // Its Claude Code command is not plain: no spare, but its connection is still warmed.
    let mut odd = machine("mini-3", "mini-3", true);
    odd.claude_cmd = Some("claude; id".into());
    let offline = machine("mini-4", "mini-4", false);
    let here = machine("laptop", "laptop", true);
    let machines = [attach, ssh, odd, offline, here];
    let server = [server_capability::ATTACH.to_string()];
    let plan = super::warm_plan(&server, &machines, Some("laptop"), Some(exe), &mux);
    assert_eq!(plan.ssh, ["x@mini-2", "x@mini-3"]);
    let keys: Vec<&str> = plan.wants.iter().map(|w| w.key.as_str()).collect();
    assert_eq!(keys, ["attach\nmini-1", "x@mini-2\nclaude"]);
    // No shared connections: no ssh spares, the attach one still.
    let plan = super::warm_plan(&server, &machines, Some("laptop"), Some(exe), &[]);
    assert_eq!(plan.wants.len(), 1);
    // No path to the helper: the attach machine is warmed over ssh instead.
    let plan = super::warm_plan(&server, &machines, Some("laptop"), None, &mux);
    assert_eq!(plan.ssh, ["x@mini-1", "x@mini-2", "x@mini-3"]);
    // An older fleet server (no attach relay): the attach machine is warmed over ssh too.
    let plan = super::warm_plan(&[], &machines, Some("laptop"), Some(exe), &mux);
    assert_eq!(plan.ssh, ["x@mini-1", "x@mini-2", "x@mini-3"]);
    let keys: Vec<&str> = plan.wants.iter().map(|w| w.key.as_str()).collect();
    assert_eq!(keys, ["x@mini-1\nclaude", "x@mini-2\nclaude"]);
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

// ---- the assistant: list additions and Assistant mode ----

mod assistant {
    use std::collections::BTreeMap;

    use serde_json::{json, Value};

    use super::*;
    use crate::config::{Care, Level};
    use crate::fleet::proto::AssistantBrief;
    use crate::fleet::view::app::Action;
    use crate::fleet::view::assistant::{CardFetched, Fetched, Overview, ProjectRow, Scope};
    use crate::fleet::view::model::ViewMode;

    fn press(a: &mut App, code: KeyCode) -> Action {
        a.handle_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
    }

    fn ch(a: &mut App, c: char) -> Action {
        let mods = if c.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        a.handle_key(KeyEvent::new(KeyCode::Char(c), mods), Instant::now())
    }

    /// `code` pressed later on (each two seconds after the one before): past the guard that
    /// drops `tab` and `enter` right after the cursor moved by itself.
    fn later(a: &mut App, code: KeyCode) -> Action {
        thread_local!(static ON: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
        let secs = ON.get() + 2;
        ON.set(secs);
        a.handle_key(
            KeyEvent::new(code, KeyModifiers::NONE),
            Instant::now() + Duration::from_secs(secs),
        )
    }

    /// What the view sends once every hold is over.
    fn held_out(a: &mut App) -> Vec<Action> {
        a.assistant_tick(Instant::now() + Duration::from_secs(600))
    }

    /// `enter` on a page's decision: nothing goes at once, and the one answer it sends after
    /// the hold.
    fn send_held(a: &mut App) -> Action {
        assert_eq!(later(a, KeyCode::Enter), Action::None, "held first");
        let mut out = held_out(a);
        assert_eq!(out.len(), 1, "{out:?}");
        out.remove(0)
    }

    /// The answer `text` to item `id`, as it is sent.
    fn answer(id: i64, text: &str) -> Action {
        Action::AssistantAnswer {
            id,
            text: text.into(),
            force: false,
        }
    }

    /// The Assistant mode on the first project's page.
    fn paged(mut a: App) -> App {
        press(&mut a, KeyCode::Enter);
        assert!(a.assistant.on_page());
        a
    }

    /// From the first screen to the first project's page, and in to its first decision's card.
    fn to_card(a: &mut App) {
        assert_eq!(press(a, KeyCode::Enter), Action::None);
        assert!(a.assistant.on_page(), "enter opens the project");
        assert_eq!(press(a, KeyCode::Right), Action::None);
        assert!(a.assistant.card_open(), "→ opens the card");
    }

    /// In to the first item's card, whether it needs the owner or is to check.
    fn to_any_card(a: &mut App) {
        press(a, KeyCode::Enter);
        press(a, KeyCode::Right);
        if !a.assistant.card_open() {
            // The section folded: open it again, and in to its first item.
            press(a, KeyCode::Right);
            press(a, KeyCode::Down);
            press(a, KeyCode::Right);
        }
        assert!(a.assistant.card_open());
    }

    fn ctrl_n(a: &mut App) {
        a.handle_key(
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
            Instant::now(),
        );
    }

    fn ctrl_s(a: &mut App) {
        a.handle_key(
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            Instant::now(),
        );
    }

    fn brief(version: u64, needs_you: u32) -> AssistantBrief {
        AssistantBrief {
            version,
            needs_you,
            judging: vec![],
            paused: false,
            levels: BTreeMap::new(),
        }
    }

    /// The fleet with the assistant on, as only these tests can have it: a brief and the
    /// capability.
    fn on_app() -> App {
        let mut a = app();
        a.old_assistant = true;
        let mut snap = a.snap.clone();
        snap.server_capabilities = vec!["assistant".into()];
        snap.assistant = Some(brief(1, 2));
        a.set_snapshot(snap);
        a.assistant.clock = Some(NOW);
        a
    }

    fn with_brief(a: &mut App, f: impl FnOnce(&mut AssistantBrief)) {
        let mut snap = a.snap.clone();
        f(snap.assistant.as_mut().unwrap());
        a.set_snapshot(snap);
    }

    fn item(
        id: i64,
        session: &str,
        project: &str,
        name: &str,
        kind: &str,
        question: &str,
    ) -> Value {
        json!({
            "id": id, "profile": "default", "text_stored": true, "session_id": session,
            "machine": "laptop", "project": project, "name": name, "level": "shadow",
            "care": "normal", "kind": kind, "stall": "question", "question": question,
            "steps": [], "suggested_answers": [], "reply": null, "reason": "",
            "precedent": null, "confidence": null, "always_ask": false, "decision_key": null,
            "fingerprint": "f", "created_at": NOW - 12 * 60_000, "resolved_at": null,
            "resolution": null, "owner_text": null, "outcome": null
        })
    }

    fn overview(needs: Vec<Value>, check: Vec<Value>, handled: Vec<Value>) -> Overview {
        serde_json::from_value(json!({
            "enabled": true, "paused": false, "needs_you": needs, "to_check": check,
            "handled": handled, "judging": [],
            "budgets": [{"profile": "default", "used_share": 0.04, "allowance": 0.15,
                         "runs_today": 3, "cap": 100, "state": "ok"}],
            "rules_paths": {}
        }))
        .unwrap()
    }

    fn project(profile: &str, name: &str, level: &str, care: &str, figures: Value) -> ProjectRow {
        serde_json::from_value(json!({
            "profile": profile, "project": name, "level": level, "care": care,
            "explicit": true, "figures": figures, "suggestion": null, "sessions": 1
        }))
        .unwrap()
    }

    fn figures(f: Value) -> Value {
        let mut base = json!({
            "shadow_matched": 0, "shadow_differed": 0, "differed_always_ask": 0,
            "sent": 0, "kept": 0, "undone": 0, "wrong": 0
        });
        for (k, v) in f.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    fn load(a: &mut App, overview: Overview, projects: Vec<ProjectRow>) {
        let version = a.snap.assistant.as_ref().map_or(0, |b| b.version);
        a.assistant_loaded(Fetched {
            version,
            // Asked after anything was stored.
            seq: u64::MAX,
            profile: a.profile.id().map(str::to_owned),
            overview,
            projects: Some(projects),
        });
    }

    /// The Assistant mode with the sketches' kind of data.
    fn mode_app() -> App {
        let mut a = on_app();
        let ov = overview(
            vec![item(
                1,
                "laptop-SSE:RVRoutes",
                "shop-app",
                "checkout-v2",
                "held",
                "Deploy deletes 1,204 old orders: OK to run?",
            )],
            vec![item(
                2,
                "laptop-api refactor",
                "shop-site",
                "seo-fixes",
                "would_reply",
                "Fix the typos?",
            )],
            vec![],
        );
        let mut homelab = project(
            "default",
            "homelab",
            "safe",
            "relaxed",
            figures(json!({"sent": 11, "kept": 11})),
        );
        homelab.suggestion = serde_json::from_value(json!({"raise": "autopilot"})).unwrap();
        let shop = project(
            "default",
            "shop-app",
            "shadow",
            "strict",
            figures(json!({"shadow_matched": 18, "shadow_differed": 2})),
        );
        load(&mut a, ov, vec![shop, homelab]);
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::Assistant);
        a
    }

    fn lines_of(a: &App, w: u16, h: u16) -> Vec<String> {
        screen(a, w, h).lines().map(str::to_owned).collect()
    }

    /// What sending does, as it is said under the ticked answers, its lines as one; empty where
    /// nothing is said.
    fn act_line(a: &App, w: u16, h: u16) -> String {
        // Without what stands beside the page.
        let own = |l: String| {
            l.split('│')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_owned()
        };
        let lines: Vec<String> = lines_of(a, w, h).into_iter().map(own).collect();
        let key = |l: &&String| l.trim_start().starts_with("enter   ");
        let Some(at) = lines.iter().position(|l| key(&l)) else {
            return String::new();
        };
        let of = |l: &str| l.len() - l.trim_start().len();
        let text = lines[at].trim_start()[5..].trim_start().len();
        let col = lines[at].len() - text;
        let mut out = vec![lines[at].trim_start()[5..].trim().to_owned()];
        let more = lines[at + 1..].iter();
        out.extend(
            more.take_while(|l| !l.is_empty() && of(l) == col)
                .map(|l| l.trim().to_owned()),
        );
        out.join(" ")
    }

    /// What the footer says, or "Send anyway?" while that is asked under the answers.
    fn foot_of(lines: &[String]) -> String {
        let asked = lines.iter().rfind(|l| l.contains("n cancel"));
        asked.or(lines.last()).cloned().unwrap_or_default()
    }

    /// The line of Recent that is marked as the ask, and the only one that is.
    fn marked(lines: &[String]) -> usize {
        let all = (0..lines.len()).filter(|n| lines[*n].starts_with('?'));
        let all: Vec<usize> = all.collect();
        assert_eq!(all.len(), 1, "one ask is marked:\n{}", lines.join("\n"));
        // `▸` means a step.
        assert!(!lines[all[0]].contains('▸'));
        all[0]
    }

    fn row_with(lines: &[String], text: &str) -> usize {
        lines
            .iter()
            .position(|l| l.contains(text))
            .unwrap_or_else(|| panic!("{text:?} not on screen:\n{}", lines.join("\n")))
    }

    #[test]
    fn assistant_mode_hidden_without_server_capability() {
        let mut a = app();
        a.old_assistant = true;
        let mut seen = vec![a.mode];
        for _ in 0..3 {
            ctrl_s(&mut a);
            seen.push(a.mode);
        }
        assert_eq!(
            seen,
            [
                ViewMode::State,
                ViewMode::Folder,
                ViewMode::Machines,
                ViewMode::State
            ]
        );
        // A brief without the capability (or the capability without a brief) is still off.
        let mut snap = a.snap.clone();
        snap.assistant = Some(brief(1, 0));
        a.set_snapshot(snap);
        assert!(!a.assistant_on());
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::State);
        let mut snap = a.snap.clone();
        snap.assistant = None;
        snap.server_capabilities = vec!["assistant".into()];
        a.set_snapshot(snap);
        assert!(!a.assistant_on());
    }

    #[test]
    fn assistant_mode_offered_with_capability() {
        let mut a = on_app();
        assert!(a.assistant_on());
        // ctrl+s cycles the list modes only; the Assistant has its own key.
        let mut seen = vec![a.mode];
        for _ in 0..3 {
            ctrl_s(&mut a);
            seen.push(a.mode);
        }
        assert_eq!(
            seen,
            [
                ViewMode::State,
                ViewMode::Folder,
                ViewMode::Machines,
                ViewMode::State
            ]
        );
    }

    #[test]
    fn ctrl_n_opens_the_assistant_and_goes_back_where_it_was() {
        let mut a = on_app();
        ctrl_s(&mut a);
        assert_eq!(a.mode, ViewMode::Folder);
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::Assistant);
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::Folder, "ctrl+n goes back");
        ctrl_n(&mut a);
        ctrl_s(&mut a);
        assert_eq!(a.mode, ViewMode::Folder, "ctrl+s goes back too");
        ctrl_n(&mut a);
        a.handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            Instant::now(),
        );
        assert_eq!(a.mode, ViewMode::Folder, "and esc");
    }

    /// The Assistant was removed: whatever a server that still runs it says, the view asks it for
    /// nothing, shows what it shows without it, and `ctrl+n` changes nothing.
    #[test]
    fn an_older_servers_assistant_is_not_shown() {
        for (w, h) in [(120, 30), (49, 30)] {
            let (mut plain, mut a) = (app(), app());
            let mut snap = a.snap.clone();
            snap.server_capabilities = vec!["assistant".into(), "assistant_dialog".into()];
            snap.assistant = Some(AssistantBrief {
                levels: BTreeMap::from([("laptop-api refactor".to_owned(), Level::Autopilot)]),
                judging: vec!["laptop-api refactor".into()],
                paused: true,
                ..brief(4, 5)
            });
            a.set_snapshot(snap);
            assert!(a.assistant_wanted(Instant::now()).is_none());
            assert_eq!(rendered(&a, w, h), rendered(&plain, w, h));
            for _ in 0..3 {
                ctrl_n(&mut a);
                assert_ne!(a.mode, ViewMode::Assistant);
                assert_eq!(a.mode, plain.mode);
                assert!(a.status.is_none());
                assert_eq!(rendered(&a, w, h), rendered(&plain, w, h));
                ctrl_s(&mut a);
                ctrl_s(&mut plain);
            }
            // The table of keys, and what is typed.
            for a in [&mut a, &mut plain] {
                ch(a, '?');
                assert!(a.help);
            }
            let help = screen(&a, w, h);
            assert_eq!(help, screen(&plain, w, h));
            assert!(
                !help.contains("ctrl+n") && !help.contains("Assistant"),
                "{help}"
            );
            for a in [&mut a, &mut plain] {
                press(a, KeyCode::Esc);
                typed(a, "fix the build");
            }
            ctrl_n(&mut a);
            assert_eq!(rendered(&a, w, h), rendered(&plain, w, h));
        }
    }

    #[test]
    fn the_server_turning_the_assistant_off_leaves_its_mode() {
        let mut a = mode_app();
        let mut snap = a.snap.clone();
        snap.assistant = None;
        snap.server_capabilities.clear();
        a.set_snapshot(snap);
        assert_eq!(a.mode, ViewMode::State);
        assert!(a.assistant_wanted(Instant::now()).is_none());
    }

    fn third_line(a: &App) -> String {
        // (A short screen has no blank row above the header.)
        lines_of(a, 140, 12)[2].clone()
    }

    #[test]
    fn list_header_gains_need_you_clause_only_when_on_and_nonzero() {
        let off = third_line(&app());
        assert_eq!(
            off.trim(),
            "▝▝   ▝▝   1 awaiting input · 2 working · 8 completed"
        );
        // On, but nothing to say: the line is as before.
        let mut a = on_app();
        with_brief(&mut a, |b| b.needs_you = 0);
        assert_eq!(third_line(&a), off);
        // Needs-you alone, with the key that goes there.
        with_brief(&mut a, |b| b.needs_you = 3);
        assert_eq!(third_line(&a), format!("{off} · 3 need you · ctrl+n"));
        let buf = rendered(&a, 140, 12);
        let (x, y) = find(&buf, "3 need you");
        assert_eq!(buf[(x, y)].fg, Color::Rgb(0xff, 0xc1, 0x07), "amber");
        with_brief(&mut a, |b| b.needs_you = 1);
        assert_eq!(third_line(&a), format!("{off} · 1 needs you · ctrl+n"));
        // With handled items: both parts, with the clock time of `since`.
        a.assistant.since = NOW - 3600 * 1000;
        let handled: Vec<Value> = (10..17)
            .map(|i| item(i, "laptop-api refactor", "shop-app", "x", "handled", "q"))
            .collect();
        let needs = (1..4)
            .map(|i| item(i, "laptop-api refactor", "shop-app", "x", "held", "q"))
            .collect();
        load(&mut a, overview(needs, vec![], handled.clone()), vec![]);
        let offset = crate::analytics::local_offset(
            time::OffsetDateTime::from_unix_timestamp(((NOW - 3600 * 1000) / 1000) as i64).unwrap(),
        );
        let t = time::OffsetDateTime::from_unix_timestamp(((NOW - 3600 * 1000) / 1000) as i64)
            .unwrap()
            .to_offset(offset);
        let clock = format!("{:02}:{:02}", t.hour(), t.minute());
        assert_eq!(
            third_line(&a),
            format!("{off} · 3 need you · 7 handled since {clock} · ctrl+n")
        );
        // Handled alone.
        load(&mut a, overview(vec![], vec![], handled), vec![]);
        assert_eq!(third_line(&a), format!("{off} · 7 handled since {clock}"));
        // Paused says so, in amber.
        with_brief(&mut a, |b| b.paused = true);
        assert_eq!(
            third_line(&a),
            format!("{off} · 7 handled since {clock} · paused")
        );
        let buf = rendered(&a, 140, 12);
        let (x, y) = find(&buf, "paused");
        assert_eq!(buf[(x, y)].fg, Color::Rgb(0xff, 0xc1, 0x07));
    }

    #[test]
    fn judging_and_levels_show_on_rows_only_when_on() {
        let mut a = on_app();
        // s1 = "api refactor" (working), s2 = "mac studio speedup" (working), s3 = "old-0".
        with_brief(&mut a, |b| {
            b.judging = vec!["laptop-api refactor".into()];
            b.levels = BTreeMap::from([("mini-1-mac studio speedup".to_owned(), Level::Safe)]);
        });
        let lines = lines_of(&a, 120, 30);
        let s1 = &lines[row_with(&lines, "api refactor")];
        assert!(s1.contains("answering…"), "{s1}");
        assert!(!s1.contains("Running the backend tests"), "{s1}");
        let s2 = &lines[row_with(&lines, "mac studio speedup")];
        assert!(s2.contains("Writing ~/tmp/capture.py"), "{s2}");
        assert!(s2.ends_with("safe"), "level at the right edge: {s2}");
        let s3 = &lines[row_with(&lines, "old-0")];
        assert!(!s3.contains("answering") && !s3.ends_with("safe"), "{s3}");
        // The level is grey.
        let buf = rendered(&a, 120, 30);
        let (x, y) = find(&buf, "safe");
        assert_eq!(buf[(x, y)].fg, Color::Rgb(0x99, 0x99, 0x99));

        // Answered in the last 10 minutes says so; older ones don't.
        let mut recent = item(
            5,
            "mini-1-Docs: tidy README",
            "shop-app",
            "d",
            "handled",
            "q",
        );
        recent["created_at"] = json!(NOW - 2 * 60_000);
        let mut old = item(6, "laptop-flaky test hunt", "shop-app", "f", "handled", "q");
        old["created_at"] = json!(NOW - 11 * 60_000);
        load(&mut a, overview(vec![], vec![], vec![recent, old]), vec![]);
        let lines = lines_of(&a, 120, 30);
        let done = &lines[row_with(&lines, "Docs: tidy README")];
        assert!(
            done.contains("answered 2m ago · Tightened every compare-chart cell"),
            "the summary stays after it: {done}"
        );
        let flaky = &lines[row_with(&lines, "flaky test hunt")];
        assert!(flaky.contains("Gave up after 3 reruns"), "{flaky}");
    }

    #[test]
    fn the_assistant_mode_does_not_repeat_the_headers_clause() {
        let a = mode_app();
        let line = third_line(&a);
        assert!(!line.contains("need you"), "{line}");
        assert!(screen(&a, 140, 30).contains("Assistant · 1 decision in 1 project"));
    }

    #[test]
    fn a_session_that_needs_you_outside_needs_input_says_so_in_amber() {
        let mut a = on_app();
        let mut q = item(
            1,
            "laptop-api refactor",
            "shop-app",
            "api refactor",
            "held",
            "Drop the legacy endpoint too?",
        );
        q["kind"] = json!("held");
        load(&mut a, overview(vec![q], vec![], vec![]), vec![]);
        let lines = lines_of(&a, 120, 30);
        let row = &lines[row_with(&lines, "api refactor")];
        assert!(
            row.contains("needs you: Drop the legacy endpoint too?"),
            "{row}"
        );
        let buf = rendered(&a, 120, 30);
        let (x, y) = find(&buf, "needs you: Drop");
        assert_eq!(buf[(x, y)].fg, Color::Rgb(0xff, 0xc1, 0x07));
        // A session already under Needs input keeps its own words.
        let mut b = on_app();
        let q = item(
            1,
            "laptop-SSE:RVRoutes",
            "shop-app",
            "x",
            "held",
            "Other words?",
        );
        load(&mut b, overview(vec![q], vec![], vec![]), vec![]);
        let text = screen(&b, 120, 30);
        assert!(!text.contains("needs you: Other words?"), "{text}");
    }

    #[test]
    fn the_level_column_gives_way_to_a_needs_input_summary_that_would_fit() {
        // 73 characters: whole without the level column, cut with it.
        let ask = "Approve the retention migration? It deletes 1,204 orders older than 2 yrs";
        assert_eq!(ask.chars().count(), 73);
        let mut a = on_app();
        let mut snap = a.snap.clone();
        snap.sessions[0].info.needs = Some(ask.into());
        a.set_snapshot(snap);
        with_brief(&mut a, |b| {
            b.levels = BTreeMap::from([("mini-1-mac studio speedup".to_owned(), Level::Safe)]);
        });
        let lines = lines_of(&a, 120, 30);
        assert!(
            lines[row_with(&lines, "SSE:RVRoutes")].contains(ask),
            "{lines:#?}"
        );
        assert!(!lines[row_with(&lines, "mac studio speedup")].ends_with("safe"));
        // Wide enough for both: the level shows.
        let lines = lines_of(&a, 140, 30);
        assert!(lines[row_with(&lines, "SSE:RVRoutes")].contains(ask));
        assert!(lines[row_with(&lines, "mac studio speedup")].ends_with("safe"));
    }

    #[test]
    fn with_no_brief_or_no_capability_the_list_renders_exactly_as_before() {
        let plain = rendered(&app(), 120, 30);
        // The existing list render, cell for cell, whatever the assistant data says.
        let mut a = app();
        a.old_assistant = true;
        let mut snap = a.snap.clone();
        snap.assistant = Some(AssistantBrief {
            levels: BTreeMap::from([("laptop-api refactor".to_owned(), Level::Autopilot)]),
            judging: vec!["laptop-api refactor".into()],
            ..brief(4, 5)
        });
        a.set_snapshot(snap);
        assert_eq!(
            rendered(&a, 120, 30),
            plain,
            "a brief without the capability"
        );
        let mut snap = a.snap.clone();
        snap.assistant = None;
        snap.server_capabilities = vec!["assistant".into()];
        a.set_snapshot(snap);
        assert_eq!(
            rendered(&a, 120, 30),
            plain,
            "the capability without a brief"
        );
        assert!(
            a.assistant_wanted(Instant::now()).is_none(),
            "no request when off"
        );
        assert_eq!(screen(&app(), 120, 30), screen(&a, 120, 30));
    }

    #[test]
    fn needs_you_first_then_to_check_then_projects() {
        let a = mode_app();
        let lines = lines_of(&a, 120, 30);
        // The projects that need the owner, then the others.
        let needs = row_with(&lines, "Needs you");
        let quiet = row_with(&lines, "Nothing needs you");
        let shop = row_with(&lines, "❯ shop-app");
        assert!(needs < shop && shop < quiet, "{lines:#?}");
        // One line per project: its decisions, level and longest wait; the first decision
        // under the cursor's.
        assert!(
            lines[shop].contains("1 decision")
                && lines[shop].contains("shadow · strict")
                && lines[shop].trim_end().ends_with("12m"),
            "{}",
            lines[shop]
        );
        assert_eq!(
            lines[shop + 1].trim(),
            "Deploy deletes 1,204 old orders: OK to run?  no suggestion"
        );
        let site = row_with(&lines, "shop-site");
        assert!(site > quiet && lines[site].contains("1 to check"));
        // The header carries the count and the budget.
        let head = &lines[row_with(&lines, "Assistant ·")];
        assert!(head.contains("1 decision in 1 project"), "{head}");
        assert!(head.contains("budget 4% of 15% this week"), "{head}");
        // One total of what was handled, last: here there is none.
        assert!(!lines.iter().any(|l| l.contains("I handled")), "{lines:#?}");
    }

    #[test]
    fn needs_you_is_amber_and_its_rows_in_the_text_colour_while_to_check_is_grey() {
        let mut a = mode_app();
        let buf = rendered(&a, 120, 30);
        let amber = Color::Rgb(0xff, 0xc1, 0x07);
        let grey = Color::Rgb(0x99, 0x99, 0x99);
        let lavender = Color::Rgb(0xb1, 0xb9, 0xf9);
        assert_eq!(fg_at(&buf, "1 decision in").0, amber);
        assert_eq!(fg_at(&buf, "1 decision  ").0, amber);
        assert_eq!(fg_at(&buf, "Deploy deletes").0, grey, "the line under it");
        assert_eq!(fg_at(&buf, "shop-app").0, lavender, "under the cursor");
        assert_eq!(fg_at(&buf, "shop-site").0, Color::Reset);
        assert_eq!(fg_at(&buf, "1 to check").0, grey);
        // Nothing needs you: nothing is amber.
        load(&mut a, overview(vec![], vec![], vec![]), vec![]);
        let buf = rendered(&a, 120, 30);
        assert_eq!(fg_at(&buf, "nothing needs you").0, grey);
    }

    #[test]
    fn every_named_risk_is_red_in_plain_words_and_only_a_permission_is_neutral() {
        let risky = |reason: &str| {
            let mut v = item(
                1,
                "laptop-SSE:RVRoutes",
                "shop-app",
                "checkout-v2",
                "held",
                "Deploy deletes 1,204 old orders: OK to run?",
            );
            v["always_ask"] = json!(true);
            v["reason"] = json!(reason);
            let mut a = on_app();
            load(&mut a, overview(vec![v], vec![], vec![]), vec![]);
            ctrl_n(&mut a);
            // On its project's line, unless it says nothing there ("your call": every decision
            // is), then on its card.
            a
        };
        let red = Color::Rgb(0xe5, 0x53, 0x4b);
        for (reason, word) in [
            ("hard limit: destructive: it purges orders", "deletes data"),
            ("hard limit: money", "spends money"),
            ("hard limit: going public", "goes public"),
            ("hard limit: contacting people", "contacts someone"),
            ("hard limit: physical step: reboot", "physical step"),
            ("hard limit: secrets", "secrets"),
            ("hard limit: risky deploy", "risky deploy"),
            ("hard limit: direction", "your call"),
        ] {
            let mut a = risky(reason);
            let lines = lines_of(&a, 120, 30);
            let row = &lines[row_with(&lines, "❯ shop-app")];
            assert_eq!(
                row.contains(&format!("1 decision · {word}")),
                word != "your call",
                "{reason}: {row}"
            );
            if word != "your call" {
                assert_eq!(fg_at(&rendered(&a, 120, 30), word).0, red, "{reason}");
            }
            to_card(&mut a);
            assert_eq!(fg_at(&rendered(&a, 120, 30), word).0, red, "{reason}");
        }
        // A permission prompt, or a kind the server doesn't name: grey, not red.
        for reason in ["permission prompt", "hard limit: something new", ""] {
            let mut a = risky(reason);
            assert!(!screen(&a, 120, 30).contains("always asked"));
            to_card(&mut a);
            let buf = rendered(&a, 120, 30);
            let (fg, bold) = fg_at(&buf, "always asked");
            assert!(!bold && fg == GREY, "{reason}");
        }
        // Not always asked: no tag.
        let mut plain = mode_app();
        with_brief(&mut plain, |_| {});
        assert!(!screen(&plain, 120, 30).contains("always asked"));
    }

    #[test]
    fn the_projects_header_sits_over_its_columns_and_levels_sit_by_the_age() {
        let a = mode_app();
        let lines = lines_of(&a, 120, 30);
        let col = |l: &str, w: &str| {
            let at = l.find(w).unwrap_or_else(|| panic!("{w}: {l}"));
            l[..at].chars().count()
        };
        let head = &lines[row_with(&lines, " Needs you")];
        let shop = &lines[row_with(&lines, "❯ shop-app")];
        let home = &lines[row_with(&lines, "homelab")];
        assert_eq!(col(head, "level"), col(shop, "shadow"), "{head}\n{shop}");
        assert_eq!(col(head, "level"), col(home, "safe"), "{head}\n{home}");
        assert_eq!(col(head, "sessions"), col(shop, "0 "), "{head}\n{shop}");
        // The wait ends the line, under its heading.
        let wide = |l: &str| l.trim_end().chars().count();
        assert_eq!(wide(head), wide(shop));
    }

    #[test]
    fn the_footer_follows_the_row_under_the_cursor() {
        let mut a = mode_app();
        let foot = |a: &App| lines_of(a, 120, 30).pop().unwrap().trim().to_owned();
        assert_eq!(
            foot(&a),
            "enter open · ↑↓ move · l level · c care · P pause · ? keys · esc sessions"
        );
        to_project(&mut a, "homelab"); // a suggestion
        assert_eq!(
            foot(&a),
            "enter open · ↑↓ move · l level · c care · x dismiss the suggestion · P pause · ? keys · esc sessions"
        );
        // A page: the open decision's keys, a section's, a sent or would-be reply's.
        to_project(&mut a, "shop-site");
        press(&mut a, KeyCode::Enter);
        assert_eq!(
            foot(&a),
            "enter next project: shop-app · → show / hide · ↑↓ move · l level · c care · ← back · ? keys"
        );
        press(&mut a, KeyCode::Down);
        assert!(foot(&a).contains("k right · w wrong"), "{}", foot(&a));
        let a = paged(mode_app());
        assert_eq!(
            foot(&a),
            "space write · → card · o session · x off the list · ← back · ? keys"
        );
    }

    #[test]
    fn projects_show_level_care_figures_and_suggestion() {
        let mut a = mode_app();
        let lines = lines_of(&a, 120, 30);
        assert!(lines[row_with(&lines, "homelab")].contains("safe · relaxed · move to autopilot?"));
        assert!(lines[row_with(&lines, "❯ shop-app")].contains("shadow · strict"));
        // The figures a level is judged by show where it is set.
        ch(&mut a, 'l');
        let detail = a.assistant_picker_detail().expect("the picker").to_string();
        assert!(detail.contains("18 of 20 matched · 2 differed"), "{detail}");
    }

    #[test]
    fn l_cycles_project_level_and_c_cycles_care() {
        let set = |name: &str, level: Option<Level>, care: Option<Care>| Action::AssistantSetting {
            scope: Scope::Project {
                profile: "default".into(),
                project: name.into(),
            },
            level,
            care,
        };
        let mut a = mode_app();
        // On shop-app: l opens the picker on its level (the resolved one, shadow); one step
        // right and enter set safe.
        let act = pick(&mut a, 'l');
        assert_eq!(act, set("shop-app", Some(Level::Safe), None));
        // On homelab (safe, relaxed).
        to_project(&mut a, "homelab");
        let act = pick(&mut a, 'l');
        assert_eq!(act, set("homelab", Some(Level::Autopilot), None));
        let act = pick(&mut a, 'c');
        assert_eq!(act, set("homelab", None, Some(Care::Strict)));
        // On a page they are the page's project's.
        let mut a = paged(mode_app());
        let act = pick(&mut a, 'l');
        assert_eq!(act, set("shop-app", Some(Level::Safe), None));
        assert!(a.assistant.on_page());
        // The cycle wraps from autopilot to off.
        let mut b = mode_app();
        let mut level = Level::Shadow;
        let mut order = vec![];
        for _ in 0..5 {
            let Action::AssistantSetting {
                level: Some(next), ..
            } = pick(&mut b, 'l')
            else {
                panic!("l sets a level")
            };
            order.push(next);
            // Pretend the server confirmed it.
            let ov = b.assistant.overview.clone().unwrap();
            load(
                &mut b,
                ov,
                vec![
                    project(
                        "default",
                        "shop-app",
                        next.as_str(),
                        "strict",
                        figures(json!({})),
                    ),
                    project("default", "homelab", "safe", "relaxed", figures(json!({}))),
                ],
            );
            level = next;
        }
        assert_eq!(
            order,
            [
                Level::Safe,
                Level::Autopilot,
                Level::Off,
                Level::Watch,
                Level::Shadow
            ]
        );
        assert_eq!(level, Level::Shadow);
    }

    #[test]
    fn shift_l_sets_the_session_override_on_an_item() {
        let mut a = paged(mode_app());
        with_brief(&mut a, |b| {
            b.levels = BTreeMap::from([("laptop-SSE:RVRoutes".to_owned(), Level::Safe)]);
        });
        let act = pick(&mut a, 'L');
        assert_eq!(
            act,
            Action::AssistantSetting {
                scope: Scope::Session("laptop-SSE:RVRoutes".into()),
                level: Some(Level::Autopilot),
                care: None,
            }
        );
        // On the first screen there is no session to override: L is nothing there.
        press(&mut a, KeyCode::Esc);
        assert_eq!(ch(&mut a, 'L'), Action::None);
        assert!(a.assistant_picker_detail().is_none());
    }

    /// `project()` with what a newer server adds: the stored level and the profile's cap.
    fn capped(name: &str, level: &str, stored: Option<&str>, max: &str) -> ProjectRow {
        serde_json::from_value(json!({
            "profile": "default", "project": name, "level": level, "care": "normal",
            "explicit": stored.is_some(), "stored_level": stored, "max_level": max,
            "figures": figures(json!({})), "suggestion": null, "sessions": 1
        }))
        .unwrap()
    }

    /// `key` opens the footer's picker, one step right, `enter` sets it.
    fn pick(a: &mut App, key: char) -> Action {
        assert_eq!(ch(a, key), Action::None, "nothing is sent before enter");
        press(a, KeyCode::Right);
        press(a, KeyCode::Enter)
    }

    fn level_sent(a: &mut App, key: char) -> Option<Level> {
        match pick(a, key) {
            Action::AssistantSetting { level, .. } => level,
            _ => None,
        }
    }

    /// The Assistant mode on the shop-app item, its project as `row`.
    fn on_item_with(row: ProjectRow) -> App {
        let mut a = mode_app();
        let ov = a.assistant.overview.clone().unwrap();
        load(&mut a, ov, vec![row]);
        a
    }

    #[test]
    fn l_steps_from_the_stored_level_and_wraps_at_the_cap() {
        // At the cap: the next step wraps to off, never past the cap.
        let mut a = on_item_with(capped("shop-app", "safe", Some("safe"), "safe"));
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Off));
        // Stored above the cap (shown capped): it steps from what is stored, so it can come down.
        let mut a = on_item_with(capped("shop-app", "safe", Some("autopilot"), "safe"));
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Off));
        // Nothing stored: from the level in effect.
        let mut a = on_item_with(capped("shop-app", "watch", None, "autopilot"));
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Shadow));
        // Capped at off: nothing to step through, and it says why (not as an error).
        let mut a = on_item_with(capped("shop-app", "off", Some("safe"), "off"));
        assert_eq!(ch(&mut a, 'l'), Action::None);
        let status = a.status_now(Instant::now()).unwrap();
        assert!(!status.error, "{}", status.text);
        assert_eq!(
            status.text,
            "default is capped at off (max_level in the server's config)"
        );
        // A server that sends neither (older): as before, from the level shown.
        let mut a = on_item_with(project(
            "default",
            "shop-app",
            "shadow",
            "strict",
            figures(json!({})),
        ));
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Safe));
    }

    #[test]
    fn l_opens_a_footer_picker_that_sends_nothing_until_enter() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "safe"));
        assert_eq!(ch(&mut a, 'l'), Action::None);
        // Two footer lines: the values, then what the highlighted one does and where it is now.
        let mut lines = lines_of(&a, 140, 30);
        let detail = lines.pop().unwrap();
        let foot = lines.pop().unwrap();
        assert_eq!(
            foot.trim(),
            "shop-app level: off · watch · [shadow] · safe · autopilot (capped)  ←/→ choose · enter set · esc cancel"
        );
        assert_eq!(
            detail.trim(),
            "shadow: I read each one and show what I'd say. Nothing is sent. Now: shadow."
        );
        press(&mut a, KeyCode::Right);
        assert_eq!(
            lines_of(&a, 140, 30).pop().unwrap().trim(),
            "safe: I send low-risk replies myself and keep the rest for you. Now: shadow."
        );
        press(&mut a, KeyCode::Left);
        let buf = rendered(&a, 140, 30);
        let (x, y) = find(&buf, "autopilot (capped)");
        assert!(
            buf[(x, y)].modifier.contains(Modifier::DIM),
            "above the cap: dim"
        );
        // Right past the cap wraps to off; esc sends nothing.
        press(&mut a, KeyCode::Right);
        press(&mut a, KeyCode::Right);
        let mut lines = lines_of(&a, 140, 30);
        assert!(lines
            .pop()
            .unwrap()
            .starts_with("  off: I don't look at this project."));
        assert!(lines.pop().unwrap().contains("[off]"));
        assert_eq!(press(&mut a, KeyCode::Esc), Action::None);
        let lines = lines_of(&a, 140, 30);
        assert!(!lines[lines.len() - 2..]
            .iter()
            .any(|l| l.contains("level:")));
        assert_eq!(a.mode, ViewMode::Assistant, "esc closed only the picker");
        // Care: the same, its three values.
        ch(&mut a, 'c');
        let mut lines = lines_of(&a, 140, 30);
        assert_eq!(
            lines.pop().unwrap().trim(),
            "normal: I only answer from your rules or your own words, never a guess. Now: normal."
        );
        let foot = lines.pop().unwrap();
        assert!(
            foot.contains("shop-app care: strict · [normal] · relaxed"),
            "{foot}"
        );
        press(&mut a, KeyCode::Left);
        assert_eq!(
            press(&mut a, KeyCode::Enter),
            Action::AssistantSetting {
                scope: Scope::Project {
                    profile: "default".into(),
                    project: "shop-app".into()
                },
                level: None,
                care: Some(Care::Strict),
            }
        );
    }

    /// What a care does is read whole at every width; what is set now may be cut.
    #[test]
    fn the_care_line_fits_a_narrow_screen() {
        let strict =
            "strict: as normal, but only private steps you can undo, or ones a rule covers.";
        for (width, all) in [(80, false), (120, true)] {
            let mut a = mode_app();
            ch(&mut a, 'c');
            let mut line = String::new();
            for _ in 0..3 {
                press(&mut a, KeyCode::Right);
                line = lines_of(&a, width, 30).pop().unwrap();
                if line.contains("strict:") {
                    break;
                }
            }
            assert!(line.contains(strict), "{width}: {line}");
            assert_eq!(line.contains("Now: "), all, "{width}: {line}");
        }
    }

    #[test]
    fn a_capped_project_says_so_and_its_suggestion_asks_in_the_text_colour() {
        let mut a = mode_app();
        let mut work = capped("work-app", "off", Some("safe"), "off");
        work.figures.sent = 2;
        work.figures.kept = 2;
        let mut home = project(
            "default",
            "homelab",
            "safe",
            "relaxed",
            figures(json!({"sent": 11, "kept": 11})),
        );
        home.suggestion = serde_json::from_value(json!({"raise": "autopilot"})).unwrap();
        let ov = a.assistant.overview.clone().unwrap();
        load(&mut a, ov, vec![home, work]);
        let lines = lines_of(&a, 140, 30);
        assert!(lines[row_with(&lines, "work-app")].contains(" off"));
        assert!(lines[row_with(&lines, "homelab")].contains("safe · relaxed · move to autopilot?"));
        let buf = rendered(&a, 140, 30);
        assert_eq!(fg_at(&buf, "move to autopilot?").0, Color::Reset);
        // On its row, the footer says what to do about it.
        assert!(!foot_of(&lines).contains("x dismiss"));
        to_project(&mut a, "homelab");
        let lines = lines_of(&a, 140, 30);
        assert!(foot_of(&lines).contains("l level · c care · x dismiss the suggestion"));
        // Capped: `l` says so.
        to_project(&mut a, "work-app");
        assert_eq!(ch(&mut a, 'l'), Action::None);
        assert!(a
            .status_now(Instant::now())
            .is_some_and(|s| s.text.contains("capped at off")));
    }

    #[test]
    fn paused_says_what_runs_and_project_levels_show_shadow() {
        let mut a = mode_app();
        with_brief(&mut a, |b| b.paused = true);
        let lines = lines_of(&a, 120, 30);
        row_with(
            &lines,
            "Paused: nothing is sent, everything runs at shadow · P to resume",
        );
        let home = &lines[row_with(&lines, "homelab")];
        assert!(
            home.contains("shadow (paused)") && !home.contains("safe "),
            "{home}"
        );
        let shop = lines
            .iter()
            .find(|l| l.contains("shop-app ") && l.contains("strict"))
            .unwrap();
        assert!(!shop.contains("(paused)"), "already at shadow: {shop}");
        // The footer offers resume.
        for _ in 0..3 {
            press(&mut a, KeyCode::Down);
        }
        let foot = lines_of(&a, 120, 30).pop().unwrap();
        assert!(
            foot.contains("P resume") && !foot.contains("P pause all"),
            "{foot}"
        );
    }

    #[test]
    fn a_second_l_before_the_refetch_steps_from_the_level_just_sent() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Safe));
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Autopilot));
        // The server stored both, and a fetch asked after that lands: it counts from what it
        // says again.
        let scope = Scope::Project {
            profile: "default".into(),
            project: "shop-app".into(),
        };
        a.assistant_setting_stored(&scope, Some(Level::Safe), None);
        a.assistant_setting_stored(&scope, Some(Level::Autopilot), None);
        with_brief(&mut a, |b| b.version += 1);
        let ov = a.assistant.overview.clone().unwrap();
        load(
            &mut a,
            ov,
            vec![capped("shop-app", "watch", Some("watch"), "autopilot")],
        );
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Shadow));
    }

    #[test]
    fn a_failed_level_change_leaves_no_pending_step() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        let scope = Scope::Project {
            profile: "default".into(),
            project: "shop-app".into(),
        };
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Safe));
        // The PUT failed: nothing was stored and no version will bump.
        a.assistant_setting_failed(&scope, Some(Level::Safe), None);
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Safe));
        // Another scope's failure leaves this one's step alone.
        a.assistant_setting_failed(&Scope::Session("other".into()), Some(Level::Safe), None);
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Autopilot));
    }

    /// The cursor on project `name`'s row.
    fn to_project(a: &mut App, name: &str) {
        for _ in 0..10 {
            if lines_of(a, 140, 30)
                .iter()
                .any(|l| l.contains('❯') && l.contains(&format!("{name} ")))
            {
                return;
            }
            press(a, KeyCode::Down);
        }
        panic!("no row for {name}:\n{}", screen(a, 140, 30));
    }

    /// Project `name`'s level and care, as its row shows them.
    fn shown_setting(a: &App, name: &str) -> (String, String) {
        let cell = level_cell(a, name);
        let mut parts = cell.split(" · ");
        // A level sent and not answered yet reads `shadow → safe…`: the level it goes to.
        let level = parts.next().unwrap_or_default();
        let level = level.rsplit(" → ").next().unwrap_or_default();
        let care = parts.next().filter(|c| matches!(*c, "relaxed" | "strict"));
        (
            level.trim_end_matches('…').to_owned(),
            care.unwrap_or("normal").to_owned(),
        )
    }

    /// The level cell of `name`'s Projects row, as drawn.
    fn level_cell(a: &App, name: &str) -> String {
        let lines = lines_of(a, 140, 30);
        // Under the first heading's `level`.
        let head = lines.iter().find(|l| l.contains("sessions  "));
        let at = head
            .and_then(|h| h.find(" level"))
            .map(|b| b + 1)
            .unwrap_or_else(|| panic!("no level column:\n{}", lines.join("\n")));
        let row = lines
            .iter()
            .find(|l| {
                l.trim_start_matches(['❯', ' '])
                    .starts_with(&format!("{name} "))
            })
            .unwrap_or_else(|| panic!("no row for {name}:\n{}", lines.join("\n")));
        let cell: String = row.chars().skip(at).collect();
        cell.split("  ")
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    fn shop_app() -> Scope {
        Scope::Project {
            profile: "default".into(),
            project: "shop-app".into(),
        }
    }

    /// A fetch landing with the server's rows `projects`, asked as `seq`.
    fn fetched(a: &mut App, seq: u64, projects: Vec<ProjectRow>) {
        let ov = a.assistant.overview.clone().unwrap();
        a.assistant_loaded(Fetched {
            version: a.snap.assistant.as_ref().unwrap().version,
            seq,
            profile: None,
            overview: ov,
            projects: Some(projects),
        });
    }

    #[test]
    fn a_level_set_from_the_picker_shows_in_its_row_until_a_fetch_shows_it() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        to_project(&mut a, "shop-app");
        assert_eq!(shown_setting(&a, "shop-app").0, "shadow");
        let sent = pick(&mut a, 'l');
        assert_eq!(
            sent,
            Action::AssistantSetting {
                scope: shop_app(),
                level: Some(Level::Safe),
                care: None
            }
        );
        // At once, before the server answers, from the level it was.
        assert_eq!(shown_setting(&a, "shop-app").0, "safe");
        assert_eq!(level_cell(&a, "shop-app"), "shadow → safe…");
        // A fetch asked before the server stored it still has the old level: the row keeps the
        // one sent, without the arrow once the server answered.
        let asked = a.assistant_wanted(Instant::now());
        a.assistant_setting_stored(&shop_app(), Some(Level::Safe), None);
        assert_eq!(level_cell(&a, "shop-app"), "safe");
        let old = capped("shop-app", "shadow", Some("shadow"), "autopilot");
        fetched(&mut a, asked.map_or(0, |r| r.seq), vec![old.clone()]);
        assert_eq!(shown_setting(&a, "shop-app").0, "safe");
        // The next fetch is asked whatever the version, and from then on the server's word
        // stands.
        let req = a
            .assistant_wanted(Instant::now())
            .expect("a fetch after the setting was stored");
        fetched(&mut a, req.seq, vec![old]);
        assert_eq!(shown_setting(&a, "shop-app").0, "shadow");
    }

    #[test]
    fn a_care_set_from_the_picker_shows_in_its_row_and_card_like_a_level() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        to_project(&mut a, "shop-app");
        assert_eq!(shown_setting(&a, "shop-app").1, "normal");
        let sent = pick(&mut a, 'c');
        assert_eq!(
            sent,
            Action::AssistantSetting {
                scope: shop_app(),
                level: None,
                care: Some(Care::Relaxed)
            }
        );
        assert_eq!(shown_setting(&a, "shop-app").1, "relaxed");
        // The picker opens on it again, so a second `c` steps on from there.
        assert_eq!(
            pick(&mut a, 'c'),
            Action::AssistantSetting {
                scope: shop_app(),
                level: None,
                care: Some(Care::Strict)
            }
        );
        assert_eq!(shown_setting(&a, "shop-app").1, "strict");
        // The item's card says it too.
        to_card(&mut a);
        let header = screen(&a, 140, 30);
        assert!(header.contains("shadow · strict ·"), "{header}");
        // Both stored, and a fetch asked after that has it: the server's word again.
        a.assistant_setting_stored(&shop_app(), None, Some(Care::Relaxed));
        a.assistant_setting_stored(&shop_app(), None, Some(Care::Strict));
        let req = a.assistant_wanted(Instant::now()).expect("a fetch");
        let mut row = capped("shop-app", "shadow", Some("shadow"), "autopilot");
        row.care = Care::Strict;
        fetched(&mut a, req.seq, vec![row]);
        assert!(a.assistant_wanted(Instant::now()).is_none());
        assert!(screen(&a, 140, 30).contains("shadow · strict ·"));
    }

    #[test]
    fn a_level_set_on_an_item_shows_on_its_card_and_its_projects_row() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        // The cursor starts on shop-app: `l` sets it.
        assert_eq!(level_sent(&mut a, 'l'), Some(Level::Safe));
        assert_eq!(shown_setting(&a, "shop-app").0, "safe");
        to_card(&mut a);
        // The item keeps its level until the server stored the new one.
        let card = screen(&a, 140, 30);
        assert!(card.contains("shadow · normal ·"), "{card}");
        a.assistant_setting_stored(&shop_app(), Some(Level::Safe), None);
        let card = screen(&a, 140, 30);
        assert!(card.contains("safe · normal ·"), "{card}");
    }

    #[test]
    fn a_failed_setting_shows_what_the_server_has_again() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        to_project(&mut a, "shop-app");
        pick(&mut a, 'c');
        assert_eq!(shown_setting(&a, "shop-app").1, "relaxed");
        assert!(a.assistant_wanted(Instant::now()).is_none());
        a.assistant_setting_failed(&shop_app(), None, Some(Care::Relaxed));
        assert_eq!(shown_setting(&a, "shop-app").1, "normal");
        // And it reads the server again.
        assert!(a.assistant_wanted(Instant::now()).is_some());
    }

    #[test]
    fn a_failed_level_leaves_a_care_sent_for_the_same_project_alone() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        to_project(&mut a, "shop-app");
        pick(&mut a, 'c');
        pick(&mut a, 'l');
        assert_eq!(
            shown_setting(&a, "shop-app"),
            ("safe".into(), "relaxed".into())
        );
        // The level's PUT failed; the care's is still out.
        a.assistant_setting_failed(&shop_app(), Some(Level::Safe), None);
        assert_eq!(
            shown_setting(&a, "shop-app"),
            ("shadow".into(), "relaxed".into())
        );
        // A late answer for a PUT no longer listed marks nothing: the care's own answer, not
        // this one, decides when a fetch replaces it.
        a.assistant_setting_stored(&shop_app(), Some(Level::Safe), None);
        let req = a.assistant_wanted(Instant::now()).expect("a fetch");
        fetched(
            &mut a,
            req.seq,
            vec![capped("shop-app", "shadow", Some("shadow"), "autopilot")],
        );
        assert_eq!(
            shown_setting(&a, "shop-app"),
            ("shadow".into(), "relaxed".into())
        );
        a.assistant_setting_stored(&shop_app(), None, Some(Care::Relaxed));
        let req = a.assistant_wanted(Instant::now()).expect("a fetch");
        let mut row = capped("shop-app", "shadow", Some("shadow"), "autopilot");
        row.care = Care::Relaxed;
        fetched(&mut a, req.seq, vec![row]);
        assert_eq!(
            shown_setting(&a, "shop-app"),
            ("shadow".into(), "relaxed".into())
        );
        assert!(
            a.assistant_wanted(Instant::now()).is_none(),
            "nothing left to show"
        );
    }

    #[test]
    fn a_failed_refetch_after_a_stored_setting_is_asked_again() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        to_project(&mut a, "shop-app");
        pick(&mut a, 'l');
        a.assistant_setting_stored(&shop_app(), Some(Level::Safe), None);
        let now = Instant::now();
        assert!(a.assistant_wanted(now).is_some());
        // That fetch fails, and the stream brings no newer version.
        a.assistant_failed("could not reach the server".into(), now);
        assert!(
            a.assistant_wanted(now).is_none(),
            "it waits before trying again"
        );
        let later = now + Duration::from_secs(60);
        let req = a
            .assistant_wanted(later)
            .expect("asked again after the wait");
        assert_eq!(shown_setting(&a, "shop-app").0, "safe");
        fetched(
            &mut a,
            req.seq,
            vec![capped("shop-app", "safe", Some("safe"), "autopilot")],
        );
        assert!(a.assistant_wanted(later).is_none());
    }

    #[test]
    fn only_a_fetch_with_the_projects_shows_what_was_stored() {
        let mut a = on_item_with(capped("shop-app", "shadow", Some("shadow"), "autopilot"));
        to_project(&mut a, "shop-app");
        pick(&mut a, 'l');
        a.assistant_setting_stored(&shop_app(), Some(Level::Safe), None);
        // A header-only fetch (a list mode's) has no rows to show it: the sent level stays.
        let ov = a.assistant.overview.clone().unwrap();
        a.assistant_loaded(Fetched {
            version: a.snap.assistant.as_ref().unwrap().version,
            seq: u64::MAX,
            profile: None,
            overview: ov,
            projects: None,
        });
        assert_eq!(shown_setting(&a, "shop-app").0, "safe");
    }

    #[test]
    fn request_numbers_keep_growing_across_a_reset() {
        let mut a = on_app();
        let first = a.assistant_wanted(Instant::now()).expect("a fetch").seq;
        a.assistant.reset();
        let next = a.assistant_wanted(Instant::now()).expect("a fetch").seq;
        assert!(next > first, "{first} then {next}");
    }

    /// `mode_app()` with the overview's per-session levels set to `sessions`.
    fn with_sessions(sessions: Value) -> App {
        let mut a = mode_app();
        let mut ov = a.assistant.overview.clone().unwrap();
        ov.sessions = serde_json::from_value(sessions).unwrap();
        let projects = a.assistant.projects.clone();
        load(&mut a, ov, projects);
        a
    }

    #[test]
    fn a_session_below_shadow_shows_and_steps_from_its_own_level() {
        // Its project is at shadow, the session itself at watch (not in the brief's levels).
        let mut a = with_sessions(json!({
            "laptop-SSE:RVRoutes": {"level": "watch", "stored": "watch", "max_level": "autopilot"}
        }));
        to_card(&mut a);
        let lines = lines_of(&a, 120, 30);
        let held = &lines[row_with(&lines, "shop-app · checkout-v2")];
        assert!(held.contains("watch") && !held.contains("shadow"), "{held}");
        press(&mut a, KeyCode::Esc);
        assert_eq!(level_sent(&mut a, 'L'), Some(Level::Shadow));
    }

    #[test]
    fn shift_l_steps_a_capped_session_from_its_stored_level() {
        let mut a = with_sessions(json!({
            "laptop-SSE:RVRoutes": {"level": "safe", "stored": "autopilot", "max_level": "safe"}
        }));
        press(&mut a, KeyCode::Enter);
        assert_eq!(level_sent(&mut a, 'L'), Some(Level::Off));
        let mut a = with_sessions(json!({
            "laptop-SSE:RVRoutes": {"level": "shadow", "max_level": "autopilot"}
        }));
        press(&mut a, KeyCode::Enter);
        assert_eq!(level_sent(&mut a, 'L'), Some(Level::Safe));
    }

    #[test]
    fn the_setting_status_says_the_level_in_effect() {
        use crate::fleet::view::assistant::setting_words;
        let w = |v: Value| setting_words("shop-app", &v);
        assert_eq!(
            w(json!({"level": "autopilot", "care": null, "effective": "safe"})),
            "shop-app: level autopilot (capped at safe), care default"
        );
        assert_eq!(
            w(json!({"level": "safe", "care": "strict", "effective": "safe"})),
            "shop-app: level safe, care strict"
        );
        assert_eq!(
            w(json!({"level": null, "care": null, "effective": "watch"})),
            "shop-app: level default (watch), care default"
        );
        // An older server says only what it stored.
        assert_eq!(
            w(json!({"level": "safe", "care": null})),
            "shop-app: level safe, care default"
        );
    }

    #[test]
    fn shift_p_toggles_pause_and_banner_shows() {
        let mut a = mode_app();
        assert!(!screen(&a, 120, 30).contains("Paused"));
        assert_eq!(ch(&mut a, 'P'), Action::AssistantPause(true));
        with_brief(&mut a, |b| b.paused = true);
        assert!(
            screen(&a, 120, 30).contains("Paused: nothing is sent"),
            "{}",
            screen(&a, 120, 30)
        );
        assert_eq!(ch(&mut a, 'P'), Action::AssistantPause(false));
    }

    #[test]
    fn p_still_cycles_profile_and_filters_items() {
        let mut a = profiled_app(ProfileFilter::All);
        a.old_assistant = true;
        let mut snap = a.snap.clone();
        snap.server_capabilities.push("assistant".into());
        snap.assistant = Some(brief(1, 2));
        a.set_snapshot(snap);
        let mut personal = item(
            1,
            "laptop-home-chores",
            "home",
            "home-chores",
            "held",
            "Pick one?",
        );
        personal["profile"] = json!("claude-personal");
        let mut work = item(
            2,
            "laptop-work-ticket",
            "work-app",
            "work-ticket",
            "held",
            "Merge?",
        );
        work["profile"] = json!("claude-work");
        let ov = overview(vec![personal, work], vec![], vec![]);
        let projects = vec![
            project(
                "claude-personal",
                "home",
                "safe",
                "normal",
                figures(json!({})),
            ),
            project(
                "claude-work",
                "work-app",
                "off",
                "strict",
                figures(json!({})),
            ),
        ];
        load(&mut a, ov, projects);
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::Assistant);
        let all = screen(&a, 120, 30);
        assert!(all.contains("  home ") || all.contains("❯ home "), "{all}");
        assert!(all.contains("work-app "), "{all}");
        // With two profiles shown, each has its own block and count, and nothing adds them up.
        assert!(
            all.contains(" Personal · 1 decision in 1 project")
                && all.contains(" Work · 1 decision in 1 project"),
            "{all}"
        );
        assert!(!all.contains("2 decisions"), "{all}");

        assert_eq!(ch(&mut a, 'p'), Action::None);
        assert_eq!(a.profile, only("claude-personal"));
        let personal_only = screen(&a, 120, 30);
        assert!(personal_only.contains("❯ home "), "{personal_only}");
        assert!(!personal_only.contains("work-app"), "{personal_only}");
        assert!(
            personal_only.contains("Assistant · 1 decision in 1 project"),
            "{personal_only}"
        );
        // The next fetch asks the server for that profile only.
        let req = a.assistant_wanted(Instant::now()).expect("a refetch");
        assert_eq!(req.profile.as_deref(), Some("claude-personal"));
        assert!(req.projects);

        ch(&mut a, 'p');
        assert_eq!(a.profile, only("claude-work"));
        let work_only = screen(&a, 120, 30);
        assert!(work_only.contains("❯ work-app "), "{work_only}");
        assert!(!work_only.contains(" home "), "{work_only}");
        assert!(a.input.is_empty(), "p switched, it didn't type");
    }

    #[test]
    fn list_mode_letters_still_type_a_prompt() {
        let mut a = on_app();
        for c in ['l', 'r', 'x', 'P', 'u'] {
            assert_eq!(ch(&mut a, c), Action::None);
        }
        assert_eq!(
            a.input.text, "lrxPu",
            "in State mode the letters are a prompt"
        );
        // The same in the folder and machines lists.
        for _ in 0..2 {
            ctrl_s(&mut a);
            ch(&mut a, 'l');
        }
        assert_eq!(a.input.text, "lrxPull");
        assert!(a
            .assistant_wanted(Instant::now())
            .is_some_and(|r| !r.projects));
    }

    #[test]
    fn bare_letters_in_assistant_mode_are_commands_not_a_prompt() {
        let mut a = mode_app();
        ch(&mut a, 'z');
        ch(&mut a, 'q');
        assert!(a.input.is_empty());
    }

    #[test]
    fn r_sends_free_text_answer() {
        let mut a = paged(mode_app());
        assert_eq!(ch(&mut a, 'r'), Action::None);
        assert!(screen(&a, 120, 30).contains("You say    to checkout-v2, as typed"));
        type_text(&mut a, "use region B");
        assert_eq!(a.assistant.reply_text(), "use region B");
        assert!(
            a.input.is_empty(),
            "the list prompt is not the reply's buffer"
        );
        // Esc keeps the words and stops the writing; ctrl+c clears them.
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.assistant.reply_text(), "use region B");
        assert!(!a.assistant.writing());
        a.assistant_interrupt(Instant::now());
        assert!(a.assistant.reply_text().is_empty() && a.assistant.on_page());
        ch(&mut a, 'r');
        type_text(&mut a, "use region B");
        assert_eq!(send_held(&mut a), answer(1, "use region B"));
        assert!(a.input.is_empty());
        assert_eq!(a.mode, ViewMode::Assistant);
    }

    #[test]
    fn a_409_asks_before_sending_anyway_and_never_forces_silently() {
        let mut a = paged(mode_app());
        let now = Instant::now();
        ch(&mut a, 'r');
        type_text(&mut a, "go ahead");
        let Action::AssistantAnswer { id, text, force } = send_held(&mut a) else {
            panic!("a reply")
        };
        assert!(!force);
        // The server said the session moved on.
        let why = crate::fleet::view::assistant::force_reason(
            "the session has moved on: send with \"force\": true to answer anyway",
        )
        .expect("this 409 can be forced");
        assert_eq!(why, "the session has moved on");
        // The decision is open again with the words and why; nothing is asked yet.
        a.assistant_conflict(id, text.clone(), why, now);
        assert!(!a.assistant.confirming());
        let lines = lines_of(&a, 140, 30);
        assert!(
            lines[row_with(&lines, "❯ Deploy deletes")]
                .trim_end()
                .ends_with("not sent: checkout-v2 has moved on"),
            "{lines:#?}"
        );
        // They wait for `tab`: no key meant for something else sends them.
        row_with(&lines, "You said   go ahead");
        row_with(&lines, "tab your answers again");
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert!(!a.assistant.confirming());
        later(&mut a, KeyCode::Tab);
        // Enter there asks, naming the reply that waits.
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert!(a.assistant.confirming());
        let lines = lines_of(&a, 140, 30);
        assert_eq!(
            foot_of(&lines).trim(),
            "checkout-v2 has moved on. Send anyway? y send · n cancel"
        );
        let at = row_with(&lines, "You say    go ahead");
        assert!(
            lines[at + 1].contains("y          answers \"Do you approve the design?")
                && foot_of(&lines).contains("Send anyway?"),
            "under the words: {lines:#?}"
        );
        assert!(screen(&a, 140, 30).ends_with("─\n"), "no other key acts");
        // Only `y` sends. Enter (meant for something else) and other keys do not.
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert_eq!(ch(&mut a, 'P'), Action::None);
        assert!(a.assistant.confirming());
        assert!(held_out(&mut a).is_empty(), "nothing goes unasked");
        // `n` and Esc decline: the words stay as they are.
        for decline in [KeyCode::Char('n'), KeyCode::Esc] {
            assert_eq!(press(&mut a, decline), Action::None);
            assert!(!a.assistant.confirming());
            assert_eq!(a.mode, ViewMode::Assistant);
            assert_eq!(a.assistant.reply_text(), "go ahead");
            assert!(held_out(&mut a).is_empty());
            later(&mut a, KeyCode::Enter);
            assert!(a.assistant.confirming(), "and enter asks again");
        }
        // `y`: held like any other answer, then sent past the refusal.
        assert_eq!(ch(&mut a, 'y'), Action::None);
        assert!(!a.assistant.confirming());
        assert_eq!(
            held_out(&mut a),
            [Action::AssistantAnswer {
                id,
                text: "go ahead".into(),
                force: true
            }]
        );
        // A 409 that is not about the check (already resolved) can't be forced.
        assert_eq!(
            crate::fleet::view::assistant::force_reason("that item is already resolved"),
            None
        );
    }

    #[test]
    fn a_late_409_never_lets_an_enter_meant_for_another_reply_force_the_first() {
        let two = |id: i64, name: &str| item(id, name, "shop-app", name, "held", "Which one?");
        let mut a = paged(card_app_with(
            vec![two(1, "one"), two(2, "two")],
            vec![],
            vec![],
        ));
        let now = Instant::now();
        ch(&mut a, 'r');
        type_text(&mut a, "answer A");
        assert_eq!(send_held(&mut a), answer(1, "answer A"));
        // Reply B is being typed when A's 409 lands.
        ch(&mut a, 'r');
        type_text(&mut a, "answer B");
        a.assistant_conflict(1, "answer A".into(), "the session has moved on".into(), now);
        assert!(!a.assistant.confirming(), "no question over a draft");
        assert_eq!(a.assistant.reply_text(), "answer B", "B's draft is intact");
        let lines = lines_of(&a, 120, 40);
        assert!(foot_of(&lines).contains("enter send · shift+enter new line"));
        row_with(&lines, "not sent: one has moved on");
        // Enter sends B, as typed, not A.
        assert_eq!(send_held(&mut a), answer(2, "answer B"));
        // Then the cursor is back on A, and only its own keys and `y` send it.
        assert_eq!(a.assistant.card_id(), Some(1));
        later(&mut a, KeyCode::Tab);
        assert_eq!(a.assistant.reply_text(), "answer A");
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        // A pending question is never replaced by a second one: the first is kept.
        a.assistant_conflict(2, "answer B".into(), "couldn't check".into(), now);
        assert_eq!(ch(&mut a, 'y'), Action::None);
        assert_eq!(
            held_out(&mut a),
            [Action::AssistantAnswer {
                id: 1,
                text: "answer A".into(),
                force: true
            }]
        );
    }

    #[test]
    fn a_409_outside_the_mode_is_an_error_and_leaves_no_question_behind() {
        let mut a = mode_app();
        let now = Instant::now();
        ctrl_s(&mut a);
        assert_eq!(a.mode, ViewMode::State);
        a.assistant_conflict(1, "answer A".into(), "the session has moved on".into(), now);
        assert!(!a.assistant.confirming());
        assert!(a
            .status_now(now)
            .is_some_and(|s| s.error && s.text.contains("shop-app")));
        // Into the mode: Enter forces nothing.
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::Assistant);
        // (Enter on a project opens its page, with the words back on their decision.)
        assert_eq!(press(&mut a, KeyCode::Enter), Action::None);
        later(&mut a, KeyCode::Tab);
        assert_eq!(a.assistant.reply_text(), "answer A");
        press(&mut a, KeyCode::Esc);
        assert_eq!(ch(&mut a, 'y'), Action::None);
        assert!(held_out(&mut a).is_empty());
        // A question open when the mode is left is gone on return.
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert!(a.assistant.confirming());
        ctrl_s(&mut a);
        assert!(!a.assistant.confirming());
        ctrl_n(&mut a);
        assert_eq!(press(&mut a, KeyCode::Enter), Action::None);
        assert!(held_out(&mut a).is_empty());
    }

    #[test]
    fn replies_have_their_own_buffer_and_the_list_prompt_draft_survives() {
        let mut a = on_app();
        let now = Instant::now();
        for c in "fix the docs".chars() {
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
        }
        // Something in the prompt's yank slot, too.
        a.handle_key(
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
            now,
        );
        for c in "docs".chars() {
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
        }
        let before = a.input.clone();
        let load_data = |a: &mut App| {
            let ov = overview(
                vec![item(
                    1,
                    "laptop-SSE:RVRoutes",
                    "shop-app",
                    "checkout-v2",
                    "held",
                    "Q?",
                )],
                vec![],
                vec![],
            );
            load(a, ov, vec![]);
        };
        load_data(&mut a);
        ctrl_n(&mut a);
        press(&mut a, KeyCode::Enter);
        ch(&mut a, 'r');
        for c in "my reply".chars() {
            ch(&mut a, c);
        }
        assert_eq!(a.input, before, "typing the reply left the draft alone");
        press(&mut a, KeyCode::Esc);
        a.assistant_interrupt(now);
        // Sending and cancelling a note ("w") leave it alone too.
        ch(&mut a, 'r');
        ch(&mut a, 'x');
        assert_eq!(send_held(&mut a), answer(1, "x"));
        assert_eq!(a.input, before);
        ctrl_s(&mut a);
        assert_eq!(a.mode, ViewMode::State);
        assert_eq!(
            a.input, before,
            "the draft, cursor and yank slot are as typed"
        );
        assert_eq!(a.input.text, "fix the docs");
    }

    fn ctrl_c(a: &mut App) -> Action {
        a.handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Instant::now(),
        )
    }

    #[test]
    fn ctrl_c_in_the_mode_clears_the_reply_not_the_hidden_list_draft() {
        let mut a = on_app();
        let now = Instant::now();
        for c in "fix the docs".chars() {
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
        }
        let before = a.input.clone();
        let ov = overview(
            vec![item(
                1,
                "laptop-SSE:RVRoutes",
                "shop-app",
                "checkout-v2",
                "held",
                "Q?",
            )],
            vec![],
            vec![],
        );
        load(&mut a, ov, vec![]);
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::Assistant);
        // A reply being typed on the page: ctrl+c clears it and ends the writing.
        press(&mut a, KeyCode::Enter);
        ch(&mut a, 'r');
        for c in "my reply".chars() {
            ch(&mut a, c);
        }
        assert_eq!(ctrl_c(&mut a), Action::None);
        assert!(a.assistant.reply_text().is_empty());
        assert!(!a.assistant.writing());
        assert_eq!(a.input, before, "the list's draft is untouched");
        assert_eq!(a.mode, ViewMode::Assistant);
        // The same on a card.
        press(&mut a, KeyCode::Right);
        assert!(a.assistant.card_open());
        ch(&mut a, 'r');
        for c in "on the card".chars() {
            ch(&mut a, c);
        }
        assert_eq!(ctrl_c(&mut a), Action::None);
        assert!(a.assistant.reply_text().is_empty() && a.assistant.card_open());
        assert_eq!(a.input, before);
        // Nothing typed: ctrl+c asks for a second press, which quits.
        assert_eq!(ctrl_c(&mut a), Action::None);
        assert_eq!(ctrl_c(&mut a), Action::Quit);
        assert_eq!(a.input, before);
    }

    #[test]
    fn ctrl_c_cancels_a_send_anyway_question() {
        let mut a = mode_app();
        a.assistant_conflict(
            1,
            "go".into(),
            "the session has moved on".into(),
            Instant::now(),
        );
        press(&mut a, KeyCode::Enter);
        later(&mut a, KeyCode::Tab);
        later(&mut a, KeyCode::Enter);
        assert!(a.assistant.confirming());
        assert_eq!(ctrl_c(&mut a), Action::None);
        assert!(!a.assistant.confirming());
    }

    #[test]
    fn a_find_left_open_does_not_swallow_the_replies_typing() {
        let mut a = mode_app();
        ctrl_s(&mut a); // State
        a.handle_key(
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            Instant::now(),
        );
        assert!(a.finding);
        for c in "abc".chars() {
            ch(&mut a, c);
        }
        assert_eq!(a.filter_text.text, "abc");
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::Assistant);
        assert!(
            !a.finding && a.filter_text.is_empty(),
            "entering clears the find"
        );
        press(&mut a, KeyCode::Enter);
        ch(&mut a, 'r');
        for c in "use region B".chars() {
            ch(&mut a, c);
        }
        assert_eq!(send_held(&mut a), answer(1, "use region B"));
    }

    #[test]
    fn keys_that_act_wait_when_the_row_under_the_cursor_vanishes() {
        let mut a = mode_app();
        let t0 = Instant::now();
        let key_at = |a: &mut App, code: KeyCode, at: Instant| {
            a.handle_key(KeyEvent::new(code, KeyModifiers::NONE), at)
        };
        let site = || {
            item(
                2,
                "laptop-api refactor",
                "shop-site",
                "seo-fixes",
                "would_reply",
                "C?",
            )
        };
        // shop-app is under the cursor; its item is resolved elsewhere and shop-site takes its
        // place.
        load(&mut a, overview(vec![], vec![site()], vec![]), vec![]);
        for c in ['x', 'l', 'c'] {
            assert_eq!(key_at(&mut a, KeyCode::Char(c), t0), Action::None);
            assert!(a.assistant_picker_detail().is_none(), "{c} is held back");
        }
        key_at(&mut a, KeyCode::Enter, t0);
        assert!(!a.assistant.on_page(), "enter is held back");
        assert!(a.status_now(t0).is_some());
        // A moment later it acts, on what is there now.
        key_at(
            &mut a,
            KeyCode::Enter,
            t0 + std::time::Duration::from_secs(3),
        );
        assert!(a.assistant.on_page());
        assert!(screen(&a, 120, 30).contains("shop-site · nothing needs you"));
        // Moving the cursor yourself ends the wait at once.
        let mut a = mode_app();
        load(&mut a, overview(vec![], vec![site()], vec![]), vec![]);
        press(&mut a, KeyCode::Down);
        press(&mut a, KeyCode::Up);
        press(&mut a, KeyCode::Enter);
        assert!(a.assistant.on_page());
    }

    #[test]
    fn shift_l_is_refused_while_paused() {
        let mut a = paged(mode_app());
        with_brief(&mut a, |b| {
            b.paused = true;
            b.levels = BTreeMap::from([("laptop-SSE:RVRoutes".to_owned(), Level::Shadow)]);
        });
        assert_eq!(ch(&mut a, 'L'), Action::None);
        let st = a.status_now(Instant::now()).expect("said why");
        assert!(st.error && st.text.contains("paused"), "{}", st.text);
        // The project's level is not pause-capped: `l` still works.
        assert!(matches!(pick(&mut a, 'l'), Action::AssistantSetting { .. }));
    }

    #[test]
    fn the_mouse_wheel_moves_the_assistant_cursor() {
        use crossterm::event::MouseEventKind::{ScrollDown, ScrollUp};
        let mut a = mode_app();
        let sel_before = a.selected.clone();
        let nothing = super::super::app::Pointer::Nothing;
        let now = Instant::now();
        a.handle_mouse(ScrollDown, nothing.clone(), now);
        row_with(&lines_of(&a, 120, 30), "❯ homelab");
        a.handle_mouse(ScrollUp, nothing.clone(), now);
        row_with(&lines_of(&a, 120, 30), "❯ shop-app");
        // On a page too, but never off words that are being written.
        let mut a = paged(card_app_with(
            vec![
                card_item(1, "held", |_| {}),
                card_item(2, "held", |v| v["question"] = json!("Which region?")),
            ],
            vec![],
            vec![],
        ));
        a.handle_mouse(ScrollDown, nothing.clone(), now);
        assert_eq!(a.assistant.card_id(), Some(2));
        ch(&mut a, ' ');
        type_text(&mut a, "west");
        a.handle_mouse(ScrollUp, nothing, now);
        assert_eq!(a.assistant.card_id(), Some(2));
        assert_eq!(a.assistant.reply_text(), "west");
        assert_eq!(
            a.selected, sel_before,
            "the hidden list's cursor did not move"
        );
    }

    #[test]
    fn the_fetch_reaches_back_ten_minutes_but_handled_counts_from_since() {
        let mut a = on_app();
        let real = crate::util::now_ms();
        // A "since" long ago is asked for as it is.
        a.assistant.since = real - 3_600_000;
        let req = a.assistant_wanted(Instant::now()).unwrap();
        assert_eq!(req.since, real - 3_600_000);
        // A recent one is pulled back to about ten minutes ago.
        let mut a = on_app();
        a.assistant.since = real;
        let req = a.assistant_wanted(Instant::now()).unwrap();
        assert!(
            req.since <= real - 600_000 + 5_000 && req.since + 5_000 >= real - 600_000,
            "{}",
            req.since
        );
        // The header counts only what was handled since `since`.
        let mut early = item(10, "laptop-api refactor", "shop-app", "x", "handled", "q");
        early["created_at"] = json!(NOW - 20 * 60_000);
        let mut late = item(11, "laptop-api refactor", "shop-app", "x", "handled", "q");
        late["created_at"] = json!(NOW - 2 * 60_000);
        a.assistant.since = NOW - 10 * 60_000;
        load(&mut a, overview(vec![], vec![], vec![early, late]), vec![]);
        with_brief(&mut a, |b| b.needs_you = 0);
        assert!(
            third_line(&a).contains(" · 1 handled since "),
            "{}",
            third_line(&a)
        );
        // ... while the 20-minute-old answer still counts for "answered Nm ago" (not for being
        // old: 10 minutes is the window), and the 2-minute-old one does.
        assert!(screen(&a, 120, 30).contains("answered 2m ago"));
    }

    #[test]
    fn x_dismisses_u_undoes_w_marks_wrong_t_takes_over_o_opens() {
        let mut a = paged(mode_app());
        // Take over, then hand back (the server answers with the state it holds).
        assert_eq!(
            ch(&mut a, 't'),
            Action::AssistantDriving {
                session_id: "laptop-SSE:RVRoutes".into(),
                on: true
            }
        );
        a.assistant_driving("laptop-SSE:RVRoutes", true);
        assert_eq!(
            ch(&mut a, 't'),
            Action::AssistantDriving {
                session_id: "laptop-SSE:RVRoutes".into(),
                on: false
            }
        );
        // Open the session: the existing attach.
        let Action::Attach(s) = ch(&mut a, 'o') else {
            panic!("o attaches")
        };
        assert_eq!(s.info.session_id, "laptop-SSE:RVRoutes");
        // Undo and wrong need a sent reply.
        assert_eq!(ch(&mut a, 'u'), Action::None);
        assert!(a.status_now(Instant::now()).is_some());
        assert_eq!(ch(&mut a, 'x'), Action::AssistantDismiss(1));
        let mut a = mode_app();
        let mut sent = item(
            9,
            "laptop-api refactor",
            "shop-site",
            "seo-fixes",
            "handled",
            "Fix?",
        );
        sent["level"] = json!("safe");
        let ov = overview(vec![], vec![], vec![sent]);
        load(&mut a, ov, vec![]);
        press(&mut a, KeyCode::Down);
        press(&mut a, KeyCode::Enter);
        press(&mut a, KeyCode::Down);
        let text = screen(&a, 120, 30);
        assert!(text.contains("❯   · Fix? → "), "{text}");
        assert!(text.contains("seo-fixes · "), "{text}");
        assert_eq!(ch(&mut a, 'u'), Action::AssistantUndo(9));
        assert_eq!(ch(&mut a, 'w'), Action::None);
        for c in "it was the wrong page".chars() {
            ch(&mut a, c);
        }
        assert!(screen(&a, 120, 30).contains("it was the wrong page"));
        assert_eq!(
            press(&mut a, KeyCode::Enter),
            Action::AssistantWrong {
                id: 9,
                text: Some("it was the wrong page".into())
            }
        );
        // The text is optional.
        ch(&mut a, 'w');
        assert_eq!(
            press(&mut a, KeyCode::Enter),
            Action::AssistantWrong { id: 9, text: None }
        );
    }

    #[test]
    fn u_right_after_x_brings_the_dismissed_item_back() {
        let ask = |id: i64, q: &str| {
            item(
                id,
                "laptop-SSE:RVRoutes",
                "shop-app",
                "checkout-v2",
                "held",
                q,
            )
        };
        let mut a = paged(card_app_with(
            vec![ask(1, "A?"), ask(2, "B?")],
            vec![],
            vec![],
        ));
        assert_eq!(ch(&mut a, 'x'), Action::AssistantDismiss(1));
        assert_eq!(a.assistant.card_id(), Some(2), "on to the next");
        // The item is gone on the next fetch: its line stays, and `u` still brings it back.
        load(&mut a, overview(vec![ask(2, "B?")], vec![], vec![]), vec![]);
        row_with(&lines_of(&a, 120, 30), "off the list · u to bring it back");
        assert_eq!(ch(&mut a, 'u'), Action::AssistantBringBack(1));
        // Only once.
        assert_eq!(ch(&mut a, 'u'), Action::None);
    }

    #[test]
    fn the_mode_asks_for_data_on_entry_and_again_when_the_version_changes() {
        let mut a = on_app();
        let now = Instant::now();
        // In a list mode, only the overview (for the header's counts).
        let req = a.assistant_wanted(now).expect("the first fetch");
        assert!(!req.projects && req.profile.is_none() && req.version == 1);
        assert!(a.assistant_wanted(now).is_none(), "one request at a time");
        a.assistant_loaded(Fetched {
            version: 1,
            seq: 1,
            profile: None,
            overview: overview(vec![], vec![], vec![]),
            projects: None,
        });
        assert!(a.assistant_wanted(now).is_none(), "nothing changed");
        // Entering the mode wants the projects too.
        ctrl_n(&mut a);
        let req = a.assistant_wanted(now).expect("projects on entry");
        assert!(req.projects);
        a.assistant_loaded(Fetched {
            version: 1,
            seq: 1,
            profile: None,
            overview: overview(vec![], vec![], vec![]),
            projects: Some(vec![]),
        });
        assert!(a.assistant_wanted(now).is_none());
        // A new version asks again.
        with_brief(&mut a, |b| b.version = 2);
        assert_eq!(a.assistant_wanted(now).map(|r| r.version), Some(2));
        // A failure is shown and retried later, not in a loop.
        a.assistant_failed("could not reach the server".into(), now);
        assert!(a.assistant_wanted(now).is_none());
        assert!(a.status_now(now).is_some_and(|s| s.error));
        let later = now + std::time::Duration::from_secs(10);
        assert!(a.assistant_wanted(later).is_some());
    }

    #[test]
    fn the_cursor_stays_on_its_item_when_data_refreshes() {
        let ask = |id: i64, project: &str, q: &str| {
            item(id, "laptop-SSE:RVRoutes", project, "checkout-v2", "held", q)
        };
        let mut a = card_app_with(
            vec![ask(1, "shop-app", "A?"), ask(2, "shop-site", "B?")],
            vec![],
            vec![],
        );
        press(&mut a, KeyCode::Down);
        row_with(&lines_of(&a, 120, 30), "❯ shop-site");
        // A project that came since is listed after it, and the cursor stays on its project.
        let ov = || {
            overview(
                vec![
                    ask(1, "shop-app", "A?"),
                    ask(2, "shop-site", "B?"),
                    ask(7, "apps", "C?"),
                    ask(8, "shop-site", "D?"),
                ],
                vec![],
                vec![],
            )
        };
        load(&mut a, ov(), vec![]);
        row_with(&lines_of(&a, 120, 30), "❯ shop-site");
        // The same on its page.
        press(&mut a, KeyCode::Enter);
        press(&mut a, KeyCode::Down);
        assert_eq!(a.assistant.card_id(), Some(8));
        load(&mut a, ov(), vec![]);
        assert_eq!(a.assistant.card_id(), Some(8));
    }

    fn refused(status: u16, message: &str) -> anyhow::Error {
        crate::fleet::retry::Refused {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            retry_after: None,
            message: message.into(),
            code: None,
        }
        .into()
    }

    #[test]
    fn only_a_conflict_about_the_session_becomes_a_question() {
        use super::super::{answer_failed, Msg};
        let moved = "the session has moved on: send with \"force\": true to answer anyway";
        let msg = answer_failed(4, "go".into(), false, &refused(409, moved));
        assert!(
            matches!(&msg, Msg::AssistantConflict { id: 4, text, reason }
                if text == "go" && reason == "the session has moved on"),
            "a 409 about the session can be sent anyway"
        );
        let back = |force: bool, e: &anyhow::Error| match answer_failed(4, "go".into(), force, e) {
            Msg::AssistantRestore {
                id: 4,
                text,
                reason,
                unconfirmed,
            } if text == "go" => (reason, unconfirmed),
            _ => panic!("the words come back"),
        };
        // Already forced: the refusal is shown, never asked about again.
        let (reason, unconfirmed) = back(true, &refused(409, moved));
        assert!(reason.contains("moved on") && !unconfirmed);
        // Other refusals: the server's words, or what they mean.
        let already = refused(409, "that item is already resolved");
        assert_eq!(back(false, &already), ("already answered".into(), false));
        let gone = refused(404, "no such item");
        assert_eq!(back(false, &gone), ("no such item".into(), false));
        // Its machine has it and could not wake the session: it is not sent again.
        let queued = refused(
            502,
            "laptop: the reply is queued but the session did not restart",
        );
        let msg = answer_failed(4, "go".into(), true, &queued);
        assert!(matches!(msg, Msg::AssistantQueued { id: 4 }));
        // The server gave up on the session's machine: it may still arrive.
        let late = refused(504, "the machine did not answer");
        let unsure = "not confirmed: no answer from the fleet server";
        assert_eq!(back(false, &late), (unsure.into(), true));
    }

    #[tokio::test]
    async fn an_answer_that_timed_out_may_still_be_delivered() {
        use super::super::{answer_failed, Msg};
        use anyhow::Context;
        // A server on this machine that takes the request and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hold = tokio::spawn(async move {
            let (_conn, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        });
        let e = reqwest::Client::new()
            .post(format!("http://{addr}/fleet/v1/assistant/items/4/answer"))
            .timeout(std::time::Duration::from_millis(200))
            .send()
            .await
            .context("reach the fleet server")
            .unwrap_err();
        hold.abort();
        let msg = answer_failed(4, "go".into(), false, &e);
        assert!(
            matches!(&msg, Msg::AssistantRestore { id: 4, text, reason, unconfirmed: true }
                if text == "go" && reason == "not confirmed: no answer from the fleet server"),
            "a timeout is not a failure to send"
        );
    }

    #[test]
    fn esc_leaves_the_mode_and_ctrl_s_goes_on() {
        let mut a = mode_app();
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.mode, ViewMode::State);
        let mut a = mode_app();
        ctrl_s(&mut a);
        assert_eq!(a.mode, ViewMode::State);
    }

    // ---- the item card ----

    const ANSWERS: [&str; 3] = [
        "Run it now",
        "Hold until Monday",
        "Deploy without the purge",
    ];
    const DEPLOY_Q: &str = "Deploy runs migration 0042, which deletes 1,204 orders older than 2 \
                            years. OK to run it?";

    /// An item as the server sends it, with `f` applied.
    fn card_item(id: i64, kind: &str, f: impl FnOnce(&mut Value)) -> Value {
        let mut v = item(
            id,
            "laptop-api refactor",
            "shop-app",
            "checkout-v2",
            kind,
            DEPLOY_Q,
        );
        v["suggested_answers"] = json!(ANSWERS);
        v["reason"] = json!("deletes data (always asked)");
        f(&mut v);
        v
    }

    fn card_app_with(needs: Vec<Value>, check: Vec<Value>, handled: Vec<Value>) -> App {
        let mut a = on_app();
        load(&mut a, overview(needs, check, handled), vec![]);
        ctrl_n(&mut a);
        assert_eq!(a.mode, ViewMode::Assistant);
        a
    }

    /// The Assistant mode with one held item, its card open.
    fn card_app() -> App {
        let mut a = card_app_with(vec![card_item(1, "held", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a
    }

    /// The page with nothing to decide has its sections open, the cursor on the first: one down
    /// is the first item, and in to its card.
    fn to_sent_card(a: &mut App) {
        press(a, KeyCode::Enter);
        press(a, KeyCode::Down);
        press(a, KeyCode::Right);
        assert!(a.assistant.card_open());
    }

    /// A card on a reply the assistant sent (the Handled row opened, the item under it).
    fn sent_card(kind: &str, level: &str) -> App {
        let item = card_item(5, kind, |v| {
            v["level"] = json!(level);
            v["reply"] = json!("Run it now");
        });
        let mut a = card_app_with(vec![], vec![], vec![item]);
        to_sent_card(&mut a);
        a
    }

    fn type_text(a: &mut App, text: &str) {
        for c in text.chars() {
            ch(a, c);
        }
    }

    fn fetched_item(v: Value) -> crate::fleet::view::assistant::AItem {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn card_shows_question_answers_and_why() {
        let a = card_app();
        let lines = lines_of(&a, 120, 34);
        let head = &lines[row_with(&lines, "shop-app · checkout-v2")];
        assert!(
            head.contains("question · shadow · normal · waiting 12m"),
            "kind, level, care and how long it has waited on the header: {head}"
        );
        let needs = row_with(&lines, "OK to run it?");
        let answers = row_with(&lines, "1  Run it now");
        assert!(lines[answers + 1].contains("2  Hold until Monday"));
        assert!(lines[answers + 2].contains("3  Deploy without the purge"));
        let more = row_with(&lines, " ── more ──");
        let here = row_with(
            &lines,
            " Here        The session stopped on a question for you.",
        );
        let why = row_with(&lines, " Yours       Deletes data (always asked).");
        assert!(needs < more && more < here && here < why);

        // The list is not drawn behind the card.
        assert!(!lines.join("\n").contains("Projects"));
    }

    #[test]
    fn card_consequence_is_fixed_by_the_kind_of_stall() {
        for (stall, kind, lean, why) in [
            (
                "question",
                "question",
                "No pick     This one is yours to pick.",
                "the session stopped on a question for you.",
            ),
            (
                "permission",
                "wants your OK",
                "I'd do      Open the session and answer there.",
                "the session needs your OK to go on.",
            ),
            (
                // Its question names a deploy: no lean, however safe the rule.
                "offer",
                "offer",
                "No pick     A deploy is yours to decide.",
                "the session stopped on an offer.",
            ),
            (
                // Asking: a question, whatever stopped it.
                "loose_ends",
                "question",
                "No pick     This one is yours to pick.",
                "the session stopped on a question for you.",
            ),
            (
                "waiting",
                "waiting",
                // Without the session's words, what it waits on isn't guessed.
                "No pick     Tell it to carry on once that is done.",
                "the session is waiting for something and has no way to hear about it.",
            ),
            (
                "silent_end",
                "stopped partway",
                "No pick     A deploy is yours to decide.",
                "the session stopped after an error, with work left.",
            ),
            (
                "buried_ask",
                "asked earlier",
                "No pick     It kept working without your answer.",
                "it asked you something and didn't wait for the answer.",
            ),
        ] {
            let item = card_item(1, "held", |v| v["stall"] = json!(stall));
            let mut a = card_app_with(vec![item], vec![], vec![]);
            to_card(&mut a);
            let lines = lines_of(&a, 200, 50);
            let text = lines.join("\n");
            let head = &lines[row_with(&lines, "shop-app · checkout-v2")];
            assert!(
                head.contains(&format!("{kind} · shadow")),
                "{stall}: {head}"
            );
            assert!(text.contains(lean), "{stall}: {text}");
            assert!(
                text.contains(&format!(
                    " Here        {}{}",
                    why[..1].to_uppercase(),
                    &why[1..]
                )),
                "{stall}: {text}"
            );
            for gone in ["If you don't answer", "If you leave it", "What you can do"] {
                assert!(!text.contains(gone), "{stall}: {text}");
            }
        }
    }

    #[test]
    fn card_shows_what_it_would_say_only_in_shadow_numbered_when_it_is_an_answer() {
        let open = |kind: &str, reply: Value| {
            let item = card_item(1, kind, |v| v["reply"] = reply);
            let mut a = card_app_with(vec![item], vec![], vec![]);
            to_card(&mut a);
            screen(&a, 120, 34)
        };
        let text = open("would_reply", json!("Deploy without the purge"));
        assert!(
            text.contains("I'd say     3  Deploy without the purge"),
            "{text}"
        );
        // Held, with nothing of the owner's under it, on a deploy: no guess at all.
        let text = open("would_hold", json!("Hold until Monday"));
        assert!(text.contains("No pick   "), "{text}");
        assert!(!text.contains("My guess"), "{text}");
        let text = open("would_reply", json!("Ask the DBA first"));
        // Not one of the answers: first among them, the others after it.
        let lines: Vec<&str> = text.lines().collect();
        let at = lines
            .iter()
            .position(|l| l.contains("I'd say     1  Ask the DBA first"))
            .expect("first");
        assert!(lines[at + 1].contains("2  Run it now"), "{text}");
        // A shadow item with no reply, and an item that only waits for you, say nothing of it.
        for text in [
            open("would_hold", Value::Null),
            open("held", json!("never shown")),
        ] {
            assert!(text.contains(" No pick     "), "{text}");
        }
    }

    #[test]
    fn the_why_line_and_header_follow_the_kind() {
        let card = |kind: &str, level: &str, reply: Value| {
            let item = card_item(5, kind, |v| {
                v["level"] = json!(level);
                v["reply"] = reply;
            });
            let sent = matches!(kind, "handled" | "guessed");
            let mut a = if sent {
                card_app_with(vec![], vec![], vec![item])
            } else {
                card_app_with(vec![item], vec![], vec![])
            };
            if sent {
                to_sent_card(&mut a);
            } else {
                to_card(&mut a);
            }
            lines_of(&a, 120, 34)
        };
        let held = card("held", "shadow", Value::Null);
        assert!(held[row_with(&held, "shop-app · checkout-v2")].contains("waiting 12m"));
        row_with(&held, " Yours       Deletes data (always asked).");
        let would = card("would_reply", "shadow", json!("Run it now"));
        assert!(would[row_with(&would, "shop-app · checkout-v2")].contains("waiting 12m"));
        // The judge's reason is the why-line, not said again in Notes.
        row_with(&would, " Why         Deletes data (always asked).");
        assert_eq!(would.join("\n").matches("Deletes data").count(), 1);
        // An answered item: what it was asked, what it answered and why; no answers to pick.
        let sent = card("handled", "safe", json!("Run it now"));
        assert!(sent[row_with(&sent, "shop-app · checkout-v2")].contains("answered 12m ago"));
        row_with(&sent, "It asked    Deploy runs migration 0042");
        assert_eq!(
            sent[row_with(&sent, "I answered")].trim(),
            "I answered  \"Run it now\""
        );
        row_with(&sent, " Why         Deletes data (always asked).");
        let text = sent.join("\n");
        assert!(!text.contains("1  Run it now"), "{text}");
    }

    #[test]
    fn number_key_fills_but_does_not_send() {
        let mut a = card_app();
        assert_eq!(ch(&mut a, '2'), Action::None);
        assert_eq!(a.assistant.reply_text(), "Hold until Monday");
        assert!(a.input.is_empty(), "the list prompt takes nothing");
        assert!(screen(&a, 120, 34).contains("✓  Hold until Monday"));
        // Only enter sends.
        assert!(!a.assistant.writing());
        assert_eq!(
            act_line(&a, 120, 34),
            "its question mentions a delete and a deploy +1"
        );
        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "Hold until Monday".into(),
                force: false
            }
        );
        assert!(a.assistant.reply_text().is_empty());
    }

    #[test]
    fn reading_the_card_types_nothing_and_space_starts_writing() {
        let mut a = card_app();
        // Reading: a letter that is no command, or a number with no answer, does nothing.
        type_text(&mut a, "7zq");
        assert!(
            a.assistant.reply_text().is_empty(),
            "nothing typed goes anywhere"
        );
        let st = a.status_now(Instant::now()).expect("a hint");
        assert!(
            !st.error && st.text == "press space to write",
            "{}",
            st.text
        );
        // `space` writes: now every key is text, `o`, `t` and the numbers too.
        assert_eq!(ch(&mut a, ' '), Action::None);
        assert!(a.assistant.writing());
        type_text(&mut a, "ok, 2 it is");
        assert_eq!(a.assistant.reply_text(), "ok, 2 it is");
        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "ok, 2 it is".into(),
                force: false
            }
        );
    }

    #[test]
    fn enter_sends_typed_text_over_suggestion() {
        let mut a = card_app();
        ch(&mut a, '1');
        assert_eq!(a.assistant.reply_text(), "Run it now");
        // The owner's own words go in place of a tick.
        ch(&mut a, ' ');
        type_text(&mut a, "Run it now, but not on Friday");
        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "Run it now, but not on Friday".into(),
                force: false
            }
        );
        // Nothing written sends nothing and says so.
        let mut a = card_app();
        ch(&mut a, ' ');
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert!(!a.assistant.writing() && held_out(&mut a).is_empty());
    }

    #[test]
    fn esc_returns_to_the_list_with_selection_kept() {
        let mut a = card_app_with(
            vec![
                card_item(1, "held", |_| {}),
                item(
                    2,
                    "laptop-api refactor",
                    "shop-app",
                    "seo-fixes",
                    "held",
                    "Fix the typos?",
                ),
            ],
            vec![],
            vec![],
        );
        press(&mut a, KeyCode::Enter);
        press(&mut a, KeyCode::Down);
        press(&mut a, KeyCode::Right);
        assert!(a.assistant.card_open());
        assert!(screen(&a, 120, 34).contains("Fix the typos?"));
        assert_eq!(press(&mut a, KeyCode::Esc), Action::None);
        assert!(a.assistant.on_page(), "esc leaves the card, not the page");
        // The cursor is still on item 2.
        let lines = lines_of(&a, 120, 34);
        row_with(&lines, "❯ Fix the typos?");
        // Then the page, back on its project, then the mode.
        assert_eq!(press(&mut a, KeyCode::Esc), Action::None);
        assert_eq!(a.mode, ViewMode::Assistant);
        row_with(&lines_of(&a, 120, 34), "❯ shop-app ");
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.mode, ViewMode::State);
    }

    #[test]
    fn a_typed_reply_survives_one_esc() {
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "hold it");
        assert_eq!(press(&mut a, KeyCode::Esc), Action::None);
        assert_eq!(
            a.assistant.reply_text(),
            "hold it",
            "the first esc stops writing and keeps the words"
        );
        assert!(!a.assistant.writing());
        assert!(
            screen(&a, 120, 34).contains("OK to run it?"),
            "and the card stays open"
        );
        // Reading again: letters are commands, and the kept words are not touched.
        ch(&mut a, 'z');
        assert_eq!(a.assistant.reply_text(), "hold it");
        // The next says they were not sent, and one more leaves; they stay with the decision.
        press(&mut a, KeyCode::Esc);
        assert!(a.assistant.card_open());
        assert!(foot_of(&lines_of(&a, 120, 34))
            .contains("your words here are not sent: enter sends them"));
        press(&mut a, KeyCode::Esc);
        let text = screen(&a, 120, 34);
        assert!(
            a.assistant.on_page() && text.contains(" Decisions"),
            "the third esc leaves: {text}"
        );
        assert!(text.contains("You say    hold it"), "{text}");
        assert_eq!(a.mode, ViewMode::Assistant);
    }

    #[test]
    fn narrow_terminal_wraps_question_and_answers() {
        let mut a = card_app();
        ch(&mut a, '2');
        let lines = lines_of(&a, 60, 30);
        assert!(lines.iter().all(|l| l.chars().count() <= 60));
        let first = row_with(&lines, "Deploy runs migration");
        assert!(
            lines[first + 1].contains("years") || lines[first + 1].contains("orders"),
            "the question wraps onto the next row: {lines:#?}"
        );
        let answers: Vec<&String> = lines
            .iter()
            .filter(|l| ANSWERS.iter().any(|ans| l.contains(ans)))
            .collect();
        assert!(
            answers.len() >= 2,
            "three answers need more rows at 60: {answers:?}"
        );
        row_with(&lines, "✓  Hold until Monday");
        // What it needs is on two lines at most: the message under it has all of it.
        assert!(lines[first + 3].starts_with(" Going on "), "{lines:#?}");
    }

    #[test]
    fn a_no_store_item_says_its_text_is_not_kept() {
        let item = card_item(1, "held", |v| {
            v["text_stored"] = json!(false);
            v["question"] = Value::Null;
            v["suggested_answers"] = json!([]);
            v["reason"] = json!("");
            v["name"] = json!("");
        });
        let mut a = card_app_with(vec![item.clone()], vec![], vec![]);
        to_card(&mut a);
        let text = screen(&a, 120, 34);
        assert!(
            text.contains("(text isn't kept for this profile)"),
            "{text}"
        );
        assert!(!text.contains("OK to run it?"));
        assert!(
            !text.contains("Why I left it to you"),
            "no reason to show when none is kept: {text}"
        );
        // GET items/{id} may bring the live question: it replaces the placeholder, and the
        // answers typed still go to the same item.
        let mut live = item;
        live["question"] = json!("Which region should the deploy go to?");
        a.assistant_card_loaded(CardFetched {
            id: 1,
            item: Some(fetched_item(live)),
            recent: vec![],
        });
        let text = screen(&a, 120, 34);
        assert!(
            text.contains("Which region should the deploy go to?"),
            "{text}"
        );
        assert!(!text.contains("text isn't kept"), "{text}");
        // The session moved on: no live question, so the placeholder stays.
        let mut a = card_app_with(
            vec![card_item(1, "held", |v| {
                v["text_stored"] = json!(false);
                v["question"] = Value::Null;
            })],
            vec![],
            vec![],
        );
        press(&mut a, KeyCode::Enter);
        a.assistant_card_loaded(CardFetched {
            id: 1,
            item: None,
            recent: vec![],
        });
        assert!(screen(&a, 120, 34).contains("(text isn't kept for this profile)"));
    }

    #[test]
    fn a_stored_item_with_no_question_names_its_stall_not_a_missing_store() {
        let item = card_item(1, "held", |v| {
            v["question"] = Value::Null;
            v["stall"] = json!("permission");
        });
        let mut a = card_app_with(vec![item], vec![], vec![]);
        to_card(&mut a);
        let text = screen(&a, 120, 34);
        assert!(
            text.contains("Allow or deny what it wants to run."),
            "{text}"
        );
        assert!(!text.contains("Projects"), "the card, not the list: {text}");
        assert!(!text.contains("text isn't kept"), "{text}");
    }

    #[test]
    fn recent_is_the_sessions_conversation_with_the_ask_marked() {
        use crate::fleet::view::assistant::{Said, Who};
        let mut a = card_app();
        let said = |min: u64, who: Who, text: &str| Said {
            at: Some(NOW - min * 60_000),
            who,
            text: text.into(),
        };
        // Oldest first, as the transcript is; the ask came 12 minutes ago, a later line after.
        let transcript = vec![
            said(40, Who::Session, "line one (cut)"),
            said(30, Who::You, "ship the retention work tonight"),
            said(20, Who::Session, "Merged #218 after green CI"),
            said(15, Who::Assistant, "Run it now"),
            said(13, Who::Session, "Ready to deploy. Run it?"),
            said(12, Who::You, "Run it now"),
            said(11, Who::Session, "Waiting for you."),
        ];
        // "Run it now" is what the assistant sent this session earlier.
        let earlier = card_item(9, "handled", |v| {
            v["level"] = json!("safe");
            v["reply"] = json!("Run it now");
            v["created_at"] = json!(NOW - 15 * 60_000);
        });
        let ov = overview(vec![card_item(1, "held", |_| {})], vec![], vec![earlier]);
        load(&mut a, ov, vec![]);
        // The transcript can land before the item and activity: neither wipes the other.
        a.assistant_card_transcript(1, Some(transcript));
        a.assistant_card_loaded(CardFetched {
            id: 1,
            item: None,
            recent: vec![],
        });
        let lines = lines_of(&a, 120, 34);
        let recent_at = row_with(&lines, "Recent");
        let text = lines.join("\n");
        assert!(!text.contains("cut"), "only the last five: {text}");
        assert!(
            !text.contains("ship the retention"),
            "only the last five: {text}"
        );
        assert!(lines[row_with(&lines, "Merged #218")].contains("session"));
        let runs: Vec<&String> = lines[recent_at..]
            .iter()
            .filter(|l| l.contains("Run it now"))
            .collect();
        // The server's tag says which is the assistant's; the owner's same words stay "you".
        assert!(runs[0].contains("assistant"), "{}", runs[0]);
        assert!(runs[1].contains("you "), "{}", runs[1]);
        let ask = marked(&lines);
        assert!(
            ask > recent_at && lines[ask].contains("Ready to deploy"),
            "{text}"
        );
        let buf = rendered(&a, 120, 34);
        assert_eq!(
            buf[(0, ask as u16)].fg,
            Color::Rgb(0xff, 0xc1, 0x07),
            "amber"
        );
    }

    #[test]
    fn without_a_transcript_recent_is_the_assistants_activity_less_this_item() {
        use crate::fleet::view::assistant::Act;
        let mut a = card_app();
        let act = |at_min: u64, text: &str, item_id: Option<i64>, by_owner: bool| Act {
            at: NOW - at_min * 60_000,
            text: text.into(),
            item_id,
            by_owner,
        };
        a.assistant_card_loaded(CardFetched {
            id: 1,
            item: None,
            recent: vec![
                act(
                    12,
                    "Held for you: Deploy runs migration 0042",
                    Some(1),
                    false,
                ),
                act(20, "You took this session over", None, true),
                act(30, "Answered \"yes\"", Some(9), false),
            ],
        });
        let lines = lines_of(&a, 120, 34);
        row_with(&lines, "Assistant activity");
        let text = lines.join("\n");
        assert!(
            !text.contains("Held for you"),
            "this card's own entry: {text}"
        );
        assert!(lines[row_with(&lines, "You took this session over")].contains("you"));
        assert!(lines[row_with(&lines, "Answered")].contains("assistant"));
        assert!(!lines.iter().any(|l| l.starts_with('?')));
    }

    #[test]
    fn a_transcript_page_becomes_the_owners_and_the_sessions_lines() {
        use crate::fleet::transcript::{Block, TranscriptEntry, TranscriptPage};
        use crate::fleet::view::assistant::{said_lines, Who};
        let entry = |role: &str, blocks: Vec<Block>| TranscriptEntry {
            role: role.into(),
            at: Some("2026-12-19T09:14:00Z".into()),
            blocks,
            ..Default::default()
        };
        let text = |t: &str| Block::Text {
            text: t.into(),
            truncated: false,
        };
        let page = TranscriptPage {
            entries: vec![
                entry("user", vec![text("move to @remote")]),
                entry(
                    "assistant",
                    vec![Block::ToolUse {
                        id: "t".into(),
                        name: "Bash".into(),
                        input: json!({}),
                        truncated: false,
                    }],
                ),
                entry(
                    "user",
                    vec![Block::ToolResult {
                        tool_use_id: "t".into(),
                        text: "ok".into(),
                        is_error: false,
                        images: 0,
                        agent_id: None,
                        truncated: false,
                    }],
                ),
                TranscriptEntry {
                    meta: true,
                    ..entry("user", vec![text("<task-notification>")])
                },
                TranscriptEntry {
                    agent_id: Some("sub".into()),
                    ..entry("assistant", vec![text("a subagent's words")])
                },
                entry("assistant", vec![text("Moved.\nRe-arm it?")]),
                TranscriptEntry {
                    by_assistant: true,
                    ..entry("user", vec![text("yes, re-arm it")])
                },
            ],
            ..Default::default()
        };
        let lines = said_lines(&page);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(
            (lines[2].who, lines[2].text.as_str()),
            (Who::Assistant, "yes, re-arm it")
        );
        assert_eq!(
            (lines[0].who, lines[0].text.as_str()),
            (Who::You, "move to @remote")
        );
        assert_eq!(
            (lines[1].who, lines[1].text.as_str()),
            (Who::Session, "Moved.\nRe-arm it?"),
            "kept as written: the card shows the line it is about in full"
        );
        assert_eq!(lines[1].at, Some(1_797_671_640_000));
    }

    #[test]
    fn o_opens_the_session_and_t_takes_it_over_from_the_card() {
        let mut a = card_app();
        let Action::Attach(s) = ch(&mut a, 'o') else {
            panic!("o opens the session");
        };
        assert_eq!(s.info.session_id, "laptop-api refactor");
        assert_eq!(
            ch(&mut a, 't'),
            Action::AssistantDriving {
                session_id: "laptop-api refactor".into(),
                on: true
            }
        );
        a.assistant_driving("laptop-api refactor", true);
        assert_eq!(
            ch(&mut a, 't'),
            Action::AssistantDriving {
                session_id: "laptop-api refactor".into(),
                on: false
            }
        );
        // Writing a reply, o and t are text.
        ch(&mut a, ' ');
        type_text(&mut a, "so");
        assert_eq!(ch(&mut a, 't'), Action::None);
        assert_eq!(a.assistant.reply_text(), "sot");
    }

    #[test]
    fn u_and_w_are_offered_only_for_a_reply_the_assistant_sent() {
        // Sent, at a level that sends: both shown and working.
        for (kind, level) in [("handled", "safe"), ("guessed", "autopilot")] {
            let mut a = sent_card(kind, level);
            let text = screen(&a, 140, 34);
            assert!(
                text.contains("u undo") && text.contains("w wrong"),
                "{kind}: {text}"
            );
            assert_eq!(ch(&mut a, 'u'), Action::AssistantUndo(5), "{kind}");
            assert_eq!(ch(&mut a, 'w'), Action::None);
            assert!(
                screen(&a, 140, 34).contains("what was wrong? (optional)"),
                "w asks what was wrong"
            );
            type_text(&mut a, "wrong region");
            assert_eq!(
                press(&mut a, KeyCode::Enter),
                Action::AssistantWrong {
                    id: 5,
                    text: Some("wrong region".into())
                }
            );
            assert!(
                screen(&a, 140, 34).contains("OK to run it?"),
                "still on the card"
            );
        }
        // Not sent (a held item) or not at a sending level: neither offered, and the letters
        // are just text. (A shadow reply has `k`/`w` but no `u`: below.)
        let mut held = card_app();
        let mut shadow_level = sent_card("handled", "shadow");
        for a in [&mut held, &mut shadow_level] {
            let text = screen(a, 140, 34);
            assert!(
                !text.contains("u undo") && !text.contains("w wrong"),
                "{text}"
            );
            assert_eq!(ch(a, 'u'), Action::None);
            assert_eq!(ch(a, 'w'), Action::None);
            assert_eq!(ch(a, 'k'), Action::None);
            assert!(a.assistant.reply_text().is_empty(), "neither run nor typed");
            assert!(!a.assistant.writing());
        }
    }

    #[test]
    fn k_keeps_a_sent_reply_and_calls_a_would_reply_right() {
        for (kind, level) in [("handled", "safe"), ("guessed", "autopilot")] {
            let mut a = sent_card(kind, level);
            let text = screen(&a, 140, 34);
            assert!(text.contains("tab keep"), "{kind}: {text}");
            assert_eq!(ch(&mut a, 'k'), Action::AssistantConfirm(5), "{kind}");
        }
        // A shadow reply: right or wrong by hand, nothing to undo.
        let mut shadow = card_app_with(
            vec![card_item(1, "would_reply", |v| v["reply"] = json!("yes"))],
            vec![],
            vec![],
        );
        to_card(&mut shadow);
        let text = screen(&shadow, 140, 34);
        assert!(
            text.contains("k right · w wrong") && !text.contains("u undo"),
            "{text}"
        );
        assert_eq!(ch(&mut shadow, 'u'), Action::None);
        shadow.assistant.typing_mut().clear();
        assert_eq!(ch(&mut shadow, 'k'), Action::AssistantConfirm(1));
        assert_eq!(ch(&mut shadow, 'w'), Action::None);
        type_text(&mut shadow, "A is cheaper");
        assert_eq!(
            press(&mut shadow, KeyCode::Enter),
            Action::AssistantWrong {
                id: 1,
                text: Some("A is cheaper".into())
            }
        );
        // On the page, `k` on the open decision does the same; on a held item it is no command.
        let mut held = paged(mode_app());
        assert_eq!(ch(&mut held, 'k'), Action::None);
        let mut page = mode_app();
        to_project(&mut page, "shop-site");
        press(&mut page, KeyCode::Enter);
        press(&mut page, KeyCode::Down);
        assert_eq!(ch(&mut page, 'k'), Action::AssistantConfirm(2));
    }

    #[test]
    fn x_on_a_project_dismisses_its_suggestion() {
        let mut a = mode_app();
        assert_eq!(ch(&mut a, 'x'), Action::None, "shop-app has none");
        to_project(&mut a, "homelab");
        assert_eq!(
            ch(&mut a, 'x'),
            Action::AssistantDismissSuggestion {
                profile: "default".into(),
                project: "homelab".into()
            }
        );
    }

    #[test]
    fn figures_say_what_is_unreviewed() {
        let p = project(
            "default",
            "homelab",
            "safe",
            "relaxed",
            figures(json!({"sent": 11, "kept": 4, "unreviewed": 7})),
        );
        assert_eq!(
            crate::fleet::view::assistant::figures_text(&p),
            "11 sent · 4 kept · 7 unreviewed"
        );
    }

    #[test]
    fn a_409_on_the_card_asks_and_only_y_sends_anyway() {
        let mut a = card_app();
        let now = Instant::now();
        ch(&mut a, '1');
        let Action::AssistantAnswer { id, text, force } = send_held(&mut a) else {
            panic!("enter sends");
        };
        assert!(!force);
        // The words are back on the decision, and asked about when they go again.
        a.assistant_conflict(id, text.clone(), "the session has moved on".into(), now);
        assert!(!a.assistant.confirming() && !a.assistant.card_open());
        assert!(screen(&a, 140, 34).contains("tab your answers again"));
        press(&mut a, KeyCode::Right);
        later(&mut a, KeyCode::Tab);
        later(&mut a, KeyCode::Enter);
        assert!(a.assistant.confirming());
        let screen_text = screen(&a, 140, 34);
        assert!(
            screen_text.contains("y send · n cancel")
                && screen_text.contains("checkout-v2 has moved on"),
            "{screen_text}"
        );
        assert!(screen_text.contains("OK to run it?"), "what it is about");
        // Enter never confirms; neither do other keys.
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert_eq!(ch(&mut a, '2'), Action::None);
        assert!(a.assistant.confirming());
        assert_eq!(ch(&mut a, 'y'), Action::None, "held first");
        assert_eq!(
            held_out(&mut a).remove(0),
            Action::AssistantAnswer {
                id: 1,
                text,
                force: true
            }
        );
        assert!(!a.assistant.confirming());
        // `n` and esc cancel, and the answer stays.
        for key in [KeyCode::Char('n'), KeyCode::Esc] {
            let mut a = card_app();
            let why = "the session has moved on".to_owned();
            a.assistant_conflict(1, "Run it now".into(), why, now);
            later(&mut a, KeyCode::Tab);
            later(&mut a, KeyCode::Enter);
            assert!(a.assistant.confirming());
            assert_eq!(press(&mut a, key), Action::None);
            assert!(!a.assistant.confirming());
            assert!(screen(&a, 140, 34).contains("OK to run it?"), "{key:?}");
            assert_eq!(a.assistant.reply_text(), "Run it now");
        }
        let mut a = card_app();
        // A reply being typed on the card is never taken over by a late question (it is on the card).
        ch(&mut a, ' ');
        type_text(&mut a, "something else");
        a.assistant_conflict(
            1,
            "Run it now".into(),
            "the session has moved on".into(),
            now,
        );
        assert!(!a.assistant.confirming());
        assert_eq!(a.assistant.reply_text(), "something else");
        assert!(a
            .status_now(now)
            .is_some_and(|s| s.error && s.text.contains("checkout-v2 has moved on")));
    }

    #[test]
    fn the_cards_footer_lists_its_keys() {
        let a = card_app();
        let lines = lines_of(&a, 140, 34);
        let foot = foot_of(&lines);
        assert_eq!(
            foot.trim(),
            "1-3 pick · space write · → open · t take over · x off the list · ← back · ? keys"
        );
    }

    #[test]
    fn up_and_down_move_within_a_multi_line_reply_in_the_mode() {
        // `r` on the page, and `space` on the card: the arrows act on the reply, not on the
        // list prompt (which is empty and untouched).
        let mut list = paged(mode_app());
        ch(&mut list, 'r');
        let mut card = card_app();
        ch(&mut card, ' ');
        for a in [&mut list, &mut card] {
            a.assistant.typing_mut().set("one\ntwo");
            assert_eq!(a.assistant.typing_mut().cursor, 7);
            press(a, KeyCode::Up);
            assert_eq!(
                a.assistant.typing_mut().cursor,
                3,
                "up went to the first line"
            );
            press(a, KeyCode::Down);
            assert_eq!(a.assistant.typing_mut().cursor, 7, "and down to the second");
            assert!(a.input.is_empty() && a.input.cursor == 0);
        }
    }

    #[test]
    fn an_image_cannot_be_pasted_into_a_reply_in_the_mode() {
        for mut a in [
            {
                let mut a = mode_app();
                ch(&mut a, 'r');
                a
            },
            {
                let mut a = card_app();
                ch(&mut a, ' ');
                a
            },
        ] {
            type_text(&mut a, "see");
            let (draft, input) = (a.assistant.typing_mut().clone(), a.input.clone());
            a.add_image(std::path::PathBuf::from("/tmp/shot.png"), Instant::now());
            assert_eq!(
                *a.assistant.typing_mut(),
                draft,
                "no [Image #n] in the reply"
            );
            assert_eq!(a.input, input, "none in the list prompt either");
            let st = a.status_now(Instant::now()).expect("said why");
            assert!(st.error && st.text.contains("image"), "{}", st.text);
        }
    }

    #[test]
    fn pasted_text_goes_into_the_cards_reply_line() {
        let mut a = card_app();
        a.paste("use region B", Instant::now());
        assert_eq!(a.assistant.reply_text(), "use region B");
        assert!(a.input.is_empty());
    }

    #[test]
    fn leaving_the_mode_closes_the_card_and_drops_its_reply() {
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "half a reply");
        ctrl_s(&mut a);
        assert_eq!(a.mode, ViewMode::State);
        assert!(a.assistant.reply_text().is_empty());
        ctrl_n(&mut a);
        let text = screen(&a, 120, 34);
        assert!(
            !a.assistant.card_open() && !a.assistant.on_page() && text.contains(" Needs you"),
            "back on the first screen, not the card: {text}"
        );
    }

    #[test]
    fn the_card_asks_for_its_item_once() {
        let mut a = card_app();
        let req = a
            .assistant_card_wanted()
            .expect("a fetch for the open card");
        assert_eq!(req.id, 1);
        assert_eq!(req.session_id, "laptop-api refactor");
        assert_eq!(req.profile.as_deref(), Some("default"));
        assert!(a.assistant_card_wanted().is_none(), "once");
        // Not on the page at once (the cursor has to rest there), and a late answer is ignored.
        press(&mut a, KeyCode::Esc);
        assert!(a.assistant_card_wanted().is_none());
        a.assistant_card_loaded(CardFetched {
            id: 1,
            item: None,
            recent: vec![],
        });
        press(&mut a, KeyCode::Right);
        assert!(
            a.assistant_card_wanted().is_some(),
            "a fresh card fetches afresh"
        );
    }

    #[test]
    fn an_item_that_is_gone_says_so_and_esc_still_goes_back() {
        let mut a = card_app();
        load(&mut a, overview(vec![], vec![], vec![]), vec![]);
        let text = screen(&a, 120, 34);
        assert!(
            text.contains("no longer open") || text.contains("moved on"),
            "{text}"
        );
        assert_eq!(press(&mut a, KeyCode::Esc), Action::None);
        assert!(a.assistant.on_page());
        assert!(screen(&a, 120, 34).contains("resolved without you"));
    }

    // ---- the card: fix round 1 ----

    /// A card on a handled item the server has already resolved.
    fn resolved_card() -> App {
        let item = card_item(5, "handled", |v| {
            v["level"] = json!("safe");
            v["reply"] = json!("Run it now");
            v["resolution"] = json!("answered");
        });
        let mut a = card_app_with(vec![], vec![], vec![item]);
        to_sent_card(&mut a);
        a
    }

    #[test]
    fn enter_on_a_resolved_item_keeps_the_reply_and_sends_nothing() {
        let mut a = resolved_card();
        assert!(screen(&a, 120, 34).contains("OK to run it?"), "on the card");
        ch(&mut a, ' ');
        type_text(&mut a, "hello there");
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert_eq!(
            a.assistant.reply_text(),
            "hello there",
            "the words are still there"
        );
        let st = a.status_now(Instant::now()).expect("said why");
        assert!(
            st.error && st.text.contains("no longer open, nothing sent"),
            "{}",
            st.text
        );
    }

    #[test]
    fn enter_after_the_item_was_resolved_elsewhere_keeps_the_reply() {
        let now = Instant::now();
        // Resolved elsewhere and now listed as handled with its resolution.
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "use region B");
        let done = card_item(1, "handled", |v| {
            v["level"] = json!("safe");
            v["resolution"] = json!("answered");
        });
        load(&mut a, overview(vec![], vec![], vec![done]), vec![]);
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert_eq!(a.assistant.reply_text(), "use region B");
        assert!(a.status_now(now).is_some_and(|s| s.error));
        // Or gone from the lists altogether.
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "use region B");
        load(&mut a, overview(vec![], vec![], vec![]), vec![]);
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert_eq!(a.assistant.reply_text(), "use region B");
        assert!(a.status_now(now).is_some_and(|s| s.error));
    }

    #[test]
    fn a_refused_answer_puts_the_words_back() {
        use super::super::{answer_failed, Msg};
        // A refusal that is no question carries the words and why.
        let e = refused(409, "that item is already resolved");
        let Msg::AssistantRestore {
            id,
            text,
            reason,
            unconfirmed,
        } = answer_failed(1, "Run it now".into(), false, &e)
        else {
            panic!("the words come back");
        };
        assert_eq!((id, text.as_str()), (1, "Run it now"));
        assert_eq!((reason.as_str(), unconfirmed), ("already answered", false));
        // One that can be sent anyway is a question.
        let moved = "the session has moved on: send with \"force\": true to answer anyway";
        let msg = answer_failed(1, "Run it now".into(), false, &refused(409, moved));
        assert!(matches!(msg, Msg::AssistantConflict { .. }));

        // On the card the words are back, for `tab`...
        let mut a = card_app();
        // (It closed when it was sent; opened again by the time the refusal lands.)
        ch(&mut a, '1');
        assert!(matches!(send_held(&mut a), Action::AssistantAnswer { .. }));
        assert!(a.assistant.reply_text().is_empty() && a.assistant.on_page());
        let mut a = card_app();
        a.assistant_restore(1, "Run it now".into(), "why".into(), false, Instant::now());
        assert!(a.assistant.reply_text().is_empty());
        assert!(screen(&a, 120, 34).contains("You said    Run it now"));
        ch(&mut a, ' ');
        assert_eq!(a.assistant.reply_text(), "Run it now");
        // ...unless something else is typed by then, or another card is open.
        a.assistant_restore(1, "late".into(), "why".into(), false, Instant::now());
        assert_eq!(a.assistant.reply_text(), "Run it now", "typed text wins");
        let mut other = card_app();
        other.assistant_restore(
            2,
            "not this card's".into(),
            "why".into(),
            false,
            Instant::now(),
        );
        assert!(other.assistant.reply_text().is_empty());

        // On the page they are back on their decision, and go again from there.
        let mut a = paged(mode_app());
        ch(&mut a, 'r');
        type_text(&mut a, "use region B");
        assert_eq!(send_held(&mut a), answer(1, "use region B"));
        assert!(!a.assistant.writing() && a.assistant.reply_text().is_empty());
        a.assistant_restore(
            1,
            "use region B".into(),
            "can't reach the fleet server".into(),
            false,
            Instant::now(),
        );
        later(&mut a, KeyCode::Tab);
        assert_eq!(a.assistant.reply_text(), "use region B");
        let text = screen(&a, 120, 30);
        assert!(text.contains("You say    use region B"), "{text}");
        assert!(
            text.contains("not sent: can't reach the fleet server"),
            "{text}"
        );
        assert_eq!(send_held(&mut a), answer(1, "use region B"));
    }

    #[test]
    fn a_late_409_for_another_item_while_a_card_is_open_is_an_error_not_a_question() {
        let mut a = card_app_with(
            vec![
                card_item(1, "held", |_| {}),
                item(2, "laptop-SSE:RVRoutes", "shop-app", "other", "held", "Q?"),
            ],
            vec![],
            vec![],
        );
        to_card(&mut a);
        let now = Instant::now();
        a.assistant_conflict(
            2,
            "elsewhere".into(),
            "the session has moved on".into(),
            now,
        );
        assert!(!a.assistant.confirming());
        let st = a.status_now(now).expect("said so");
        assert!(
            st.error && st.text.contains("not sent: other has moved on"),
            "{}",
            st.text
        );
        // For the card's own item it waits there, and `enter` asks about the words it would send.
        a.assistant_conflict(
            1,
            "Run it now".into(),
            "the session has moved on".into(),
            now,
        );
        assert!(!a.assistant.confirming());
        later(&mut a, KeyCode::Tab);
        later(&mut a, KeyCode::Enter);
        assert!(a.assistant.confirming());
        let lines = lines_of(&a, 160, 34);
        let foot = foot_of(&lines);
        assert!(foot.contains("y send · n cancel"), "{foot}");
        row_with(&lines, "You say    Run it now");
        // A long answer is all there to read, over the question.
        ch(&mut a, 'n');
        a.assistant_interrupt(now);
        let long = "x".repeat(300);
        a.assistant_conflict(1, long, "the session has moved on".into(), now);
        later(&mut a, KeyCode::Tab);
        later(&mut a, KeyCode::Enter);
        let lines = lines_of(&a, 160, 34);
        let text = lines.join("").replace("exp", "");
        // And its start on the line of `y`, cut.
        assert_eq!(text.matches('x').count(), 300 + 29, "{text}");
        assert!(foot_of(&lines).contains("y send · n cancel"));
    }

    /// The card opened on a short terminal, with a long history under it.
    fn tall_card() -> App {
        use crate::fleet::view::assistant::{Said, Who};
        let mut a = card_app();
        let said = (0..5)
            .rev()
            .map(|n| Said {
                at: Some(NOW - (n + 13) * 60_000),
                who: Who::Session,
                text: format!("history line {n}"),
            })
            .collect();
        a.assistant_card_transcript(1, Some(said));
        a.width = 60;
        a.page = crate::fleet::view::ui::hit(
            &a,
            ratatui::layout::Rect::new(0, 0, 60, 17),
            Instant::now(),
            NOW,
        )
        .list_rows()
        .saturating_sub(1)
        .max(1);
        a
    }

    #[test]
    fn page_keys_scroll_the_card() {
        let mut a = tall_card();
        let top = lines_of(&a, 60, 17);
        assert!(top.iter().any(|l| l.contains("shop-app · checkout-v2")));
        assert!(
            !top.iter().any(|l| l.starts_with('?')),
            "the end of the card doesn't fit: {top:#?}"
        );
        assert!(top.iter().any(|l| l.trim() == "↓ more"), "{top:#?}");
        assert_eq!(press(&mut a, KeyCode::PageDown), Action::None);
        let first = lines_of(&a, 60, 17);
        assert!(!first.iter().any(|l| l.contains("shop-app · checkout-v2")));
        // To the end: the ask is there, and it stops (more presses change nothing).
        for _ in 0..6 {
            press(&mut a, KeyCode::PageDown);
        }
        let end = lines_of(&a, 60, 17);
        assert!(end
            .iter()
            .any(|l| l.starts_with('?') && l.contains("history line 0")));
        press(&mut a, KeyCode::PageDown);
        assert_eq!(lines_of(&a, 60, 17), end);

        // PageUp comes back to the top.
        for _ in 0..7 {
            press(&mut a, KeyCode::PageUp);
        }
        assert_eq!(lines_of(&a, 60, 17), top);
        // A single row at a time with the arrows.
        press(&mut a, KeyCode::Down);
        assert_eq!(a.assistant.card_scroll(), 1);
        press(&mut a, KeyCode::Up);
        assert_eq!(a.assistant.card_scroll(), 0);
    }

    #[test]
    fn the_mouse_wheel_scrolls_the_card_not_the_list_under_it() {
        use crossterm::event::MouseEventKind;
        let mut a = tall_card();
        let now = Instant::now();
        let wheel = |a: &mut App, kind| {
            a.handle_mouse(kind, crate::fleet::view::app::Pointer::Nothing, now);
        };
        wheel(&mut a, MouseEventKind::ScrollDown);
        assert_eq!(a.assistant.card_scroll(), 1);
        wheel(&mut a, MouseEventKind::ScrollDown);
        assert_eq!(a.assistant.card_scroll(), 2);
        wheel(&mut a, MouseEventKind::ScrollUp);
        wheel(&mut a, MouseEventKind::ScrollUp);
        wheel(&mut a, MouseEventKind::ScrollUp);
        assert_eq!(a.assistant.card_scroll(), 0, "not below the top");
        // Back on the list the cursor is where the card found it.
        press(&mut a, KeyCode::Esc);
        assert_eq!(ch(&mut a, 'x'), Action::AssistantDismiss(1));
    }

    #[test]
    fn esc_after_r_with_an_empty_line_ends_the_writing_and_commands_work_again() {
        let mut a = card_app();
        ch(&mut a, 'r');
        ch(&mut a, 'a');
        press(&mut a, KeyCode::Backspace);
        assert!(a.assistant.reply_text().is_empty());
        // `o` is text while writing.
        ch(&mut a, 'o');
        assert_eq!(a.assistant.reply_text(), "o");
        press(&mut a, KeyCode::Backspace);
        // The first esc ends the writing; the card stays.
        assert_eq!(press(&mut a, KeyCode::Esc), Action::None);
        assert!(screen(&a, 120, 34).contains("OK to run it?"));
        assert!(matches!(ch(&mut a, 'o'), Action::Attach(_)));
        // And the next leaves.
        press(&mut a, KeyCode::Esc);
        assert!(a.assistant.on_page());
    }

    // ---- the typing flow: space writes, enter reads ----

    fn fg_at(buf: &ratatui::buffer::Buffer, text: &str) -> (Color, bool) {
        let (x, y) = find(buf, text);
        let c = &buf[(x, y)];
        (c.fg, c.modifier.contains(Modifier::BOLD))
    }

    #[test]
    fn space_writes_to_the_open_decision_and_nowhere_on_the_first_screen() {
        // On the first screen there is nothing to write to; on a page, the open decision.
        let mut a = mode_app();
        assert_eq!(ch(&mut a, ' '), Action::None);
        assert!(!a.assistant.writing());
        assert!(a
            .status_now(Instant::now())
            .is_some_and(|s| s.text == "open a project to answer"));
        press(&mut a, KeyCode::Enter);
        assert_eq!(ch(&mut a, ' '), Action::None);
        assert!(a.assistant.on_page() && a.assistant.writing());
        let lines = lines_of(&a, 120, 30);
        assert!(
            lines.join("\n").contains("Deploy deletes 1,204"),
            "the decision"
        );
        assert_eq!(
            foot_of(&lines).trim(),
            "enter/esc stop writing · shift+enter new line"
        );
        // Letters are text now, under the decision.
        type_text(&mut a, "take the backup first");
        assert_eq!(a.assistant.reply_text(), "take the backup first");
        row_with(&lines_of(&a, 120, 30), "You say    take the backup first");
        assert_eq!(send_held(&mut a), answer(1, "take the backup first"));
    }

    #[test]
    fn enter_opens_the_card_for_reading() {
        let mut a = card_app();
        assert!(a.assistant.card_open() && !a.assistant.writing());

        // `t` takes over rather than typing.
        assert!(matches!(
            ch(&mut a, 't'),
            Action::AssistantDriving { on: true, .. }
        ));
        assert!(a.assistant.reply_text().is_empty());
    }

    #[test]
    fn a_picked_answer_has_the_tick_and_the_others_words_are_grey() {
        let mut a = card_app();
        let buf = rendered(&a, 120, 34);
        assert_eq!(fg_at(&buf, "2  Hold").0, Color::Rgb(0xb1, 0xb9, 0xf9));
        ch(&mut a, '2');
        let buf = rendered(&a, 120, 34);
        let (x, y) = find(&buf, "✓  Hold until Monday");
        // The tick and what goes out in the text's colour, and only those are bold.
        for dx in [0, 3] {
            let c = &buf[(x + dx, y)];
            assert_eq!(c.fg, Color::Reset);
            assert!(c.modifier.contains(Modifier::BOLD));
        }
        // The others can still be picked: their numbers keep the keys' colour.
        assert_eq!(fg_at(&buf, "1  Run").0, Color::Rgb(0xb1, 0xb9, 0xf9));
        assert_eq!(fg_at(&buf, "Run it now").0, Color::Rgb(0x99, 0x99, 0x99));
        let lines = lines_of(&a, 120, 34);
        assert_eq!(
            foot_of(&lines).trim(),
            "enter send · 1-3 pick another · space write · esc clear · → open · t take over · ← back · ? keys"
        );
    }

    #[test]
    fn a_sent_reply_card_offers_review_keys_and_no_picks() {
        let mut a = sent_card("handled", "safe");
        let lines = lines_of(&a, 140, 34);

        assert_eq!(
            foot_of(&lines).trim(),
            "tab keep · u undo · w wrong · space write · → open · t take over · ← back · ? keys"
        );
        // A number picks nothing on an answered item.
        ch(&mut a, '1');
        assert!(a.assistant.reply_text().is_empty() && !a.assistant.writing());
    }

    #[test]
    fn the_wrong_note_keeps_the_cursor_on_its_row_and_names_it() {
        let mut a = mode_app();
        to_project(&mut a, "shop-site");
        press(&mut a, KeyCode::Enter);
        press(&mut a, KeyCode::Down);
        ch(&mut a, 'w');
        let lines = lines_of(&a, 120, 30);
        row_with(&lines, "❯ Fix the typos?");
        assert_eq!(foot_of(&lines).trim(), "enter mark it wrong · esc drop it");
    }

    #[test]
    fn a_wrong_note_on_the_card_leaves_the_kept_reply_alone() {
        let mut a = sent_card("handled", "safe");
        ch(&mut a, ' ');
        type_text(&mut a, "also prune the logs");
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.assistant.reply_text(), "also prune the logs");
        // `w` starts the note on a line of its own; the words stay in sight.
        ch(&mut a, 'w');
        row_with(
            &lines_of(&a, 120, 40),
            " Note        what was wrong? (optional)",
        );
        row_with(&lines_of(&a, 120, 40), " You say     also prune the logs");
        type_text(&mut a, "never prune");
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.assistant.reply_text(), "also prune the logs");
        // Enter files only the note, and the reply is back after it.
        ch(&mut a, 'w');
        type_text(&mut a, "never prune");
        assert_eq!(
            press(&mut a, KeyCode::Enter),
            Action::AssistantWrong {
                id: 5,
                text: Some("never prune".into())
            }
        );
        assert_eq!(a.assistant.reply_text(), "also prune the logs");
    }

    #[test]
    fn a_number_never_replaces_a_reply_of_your_own() {
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "my own words");
        press(&mut a, KeyCode::Esc);
        ch(&mut a, '2');
        assert_eq!(a.assistant.reply_text(), "my own words");
        assert!(!a.assistant.writing());
        let st = a.status_now(Instant::now()).expect("a hint");
        assert_eq!(
            st.text,
            "it has your own words: space edits them, ctrl+c clears them"
        );
        // A picked answer left as it was is swapped by another number.
        let mut a = card_app();
        ch(&mut a, '1');
        ch(&mut a, '2');
        assert_eq!(a.assistant.reply_text(), "Hold until Monday");
        // The words go before it, and with them gone it is back.
        ch(&mut a, ' ');
        assert_eq!(a.assistant.reply_text(), "Hold until Monday");
        type_text(&mut a, "x");
        assert_eq!(a.assistant.reply_text(), "x");
        press(&mut a, KeyCode::Backspace);
        assert_eq!(a.assistant.reply_text(), "Hold until Monday");
    }

    #[test]
    fn enter_while_reading_sends_the_kept_words() {
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "hold it");
        press(&mut a, KeyCode::Esc);
        let lines = lines_of(&a, 140, 34);
        assert!(
            foot_of(&lines).contains("enter send · space edit · ctrl+c clear"),
            "{}",
            foot_of(&lines)
        );

        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "hold it".into(),
                force: false
            }
        );
        // With nothing kept, the footer doesn't offer it.
        let a = card_app();
        let lines = lines_of(&a, 140, 34);
        assert!(!foot_of(&lines).contains("enter"));
    }

    #[test]
    fn declining_send_anyway_gives_the_reply_back() {
        let mut a = paged(mode_app());
        a.assistant_conflict(
            1,
            "fix it".into(),
            "the session has moved on".into(),
            Instant::now(),
        );
        later(&mut a, KeyCode::Tab);
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert!(a.assistant.confirming());
        assert_eq!(ch(&mut a, 'n'), Action::None);
        assert!(!a.assistant.confirming());
        assert_eq!(a.assistant.reply_text(), "fix it");
        assert!(held_out(&mut a).is_empty());
    }

    #[test]
    fn a_reply_sent_from_the_card_closes_it_and_moves_to_the_next_that_needs_you() {
        let other = |id: i64, name: &str| {
            item(
                id,
                &format!("laptop-{name}"),
                "shop-app",
                name,
                "held",
                "Fix the meta tags?",
            )
        };
        let mut a = card_app_with(
            vec![
                card_item(1, "held", |_| {}),
                other(2, "seo-fixes"),
                other(3, "img-sizes"),
            ],
            vec![],
            vec![],
        );
        let on = |a: &App| a.assistant.card_id();
        to_card(&mut a);
        ch(&mut a, ' ');
        type_text(&mut a, "go");
        assert_eq!(send_held(&mut a), answer(1, "go"));
        assert!(a.assistant.on_page(), "the card closed");
        assert!(!a.assistant.writing());
        assert_eq!(on(&a), Some(2), "the next one that needs you");
        // The refusal waits on its own decision: the cursor goes on without it, and comes
        // back to it last.
        a.assistant_conflict(
            1,
            "go".into(),
            "the session has moved on".into(),
            Instant::now(),
        );
        assert_eq!(on(&a), Some(2));
        for (id, next) in [(2, 3), (3, 1)] {
            press(&mut a, KeyCode::Right);
            ch(&mut a, ' ');
            type_text(&mut a, "yes");
            assert_eq!(send_held(&mut a), answer(id, "yes"));
            assert_eq!(on(&a), Some(next));
        }
        // With no other, the cursor stays where it was.
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "go");
        later(&mut a, KeyCode::Enter);
        assert!(a.assistant.on_page());
        assert_eq!(on(&a), Some(1));
    }

    #[test]
    fn a_sent_cards_recent_marks_the_ask_it_answered_not_the_reply() {
        use crate::fleet::view::assistant::{Said, Who};
        let mut a = sent_card("handled", "safe");
        let said = |min: u64, who: Who, text: &str| Said {
            at: Some(NOW - min * 60_000),
            who,
            text: text.into(),
        };
        a.assistant_card_transcript(
            5,
            Some(vec![
                said(20, Who::Session, "Merged #218"),
                said(14, Who::Session, "Ready to deploy. Run it?"),
                said(12, Who::Assistant, "Run it now"),
                said(10, Who::Session, "Deployed."),
            ]),
        );
        let lines = lines_of(&a, 120, 34);
        let ask = marked(&lines);
        assert!(lines[ask].contains("Ready to deploy"), "{}", lines[ask]);
    }

    #[test]
    fn the_card_asks_for_the_transcript_on_the_sessions_machine() {
        let mut a = card_app();
        let req = a.assistant_card_wanted().expect("a fetch");
        let machine = a
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == req.session_id)
            .map(|s| s.machine.clone());
        assert!(machine.is_some());
        assert_eq!(req.machine, machine);
    }

    #[test]
    fn ctrl_v_on_the_card_asks_for_an_image_that_is_then_refused() {
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "see");
        let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(a.handle_key(ctrl_v, Instant::now()), Action::PasteImage);
        a.add_image(std::path::PathBuf::from("/tmp/shot.png"), Instant::now());
        assert_eq!(
            a.assistant.reply_text(),
            "see",
            "no [Image #n] in what is typed"
        );
        assert!(a.input.is_empty());
        let st = a.status_now(Instant::now()).expect("said why");
        assert!(st.error && st.text.contains("image"), "{}", st.text);
    }

    // ---- the card with the session's own question (its peek) ----

    pub(super) const FINDINGS: &str = "The review is back. The short version, then the \
        decisions that are yours:\n\n**Where your model helps:** copying the whole worktree \
        removes the 'what to carry' code (2 of the 9 live bugs gone).\n\n**Biggest gaps:**\n\
        - no target check before the source stops\n- no check of the result\n- tests that fake \
        the agent\n\nThe plan is 4 PRs, reliability first.";
    pub(super) const PLAN_Q: &str = "The review found 3 gaps. Which plan should I follow?";

    /// What the session's machine reads for the owner's case: the findings, then a question
    /// with three options and their descriptions.
    pub(super) fn plan_peek() -> pooltime_plugin::Peek {
        use pooltime_plugin::{OpenQuestion, Peek, Question, QuestionOption};
        let opt = |label: &str, d: &str| QuestionOption {
            label: label.into(),
            description: Some(d.into()),
            preview: None,
        };
        Peek {
            question: Some(OpenQuestion {
                tool_use_id: "t1".into(),
                at: None,
                questions: vec![Question {
                    question: PLAN_Q.into(),
                    header: Some("Plan".into()),
                    multi_select: false,
                    options: vec![
                        opt(
                            "All 4 PRs (Recommended)",
                            "Reliability first, then the whole-worktree copy, then real tests.",
                        ),
                        opt(
                            "Reliability only (PRs 1-2)",
                            "The pre-flight and the result check.",
                        ),
                        opt(
                            "Whole-worktree first",
                            "Simplify first, fix the gaps after.",
                        ),
                    ],
                }],
            }),
            last_text: Some(FINDINGS.into()),
            said: vec![FINDINGS.into()],
            transcript: true,
            ..Peek::default()
        }
    }

    /// The server's item for it: the one-line question, at `level` (`f` applied).
    pub(super) fn plan_item(id: i64, kind: &str, level: &str, f: impl FnOnce(&mut Value)) -> Value {
        let mut v = card_item(id, kind, |v| {
            v["level"] = json!(level);
            v["question"] = json!(format!(
                "answer: {PLAN_Q} (All 4 PRs (Recommended) · Reliability only (PRs 1-2) · \
                 Whole-worktree first)"
            ));
            v["suggested_answers"] = json!([]);
            v["reason"] = json!("listed for you");
        });
        f(&mut v);
        v
    }

    fn plan_card(item: Value) -> App {
        let mut a = card_app_with(vec![item], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, Some(plan_peek()));
        a
    }

    #[test]
    fn the_card_shows_what_the_session_said_and_its_options() {
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));
        let lines = lines_of(&a, 120, 45);
        let text = lines.join("\n");
        // The question in full, without the server's prefix and options summary, as what it
        // needs of the owner.
        let q = &lines[row_with(&lines, PLAN_Q)];
        assert!(!q.contains("answer:") && !q.contains("· Whole"), "{q}");
        // The session's own pick is the lean, at watch a rule of thumb.
        row_with(
            &lines,
            " Why         The session's own pick. A rule of thumb: at watch I haven't read it.",
        );
        // Numbered options, each with its description beside it, above the message.
        let one = &lines[row_with(&lines, "I'd say     1  All 4 PRs ")];
        assert!(
            one.contains("Reliability first, then the whole-worktree copy"),
            "{one}"
        );
        assert!(
            !text.contains("1  All 4 PRs (Recommended)"),
            "the mark says it: {text}"
        );
        assert!(lines[row_with(&lines, "2  Reliability only (PRs 1-2)")]
            .contains("The pre-flight and the result check."));
        row_with(&lines, "3  Whole-worktree first");
        let said = row_with(&lines, "The session said");
        assert!(row_with(&lines, "3  Whole-worktree first") < said);
        assert!(said < row_with(&lines, "Biggest gaps:"), "{text}");
        assert!(!text.contains("**"), "light markdown: {text}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with(" - no check of the result")),
            "bullets kept: {text}"
        );
        // Recent marks the message shown above, without its markdown.
        a.assistant_card_transcript(
            1,
            Some(vec![crate::fleet::view::assistant::Said {
                at: Some(NOW - 13 * 60_000),
                who: crate::fleet::view::assistant::Who::Session,
                text: FINDINGS.into(),
            }]),
        );
        let tall = lines_of(&a, 120, 80);
        let ask = &tall[marked(&tall)];
        assert!(
            ask.contains("The review is back.") && !ask.contains("**"),
            "{ask}"
        );
        // Notes in plain words.
        assert!(!text.contains("listed for you"), "{text}");
        let tall = tall.join("\n");
        for t in [
            " Level       At watch I only list things.",
            "             Raise the project to shadow (l) and I read the session before I suggest.",
            " Here        The session stopped on a question for you.",
        ] {
            assert!(tall.contains(t), "{t}: {tall}");
        }
        assert!(!tall.contains(" Yours "), "{tall}");
        let buf = rendered(&a, 120, 45);
        assert_eq!(
            fg_at(&buf, "1  All 4 PRs").0,
            Color::Rgb(0xb1, 0xb9, 0xf9),
            "a number in lavender"
        );
        // A number fills that option's label; the footer offers the three.
        assert!(screen(&a, 120, 45).contains("1-3 pick"));
        ch(&mut a, '2');
        assert_eq!(a.assistant.reply_text(), "Reliability only (PRs 1-2)");
        assert!(!a.assistant.writing());
    }

    #[test]
    fn a_number_never_replaces_the_owners_own_words_on_the_card() {
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));
        press(&mut a, KeyCode::Char(' '));
        type_text(&mut a, "mine");
        press(&mut a, KeyCode::Esc);
        ch(&mut a, '1');
        assert_eq!(a.assistant.reply_text(), "mine");
    }

    #[test]
    fn at_shadow_the_assistants_pick_is_marked_on_the_sessions_options() {
        let item = plan_item(1, "would_reply", "shadow", |v| {
            v["suggested_answers"] = json!(["All 4 PRs", "Reliability only (PRs 1-2)"]);
            v["reply"] = json!("Reliability only (PRs 1-2)");
            v["reason"] = json!("the owner asked for reliability first yesterday");
        });
        let a = plan_card(item);
        let lines = lines_of(&a, 120, 45);
        let text = lines.join("\n");
        let mine = &lines[row_with(&lines, "2  Reliability only (PRs 1-2)")];
        assert!(mine.starts_with(" I'd say     2  "), "{mine}");
        assert_eq!(text.matches("I'd say").count(), 1, "{text}");
        // One numbered list: the session's options, not the server's answers as well.
        let numbered: Vec<&String> = lines
            .iter()
            .filter(|l| {
                let t = l.trim_start().trim_start_matches("I'd say").trim_start();
                t.len() > 3 && t.as_bytes()[0].is_ascii_digit() && t[1..].starts_with("  ")
            })
            .collect();
        assert_eq!(numbered.len(), 3, "the three options only: {numbered:#?}");
        // And why, under them.
        row_with(
            &lines,
            " Why         The owner asked for reliability first yesterday.",
        );
    }

    #[test]
    fn answers_that_arent_the_sessions_options_keep_todays_list() {
        let item = plan_item(1, "would_reply", "shadow", |v| {
            v["suggested_answers"] = json!(["Do PR 1 now, the rest next week"]);
            v["reply"] = json!("Do PR 1 now, the rest next week");
        });
        let mut a = plan_card(item);
        let lines = lines_of(&a, 120, 45);
        let text = lines.join("\n");
        row_with(&lines, "·  All 4 PRs (Recommended)");
        row_with(&lines, "I'd say     1  Do PR 1 now, the rest next week");
        assert!(!text.contains("1  All 4"), "{text}");
        ch(&mut a, '1');
        assert_eq!(a.assistant.reply_text(), "Do PR 1 now, the rest next week");
    }

    #[test]
    fn without_the_peek_the_card_is_as_before() {
        let mut a = card_app_with(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, None);
        let text = screen(&a, 120, 45);
        assert!(!text.contains("The session said"), "{text}");
        // The server's question, without its `answer: ` prefix.
        assert!(text.contains("\n The review found 3 gaps"), "{text}");
        assert!(!text.contains("answer: The"), "{text}");
        // A peek for a card since closed or replaced is dropped.
        a.assistant_card_peek(2, Some(plan_peek()));
        assert!(!screen(&a, 120, 45).contains("The session said"));
    }

    #[test]
    fn a_long_card_scrolls_with_markers() {
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));
        let lines = lines_of(&a, 120, 16);
        assert!(
            lines.iter().any(|l| l.trim() == "↓ more"),
            "{}",
            lines.join("\n")
        );
        assert!(!lines.iter().any(|l| l.contains("↑ more")));
        a.width = 120;
        a.page = crate::fleet::view::ui::hit(
            &a,
            ratatui::layout::Rect::new(0, 0, 120, 16),
            Instant::now(),
            NOW,
        )
        .list_rows()
        .saturating_sub(1)
        .max(1);
        press(&mut a, KeyCode::PageDown);
        let lines = lines_of(&a, 120, 16);
        assert!(
            lines.iter().any(|l| l.contains("↑ more")),
            "{}",
            lines.join("\n")
        );
        assert!(a.assistant.card_scroll() > 0);
        // The markers have rows of their own: nothing else is on them.
        assert!(
            lines.iter().any(|l| l.trim() == "↑ more"),
            "{}",
            lines.join("\n")
        );
        let at = a.assistant.card_scroll();
        press(&mut a, KeyCode::Up);
        assert_eq!(a.assistant.card_scroll(), at - 1, "up scrolls one row");
        assert!(!a.assistant.writing(), "and doesn't start writing");
        // The peek landing again (lines come in above) goes back to the top.
        a.assistant_card_peek(1, Some(plan_peek()));
        assert_eq!(a.assistant.card_scroll(), 0);
    }

    #[test]
    fn l_on_the_card_opens_the_projects_level_picker() {
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));
        let lines = lines_of(&a, 160, 45);
        assert!(
            foot_of(&lines).contains("· l level ·"),
            "at watch the footer offers it"
        );
        ch(&mut a, 'l');
        let footer = screen(&a, 120, 45);
        assert!(footer.contains("level: off · [watch]"), "{footer}");
    }

    #[test]
    fn a_sent_reply_shows_the_line_it_answered_in_full() {
        use crate::fleet::view::assistant::{Said, Who};
        let mut a = sent_card("handled", "safe");
        a.assistant_card_transcript(
            5,
            Some(vec![
                Said {
                    at: Some(NOW - 13 * 60_000),
                    who: Who::Session,
                    text: "Migration is ready.\n\nIt deletes 1,204 old orders. Run it?".into(),
                },
                Said {
                    at: Some(NOW - 12 * 60_000),
                    who: Who::Assistant,
                    text: "Run it now".into(),
                },
            ]),
        );
        let lines = lines_of(&a, 120, 45);
        let said = row_with(&lines, "The session said");
        assert!(lines[said + 1].contains("Migration is ready."));
        assert!(lines[said + 2].trim().is_empty());
        assert!(lines[said + 3].contains("It deletes 1,204 old orders. Run it?"));
        row_with(&lines, "I answered  \"Run it now\"");
    }

    #[test]
    fn the_level_line_shows_only_while_the_level_is_watch() {
        // The project was raised to shadow after the item was listed at watch: the server looks
        // at it again, so the card no longer points at the level.
        let mut a = on_app();
        load(
            &mut a,
            overview(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]),
            vec![project(
                "default",
                "shop-app",
                "shadow",
                "normal",
                figures(json!({})),
            )],
        );
        ctrl_n(&mut a);
        to_card(&mut a);
        let text = screen(&a, 140, 45);
        assert!(text.contains("shadow · normal · waiting"), "{text}");
        assert!(
            text.contains(" Here        The session stopped on a question"),
            "{text}"
        );
        assert!(!text.contains("At watch"), "{text}");
        assert!(!text.contains("Shadow level"), "{text}");
        assert!(!text.contains("l level"), "{text}");
    }

    #[test]
    fn a_peek_from_after_the_owner_wrote_again_is_not_this_items() {
        let mut peek = plan_peek();
        peek.last_user_at = Some(NOW);
        let mut a = card_app_with(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, Some(peek));
        let text = screen(&a, 120, 45);
        assert!(!text.contains("The session said"), "{text}");
        assert!(
            !text.contains("Reliability first, then"),
            "no live options: {text}"
        );
        assert!(text.contains("\n The review found 3 gaps"), "{text}");
        assert!(!text.contains("1-3 pick"), "{text}");
    }

    #[test]
    fn a_question_item_without_an_open_question_falls_back() {
        let mut peek = plan_peek();
        peek.question = None;
        let mut a = card_app_with(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, Some(peek.clone()));
        let text = screen(&a, 120, 45);
        assert!(!text.contains("The session said"), "{text}");
        assert!(text.contains("\n The review found 3 gaps"), "{text}");
        // An offer stall has no question to wait for: its peek is used.
        let item = plan_item(1, "held", "watch", |v| v["stall"] = json!("offer"));
        let mut a = card_app_with(vec![item], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, Some(peek));
        assert!(screen(&a, 120, 45).contains("The session said"));
    }

    #[test]
    fn without_the_peek_the_session_said_comes_from_the_transcript_redacted() {
        use crate::fleet::view::assistant::{Said, Who};
        let mut a = card_app_with(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, None);
        a.assistant_card_transcript(
            1,
            Some(vec![Said {
                at: Some(NOW - 13 * 60_000),
                who: Who::Session,
                text: "Findings are in.\n\nThe token is xoxb-FAKE-0000-abcdef, rotate it.".into(),
            }]),
        );
        let lines = lines_of(&a, 120, 45);
        let said = row_with(&lines, "The session said");
        assert!(lines[said + 1].contains("Findings are in."));
        let text = lines.join("\n");
        assert!(!text.contains("FAKE-0000"), "masked: {text}");
        // The question stays the server's: no live options without the peek.
        assert!(text.contains("\n The review found 3 gaps"), "{text}");
    }

    #[test]
    fn several_questions_or_a_multi_select_are_listed_unnumbered() {
        let mut peek = plan_peek();
        let mut second = peek.question.as_ref().unwrap().questions[0].clone();
        second.header = Some("When".into());
        second.question = "When should it start?".into();
        peek.question.as_mut().unwrap().questions.push(second);
        let mut a = card_app_with(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, Some(peek.clone()));
        let lines = lines_of(&a, 120, 80);
        row_with(&lines, " When");
        row_with(&lines, "·  All 4 PRs (Recommended)");
        assert!(!lines.join("\n").contains("1  All 4"));
        assert!(foot_of(&lines).contains("space write ·"));
        assert!(!foot_of(&lines).contains("pick"), "{}", foot_of(&lines));
        ch(&mut a, '1');
        assert!(a.assistant.reply_text().is_empty(), "no number to pick");
        // One question, many answers: unnumbered too.
        let mut multi = plan_peek();
        multi.question.as_mut().unwrap().questions[0].multi_select = true;
        a.assistant_card_peek(1, Some(multi));
        let lines = lines_of(&a, 120, 80);
        row_with(&lines, "·  All 4 PRs (Recommended)");
        row_with(&lines, "(pick any)");
    }

    #[test]
    fn a_pick_made_before_the_peek_landed_stays_a_pick() {
        let item = plan_item(1, "held", "watch", |v| {
            v["suggested_answers"] = json!(["All 4 PRs", "Whole-worktree first"]);
        });
        let mut a = card_app_with(vec![item], vec![], vec![]);
        to_card(&mut a);
        ch(&mut a, '1');
        assert_eq!(a.assistant.reply_text(), "All 4 PRs");

        a.assistant_card_peek(1, Some(plan_peek()));
        let buf = rendered(&a, 120, 45);
        assert_eq!(
            fg_at(&buf, "✓  All 4 PRs"),
            (Color::Reset, true),
            "the picked option stands out"
        );
        ch(&mut a, '2');
        assert_eq!(a.assistant.reply_text(), "Reliability only (PRs 1-2)");
    }

    #[test]
    fn l_is_offered_only_where_it_acts() {
        let item = plan_item(1, "held", "watch", |v| v["project"] = json!(""));
        let mut a = card_app_with(vec![item], vec![], vec![]);
        to_card(&mut a);
        let foot = foot_of(&lines_of(&a, 160, 45)).clone();
        assert!(!foot.contains("l level"), "no project to raise: {foot}");
        // Not at shadow either.
        let a = plan_card(plan_item(1, "held", "shadow", |_| {}));
        let foot = foot_of(&lines_of(&a, 160, 45)).clone();
        assert!(!foot.contains("l level"), "{foot}");
    }

    #[test]
    fn a_sent_reply_doesnt_ask_for_the_peek() {
        let mut a = sent_card("handled", "safe");
        let req = a.assistant_card_wanted().unwrap();
        assert!(!req.peek);
        let mut b = card_app();
        assert!(b.assistant_card_wanted().unwrap().peek);
    }

    // ---- what is open, what you can do (the Fable pass) ----

    use super::super::ui::{GREEN, GREY};

    fn open_pr(number: u64, state: &str, passed: u32, failed: u32, pending: u32) -> PrInfo {
        PrInfo {
            number,
            url: format!("https://github.com/o/shop-app/pull/{number}"),
            title: format!("PR number {number}"),
            state: state.into(),
            checks_passed: passed,
            checks_failed: failed,
            checks_pending: pending,
            ..PrInfo::default()
        }
    }

    /// A finished session `sid` with these PRs and, when given, background work.
    fn done_session(sid: &str, prs: Vec<PrInfo>, running: Option<&str>) -> FleetSession {
        use crate::fleet::proto::{Activity, ActivityKind};
        FleetSession {
            machine: "laptop".into(),
            info: SessionInfo {
                session_id: sid.into(),
                name: sid.into(),
                state: SessionState::Done,
                prs,
                activity: running.map(|r| Activity {
                    kind: ActivityKind::Background,
                    label: format!("waiting on {r}"),
                    ..Activity::default()
                }),
                ..Default::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    /// An item of session `sid` about a `stall` with no question of its own.
    fn stall_item(id: i64, sid: &str, stall: &str) -> Value {
        let mut v = item(id, sid, "shop-app", sid, "held", "");
        v["question"] = Value::Null;
        v["stall"] = json!(stall);
        v["level"] = json!("watch");
        v["reason"] = json!("listed for you");
        v
    }

    /// The mode with these sessions in the fleet and these items.
    fn open_app(sessions: Vec<FleetSession>, needs: Vec<Value>, check: Vec<Value>) -> App {
        let mut a = on_app();
        let mut snap = a.snap.clone();
        snap.sessions.extend(sessions);
        a.set_snapshot(snap);
        load(&mut a, overview(needs, check, vec![]), vec![]);
        ctrl_n(&mut a);
        a
    }

    #[test]
    fn a_loose_end_row_names_what_the_session_left_open() {
        let cases: Vec<(Vec<PrInfo>, Option<&str>, &str)> = vec![
            (
                vec![open_pr(412, "open", 14, 0, 0)],
                None,
                "Left open: #412 open · checks passed",
            ),
            (
                vec![open_pr(412, "open", 9, 2, 0)],
                None,
                "Left open: #412 open · 2 checks failed",
            ),
            (
                vec![open_pr(412, "open", 3, 0, 2)],
                None,
                "Left open: #412 open · checks running",
            ),
            (
                vec![open_pr(412, "open", 0, 0, 0)],
                None,
                "Left open: #412 open",
            ),
            (
                vec![open_pr(412, "draft", 4, 0, 0)],
                None,
                "Left open: #412 draft",
            ),
            (
                vec![
                    open_pr(1, "open", 1, 0, 0),
                    open_pr(2, "open", 0, 1, 0),
                    open_pr(3, "draft", 0, 0, 0),
                ],
                None,
                "Left open: 3 PRs · 1 with failed checks",
            ),
            // Merged and closed PRs aren't open.
            (
                vec![open_pr(9, "merged", 4, 0, 0)],
                Some("1 monitor"),
                "Still running: 1 monitor",
            ),
            (
                vec![open_pr(2101, "open", 8, 0, 3)],
                Some("1 subagent"),
                "Left open: #2101 open · checks running · still running: 1 subagent",
            ),
            (vec![], None, "Left something open"),
        ];
        for (prs, running, want) in cases {
            let a = paged(open_app(
                vec![done_session("s-loose", prs, running)],
                vec![],
                vec![stall_item(1, "s-loose", "loose_ends")],
            ));
            let lines = lines_of(&a, 140, 30);
            let row = &lines[row_with(&lines, "To check") + 1];
            assert!(row.contains(want), "{want}: {row}");
        }
        // Not in the snapshot at all.
        let a = paged(open_app(
            vec![],
            vec![],
            vec![stall_item(1, "s-gone", "loose_ends")],
        ));
        let lines = lines_of(&a, 140, 30);
        assert!(lines[row_with(&lines, "To check") + 1].contains("Left something open"));
    }

    #[test]
    fn waiting_buried_and_asking_decisions_say_what_they_are_about() {
        let mut asks = stall_item(3, "s-ask", "loose_ends");
        asks["question"] = json!("Which branch for the follow-up?");
        let mut buried = stall_item(2, "s-buried", "buried_ask");
        buried["question"] = json!("Export archived routes too?");
        let mut wait = done_session("s-wait", vec![open_pr(88, "open", 9, 0, 0)], None);
        wait.info.detail = Some("PR #88 is up. Waiting on CI to go green.".into());
        let mut a = open_app(
            vec![
                wait,
                done_session("s-queue", vec![], None),
                done_session("s-ask", vec![open_pr(431, "open", 6, 0, 0)], None),
                done_session("s-buried", vec![], None),
            ],
            vec![
                stall_item(1, "s-wait", "waiting"),
                stall_item(4, "s-queue", "waiting"),
                buried,
                asks,
            ],
            vec![],
        );
        press(&mut a, KeyCode::Enter);
        // Each on its page says what it is about, and what it would take.
        let lines = lines_of(&a, 140, 40);
        // The checks passed: there is an answer ready, and it is first.
        row_with(&lines, "❯ A nudge: the checks passed and it doesn't know.");
        let at = row_with(&lines, "s-buried · 12m");
        assert!(lines[at].contains("Export archived routes too?"));
        assert!(lines[at].contains("no suggestion"));
        assert!(lines[row_with(&lines, "s-ask · 12m")].contains("Which branch for the follow-up?"));
        // What it waits on isn't guessed: named once a look at the session finds it.
        let at = row_with(&lines, "s-queue · 12m");
        assert!(!lines[at].contains("merge queue"), "{}", lines[at]);
        press(&mut a, KeyCode::End);
        assert_eq!(a.assistant.card_id(), Some(4));
        a.assistant_card_peek(
            4,
            Some(pooltime_plugin::Peek {
                said: vec!["Waiting on the merge queue, then I'll tag it.".into()],
                transcript: true,
                ..pooltime_plugin::Peek::default()
            }),
        );
        let lines = lines_of(&a, 140, 40);
        let at = row_with(&lines, "s-queue · 12m");
        assert!(
            lines[at..].iter().any(|l| l.contains("the merge queue")),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_loose_end_card_names_the_pr_and_what_can_be_done() {
        let mut a = open_app(
            vec![done_session(
                "s-rel",
                vec![open_pr(412, "open", 14, 0, 0)],
                None,
            )],
            vec![],
            vec![stall_item(1, "s-rel", "loose_ends")],
        );
        to_any_card(&mut a);
        let lines = lines_of(&a, 140, 45);
        let text = lines.join("\n");
        let head = row_with(&lines, "shop-app · s-rel");
        assert!(lines[head].contains("left open · watch · normal · open 12m"));
        assert_eq!(
            lines[head + 2].trim(),
            "Left open: #412 open · checks passed"
        );
        let pr = &lines[row_with(&lines, "#412  PR number 412")];
        assert!(pr.starts_with(" PR          #412"), "{pr}");
        assert!(pr.ends_with("open · 14 checks passed"), "{pr}");
        // In the session list's PR colours: green for open and passing.
        let buf = rendered(&a, 140, 45);
        assert_eq!(fg_at(&buf, "open · 14 checks").0, GREEN);
        assert_eq!(fg_at(&buf, "#412  PR").0, GREY);
        assert_eq!(
            lines[head + 3].trim(),
            "I found no question. #412 is ready and not merged."
        );
        assert_eq!(
            fg_at(&buf, "I found no question").0,
            GREY,
            "nothing needed: grey"
        );
        // A merge is never a rule of thumb.
        assert!(lines[head + 4].is_empty());
        let lean = &lines[head + 5];
        assert!(
            lean.starts_with(" No pick     Merging is yours to decide."),
            "{lean}"
        );
        assert!(lean.ends_with("b look at #412"), "{lean}");
        // Its checks passed: nothing to wait for.
        assert_eq!(lines[head + 6].trim(), "1  Merge it");
        assert_eq!(lines[head + 7].trim(), "2  Close it");
        row_with(&lines, " ── more ──");
        let here = row_with(
            &lines,
            " Here        The session stopped with a pull request still open.",
        );
        assert_eq!(lines[here + 1].trim(), "I found no question for you.");
        row_with(&lines, "At watch I only list things.");
        for gone in [
            "What you can do",
            "Ready-made",
            "If you leave it",
            "If you don't answer",
        ] {
            assert!(!text.contains(gone), "{gone}: {text}");
        }
        assert_eq!(
            foot_of(&lines).trim(),
            "1-2 pick · space write · b open PR · → open · t take over · l level · x off the list · ← back · ? keys"
        );
    }

    #[test]
    fn a_needs_you_heading_is_amber_and_a_running_card_names_the_work() {
        use pooltime_plugin::Peek;
        let mut a = open_app(
            vec![done_session("s-vlan", vec![], Some("1 monitor"))],
            vec![],
            vec![stall_item(1, "s-vlan", "loose_ends")],
        );
        to_any_card(&mut a);
        let lines = lines_of(&a, 140, 45);
        let head = row_with(&lines, "shop-app · s-vlan");
        assert!(lines[head].contains("still running · watch"));
        assert_eq!(
            lines[head + 3].trim(),
            "Nothing. It carries on when the work reports back."
        );
        row_with(&lines, " Running     1 monitor");
        // Under an hour after its last word: leave it.
        assert!(lines[head + 5].starts_with(" I'd do      Leave it."));
        // No PR: no merge words, no `b`.
        assert!(!lines.join("\n").contains("Merge it"));
        assert!(!foot_of(&lines).contains("b open PR"));
        // A waiting item needs you: its words are amber.
        let mut a = open_app(
            vec![done_session("s-wait", vec![], None)],
            vec![stall_item(1, "s-wait", "waiting")],
            vec![],
        );
        to_any_card(&mut a);
        a.assistant_card_peek(
            1,
            Some(Peek {
                said: vec!["The PR is up. Waiting on the merge queue, then I'll tag it.".into()],
                transcript: true,
                ..Peek::default()
            }),
        );
        let lines = lines_of(&a, 140, 45);
        let head = row_with(&lines, "shop-app · s-wait");
        assert!(lines[head].contains("waiting · watch"));
        let needs = &lines[head + 2];
        assert_eq!(
            needs.trim(),
            "A nudge, when what it waits on is done.",
            "the title says all of it"
        );
        assert_eq!(
            lines[head + 3].trim(),
            "Going on    It said \"Waiting on the merge queue, then I'll tag it\""
        );
        assert_eq!(
            lines[head + 4].trim(),
            "It has no watch running, so nothing will tell it"
        );
        // Not CI: only "carry on" as a ready-made reply.
        assert!(!lines.join("\n").contains("CI is done"));
        assert!(lines.iter().any(|l| l.trim() == "1  Carry on"));
        // Short, and all of it quoted: not said twice.
        assert!(!lines.iter().any(|l| l.trim() == "The session said"));
        let buf = rendered(&a, 140, 45);
        // Its title says it: no line under it repeats it.
        assert!(fg_at(&buf, "A nudge, when").1);
    }

    #[test]
    fn a_number_on_a_card_without_options_fills_a_ready_made_reply() {
        let mut a = open_app(
            vec![done_session(
                "s-rel",
                vec![open_pr(412, "open", 14, 0, 0)],
                None,
            )],
            vec![],
            vec![stall_item(1, "s-rel", "loose_ends")],
        );
        to_any_card(&mut a);
        assert_eq!(ch(&mut a, '1'), Action::None, "nothing is sent");
        assert_eq!(a.assistant.reply_text(), "Merge it");
        assert!(!a.assistant.writing());
        // Another number picks another.
        ch(&mut a, '2');
        assert_eq!(a.assistant.reply_text(), "Close it");
        // Words of the owner's own never are.
        ch(&mut a, ' ');
        type_text(&mut a, "merge after lunch");
        press(&mut a, KeyCode::Esc);
        ch(&mut a, '1');
        assert_eq!(a.assistant.reply_text(), "merge after lunch");
        // Enter sends them.
        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "merge after lunch".into(),
                force: false
            }
        );
        // The other kinds' words.
        // A waiting one only when it waits on CI or the checks: the words name CI.
        for (stall, said, want) in [
            (
                "waiting",
                Some("Waiting on CI to go green."),
                vec!["CI is done, carry on"],
            ),
            (
                "waiting",
                Some("Waiting on the checks."),
                vec!["CI is done, carry on"],
            ),
            (
                "waiting",
                Some("Waiting on the merge queue."),
                vec!["Carry on"],
            ),
            ("waiting", None, vec!["Carry on"]),
            ("offer", None, vec!["Yes, go ahead", "No, leave it"]),
            ("silent_end", None, vec!["Carry on"]),
            ("question", None, vec![]),
        ] {
            let mut s = done_session("s-x", vec![], None);
            s.info.detail = said.map(Into::into);
            let mut a = open_app(vec![s], vec![stall_item(1, "s-x", stall)], vec![]);
            to_any_card(&mut a);
            for (n, words) in want.iter().enumerate() {
                ch(&mut a, char::from(b'1' + n as u8));
                assert_eq!(a.assistant.reply_text(), *words, "{stall}");
            }
            let text = screen(&a, 140, 45);
            assert_eq!(
                text.lines()
                    .any(|l| l.contains("             ✓  ") || l.contains("I'd say     ✓  ")),
                !want.is_empty(),
                "{stall}: {text}"
            );
        }
    }

    #[test]
    fn x_on_a_card_takes_it_off_the_list_and_u_brings_it_back() {
        let two = || {
            open_app(
                vec![
                    done_session("s-a", vec![open_pr(1, "open", 1, 0, 0)], None),
                    done_session("s-b", vec![open_pr(2, "open", 1, 0, 0)], None),
                ],
                vec![],
                vec![
                    stall_item(1, "s-a", "loose_ends"),
                    stall_item(2, "s-b", "loose_ends"),
                ],
            )
        };
        let mut a = two();
        to_any_card(&mut a);
        assert_eq!(ch(&mut a, 'x'), Action::AssistantDismiss(1));
        assert!(!a.assistant.card_open(), "back on the page");
        assert_eq!(a.assistant.card_id(), Some(2), "on the next row");
        assert_eq!(ch(&mut a, 'u'), Action::AssistantBringBack(1));
        // Not with the owner's words on the line.
        press(&mut a, KeyCode::Right);
        ch(&mut a, ' ');
        type_text(&mut a, "keep this");
        press(&mut a, KeyCode::Esc);
        assert_eq!(ch(&mut a, 'x'), Action::None);
        assert!(a.assistant.card_open());
        // A sent reply isn't dismissed from its card.
        let mut sent = sent_card("handled", "safe");
        assert_eq!(ch(&mut sent, 'x'), Action::None);
        // On the last row the cursor goes to the row before it.
        let mut a = two();
        press(&mut a, KeyCode::Enter);
        press(&mut a, KeyCode::End);
        press(&mut a, KeyCode::Right);
        assert_eq!(ch(&mut a, 'x'), Action::AssistantDismiss(2));
        assert_eq!(a.assistant.card_id(), Some(1), "on the row before");
    }

    #[test]
    fn a_draft_pr_gets_no_ready_made_replies() {
        let mut a = open_app(
            vec![done_session(
                "s-d",
                vec![open_pr(7, "draft", 0, 0, 0)],
                None,
            )],
            vec![],
            vec![stall_item(1, "s-d", "loose_ends")],
        );
        to_any_card(&mut a);
        let lines = lines_of(&a, 140, 45);
        assert!(!lines.join("\n").contains("Merge it"));
        // Its keys are in the footer.
        assert_eq!(
            foot_of(&lines).trim(),
            "space write · b open PR · → open · t take over · l level · x off the list · ← back · ? keys"
        );
        ch(&mut a, '1');
        assert!(a.assistant.reply_text().is_empty());
    }

    #[test]
    fn a_permission_card_names_what_runs_once() {
        use pooltime_plugin::{Peek, ToolCall, ToolStatus};
        let card = |question: Option<&str>| {
            let mut v = stall_item(1, "s-p", "permission");
            v["question"] = question.map_or(Value::Null, |q| json!(q));
            let mut a = open_app(vec![done_session("s-p", vec![], None)], vec![v], vec![]);
            to_any_card(&mut a);
            a.assistant_card_peek(
                1,
                Some(Peek {
                    tools: vec![ToolCall {
                        name: "Bash".into(),
                        summary: "npm run build".into(),
                        status: ToolStatus::Running,
                    }],
                    transcript: true,
                    ..Peek::default()
                }),
            );
            lines_of(&a, 140, 45).join("\n")
        };
        let text = card(Some("Claude wants to run: npm publish"));
        assert!(text.contains(" Allow or deny: npm publish"), "{text}");
        assert_eq!(text.matches("npm publish").count(), 1, "{text}");
        // Without the question, the running tool says what.
        assert!(card(None).contains("Allow or deny: npm run build"));
    }

    #[test]
    fn an_item_listed_before_a_raise_says_so_until_it_is_looked_at_again() {
        let on_stall = |stall: &str, level: &str, reason: &str| {
            let mut it = stall_item(1, "s-a", stall);
            it["project"] = json!("homelab");
            it["level"] = json!(level);
            it["reason"] = json!(reason);
            let mut a = open_app(vec![done_session("s-a", vec![], None)], vec![], vec![]);
            load(
                &mut a,
                overview(vec![it], vec![], vec![]),
                vec![project(
                    "default",
                    "homelab",
                    "shadow",
                    "normal",
                    figures(json!({})),
                )],
            );
            a.assistant_step(-10);
            to_any_card(&mut a);
            lines_of(&a, 160, 45).join("\n")
        };
        let at = |level: &str, reason: &str| on_stall("offer", level, reason);
        let listed = " Level       Listed at watch, before the level went up.";
        let first = at("watch", "listed for you");
        assert!(first.contains(listed), "{first}");
        // Not on a prompt the assistant never answers.
        assert!(!on_stall("permission", "watch", "listed for you").contains("Listed at"));
        // Looked at again and left to the owner: at the new level, with the judge's reason.
        let left = at("shadow", "the owner decides releases");
        assert!(!left.contains("Listed at"), "{left}");
        assert!(
            left.contains(" Yours       The owner decides releases."),
            "{left}"
        );
    }

    #[test]
    fn left_with_the_picker_or_a_confirm_open_is_theirs() {
        // The picker on a card: ← chooses, the card stays.
        let mut a = card_app();
        ch(&mut a, 'l');
        assert!(a.assistant_picker_detail().is_some());
        press(&mut a, KeyCode::Left);
        assert!(a.assistant.card_open(), "the card stays");
        assert!(a.assistant_picker_detail().is_some(), "the picker stays");
        press(&mut a, KeyCode::Esc);
        assert!(a.assistant.card_open());
        // A confirm waiting for `y`: ← neither sends nor leaves.
        let mut a = card_app();
        a.assistant_conflict(
            1,
            "go ahead".into(),
            "the session has moved on".into(),
            Instant::now(),
        );
        later(&mut a, KeyCode::Tab);
        later(&mut a, KeyCode::Enter);
        assert!(a.assistant.confirming());
        assert_eq!(press(&mut a, KeyCode::Left), Action::None);
        assert!(a.assistant.confirming());
        assert_eq!(a.mode, ViewMode::Assistant);
    }

    #[test]
    fn a_question_cards_numbers_pick_its_options_and_its_layout_holds_while_read() {
        let mut a = card_app_with(vec![plan_item(1, "held", "shadow", |_| {})], vec![], vec![]);
        to_card(&mut a);
        // Before the peek: the question as the server has it, in the question layout.
        let before = lines_of(&a, 120, 45);
        let q = row_with(&before, "The review found 3 gaps");
        assert!(!before.join("\n").contains("What you can do"));
        assert!(!before.join("\n").contains("Ready-made"));
        a.assistant_card_peek(1, Some(plan_peek()));
        let after = lines_of(&a, 120, 45);
        assert!(!after.join("\n").contains("What you can do"));
        assert!(!after.join("\n").contains("Ready-made"));
        // The question stays where it was, under what the session said.
        assert!(row_with(&after, "The review found 3 gaps") >= q);
        // The numbers pick the session's options, never ready-made words.
        ch(&mut a, '1');
        assert_eq!(a.assistant.reply_text(), "All 4 PRs");
    }

    #[test]
    fn b_opens_the_first_open_pr_from_the_card_or_the_row() {
        let url = "https://github.com/o/shop-app/pull/2";
        let mut a = open_app(
            vec![done_session(
                "s-a",
                vec![open_pr(1, "draft", 0, 0, 0), open_pr(2, "open", 1, 0, 0)],
                None,
            )],
            vec![],
            vec![stall_item(1, "s-a", "loose_ends")],
        );
        // On its row of the page, then on its card.
        press(&mut a, KeyCode::Enter);
        press(&mut a, KeyCode::Down);
        assert_eq!(ch(&mut a, 'b'), Action::OpenUrl(url.into()));
        press(&mut a, KeyCode::Right);
        assert!(a.assistant.card_open());
        assert_eq!(ch(&mut a, 'b'), Action::OpenUrl(url.into()));
        // Not a plain web link: not opened.
        let mut bad = open_pr(3, "open", 1, 0, 0);
        bad.url = "file:///etc/passwd".into();
        let mut a = open_app(
            vec![done_session("s-a", vec![bad], None)],
            vec![],
            vec![stall_item(1, "s-a", "loose_ends")],
        );
        press(&mut a, KeyCode::Enter);
        press(&mut a, KeyCode::Down);
        assert_eq!(ch(&mut a, 'b'), Action::None);
        assert!(a.status_now(Instant::now()).unwrap().error);
        assert!(!foot_of(&lines_of(&a, 140, 30)).contains("b PR"));
    }

    #[test]
    fn left_on_a_card_goes_back_and_the_words_stay() {
        let mut a = card_app();
        press(&mut a, KeyCode::Left);
        assert!(!a.assistant.card_open(), "back to the list");
        assert_eq!(a.mode, ViewMode::Assistant);
        // While writing, ← moves in the text.
        let mut a = card_app();
        ch(&mut a, ' ');
        type_text(&mut a, "ab");
        press(&mut a, KeyCode::Left);
        assert!(a.assistant.card_open());
        assert_eq!(a.assistant.typing_mut().cursor, 1);
        press(&mut a, KeyCode::Esc);
        press(&mut a, KeyCode::Left);
        assert!(!a.assistant.card_open());
        assert_eq!(a.assistant.reply_text(), "ab");
    }

    #[test]
    fn a_permission_card_leads_with_open() {
        let mut v = stall_item(1, "s-p", "permission");
        v["question"] = json!("Claude wants to run: npm publish");
        let mut a = open_app(vec![done_session("s-p", vec![], None)], vec![v], vec![]);
        to_any_card(&mut a);
        let lines = lines_of(&a, 140, 40);
        let lean = &lines[row_with(&lines, " I'd do ")];
        assert!(
            lean.contains("Open the session and answer there."),
            "{lean}"
        );
        assert!(lean.ends_with("tab open"), "{lean}");
        row_with(
            &lines,
            " Why         I never answer these for you, and a typed line may not reach the prompt.",
        );
        assert!(!lines.join("\n").contains("rule of thumb"));
        assert_eq!(
            foot_of(&lines).trim(),
            "tab open · space write · t take over · x off the list · ← back · ? keys"
        );

        // Tab opens it, as → and o do; never a one-key yes.
        let Action::Attach(s) = a.handle_key(
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            Instant::now() + Duration::from_secs(1),
        ) else {
            panic!("tab opens the session");
        };
        assert_eq!(s.info.session_id, "s-p");
    }

    #[test]
    fn a_stored_level_says_what_it_did_and_what_it_covers() {
        let answer = |level: &str| json!({"level": level, "care": null, "effective": level, "max_level": "autopilot"});
        let homelab = || Scope::Project {
            profile: "default".into(),
            project: "homelab".into(),
        };
        let listed = || {
            let mut one = stall_item(1, "s-a", "waiting");
            one["project"] = json!("homelab");
            let mut two = stall_item(2, "s-b", "loose_ends");
            two["project"] = json!("homelab");
            let mut a = open_app(
                vec![
                    done_session("s-a", vec![], None),
                    done_session("s-b", vec![], None),
                ],
                vec![],
                vec![],
            );
            load(
                &mut a,
                overview(vec![one], vec![two], vec![]),
                vec![project(
                    "default",
                    "homelab",
                    "watch",
                    "relaxed",
                    figures(json!({})),
                )],
            );
            a.assistant_step(10);
            a
        };
        // Raised to one that judges: the two listed are looked at again.
        let mut a = listed();
        ch(&mut a, 'l');
        press(&mut a, KeyCode::Right);
        to_any_card(&mut a);
        a.assistant_setting_said(
            &homelab(),
            Some(Level::Shadow),
            None,
            &answer("shadow"),
            Instant::now(),
        );
        a.assistant_setting_stored(&homelab(), Some(Level::Shadow), None);
        assert_eq!(
            foot_of(&lines_of(&a, 140, 30)).trim(),
            "homelab is now at shadow (was watch). I'll look again at the 2 already listed, unless \
             one is busy or yours."
        );
        // Until the next key.
        press(&mut a, KeyCode::Up);
        assert!(a.assistant_said().is_none());
        // A session with a level of its own isn't raised by its project's.
        let mut a = listed();
        a.assistant.overview.as_mut().unwrap().sessions.insert(
            "s-a".into(),
            crate::fleet::view::assistant::SessionLevels {
                level: Level::Watch,
                stored: Some(Level::Watch),
                max_level: None,
                care: None,
            },
        );
        ch(&mut a, 'l');
        press(&mut a, KeyCode::Right);
        press(&mut a, KeyCode::Enter);
        a.assistant_setting_said(
            &homelab(),
            Some(Level::Shadow),
            None,
            &answer("shadow"),
            Instant::now(),
        );
        assert_eq!(
            a.assistant_said(),
            Some(
                "homelab is now at shadow (was watch). I'll look again at the one already listed, \
                 unless it is busy or yours."
            )
        );
        // A newer status line takes its place.
        a.set_status("could not open the session", true, Instant::now());
        assert!(a.assistant_said().is_none());
        // Lowered: what comes next only.
        let mut a = listed();
        ch(&mut a, 'l');
        press(&mut a, KeyCode::Left);
        press(&mut a, KeyCode::Enter);
        a.assistant_setting_said(
            &homelab(),
            Some(Level::Off),
            None,
            &answer("off"),
            Instant::now(),
        );
        assert_eq!(
            a.assistant_said(),
            Some(
                "homelab is now at off (was watch). It applies to what comes next; the 2 already \
                 listed stay as they are."
            )
        );
        // Outside the mode it is the status line.
        let mut a = listed();
        ch(&mut a, 'l');
        press(&mut a, KeyCode::Right);
        press(&mut a, KeyCode::Enter);
        ctrl_n(&mut a);
        a.assistant_setting_said(
            &homelab(),
            Some(Level::Shadow),
            None,
            &answer("shadow"),
            Instant::now(),
        );
        assert!(a
            .status_now(Instant::now())
            .unwrap()
            .text
            .starts_with("homelab is now at shadow (was watch)."));
    }
    // ---- by project: the first screen, a project's page, and what is sent from it ----

    mod by_project {
        use super::*;

        /// A test of many cases as several with a share of them each, to run side by side: one that
        /// takes a minute on a slow machine is stopped.
        macro_rules! in_parts {
            ($of:ident: $($part:ident $with:tt),+ $(,)?) => {
                mod $of {
                    #[allow(unused_imports)]
                    use super::*;
                    $(
                        #[test]
                        fn $part() {
                            super::$of $with;
                        }
                    )+
                }
            };
        }

        mod asked;
        mod dialog;
        mod enter;
        mod field;
        mod first;
        mod flags_and_sessions;
        mod footer;
        mod gate;
        mod jobs;
        mod line;
        mod looks;
        mod random;
        mod replies;
        mod seen;
        mod sessions;
        mod todos;
        mod two_keys;
        mod waits;
        mod writing;
        mod written;

        const SHOP: &str = "acme/shop-app";

        /// A held decision of session `name` in acme/shop-app.
        fn ask(id: i64, name: &str, question: &str) -> Value {
            item(id, &format!("s-{name}"), SHOP, name, "held", question)
        }

        /// The same with a reply to agree with.
        fn ready(id: i64, name: &str, question: &str, reply: &str) -> Value {
            let mut v = ask(id, name, question);
            v["kind"] = json!("would_reply");
            v["reply"] = json!(reply);
            v
        }

        /// The first screen with these decisions.
        fn home(needs: Vec<Value>) -> App {
            card_app_with(needs, vec![], vec![])
        }

        /// Three decisions with an answer ready, on their page.
        fn three() -> App {
            paged(home(vec![
                ready(1, "one", "Which region?", "West"),
                ready(2, "two", "Which size?", "Small"),
                ready(3, "three", "Which name?", "Cart"),
            ]))
        }

        fn footer(a: &App) -> String {
            foot_of(&lines_of(a, 120, 40)).trim().to_owned()
        }

        /// Type `text` to the open decision and press enter: held.
        fn give(a: &mut App, text: &str) {
            ch(a, ' ');
            type_text(a, text);
            assert_eq!(later(a, KeyCode::Enter), Action::None);
            assert!(a.assistant.reply_text().is_empty(), "off the line");
        }

        #[test]
        fn home_leaves_automated_sessions_out_of_a_projects_counts() {
            let mut a = home(vec![]);
            let mut snap = a.snap.clone();
            for s in &mut snap.sessions[..2] {
                s.info.project = "o/blog".into();
                s.info.state = SessionState::Working;
            }
            a.set_snapshot(snap.clone());
            let line = |a: &App| {
                let lines = lines_of(a, 120, 40);
                lines.into_iter().find(|l| l.contains("blog"))
            };
            assert!(line(&a).unwrap().contains("2 working"), "{:?}", line(&a));
            snap.sessions[0].info.automated = Some(Default::default());
            a.set_snapshot(snap.clone());
            assert!(line(&a).unwrap().contains("1 working"), "{:?}", line(&a));
            // Its page says the same.
            press(&mut a, KeyCode::Enter);
            let page = screen(&a, 120, 40);
            assert!(page.contains("Sessions  1: 1 working"), "{page}");
            press(&mut a, KeyCode::Esc);
            snap.sessions[1].info.automated = Some(Default::default());
            a.set_snapshot(snap);
            assert_eq!(line(&a), None);
        }

        #[test]
        fn home_groups_items_by_profile_and_project() {
            let mut a = on_app();
            let mut other = ask(2, "two", "B?");
            other["profile"] = json!("acct-b");
            let ov = overview(vec![ask(1, "one", "A?"), other], vec![], vec![]);
            load(&mut a, ov, vec![]);
            ctrl_n(&mut a);
            let lines = lines_of(&a, 120, 30);
            let rows: Vec<&String> = lines.iter().filter(|l| l.contains(SHOP)).collect();
            assert_eq!(rows.len(), 2, "{lines:#?}");
            assert!(rows.iter().all(|r| r.contains("1 decision ")));
            assert!(!lines.join("\n").contains("2 decisions"), "never added up");
            // Its page has its own profile's decisions only.
            press(&mut a, KeyCode::Enter);
            let first = a.assistant.card_id().unwrap();
            assert!(screen(&a, 120, 30).contains("1 decision"));
            press(&mut a, KeyCode::Down);
            assert_eq!(a.assistant.card_id(), Some(first));
        }

        #[test]
        fn home_orders_by_decisions_then_wait_and_keeps_order_while_shown() {
            let at = |id: i64, project: &str, mins: u64| {
                let mut v = item(id, &format!("s-{id}"), project, "x", "held", "Q?");
                v["created_at"] = json!(NOW - mins * 60_000);
                v
            };
            let mut a = home(vec![
                at(1, "acme/new", 5),
                at(2, "acme/old", 50),
                at(3, "acme/two", 1),
                at(4, "acme/two", 1),
            ]);
            let order = |a: &App| -> Vec<usize> {
                let lines = lines_of(a, 120, 30);
                ["acme/two", "acme/old", "acme/new"]
                    .iter()
                    .map(|n| row_with(&lines, n))
                    .collect()
            };
            assert!(order(&a).is_sorted());
            // More for the last one: it stays where it is until the screen is entered again.
            let more = vec![
                at(1, "acme/new", 5),
                at(2, "acme/old", 50),
                at(3, "acme/two", 1),
                at(5, "acme/new", 1),
                at(6, "acme/new", 1),
            ];
            load(&mut a, overview(more, vec![], vec![]), vec![]);
            assert!(order(&a).is_sorted());
            ctrl_s(&mut a);
            ctrl_n(&mut a);
            let now = order(&a);
            assert!(now[2] < now[1] && now[1] < now[0], "{now:?}");
        }

        #[test]
        fn enter_opens_the_page_and_left_returns_to_the_same_project() {
            let mut a = home(vec![
                ask(1, "one", "A?"),
                item(2, "s-b", "acme/trip-planner", "b", "held", "B?"),
            ]);
            press(&mut a, KeyCode::Down);
            press(&mut a, KeyCode::Enter);
            assert!(screen(&a, 120, 30).contains(" acme/trip-planner · 1 decision"));
            press(&mut a, KeyCode::Left);
            assert!(!a.assistant.on_page());
            row_with(&lines_of(&a, 120, 30), "❯ acme/trip-planner");
        }

        #[test]
        fn the_page_lists_every_sessions_decision_and_opens_one() {
            let a = three();
            let lines = lines_of(&a, 120, 40);
            row_with(&lines, "❯ Which region?");
            row_with(&lines, "  Which size?");
            row_with(&lines, "  Which name?");
            let briefs = lines.iter().filter(|l| l.contains("    I'd say  ")).count();
            assert_eq!(briefs, 1, "one is open: {lines:#?}");
            row_with(&lines, "I'd say \"Small\"");
            let say = &lines[row_with(&lines, "I'd say    1  West")];
            assert!(say.ends_with("tab agree"), "{say}");
        }

        #[test]
        fn twelve_decisions_fit_as_single_lines_before_scrolling() {
            let all = (1..=12)
                .map(|n| ask(n, &format!("s{n}"), &format!("Question number {n}?")))
                .collect();
            let a = paged(home(all));
            // What each needs is its name: a line is all there is to say.
            let lines = lines_of(&a, 120, 40);
            let at = row_with(&lines, "Question number 2?");
            assert!(
                lines[at].ends_with("no suggestion · s2 · 12m"),
                "{}",
                lines[at]
            );
            assert!(lines[at + 1].contains("Question number 3?") || lines[at + 1].is_empty());
            row_with(&lines, "Question number 12?");
            let lines = lines_of(&a, 120, 25);
            for n in 1..=12 {
                row_with(&lines, &format!("Question number {n}?"));
            }
            assert!(!lines.join("\n").contains(" below"), "{lines:#?}");
            // The heading says which one it is where each has given up its second line.
            let eight = (1..=8).map(|n| taste(n, &format!("s{n}"), "The red kettle"));
            row_with(
                &lines_of(&paged(home(eight.collect())), 120, 28),
                " Decisions · 1 of 8",
            );
            // On a short screen it scrolls, and says how many are left.
            row_with(&lines_of(&a, 120, 20), " below");
        }

        #[test]
        fn a_closed_decision_leaves_out_the_options_the_server_lists() {
            let a = paged(home(vec![
                ask(1, "one", "A?"),
                ask(
                    2,
                    "two",
                    "Which plan (of 3)? (The first (Recommended) · Both)",
                ),
            ]));
            let lines = lines_of(&a, 120, 40);
            let row = &lines[row_with(&lines, "Which plan (of 3)?")];
            assert!(!row.contains("Recommended"), "{row}");
        }

        #[test]
        fn enter_on_an_empty_line_sends_nothing_and_opens_nothing() {
            let mut a = three();
            assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
            assert!(a.assistant.on_page());
            assert_eq!(a.assistant.card_id(), Some(1));
            assert!(held_out(&mut a).is_empty());
            let said = a.status.as_ref().expect("says how").text.clone();
            assert!(said.contains("tab agrees") && said.contains("space writes"));
        }

        #[test]
        fn an_answer_is_held_five_seconds_then_sent() {
            let mut a = three();
            ch(&mut a, ' ');
            type_text(&mut a, "West");
            let t = Instant::now() + Duration::from_secs(1);
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            assert_eq!(a.handle_key(enter, t), Action::None);
            assert!(a.assistant_tick(t).is_empty());
            assert!(a.assistant_tick(t + Duration::from_millis(4900)).is_empty());
            let due = t + Duration::from_secs(5);
            assert_eq!(a.assistant_tick(due), [answer(1, "West")]);
            assert!(a.assistant_tick(due).is_empty(), "once");
            assert!(held_out(&mut a).is_empty());
        }

        #[test]
        fn u_takes_a_held_answer_back_and_restores_the_words() {
            let mut a = three();
            give(&mut a, "East");
            assert_eq!(a.assistant.card_id(), Some(2));
            assert_eq!(ch(&mut a, 'u'), Action::None);
            assert_eq!(a.assistant.card_id(), Some(1));
            assert_eq!(a.assistant.reply_text(), "East");
            assert!(held_out(&mut a).is_empty(), "nothing is ever sent");
        }

        #[test]
        fn leaving_the_page_sends_what_is_held() {
            type Leave = fn(&mut App);
            let ways: [(&str, Leave); 5] = [
                ("left", |a| {
                    press(a, KeyCode::Left);
                }),
                ("esc", |a| {
                    press(a, KeyCode::Esc);
                }),
                ("o", |a| {
                    assert!(matches!(ch(a, 'o'), Action::Attach(_)));
                }),
                ("ctrl+n", ctrl_n),
                ("ctrl+s", ctrl_s),
            ];
            for (name, leave) in ways {
                let mut second = ask(2, "two", "Which size?");
                second["session_id"] = json!("laptop-api refactor");
                let mut a = paged(home(vec![ask(1, "one", "Which region?"), second]));
                give(&mut a, "West");
                assert!(a.assistant_tick(Instant::now()).is_empty());
                leave(&mut a);
                // Now, not when the hold would have ended. (The loop flushes when a session
                // really opens.)
                let sent = if name == "o" {
                    a.assistant_flush(Instant::now())
                } else {
                    a.assistant_tick(Instant::now())
                };
                assert_eq!(sent, [answer(1, "West")], "{name}");
                assert!(held_out(&mut a).is_empty(), "{name}: once");
            }
        }

        #[test]
        fn quit_flushes_held_answers() {
            let mut a = three();
            give(&mut a, "West");
            give(&mut a, "Small");
            let sent = a.assistant_flush(Instant::now());
            assert_eq!(sent, [answer(1, "West"), answer(2, "Small")]);
        }

        #[test]
        fn an_unconfirmed_answer_is_reported_after_quit() {
            let mut a = three();
            let now = Instant::now();
            for text in ["West", "Small", "Cart"] {
                give(&mut a, text);
            }
            a.assistant_flush(now);
            // One arrived, one was refused, one never heard back.
            a.assistant_sent(1, now);
            a.assistant_conflict(2, "Small".into(), "the session has moved on".into(), now);
            let mut said = a.assistant_unsent();
            said.sort();
            assert_eq!(
                said,
                [
                    "pooltime: not confirmed: \"Cart\" to three (no answer from the fleet server). \
                     It may have arrived: check the session before answering again.",
                    "pooltime: not sent to two: \"Small\" (two has moved on). \
                     It is still in Needs you.",
                ]
            );
        }

        #[test]
        fn a_held_answer_whose_item_resolved_is_not_sent_and_reopens() {
            // Gone from the lists, or about a later stop of its session.
            let mut later_stop = ready(1, "one", "Another question?", "No");
            later_stop["fingerprint"] = json!("g");
            for listed in [None, Some(later_stop)] {
                let mut a = three();
                give(&mut a, "West");
                let mut needs = vec![ready(2, "two", "Which size?", "Small")];
                needs.extend(listed);
                load(&mut a, overview(needs, vec![], vec![]), vec![]);
                assert!(held_out(&mut a).is_empty());
                let text = screen(&a, 120, 40);
                assert!(text.contains("not sent: one has moved on"), "{text}");
                assert_eq!(a.assistant_unsent().len(), 1, "the words are kept");
            }
        }

        #[test]
        fn a_409_reopens_the_decision_with_the_words_and_never_takes_the_footer_while_writing() {
            let mut a = three();
            give(&mut a, "West");
            assert_eq!(held_out(&mut a), [answer(1, "West")]);
            ch(&mut a, ' ');
            type_text(&mut a, "Medium");
            let why = "the session has moved on";
            a.assistant_conflict(1, "West".into(), why.into(), Instant::now());
            assert!(!a.assistant.confirming());
            assert_eq!(a.assistant.reply_text(), "Medium");
            assert!(
                footer(&a).starts_with("enter send · shift+enter new line"),
                "{}",
                footer(&a)
            );
            assert!(screen(&a, 120, 40).contains("not sent: one has moved on"));
            // Its words are on its line when the cursor is there.
            press(&mut a, KeyCode::Esc);
            press(&mut a, KeyCode::Esc);
            press(&mut a, KeyCode::Up);
            assert_eq!(a.assistant.card_id(), Some(1));
            assert_eq!(a.assistant.reply_text(), "West");
        }

        #[test]
        fn a_failed_send_never_reads_sent() {
            let mut a = three();
            give(&mut a, "West");
            held_out(&mut a);
            let why = "can't reach the fleet server";
            a.assistant_restore(1, "West".into(), why.into(), false, Instant::now());
            let text = screen(&a, 120, 40);
            assert!(text.contains(&format!("not sent: {why}")), "{text}");
            assert!(!text.contains("· sent "), "{text}");
            // The first screen says so too, and it survives leaving the page.
            press(&mut a, KeyCode::Left);
            assert!(screen(&a, 120, 40).contains("1 not sent"));
        }

        #[test]
        fn the_line_says_sends_in_until_the_server_confirms() {
            let mut a = three();
            give(&mut a, "West");
            let text = screen(&a, 120, 40);
            assert!(text.contains("you said \"West\" · sends in"), "{text}");
            assert!(text.contains("u take it back"));
            held_out(&mut a);
            let text = screen(&a, 120, 40);
            assert!(text.contains("you said \"West\" · sending…"), "{text}");
            assert!(!text.contains("· sent "));
            a.assistant_sent(1, Instant::now());
            let text = screen(&a, 120, 40);
            assert!(text.contains("you said \"West\" · sent "), "{text}");
        }

        #[test]
        fn an_answer_nobody_confirmed_is_asked_about_and_settles() {
            let lost = || {
                let mut a = three();
                give(&mut a, "West");
                held_out(&mut a);
                let why = "not confirmed: no answer from the fleet server";
                a.assistant_restore(1, "West".into(), why.into(), true, Instant::now());
                assert!(screen(&a, 120, 40).contains(why));
                assert_eq!(
                    a.assistant_tick(Instant::now()),
                    [Action::AssistantSettle {
                        id: 1,
                        text: "West".into()
                    }]
                );
                a
            };
            let mut a = lost();
            a.assistant_settled(1, Some(true), Instant::now());
            assert!(screen(&a, 120, 40).contains("you said \"West\" · sent "));
            assert!(a.assistant_unsent().is_empty());
            let mut a = lost();
            a.assistant_settled(1, Some(false), Instant::now());
            assert!(screen(&a, 120, 40).contains("not sent: already answered"));
            // It can't say: still not confirmed, and never "sent".
            let mut a = lost();
            a.assistant_settled(1, None, Instant::now());
            assert!(!screen(&a, 120, 40).contains("· sent "));
            assert_eq!(a.assistant_unsent().len(), 1);
        }

        #[test]
        fn what_the_server_has_of_an_answer_decides_whether_it_arrived() {
            use super::super::super::answer_arrived;
            let of = |resolution: Value, said: Value| {
                answer_arrived(
                    &json!({"resolution": resolution, "owner_text": said}),
                    "West",
                )
            };
            assert_eq!(of(Value::Null, Value::Null), None);
            assert_eq!(of(json!("answered"), json!("West ")), Some(true));
            assert_eq!(of(json!("answered"), json!("East")), Some(false));
            assert_eq!(of(json!("answered"), Value::Null), None, "it can't say");
            assert_eq!(of(json!("dismissed"), Value::Null), Some(false));
        }

        #[test]
        fn held_answers_come_back_when_the_assistant_goes_off() {
            let mut a = three();
            give(&mut a, "West");
            let mut snap = a.snap.clone();
            snap.server_capabilities.clear();
            snap.assistant = None;
            a.set_snapshot(snap);
            assert_eq!(a.mode, ViewMode::State);
            assert!(held_out(&mut a).is_empty());
            assert!(a.status.as_ref().is_some_and(|s| s.error));
            assert_eq!(a.assistant_unsent().len(), 1);
        }

        #[test]
        fn an_answer_to_a_moving_session_waits_for_the_move() {
            use crate::fleet::proto::{MoveStep, Moving};
            let mut a = three();
            let set = |a: &mut App, step: MoveStep| {
                let mut snap = a.snap.clone();
                snap.sessions.retain(|s| s.info.session_id != "s-one");
                let mut s = done_session("s-one", vec![], None);
                s.info.moving = Some(Moving {
                    move_id: "m0123456789abcdef".into(),
                    to: "mini-1".into(),
                    from: "laptop".into(),
                    step,
                    detail: None,
                    error: None,
                    started_at: "2026-01-01T00:00:00Z".into(),
                });
                snap.sessions.push(s);
                a.set_snapshot(snap);
            };
            set(&mut a, MoveStep::Packing);
            give(&mut a, "West");
            assert!(held_out(&mut a).is_empty(), "not while it moves");
            assert!(screen(&a, 120, 40).contains("waits for the move · u take it back"));
            set(&mut a, MoveStep::Done);
            assert_eq!(held_out(&mut a), [answer(1, "West")]);
        }

        /// A decision the owner always settles, with a reply its judge recommends.
        fn always(id: i64, name: &str) -> Value {
            let mut v = ask(id, name, "Which backup do I keep?");
            v["always_ask"] = json!(true);
            v["reason"] = json!("hard limit: money");
            v["brief"] = json!({
                "recommend_action": "reply", "recommend_reply": "The newer one",
                "recommend_basis": "rule"
            });
            v
        }

        /// Whose decision it is asks nothing: what it is marked as is said.
        #[test]
        fn an_agreed_reply_on_an_always_ask_item_is_held_at_once() {
            let mut a = paged(home(vec![always(1, "one"), ask(2, "two", "B?")]));
            assert_eq!(later(&mut a, KeyCode::Tab), Action::None);
            assert_eq!(a.assistant.reply_text(), "The newer one");
            assert_eq!(
                act_line(&a, 120, 40),
                "this decision is marked \"spends money\""
            );
            assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
            assert!(!a.assistant.confirming());
            assert!(screen(&a, 120, 40).contains("sends in"));
            assert_eq!(held_out(&mut a), [answer(1, "The newer one")]);
        }

        /// Taken back or returned, the tick is there with what it does, and goes with `enter`.
        #[test]
        fn a_reply_taken_back_or_returned_says_again_what_it_does() {
            let mut one = ready(1, "one", "Merge PR #12?", "Yes, merge it");
            one["suggested_answers"] = json!(["Yes, merge it", "Not yet"]);
            let mut a = paged(home(vec![one, ask(2, "two", "B?")]));
            let give = |a: &mut App| {
                assert_eq!(a.assistant.reply_text(), "Yes, merge it");
                assert_eq!(act_line(a, 120, 40), "merges #12");
                assert_eq!(later(a, KeyCode::Enter), Action::None);
                assert!(!a.assistant.confirming());
                assert!(screen(a, 120, 40).contains("\" · merges #12 · sends in "));
            };
            later(&mut a, KeyCode::Tab);
            give(&mut a);
            ch(&mut a, 'u');
            give(&mut a);
            assert_eq!(held_out(&mut a).len(), 1);
            let why = "can't reach the fleet server";
            let text = "Yes, merge it".to_owned();
            a.assistant_restore(1, text, why.into(), false, Instant::now());
            press(&mut a, KeyCode::Up);
            give(&mut a);
            assert_eq!(held_out(&mut a), [answer(1, "Yes, merge it")]);
        }

        #[test]
        fn yes_never_answers_a_later_stop_than_the_one_asked_about() {
            let mut a = paged(home(vec![always(1, "one")]));
            let why = "the session has moved on";
            a.assistant_conflict(1, "The newer one".into(), why.into(), Instant::now());
            later(&mut a, KeyCode::Tab);
            later(&mut a, KeyCode::Enter);
            assert!(a.assistant.confirming());
            let mut moved = always(1, "one");
            moved["fingerprint"] = json!("g");
            load(&mut a, overview(vec![moved], vec![], vec![]), vec![]);
            assert_eq!(ch(&mut a, 'y'), Action::None);
            assert!(held_out(&mut a).is_empty());
            assert_eq!(a.assistant.reply_text(), "The newer one", "still there");
        }

        #[test]
        fn a_picked_reply_the_keyword_screen_names_says_so() {
            let mut v = ask(1, "one", "What next?");
            v["suggested_answers"] = json!(["Wait", "Deploy it now"]);
            let mut a = paged(home(vec![v]));
            assert_eq!(act_line(&a, 120, 40), "", "nothing is ticked");
            ch(&mut a, '2');
            assert_eq!(act_line(&a, 120, 40), "can't be undone: deploys");
            assert_eq!(send_held(&mut a), answer(1, "Deploy it now"));
        }

        #[test]
        fn typed_words_are_not_screened() {
            let mut a = paged(home(vec![always(1, "one")]));
            give(&mut a, "deploy it tomorrow");
            assert!(!a.assistant.confirming());
            assert_eq!(held_out(&mut a), [answer(1, "deploy it tomorrow")]);
        }

        #[test]
        fn no_key_sends_two_answers() {
            let codes = (' '..='~').map(KeyCode::Char).chain([
                KeyCode::Enter,
                KeyCode::Tab,
                KeyCode::BackTab,
                KeyCode::Esc,
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::Up,
                KeyCode::Down,
                KeyCode::Home,
                KeyCode::End,
                KeyCode::PageUp,
                KeyCode::PageDown,
                KeyCode::Backspace,
                KeyCode::Delete,
                KeyCode::Insert,
                KeyCode::F(1),
            ]);
            for code in codes {
                for mods in [
                    KeyModifiers::NONE,
                    KeyModifiers::SHIFT,
                    KeyModifiers::CONTROL,
                    KeyModifiers::ALT,
                ] {
                    // Reading, and with an agreed reply on the line.
                    for agreed in [false, true] {
                        let mut a = three();
                        if agreed {
                            later(&mut a, KeyCode::Tab);
                        }
                        let t = Instant::now() + Duration::from_secs(300);
                        let first = a.handle_key(KeyEvent::new(code, mods), t);
                        let went = matches!(first, Action::AssistantAnswer { .. });
                        let n = usize::from(went) + held_out(&mut a).len();
                        let enter = agreed && code == KeyCode::Enter;
                        assert!(n <= usize::from(enter), "{code:?} {mods:?}: {n}");
                    }
                }
            }
        }

        #[test]
        fn tab_and_enter_are_dropped_right_after_the_cursor_moves_on() {
            let mut a = three();
            let key = |a: &mut App, code: KeyCode, t: Instant| {
                a.handle_key(KeyEvent::new(code, KeyModifiers::NONE), t)
            };
            // Right after the page opened.
            let t = Instant::now();
            key(&mut a, KeyCode::Tab, t);
            assert!(a.assistant.reply_text().is_empty());
            let t = t + Duration::from_secs(1);
            key(&mut a, KeyCode::Tab, t);
            key(&mut a, KeyCode::Enter, t);
            assert_eq!(a.assistant.card_id(), Some(2));
            // A second tab and enter meant for the first.
            key(&mut a, KeyCode::Tab, t + Duration::from_millis(100));
            assert!(a.assistant.reply_text().is_empty());
            type_text(&mut a, " ");
            type_text(&mut a, "x");
            key(&mut a, KeyCode::Enter, t + Duration::from_millis(100));
            assert_eq!(a.assistant.reply_text(), "x", "not sent");
            // No longer than that: an answer to each at a quick pace.
            key(&mut a, KeyCode::Enter, t + Duration::from_millis(260));
            assert_eq!(held_out(&mut a), [answer(1, "West"), answer(2, "x")]);
        }

        #[test]
        fn a_click_opens_a_project_and_never_sends() {
            use crate::fleet::view::app::Pointer;
            use crate::fleet::view::assistant::Sel;
            use crossterm::event::{MouseButton, MouseEventKind::Down};
            let mut a = home(vec![
                ready(1, "one", "Which region?", "West"),
                ready(2, "two", "Which size?", "Small"),
            ]);
            let click = |a: &mut App, sel: Sel| {
                let t = Instant::now() + Duration::from_secs(300);
                let act = a.handle_mouse(Down(MouseButton::Left), Pointer::Assistant(sel), t);
                assert_eq!(act, Action::None);
            };
            click(&mut a, Sel::Project("default".into(), SHOP.into()));
            assert!(a.assistant.on_page());
            click(&mut a, Sel::Item(2));
            assert_eq!(a.assistant.card_id(), Some(2));
            // Again on the same one, and with a reply on its line.
            click(&mut a, Sel::Item(2));
            assert!(a.assistant.reply_text().is_empty(), "a click never agrees");
            ch(&mut a, ' ');
            type_text(&mut a, "Large");
            click(&mut a, Sel::Item(1));
            click(&mut a, Sel::Item(2));
            assert_eq!(a.assistant.reply_text(), "Large", "nor drops words");
            assert!(held_out(&mut a).is_empty());
        }

        #[test]
        fn the_page_at_80_columns_keeps_the_hint_and_drops_the_session_name() {
            let a = paged(home(vec![
                ready(1, "one", "Which region?", "West"),
                ready(2, "checkout-copy", "Which size?", "Small"),
            ]));
            let lines = lines_of(&a, 80, 24);
            let row = &lines[row_with(&lines, "Which size?")];
            assert!(row.contains("I'd say \"Small\""), "{row}");
            assert!(!lines.join("\n").contains("checkout-copy"), "{lines:#?}");
            assert!(lines.iter().all(|l| l.chars().count() <= 80));
        }

        #[test]
        fn with_nothing_left_enter_goes_to_the_next_project_of_the_same_profile() {
            let mut other = item(9, "s-z", "acme/zoo", "z", "held", "Z?");
            other["profile"] = json!("acct-b");
            let trip = item(2, "s-t", "acme/trip-planner", "t", "held", "T?");
            let mut a = home(vec![ask(1, "one", "A?"), trip, other]);
            to_project(&mut a, SHOP);
            press(&mut a, KeyCode::Enter);
            give(&mut a, "yes");
            // Not while it is held: leaving would send it at once.
            assert!(!footer(&a).contains("next project"), "{}", footer(&a));
            assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
            assert_eq!(a.assistant.card_id(), Some(1));
            assert!(a.assistant_tick(Instant::now()).is_empty());
            assert_eq!(held_out(&mut a), [answer(1, "yes")]);
            assert!(footer(&a).starts_with("enter next project: acme/trip-planner"));
            assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
            assert_eq!(a.assistant.card_id(), Some(2));
            give(&mut a, "yes");
            assert!(!footer(&a).contains("next project"), "{}", footer(&a));
            later(&mut a, KeyCode::Enter);
            assert!(screen(&a, 120, 40).contains(" acme/trip-planner"));
        }

        #[test]
        fn more_words_after_an_answer_go_to_the_session_as_a_plain_reply() {
            let mut a = paged(home(vec![ask(1, "one", "A?")]));
            give(&mut a, "yes");
            // Not while the answer is on its way.
            ch(&mut a, ' ');
            assert!(!a.assistant.writing());
            held_out(&mut a);
            a.assistant_sent(1, Instant::now());
            give(&mut a, "and the docs");
            assert_eq!(
                held_out(&mut a),
                [Action::AssistantSay {
                    id: 1,
                    session_id: "s-one".into(),
                    text: "and the docs".into()
                }]
            );
        }

        // ---- fix round 1 ----

        fn key_at(a: &mut App, code: KeyCode, t: Instant) -> Action {
            a.handle_key(KeyEvent::new(code, KeyModifiers::NONE), t)
        }

        /// A press at `t` and what the terminal sends while the key stays down: the first
        /// repeat after `first` ms, then one every 30 ms.
        fn hold_key(a: &mut App, code: KeyCode, t: Instant, first: u64) -> Vec<Action> {
            std::iter::once(0)
                .chain((0..100).map(|n| first + n * 30))
                .map(|ms| key_at(a, code, t + Duration::from_millis(ms)))
                .filter(|act| *act != Action::None)
                .collect()
        }

        /// The words of the item under the cursor came back: the key that puts them on the line.
        fn arm(a: &mut App) {
            later(a, KeyCode::Tab);
        }

        /// A page whose row under To check is open and has the cursor.
        fn on_to_check() -> App {
            let row = ready(7, "seven", "Fix the typos?", "Yes");
            let mut a = paged(card_app_with(vec![], vec![row], vec![]));
            press(&mut a, KeyCode::Down);
            assert_eq!(a.assistant.card_id(), Some(7));
            a
        }

        #[test]
        fn a_refresh_keeps_what_is_typed_on_a_row_that_left_the_lists() {
            let gone = |a: &mut App| load(a, overview(vec![], vec![], vec![]), vec![]);
            // On the page, and on the full card.
            for card in [false, true] {
                let mut a = on_to_check();
                if card {
                    press(&mut a, KeyCode::Right);
                }
                ch(&mut a, ' ');
                type_text(&mut a, "half a thought");
                gone(&mut a);
                assert_eq!(a.assistant.reply_text(), "half a thought", "card {card}");
                assert_eq!(a.assistant.card_open(), card);
                assert_eq!(a.assistant.card_id(), Some(7));
                assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
                assert!(held_out(&mut a).is_empty());
                assert_eq!(a.assistant.reply_text(), "half a thought", "nor by enter");
            }
            // A card only being read, and a note.
            let mut a = on_to_check();
            press(&mut a, KeyCode::Right);
            gone(&mut a);
            assert!(a.assistant.card_open());
            let mut a = on_to_check();
            ch(&mut a, 'w');
            type_text(&mut a, "wrong page");
            gone(&mut a);
            assert!(a.assistant.writing());
            assert_eq!(a.assistant.typing_mut().text, "wrong page");
            assert_eq!(a.assistant.card_id(), Some(7));
        }

        #[test]
        fn a_refusal_the_server_cant_explain_never_reads_sent() {
            use super::super::super::answer_arrived;
            // A profile that keeps no text: answered, but nobody can say by what.
            let item = json!({"resolution": "answered"});
            assert_eq!(answer_arrived(&item, "West"), None);
            let unsure = "not confirmed: no answer from the fleet server";
            for (why, unconfirmed, shown) in [
                ("already answered", false, "not sent: already answered"),
                (unsure, true, unsure),
            ] {
                let mut a = three();
                give(&mut a, "West");
                held_out(&mut a);
                let now = Instant::now();
                a.assistant_restore(1, "West".into(), why.into(), unconfirmed, now);
                a.assistant_settled(1, answer_arrived(&item, "West"), now);
                let text = screen(&a, 120, 40);
                assert!(text.contains(shown), "{text}");
                assert!(!text.contains("· sent "), "{text}");
            }
        }

        #[test]
        fn a_long_press_of_enter_sends_one_answer() {
            for first in [250, 420, 500, 900] {
                let mut a = paged(home(vec![ask(1, "one", "A?"), ask(2, "two", "B?")]));
                let why = "the session has moved on";
                a.assistant_restore(2, "Small".into(), why.into(), false, Instant::now());
                ch(&mut a, ' ');
                type_text(&mut a, "West");
                let t = Instant::now() + Duration::from_secs(5);
                hold_key(&mut a, KeyCode::Enter, t, first);
                assert_eq!(held_out(&mut a), [answer(1, "West")], "{first}");
                // The other's words wait for a key of their own.
                assert_eq!(a.assistant.card_id(), Some(2));
                assert!(a.assistant.reply_text().is_empty());
                assert!(screen(&a, 120, 40).contains("tab your answers again"));
                let t = t + Duration::from_secs(60);
                key_at(&mut a, KeyCode::Tab, t);
                assert_eq!(a.assistant.reply_text(), "Small");
                key_at(&mut a, KeyCode::Enter, t);
                assert_eq!(held_out(&mut a), [answer(2, "Small")]);
            }
        }

        #[test]
        fn a_long_press_of_enter_on_the_last_decision_stays_on_the_page() {
            let trip = item(2, "s-t", "acme/trip-planner", "t", "held", "T?");
            let mut a = paged(home(vec![ask(1, "one", "A?"), trip]));
            assert_eq!(a.assistant.card_id(), Some(1));
            ch(&mut a, ' ');
            type_text(&mut a, "yes");
            let t = Instant::now() + Duration::from_secs(5);
            hold_key(&mut a, KeyCode::Enter, t, 500);
            assert_eq!(a.assistant.card_id(), Some(1), "not on to the next project");
            assert!(a.assistant_tick(t + Duration::from_secs(4)).is_empty());
            ch(&mut a, 'u');
            assert_eq!(a.assistant.reply_text(), "yes", "still to take back");
        }

        #[test]
        fn a_long_press_of_x_takes_one_off_and_u_walks_back() {
            for first in [250, 500, 590] {
                let mut a = three();
                let t = Instant::now() + Duration::from_secs(5);
                let acts = hold_key(&mut a, KeyCode::Char('x'), t, first);
                assert_eq!(acts, [Action::AssistantDismiss(1)], "{first}");
            }
            let mut a = three();
            for id in 1..=3 {
                assert_eq!(later2(&mut a, 'x', id as u64), Action::AssistantDismiss(id));
            }
            for id in [3, 2, 1] {
                assert_eq!(ch(&mut a, 'u'), Action::AssistantBringBack(id));
            }
        }

        /// `c` pressed `n` times two seconds on.
        fn later2(a: &mut App, c: char, n: u64) -> Action {
            let t = Instant::now() + Duration::from_secs(2 * n);
            key_at(a, KeyCode::Char(c), t)
        }

        #[test]
        fn keys_that_act_wait_after_the_page_moved_on() {
            for c in ['t', 'l', 'L', 'c', 'x', 'k', 'b'] {
                let mut a = three();
                let t = Instant::now() + Duration::from_secs(5);
                assert_eq!(
                    key_at(&mut a, KeyCode::Char('x'), t),
                    Action::AssistantDismiss(1)
                );
                let soon = t + Duration::from_millis(500);
                assert_eq!(key_at(&mut a, KeyCode::Char(c), soon), Action::None, "{c}");
                assert!(a.assistant_picker_detail().is_none(), "{c}");
                assert!(a
                    .status
                    .as_ref()
                    .is_some_and(|s| s.text.contains("moved on")));
                // Moving the cursor yourself ends the wait.
                key_at(&mut a, KeyCode::Down, soon);
                assert_eq!(
                    key_at(&mut a, KeyCode::Char('x'), soon),
                    Action::AssistantDismiss(3)
                );
            }
        }

        #[test]
        fn opening_a_session_that_cant_open_keeps_the_hold() {
            let mut second = ask(2, "two", "Which size?");
            second["session_id"] = json!("laptop-api refactor");
            let mut a = paged(home(vec![ask(1, "one", "Which region?"), second]));
            give(&mut a, "West");
            // The loop decides whether it opens (it may be moving, or offline).
            assert!(matches!(ch(&mut a, 'o'), Action::Attach(_)));
            assert!(a.assistant_tick(Instant::now()).is_empty(), "still held");
            // It opens: the loop sends what is held first.
            assert_eq!(a.assistant_flush(Instant::now()), [answer(1, "West")]);
        }

        #[test]
        fn more_words_that_came_back_can_be_resent_after_u() {
            let mut a = paged(home(vec![ask(1, "one", "A?")]));
            give(&mut a, "yes");
            held_out(&mut a);
            a.assistant_sent(1, Instant::now());
            load(&mut a, overview(vec![], vec![], vec![]), vec![]);
            give(&mut a, "and the docs");
            assert_eq!(held_out(&mut a).len(), 1);
            let why = "can't reach the fleet server";
            a.assistant_restore(1, "and the docs".into(), why.into(), false, Instant::now());
            arm(&mut a);
            assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
            assert_eq!(ch(&mut a, 'u'), Action::None);
            assert_eq!(a.assistant.reply_text(), "and the docs");
            assert!(matches!(
                send_held(&mut a),
                Action::AssistantSay { id: 1, .. }
            ));
        }

        #[test]
        fn a_refused_answer_taken_back_still_asks_to_send_anyway() {
            let mut a = paged(home(vec![ask(1, "one", "A?")]));
            let why = "the session has moved on";
            a.assistant_conflict(1, "yes".into(), why.into(), Instant::now());
            arm(&mut a);
            later(&mut a, KeyCode::Enter);
            ch(&mut a, 'y');
            ch(&mut a, 'u');
            later(&mut a, KeyCode::Enter);
            assert!(a.assistant.confirming());
        }

        #[test]
        fn a_tiny_screen_draws() {
            for (w, h) in (1..=24).flat_map(|w| [(w, 8), (w, 30)]) {
                let a = three();
                screen(&a, w, h);
                screen(&home(vec![ask(1, "one", "A?")]), w, h);
                screen(
                    &paged(home((1..=12).map(|n| ask(n, "s", "Q?")).collect())),
                    w,
                    h,
                );
            }
        }

        const LONG: &str = "Bake it twice: once at a low heat, and then ten minutes more on the \
                            top shelf to crisp it";

        #[test]
        fn an_option_wraps_and_is_never_cut() {
            let mut v = ask(1, "one", "What next?");
            v["suggested_answers"] = json!(["Plain", LONG]);
            let a = paged(home(vec![v]));
            for w in [80, 100, 120] {
                let text = lines_of(&a, w, 24).join(" ");
                let words: Vec<&str> = text.split_whitespace().collect();
                assert!(words.join(" ").contains(LONG), "{w}: {text}");
            }
            let lines = lines_of(&a, 80, 24);
            let at = row_with(&lines, "2  Bake it twice");
            assert!(
                lines[at + 1].starts_with(&" ".repeat(18)),
                "{}",
                lines[at + 1]
            );
        }

        #[test]
        fn an_answered_line_shows_the_whole_reply_under_the_cursor() {
            let mut a = paged(home(vec![
                ask(1, "one", "A long question about it?"),
                ask(2, "two", "B?"),
            ]));
            let long = format!("{LONG}, with the lid off and a tray of water under it");
            give(&mut a, &long);
            assert!(!screen(&a, 120, 40).contains("    you said  "));
            press(&mut a, KeyCode::Up);
            let text = lines_of(&a, 120, 40).join(" ");
            let words: Vec<&str> = text.split_whitespace().collect();
            assert!(words.join(" ").contains(&long), "{text}");
        }

        #[test]
        fn a_title_that_says_what_is_needed_says_it_once() {
            let a = paged(home(vec![ask(1, "one", "Which region?")]));
            assert_eq!(screen(&a, 120, 40).matches("Which region").count(), 1);
            // Cut in the title: whole below it.
            let long = "Which of the regions should the second copy go to, given that the first \
                        one is in the west and most of the traffic is not?";
            let a = paged(home(vec![ask(1, "one", long)]));
            let lines = lines_of(&a, 120, 40);
            let at = row_with(&lines, "❯ Which of the regions");
            assert!(lines[at].contains("… "), "{}", lines[at]);
            let below = format!("{} {}", lines[at + 1].trim(), lines[at + 2].trim());
            assert_eq!(below, long);
        }

        #[test]
        fn a_returned_answers_closed_row_says_it_was_not_sent() {
            let mut a = three();
            give(&mut a, "West");
            held_out(&mut a);
            let why = "the session has moved on";
            a.assistant_conflict(1, "West".into(), why.into(), Instant::now());
            row_with(&lines_of(&a, 120, 40), "your words kept");
        }

        /// `enter` never sends what came back to a row the cursor is not on, and sending it again asks
        /// again.
        #[test]
        fn what_came_back_is_sent_again_only_from_its_own_row_and_asks_again() {
            let mut one = ask(1, "one", "Merge PR #12?");
            one["suggested_answers"] = json!(["Yes, merge it", "No"]);
            let mut a = paged(home(vec![one, ask(2, "two", "Which side?")]));
            later(&mut a, KeyCode::Char('1'));
            later(&mut a, KeyCode::Enter);
            assert!(!a.assistant.confirming(), "never on a first send");
            held_out(&mut a);
            let why = "no answer from the machine";
            a.assistant_conflict(1, "Yes, merge it".into(), why.into(), Instant::now());
            let text = screen(&a, 120, 40);
            assert!(text.contains("❯ Which side?"), "{text}");
            assert!(text.contains("1 answer kept"), "{text}");
            let act = later(&mut a, KeyCode::Enter);
            assert!(matches!(act, Action::None), "{act:?}");
            assert!(!a.assistant.confirming());
            assert_eq!(a.assistant.returned_count(), 1);
            later(&mut a, KeyCode::Up);
            if a.assistant.reply_text().is_empty() {
                later(&mut a, KeyCode::Tab);
            }
            assert_eq!(a.assistant.reply_text(), "Yes, merge it");
            let act = later(&mut a, KeyCode::Enter);
            assert!(matches!(act, Action::None), "{act:?}");
            assert!(a.assistant.confirming());
            let lines = lines_of(&a, 120, 40);
            let at = row_with(
                &lines,
                "    y          sends \"Yes, merge it\" to whatever it asks now",
            );
            let asked = "no answer from the machine. Send anyway? y send · n cancel";
            assert!(lines[at + 1].contains(asked), "{lines:#?}");
            assert_eq!(act_line(&a, 120, 40), "", "`enter` does nothing now");
        }

        #[test]
        fn no_blank_row_is_spent_above_a_list_that_starts_at_the_top() {
            let many = |n: i64| (1..=n).map(|n| ask(n, "s", &format!("Q {n}?"))).collect();
            let a = paged(home(many(20)));
            let lines = lines_of(&a, 80, 24);
            let at = row_with(&lines, "acme/shop-app");
            assert!(lines[at + 1].contains("Q 1?"), "{lines:#?}");
            let all = (1..=20)
                .map(|n| item(n, "s", &format!("acme/p{n:02}"), "x", "held", "Q?"))
                .collect();
            let lines = lines_of(&home(all), 80, 24);
            let at = row_with(&lines, "Assistant ·");
            assert!(lines[at + 2].contains("acme/p01"), "{lines:#?}");
        }

        /// The first decision of [`three`], its session read.
        fn read(said: Option<&str>) -> App {
            use crate::fleet::view::assistant::{Said, Who};
            let mut a = three();
            std::thread::sleep(Duration::from_millis(260));
            let r = a.assistant_card_wanted().expect("a fetch");
            let said = said.map(|t| {
                vec![Said {
                    at: Some(NOW),
                    who: Who::Session,
                    text: t.into(),
                }]
            });
            a.assistant_card_transcript(r.id, said);
            a
        }

        #[test]
        fn the_side_pane_shows_from_158_columns_and_recent_wraps_in_it() {
            let a = read(Some(
                "The seeds are sorted and the beds need a plan on paper first. Which region?",
            ));
            assert!(!screen(&a, 157, 45).contains("The session said"));
            let lines = lines_of(&a, 160, 45);
            row_with(&lines, "The session said");
            let at = row_with(&lines, " ses The seeds are");
            let next: String = lines[at + 1].chars().skip(120).collect();
            assert!(next.starts_with("           "), "{next:?}");
            assert!(next.trim().len() > 8, "{next:?}");
            // With room: as on the card.
            row_with(&lines_of(&a, 200, 45), "session    The seeds are");
        }

        #[test]
        fn a_session_that_cant_be_read_says_so() {
            assert!(screen(&three(), 160, 45).contains("reading it…"));
            let a = read(None);
            assert!(screen(&a, 160, 45).contains("couldn't read the session · → card"));
        }

        #[test]
        fn a_why_that_opens_on_its_ground_needs_no_lead() {
            let why = |w: &str| {
                let mut v = ask(1, "one", "A?");
                v["brief"] = json!({
                    "recommend_action": "reply", "recommend_reply": "Later", "recommend_why": w,
                    "recommend_basis": "rule"
                });
                screen(&paged(home(vec![v])), 120, 40)
            };
            let text = why("your rule: tea comes before coffee");
            assert!(
                text.contains("    Why        Your rule: tea comes before coffee."),
                "{text}"
            );
            assert!(!text.contains("Why: "), "{text}");
            assert!(why("the tests passed").contains("    Why        The tests passed."));
        }

        #[test]
        fn pr_numbers_on_a_page_keep_the_text_colour() {
            let mut v = ask(1, "one", "A?");
            v["brief"] = json!({"summary": "Two drafts are in PR #88 now.", "needs": "Pick one."});
            let mut a = home(vec![v]);
            let mut snap = a.snap.clone();
            let s = done_session("s-one", vec![open_pr(88, "open", 9, 0, 0)], None);
            snap.sessions.push(s);
            a.set_snapshot(snap);
            let a = paged(a);
            let buf = rendered(&a, 120, 40);
            let (x, y) = find(&buf, "#88 now");
            assert_eq!(buf[(x, y)].fg, Color::Reset);
            assert!(buf[(x, y)].modifier.contains(Modifier::UNDERLINED));
        }

        #[test]
        fn the_first_screens_total_is_amber_and_not_bold() {
            let buf = rendered(&three_home(), 120, 40);
            let amber = Color::Rgb(0xff, 0xc1, 0x07);
            assert_eq!(fg_at(&buf, "3 decisions in"), (amber, false));
            assert_eq!(fg_at(&buf, "in 1 project"), (amber, false));
        }

        fn three_home() -> App {
            home(vec![
                ready(1, "one", "Which region?", "West"),
                ready(2, "two", "Which size?", "Small"),
                ask(3, "three", "Which name?"),
            ])
        }

        #[test]
        fn a_cut_question_is_set_apart_from_its_answer() {
            let long = "Pick a colour for the garden shed, or leave the wood bare and paint the \
                        fence first this spring";
            let a = home(vec![ready(1, "one", long, "Green")]);
            let lines = lines_of(&a, 80, 24);
            row_with(
                &lines,
                "Pick a colour for the garden shed: I'd say \"Green\"",
            );
            row_with(
                &lines_of(&three_home(), 80, 24),
                "Which region: I'd say \"West\"",
            );
        }

        #[test]
        fn an_answered_session_not_working_yet_does_not_wait_on_you() {
            let mut a = home(vec![ask(1, "one", "A?")]);
            let mut snap = a.snap.clone();
            let mut s = done_session("s-one", vec![], None);
            s.info.project = SHOP.into();
            s.info.profile = Some("default".into());
            s.info.state = SessionState::Blocked;
            s.info.needs = Some("A?".into());
            snap.sessions.push(s);
            a.set_snapshot(snap);
            let mut a = paged(a);
            row_with(&lines_of(&a, 120, 40), "1: 1 waits on you");
            give(&mut a, "yes");
            held_out(&mut a);
            a.assistant_sent(1, Instant::now());
            row_with(&lines_of(&a, 120, 40), "1: 1 not picked up yet");
        }

        #[test]
        fn no_suggestion_never_ends_on_a_single_word() {
            for n in 0..30 {
                let mut v = ask(1, "one", "A?");
                let why = format!("the recipe is {}yours to settle, and nobody else can say what fits the rest of it", "x".repeat(n));
                v["brief"] = json!({
                    "recommend_action": "none", "recommend_why": why
                });
                let a = paged(home(vec![v]));
                let lines = lines_of(&a, 120, 40);
                let at = row_with(&lines, "    No pick  ");
                let last = lines[at..]
                    .iter()
                    .take_while(|l| !l.trim().is_empty() && !l.contains("  1  "))
                    .last()
                    .unwrap();
                assert!(last.split_whitespace().count() > 1, "{n}: {last}");
            }
        }

        #[test]
        fn a_wide_first_screen_lists_the_projects_decisions_beside_it() {
            let a = three_home();
            // Under the project without the room beside it, and never twice.
            row_with(
                &lines_of(&a, 157, 45),
                "    Which size?                   I'd say",
            );
            let wide = screen(&a, 160, 45);
            assert_eq!(wide.matches("Which size?").count(), 1, "{wide}");
            let lines = lines_of(&a, 160, 45);
            let at = row_with(&lines, "Which size?");
            assert!(
                lines[at + 1].contains("I'd say \"Small\""),
                "{}",
                lines[at + 1]
            );
            row_with(&lines, "no suggestion");
        }

        #[test]
        fn a_short_screen_starts_on_the_logo() {
            let a = three();
            assert!(!lines_of(&a, 120, 29)[0].trim().is_empty());
            assert!(lines_of(&a, 120, 30)[0].trim().is_empty());
        }

        // ---- where each project stands ----

        const STANDS: &str = "Cart copy and the old orders wait on your call. Checkout is built.";
        const MOVES: &str = "Payment step (#12) is on CI. The address step merged.";

        /// The first screen with these decisions, and what was written about the project
        /// `mins` minutes ago.
        fn stands(needs: Vec<Value>, mins: u64, stale: bool) -> App {
            let mut a = home(needs);
            let ov = a.assistant.overview.clone().unwrap();
            let mut row = project("default", SHOP, "shadow", "normal", figures(json!({})));
            row.overall = Some(STANDS.into());
            row.moving = Some(MOVES.into());
            row.summary_at = Some(NOW - mins * 60_000);
            row.summary_stale = stale;
            let bare = project(
                "default",
                "acme/site",
                "shadow",
                "normal",
                figures(json!({})),
            );
            load(&mut a, ov, vec![row, bare]);
            a
        }

        fn two() -> Vec<Value> {
            vec![ask(1, "one", "Which copy?"), ask(2, "two", "Purge them?")]
        }

        fn at(mins: u64) -> String {
            crate::fleet::view::assistant::as_of(NOW - mins * 60_000, NOW)
        }

        #[test]
        fn nothing_waits_is_not_said_over_a_decision() {
            let says = |needs: Vec<Value>| {
                let mut a = stands(needs, 5, false);
                let ov = a.assistant.overview.clone().unwrap();
                let mut rows = a.assistant.projects.clone();
                let one = rows.iter_mut().find(|p| p.project == SHOP).unwrap();
                one.overall = Some("Nothing waits on you. Checkout is built.".into());
                one.moving = Some("Nothing waits on you.".into());
                load(&mut a, ov, rows);
                let first = screen(&a, 120, 40);
                (first, screen(&paged(a), 120, 40))
            };
            let (first, page) = says(two());
            for s in [&first, &page] {
                assert!(s.contains("Checkout is built."), "{s}");
                // (The first screen has a list of that name.)
                assert!(!s.contains("Nothing waits on you"), "{s}");
            }
        }

        /// `stands` with the cursor on the other project.
        fn beside(needs: Vec<Value>, mins: u64, stale: bool) -> App {
            let mut a = stands(needs, mins, stale);
            press(&mut a, KeyCode::Down);
            a
        }

        /// `a` with a session of the shop that has these pull requests: number, state and
        /// checks failed.
        fn with_prs(mut a: App, prs: &[(u64, &str, u32)]) -> App {
            let mut s = a.snap.sessions[0].clone();
            s.info.session_id = "s-prs".into();
            s.info.project = SHOP.into();
            s.info.prs = prs
                .iter()
                .map(|(n, state, failed)| crate::fleet::proto::PrInfo {
                    number: *n,
                    url: format!("https://github.com/{SHOP}/pull/{n}"),
                    state: (*state).into(),
                    checks_failed: *failed,
                    ..Default::default()
                })
                .collect();
            a.snap.sessions.retain(|x| x.info.session_id != "s-prs");
            a.snap.sessions.push(s);
            a
        }

        #[test]
        fn failing_pull_requests_show_red_on_the_projects_row() {
            let a = with_prs(home(two()), &[(1, "open", 2), (2, "open", 0)]);
            let row = |a: &App, w: u16| {
                let lines = lines_of(a, w, 40);
                lines[row_with(&lines, "❯ ")].clone()
            };
            assert!(row(&a, 120).contains(" · 1 PR failing"), "{}", row(&a, 120));
            assert_eq!(
                fg_at(&rendered(&a, 120, 40), "1 PR failing").0,
                crate::fleet::view::ui::RED
            );
            assert!(row(&a, 80).contains("1 PR failing"), "{}", row(&a, 80));
            // Not a draft's, a merged one's, nor one twice.
            let a = with_prs(
                a,
                &[
                    (1, "open", 1),
                    (1, "open", 1),
                    (2, "open", 3),
                    (3, "draft", 1),
                    (4, "merged", 1),
                ],
            );
            assert!(row(&a, 120).contains("2 PRs failing"), "{}", row(&a, 120));
            // A project that needs nothing says so too.
            let a = with_prs(stands(vec![], 5, false), &[(1, "open", 1)]);
            assert!(screen(&a, 120, 40).contains("1 PR failing · "));
        }

        #[test]
        fn a_pull_request_another_session_saw_merged_is_not_failing() {
            let mut a = with_prs(
                home(two()),
                &[(1, "open", 2), (2, "open", 1), (3, "open", 1)],
            );
            let mut other = a.snap.sessions.last().unwrap().clone();
            other.info.session_id = "s-other".into();
            other.info.prs[0].state = "merged".into();
            other.info.prs[1].state = "closed".into();
            a.snap.sessions.push(other);
            assert!(screen(&a, 120, 40).contains("1 PR failing"));
        }

        #[test]
        fn a_failing_pull_request_outranks_what_is_to_check() {
            let check = vec![ask(3, "three", "Look")];
            let mut a = with_prs(card_app_with(two(), check, vec![]), &[(1, "open", 1)]);
            assert!(screen(&a, 120, 40).contains("1 PR failing · 1 to check"));
            // Where not both fit.
            let long = "acme/a-shop-with-quite-a-long-name";
            for s in &mut a.snap.sessions {
                s.info.project = long.into();
            }
            let ov = a.assistant.overview.as_mut().unwrap();
            for i in ov.needs_you.iter_mut().chain(&mut ov.to_check) {
                i.project = long.into();
            }
            let s = screen(&a, 62, 40);
            assert!(s.contains("1 PR failing") && !s.contains("to check"), "{s}");
        }

        #[test]
        fn a_narrow_first_screen_shows_the_first_sentence_under_the_cursor_where_it_fits() {
            let a = stands(two(), 5, false);
            let lines = lines_of(&a, 80, 24);
            let n = row_with(&lines, "❯ ");
            let first = "Cart copy and the old orders wait on your call.";
            assert_eq!(lines[n + 1].trim(), first);
            assert!(lines[n + 2].contains("Which copy?"));
            assert!(!screen(&beside(two(), 5, false), 80, 24).contains("Cart copy and"));
            // Not an old one, and not on the page.
            assert!(!screen(&stands(two(), 5, true), 80, 24).contains("Cart copy and"));
            let page = screen(&paged(a), 80, 40);
            assert!(!page.contains("Cart copy and") && page.contains("Sessions "));
            // Nothing scrolls off for it.
            let a = stands(two(), 5, false);
            let least = (8..24)
                .find(|h| screen(&a, 80, *h).contains("Cart copy and"))
                .unwrap();
            let without = screen(&a, 80, least - 1);
            assert!(
                !without.contains("below") && !without.contains("above"),
                "{without}"
            );
            assert!(without.contains("Which copy?") && without.contains("acme/site"));
        }

        #[test]
        fn the_two_lines_go_one_by_one_before_a_decision_scrolls_off() {
            let all = (1..=5).map(|n| ready(n, "s", &format!("Q{n}?"), "Yes"));
            let a = paged(stands(all.collect(), 5, false));
            let has = |h: u16| {
                let s = screen(&a, 120, h);
                let shown = (1..=5).filter(|n| s.contains(&format!("Q{n}?"))).count();
                (s.contains(STANDS), s.contains(MOVES), shown)
            };
            let seen: Vec<_> = (12..=50).rev().map(has).collect();
            assert_eq!(
                seen[0],
                (true, true, 5),
                "{seen:?}\n{}",
                screen(&a, 120, 50)
            );
            assert!(seen.contains(&(true, false, 5)), "{seen:?}");
            assert!(seen.contains(&(false, false, 5)), "{seen:?}");
            for (overall, moving, shown) in seen {
                assert!(!moving || overall);
                assert!(
                    shown == 5 || !overall,
                    "a decision went before the sentence"
                );
            }
        }

        #[test]
        fn a_line_is_dated_once_it_is_three_hours_old() {
            // Decisions that were there when it was written.
            let old = || {
                let mut all = two();
                for i in &mut all {
                    i["created_at"] = json!(NOW - 7 * 24 * 3_600_000);
                }
                all
            };
            let row = |mins| {
                let a = beside(old(), mins, false);
                let lines = lines_of(&a, 120, 40);
                let n = row_with(&lines, "2 decisions  ");
                lines[n + 1].trim().to_owned()
            };
            assert_eq!(row(179), STANDS);
            assert_eq!(row(181), format!("{}  {STANDS}", at(181)));
            // It still holds, so it stays, with its day.
            let days = 3 * 24 * 60;
            assert!(row(days).starts_with(&at(days)), "{}", row(days));
            // With nothing left to decide, one that holds is still said.
            let s = screen(&stands(vec![], 300, false), 120, 40);
            assert!(s.contains(&format!("{}  {STANDS}", at(300))), "{s}");
        }

        #[test]
        fn a_day_is_named_where_it_is_not_today() {
            use crate::fleet::view::assistant::{as_of, clock};
            let day = 24 * 3_600_000;
            // Noon here, whatever the zone: a day back and forth stays inside the day.
            let noon = (0..24)
                .map(|h| NOW - NOW % day + h * 3_600_000)
                .find(|t| clock(*t).starts_with("12:"))
                .unwrap();
            let hour = 3_600_000;
            assert_eq!(
                as_of(noon - 4 * hour, noon),
                format!("as of {}", clock(noon - 4 * hour))
            );
            let late = noon - 14 * hour;
            assert_eq!(
                as_of(late, noon),
                format!("as of yesterday {}", clock(late))
            );
            let older = as_of(noon - 40 * hour, noon);
            assert!(!older.contains("yesterday") && older.ends_with(&clock(noon - 40 * hour)));
            assert!(older.len() > "as of 12:00".len(), "{older}");
        }

        #[test]
        fn home_shows_the_sentence_as_the_only_second_line() {
            let mut a = stands(two(), 5, false);
            let lines = lines_of(&a, 120, 40);
            let n = row_with(&lines, "2 decisions  ");
            assert_eq!(lines[n + 1].trim(), STANDS);
            assert!(lines[n + 2].contains("Which copy?"), "under the cursor");
            let buf = rendered(&a, 120, 40);
            assert_ne!(fg_at(&buf, "Cart copy and").0, GREY);
            assert!(!screen(&a, 120, 40).contains("Payment step"));
            // The cursor elsewhere: the sentence is all there is under it.
            press(&mut a, KeyCode::Down);
            let lines = lines_of(&a, 120, 40);
            let n = row_with(&lines, "2 decisions  ");
            assert_eq!(lines[n + 1].trim(), STANDS);
            assert_eq!(lines[n + 2].trim(), "");
            // A narrow screen keeps one line each.
            assert!(!screen(&a, 99, 40).contains("Cart copy and"));
            // Where it doesn't fit it ends with a sentence.
            let mut a = stands(two(), 5, false);
            let mut ps = a.assistant.projects.clone();
            ps[0].overall = Some(format!("{STANDS} {STANDS}"));
            let ov = a.assistant.overview.clone().unwrap();
            load(&mut a, ov, ps);
            let lines = lines_of(&a, 120, 40);
            let n = row_with(&lines, "2 decisions  ");
            let first = STANDS.split_inclusive(". ").next().unwrap().trim();
            assert_eq!(lines[n + 1].trim(), format!("{STANDS} {first}"));
        }

        #[test]
        fn a_project_that_needs_nothing_says_where_it_stands_under_the_cursor() {
            let mut a = stands(vec![], 5, false);
            assert!(screen(&a, 120, 40).contains(STANDS));
            press(&mut a, KeyCode::Down);
            assert!(!screen(&a, 120, 40).contains(STANDS));
            press(&mut a, KeyCode::Up);
            let page = screen(&paged(a), 120, 40);
            assert!(page.contains(STANDS) && page.contains(MOVES), "{page}");
        }

        #[test]
        fn a_stale_picture_is_grey_and_dated() {
            let a = beside(two(), 5, true);
            row_with(&lines_of(&a, 120, 40), &format!("{}  Cart copy", at(5)));
            assert_eq!(fg_at(&rendered(&a, 120, 40), "Cart copy and").0, GREY);
            // Under the cursor the topics, which are current, are all there is.
            let a = stands(two(), 5, true);
            let lines = lines_of(&a, 120, 40);
            let n = row_with(&lines, "2 decisions  ");
            assert!(lines[n + 1].contains("Which copy?"), "{}", lines[n + 1]);
            // The page keeps the labels, and says at the right from when they are.
            let a = paged(a);
            let lines = lines_of(&a, 120, 40);
            let n = row_with(&lines, "Overall   Cart copy");
            assert!(lines[n].trim_end().ends_with(&at(5)), "{}", lines[n]);
            assert_eq!(lines[n + 1].trim(), format!("Moving    {MOVES}"));
            let buf = rendered(&a, 120, 40);
            assert_eq!(fg_at(&buf, "Cart copy and").0, GREY);
            assert_eq!(fg_at(&buf, "Payment step").0, GREY);
            // Current, it is neither.
            let a = paged(stands(two(), 5, false));
            row_with(&lines_of(&a, 120, 40), "Overall   Cart copy");
            assert!(!screen(&a, 120, 40).contains("as of"));
            assert_ne!(fg_at(&rendered(&a, 120, 40), "Cart copy and").0, GREY);
            // A decision filed since makes it old, whatever the server knew.
            let a = beside(two(), 20, false);
            row_with(&lines_of(&a, 120, 40), &format!("{}  Cart copy", at(20)));
            // One that is old for more than a day says nothing any more.
            let a = stands(two(), 25 * 60, true);
            assert!(!screen(&a, 120, 40).contains("Cart copy and"));
            assert!(screen(&paged(a), 120, 40).contains("Sessions "));
        }

        #[test]
        fn an_answer_makes_the_picture_old_and_the_last_one_shows_the_facts() {
            let mut a = paged(stands(two(), 5, false));
            give(&mut a, "the short one");
            let lines = lines_of(&a, 120, 40);
            let n = row_with(&lines, "Overall   Cart copy");
            assert!(lines[n].trim_end().ends_with(&at(5)), "{}", lines[n]);
            give(&mut a, "keep them");
            let s = screen(&a, 120, 40);
            assert!(s.contains("nothing left") && s.contains("Sessions "), "{s}");
            assert!(!s.contains("Cart copy and"), "{s}");
            // Nor does the first screen say that something waits on a call given just now.
            press(&mut a, KeyCode::Left);
            assert!(!a.assistant.on_page());
            for w in [120, 80] {
                let s = screen(&a, w, 40);
                assert!(!s.contains("Cart copy and"), "{s}");
            }
        }

        #[test]
        fn without_a_summary_the_page_shows_facts() {
            // As from an older server, or at `watch`: the row has none of it.
            let a = home(two());
            assert!(a.assistant.projects.iter().all(|p| p.overall.is_none()));
            let s = screen(&paged(a), 120, 40);
            assert!(s.contains("Sessions ") && !s.contains("Overall"), "{s}");
        }

        // ---- fix round 2 ----

        /// Five decisions, each with an answer to agree with, on their page.
        fn five() -> App {
            let all = (1..=5).map(|n| ready(n, "s", &format!("Q{n}?"), "Yes"));
            paged(home(all.collect()))
        }

        #[test]
        fn a_steady_hand_answers_every_decision() {
            for gap in [160, 200, 300, 390] {
                let mut a = five();
                let mut t = Instant::now() + Duration::from_secs(5);
                let mut presses = 0;
                while !screen(&a, 120, 40).contains("nothing left") {
                    // What someone does who watches the line: agree while it is empty, else send.
                    let code = if a.assistant.reply_text().is_empty() {
                        KeyCode::Tab
                    } else {
                        KeyCode::Enter
                    };
                    key_at(&mut a, code, t);
                    t += Duration::from_millis(gap);
                    presses += 1;
                    assert!(presses < 40, "stuck at {gap} ms a key");
                }
                // Two a decision; closer together than that, some enters come too soon.
                assert!(gap < 300 || presses == 10, "{presses} at {gap} ms");
                let sent = held_out(&mut a);
                assert_eq!(sent, (1..=5).map(|n| answer(n, "Yes")).collect::<Vec<_>>());
            }
        }

        /// The same without looking: `tab` and `enter` in turn.
        #[test]
        fn tab_and_enter_in_turn_never_stick() {
            let mut a = five();
            let mut t = Instant::now() + Duration::from_secs(5);
            for n in 0..10 {
                let code = [KeyCode::Tab, KeyCode::Enter][n % 2];
                key_at(&mut a, code, t);
                t += Duration::from_millis(300);
            }
            assert_eq!(held_out(&mut a).len(), 5);
        }

        /// To the page, its last section opened, on that section's first row: item `id`.
        fn to_section_row(a: &mut App, id: i64) {
            press(a, KeyCode::Enter);
            press(a, KeyCode::End);
            press(a, KeyCode::Right);
            press(a, KeyCode::Down);
            assert_eq!(a.assistant.card_id(), Some(id));
        }

        #[test]
        fn a_held_key_never_acts_on_the_next_decision() {
            let hold = |a: &mut App, code, t: Instant| -> Vec<Action> {
                std::iter::once(0)
                    .chain((0..120).map(|n| 500 + n * 33))
                    .map(|ms| key_at(a, code, t + Duration::from_millis(ms)))
                    .filter(|act| *act != Action::None)
                    .collect()
            };
            let t = Instant::now() + Duration::from_secs(5);
            // `enter`, with an answer on the line.
            let mut a = five();
            key_at(&mut a, KeyCode::Tab, t);
            hold(&mut a, KeyCode::Enter, t);
            assert_eq!(a.assistant.card_id(), Some(2));
            assert!(a.assistant.reply_text().is_empty());
            assert_eq!(held_out(&mut a), [answer(1, "Yes")]);
            // The same with a `tab` in the middle that fills the next one's line.
            let mut a = five();
            key_at(&mut a, KeyCode::Tab, t);
            key_at(&mut a, KeyCode::Enter, t);
            key_at(&mut a, KeyCode::Tab, t + Duration::from_millis(300));
            assert_eq!(a.assistant.reply_text(), "Yes", "a pause is enough for tab");
            // The one it filled goes with a press of its own, and no other does.
            for ms in (500..4000).step_by(33) {
                key_at(&mut a, KeyCode::Enter, t + Duration::from_millis(ms));
            }
            assert_eq!(held_out(&mut a), [answer(1, "Yes"), answer(2, "Yes")]);
            // `x`.
            let mut a = five();
            let acts = hold(&mut a, KeyCode::Char('x'), t);
            assert_eq!(acts, [Action::AssistantDismiss(1)]);
            // `tab`, after `enter` moved on: it agrees with nothing until it is let go.
            let mut a = five();
            key_at(&mut a, KeyCode::Tab, t);
            key_at(&mut a, KeyCode::Enter, t);
            for ms in (50..4000).step_by(33) {
                key_at(&mut a, KeyCode::Tab, t + Duration::from_millis(ms));
            }
            assert!(a.assistant.reply_text().is_empty(), "held tab");
            // `tab` that itself moves on.
            let pr = open_pr(412, "open", 3, 0, 2);
            let mut loose = stall_item(9, "s-l", "loose_ends");
            loose["project"] = json!(SHOP);
            let mut a = open_app(
                vec![done_session("s-l", vec![pr], None)],
                vec![ready(1, "s", "Q1?", "Yes")],
                vec![loose],
            );
            to_section_row(&mut a, 9);
            hold(&mut a, KeyCode::Tab, t);
            assert_eq!(a.assistant.card_id(), Some(1), "left as it is, and on");
            assert!(a.assistant.reply_text().is_empty(), "tab that moved on");
        }

        #[test]
        fn the_wait_is_long_only_when_the_page_moved_by_itself() {
            let at = |t: Instant, ms| t + Duration::from_millis(ms);
            // After the owner's own `x`: 600 ms.
            let mut a = five();
            let t = Instant::now() + Duration::from_secs(5);
            key_at(&mut a, KeyCode::Char('x'), t);
            assert_eq!(key_at(&mut a, KeyCode::Char('x'), at(t, 400)), Action::None);
            assert_eq!(
                key_at(&mut a, KeyCode::Char('x'), at(t, 610)),
                Action::AssistantDismiss(2)
            );
            // The row under the cursor went by itself: 1.5 s.
            let needs = vec![ready(1, "s", "Q1?", "Yes"), ready(2, "s", "Q2?", "Yes")];
            let row = ready(7, "seven", "Fix the typos?", "Yes");
            let mut a = card_app_with(needs.clone(), vec![row], vec![]);
            to_section_row(&mut a, 7);
            load(&mut a, overview(needs, vec![], vec![]), vec![]);
            assert_eq!(a.assistant.card_id(), Some(1));
            let t = Instant::now();
            assert_eq!(
                key_at(&mut a, KeyCode::Char('x'), at(t, 1000)),
                Action::None
            );
            assert_eq!(
                key_at(&mut a, KeyCode::Char('x'), at(t, 1600)),
                Action::AssistantDismiss(1)
            );
        }

        #[test]
        fn every_key_that_is_ignored_says_so() {
            for code in [KeyCode::Tab, KeyCode::Enter, KeyCode::Char('x')] {
                let mut a = five();
                let t = Instant::now() + Duration::from_secs(5);
                key_at(&mut a, KeyCode::Tab, t);
                key_at(&mut a, KeyCode::Enter, t);
                a.status = None;
                key_at(&mut a, code, t + Duration::from_millis(100));
                let said = a.status.as_ref().map(|s| s.text.clone());
                assert_eq!(
                    said.as_deref(),
                    Some("the page just moved on: move or press again"),
                    "{code:?}"
                );
            }
        }

        // ---- guesses, topics and several questions ----

        /// A decision that is always the owner's, a question of taste, with a guess at it.
        fn taste(id: i64, name: &str, guess: &str) -> Value {
            let mut v = ask(id, name, "Which kettle photo leads the page?");
            v["kind"] = json!("would_hold");
            v["level"] = json!("shadow");
            v["always_ask"] = json!(true);
            v["reason"] = json!("hard limit: direction: a product choice for the shop.");
            v["suggested_answers"] = json!(["The red kettle", "The blue kettle"]);
            v["brief"] = json!({
                "summary": "Both photos are in.", "needs": "Pick the photo that leads.",
                "topic": "Kettle photo", "recommend_action": "guess",
                "recommend_reply": guess, "recommend_basis": "guess",
                "recommend_why": "It is the brighter one."
            });
            v
        }

        /// The same asking three things, a guess at the first two.
        fn several(id: i64, name: &str) -> Value {
            let mut v = taste(id, name, "x");
            v["question"] = json!("Which kettle, how large, and with a caption?");
            v["suggested_answers"] = json!([]);
            v["brief"] = json!({
                "summary": "Both photos are in.", "needs": "Settle the photo, its size and text.",
                "topic": "Kettle page", "recommend_action": "none",
                "recommend_why": "It follows the other pages.",
                "parts": [
                    {"label": "Photo", "ask": "Which kettle leads?",
                     "options": ["The red kettle", "The blue kettle"], "pick": 0,
                     "basis": "guess"},
                    {"label": "Size", "ask": "How large is it?",
                     "options": ["Half the width", "All of it"], "pick": 1, "basis": "session"},
                    {"label": "Caption", "ask": "Does it have a caption?",
                     "options": ["Yes", "No", "Only on phones"]}
                ]
            });
            v
        }

        fn bold_at(a: &App, text: &str) -> bool {
            fg_at(&rendered(a, 120, 40), text).1
        }

        #[test]
        fn a_guess_reads_my_guess_and_is_not_bold() {
            let a = paged(home(vec![taste(1, "one", "The red kettle")]));
            let text = screen(&a, 120, 40);
            for t in [
                "❯ Kettle photo",
                "    My guess   1  The red kettle ",
                "    Why        It is the brighter one.",
                "one · 12m",
                "1 decision · 1 guess",
            ] {
                assert!(text.contains(t), "{t}: {text}");
            }
            assert!(!text.contains("I'd say"), "{text}");
            assert!(!text.contains("answer ready"), "{text}");
            assert!(!bold_at(&a, "The red kettle "));
        }

        #[test]
        fn a_grounded_reply_reads_id_say() {
            let mut v = taste(1, "one", "The red kettle");
            v["brief"]["recommend_action"] = json!("reply");
            v["brief"]["recommend_basis"] = json!("habit");
            let a = paged(home(vec![v]));
            let text = screen(&a, 120, 40);
            assert!(text.contains("I'd say    1  The red kettle "), "{text}");

            assert!(!text.contains("guess"), "{text}");
            assert!(bold_at(&a, "The red kettle "));
        }

        #[test]
        fn a_guess_is_marked_on_every_screen() {
            let mut a = home(vec![
                taste(1, "one", "The red kettle"),
                taste(2, "two", "The blue kettle"),
            ]);
            // The first screen, narrow, normal and wide (with the decisions beside it).
            for (w, h) in [(80, 24), (120, 40), (170, 45)] {
                let text = screen(&a, w, h);
                assert!(text.contains("2 guesses"), "{text}");
                let line = text.lines().find(|l| l.contains("The red kettle"));
                assert!(
                    line.is_some_and(|l| l.contains("guess \"The red kettle\"")),
                    "{text}"
                );
                assert!(
                    !text.contains("I'd say") && !text.contains("ready"),
                    "{text}"
                );
            }
            press(&mut a, KeyCode::Enter);
            for (w, h) in [(80, 24), (120, 40), (170, 45)] {
                let text = screen(&a, w, h);
                assert!(text.contains("My guess"), "{text}");
                assert!(text.contains("guess \"The blue kettle\""), "closed: {text}");
                assert!(!text.contains("I'd say"), "{text}");
            }
            // Ticked, it is still one.
            later(&mut a, KeyCode::Tab);
            row_with(&lines_of(&a, 120, 40), "My guess   ✓  The red kettle");
            press(&mut a, KeyCode::Esc);
            // Its card.
            press(&mut a, KeyCode::Right);
            let text = screen(&a, 120, 40);
            assert!(text.contains("My guess"), "{text}");

            assert!(!text.contains("I'd"), "{text}");
            later(&mut a, KeyCode::Tab);
            row_with(&lines_of(&a, 120, 40), "My guess    ✓  The red kettle");
            // And what `pooltime view assistant` prints.
            let i: super::super::super::assistant::AItem =
                serde_json::from_value(taste(1, "one", "The red kettle")).unwrap();
            let text = super::super::super::assistant::item_text(&i);
            assert!(text.ends_with(" · my guess: \"The red kettle\""), "{text}");
        }

        #[test]
        fn a_guess_from_any_mix_of_versions_is_marked_or_not_shown() {
            // (the action and the basis as they arrive, what they come from)
            for (action, basis) in [
                (json!("guess"), json!("guess")),
                (json!("guess"), json!("session")),
                // A server from before guesses keeps a reply as it was written.
                (json!("reply"), json!("guess")),
                (json!("reply"), json!("session")),
                (json!("reply"), Value::Null),
                // And drops the action it doesn't know.
                (Value::Null, json!("guess")),
            ] {
                let mut v = taste(1, "one", "The red kettle");
                v["brief"]["recommend_action"] = action.clone();
                v["brief"]["recommend_basis"] = basis.clone();
                let text = screen(&paged(home(vec![v])), 120, 40);
                assert!(text.contains("My guess"), "{action} {basis}: {text}");
                assert!(!text.contains("I'd say"), "{action} {basis}: {text}");
            }
            // No brief, or one with nothing new in it.
            let mut v = taste(1, "one", "x");
            v.as_object_mut().unwrap().remove("brief");
            let text = screen(&paged(home(vec![v])), 120, 40);
            assert!(text.contains("No pick   "), "{text}");
        }

        #[test]
        fn a_guess_on_what_is_the_owners_alone_is_no_suggestion() {
            let none = |f: &dyn Fn(&mut Value), why: &str| {
                let mut v = taste(1, "one", "The red kettle");
                f(&mut v);
                let mut a = paged(home(vec![v]));
                let text = screen(&a, 120, 40);
                assert!(text.contains(why), "{why}: {text}");
                assert!(
                    !text.contains("My guess") && !text.contains("my guess"),
                    "{text}"
                );
                later(&mut a, KeyCode::Tab);
                assert!(a.assistant.reply_text().is_empty(), "nothing for tab");
            };
            let undone = "Merging is yours to decide.";
            none(&|v| v["question"] = json!("Shall I merge it?"), undone);
            none(
                &|v| {
                    v["suggested_answers"] = json!(["Merge it", "Wait"]);
                    v["brief"]["recommend_reply"] = json!("Merge it");
                },
                undone,
            );
            for limit in [
                "money",
                "going public",
                "contacting people",
                "secrets",
                "destructive",
                "physical step",
                "risky deploy",
            ] {
                none(
                    &|v| v["reason"] = json!(format!("hard limit: {limit}: so.")),
                    "This one is always yours.",
                );
            }
            none(
                &|v| v["brief"]["look_first"] = json!("the photo drafts"),
                "Look first the photo drafts · no suggestion until you've seen it",
            );
        }

        #[test]
        fn look_first_says_so_and_offers_the_pull_request() {
            let mut v = taste(1, "one", "x");
            v["brief"]["recommend_action"] = json!("none");
            v["brief"]["look_first"] = json!("the drafts in PR #88");
            let prs = vec![open_pr(88, "open", 1, 0, 0)];
            let mut other = taste(2, "two", "The red kettle");
            other["project"] = json!(SHOP);
            let mut a = paged(open_app(
                vec![done_session("s-one", prs, None)],
                vec![other, v],
                vec![],
            ));
            assert!(screen(&a, 120, 40).contains("look first · 2 options"));
            press(&mut a, KeyCode::Down);
            let text = screen(&a, 120, 40);
            assert!(
                text.contains(
                    "Look first the drafts in PR #88 · no suggestion until you've seen it"
                ),
                "{text}"
            );
            assert!(text.contains("b look at #88"), "{text}");
            // The one it names, not the newest or the first open one.
            a.snap.sessions[0]
                .info
                .prs
                .push(open_pr(90, "open", 1, 0, 0));
            a.snap.sessions[0]
                .info
                .prs
                .insert(0, open_pr(87, "open", 1, 0, 0));
            assert!(screen(&a, 120, 40).contains("b look at #88"));
            assert!(matches!(ch(&mut a, 'b'), Action::OpenUrl(u) if u.ends_with("/88")));
            press(&mut a, KeyCode::Right);
            assert!(screen(&a, 120, 40).contains("b look at #88"));
            assert!(matches!(ch(&mut a, 'b'), Action::OpenUrl(u) if u.ends_with("/88")));
        }

        /// A guess at what is always the owner's is marked at its answer, and asks nothing.
        #[test]
        fn agreeing_to_a_guess_on_an_always_ask_item_holds_it() {
            // Agreed with `tab`, and picked by its number.
            for code in [KeyCode::Tab, KeyCode::Char('1')] {
                let mut a = paged(home(vec![taste(1, "one", "The red kettle")]));
                later(&mut a, code);
                let text = screen(&a, 120, 40);
                assert!(text.contains("My guess   ✓  The red kettle"), "{text}");
                assert_eq!(act_line(&a, 120, 40), "");
                assert_eq!(send_held(&mut a), answer(1, "The red kettle"));
            }
        }

        #[test]
        fn home_counts_answers_ready_and_guesses_apart() {
            let a = home(vec![
                ready(1, "one", "Which region?", "West"),
                taste(2, "two", "The red kettle"),
                several(3, "three"),
                ask(4, "four", "What next?"),
            ]);
            let text = screen(&a, 120, 40);
            assert!(
                text.contains("4 decisions · 1 answer ready · 2 guesses"),
                "{text}"
            );
            assert!(screen(&a, 80, 24).contains("4 decisions · 1 ready · 2 guesses"));
            // An answer ready first, then the guesses, then the rest.
            let mut a = a;
            press(&mut a, KeyCode::Enter);
            let lines = lines_of(&a, 120, 40);
            let at = |t: &str| row_with(&lines, t);
            assert!(at("Which region?") < at("Kettle photo"));
            assert!(at("Kettle photo") < at("Kettle page"));
            assert!(at("Kettle page") < at("What next?"));
        }

        #[test]
        fn tab_answers_one_question_at_a_time() {
            let mut a = paged(home(vec![several(1, "one"), ask(2, "two", "B?")]));
            let text = screen(&a, 120, 40);
            for t in [
                "    Photo · Size · Caption",
                "    Why        It follows the other pages.",
                "▸ 1 of 3   Which kettle leads?",
                "1  The red kettle  ← my guess      2  The blue kettle",
                "2  All of it  ← my guess",
                "1  Yes      2  No      3  Only on phones",
            ] {
                assert!(text.contains(t), "{t}: {text}");
            }
            later(&mut a, KeyCode::Tab);
            assert_eq!(a.assistant.reply_text(), "Photo: the red kettle.");
            assert!(!a.assistant.writing(), "picking never starts writing");
            assert!(screen(&a, 120, 40).contains("▸ 2 of 3"));
            // Not all answered: `enter` sends nothing.
            assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
            assert!(!a.assistant.confirming());
            assert!(held_out(&mut a).is_empty());
            later(&mut a, KeyCode::Tab);
            assert_eq!(
                a.assistant.reply_text(),
                "Photo: the red kettle.\nSize: all of it."
            );
            // No suggestion for the third: `tab` does nothing.
            later(&mut a, KeyCode::Tab);
            assert!(screen(&a, 120, 40).contains("▸ 3 of 3"));
            later(&mut a, KeyCode::Char('2'));
            let all = "Photo: the red kettle.\nSize: all of it.\nCaption: no.";
            assert_eq!(a.assistant.reply_text(), all);
            assert!(
                footer(&a).starts_with("enter send · backspace change an answer"),
                "{}",
                footer(&a)
            );
            assert_eq!(send_held(&mut a), answer(1, all));
        }

        #[test]
        fn a_held_key_answers_two_questions_at_most_and_sends_nothing() {
            for (code, text) in [
                (KeyCode::Tab, "Photo: the red kettle."),
                (KeyCode::Char('2'), "Photo: the blue kettle."),
            ] {
                let mut a = paged(home(vec![several(1, "one")]));
                let t = Instant::now() + Duration::from_secs(5);
                hold_key(&mut a, code, t, 3000);
                let draft = a.assistant.reply_text();
                assert!(draft.starts_with(text), "{code:?}: {draft}");
                assert!(!draft.contains("Caption"), "{code:?}: {draft}");
                assert!(!a.assistant.confirming());
                assert!(held_out(&mut a).is_empty());
            }
        }

        #[test]
        fn after_a_press_too_fast_no_key_answers_until_a_pause() {
            // `1 1 2` typed fast: the second `1` is lost, so the `2` meant for the third question
            // must not answer the second.
            let mut a = paged(home(vec![several(1, "one")]));
            let t = Instant::now() + Duration::from_secs(5);
            let ms = |n| t + Duration::from_millis(n);
            key_at(&mut a, KeyCode::Char('1'), t);
            for (c, n) in [('1', 100), ('2', 200), ('2', 340)] {
                a.status = None;
                key_at(&mut a, KeyCode::Char(c), ms(n));
                assert_eq!(
                    a.assistant.reply_text(),
                    "Photo: the red kettle.",
                    "{c} at {n}"
                );
                let said = a.status.as_ref().map(|s| s.text.clone());
                assert_eq!(
                    said.as_deref(),
                    Some("too fast, ignored: question 2 is next")
                );
            }
            key_at(&mut a, KeyCode::Tab, ms(400));
            assert_eq!(a.assistant.reply_text(), "Photo: the red kettle.");
            key_at(&mut a, KeyCode::Char('1'), ms(660));
            let two = "Photo: the red kettle.\nSize: half the width.";
            assert_eq!(a.assistant.reply_text(), two);
            // The same key again after a quarter of a second, and another at once, are both meant.
            let mut a = paged(home(vec![several(1, "one")]));
            key_at(&mut a, KeyCode::Char('1'), t);
            key_at(&mut a, KeyCode::Char('1'), ms(260));
            key_at(&mut a, KeyCode::Char('2'), ms(300));
            assert_eq!(a.assistant.reply_text(), format!("{two}\nCaption: no."));
        }

        #[test]
        fn at_no_speed_does_a_key_answer_another_question_than_it_was_typed_for() {
            let picks = [["1", "red kettle"], ["2", "blue kettle"]];
            let sizes = [["1", "half the width"], ["2", "all of it"]];
            let texts = [["1", "yes"], ["2", "no"], ["3", "only on phones"]];
            for gap in (100..=400).step_by(20) {
                for (p, z, c) in (0..12).map(|n| (n % 2, n / 2 % 2, n / 4)) {
                    let mut a = paged(home(vec![several(1, "one")]));
                    let t = Instant::now() + Duration::from_secs(5);
                    let typed = [picks[p], sizes[z], texts[c]];
                    let mut kept = 0;
                    for (n, [key, _]) in typed.iter().enumerate() {
                        a.status = None;
                        let before = a.assistant.reply_text();
                        let key = KeyCode::Char(key.chars().next().unwrap());
                        key_at(&mut a, key, t + Duration::from_millis(gap * n as u64));
                        if a.assistant.reply_text() == before {
                            let said = a.status.as_ref().map(|s| s.text.clone());
                            let said = said.unwrap_or_default();
                            assert!(said.starts_with("too fast, ignored"), "{gap} ms: {said}");
                        } else {
                            assert_eq!(kept, n, "{gap} ms, {typed:?}: one was lost before it");
                            kept += 1;
                        }
                    }
                    let draft = &a.assistant.reply_text();
                    for (n, [_, words]) in typed.iter().enumerate() {
                        assert_eq!(draft.contains(words), n < kept, "{gap} ms: {draft}");
                    }
                    if gap >= 260 {
                        assert_eq!(kept, 3, "{gap} ms");
                    }
                }
            }
        }

        /// What can't be undone, and a sign-off: agreed with, picked by number, or one answer of
        /// several, each says what it does before it goes. The owner's own words never do.
        #[test]
        fn what_cant_be_undone_is_always_said_first() {
            for (question, yes, vague) in [
                ("Which file do I use?", "Overwrite the old one", false),
                ("What do they get?", "Refund them in full", false),
                ("What next with it?", "Cancel the plan", false),
                ("Where does it go?", "Push it to main", false),
                ("What about Monday?", "Go live on Monday", false),
                ("What do you say to the mock?", "Signed off", false),
                ("What do you say to the mock?", "Looks good", false),
                ("What about the old page?", "Remove it", false),
                ("Overwrite the old one?", "Yes", true),
                ("Do I refund them?", "Yes, go ahead", true),
                ("Do I cancel the plan?", "OK", true),
                ("Is it OK to push to main?", "Do it", true),
                ("Do we go live on Monday?", "Yes", true),
                ("Can you sign off the mock?", "Yes", true),
                ("Do I remove the old page?", "Go for it", true),
            ] {
                let single = |key: KeyCode, own: bool| {
                    let mut v = ask(1, "one", question);
                    v["suggested_answers"] = json!([yes, "No, thanks"]);
                    v["brief"] = json!({
                        "needs": "Settle it.", "recommend_action": "reply",
                        "recommend_reply": yes, "recommend_basis": "rule"
                    });
                    let mut a = paged(home(vec![v]));
                    if own {
                        later(&mut a, KeyCode::Char(' '));
                        type_text(&mut a, &format!("{yes}, today"));
                    }
                    later(&mut a, key);
                    let says = !act_line(&a, 120, 40).is_empty();
                    later(&mut a, KeyCode::Enter);
                    assert!(!a.assistant.confirming());
                    says
                };
                assert!(single(KeyCode::Tab, false), "{question} {yes}: tab");
                assert!(single(KeyCode::Char('1'), false), "{question} {yes}: 1");
                // "No" names what the question does.
                assert_eq!(single(KeyCode::Char('2'), false), vague, "{question}: 2");
                assert!(!single(KeyCode::Enter, true), "{question} {yes}: typed");
                let several = |key: KeyCode| {
                    let mut v = several(1, "one");
                    v["question"] = json!("Two things.");
                    let label = if vague { "Step" } else { "Old one" };
                    v["brief"]["parts"] = json!([
                        {"label": "Colour", "ask": "Which colour?",
                         "options": ["Red", "Blue"], "pick": 0, "basis": "rule"},
                        {"label": label, "ask": question,
                         "options": [yes, "Not yet"], "pick": 0, "basis": "rule"}
                    ]);
                    let mut a = paged(home(vec![v]));
                    later(&mut a, key);
                    // Not before `enter` would send.
                    let first = !act_line(&a, 120, 40).is_empty();
                    later(&mut a, key);
                    (first, !act_line(&a, 120, 40).is_empty())
                };
                assert_eq!(several(KeyCode::Tab), (false, true), "{question} {yes}");
                assert!(several(KeyCode::Char('1')).1, "{question} {yes}");
            }
        }

        /// What is said of `reply` to `question` once it is ticked, and that it is held: by `tab`, by number, in a reply
        /// built of several, and by number with nothing of the judge's (an older server).
        fn asks(question: &str, reply: &str, f: &dyn Fn(&mut Value)) -> [String; 4] {
            let mut one = ask(1, "one", question);
            one["suggested_answers"] = json!([reply, "Blue"]);
            one["brief"] = json!({"needs": "Settle it.", "recommend_action": "reply",
                    "recommend_reply": reply, "recommend_basis": "rule"});
            let mut two = several(1, "one");
            two["question"] = json!("Two things.");
            two["always_ask"] = json!(false);
            two["reason"] = json!("judge held it for the owner");
            two["brief"]["parts"] = json!([
                {"label": "Side", "ask": "Which side?",
                 "options": ["Left", "Right"], "pick": 0, "basis": "rule"},
                {"label": "Step", "ask": question,
                 "options": [reply, "Blue"], "pick": 0, "basis": "rule"}
            ]);
            f(&mut one);
            let mut old = one.clone();
            old["brief"] = Value::Null;
            f(&mut two);
            [
                (&one, KeyCode::Tab),
                (&one, KeyCode::Char('1')),
                (&two, KeyCode::Char('1')),
                (&old, KeyCode::Char('1')),
            ]
            .map(|(v, key)| {
                let mut a = paged(home(vec![v.clone()]));
                later(&mut a, key);
                if v["brief"]["parts"].is_array() {
                    later(&mut a, key);
                }
                let says = act_line(&a, 160, 40);
                later(&mut a, KeyCode::Enter);
                assert_eq!(
                    a.assistant_flush(Instant::now()).len(),
                    1,
                    "{question} {reply}: {}",
                    screen(&a, 120, 40)
                );
                says
            })
        }

        fn asks_first(question: &str, reply: &str, f: &dyn Fn(&mut Value)) -> [bool; 4] {
            asks(question, reply, f).map(|says| !says.is_empty())
        }

        /// An answer that opens as a decline may let it happen all the same: that is said
        /// like any other, and not as what it does.
        #[test]
        fn an_answer_that_seems_to_decline_is_named_too() {
            let review = "Do you want to review before I merge #12?";
            for (question, reply, says) in [
                (
                    "Merge #12?",
                    "Wait for CI, then go ahead",
                    "its question mentions a merge",
                ),
                (
                    "Merge #12?",
                    "No problem, do it",
                    "its question mentions a merge",
                ),
                ("Merge #12?", "No", "its question mentions a merge"),
                (review, "No, go ahead", "its question mentions a merge"),
                (review, "No", "its question mentions a merge"),
                (review, "Yes", "its question mentions a merge"),
                (
                    "Any objection to merging #12?",
                    "No",
                    "its question mentions a merge",
                ),
                (
                    "Should I keep the old table or delete it?",
                    "No, get rid of it",
                    "its question mentions a delete",
                ),
                (
                    "Shall I carry on deleting the old photos?",
                    "Keep going",
                    "its question mentions a delete",
                ),
            ] {
                assert_eq!(
                    asks(question, reply, &|_| {}),
                    [says; 4],
                    "{question} {reply}"
                );
            }
        }

        /// One rule for every way of answering: each act, sign-off and word of the screen is said,
        /// whether the answer has it or only the question, by `tab`, by number and in a reply built
        /// of several. So is that it can't be undone. An item that is always the owner's says nothing by
        /// itself. An answer that says no or to keep something has the line too: it may be what lets
        /// it happen.
        fn every_act_is_said_whichever_way_it_is_answered(share: usize) {
            use crate::fleet::guess::CANT_UNDO;
            use crate::fleet::server::assistant::rules::KEYWORD_SCREEN;
            let more = [
                "push it to main",
                "ship it to customers",
                "send it to the client",
                "submit it to the store",
                "roll it out",
                "cancel the plan",
                "reset the database",
                "turn it off for good",
                "land it",
                "sign off",
                "approve",
                "looks good",
            ];
            let all = CANT_UNDO.iter().chain(KEYWORD_SCREEN).chain(&more);
            for word in all.skip(share).step_by(SHARES) {
                let (ask, plain) = (format!("What about {word}?"), &|_: &mut Value| {});
                assert_eq!(
                    asks_first("What now?", &format!("I say {word}"), plain),
                    [true; 4],
                    "{word}"
                );
                assert_eq!(
                    asks_first(&ask, "The small one", plain),
                    [true; 4],
                    "{word}"
                );
                assert_eq!(asks_first(&ask, "No", plain), [true; 4], "{word}: No");
                for no in ["Keep it", "Hold it", "Leave them", "Wait", "Keep"] {
                    assert_eq!(asks_first(&ask, no, plain), [true; 4], "{word}: {no}");
                }
            }
        }

        const SHARES: usize = 5;
        in_parts!(every_act_is_said_whichever_way_it_is_answered:
            from_1(0), from_2(1), from_3(2), from_4(3), from_5(4),
        );

        #[test]
        fn a_decision_marked_for_good_says_so() {
            let plain = |_: &mut Value| {};
            assert_eq!(
                asks_first("Which one?", "The small one", &plain),
                [false; 4]
            );
            let always = |v: &mut Value| v["always_ask"] = json!(true);
            assert_eq!(
                asks_first("Which one?", "The small one", &always),
                [false; 4]
            );
            let for_good = |v: &mut Value| v["brief"]["irreversible"] = json!(true);
            // (The last has no brief to say so.)
            assert_eq!(
                asks_first("Which one?", "The small one", &for_good),
                [true, true, true, false]
            );
            assert_eq!(
                asks("Which one?", "The small one", &for_good)[0],
                "this decision is marked \"can't be undone\""
            );
            let mut kept = ask(1, "one", "Do they go?");
            kept["suggested_answers"] = json!(["Go", "Keep them"]);
            kept["brief"] = json!({"needs": "Settle it.", "irreversible": true});
            for key in ['1', '2'] {
                let mut a = paged(home(vec![kept.clone()]));
                later(&mut a, KeyCode::Char(key));
                let says = "this decision is marked \"can't be undone\"";
                assert_eq!(act_line(&a, 120, 40), says, "{key}");
            }
            assert_eq!(asks_first("Do I hold the merge?", "No", &plain), [true; 4]);
            assert_eq!(asks_first("Merge it?", "No, delete it", &plain), [true; 4]);
        }

        /// What a declined question names only comes up: the act of the other one is said as done.
        #[test]
        fn a_declined_question_is_only_mentioned() {
            let line = |reason: &str, first: (&str, [&str; 2]), keys: [char; 2]| {
                let mut v = several(1, "one");
                v["question"] = json!(format!("{} and delete the old labels?", first.0));
                v["always_ask"] = json!(true);
                v["reason"] = json!(reason);
                v["brief"]["parts"] = json!([
                    {"label": first.0, "ask": format!("{} now?", first.0), "options": first.1},
                    {"label": "Old labels", "ask": "Delete the old labels?",
                     "options": ["Yes, delete them", "No, keep them"]}
                ]);
                let mut a = paged(home(vec![v]));
                for k in keys {
                    later(&mut a, KeyCode::Char(k));
                }
                act_line(&a, 120, 40)
            };
            let merge = ("Merge PR #12", ["Yes, merge it", "No, hold it"]);
            let s = line("hard limit: direction", merge, ['1', '2']);
            assert_eq!(s, "merges #12 · its question mentions a delete");
            let size = ("Page size", ["Small", "Large"]);
            let s = line("hard limit: destructive", size, ['1', '2']);
            assert_eq!(s, "this decision is marked \"deletes data\"");
        }

        /// What the owner said to a like question is no ground for what can't be undone, whatever
        /// a server says: one reply is no more suggested than one of several.
        #[test]
        fn a_habit_suggests_no_reply_that_cant_be_undone() {
            for (basis, cited, question, reply, kept) in [
                ("habit", true, "Delete the old table?", "Yes", false),
                ("habit", true, "What about the old table?", "Wipe it", false),
                ("precedent", false, "Delete the old table?", "Yes", false),
                ("precedent", true, "Delete the old table?", "Yes", true),
                ("rule", false, "Delete the old table?", "Yes", true),
                ("habit", false, "Merge #12?", "Yes, merge it", true),
                ("habit", false, "Which side is it on?", "Left", true),
            ] {
                let mut v = ask(1, "one", question);
                v["suggested_answers"] = json!([reply, "Another"]);
                v["precedent"] = json!(cited.then_some("You said so on Monday."));
                v["reply"] = json!(reply);
                v["brief"] = json!({"needs": "Settle it.", "recommend_action": "reply",
                    "recommend_reply": reply, "recommend_basis": basis});
                let mut a = paged(home(vec![v]));
                assert_eq!(
                    screen(&a, 120, 40).contains("I'd say"),
                    kept,
                    "{basis} {question}"
                );
                later(&mut a, KeyCode::Tab);
                assert_eq!(a.assistant.reply_text(), if kept { reply } else { "" });
            }
        }

        /// A brief from before several questions: the reply that merges keeps its suggestion and its
        /// why, whatever the question it leaves open names.
        #[test]
        fn an_old_brief_keeps_its_suggestion_to_merge() {
            for (reply, kept) in [
                (
                    "OK to merge #12. I'll answer the note question later.",
                    true,
                ),
                ("Merge #12. Yes to the rest.", false),
                ("Merge #12 and remove the note.", false),
                ("Yes", false),
            ] {
                let question =
                    "OK to merge PR #12, and should closing the page remove its draft note?";
                let mut v = ask(1, "one", question);
                v["always_ask"] = json!(true);
                v["reason"] = json!("hard limit: direction: the note is new behaviour.");
                v["suggested_answers"] = json!([reply, "Not yet"]);
                v["brief"] = json!({
                    "summary": "PR #12 shows the kettle page. CI is green.",
                    "needs": "OK the #12 merge, and decide if closing the page removes its note.",
                    "recommend_action": "reply", "recommend_reply": reply,
                    "recommend_why": "You OK'd a like merge today.", "recommend_basis": "habit"
                });
                let mut a = paged(home(vec![v]));
                let text = screen(&a, 120, 40);
                assert_eq!(text.contains("I'd say"), kept, "{reply}: {text}");
                assert_eq!(text.contains("1 answer ready"), kept, "{reply}: {text}");
                assert_eq!(
                    text.contains("You OK'd a like merge"),
                    kept,
                    "{reply}: {text}"
                );
                if kept {
                    assert!(!text.contains("can't be undone"), "{text}");
                    later(&mut a, KeyCode::Tab);
                    let says = act_line(&a, 120, 40);
                    assert!(says.contains("mentions a merge"), "{says}");
                }
            }
        }

        /// A merge nobody picked an answer for says nothing of it; a delete says why there is none.
        #[test]
        fn a_question_without_a_pick_says_why_only_where_it_cant_be_undone() {
            for (ask, note) in [
                ("Merge PR #12 now?", false),
                ("Which side?", false),
                ("Delete the old table?", true),
                ("Merge #12 and delete the old table?", true),
            ] {
                let mut v = several(1, "one");
                v["brief"]["parts"] = json!([
                    {"label": "Step", "ask": ask, "options": ["Yes", "No"]},
                    {"label": "Colour", "ask": "Which colour?", "options": ["Red", "Blue"]}
                ]);
                let text = screen(&paged(home(vec![v])), 120, 40);
                assert_eq!(
                    text.contains("no pick: can't be undone"),
                    note,
                    "{ask}: {text}"
                );
                assert_eq!(
                    text.to_lowercase().contains("no pick"),
                    note,
                    "{ask}: {text}"
                );
                assert!(!text.to_lowercase().contains("no guess"), "{ask}: {text}");
            }
        }

        /// What an item is marked as is said as that, and not as what an answer does.
        #[test]
        fn a_mark_is_said_as_a_mark() {
            let mut v = ask(1, "one", "How often should it run?");
            v["always_ask"] = json!(true);
            v["reason"] = json!("hard limit: destructive: old copies go");
            v["suggested_answers"] = json!(["Nightly", "Weekly"]);
            let mut a = paged(home(vec![v]));
            later(&mut a, KeyCode::Char('1'));
            assert_eq!(
                act_line(&a, 120, 40),
                "this decision is marked \"deletes data\""
            );
            assert!(screen(&a, 120, 40).contains(" · deletes data · "));
        }

        /// An answer ready comes first and what is to be left alone last, though it waited longest; the
        /// cursor starts on a decision.
        #[test]
        fn what_is_to_leave_is_listed_after_the_decisions() {
            let one = |id: i64, q: &str, leave: bool, at: u64| {
                let mut v = ask(id, "s", q);
                v["created_at"] = json!(at);
                v["brief"] = if leave {
                    json!({"needs": q, "recommend_action": "wait"})
                } else {
                    json!({"needs": q, "recommend_action": "none"})
                };
                v
            };
            let mut ready = one(3, "Third thing", false, 3_000);
            ready["suggested_answers"] = json!(["Go"]);
            ready["brief"] = json!({"needs": "Third thing", "recommend_action": "reply",
                "recommend_reply": "Go", "recommend_basis": "rule"});
            let list = vec![
                one(1, "First thing", true, 1_000),
                one(2, "Second thing", false, 2_000),
                ready,
                one(4, "Fourth thing", true, 4_000),
            ];
            let a = home(list.clone());
            let in_order = |text: &str| {
                let at = ["Third", "Second", "First", "Fourth"]
                    .map(|t| text.find(&format!("{t} thing")));
                let shown: Vec<_> = at.iter().flatten().collect();
                assert!(shown.len() > 2 && shown.is_sorted(), "{at:?} {text}");
            };
            in_order(&screen(&a, 120, 40));
            let a = paged(home(list));
            let text = screen(&a, 120, 40);
            in_order(&text);
            assert!(
                text.contains("❯ Third thing") && text.contains("Fourth thing"),
                "{text}"
            );
        }

        /// A question whose suggestion was dropped has no why, and says what bars one.
        #[test]
        fn a_dropped_suggestion_takes_its_why_with_it() {
            let mut v = several(1, "one");
            v["always_ask"] = json!(false);
            v["brief"]["recommend_why"] =
                json!("It is safe to do. Table: nobody uses it. Colour: it matches the logo.");
            v["brief"]["parts"] = json!([
                {"label": "Table", "ask": "Delete the old table?",
                 "options": ["Yes", "No"], "pick": 0, "basis": "habit"},
                {"label": "Colour", "ask": "Which colour?",
                 "options": ["Red", "Blue"], "pick": 0, "basis": "habit"}
            ]);
            let a = paged(home(vec![v]));
            let text = screen(&a, 120, 40);
            assert!(text.contains("no pick: can't be undone"), "{text}");
            assert!(!text.contains("nobody") && !text.contains("safe"), "{text}");
            assert_eq!(text.matches("Why  ").count(), 1, "{text}");
            assert!(text.contains("It matches the logo."), "{text}");
        }

        /// The act is named whoever's call it is, for one answer and for one of several, and from
        /// the question where the answer and its label say nothing. One that declines is never said
        /// to do it.
        #[test]
        fn the_line_under_a_tick_names_the_act() {
            let foot = |always: bool, parts: bool, label: &str, reply: &str, width: u16| {
                let mut v = ask(1, "one", "Merge PR #12 now?");
                v["suggested_answers"] = json!([reply, "Show me"]);
                v["brief"] = json!({"needs": "Settle it.", "recommend_action": "reply",
                    "recommend_reply": reply, "recommend_basis": "rule"});
                if parts {
                    v = several(1, "one");
                    v["brief"]["parts"] = json!([
                        {"label": label, "ask": "Merge PR #12 now?",
                         "options": [reply, "Show me"], "pick": 0, "basis": "rule"},
                        {"label": "Colour", "ask": "Which colour?",
                         "options": ["Red", "Blue"], "pick": 0, "basis": "rule"}
                    ]);
                }
                v["always_ask"] = json!(always);
                v["reason"] = json!(if always {
                    "hard limit: direction: a visual choice"
                } else {
                    "judge held it for the owner"
                });
                let mut a = paged(home(vec![v]));
                later(&mut a, KeyCode::Tab);
                if parts {
                    later(&mut a, KeyCode::Tab);
                }
                act_line(&a, width, 40)
            };
            for always in [true, false] {
                for label in ["Merge #12", "Step"] {
                    for yes in ["Yes", "Yes, merge it"] {
                        for width in [120, 80, 60, 44] {
                            for parts in [true, false] {
                                let line = foot(always, parts, label, yes, width);
                                assert_eq!(line, "merges #12", "{width}");
                            }
                        }
                    }
                    for no in ["Not yet", "Another day", "Wait, I'll merge it"] {
                        for parts in [true, false] {
                            let line = foot(always, parts, label, no, 120);
                            let own = no.contains("merge");
                            let whose = if own { "" } else { "its question " };
                            assert_eq!(line, format!("{whose}mentions a merge"));
                        }
                    }
                }
            }
        }

        /// A bare yes to what only the judge's own words name.
        #[test]
        fn a_bare_yes_says_what_the_judge_says_it_does() {
            for (field, asks) in [("Overwrite the old one", true), ("Pick the red one", false)] {
                let mut v = ask(1, "one", "Shall I?");
                v["suggested_answers"] = json!(["Yes", "Not yet"]);
                v["brief"] = json!({"needs": field, "recommend_action": "reply",
                    "recommend_reply": "Yes", "recommend_basis": "rule"});
                for key in [KeyCode::Tab, KeyCode::Char('1')] {
                    let mut a = paged(home(vec![v.clone()]));
                    later(&mut a, key);
                    assert_eq!(!act_line(&a, 120, 40).is_empty(), asks, "{field}");
                }
            }
        }

        /// A habit is no lean for what can't be undone, whatever a server says; a merge is one.
        #[test]
        fn a_habit_picks_no_answer_that_cant_be_undone() {
            for (basis, ask, option, kept) in [
                ("habit", "Merge PR #12 now?", "Yes, merge it", true),
                ("habit", "Delete the old table?", "Yes", false),
                ("habit", "What about the old table?", "Delete it", false),
                ("habit", "Is the mock signed off?", "Yes", false),
                ("rule", "Delete the old table?", "Yes", true),
                ("precedent", "Delete the old table?", "Yes", false),
                ("cited", "Delete the old table?", "Yes", true),
            ] {
                let mut v = several(1, "one");
                let mut basis = basis;
                if basis == "cited" {
                    v["precedent"] = json!("You said to delete the old table on Monday.");
                    basis = "precedent";
                }
                v["brief"]["summary"] = json!("");
                v["brief"]["parts"] = json!([
                    {"label": "Colour", "ask": "Which colour?", "options": ["Red", "Blue"]},
                    {"label": "Step", "ask": ask, "options": [option, "Not yet"],
                     "pick": 0, "basis": basis}
                ]);
                let mut a = paged(home(vec![v]));
                let marked = screen(&a, 120, 40).contains("← I'd say");
                assert_eq!(marked, kept, "{basis}: {ask} {option}");
                later(&mut a, KeyCode::Char('1'));
            }
        }

        #[test]
        fn picking_an_answer_to_a_risky_question_says_what_it_does() {
            let send = |question: &str, answers: &[&str], key: char, card: bool| {
                let mut v = ask(1, "one", question);
                v["suggested_answers"] = json!(answers);
                let mut a = paged(home(vec![v]));
                if card {
                    press(&mut a, KeyCode::Right);
                }
                later(&mut a, KeyCode::Char(key));
                let says = act_line(&a, 120, 40);
                assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
                assert_eq!(held_out(&mut a).len(), 1, "held, and nothing asked");
                says
            };
            for card in [false, true] {
                for yes in [
                    "Yes",
                    "Yes, go ahead",
                    "OK",
                    "Do it",
                    "Go for it",
                    "Now",
                    "Yes, as planned",
                    "Sounds good",
                ] {
                    let all = [yes, "Wait for now", "Keep it back", "No, leave it"];
                    let says = send("Shall I deploy it now?", &all, '1', card);
                    assert_eq!(says, "can't be undone: deploys", "{yes}, card: {card}");
                    for no in ['2', '3', '4'] {
                        let says = send("Shall I deploy it now?", &all, no, card);
                        assert_eq!(says, "its question mentions a deploy", "{no}, card: {card}");
                    }
                }
                let fine = send("Is the blue one fine?", &["Yes", "No"], '1', card);
                assert_eq!(fine, "");
                // A word of the keyword screen in the question is enough.
                let says = send("What should the price be?", &["5", "9"], '1', card);
                assert_eq!(says, "its question mentions money");
                // But not where it only asks how a price shows.
                let says = send("Which side is the price on?", &["Right", "Left"], '1', card);
                assert_eq!(says, "");
            }
        }

        #[test]
        fn every_answer_of_a_built_reply_carries_its_own_label() {
            let built = |labels: [&str; 3], asks: [&str; 3]| {
                let mut v = several(1, "one");
                for n in 0..3 {
                    v["brief"]["parts"][n]["label"] = json!(labels[n]);
                    v["brief"]["parts"][n]["ask"] = json!(asks[n]);
                }
                let mut a = paged(home(vec![v]));
                assert!(screen(&a, 120, 40).contains("1 of 3"), "{labels:?}");
                for c in ['1', '2', '3'] {
                    later(&mut a, KeyCode::Char(c));
                }
                a.assistant.reply_text()
            };
            let asks = ["Which kettle leads?", "How large is it?", "Any caption?"];
            for (labels, want) in [
                (["Photo", "Size", "Caption"], ["Photo", "Size", "Caption"]),
                (
                    ["", "Size", "  "],
                    ["Which kettle leads", "Size", "Any caption"],
                ),
                (
                    ["Page", "page", "Caption"],
                    ["Which kettle leads", "How large is it", "Caption"],
                ),
                (
                    ["?", "Size:", "- : -"],
                    ["Which kettle leads", "Size", "Any caption"],
                ),
                (["Photo: top", "Size.", "Q3"], ["Photo top", "Size", "Q3"]),
            ] {
                let [a, b, c] = want;
                assert_eq!(
                    built(labels, asks),
                    format!("{a}: the red kettle.\n{b}: all of it.\n{c}: only on phones."),
                    "{labels:?}"
                );
            }
            // Not even the questions tell them apart.
            assert_eq!(
                built(["", "", ""], ["Which?", "Which?", "Which?"]),
                "Question 1: the red kettle.\nQuestion 2: all of it.\nQuestion 3: only on phones."
            );
        }

        #[test]
        fn all_answered_no_question_is_marked() {
            let mut a = paged(home(vec![several(1, "one")]));
            for c in ['1', '2', '3'] {
                later(&mut a, KeyCode::Char(c));
            }
            let text = screen(&a, 120, 40);
            assert!(!text.contains("▸ "), "{text}");
            assert!(
                text.contains("✓ 3 of 3   Caption: only on phones."),
                "{text}"
            );
            assert!(!text.contains("tab agree"), "{text}");
            assert!(footer(&a).starts_with("enter send · backspace change an answer · esc clear"));
            let narrow = lines_of(&a, 80, 24).pop().unwrap();
            for t in ["enter send", "backspace change", "esc clear"] {
                assert!(narrow.contains(t), "{t}: {narrow}");
            }
            let buf = rendered(&a, 80, 24);
            assert_eq!(
                fg_at(&buf, "enter send ·").0,
                super::super::super::ui::LAVENDER
            );
            let all = a.assistant.reply_text();
            later(&mut a, KeyCode::Tab);
            assert_eq!(a.assistant.reply_text(), all, "tab changes no answer");
            later(&mut a, KeyCode::Char('1'));
            assert_eq!(a.assistant.reply_text(), all, "nor a number");
            later(&mut a, KeyCode::Backspace);
            assert!(screen(&a, 120, 40).contains("▸ 3 of 3"));
            later(&mut a, KeyCode::Char('1'));
            assert!(a.assistant.reply_text().ends_with("Caption: yes."));
            later(&mut a, KeyCode::Backspace);
            later(&mut a, KeyCode::Backspace);
            assert!(screen(&a, 120, 40).contains("▸ 2 of 3"));
            assert!(
                footer(&a).starts_with("enter send · 1-2 pick another"),
                "{}",
                footer(&a)
            );
        }

        #[test]
        fn a_question_without_a_guess_says_what_to_press() {
            let mut v = several(1, "one");
            v["brief"]["look_first"] = json!("the page in PR #88");
            v["brief"]["parts"][0]["sign_off"] = json!(false);
            v["brief"]["parts"][1]["sign_off"] = json!(false);
            v["brief"]["parts"][2]["sign_off"] = json!(true);
            v["brief"]["parts"][2]["left_out"] = json!(1);
            let prs = vec![open_pr(88, "open", 1, 0, 0)];
            let mut a = paged(open_app(
                vec![done_session("s-one", prs, None)],
                vec![v],
                vec![],
            ));
            let row = |a: &App, w: u16, h: u16| {
                let lines = lines_of(a, w, h);
                lines[row_with(&lines, "Does it have a caption?")].clone()
            };
            assert!(
                row(&a, 120, 40).ends_with("b look at #88"),
                "{}",
                row(&a, 120, 40)
            );
            assert!(screen(&a, 120, 40).contains("1 longer answer not listed: o opens the session"));
            later(&mut a, KeyCode::Tab);
            later(&mut a, KeyCode::Tab);
            let wide = row(&a, 120, 40);
            assert!(wide.ends_with("b look at #88"), "{wide}");
            let narrow = row(&a, 80, 24);
            assert!(narrow.ends_with("b look at #88"), "{narrow}");
            let text = screen(&a, 80, 24);
            assert_eq!(text.matches("look at #88").count(), 1, "{text}");
            // Still offered once all are answered.
            later(&mut a, KeyCode::Char('1'));
            assert!(footer(&a).contains("b PR #88"), "{}", footer(&a));
        }

        #[test]
        fn a_held_reply_an_older_server_files_reads_as_a_guess() {
            let mut v = taste(1, "one", "x");
            v.as_object_mut().unwrap().remove("brief");
            v["reply"] = json!("The red kettle");
            v["always_ask"] = json!(false);
            v["reason"] = json!("not sure which.");
            let mut a = paged(home(vec![v.clone()]));
            let text = screen(&a, 120, 40);
            assert!(text.contains("My guess   1  The red kettle "), "{text}");
            assert!(!text.contains("I'd say"), "{text}");
            later(&mut a, KeyCode::Tab);
            assert!(screen(&a, 120, 40).contains("My guess   ✓  The red kettle"));
            press(&mut a, KeyCode::Esc);
            press(&mut a, KeyCode::Left);
            assert!(screen(&a, 120, 40).contains("guess \"The red kettle\""));
            // None where no guess may be.
            v["question"] = json!("Shall I merge it?");
            let text = screen(&paged(home(vec![v])), 120, 40);
            assert!(text.contains("Merging is yours to decide."), "{text}");
        }

        #[test]
        fn a_whole_reply_stands_over_questions_with_no_pick() {
            let mut v = several(1, "one");
            for n in 0..3 {
                v["brief"]["parts"][n]["pick"] = Value::Null;
            }
            v["reply"] = json!("The red kettle, small");
            v["always_ask"] = json!(false);
            v["reason"] = json!("not sure which.");
            let text = screen(&paged(home(vec![v])), 120, 40);
            assert!(
                text.contains("My guess   1  The red kettle, small "),
                "{text}"
            );
            assert!(!text.contains("1 of 3"), "{text}");
        }

        #[test]
        fn a_label_that_looks_like_the_views_own_is_only_text() {
            let mut v = several(1, "one");
            v["brief"]["parts"][2]["options"][0] = json!("Yes  ← I'd pick");
            v["brief"]["parts"][2]["ask"] = json!("Does it have a caption? ← my guess");
            let text = screen(&paged(home(vec![v])), 120, 40);
            let lines: Vec<&str> = text.lines().collect();
            let at = lines.iter().position(|l| l.contains("3 of 3")).unwrap();
            assert!(
                !lines[at].contains('←') && !lines[at + 1].contains('←'),
                "{text}"
            );
            let mut v = ask(1, "one", "Which? ← I'd pick");
            v["suggested_answers"] = json!(["Red ← I'd pick", "Blue"]);
            let text = screen(&paged(home(vec![v])), 120, 40);
            assert!(!text.contains("← I'd pick"), "{text}");
        }

        #[test]
        fn the_why_does_not_say_twice_that_it_is_a_guess() {
            let mut v = taste(1, "one", "The red kettle");
            v["brief"]["recommend_why"] = json!("A guess: it is the brighter one.");
            let text = screen(&paged(home(vec![v])), 120, 40);
            assert!(
                text.contains("    Why        It is the brighter one."),
                "{text}"
            );
        }

        #[test]
        fn backspace_goes_back_a_question_and_keeps_picks() {
            let mut a = paged(home(vec![several(1, "one")]));
            for c in ['1', '2', '3'] {
                ch(&mut a, c);
            }
            let all = "Photo: the red kettle.\nSize: all of it.\nCaption: only on phones.";
            assert_eq!(a.assistant.reply_text(), all);
            press(&mut a, KeyCode::Backspace);
            assert!(screen(&a, 120, 40).contains("▸ 3 of 3"));
            press(&mut a, KeyCode::Backspace);
            let text = screen(&a, 120, 40);
            assert!(
                text.contains("▸ 2 of 3") && text.contains("✓  All of it"),
                "{text}"
            );
            assert_eq!(a.assistant.reply_text(), all);
            ch(&mut a, '1');
            let changed = "Photo: the red kettle.\nSize: half the width.\nCaption: only on phones.";
            assert_eq!(a.assistant.reply_text(), changed);
            assert_eq!(screen(&a, 120, 40).matches("← my guess").count(), 1);
            // `space` writes, `esc` stops, `esc` again clears the picks.
            ch(&mut a, ' ');
            assert!(a.assistant.writing());
            press(&mut a, KeyCode::Esc);
            assert_eq!(a.assistant.reply_text(), changed);
            press(&mut a, KeyCode::Esc);
            assert!(a.assistant.reply_text().is_empty());
            assert!(screen(&a, 120, 40).contains("▸ 1 of 3"));
            // Taken back, the picks are there again.
            for c in ['1', '2', '3'] {
                ch(&mut a, c);
            }
            later(&mut a, KeyCode::Enter);
            ch(&mut a, 'u');
            assert_eq!(a.assistant.reply_text(), all);
            assert!(screen(&a, 120, 40).contains("✓ 3 of 3"));
            press(&mut a, KeyCode::Backspace);
            assert!(screen(&a, 120, 40).contains("▸ 3 of 3"));
            assert_eq!(send_held(&mut a), answer(1, all));
        }

        #[test]
        fn the_built_reply_is_screened_as_a_whole() {
            // An ordinary question each: nothing is said.
            let mut v = several(1, "one");
            v["always_ask"] = json!(false);
            v["reason"] = json!("judge held it for the owner: taste.");
            let sent = |v: &Value| {
                let mut a = paged(home(vec![v.clone()]));
                for c in ['1', '1', '2'] {
                    later(&mut a, KeyCode::Char(c));
                }
                act_line(&a, 120, 40)
            };
            assert_eq!(sent(&v), "");
            // One option picked, or one question, names a deploy.
            let mut one = v.clone();
            one["brief"]["parts"][2]["options"][1] = json!("Deploy it");
            assert_eq!(sent(&one), "can't be undone: deploys");
            let mut one = v.clone();
            one["brief"]["parts"][1]["ask"] = json!("Which size do I deploy?");
            assert_eq!(sent(&one), "its question mentions a deploy");
        }

        #[test]
        fn three_questions_fit_80_columns() {
            let mut a = paged(home(vec![several(1, "one"), ask(2, "two", "B?")]));
            let text = screen(&a, 80, 24);
            for t in [
                "← my guess",
                "▸ 1 of 3   Which kettle leads?",
                "2 of 3   How large is it?",
                "3 of 3   Does it have a caption?",
                "3  Only on phones",
            ] {
                assert!(text.contains(t), "{t}: {text}");
            }
            // On the shortest screens the question the keys answer stays in sight.
            for c in ['1', '2'] {
                ch(&mut a, c);
            }
            let text = screen(&a, 80, 16);
            assert!(text.contains("▸ 3 of 3"), "{text}");
        }

        #[test]
        fn several_questions_answer_the_same_on_the_card() {
            let mut a = paged(home(vec![several(1, "one")]));
            press(&mut a, KeyCode::Right);
            let text = screen(&a, 120, 40);
            assert!(text.contains(" Photo · Size · Caption"), "{text}");
            assert!(text.contains("▸ 1 of 3"), "{text}");
            // The question the keys answer stays in sight on a short screen.
            (a.width, a.page) = (80, 13);
            later(&mut a, KeyCode::Tab);
            later(&mut a, KeyCode::Tab);
            let text = screen(&a, 80, 24);
            assert!(text.contains("3  Only on phones"), "{text}");
            assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
            assert!(a.assistant.held_text().is_none(), "one is left");
            later(&mut a, KeyCode::Char('1'));
            assert!(matches!(
                send_held(&mut a),
                Action::AssistantAnswer { id: 1, .. }
            ));
        }

        #[test]
        fn a_short_card_leaves_out_what_is_open_to_keep_the_marked_question_in_sight() {
            let mut v = several(1, "one");
            v["brief"]["look_first"] = json!("the page in PR #88");
            v["brief"]["parts"][0]["sign_off"] = json!(false);
            let prs = vec![open_pr(88, "open", 1, 0, 0)];
            let mut a = paged(open_app(
                vec![done_session("s-one", prs, None)],
                vec![v],
                vec![],
            ));
            press(&mut a, KeyCode::Right);
            a.page = 34;
            let text = screen(&a, 120, 40);
            assert!(text.contains(" PR  "), "{text}");
            // Its number is no warning: what state it is in has the colour.
            assert_eq!(fg_at(&rendered(&a, 120, 40), "#88  ").0, GREY);
            // What to look at has its key once, on the last line.
            assert_eq!(text.matches("look at #88").count(), 1, "{text}");
            // What is open goes below it, then its why.
            for (h, pr, why) in [(24, true, true), (21, false, true), (20, false, false)] {
                let text = screen(&a, 80, h);
                assert_eq!(text.contains(" PR  "), pr, "{h}: {text}");
                assert_eq!(text.contains(" Why "), why, "{h}: {text}");
                assert!(text.contains("3  Only on phones"), "{h}: {text}");
            }
            let text = screen(&a, 80, 20);
            assert!(
                text.contains("▸ 1 of 3") && text.contains("2  The blue kettle"),
                "{text}"
            );
        }

        #[test]
        fn a_topic_names_the_decision_and_what_it_needs_goes_under_it() {
            let mut a = home(vec![
                taste(1, "one", "The red kettle"),
                several(2, "two"),
                ask(3, "three", "Which name?"),
            ]);
            let text = screen(&a, 120, 40);
            for t in [
                "    Kettle photo                  guess \"The red kettle\"",
                "    Kettle page                   3 questions · 2 guesses",
                "    Which name?                   no suggestion",
            ] {
                assert!(text.contains(t), "{t}: {text}");
            }
            // On one line where the screen is short.
            let short = screen(&a, 120, 28);
            assert!(
                short.contains("Kettle photo: guess \"The red kettle\" · Kettle page · 1 more"),
                "{short}"
            );
            press(&mut a, KeyCode::Enter);
            let lines = lines_of(&a, 120, 40);
            let at = row_with(&lines, "Kettle page");
            assert!(lines[at + 1].contains("Photo · Size · Caption"));
            assert!(lines[at + 1].contains("3 questions · 2 guesses"));
        }

        #[test]
        fn an_answer_nobody_can_tell_of_is_asked_about_once() {
            use super::super::super::{settled, Msg};
            let mut a = three();
            give(&mut a, "West");
            held_out(&mut a);
            let now = Instant::now();
            let why = "not confirmed: no answer from the fleet server";
            a.assistant_restore(1, "West".into(), why.into(), true, now);
            let asks = |a: &mut App| {
                let out = a.assistant_tick(Instant::now());
                out.iter()
                    .filter(|x| matches!(x, Action::AssistantSettle { id: 1, .. }))
                    .count()
            };
            assert_eq!(asks(&mut a), 1);
            let gone = |a: &mut App| {
                let rest = vec![ready(2, "two", "Which size?", "Small")];
                load(a, overview(rest, vec![], vec![]), vec![]);
            };
            // The server could not be asked: again at the next refresh.
            let msg = settled(1, None, "West");
            assert!(matches!(msg, Msg::AssistantSettled { arrived: None, .. }));
            gone(&mut a);
            assert_eq!(asks(&mut a), 1);
            // It has an answer and no text of it: that is all there is to know.
            let item = json!({"resolution": "answered"});
            let Msg::AssistantCantSay { id } = settled(1, Some(&item), "West") else {
                panic!("it can't say");
            };
            a.assistant_cant_say(id);
            gone(&mut a);
            gone(&mut a);
            assert_eq!(asks(&mut a), 0);
            assert_eq!(a.assistant_unsent().len(), 1, "still not confirmed");
        }

        /// How one decision reads: every thing it says in its own place, and once.
        mod blocks {
            use super::*;

            /// The kettle photo, with facts.
            fn told(id: i64, name: &str) -> Value {
                let mut v = taste(id, name, "The red kettle");
                v["brief"]["facts"] = json!([
                    {"state": "open", "text": "The shop page has no picture yet"},
                    {"state": "done", "text": "Both photos cropped"},
                    {"state": "done", "text": "Alt text written"},
                    {"state": "blocked", "text": "The print run, until a photo is picked"}
                ]);
                v
            }

            /// A brief from before topics and facts, with `answers`.
            fn older(answers: &[&str]) -> Value {
                let mut v = taste(1, "one", answers[0]);
                v["suggested_answers"] = json!(answers);
                v["brief"]["topic"] = Value::Null;
                v
            }

            fn trimmed(lines: &[String]) -> Vec<&str> {
                lines.iter().map(|l| l.trim_end()).collect()
            }

            #[test]
            fn the_suggestion_is_printed_once() {
                for (basis, says) in [("guess", "My guess"), ("habit", "I'd say ")] {
                    let mut v = told(1, "one");
                    v["brief"]["recommend_basis"] = json!(basis);
                    if basis == "habit" {
                        v["brief"]["recommend_action"] = json!("reply");
                    }
                    let a = paged(home(vec![v]));
                    let lines = lines_of(&a, 120, 40);
                    // On the page once; the input line below it is what tab would write.
                    let printed: Vec<&String> = lines
                        .iter()
                        .filter(|l| l.contains("The red kettle") && !l.starts_with("❯ "))
                        .collect();
                    assert_eq!(printed.len(), 1, "{basis}: {lines:#?}");
                    let head = format!("    {says}   1  The red kettle ");
                    assert!(printed[0].starts_with(&head), "{}", printed[0]);
                    assert!(printed[0].ends_with("tab agree"), "{}", printed[0]);
                    assert_eq!(bold_at(&a, "The red kettle "), basis == "habit");
                }
            }

            #[test]
            fn a_fact_has_its_own_line_and_its_state_once() {
                let mut a = paged(home(vec![told(1, "one")]));
                let rows = |lines: &[String], indent: &str| {
                    let at = row_with(lines, "The print run");
                    assert_eq!(
                        trimmed(&lines[at..at + 5]),
                        [
                            format!("{indent}Blocked    The print run, until a photo is picked"),
                            format!("{indent}Now        The shop page has no picture yet"),
                            format!("{indent}Done       Both photos cropped"),
                            format!("{indent}           Alt text written"),
                            String::new(),
                        ],
                        "{lines:#?}"
                    );
                    let text = lines.join("\n");
                    // Neither the older label nor the older paragraph.
                    assert!(!text.contains("Going on") && !text.contains("Both photos are in"));
                };
                rows(&lines_of(&a, 120, 40), "    ");
                // The card is the same renderer, a little further left.
                press(&mut a, KeyCode::Right);
                assert!(a.assistant.card_open());
                let card = lines_of(&a, 120, 40);
                let at = row_with(&card, "The shop page has no picture yet");
                assert_eq!(
                    card[at].trim_end(),
                    " Now         The shop page has no picture yet"
                );
                assert_eq!(card[at + 2].trim_end(), "             Alt text written");
                assert!(card[at + 3].is_empty());
            }

            #[test]
            fn a_card_says_what_the_page_says() {
                let old = older(&["The red kettle", "The blue kettle"]);
                for v in [told(1, "one"), several(1, "one"), old] {
                    let mut a = paged(home(vec![v]));
                    a.page = 34;
                    // The words of the block, without where they stand.
                    let words = |lines: Vec<String>, from: usize| -> Vec<String> {
                        let end = lines
                            .iter()
                            .position(|l| l.contains(" Why "))
                            .expect("a why line");
                        lines[from..=end]
                            .iter()
                            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
                            .collect()
                    };
                    let page = lines_of(&a, 120, 40);
                    let at = page.iter().position(|l| l.starts_with("❯ ")).unwrap();
                    let page = words(page, at + 1);
                    press(&mut a, KeyCode::Right);
                    let card = lines_of(&a, 120, 40);
                    let at = row_with(&card, "────") + 1;
                    assert_eq!(page, words(card, at + 1));
                }
            }

            #[test]
            fn an_older_summary_is_one_sentence_to_a_line() {
                let mut v = older(&["Yes", "No"]);
                v["brief"]["summary"] = json!(
                    "The lids fit most kettles, e.g. the red one. Two are late (#12. and the \
                     blue one). The shop opens on Monday."
                );
                let a = paged(home(vec![v.clone()]));
                let lines = lines_of(&a, 120, 40);
                let at = row_with(&lines, "Going on");
                assert_eq!(
                    trimmed(&lines[at..at + 4]),
                    [
                        "    Going on   The lids fit most kettles, e.g. the red one",
                        "               Two are late (#12. and the blue one)",
                        "               The shop opens on Monday",
                        "",
                    ]
                );
                // Three lines at most, and the last says that there is more.
                v["brief"]["summary"] = json!("One is in. Two is in. Three is in. Four is in.");
                let a = paged(home(vec![v]));
                let lines = lines_of(&a, 120, 40);
                let at = row_with(&lines, "Going on");
                assert!(
                    lines[at + 2].trim_end().ends_with("Three is in…"),
                    "{lines:#?}"
                );
                assert!(lines[at + 3].is_empty());
            }

            #[test]
            fn an_older_title_is_its_first_clause() {
                for (needs, title) in [
                    (
                        "Approve the lids order, and say whether the blue kettle keeps its box.",
                        "Approve the lids order",
                    ),
                    (
                        "Wait for the potter, or answer yourself: which glaze goes on the tall one?",
                        "Wait for the potter",
                    ),
                    // Too short a clause to name anything by.
                    (
                        "Yes, no: say which of the two kettles on the shelf goes to the window",
                        "Yes, no: say which of the two kettles…",
                    ),
                    (
                        "Choose which of the kettles standing on the second shelf goes to the window",
                        "Choose which of the kettles standing on…",
                    ),
                ] {
                    let mut v = older(&["Yes", "No"]);
                    v["brief"]["needs"] = json!(needs);
                    let a = paged(home(vec![v]));
                    let lines = lines_of(&a, 120, 40);
                    let at = lines.iter().position(|l| l.starts_with("❯ ")).unwrap();
                    let row = lines[at].trim_start_matches("❯ ");
                    assert!(row.starts_with(&format!("{title}  ")), "{row}");
                    assert_eq!(lines[at + 1].trim(), needs, "all of it below");
                }
            }

            #[test]
            fn a_shared_opening_is_grey_after_the_first_answer() {
                let answers = [
                    "Order the lids. Keep the box.",
                    "Order the lids. Drop the box.",
                    "Order the lids. Ask me again on Monday.",
                ];
                let a = paged(home(vec![older(&answers)]));
                let buf = rendered(&a, 120, 40);
                let colours = |answer: &str| {
                    let (x, y) = find(&buf, answer);
                    let own = "Order the lids. ".len() as u16;
                    (buf[(x, y)].fg, buf[(x + own, y)].fg)
                };
                assert_eq!(colours(answers[0]), (Color::Reset, Color::Reset));
                assert_eq!(colours(answers[1]), (GREY, Color::Reset));
                assert_eq!(colours(answers[2]), (GREY, Color::Reset));
                // Not for one word, nor where one answer is the opening itself.
                for answers in [
                    ["Yes, the red one", "Yes, the blue one"],
                    ["Order the lids", "Order the lids, and drop the box"],
                ] {
                    let a = paged(home(vec![older(&answers)]));
                    let buf = rendered(&a, 120, 40);
                    let (x, y) = find(&buf, answers[1]);
                    assert_eq!(buf[(x, y)].fg, Color::Reset, "{answers:?}");
                }
            }

            #[test]
            fn why_is_one_line_of_its_own() {
                let mut v = told(1, "one");
                v["brief"]["recommend_why"] = json!("it is the brighter one.");
                for v in [v, several(1, "one")] {
                    let mut a = paged(home(vec![v]));
                    a.page = 34;
                    for _ in 0..2 {
                        let text = screen(&a, 120, 40);
                        let why: Vec<&str> = text.lines().filter(|l| l.contains(" Why ")).collect();
                        assert_eq!(why.len(), 1, "{text}");
                        assert!(why[0].trim_start().starts_with("Why    "), "{text}");
                        assert!(why[0].contains(" It "), "{text}");
                        for never in ["No rule or past", "Always yours", "I'll ask", "Why:"] {
                            assert!(!text.contains(never), "{never}: {text}");
                        }
                        press(&mut a, KeyCode::Right);
                    }
                }
            }

            #[test]
            fn several_questions_list_no_question_twice() {
                let mut a = paged(home(vec![several(1, "one")]));
                let mut v = several(1, "one");
                v["brief"]["needs"] = json!("Say which kettle leads, how large, and its caption.");
                let b = paged(home(vec![v]));
                assert_eq!(
                    screen(&a, 120, 40),
                    screen(&b, 120, 40),
                    "its needs is not shown"
                );
                for _ in 0..2 {
                    let text = screen(&a, 120, 40);
                    for q in [
                        "Which kettle leads",
                        "How large is it",
                        "Does it have a caption",
                    ] {
                        assert_eq!(text.matches(q).count(), 1, "{q}: {text}");
                    }
                    assert!(!text.contains("of the 3 questions"), "{text}");
                    assert_eq!(text.matches("Photo · Size · Caption").count(), 1, "{text}");
                    press(&mut a, KeyCode::Right);
                }
            }

            /// Five decisions, as a busy project has them.
            fn five() -> Vec<Value> {
                let mut v: Vec<Value> = vec![told(1, "one"), told(2, "two"), several(3, "three")];
                v.push(ready(4, "four", "Which region?", "West"));
                v.push(told(5, "five"));
                for (n, topic) in [(0, "Kettle photo"), (1, "Lid colour"), (4, "Box size")] {
                    v[n]["brief"]["topic"] = json!(topic);
                }
                v[1]["suggested_answers"] =
                    json!(["The red kettle", "The blue kettle", "Let me see them first"]);
                v
            }

            fn all_five_fit(w: u16, h: u16) {
                let mut a = paged(home(five()));
                for _ in 0..5 {
                    let lines = lines_of(&a, w, h);
                    let text = lines.join("\n");
                    for t in [
                        "Kettle photo",
                        "Lid colour",
                        "Kettle page",
                        "Which region",
                        "Box size",
                    ] {
                        assert!(text.contains(t), "{t}: {text}");
                    }
                    let id = a.assistant.card_id();
                    // What it needs and every answer stay, whatever else gave way.
                    let answers: &[&str] = match id {
                        Some(3) => &["1  The red kettle", "2  The blue kettle"],
                        Some(4) => &["1  West"],
                        _ => &["1  The red kettle", "2  The blue kettle"],
                    };
                    for t in answers {
                        assert!(text.contains(t), "{id:?} {t}: {text}");
                    }
                    assert!(!text.contains("↓ "), "nothing below the screen: {text}");
                    press(&mut a, KeyCode::Down);
                }
            }

            #[test]
            fn five_decisions_fit_120x40_with_each_open() {
                all_five_fit(120, 40);
                // With all that the open one has to say.
                let mut a = paged(home(five()));
                press(&mut a, KeyCode::Down);
                let text = screen(&a, 120, 40);
                assert!(
                    text.contains("Alt text written") && text.contains("    Why "),
                    "{text}"
                );
            }

            #[test]
            fn five_decisions_fit_80x24_with_each_open() {
                all_five_fit(80, 24);
            }

            #[test]
            fn what_gives_way_goes_in_order() {
                let mut a = paged(home(five()));
                press(&mut a, KeyCode::Down);
                // From tall to short, what there is no more room for.
                let mut gone: Vec<&str> = Vec::new();
                for h in (18..=44).rev() {
                    let lines = lines_of(&a, 120, h);
                    let text = lines.join("\n");
                    let row = |t: &str| lines.iter().position(|l| l.contains(t));
                    let (Some(title), Some(next)) = (row("❯ Kettle photo"), row("  Lid colour"))
                    else {
                        continue;
                    };
                    let second = row("  Kettle page").unwrap_or(next);
                    let checks = [
                        ("room between", !lines[second - 1].is_empty()),
                        ("room around", !lines[next - 1].is_empty()),
                        (
                            "room inside",
                            row("My guess").is_some_and(|at| !lines[at - 1].is_empty()),
                        ),
                        ("facts after two", !text.contains("Both photos cropped")),
                        ("why", !text.contains("    Why ")),
                        ("facts", !text.contains("The print run")),
                    ];
                    for (what, is_gone) in checks {
                        if is_gone && !gone.contains(&what) {
                            gone.push(what);
                        }
                    }
                    // Two facts left say how many are not there.
                    let two = "The shop page has no picture yet";
                    if text.contains(two) && !text.contains("Alt text written") {
                        assert!(text.contains(&format!("{two}  +2 more")), "{text}");
                    }
                    assert!(
                        lines[title + 1].contains("Pick the photo that leads."),
                        "{text}"
                    );
                    assert!(text.contains("2  The blue kettle"), "{text}");
                }
                let order = [
                    "room between",
                    "room around",
                    "room inside",
                    "facts after two",
                    "why",
                    "facts",
                ];
                assert_eq!(gone, order);
            }

            #[test]
            fn a_built_reply_has_one_answer_to_a_line() {
                let mut a = paged(home(vec![several(1, "one")]));
                later(&mut a, KeyCode::Tab);
                later(&mut a, KeyCode::Tab);
                later(&mut a, KeyCode::Char('2'));
                assert_eq!(
                    a.assistant.reply_text(),
                    "Photo: the red kettle.\nSize: all of it.\nCaption: no."
                );
                let at_size = |a: &App, w: u16, h: u16| {
                    let lines = lines_of(a, w, h);
                    let at = lines
                        .iter()
                        .rposition(|l| l.contains("Photo: the red kettle."))
                        .unwrap();
                    assert_eq!(
                        lines[at..at + 3]
                            .iter()
                            .map(|l| l.trim())
                            .collect::<Vec<_>>(),
                        [
                            "✓ 1 of 3   Photo: the red kettle.  ← my guess",
                            "✓ 2 of 3   Size: all of it.  ← my guess",
                            "✓ 3 of 3   Caption: no.",
                        ]
                    );
                };
                let shows = |a: &App| {
                    for (w, h) in [(120, 40), (120, 26), (80, 24)] {
                        at_size(a, w, h);
                    }
                };
                shows(&a);
            }

            /// The decisions under the open one make the room for its answers, before its facts do.
            #[test]
            fn answers_push_out_the_other_decisions_first() {
                let mut v = several(1, "one");
                v["brief"]["facts"] = told(1, "one")["brief"]["facts"].clone();
                let rest = [
                    ask(2, "two", "B?"),
                    ask(3, "three", "C?"),
                    ask(4, "four", "D?"),
                ];
                let mut all = vec![v];
                all.extend(rest);
                let mut a = paged(home(all));
                for _ in 0..2 {
                    later(&mut a, KeyCode::Tab);
                }
                later(&mut a, KeyCode::Char('2'));
                {
                    let text = screen(&a, 80, 20);
                    assert!(text.contains("The print run, until"), "{text}");
                    assert!(text.contains("Alt text written"), "{text}");
                    assert!(text.contains("2 below"), "{text}");
                    assert!(text.contains("  Caption: no."), "{text}");
                }
                // While "Send anyway?" is asked, all of what goes out shows with it, whatever else
                // has to go.
                later(&mut a, KeyCode::Enter);
                held_out(&mut a);
                let text = "Photo: the red kettle.\nSize: all of it.\nCaption: no.";
                a.assistant_conflict(1, text.into(), "it moved on".into(), Instant::now());
                press(&mut a, KeyCode::Up);
                later(&mut a, KeyCode::Enter);
                let text = screen(&a, 80, 16);
                assert!(
                    text.contains("Photo: the red kettle.") && text.contains("Caption: no."),
                    "{text}"
                );
                assert!(text.contains("n cancel"), "{text}");
            }

            #[test]
            fn a_bare_yes_is_barred_by_an_act_in_any_fact() {
                // As a server that screens less would hand it out.
                let with = |fact: &str| {
                    let mut v = taste(1, "one", "Yes");
                    v["question"] = json!("Shall I go on?");
                    v["suggested_answers"] = json!(["Yes", "No"]);
                    v["brief"]["needs"] = json!("Say yes or no.");
                    v["brief"]["topic"] = json!("The kettle");
                    v["brief"]["facts"] = json!([
                        {"state": "done", "text": "Both photos cropped"},
                        {"state": "open", "text": "The shelf is half full"},
                        {"state": "open", "text": fact}
                    ]);
                    screen(&paged(home(vec![v])), 120, 40)
                };
                let text = with("The lid is on the bench");
                assert!(text.contains("My guess   1  Yes"), "{text}");
                let text = with("Yes deletes the orders table");
                assert!(!text.contains("My guess"), "{text}");
            }

            #[test]
            fn all_of_a_long_reply_can_be_read_before_it_goes() {
                let words = |n: usize| -> String {
                    let all: Vec<String> = (0..n).map(|n| format!("kettle{n}")).collect();
                    format!("{}.", all.join(" "))
                };
                // As much as a screen, and as long as a reply may be.
                for (n, w, h, scrolls) in [
                    (90, 80, 24, true),
                    (200, 80, 24, true),
                    (200, 80, 16, true),
                    (200, 120, 40, false),
                ] {
                    let long = words(n);
                    assert!(long.chars().count() <= crate::fleet::proto::ItemBrief::REPLY_MAX);
                    let mut v = told(1, "one");
                    v["brief"]["irreversible"] = json!(true);
                    v["brief"]["recommend_reply"] = json!(long);
                    v["suggested_answers"] = json!([long, "Neither"]);
                    let mut a = paged(home(vec![v]));
                    a.width = w;
                    // As the event loop sets it.
                    let area = ratatui::layout::Rect::new(0, 0, w, h);
                    let hit = crate::fleet::view::ui::hit(&a, area, Instant::now(), NOW);
                    a.page = hit.list_rows() - 1;
                    later(&mut a, KeyCode::Tab);
                    // Its start and what it does are in sight; the rest is below.
                    let read = |a: &App| lines_of(a, w, h).join("\n");
                    let first = read(&a);
                    assert!(first.contains("kettle0 "), "{first}");
                    assert!(first.contains("\"can't be undone\""), "{first}");
                    let end = format!("kettle{}.", n - 1);
                    assert_eq!(!first.contains(&end), scrolls, "{n} {w}x{h}: {first}");
                    assert_eq!(first.contains(" more line"), scrolls, "{first}");
                    let mut all = first;
                    loop {
                        let was = read(&a);
                        press(&mut a, KeyCode::PageDown);
                        let now = read(&a);
                        assert!(now.contains("\"can't be undone\""), "{now}");
                        if now == was {
                            break;
                        }
                        all.push_str(&now);
                    }
                    for k in 0..n {
                        assert!(all.contains(&format!("kettle{k}")), "{k} {w}x{h}");
                    }
                    later(&mut a, KeyCode::Enter);
                    let sent = held_out(&mut a);
                    assert!(
                        matches!(&sent[..], [Action::AssistantAnswer { text, .. }] if *text == long),
                        "{sent:?}"
                    );
                }
            }

            /// The same for what the why, the other answers and a question's own options say, whatever
            /// the server let through.
            #[test]
            fn a_bare_yes_is_barred_by_the_why_and_the_other_answers() {
                let act = "keep the orders table, delete nothing";
                let calm = "it is the brighter one";
                let whole = |why: &str, other: &str| {
                    let mut v = taste(1, "one", "Yes");
                    v["question"] = json!("Shall I go on?");
                    v["suggested_answers"] = json!(["Yes", other]);
                    v["brief"]["needs"] = json!("Say yes or no.");
                    v["brief"]["topic"] = json!("The kettle");
                    v["brief"]["recommend_why"] = json!(why);
                    screen(&paged(home(vec![v])), 120, 40).contains("My guess   1  Yes")
                };
                assert!(whole(calm, "No"));
                assert!(!whole(&format!("it won't {act}"), "No"), "the why");
                assert!(!whole(calm, &format!("No, {act}")), "the other answer");
                let part = |why: &str, other: &str, listed: &str| {
                    let mut v = several(1, "one");
                    v["suggested_answers"] = json!([listed]);
                    v["brief"]["recommend_why"] = json!(why);
                    v["brief"]["parts"][0]["pick"] = Value::Null;
                    v["brief"]["parts"][2]["pick"] = json!(0);
                    v["brief"]["parts"][2]["basis"] = json!("guess");
                    v["brief"]["parts"][2]["options"] = json!(["Yes", other]);
                    screen(&paged(home(vec![v])), 120, 40).contains("1  Yes  ← my guess")
                };
                assert!(part(calm, "No", "Both"));
                assert!(!part(calm, &format!("No, {act}"), "Both"), "its option");
                assert!(!part(&format!("it won't {act}"), "No", "Both"), "the why");
                assert!(!part(calm, "No", &format!("No, {act}")), "an answer");
            }

            #[test]
            fn labels_and_options_are_one_line_each() {
                let mut v = several(1, "one");
                v["brief"]["parts"][0]["label"] = json!("Pho\nto");
                v["brief"]["parts"][0]["options"] = json!(["The red\nkettle", "The\n\nblue one"]);
                let mut a = paged(home(vec![v]));
                let text = screen(&a, 120, 40);
                assert!(text.contains("1  The red kettle"), "{text}");
                assert!(text.contains("2  The blue one"), "{text}");
                assert!(text.contains("Pho to · Size · Caption"), "{text}");
                for c in ['2', '1', '1'] {
                    later(&mut a, KeyCode::Char(c));
                }
                assert_eq!(
                    a.assistant.reply_text(),
                    "Pho to: the blue one.\nSize: half the width.\nCaption: yes."
                );
            }

            #[test]
            fn a_page_that_scrolls_keeps_the_facts_of_the_open_one() {
                let all = (1..=30).map(|n| told(n, &format!("s{n}"))).collect();
                let a = paged(home(all));
                let text = screen(&a, 120, 40);
                assert!(text.contains("↓ "), "it scrolls: {text}");
                for t in [
                    "The print run",
                    "The shop page",
                    "Both photos",
                    "Alt text",
                    "    Why ",
                ] {
                    assert!(text.contains(t), "{t}: {text}");
                }
            }

            /// Sessions started with no project have a folder each: one name for all of them.
            #[test]
            fn sessions_in_folders_of_their_own_are_listed_as_no_project() {
                let folder =
                    |n: i64| format!("~/pooltime-sessions/2026-03-0{n}-sort-lids-1a2b3c4{n}");
                let own = |n: i64, topic: &str| {
                    let mut v = told(n, &format!("own-{n}"));
                    v["project"] = json!(folder(n));
                    v["brief"]["topic"] = json!(topic);
                    v
                };
                let mut idle = done_session("s-idle", vec![], None);
                idle.info.project = folder(3);
                let mut a = on_app();
                let mut snap = a.snap.clone();
                snap.sessions.push(idle);
                a.set_snapshot(snap);
                let rows = (1..=3)
                    .map(|n| {
                        project(
                            "default",
                            &folder(n),
                            "shadow",
                            "normal",
                            figures(json!({})),
                        )
                    })
                    .collect();
                let needs = vec![own(1, "Lid order"), own(2, "Shelf plan"), told(4, "shop")];
                load(&mut a, overview(needs, vec![], vec![]), rows);
                ctrl_n(&mut a);
                let lines = lines_of(&a, 120, 40);
                let text = lines.join("\n");
                assert!(!text.contains("pooltime-sessions"), "{text}");
                assert_eq!(text.matches("No project").count(), 1, "{text}");
                let at = row_with(&lines, "No project");
                assert!(lines[at].contains("2 decisions"), "{}", lines[at]);
                assert!(
                    text.contains(" Assistant · 3 decisions: 1 in 1 project, 2 with no project"),
                    "{text}"
                );
                assert!(lines[at].contains("per session"), "{}", lines[at]);
                // The longest word of its column pushes nothing out of line.
                let end = |l: &str| l.trim_end().chars().count();
                let head = &lines[row_with(&lines, "Needs you")];
                assert!(head.trim_end().ends_with("wait"), "{head}");
                assert_eq!(end(&lines[at]), end(head), "{text}");
                // Both on one page, each with its own session's level.
                while !lines_of(&a, 120, 40)[at].starts_with("❯ No project") {
                    press(&mut a, KeyCode::Down);
                }
                let foot = foot_of(&lines_of(&a, 120, 40)).clone();
                assert!(!foot.contains("l level"), "{foot}");
                ch(&mut a, 'l');
                assert!(
                    a.assistant_picker_detail().is_none(),
                    "there is none to set"
                );
                press(&mut a, KeyCode::Enter);
                let text = screen(&a, 120, 40);
                assert!(text.contains(" No project · 2 decisions"), "{text}");
                assert!(
                    text.contains("Lid order") && text.contains("Shelf plan"),
                    "{text}"
                );
                match pick(&mut a, 'L') {
                    Action::AssistantSetting { scope, .. } => {
                        assert!(matches!(scope, Scope::Session(_)), "{scope:?}")
                    }
                    other => panic!("{other:?}"),
                }
                // Its care too, from what the server says it is.
                let mut ov = a.assistant.overview.clone().unwrap();
                let id = ov.needs_you[0].session_id.clone();
                for (sid, care) in [(id.as_str(), "strict"), ("s-idle", "relaxed")] {
                    let set = json!({"level": "watch", "max_level": "autopilot", "care": care});
                    let set = serde_json::from_value(set).unwrap();
                    ov.sessions.insert(sid.to_owned(), set);
                }
                a.assistant.overview = Some(ov);
                let care = |a: &mut App, now: &str| {
                    ch(a, 'c');
                    let line = a.assistant_picker_detail().map(|l| l.to_string());
                    assert!(line.unwrap().ends_with(&format!("Now: {now}.")));
                    press(a, KeyCode::Right);
                    match press(a, KeyCode::Enter) {
                        Action::AssistantSetting {
                            scope: Scope::Session(id),
                            level: None,
                            care: Some(_),
                        } => id,
                        other => panic!("{other:?}"),
                    }
                };
                assert_eq!(care(&mut a, "strict"), id);
                // A session that asks nothing has both keys as well.
                for _ in 0..40 {
                    let lines = lines_of(&a, 120, 40);
                    if lines
                        .iter()
                        .any(|l| l.starts_with("❯") && l.contains("s-idle"))
                    {
                        break;
                    }
                    if lines.iter().any(|l| l.starts_with("❯") && l.ends_with('▸')) {
                        let foot = a.assistant_footer(120);
                        assert!(!foot.contains("l level"), "{foot}");
                        press(&mut a, KeyCode::Right);
                    }
                    press(&mut a, KeyCode::Down);
                }
                let foot = a.assistant_footer(120);
                assert!(
                    foot.contains("L level · c care"),
                    "{foot}\n{}",
                    screen(&a, 120, 40)
                );
                assert_eq!(care(&mut a, "relaxed"), "s-idle");
                match pick(&mut a, 'L') {
                    Action::AssistantSetting {
                        scope: Scope::Session(id),
                        level: Some(_),
                        ..
                    } => assert_eq!(id, "s-idle"),
                    other => panic!("{other:?}"),
                }
            }

            #[test]
            fn a_long_answer_is_whole_and_sent_as_shown() {
                let long = format!(
                    "The red kettle{}. Then the blue one.",
                    ", with the lid on and the spout to the left".repeat(14)
                );
                assert!(long.chars().count() > 500);
                let mut v = ready(1, "one", "Which kettle?", &long);
                v["suggested_answers"] = json!([long, "Neither"]);
                let mut a = paged(home(vec![v]));
                let shown = lines_of(&a, 120, 40);
                let at = row_with(&shown, "1  The red kettle");
                let end = row_with(&shown, "2  Neither");
                let words = |t: &str| t.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
                let text = shown[at..end].join(" ").replace("tab agree", "");
                let text = text.split_once("1  ").unwrap().1.to_owned();
                assert_eq!(words(&text), words(&long));
                later(&mut a, KeyCode::Char('1'));
                assert_eq!(a.assistant.reply_text(), long);
            }

            #[test]
            fn the_first_screen_has_a_decision_to_a_line() {
                let a = home(five());
                let lines = lines_of(&a, 120, 40);
                let at = row_with(&lines, "❯ acme/shop-app");
                assert_eq!(
                    trimmed(&lines[at + 1..at + 6]),
                    [
                        "    Which region?                 I'd say \"West\"",
                        "    Kettle photo                  guess \"The red kettle\"",
                        "    Lid colour                    guess \"The red kettle\"",
                        "    2 more",
                        "",
                    ],
                    "{lines:#?}"
                );
            }

            #[test]
            fn facts_beside_a_summary_that_repeats_them_show_once() {
                // As a new agent sends it for older servers and views.
                let mut v = told(1, "one");
                v["brief"]["summary"] = json!(
                    "The shop page has no picture yet. Both photos cropped. Alt text written."
                );
                let text = screen(&paged(home(vec![v])), 120, 40);
                assert_eq!(text.matches("Both photos cropped").count(), 1, "{text}");
                assert!(!text.contains("Going on"), "{text}");
            }

            /// The row of the page's open decision.
            fn open_row(lines: &[String]) -> usize {
                lines.iter().position(|l| l.starts_with("❯ ")).unwrap()
            }

            #[test]
            fn what_it_needs_is_dropped_only_where_the_whole_title_says_it() {
                let needs = "Choose the lid that fits the tall red one";
                let mut v = older(&["Yes", "No"]);
                v["name"] = json!("a session with quite a long name of its own");
                v["brief"]["needs"] = json!(format!("{needs}."));
                let a = paged(home(vec![v.clone()]));
                // All of it is the title: said once.
                let lines = lines_of(&a, 120, 40);
                assert!(lines[open_row(&lines)].contains(needs), "{lines:#?}");
                assert_eq!(lines.join("\n").matches(needs).count(), 1);
                for (w, topic) in [
                    (100, "Choose which of the lids fits the tall red one there"),
                    (80, "Choose which of the lids fits the tall red one there"),
                    (60, needs),
                ] {
                    v["brief"]["topic"] = if topic == needs {
                        Value::Null
                    } else {
                        json!(topic)
                    };
                    v["brief"]["needs"] = json!(format!("{topic}."));
                    let mut a = paged(home(vec![v.clone()]));
                    for _ in 0..2 {
                        let lines = lines_of(&a, w, 40);
                        let text = lines.join("\n");
                        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        assert!(words.contains(topic), "whole somewhere at {w}: {text}");
                        press(&mut a, KeyCode::Right);
                        a.page = 34;
                    }
                }
            }

            /// `told` with the blocked one last, and an open one after a done one.
            fn many_facts() -> Value {
                let mut v = told(1, "one");
                v["brief"]["facts"] = json!([
                    {"state": "done", "text": "Both photos cropped"},
                    {"state": "open", "text": "The shop page has no picture yet"},
                    {"state": "done", "text": "Alt text written"},
                    {"state": "blocked", "text": "The print run, until a photo is picked"}
                ]);
                v
            }

            #[test]
            fn blocked_comes_first_and_goes_last() {
                let a = paged(home(vec![many_facts()]));
                let lines = lines_of(&a, 120, 40);
                let at = row_with(&lines, "The print run");
                assert_eq!(
                    trimmed(&lines[at..at + 4]),
                    [
                        "    Blocked    The print run, until a photo is picked",
                        "    Now        The shop page has no picture yet",
                        "    Done       Both photos cropped",
                        "               Alt text written",
                    ]
                );
                // Whatever is left out is counted, down to none at all.
                let mut seen = Vec::new();
                for h in 10..40 {
                    let text = screen(&a, 120, h);
                    if !text.contains("Pick the photo that leads.") {
                        continue;
                    }
                    let shown = ["The print", "The shop", "Both ph", "Alt text"]
                        .iter()
                        .filter(|t| text.contains(**t))
                        .count();
                    let what = if shown == 0 { "facts" } else { "more" };
                    let count = format!("+{} {what}", 4 - shown);
                    assert_eq!(text.contains(&count), shown < 4, "{h}: {text}");
                    if shown == 0 {
                        assert!(text.contains("+4 facts, 1 blocked"), "{text}");
                    }
                    assert!(shown == 0 || text.contains("The print run"), "{text}");
                    seen.push(shown);
                }
                seen.dedup();
                assert!(
                    seen.contains(&0) && seen.contains(&2) && seen.contains(&4),
                    "{seen:?}"
                );
            }

            /// Every line of the open card on a terminal of `w` by `h`, scrolled from its top.
            fn scrolled(a: &mut App, w: u16, h: u16) -> Vec<String> {
                let area = ratatui::layout::Rect::new(0, 0, w, h);
                let rows = crate::fleet::view::ui::hit(a, area, Instant::now(), NOW).list_rows();
                a.page = rows.saturating_sub(1).max(1);
                a.width = w;
                let mut out = lines_of(a, w, h);
                for _ in 0..200 {
                    let was = a.assistant.card_scroll();
                    press(a, KeyCode::Down);
                    out.extend(lines_of(a, w, h));
                    if a.assistant.card_scroll() == was {
                        break;
                    }
                }
                out
            }

            #[test]
            fn a_card_scrolls_to_every_fact_and_the_why() {
                for (w, h) in [(120, 40), (80, 24), (80, 18), (60, 16)] {
                    let mut v = many_facts();
                    v["suggested_answers"] = json!([
                        "The red kettle",
                        "The blue kettle",
                        "Both",
                        "Neither of them"
                    ]);
                    let mut a = paged(home(vec![v]));
                    press(&mut a, KeyCode::Right);
                    let all = scrolled(&mut a, w, h).join("\n");
                    for t in [
                        "The print run, until a photo is picked",
                        "The shop page has no picture yet",
                        "Both photos cropped",
                        "Alt text written",
                        "It is the brighter one",
                    ] {
                        assert!(all.contains(t), "{t} at {w}x{h}: {all}");
                    }
                }
            }

            #[test]
            fn a_card_gives_up_facts_before_it_hides_an_answer() {
                let answers = [
                    "Wrap the red kettle for the window and keep its box for the spring sale",
                    "Hang the blue kettle there, with the lid on and the spout to the left",
                    "Put neither of them there and ask the potter for a taller one instead",
                ];
                let mut v = many_facts();
                v["suggested_answers"] = json!(answers);
                v["brief"]["recommend_reply"] = json!(answers[0]);
                let mut a = paged(home(vec![v]));
                press(&mut a, KeyCode::Right);
                a.width = 80;
                a.page = 5;
                let text = screen(&a, 80, 21);
                let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let words = words.replace("tab agree ", "");
                for t in answers {
                    assert!(words.contains(t), "{t}: {text}");
                }
                assert!(text.contains("The print run"), "{text}");
                assert!(text.contains("+2 more"), "{text}");
                // Where it scrolls all the same, no answer is broken off.
                for h in 10..24 {
                    let text = screen(&a, 80, h);
                    let card = text.lines().filter(|l| !l.starts_with("❯ "));
                    let words = card.flat_map(str::split_whitespace).collect::<Vec<_>>();
                    let words = words.join(" ").replace("tab agree ", "");
                    for t in answers {
                        let begun = words.contains(&t[..20]);
                        assert_eq!(begun, words.contains(t), "{t} at {h}: {text}");
                    }
                }
            }

            #[test]
            fn the_cards_footer_fits_and_keeps_the_way_back() {
                let mut a = paged(home(vec![told(1, "one")]));
                press(&mut a, KeyCode::Right);
                a.page = 34;
                for w in [80, 90, 99, 100, 110, 119, 120, 160] {
                    let last = foot_of(&lines_of(&a, w, 40)).clone();
                    assert!(!last.contains('…'), "{w}: {last}");
                    assert!(
                        last.contains("1-2 pick · space write") && !last.contains("tab"),
                        "{last}"
                    );
                    assert!(
                        last.contains("→ open") && last.contains("← back · ?"),
                        "{last}"
                    );
                    let buf = rendered(&a, w, 40);
                    let (x, y) = find_below(&buf, "← back", 39);
                    assert_eq!(buf[(x, y)].fg, super::super::super::super::ui::LAVENDER);
                    assert_eq!(buf[(x + 2, y)].fg, GREY);
                }
                assert_eq!(
                    foot_of(&lines_of(&a, 80, 24)).trim(),
                    "1-2 pick · space write · → open · t take over · x off the list · ← back · ?"
                );
            }

            #[test]
            fn an_older_brief_waits_on_one_line() {
                let mut old = older(&["Yes", "No"]);
                old["id"] = json!(2);
                old["brief"]["needs"] =
                    json!("Approve the lids order, and say whether the blue one keeps its box.");
                let a = paged(home(vec![told(1, "one"), old]));
                let lines = lines_of(&a, 120, 40);
                let at = row_with(&lines, "whether the blue one keeps its box.  ");
                assert!(lines[at].contains("2 options · one · 12m"), "{}", lines[at]);
                assert!(lines[at].starts_with("  Approve the lids order, and"));
            }

            #[test]
            fn no_guess_is_one_short_line_on_the_page() {
                let mut v = older(&["Yes", "No"]);
                v["brief"]["recommend_action"] = json!("none");
                v["brief"]["recommend_why"] = json!(
                    "it is a choice about how the shop looks and only you have seen every one of \
                     the four photos next to each other. No rule or past answer settles it."
                );
                let mut a = paged(home(vec![v]));
                for w in [80, 120] {
                    let lines = lines_of(&a, w, 40);
                    let at = row_with(&lines, "    No pick  ");
                    assert!(lines[at].contains("It is a choice about"), "{}", lines[at]);
                    assert!(lines[at].trim_end().ends_with('…'), "{}", lines[at]);
                    assert!(lines[at + 1].contains("1  Yes"), "{lines:#?}");
                }
                press(&mut a, KeyCode::Right);
                a.page = 34;
                for w in [80, 120] {
                    let text = screen(&a, w, 40);
                    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    assert!(words.contains("next to each other"), "all of it: {text}");
                    assert!(!text.contains("No rule or past"), "{text}");
                    assert!(!text.contains("No suggestion"), "{text}");
                }
            }

            #[test]
            fn leaving_it_asks_nothing_and_is_no_answer() {
                let mut v = told(1, "one");
                v["always_ask"] = json!(false);
                v["reason"] = json!("a choice for the shop");
                v["brief"]["topic"] = json!("Glaze order");
                v["brief"]["needs"] = json!("Decide whether to wait for the potter or answer it.");
                v["brief"]["recommend_action"] = json!("wait");
                v["brief"]["recommend_reply"] = Value::Null;
                v["suggested_answers"] =
                    json!(["Wait for the potter", "Glaze order.", "The red one", "Both"]);
                let mut a = paged(home(vec![v]));
                for _ in 0..2 {
                    let buf = rendered(&a, 120, 40);
                    let (x, y) = find(&buf, "Decide whether to wait");
                    assert_eq!(buf[(x, y)].fg, GREY);
                    let text = screen(&a, 120, 40);
                    assert!(!text.contains("Wait for the potter"), "{text}");
                    assert!(!text.contains("Glaze order."), "{text}");
                    assert!(text.contains("1  The red one"), "{text}");
                    assert!(text.contains("2  Both"), "{text}");
                    assert!(text.contains("1-2 pick"), "{text}");
                    press(&mut a, KeyCode::Right);
                    a.page = 34;
                }
                // Each number is the answer it stands before.
                later(&mut a, KeyCode::Char('1'));
                assert_eq!(a.assistant.reply_text(), "The red one");
            }

            /// Under the answers of the question it is about, which it need not name then.
            #[test]
            fn a_why_goes_under_its_own_question() {
                for (why, at) in [
                    (
                        "Photo: it is the brighter one.",
                        vec![(0, "It is the brighter one.")],
                    ),
                    (
                        "Photo: it is no. 1. Size: it fills the page.",
                        vec![(0, "It is no. 1."), (1, "It fills the page.")],
                    ),
                    (
                        "They follow the other pages.",
                        vec![(1, "They follow the other pages.")],
                    ),
                ] {
                    let mut v = several(1, "one");
                    v["brief"]["recommend_why"] = json!(why);
                    let mut a = paged(home(vec![v]));
                    for card in [false, true] {
                        if card {
                            press(&mut a, KeyCode::Right);
                        }
                        let lines = lines_of(&a, 120, 40);
                        let whys: Vec<usize> = (0..lines.len())
                            .filter(|n| lines[*n].trim_start().starts_with("Why  "))
                            .collect();
                        assert_eq!(whys.len(), at.len(), "{lines:#?}");
                        for (n, (part, says)) in whys.iter().zip(&at) {
                            assert!(lines[*n].trim_end().ends_with(says), "{}", lines[*n]);
                            // Two rows for each question, one for each why before it.
                            let first = row_with(&lines, "1 of 3");
                            let before = whys.iter().filter(|w| *w < n).count();
                            assert_eq!(*n, first + 2 * part + 2 + before, "{lines:#?}");
                        }
                    }
                }
            }

            /// One that needs nothing is no decision to make: it is counted apart, and never in amber.
            /// One with an answer to some of its questions has one ready.
            #[test]
            fn what_is_left_alone_is_not_counted_as_a_decision() {
                let leave = |id: i64| {
                    let mut v = told(id, &format!("leave-{id}"));
                    v["always_ask"] = json!(false);
                    v["reason"] = json!("a choice for the shop");
                    v["brief"]["recommend_action"] = json!("wait");
                    v["brief"]["recommend_reply"] = Value::Null;
                    v
                };
                let mut part = several(2, "two");
                part["brief"]["parts"][0]["basis"] = json!("rule");
                part["brief"]["parts"][1]["pick"] = Value::Null;
                for (w, h, ready) in [(120, 40, "1 answer ready"), (80, 24, "1 ready")] {
                    let mut a = on_app();
                    load(
                        &mut a,
                        overview(vec![leave(1), part.clone()], vec![], vec![]),
                        vec![],
                    );
                    ctrl_n(&mut a);
                    let text = screen(&a, w, h);
                    assert!(
                        text.contains(" Assistant · 1 decision in 1 project"),
                        "{text}"
                    );
                    let row = format!("1 decision · {ready} · 1 to leave");
                    assert!(text.contains(&row), "{text}");
                    if h == 40 {
                        // Only some of it is ready.
                        assert!(text.contains("3 questions · 1 ready"), "{text}");
                    }
                    press(&mut a, KeyCode::Enter);
                    let text = screen(&a, w, h);
                    assert!(text.contains(&format!(" · {row}")), "{text}");
                    // The project's name stays whole: what is on the right gives way.
                    let why = "can't reach the fleet server";
                    a.assistant_restore(2, "West".into(), why.into(), false, Instant::now());
                    for w in w - 10..=w {
                        let text = screen(&a, w, h);
                        let head = text.lines().find(|l| l.contains("1 not sent")).unwrap();
                        assert!(head.contains(&format!("acme/shop-app · {row}")), "{head}");
                    }
                    assert!(screen(&a, w, h).contains("oldest"));
                    let mut a = on_app();
                    load(&mut a, overview(vec![leave(1)], vec![], vec![]), vec![]);
                    ctrl_n(&mut a);
                    let text = screen(&a, w, h);
                    assert!(text.contains(" Assistant · nothing needs you"), "{text}");
                    // Nor in the session list.
                    press(&mut a, KeyCode::Esc);
                    let list = screen(&a, w, h);
                    assert!(!list.contains("needs you"), "{list}");
                    ctrl_n(&mut a);
                    assert!(!text.contains("decision"), "{text}");
                    assert!(text.contains("1 to leave"), "{text}");
                    press(&mut a, KeyCode::Enter);
                    let text = screen(&a, w, h);
                    assert!(text.contains(" · nothing needs you · 1 to leave"), "{text}");
                }
            }

            /// A title is cut only where the row has no more room: how many options there are goes
            /// for it first, then the session's name. What is right of it keeps its column.
            #[test]
            fn a_closed_title_has_the_room_there_is() {
                let long =
                    "Pick how the large kettle reaches the shop window, by hand or by the old cart";
                let old = |id: i64, needs: &str| {
                    let mut v = ask(id, &format!("kettles-{id}"), "Which way?");
                    v["suggested_answers"] = json!(["By hand", "By cart", "Neither"]);
                    v["brief"] = json!({"needs": needs, "recommend_action": "none"});
                    v
                };
                let short = "Pick the lid";
                let mut a = on_app();
                let needs = || vec![old(1, "Pick a cup"), old(2, long), old(3, short)];
                load(&mut a, overview(needs(), vec![], vec![]), vec![]);
                ctrl_n(&mut a);
                let col = |l: &str| l.find("no suggestion").map(|at| l[..at].chars().count());
                let lines = lines_of(&a, 120, 40);
                let (one, two) = (
                    &lines[row_with(&lines, long)],
                    &lines[row_with(&lines, short)],
                );
                assert_eq!(col(one), col(two), "{lines:#?}");
                let mut a = paged(home(needs()));
                let row = |a: &App, w: u16, t: &str| {
                    let lines = lines_of(a, w, 40);
                    lines[row_with(&lines, t)].trim_end().to_owned()
                };
                let whole = row(&a, 120, long);
                assert!(
                    whole.ends_with("no suggestion · kettles-2 · 12m"),
                    "{whole}"
                );
                let whole = row(&a, 120, short);
                assert!(
                    whole.ends_with("no suggestion · 3 options · kettles-3 · 12m"),
                    "{whole}"
                );
                let whole = row(&a, 104, long);
                assert!(whole.ends_with("  no suggestion · 12m"), "{whole}");
                let cut = row(&a, 80, "Pick how the large");
                assert!(cut.contains("…  "), "{cut}");
                assert!(cut.ends_with("no suggestion · 12m"), "{cut}");
                assert_eq!(cut.chars().count(), 79, "{cut}");
                // The bold part is what it is called when it is open; the rest is grey, where all of
                // it fits, and gone where it doesn't.
                let buf = rendered(&a, 120, 40);
                assert!(fg_at(&buf, "reaches the shop").1);
                assert!(!fg_at(&buf, "shop window, by").1);
                // Under the cursor it is short, and all of it is said under it.
                press(&mut a, KeyCode::Down);
                let text = screen(&a, 120, 40);
                assert_eq!(text.matches(long).count(), 1, "{text}");
            }

            /// One with an older brief says that it will be read again, only where the server does.
            #[test]
            fn an_older_brief_says_when_it_is_read_again() {
                for again in [true, false] {
                    let mut one = older(&["Yes", "No"]);
                    one["reread"] = json!(again);
                    let mut two = one.clone();
                    two["id"] = json!(2);
                    let a = paged(home(vec![one, two]));
                    for (w, h) in [(120, 40), (80, 24)] {
                        let lines = lines_of(&a, w, h);
                        let said = lines.iter().filter(|l| l.contains("reading again · 12m"));
                        // Once over them all, where there is a line for it.
                        let each = if again && w == 80 { 2 } else { 0 };
                        assert_eq!(said.count(), each, "{w}: {lines:#?}");
                        let text = lines.join("\n");
                        let over = text.contains("Decisions · reading these again");
                        assert_eq!(over, again && w == 120, "{text}");
                    }
                }
                // Not of them all: each says it.
                let mut one = older(&["Yes", "No"]);
                one["reread"] = json!(true);
                let text = screen(&paged(home(vec![one, ask(2, "two", "B?")])), 120, 40);
                assert!(!text.contains("reading these again"), "{text}");
                assert_eq!(text.matches("reading again").count(), 1, "{text}");
            }

            /// The rule over the rest of a card has something of it under it, or isn't there.
            #[test]
            fn a_card_ends_on_no_rule() {
                let mut ruled = 0;
                for height in 18..50 {
                    let mut a = paged(home(vec![told(1, "one")]));
                    press(&mut a, KeyCode::Right);
                    let lines = lines_of(&a, 80, height);
                    let Some(at) = lines.iter().position(|l| l.contains("── more ──"))
                    else {
                        continue;
                    };
                    ruled += 1;
                    assert!(!lines[at + 1].contains("↓ more"), "{height}: {lines:#?}");
                }
                assert!(ruled > 5, "{ruled}");
            }

            #[test]
            fn a_question_is_not_broken_for_its_key() {
                let mut v = several(1, "one");
                v["brief"]["parts"][0]["ask"] =
                    json!("Which of the two kettles is the one that leads the page?");
                let a = paged(home(vec![v]));
                let lines = lines_of(&a, 80, 40);
                let at = row_with(&lines, "▸ 1 of 3");
                assert!(
                    lines[at].contains("leads the page?"),
                    "one line: {lines:#?}"
                );
                assert!(!lines[at].contains("tab agree"));
                assert!(lines[at + 1].contains("1  The red kettle"));
                assert!(
                    lines[at + 1].trim_end().ends_with("tab agree"),
                    "{lines:#?}"
                );
                let wide = lines_of(&a, 120, 40);
                assert!(wide[row_with(&wide, "▸ 1 of 3")]
                    .trim_end()
                    .ends_with("tab agree"));
            }

            #[test]
            fn the_first_screen_shows_more_of_a_title_where_there_is_room() {
                let mut v = five();
                v[0]["brief"]["topic"] = Value::Null;
                v[0]["brief"]["needs"] = json!("How the red kettle hangs in the window");
                let a = home(v);
                for (w, whole) in [(120, true), (99, true), (60, false)] {
                    let text = screen(&a, w, 40);
                    assert_eq!(
                        text.contains("How the red kettle hangs in the window  "),
                        whole,
                        "{w}: {text}"
                    );
                }
            }

            #[test]
            fn a_short_first_screen_says_what_the_first_one_is_about() {
                let none = |id: i64, name: &str, topic: &str| {
                    let mut v = told(id, name);
                    v["always_ask"] = json!(false);
                    v["reason"] = json!("a choice for the shop");
                    v["brief"]["topic"] = json!(topic);
                    v["brief"]["recommend_action"] = json!("wait");
                    v["brief"]["recommend_reply"] = Value::Null;
                    v
                };
                let a = home(vec![
                    none(1, "one", "Glaze order"),
                    none(2, "two", "Lid colour"),
                ]);
                let text = screen(&a, 80, 24);
                assert!(
                    text.contains("Glaze order: I'd leave it · Lid colour"),
                    "{text}"
                );
                let a = home(vec![none(1, "one", "Glaze order")]);
                let text = screen(&a, 80, 24);
                assert!(text.contains("Glaze order: I'd leave it"), "{text}");
            }
        }
    }

    // ---- the brief and the agree key ----

    /// Tab a second after the card opened: past the guard against a key meant for the list.
    fn tab(a: &mut App) -> Action {
        a.handle_key(
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            Instant::now() + Duration::from_secs(1),
        )
    }

    /// The card of a loose end whose session has these PRs and running work, listed `mins` ago.
    fn loose_card(prs: Vec<PrInfo>, running: Option<&str>, mins: u64) -> App {
        let mut v = stall_item(1, "s-l", "loose_ends");
        v["created_at"] = json!(NOW - mins * 60_000);
        let mut a = open_app(vec![done_session("s-l", prs, running)], vec![], vec![v]);
        to_any_card(&mut a);
        a
    }

    /// The open card's decision: what it needs (its title, where that says it), what it would say or
    /// do, and why.
    fn brief_rows(a: &App) -> (String, String, String) {
        let lines = lines_of(a, 140, 45);
        let at = row_with(&lines, "────") + 1;
        let labels = ["Going on", "Done ", "Now ", "Blocked "];
        let needs = lines[at + 1].trim();
        let titled = needs.is_empty() || labels.iter().any(|l| needs.starts_with(l));
        let needs = if titled { lines[at].trim() } else { needs };
        let get = |label: &str| {
            let row = lines.iter().find(|l| l.starts_with(&format!(" {label} ")));
            row.map(|l| l.trim().trim_start_matches(label).trim().to_owned())
        };
        let said = get("I'd say").or_else(|| get("My guess"));
        let lean = match said {
            Some(t) => {
                // Without its number and the key at the end of the line.
                let t = t.trim_start_matches(|c: char| c.is_ascii_digit()).trim();
                let words = t.split("   ").next().unwrap_or_default();
                format!("say \"{words}\"")
            }
            None => match get("No pick") {
                Some(t) => format!("no pick: {}", t.split("   ").next().unwrap_or_default()),
                None => format!("do {}", get("I'd do").unwrap_or_default()),
            },
        };
        (needs.to_owned(), lean, get("Why").unwrap_or_default())
    }

    #[test]
    fn a_loose_ends_rule_of_thumb_follows_what_is_open() {
        type Case<'a> = (Vec<PrInfo>, Option<&'a str>, u64, &'a str, &'a str);
        let cases: Vec<Case> = vec![
            (
                vec![open_pr(412, "open", 9, 2, 0)],
                None,
                12,
                "I found no question. #412 has 2 failed checks.",
                "say \"The checks failed. Fix them.\"",
            ),
            (
                vec![],
                Some("1 monitor"),
                12,
                "Nothing. It carries on when the work reports back.",
                "do Leave it.",
            ),
            (
                vec![open_pr(412, "open", 3, 0, 2)],
                None,
                12,
                "I found no question. #412 has checks still running.",
                "do Leave it until they end.",
            ),
            (
                vec![open_pr(412, "open", 14, 0, 0)],
                Some("2 background shells"),
                120,
                "I found no question. #412 is ready and not merged.",
                "no pick: Merging is yours to decide.",
            ),
            (
                vec![],
                Some("2 background shells"),
                120,
                "Nothing. I found no question.",
                "say \"Stop what you left running, unless something still needs it.\"",
            ),
            (
                vec![open_pr(7, "draft", 0, 0, 0)],
                None,
                12,
                "Nothing. It is still a draft.",
                "do Leave it.",
            ),
            (
                vec![],
                None,
                12,
                "Nothing. Nothing is open now.",
                "do Leave it: it leaves the list by itself.",
            ),
        ];
        for (prs, running, mins, needs, lean) in cases {
            let a = loose_card(prs, running, mins);
            let (got_needs, got_lean, _) = brief_rows(&a);
            assert_eq!(got_needs, needs, "{needs}");
            assert!(got_lean.starts_with(lean), "{got_lean:?} vs {lean:?}");
        }
        // Left running an hour after it said it was done: stop it, and why.
        let a = loose_card(vec![], Some("2 background shells"), 120);
        let (_, _, why) = brief_rows(&a);
        assert_eq!(
            why,
            "It reads as finished, so the shells look left over. A rule of thumb: at watch I \
             haven't read it."
        );
        row_with(
            &lines_of(&a, 140, 45),
            " Running     2 background shells, 2h after its last word",
        );
    }

    #[test]
    fn the_other_kinds_rule_of_thumb() {
        use pooltime_plugin::Peek;
        let waiting = |pr: PrInfo| {
            let mut a = open_app(
                vec![done_session("s-w", vec![pr], None)],
                vec![stall_item(1, "s-w", "waiting")],
                vec![],
            );
            to_any_card(&mut a);
            a.assistant_card_peek(
                1,
                Some(Peek {
                    said: vec![
                        "The restore test is in #88. I'll carry on once CI is green.".into(),
                    ],
                    transcript: true,
                    ..Peek::default()
                }),
            );
            brief_rows(&a)
        };
        let (needs, lean, why) = waiting(open_pr(88, "open", 6, 0, 0));
        assert_eq!(needs, "A nudge: the checks passed and it doesn't know.");
        assert!(lean.starts_with("say \"CI is done, carry on\""), "{lean}");
        assert_eq!(
            why,
            "All 6 checks on #88 passed. A rule of thumb: at watch I haven't read it."
        );
        let (needs, lean, _) = waiting(open_pr(88, "open", 4, 0, 2));
        assert_eq!(needs, "Nothing yet: 2 checks are still running.");
        assert!(lean.starts_with("do Leave it until they end."), "{lean}");
        let (_, lean, _) = waiting(open_pr(88, "open", 4, 1, 0));
        assert!(
            lean.starts_with("say \"The checks failed. Fix them.\""),
            "{lean}"
        );
        // An offer: yes, go ahead.
        let mut v = stall_item(1, "s-o", "offer");
        v["question"] = json!("Want me to also check the docs site for the same broken links?");
        let mut a = open_app(vec![done_session("s-o", vec![], None)], vec![v], vec![]);
        to_any_card(&mut a);
        let (needs, lean, why) = brief_rows(&a);
        assert_eq!(
            needs,
            "Yes or no: also check the docs site for the same broken links?"
        );
        assert!(lean.starts_with("say \"Yes, go ahead\""), "{lean}");
        assert!(why.starts_with("It offered the next step itself."), "{why}");
        // A question the session marked: its own pick; else no lean. Always yours: no lean.
        let a = plan_card(plan_item(1, "held", "watch", |_| {}));
        assert!(brief_rows(&a).1.starts_with("say \"All 4 PRs\""));
        let mut peek = plan_peek();
        for q in &mut peek.question.as_mut().unwrap().questions {
            for o in &mut q.options {
                o.label = o.label.replace(" (Recommended)", "");
            }
        }
        let mut a = card_app_with(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, Some(peek));
        let lean = brief_rows(&a).1;
        assert!(
            lean.starts_with("no pick: This one is yours to pick."),
            "{lean}"
        );
        let a = plan_card(plan_item(1, "held", "watch", |v| {
            v["always_ask"] = json!(true)
        }));
        assert!(brief_rows(&a)
            .1
            .starts_with("no pick: This one is always yours."));
    }

    #[test]
    fn tab_ticks_the_reply_and_enter_sends_it() {
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));

        let lines = lines_of(&a, 120, 45);

        assert!(foot_of(&lines).trim().starts_with("1-3 pick · space write"));
        // Tab once: ticked, nothing sent.
        assert_eq!(tab(&mut a), Action::None);
        assert_eq!(a.assistant.reply_text(), "All 4 PRs");
        assert!(!a.assistant.writing());
        let lines = lines_of(&a, 120, 45);
        row_with(&lines, "I'd say     ✓  All 4 PRs");
        assert!(foot_of(&lines)
            .trim()
            .starts_with("enter send · 1-3 pick another"));
        // Tab again doesn't send either.
        assert_eq!(tab(&mut a), Action::None);
        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "All 4 PRs".into(),
                force: false
            }
        );
    }

    #[test]
    fn esc_unticks_the_agreed_reply() {
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));
        tab(&mut a);
        assert_eq!(a.assistant.reply_text(), "All 4 PRs");
        press(&mut a, KeyCode::Esc);
        assert!(a.assistant.reply_text().is_empty() && !a.assistant.writing());
        assert!(a.assistant.card_open());
        // The owner's own words it never does.
        tab(&mut a);
        ch(&mut a, ' ');
        type_text(&mut a, "All 4 PRs now");
        press(&mut a, KeyCode::Esc);
        press(&mut a, KeyCode::Esc);
        assert_eq!(a.assistant.reply_text(), "All 4 PRs now");
    }

    #[test]
    fn tab_never_replaces_the_owners_words_and_waits_for_the_card() {
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));
        ch(&mut a, ' ');
        type_text(&mut a, "my own plan");
        press(&mut a, KeyCode::Esc);
        assert_eq!(tab(&mut a), Action::None);
        assert_eq!(a.assistant.reply_text(), "my own plan");
        // A tab in the first moment after the card opens is dropped.
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));
        press(&mut a, KeyCode::Esc);
        press(&mut a, KeyCode::Enter);
        assert_eq!(press(&mut a, KeyCode::Tab), Action::None);
        assert!(a.assistant.reply_text().is_empty() && !a.assistant.writing());
        // Enter with nothing given does nothing.
        let mut a = plan_card(plan_item(1, "held", "watch", |_| {}));
        assert_eq!(press(&mut a, KeyCode::Enter), Action::None);
        assert!(a.assistant.card_open() && !a.assistant.writing());
    }

    #[test]
    fn tab_does_the_action_it_recommends() {
        // Leave it: back to the page, the item stays.
        let mut a = loose_card(vec![open_pr(412, "open", 3, 0, 2)], None, 12);
        assert_eq!(tab(&mut a), Action::None);
        assert!(!a.assistant.card_open());
        assert!(screen(&a, 140, 30).contains("Left open: #412"));
        // Keep a sent reply.
        let mut a = sent_card("handled", "safe");
        assert_eq!(tab(&mut a), Action::AssistantConfirm(5));
        // No suggestion: nothing happens, and it says so.
        let mut a = loose_card(vec![open_pr(412, "open", 14, 0, 0)], None, 12);
        assert_eq!(tab(&mut a), Action::None);
        assert!(a.assistant.card_open() && a.assistant.reply_text().is_empty());
        assert!(a
            .status_now(Instant::now())
            .is_some_and(|s| s.text.contains("no suggestion")));
    }

    #[test]
    fn right_opens_the_session_from_a_row_and_from_a_card() {
        let mut a = card_app();
        let Action::Attach(s) = press(&mut a, KeyCode::Right) else {
            panic!("→ opens the session from the card");
        };
        assert_eq!(s.info.session_id, "laptop-api refactor");
        // `o` does from its decision on the page, where → is the card.
        let mut a = paged(mode_app());
        let Action::Attach(_) = ch(&mut a, 'o') else {
            panic!("o opens the session from its decision");
        };
    }

    #[test]
    fn links_in_the_card_show_their_label_and_go_where_they_point() {
        use crate::fleet::view::assistant::{Said, Who};
        let text = "Filed it.\n\nSee [the shot](file:///home/u/shop/shots/a.png) and \
                    [the PR](https://github.com/o/shop-app/pull/9).";
        let open_on = |machine: &str| {
            let mut a = sent_card("handled", "safe");
            a.links = Some(crate::fleet::view::links::Links::fixed(
                "http://127.0.0.1:7777/tok",
            ));
            let mut snap = a.snap.clone();
            for s in &mut snap.sessions {
                s.machine = machine.into();
            }
            a.set_snapshot(snap);
            a.assistant_card_transcript(
                5,
                Some(vec![Said {
                    at: Some(NOW - 13 * 60_000),
                    who: Who::Session,
                    text: text.into(),
                }]),
            );
            a
        };
        let a = open_on("mini-2");
        let screen_text = screen(&a, 120, 45);
        assert!(
            screen_text.contains("See the shot and the PR."),
            "{screen_text}"
        );
        assert!(!screen_text.contains("file://"), "{screen_text}");
        let hit = crate::fleet::view::ui::hit(
            &a,
            ratatui::layout::Rect::new(0, 0, 120, 45),
            Instant::now(),
            NOW,
        );
        let shot = hit
            .links
            .iter()
            .find(|l| l.text == "the shot")
            .expect("a link");
        assert!(shot.underlined);
        assert!(
            shot.url.starts_with("http://127.0.0.1:7777/tok/") && shot.url.ends_with("a.png"),
            "a remote file goes through the link server: {}",
            shot.url
        );
        let pr = hit
            .links
            .iter()
            .find(|l| l.text == "the PR")
            .expect("a link");
        assert_eq!(pr.url, "https://github.com/o/shop-app/pull/9");
    }
    // ---- the judge's brief ----

    /// A shadow card whose judge wrote the brief `b` (laid over `f`'s other fields).
    fn judged_card(b: Value, f: impl FnOnce(&mut Value)) -> App {
        let item = card_item(1, "would_hold", |v| {
            v["reason"] = json!("the owner decides deploys");
            v["confidence"] = json!("high");
            v["brief"] = b;
            f(v);
        });
        let mut a = card_app_with(vec![item], vec![], vec![]);
        to_card(&mut a);
        a
    }

    #[test]
    fn a_guess_on_the_card_never_says_how_sure_it_is() {
        for basis in ["guess", "session"] {
            let a = judged_card(
                json!({
                    "summary": "Two badge colours are drawn.",
                    "needs": "Pick a badge colour.",
                    "recommend_action": "guess",
                    "recommend_reply": "The green one",
                    "recommend_why": "It is the brighter one.",
                    "recommend_basis": basis
                }),
                |v| {
                    v["question"] = json!("Which badge colour?");
                    v["suggested_answers"] = json!(["The green one", "The blue one"]);
                    v["reason"] = json!("the owner picks colours");
                },
            );
            let lines = lines_of(&a, 140, 45);
            row_with(&lines, "My guess    1  The green one");
            // The confidence is in holding the item, not in the guess.
            let text = lines.join("\n");
            assert!(!text.contains("How sure"), "{basis}: {text}");
        }
    }

    #[test]
    fn the_judges_brief_replaces_the_rule_of_thumb() {
        let a = judged_card(
            json!({
                "summary": "The purge is staged. Deploy waits on your go.",
                "needs": "Run the purge or hold it.",
                "recommend_action": "reply",
                "recommend_reply": "Hold until Monday",
                "recommend_why": "You held data deletions to a Monday the last 3 times.",
                "recommend_basis": "rule"
            }),
            |_| {},
        );
        let lines = lines_of(&a, 140, 45);
        let text = lines.join("\n");
        row_with(&lines, " Going on    The purge is staged");
        row_with(&lines, "             Deploy waits on your go");
        row_with(&lines, "I'd say     2  Hold until Monday");
        row_with(
            &lines,
            " Why         You held data deletions to a Monday the last 3 times.",
        );
        assert!(!text.contains("rule of thumb"), "{text}");
        // Notes: the judge's reason, and what it rests on.
        row_with(&lines, " Yours       The owner decides deploys.");
        let sure = row_with(&lines, " How sure    High.");
        assert_eq!(
            lines[sure + 1].trim(),
            "It rests on a standing rule of yours."
        );
        let buf = rendered(&a, 140, 45);
        assert!(
            fg_at(&buf, "Run the purge").1,
            "its title says what it needs"
        );
    }

    #[test]
    fn the_judges_action_is_what_tab_does() {
        // Take it off the list.
        let mut a = judged_card(
            json!({"needs": "Nothing, it is done.", "recommend_action": "dismiss",
                   "recommend_why": "The work is merged."}),
            |_| {},
        );
        let lines = lines_of(&a, 140, 45);
        row_with(&lines, "I'd do      Take it off the list.");
        let buf = rendered(&a, 140, 45);
        assert_eq!(fg_at(&buf, "Nothing, it is done.").0, GREY);
        assert_eq!(tab(&mut a), Action::AssistantDismiss(1));
        // No suggestion, with the judge's reason for it.
        let a = judged_card(
            json!({"recommend_action": "none", "recommend_why": "It depends on the budget."}),
            |_| {},
        );
        row_with(
            &lines_of(&a, 140, 45),
            "No pick     It depends on the budget.",
        );
        // A permission prompt is opened, whatever the judge says.
        let a = judged_card(
            json!({"recommend_action": "reply", "recommend_reply": "yes"}),
            |v| v["stall"] = json!("permission"),
        );
        row_with(
            &lines_of(&a, 140, 45),
            "I'd do      Open the session and answer there.",
        );
        // An action it doesn't know leaves the rule of thumb.
        let a = judged_card(json!({"recommend_action": "merge"}), |_| {});
        assert!(lines_of(&a, 140, 45)
            .join("\n")
            .contains("This one is yours to pick."));
    }

    #[test]
    fn an_agreed_reply_says_every_act_it_names() {
        let mut a = judged_card(
            json!({"recommend_action": "reply", "recommend_reply": "Run it now",
                   "recommend_basis": "rule"}),
            |v| {
                v["always_ask"] = json!(true);
                v["reason"] = json!("hard limit: destructive");
            },
        );
        tab(&mut a);
        assert_eq!(a.assistant.reply_text(), "Run it now");
        assert_eq!(
            act_line(&a, 140, 45),
            "its question mentions a migration · marked \"deletes data\" · can't be undone: deploys"
        );
        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "Run it now".into(),
                force: false
            }
        );
    }

    #[test]
    fn a_brief_from_an_older_server_is_the_rule_of_thumb() {
        // No `brief` at all: as before.
        let a = card_app();
        assert!(lines_of(&a, 140, 45)
            .join("\n")
            .contains("Going on    Running the backend tests"));
        // Long or many-lined text from the judge is one run, cut at 300 characters.
        let a = judged_card(
            json!({"summary": format!("{}\nmore", "long ".repeat(120))}),
            |_| {},
        );
        let lines = lines_of(&a, 140, 45);
        let going = row_with(&lines, "Going on ");
        assert!(
            lines[going + 2].trim().ends_with("long long…"),
            "{lines:#?}"
        );
        assert!(lines[going + 3].is_empty());
    }
    // ---- the owner's habit ----

    #[test]
    fn the_owners_habit_is_the_lean_where_the_rule_has_none() {
        let with_habit = |habit: Value, stall: &str| {
            let mut v = stall_item(1, "s-l", stall);
            v["habit"] = habit;
            if stall == "permission" {
                v["question"] = json!("Claude wants to run: npm publish");
            }
            let mut a = open_app(
                vec![done_session(
                    "s-l",
                    vec![open_pr(412, "open", 14, 0, 0)],
                    None,
                )],
                vec![],
                vec![v],
            );
            to_any_card(&mut a);
            a
        };
        let close = json!({"of": 3, "dismissed": 0, "answered": 3,
                           "top_reply": "Close it", "top_count": 3});
        let a = with_habit(close.clone(), "loose_ends");
        let lines = lines_of(&a, 140, 45);
        row_with(&lines, "I'd say     2  Close it");
        // True of every like item: they share the project and the kind of stall, no more.
        row_with(
            &lines,
            " Why         You said this the last 3 times a shop-app session left something open.",
        );
        let text = lines_of(&a, 140, 80).join("\n");
        // No "How sure" to go with it: Notes doesn't repeat the why-line.
        assert!(!text.contains("It rests on"), "{text}");
        assert!(!text.contains("rule of thumb"), "{text}");
        // A merge, however often: never a lean.
        let merge = json!({"of": 3, "dismissed": 0, "answered": 3,
                           "top_reply": "Merge it once the checks pass", "top_count": 3});
        let a = with_habit(merge.clone(), "loose_ends");
        let text = lines_of(&a, 140, 45).join("\n");
        assert!(
            text.contains("No pick     Merging is yours to decide."),
            "{text}"
        );
        assert!(!text.contains("you said this"), "{text}");
        // Under three times: still no lean.
        let a = with_habit(
            json!({"of": 5, "dismissed": 0, "answered": 5,
                   "top_reply": "Close it", "top_count": 2}),
            "loose_ends",
        );
        assert!(lines_of(&a, 140, 45)
            .join("\n")
            .contains("Merging is yours to decide."));
        // Taken off the list each time: tab takes it off.
        let mut a = with_habit(
            json!({"of": 4, "dismissed": 4, "answered": 0, "top_count": 0}),
            "loose_ends",
        );
        let lines = lines_of(&a, 140, 45);
        row_with(&lines, "I'd do      Take it off the list.");
        row_with(
            &lines,
            " Why         You took the last 4 like this off the list.",
        );
        assert_eq!(tab(&mut a), Action::AssistantDismiss(1));
        // Never for a permission prompt.
        let a = with_habit(close, "permission");
        let text = lines_of(&a, 140, 45).join("\n");
        assert!(
            text.contains("I'd do      Open the session and answer there."),
            "{text}"
        );
        assert!(!text.contains("you said this"), "{text}");
    }

    #[test]
    fn a_habit_for_a_question_must_be_one_of_its_answers() {
        let card = |reply: &str| {
            let a = plan_card(plan_item(1, "held", "watch", |v| {
                v["habit"] = json!({"of": 3, "dismissed": 0, "answered": 3,
                                    "top_reply": reply, "top_count": 3});
            }));
            brief_rows_text(&a)
        };
        // The habit replaces the rule of thumb's lean, the session's own pick too.
        assert!(card("Whole-worktree first").contains("I'd say     3  Whole-worktree first"));
        assert!(card("Ship it all").contains("I'd say     1  All 4 PRs"));
        let mut peek = plan_peek();
        for q in &mut peek.question.as_mut().unwrap().questions {
            for o in &mut q.options {
                o.label = o.label.replace(" (Recommended)", "");
            }
        }
        let open = |reply: &str| {
            let item = plan_item(1, "held", "watch", |v| {
                v["habit"] = json!({"of": 3, "dismissed": 0, "answered": 3,
                                    "top_reply": reply, "top_count": 3});
            });
            let mut a = card_app_with(vec![item], vec![], vec![]);
            to_card(&mut a);
            a.assistant_card_peek(1, Some(peek.clone()));
            brief_rows_text(&a)
        };
        assert!(open("whole-worktree first").contains("I'd say     3  Whole-worktree first"));
        assert!(open("Ship it all").contains("This one is yours to pick."));
    }

    fn brief_rows_text(a: &App) -> String {
        lines_of(a, 140, 45).join("\n")
    }
    // ---- round 2: the risk guard, the order of the answers, habit at watch ----

    #[test]
    fn a_rule_of_thumb_never_leans_on_a_merge_a_deploy_or_a_delete() {
        // An offer to merge and release: no "Yes, go ahead", and tab fills nothing.
        let mut v = stall_item(1, "s-o", "offer");
        v["question"] = json!("Want me to merge #412 and cut a release?");
        let mut a = open_app(vec![done_session("s-o", vec![], None)], vec![v], vec![]);
        to_any_card(&mut a);
        let (_, lean, why) = brief_rows(&a);
        assert!(
            lean.starts_with("no pick: A merge is yours to decide."),
            "{lean}"
        );
        assert!(why.is_empty(), "{why}");
        assert_eq!(tab(&mut a), Action::None);
        assert!(a.assistant.reply_text().is_empty());
        // The session's own pick, when it is a deploy.
        let mut peek = plan_peek();
        for q in &mut peek.question.as_mut().unwrap().questions {
            for o in &mut q.options {
                if o.label.contains("(Recommended)") {
                    o.label = "Deploy all 4 now (Recommended)".into();
                }
            }
        }
        let mut a = card_app_with(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, Some(peek));
        let lean = brief_rows(&a).1;
        assert!(
            lean.starts_with("no pick: A deploy is yours to decide."),
            "{lean}"
        );
        // Claude Code's suggested reply that deletes: none either.
        let mut peek = plan_peek();
        for q in &mut peek.question.as_mut().unwrap().questions {
            for o in &mut q.options {
                o.label = o.label.replace(" (Recommended)", "");
            }
        }
        peek.suggested_reply = Some("Delete the old branches".into());
        let mut a = card_app_with(vec![plan_item(1, "held", "watch", |_| {})], vec![], vec![]);
        to_card(&mut a);
        a.assistant_card_peek(1, Some(peek));
        let lean = brief_rows(&a).1;
        assert!(
            lean.starts_with("no pick: Deleting is yours to decide."),
            "{lean}"
        );
        // A habit to release, even sent the last 5 times: no lean.
        let mut v = stall_item(1, "s-o", "offer");
        v["question"] = json!("Want me to also tidy the docs?");
        v["habit"] = json!({"of": 5, "dismissed": 0, "answered": 5,
                            "top_reply": "Yes, and cut a release", "top_count": 5});
        let mut a = open_app(vec![done_session("s-o", vec![], None)], vec![v], vec![]);
        to_any_card(&mut a);
        let (_, lean, _) = brief_rows(&a);
        assert!(lean.starts_with("say \"Yes, go ahead\""), "{lean}");
    }

    /// A shadow loose end with work left running 11h, the judge's reply to stop it.
    fn still_running_judged() -> App {
        let mut v = stall_item(1, "s-l", "loose_ends");
        v["kind"] = json!("would_reply");
        v["level"] = json!("shadow");
        v["reason"] = json!("the work is finished.");
        v["reply"] = json!("Stop the 2 background shells. Then you're done.");
        v["created_at"] = json!(NOW - 11 * 3_600_000);
        v["brief"] = json!({"recommend_action": "reply",
                            "recommend_reply": "Something else entirely",
                            "recommend_why": "The work is finished."});
        let mut a = open_app(
            vec![done_session("s-l", vec![], Some("2 background shells"))],
            vec![v],
            vec![],
        );
        to_any_card(&mut a);
        a
    }

    #[test]
    fn a_recommended_reply_that_is_no_answer_comes_first() {
        let mut a = still_running_judged();
        let lines = lines_of(&a, 140, 45);
        let text = lines.join("\n");
        // A would-reply recommends the reply it would have sent, word for word.
        row_with(
            &lines,
            "I'd say     1  Stop the 2 background shells. Then you're done.",
        );
        assert!(!text.contains("Something else entirely"), "{text}");
        // First, marked; the ready-made stop it stands in for left out.
        row_with(&lines, "             2  What are you waiting for?");
        assert!(!text.contains("Stop what you left running"), "{text}");
        assert!(foot_of(&lines).trim().starts_with("1-2 pick · space write"));
        // Its number fills it, as tab does.
        ch(&mut a, '1');
        assert_eq!(
            a.assistant.reply_text(),
            "Stop the 2 background shells. Then you're done."
        );
    }

    #[test]
    fn at_watch_a_habit_replaces_the_rule_of_thumb_but_not_failed_checks() {
        let card = |prs: Vec<PrInfo>, running: Option<&str>, habit: Value| {
            let mut v = stall_item(1, "s-l", "loose_ends");
            v["created_at"] = json!(NOW - 12 * 60_000);
            v["habit"] = habit;
            let mut a = open_app(vec![done_session("s-l", prs, running)], vec![], vec![v]);
            to_any_card(&mut a);
            a
        };
        let off = json!({"of": 4, "dismissed": 4, "answered": 0, "top_count": 0});
        // Still running under the hour: leave it, unless they always took it off.
        let a = card(vec![], Some("1 monitor"), Value::Null);
        assert!(brief_rows(&a).1.starts_with("do Leave it."));
        let mut a = card(vec![], Some("1 monitor"), off.clone());
        let (_, lean, why) = brief_rows(&a);
        assert!(lean.starts_with("do Take it off the list."), "{lean}");
        assert_eq!(why, "You took the last 4 like this off the list.");
        assert_eq!(tab(&mut a), Action::AssistantDismiss(1));
        // Failed checks stay.
        let a = card(vec![open_pr(412, "open", 9, 2, 0)], None, off);
        assert!(brief_rows(&a)
            .1
            .starts_with("say \"The checks failed. Fix them.\""));
    }

    #[test]
    fn a_risky_lean_has_its_mark_on_the_title_and_says_what_it_does_once_ticked() {
        let mut a = judged_card(
            json!({"recommend_action": "reply", "recommend_reply": "Run it now",
                   "recommend_why": "You ran the last ones.", "recommend_basis": "rule"}),
            |v| {
                v["always_ask"] = json!(true);
                v["reason"] = json!("hard limit: destructive");
            },
        );
        let lines = lines_of(&a, 140, 45);
        row_with(&lines, "I'd say     1  Run it now");
        row_with(&lines, " Why         You ran the last ones.");
        let title = lines
            .iter()
            .find(|l| l.trim_end().ends_with("deletes data"));
        assert!(title.is_some(), "{lines:#?}");
        assert_eq!(act_line(&a, 140, 45), "");
        tab(&mut a);
        assert!(!act_line(&a, 140, 45).is_empty());
        // Above why, and gone with the tick.
        let lines = lines_of(&a, 140, 45);
        assert!(row_with(&lines, " enter   ") < row_with(&lines, " Why   "));
        press(&mut a, KeyCode::Esc);
        assert_eq!(act_line(&a, 140, 45), "");
        assert!(held_out(&mut a).is_empty());
    }

    // ---- round 3: two tiers of risk ----

    #[test]
    fn a_habit_for_an_act_that_cant_be_undone_is_a_fact_not_a_lean() {
        let mut v = stall_item(1, "s-l", "loose_ends");
        v["habit"] = json!({"of": 4, "dismissed": 0, "answered": 4,
                            "top_reply": "merge it", "top_count": 4});
        let mut a = open_app(
            vec![done_session(
                "s-l",
                vec![open_pr(412, "open", 14, 0, 0)],
                None,
            )],
            vec![],
            vec![v],
        );
        to_any_card(&mut a);
        let (_, lean, why) = brief_rows(&a);
        assert!(
            lean.starts_with(
                "no pick: Merging is yours to decide. You merged the last 4 like this (1)."
            ),
            "{lean}"
        );
        assert!(why.is_empty(), "{why}");
        assert_eq!(tab(&mut a), Action::None);
        assert!(a.assistant.reply_text().is_empty());
    }

    #[test]
    fn a_soft_word_keeps_the_lean_and_is_said() {
        let mut v = stall_item(1, "s-o", "offer");
        v["question"] = json!("Want me to message the reviewers that #431 is ready?");
        let mut a = open_app(vec![done_session("s-o", vec![], None)], vec![v], vec![]);
        to_any_card(&mut a);
        let (_, lean, _) = brief_rows(&a);
        assert!(lean.starts_with("say \"Yes, go ahead\""), "{lean}");
        tab(&mut a);
        assert_eq!(act_line(&a, 140, 45), "its question mentions a message");
        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "Yes, go ahead".into(),
                force: false
            }
        );
    }

    #[test]
    fn a_judges_held_reply_names_what_it_comes_near() {
        let mut a = card_app_with(
            vec![card_item(1, "would_hold", |v| {
                v["question"] = json!("Which way for the cleanup?");
                v["reply"] = json!("Deploy without the purge");
                v["reason"] = json!("keyword screen: deploy: the owner decides deploys");
                v["brief"] = json!({"recommend_action": "reply", "recommend_basis": "rule",
                    "recommend_reply": "Deploy without the purge"});
            })],
            vec![],
            vec![],
        );
        to_card(&mut a);
        tab(&mut a);
        assert_eq!(a.assistant.reply_text(), "Deploy without the purge");
        assert_eq!(act_line(&a, 140, 45), "mentions a purge and a deploy");
        assert_eq!(
            send_held(&mut a),
            Action::AssistantAnswer {
                id: 1,
                text: "Deploy without the purge".into(),
                force: false
            }
        );
    }

    #[test]
    fn what_it_does_stays_when_the_brief_changes_between_tab_and_enter() {
        let offer = |habit: Value| {
            let mut v = stall_item(1, "s-o", "offer");
            v["question"] = json!("Want me to message the reviewers that #431 is ready?");
            v["habit"] = habit;
            v
        };
        let mut a = open_app(
            vec![done_session("s-o", vec![], None)],
            vec![offer(Value::Null)],
            vec![],
        );
        to_any_card(&mut a);
        tab(&mut a);
        assert_eq!(a.assistant.reply_text(), "Yes, go ahead");
        // A habit lands: the card now takes it off the list, no reply recommended.
        load(
            &mut a,
            overview(
                vec![offer(
                    json!({"of": 4, "dismissed": 4, "answered": 0, "top_count": 0}),
                )],
                vec![],
                vec![],
            ),
            vec![],
        );
        assert!(a.assistant.card_open());
        assert!(brief_rows(&a).1.starts_with("do Take it off the list."));
        assert_eq!(act_line(&a, 140, 45), "its question mentions a message");
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert!(screen(&a, 140, 45).contains("\" · its question mentions a message · sends in "));
    }

    #[test]
    fn a_screened_answer_picked_by_number_says_so_and_one_typed_by_hand_does_not() {
        let card = || {
            let mut a = card_app_with(
                vec![card_item(1, "held", |v| {
                    v["question"] = json!("Which way for the cleanup?");
                })],
                vec![],
                vec![],
            );
            to_card(&mut a);
            a
        };
        // "Deploy without the purge" is answer 3.
        let mut a = card();
        ch(&mut a, '3');
        assert_eq!(a.assistant.reply_text(), "Deploy without the purge");
        assert_eq!(act_line(&a, 120, 34), "mentions a purge and a deploy");
        // The owner's own words go as they are.
        let mut a = card();
        ch(&mut a, ' ');
        type_text(&mut a, "deploy it tomorrow");
        assert_eq!(act_line(&a, 120, 34), "");
        assert!(matches!(send_held(&mut a), Action::AssistantAnswer { .. }));
    }

    #[test]
    fn dropping_a_table_or_rm_rf_is_no_lean() {
        for (q, lean) in [
            (
                "Want me to drop table orders_old now?",
                "Dropping a table is yours to decide.",
            ),
            (
                "Want me to rm -rf the build cache?",
                "Deleting files is yours to decide.",
            ),
        ] {
            let mut v = stall_item(1, "s-o", "offer");
            v["question"] = json!(q);
            let mut a = open_app(vec![done_session("s-o", vec![], None)], vec![v], vec![]);
            to_any_card(&mut a);
            let got = brief_rows(&a).1;
            assert!(got.starts_with(&format!("no pick: {lean}")), "{q}: {got}");
        }
        // A bare "drop" keeps the lean (and the send asks first).
        let mut v = stall_item(1, "s-o", "offer");
        v["question"] = json!("Want me to drop the flaky flag from the test?");
        let mut a = open_app(vec![done_session("s-o", vec![], None)], vec![v], vec![]);
        to_any_card(&mut a);
        assert!(brief_rows(&a).1.starts_with("say \"Yes, go ahead\""));
    }

    #[test]
    fn what_the_session_said_alone_takes_no_lean_away() {
        use pooltime_plugin::Peek;
        let mut a = loose_card(vec![], Some("2 background shells"), 120);
        a.assistant_card_peek(
            1,
            Some(Peek {
                said: vec!["The stack is done: all 11 tickets are merged and deployed.".into()],
                transcript: true,
                ..Peek::default()
            }),
        );
        let (_, lean, _) = brief_rows(&a);
        assert!(
            lean.starts_with(
                "say \"Stop what you left running, unless something still needs it.\""
            ),
            "{lean}"
        );
    }

    #[test]
    fn leave_it_says_why() {
        let a = loose_card(vec![], Some("1 monitor"), 12);
        let (_, lean, why) = brief_rows(&a);
        assert!(lean.starts_with("do Leave it."), "{lean}");
        assert_eq!(
            why,
            "It stopped 12m ago and its monitor is still working. A rule of thumb: at watch I \
             haven't read it."
        );
    }

    #[test]
    fn more_has_no_blank_line_without_what_the_session_said() {
        let a = card_app();
        let lines = lines_of(&a, 120, 60);
        let more = row_with(&lines, "── more");
        assert!(!lines[more + 1].trim().is_empty(), "{lines:#?}");
    }

    #[test]
    fn a_reason_has_its_own_label() {
        let item = card_item(1, "would_hold", |v| {
            v["reason"] = json!("Going public is always yours.");
        });
        let mut a = card_app_with(vec![item], vec![], vec![]);
        to_card(&mut a);
        row_with(
            &lines_of(&a, 140, 60),
            " Yours       Going public is always yours.",
        );
    }

    #[test]
    fn more_marks_sit_at_the_cards_right_edge_on_a_wide_screen() {
        let a = plan_card(plan_item(1, "held", "watch", |_| {}));
        let lines = lines_of(&a, 200, 20);
        let more = row_with(&lines, "↓ more");
        let at = lines[more].find("↓ more").unwrap();
        // The card is 120 wide: the mark ends a column inside it, as its right-hand keys do.
        assert_eq!(
            lines[more][..at].chars().count() + "↓ more".chars().count(),
            119
        );
    }
}

#[test]
fn the_cursor_follows_a_session_listed_under_a_new_id() {
    // An older agent reports a resumed session under a new id once a reply wakes it: the cursor
    // (and the peek) stay on it instead of moving to a neighbour.
    let mut app = App::new(None);
    let mut snap = fleet();
    app.set_snapshot(snap.clone());
    let id = "laptop-api refactor";
    app.select(&RowId::session(id));
    app.peek = true;
    let s = snap
        .sessions
        .iter_mut()
        .find(|s| s.info.session_id == id)
        .unwrap();
    s.info.session_id = "laptop-api refactor-resumed".into();
    app.set_snapshot(snap.clone());
    assert_eq!(
        app.selected_session().map(|s| s.info.session_id.as_str()),
        Some("laptop-api refactor-resumed")
    );
    assert!(app.peek);
    // Gone for good, with the same job on another machine (a different session): the cursor
    // moves to a neighbour, not to that one.
    snap.sessions.retain(|s| s.info.job_id != "api refactor");
    let mut decoy = sess("mini-1", "api refactor", SessionState::Failed, 60, "");
    decoy.info.session_id = "mini-1-decoy".into();
    snap.sessions.push(decoy);
    app.set_snapshot(snap);
    let now = app.selected_session().map(|s| s.info.session_id.clone());
    assert!(now.is_some());
    assert_ne!(now.as_deref(), Some("mini-1-decoy"));
    assert_ne!(now.as_deref(), Some("laptop-api refactor-resumed"));
}

#[test]
fn the_helper_is_found_again_after_an_upgrade_replaced_it() {
    use std::path::{Path, PathBuf};
    let there = |p: &Path| p == Path::new("/opt/bin/pooltime");
    let nothing = |_: &Path| false;
    // Not replaced: as it is.
    assert_eq!(
        super::live_exe(PathBuf::from("/opt/bin/pooltime"), nothing),
        Some(PathBuf::from("/opt/bin/pooltime"))
    );
    // Linux names a replaced binary "<path> (deleted)": the new one at the path is the helper.
    assert_eq!(
        super::live_exe(PathBuf::from("/opt/bin/pooltime (deleted)"), there),
        Some(PathBuf::from("/opt/bin/pooltime"))
    );
    // Removed and not replaced: no helper (the view opens over ssh).
    assert_eq!(
        super::live_exe(PathBuf::from("/opt/bin/pooltime (deleted)"), nothing),
        None
    );
}

/// The fleet with moves on: the server and laptop, mini-1 and mini-2 (remote, profile
/// `default`) can move; mini-3 serves another profile.
fn movable() -> App {
    use crate::fleet::proto::{server_capability, MachineLocation, ProfileInfo};
    let mut snap = fleet();
    snap.server_capabilities = vec![server_capability::MOVE.into()];
    let profile = |id: &str| ProfileInfo {
        id: id.into(),
        label: id.into(),
        ..Default::default()
    };
    let mut mini2 = machine("mini-2", "mini-2.local", true);
    mini2.profiles = vec![profile("default")];
    let mut mini3 = machine("mini-3", "mini-3.local", true);
    mini3.profiles = vec![profile("work")];
    snap.machines.push(mini2);
    snap.machines.push(mini3);
    for m in &mut snap.machines {
        m.capabilities = vec!["dispatch".into(), "move".into()];
        if m.profiles.is_empty() {
            m.profiles = vec![profile("default")];
        }
    }
    snap.machines[0].location = Some(MachineLocation::Local);
    for s in &mut snap.sessions {
        s.info.profile = Some("default".into());
        s.info.cwd = "/r/app".into();
    }
    let mut a = App::new(Some("laptop".into()));
    a.connected = true;
    a.local_cc = Some("2.1.333 (Claude Code)".into());
    a.set_snapshot(snap);
    a
}

fn ctrl_g(a: &mut App) -> super::app::Action {
    a.handle_key(
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
        Instant::now(),
    )
}

fn moving(to: &str, step: crate::fleet::proto::MoveStep) -> crate::fleet::proto::Moving {
    crate::fleet::proto::Moving {
        move_id: "m0123456789abcdef".into(),
        to: to.into(),
        from: "laptop".into(),
        step,
        detail: None,
        error: None,
        started_at: "2026-12-19T10:00:00Z".into(),
    }
}

#[test]
fn ctrl_g_opens_move_picker_without_own_machine() {
    let mut a = movable();
    a.select(&RowId::session("laptop-api refactor"));
    assert!(screen(&a, 120, 30).contains("ctrl+g"), "the hint names it");
    // The help keeps every key and adds the move key on a row of its own.
    a.help = true;
    let help = screen(&a, 120, 30);
    assert!(
        help.contains("? to close") && help.contains("ctrl+g to move"),
        "{help}"
    );
    a.help = false;
    ctrl_g(&mut a);
    let pick = a.move_pick.as_ref().expect("the picker is open");
    let labels: Vec<&str> = pick.choices.iter().map(|c| c.label.as_str()).collect();
    // Not laptop (its own), not mini-04 (offline), not mini-3 (another profile).
    assert_eq!(labels, ["@remote", "@local", "mini-1", "mini-2"]);
    let shown = screen(&a, 120, 30);
    assert!(shown.contains("❯ @remote"), "{shown}");
    assert!(shown.contains("mini-2"), "{shown}");
    assert!(shown.contains("busy"), "placement line: {shown}");
    assert!(shown.contains("esc to cancel"), "{shown}");
    // Esc closes it, nothing sent.
    let esc = a.handle_key(
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        Instant::now(),
    );
    assert_eq!(esc, super::app::Action::None);
    assert!(a.move_pick.is_none());

    // An older server can't move: no hint, and the key says so.
    let mut old = movable();
    old.snap.server_capabilities.clear();
    old.select(&RowId::session("laptop-api refactor"));
    ctrl_g(&mut old);
    assert!(old.move_pick.is_none());
    assert!(!screen(&old, 120, 30).contains("ctrl+g to move"));
    old.help = true;
    assert!(!screen(&old, 120, 30).contains("ctrl+g to move"));
}

#[test]
fn picker_choice_sends_move() {
    use super::app::Action;
    let mut a = movable();
    a.select(&RowId::session("laptop-api refactor"));
    ctrl_g(&mut a);
    let now = Instant::now();
    a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), now);
    a.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), now);
    match a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now) {
        Action::Move { session, to } => {
            assert_eq!(session.info.session_id, "laptop-api refactor");
            assert_eq!(to, "mini-1");
        }
        other => panic!("not a move: {other:?}"),
    }
    assert!(a.move_pick.is_none());
    // `@remote` goes as the word, for the server to place.
    ctrl_g(&mut a);
    match a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now) {
        Action::Move { to, .. } => assert_eq!(to, "@remote"),
        other => panic!("not a move: {other:?}"),
    }
}

#[test]
fn moving_row_shows_step() {
    use crate::fleet::proto::MoveStep;
    let rgb = |r, g, b| Color::Rgb(r, g, b);
    let mut a = movable();
    let mut snap = a.snap.clone();
    let at = |snap: &Snapshot, name: &str| {
        snap.sessions
            .iter()
            .position(|s| s.info.name == name)
            .unwrap()
    };
    let i = at(&snap, "api refactor");
    snap.sessions[i].info.moving = Some(moving("mini-1", MoveStep::Packing));
    let i = at(&snap, "flaky test hunt");
    let mut failed = moving("mini-2", MoveStep::Aborted);
    failed.error = Some("the pack is too big".into());
    snap.sessions[i].info.moving = Some(failed);
    let i = at(&snap, "Docs: tidy README");
    let mut warned = moving("mini-1", MoveStep::Done);
    warned.detail = Some("schedule not restored".into());
    snap.sessions[i].info.moving = Some(warned);
    let i = at(&snap, "mac studio speedup");
    let mut cloning = moving("mini-2", MoveStep::Cloning);
    cloning.from = "mini-1".into();
    cloning.detail = Some("fetching 40%".into());
    snap.sessions[i].info.moving = Some(cloning);
    a.set_snapshot(snap);
    let shown = screen(&a, 120, 30);
    assert!(shown.contains("moving → mini-1 · packing"), "{shown}");
    assert!(
        shown.contains("moving → mini-2 · cloning · fetching 40%"),
        "{shown}"
    );
    assert!(
        shown.contains("move failed: the pack is too big"),
        "{shown}"
    );
    assert!(
        shown.contains("moved from laptop · schedule not restored"),
        "{shown}"
    );
    let buf = rendered(&a, 120, 30);
    let (x, y) = find(&buf, "move failed");
    assert_eq!(buf[(x, y)].fg, rgb(0xe5, 0x53, 0x4b), "error in red");
    let (x, y) = find(&buf, "moved from laptop");
    assert_eq!(buf[(x, y)].fg, rgb(0xff, 0xc1, 0x07), "warning in amber");
    let (x, y) = find(&buf, "moving → mini-2");
    assert_eq!(
        buf[(x, y)].fg,
        rgb(0xb1, 0xb9, 0xf9),
        "progress under way is busy, not a warning"
    );
}

/// `api refactor` (on the laptop, this machine) with `m` as its move, held by `machine`.
fn with_move(a: &mut App, machine: &str, m: Option<crate::fleet::proto::Moving>) {
    let mut snap = a.snap.clone();
    let s = snap
        .sessions
        .iter_mut()
        .find(|s| s.info.session_id == "laptop-api refactor")
        .unwrap();
    s.machine = machine.into();
    s.info.moving = m;
    a.set_snapshot(snap);
}

fn listed(a: &App, id: &str) -> FleetSession {
    a.snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == id)
        .unwrap()
        .clone()
}

#[test]
fn machine_column_shows_both_ends_while_moving() {
    use crate::fleet::proto::MoveStep;
    let mut a = movable();
    let mut m = moving("mini-1", MoveStep::Downloading);
    m.detail = Some("40% (20/50 MiB)".into());
    with_move(&mut a, "laptop", Some(m));
    let shown = screen(&a, 140, 30);
    let row = shown.lines().find(|l| l.contains("api refactor")).unwrap();
    assert!(row.contains("laptop → mini-1"), "{row}");
    assert!(
        row.contains("moving → mini-1 · downloading · 40% (20/50 MiB)"),
        "{row}"
    );
    // Landed: just the machine it is on.
    with_move(&mut a, "mini-1", Some(moving("mini-1", MoveStep::Running)));
    let shown = screen(&a, 140, 30);
    let row = shown.lines().find(|l| l.contains("api refactor")).unwrap();
    assert!(!row.contains("laptop →"), "{row}");
    assert!(row.contains("moved from laptop"), "{row}");
    assert!(row.trim_end().contains("mini-1"), "{row}");
}

#[test]
fn opening_a_moving_session_waits_and_opens_it_on_its_new_machine() {
    use super::app::Action;
    use crate::fleet::proto::MoveStep;
    let mut a = movable();
    with_move(&mut a, "laptop", Some(moving("mini-1", MoveStep::Packing)));
    a.select(&RowId::session("laptop-api refactor"));
    let now = Instant::now();
    // Not opened on this machine (it runs `claude attach` here otherwise).
    assert_eq!(
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now),
        Action::None
    );
    let text = a.status_now(now).expect("says why").text.clone();
    assert_eq!(
        text,
        "api refactor is moving to mini-1 · packing: opens there once it is running · esc stops waiting"
    );
    assert!(a.take_pending_attach(now).is_none());
    // The status follows the move.
    let mut m = moving("mini-1", MoveStep::Downloading);
    m.detail = Some("40%".into());
    with_move(&mut a, "laptop", Some(m));
    assert!(a.take_pending_attach(now).is_none());
    let text = a.status_now(now).unwrap().text.clone();
    assert!(text.contains("· downloading · 40%: opens there"), "{text}");
    // Committed, not running yet: still waiting (a long move has no time limit).
    let later = now + super::app::WAIT_OPEN_FOR * 2;
    with_move(&mut a, "mini-1", Some(moving("mini-1", MoveStep::Resuming)));
    assert!(a.take_pending_attach(later).is_none());
    // Running on mini-1: opened there, once.
    with_move(&mut a, "mini-1", Some(moving("mini-1", MoveStep::Running)));
    let opened = a
        .take_pending_attach(later)
        .expect("opened on its new machine");
    assert_eq!(opened.machine, "mini-1");
    assert_eq!(opened.info.session_id, "laptop-api refactor");
    assert!(a.take_pending_attach(later).is_none(), "once");
    assert!(a.status_now(later + Duration::from_secs(60)).is_none());
}

#[test]
fn a_stale_open_of_a_moving_session_waits_too() {
    use crate::fleet::proto::MoveStep;
    let mut a = movable();
    let stale = listed(&a, "laptop-api refactor");
    with_move(
        &mut a,
        "laptop",
        Some(moving("mini-1", MoveStep::WindingDown)),
    );
    let now = Instant::now();
    assert!(a.wait_if_moving(&stale, now));
    assert!(a.status_now(now).unwrap().text.contains("winding down"));
    // Not moving: opened as usual.
    assert!(!a.wait_if_moving(&listed(&a, "laptop-SSE:RVRoutes"), now));
}

#[test]
fn esc_stops_waiting_for_a_moving_session() {
    use crate::fleet::proto::MoveStep;
    let mut a = movable();
    with_move(
        &mut a,
        "laptop",
        Some(moving("mini-1", MoveStep::Uploading)),
    );
    a.select(&RowId::session("laptop-api refactor"));
    let now = Instant::now();
    a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now);
    a.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), now);
    assert_eq!(a.status_now(now).unwrap().text, "stopped waiting for it");
    with_move(&mut a, "mini-1", Some(moving("mini-1", MoveStep::Running)));
    assert!(a.take_pending_attach(now).is_none());
}

#[test]
fn an_aborted_move_opens_the_session_where_it_is_or_says_why() {
    use crate::fleet::proto::MoveStep;
    let now = Instant::now();
    let mut a = movable();
    with_move(&mut a, "laptop", Some(moving("mini-1", MoveStep::Cloning)));
    a.select(&RowId::session("laptop-api refactor"));
    a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now);
    with_move(&mut a, "laptop", Some(moving("mini-1", MoveStep::Aborted)));
    let opened = a.take_pending_attach(now).expect("running: opened here");
    assert_eq!(opened.machine, "laptop");

    // Failed, and the session is stopped: not opened, the status says why.
    let mut a = movable();
    with_move(&mut a, "laptop", Some(moving("mini-1", MoveStep::Cloning)));
    a.select(&RowId::session("laptop-api refactor"));
    a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now);
    let mut failed = moving("mini-1", MoveStep::Failed);
    failed.error = Some("the clone failed".into());
    let mut snap = a.snap.clone();
    let s = snap
        .sessions
        .iter_mut()
        .find(|s| s.info.session_id == "laptop-api refactor")
        .unwrap();
    s.info.state = SessionState::Stopped;
    s.info.moving = Some(failed);
    a.set_snapshot(snap);
    assert!(a.take_pending_attach(now).is_none());
    let st = a.status_now(now).unwrap();
    assert!(st.error);
    assert_eq!(st.text, "the move of api refactor failed: the clone failed");
}

#[test]
fn a_move_that_closes_an_open_session_waits_to_reopen_it() {
    use crate::fleet::proto::MoveStep;
    let now = Instant::now();
    // The move shows already when the attach ends.
    let mut a = movable();
    with_move(
        &mut a,
        "laptop",
        Some(moving("mini-1", MoveStep::WindingDown)),
    );
    a.attach_ended(&listed(&a, "laptop-api refactor"), now);
    assert!(a
        .status_now(now)
        .unwrap()
        .text
        .contains("is moving to mini-1"));
    with_move(&mut a, "mini-1", Some(moving("mini-1", MoveStep::Running)));
    assert_eq!(a.take_pending_attach(now).unwrap().machine, "mini-1");

    // It shows in the next snapshot, a moment later.
    let mut a = movable();
    a.attach_ended(&listed(&a, "laptop-api refactor"), now);
    assert!(a.take_pending_attach(now).is_none());
    assert!(a.status_now(now).is_none(), "left as usual");
    with_move(&mut a, "laptop", Some(moving("mini-1", MoveStep::Stopping)));
    let soon = now + Duration::from_secs(3);
    assert!(a.take_pending_attach(soon).is_none());
    assert!(a
        .status_now(soon)
        .unwrap()
        .text
        .contains("is moving to mini-1"));

    // Long after leaving, a move is not a reason to open it.
    let mut a = movable();
    a.attach_ended(&listed(&a, "laptop-api refactor"), now);
    with_move(&mut a, "laptop", Some(moving("mini-1", MoveStep::Stopping)));
    let late = now + super::app::LEFT_INTO_MOVE + Duration::from_secs(1);
    assert!(a.take_pending_attach(late).is_none());
    assert!(a.status_now(late).is_none());
    with_move(&mut a, "mini-1", Some(moving("mini-1", MoveStep::Running)));
    assert!(a.take_pending_attach(late).is_none());
}

#[test]
fn ctrl_g_on_moving_session_offers_abort() {
    use super::app::Action;
    use crate::fleet::proto::MoveStep;
    let mut a = movable();
    let mut snap = a.snap.clone();
    let i = snap
        .sessions
        .iter()
        .position(|s| s.info.name == "api refactor")
        .unwrap();
    snap.sessions[i].info.moving = Some(moving("mini-1", MoveStep::Uploading));
    a.set_snapshot(snap.clone());
    a.select(&RowId::session("laptop-api refactor"));
    ctrl_g(&mut a);
    let labels: Vec<&str> = a
        .move_pick
        .as_ref()
        .unwrap()
        .choices
        .iter()
        .map(|c| c.label.as_str())
        .collect();
    assert_eq!(labels, ["abort move"]);
    assert!(screen(&a, 120, 30).contains("abort move"));
    let now = Instant::now();
    match a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now) {
        Action::AbortMove { session, move_id } => {
            assert_eq!(session.info.session_id, "laptop-api refactor");
            assert_eq!(move_id, "m0123456789abcdef");
        }
        other => panic!("not an abort: {other:?}"),
    }
    // Once committed it can't be aborted: no picker, the status says why.
    snap.sessions[i].info.moving = Some(moving("mini-1", MoveStep::Resuming));
    a.set_snapshot(snap.clone());
    ctrl_g(&mut a);
    assert!(a.move_pick.is_none());
    assert!(screen(&a, 120, 30).contains("already moved"));
    // A move that ended offers a new one.
    snap.sessions[i].info.moving = Some(moving("mini-1", MoveStep::Aborted));
    a.set_snapshot(snap);
    ctrl_g(&mut a);
    assert_eq!(a.move_pick.as_ref().unwrap().choices[0].label, "@remote");
}

#[test]
fn a_session_of_an_offline_machine_shows_under_offline_with_its_machine_and_since_when() {
    let mut snap = fleet();
    let mut gone = sess("mini-04", "slack watcher", SessionState::Working, 3600, "");
    gone.offline_since = Some(NOW - 2 * 3600 * 1000);
    snap.offline_sessions = vec![gone];
    let mut a = App::new(None);
    a.set_snapshot(snap);
    let text = screen(&a, 120, 30);
    let offline = text.find("Offline").expect("an Offline group");
    let row = text.find("slack watcher").expect("its row");
    assert!(offline < row, "{text}");
    assert!(text.contains("mini-04 offline for 2h"), "{text}");
    // The header counts only live sessions.
    assert!(text.contains("2 working"), "{text}");
}

/// On the offline machine itself nothing on screen calls it offline, and what to run fits.
#[test]
fn the_machine_the_view_runs_on_is_not_listed_as_offline() {
    let mut snap = fleet();
    snap.machines = vec![machine("mini-04", "mini-04.local", false)];
    snap.sessions.clear();
    let mut gone = sess("mini-04", "slack watcher", SessionState::Working, 3600, "");
    gone.offline_since = Some(NOW - 2 * 3600 * 1000);
    snap.offline_sessions = vec![gone];
    for (local, own) in [(Some("mini-04"), true), (None, false)] {
        let mut a = App::new(local.map(str::to_owned));
        a.set_snapshot(snap.clone());
        for w in [80, 120] {
            let text = screen(&a, w, 30);
            assert_eq!(text.contains("mini-04 offline"), !own, "{text}");
            assert_eq!(text.contains("run pooltime agent doctor"), own, "{text}");
            assert_eq!(text.contains("agent not connected for 2h"), own, "{text}");
        }
        let page: String = super::machines::machine_lines(&a, 80, NOW)
            .iter()
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(page.contains("agent not connected"), own, "{page}");
        assert_eq!(page.contains("offline"), !own, "{page}");
    }
}

#[test]
fn nothing_is_sent_to_a_session_whose_machine_is_offline() {
    use super::app::Action;
    let mut a = App::new(None);
    let mut s = sess("mini-04", "slack watcher", SessionState::Working, 60, "");
    assert!(matches!(
        super::refuse_offline(Action::Stop(s.clone()), &a),
        Ok(Action::Stop(_))
    ));
    s.offline_since = Some(NOW);
    let why = super::refuse_offline(Action::Stop(s.clone()), &a).unwrap_err();
    assert!(why.starts_with("mini-04 is offline"), "{why}");
    a = App::new(Some("mini-04".into()));
    let why = super::refuse_offline(Action::Reply(s, "hi".into(), vec![]), &a).unwrap_err();
    assert!(why.starts_with("this machine's agent is not"), "{why}");
}

#[test]
fn a_session_whose_machine_is_offline_can_be_removed_with_a_server_that_does_it_later() {
    use super::app::Action;
    let mut a = App::new(None);
    let mut s = sess("mini-04", "slack watcher", SessionState::Done, 60, "");
    s.offline_since = Some(NOW);
    let why = super::refuse_offline(Action::Remove(vec![s.clone()]), &a).unwrap_err();
    assert!(why.starts_with("mini-04 is offline"), "{why}");
    let mut snap = fleet();
    snap.server_capabilities = vec!["remove_away".into()];
    a.set_snapshot(snap);
    assert!(super::refuse_offline(Action::Remove(vec![s.clone()]), &a).is_ok());
    // The first ctrl+x has nothing to stop there; the second removes.
    s.info.status = Some(crate::fleet::proto::SessionStatus::Busy);
    let mut snap = fleet();
    snap.sessions.clear();
    snap.server_capabilities = vec!["remove_away".into()];
    snap.offline_sessions = vec![s];
    let mut a = App::new(None);
    a.set_snapshot(snap);
    let now = std::time::Instant::now();
    let x = || crossterm::event::KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    a.handle_key(KeyEvent::from(KeyCode::Down), now);
    assert!(matches!(a.handle_key(x(), now), Action::None));
    assert!(matches!(a.handle_key(x(), now), Action::Remove(v) if v.len() == 1));
}

#[test]
fn the_hint_line_shows_a_new_folder_before_enter() {
    let mut a = app();
    let mut snap = fleet();
    snap.server_capabilities = vec![crate::fleet::proto::server_capability::HOME_FOLDER.into()];
    let m = snap
        .machines
        .iter_mut()
        .find(|m| m.name == "mini-1")
        .unwrap();
    m.capabilities
        .push(crate::fleet::proto::capability::HOME_FOLDER.into());
    // Two repos and none named: a new folder.
    m.repos.push(Repo {
        name: "web".into(),
        path: "/r/web".into(),
        project: None,
    });
    a.set_snapshot(snap);
    for c in "@mini-1 sketch an idea".chars() {
        a.handle_key(
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            Instant::now(),
        );
    }
    let shown = screen(&a, 120, 30);
    let hint = shown.lines().last().unwrap();
    assert!(
        hint.ends_with("on mini-1 (@mention) in a new folder (@home) · ctrl+o"),
        "{hint}"
    );
}

#[test]
fn a_passing_pointer_is_not_input() {
    use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 3,
            row: 4,
            modifiers: KeyModifiers::NONE,
        })
    };
    assert!(!super::is_input(&mouse(MouseEventKind::Moved)));
    assert!(super::is_input(&mouse(MouseEventKind::Down(
        MouseButton::Left
    ))));
    assert!(super::is_input(&mouse(MouseEventKind::Drag(
        MouseButton::Left
    ))));
    assert!(super::is_input(&mouse(MouseEventKind::ScrollDown)));
    assert!(super::is_input(&Event::Key(KeyEvent::new(
        KeyCode::Char('j'),
        KeyModifiers::NONE
    ))));
    assert!(!super::is_input(&Event::FocusGained));
}

/// `mini-1`'s update to 1.71.0 failed (or it never came back), and two machines wait.
fn with_failed_update(offline: bool) -> Snapshot {
    use crate::fleet::proto::{RolloutStatus, UpdateProblem, OFFLINE_SINCE_UPDATE};
    let mut snap = fleet();
    snap.machines.push(machine("mini-2", "mini-2.local", true));
    for m in &mut snap.machines {
        m.pooltime_version = Some("1.70.0".into());
        m.cc_version = Some("2.1.333".into());
        m.load.cores = 10;
    }
    let m = snap.machines.iter_mut().find(|m| m.name == "mini-1");
    m.unwrap().online = !offline;
    let why = "1.71.0 did not work here: the fleet server took no report from it for 3 minutes; \
               still on 1.70.0";
    let r = RolloutStatus {
        target: "1.71.0".into(),
        stopped: Some("mini-1".into()),
        why: Some(if offline { OFFLINE_SINCE_UPDATE } else { why }.into()),
        away: offline,
        ..Default::default()
    };
    let waiting = vec!["laptop".into(), "mini-2".into()];
    snap.update_problem = UpdateProblem::of(&r, &snap.machines, waiting);
    snap
}

fn machines_page(a: &App, width: usize) -> Vec<String> {
    let lines = super::machines::machine_lines(a, width, NOW);
    lines.iter().map(|l| l.to_string()).collect()
}

#[test]
fn a_failed_update_is_said_once_with_what_to_do() {
    let line = |a: &App, w: u16, has: &str| {
        let s = screen(a, w, 30);
        let l: Vec<&str> = s.lines().filter(|l| l.contains(has)).collect();
        assert_eq!(l.len(), 1, "{s}");
        l[0].trim().to_owned()
    };
    let mut a = app();
    a.set_snapshot(with_failed_update(false));
    assert_eq!(
        line(&a, 120, "mini-1:"),
        "mini-1: update to 1.71.0 failed, still on 1.70.0 · 2 other machines wait · run pooltime \
         fleet update to try again"
    );
    assert_eq!(
        line(&a, 80, "mini-1:"),
        "mini-1: update to 1.71.0 failed, still on 1.70.0 · run pooltime fleet update"
    );
    assert_eq!(
        line(&a, 62, "mini-1:"),
        "mini-1: update to 1.71.0 failed · run pooltime fleet update"
    );
    assert!(line(&a, 60, "failed").contains("…: update to 1.71.0 failed · run"));
    let page = machines_page(&a, 120).join("\n");
    assert!(
        page.contains("update to 1.71.0 failed, still on 1.70.0"),
        "{page}"
    );
    let why = "    the fleet server took no report from it for 3 minutes\n    2 other machines \
               wait · run pooltime fleet update to try again";
    assert!(page.contains(why), "{page}");
    assert_eq!(
        page.matches("waits for mini-1 to update").count(),
        2,
        "{page}"
    );
    // It went away in its update: one line says both.
    a.set_snapshot(with_failed_update(true));
    for w in [80, 120] {
        assert!(!screen(&a, w, 30).contains("mini-1 offline"));
    }
    assert_eq!(
        line(&a, 80, "mini-1:"),
        "mini-1: offline since its update to 1.71.0 · run pooltime agent doctor on it"
    );
    let page = machines_page(&a, 80).join("\n");
    assert!(
        page.contains("offline since its update to 1.71.0"),
        "{page}"
    );
    let next = "check that it is on, then run pooltime agent doctor on it";
    assert!(page.contains(next), "{page}");
    // The view's own machine.
    let mut own = App::new(Some("mini-1".into()));
    own.connected = true;
    own.set_snapshot(with_failed_update(true));
    for w in [80, 120] {
        let l = line(&own, w, "since its update");
        assert!(l.ends_with("1.71.0 · run pooltime agent doctor"), "{l}");
    }
}

/// The screens of a failed update as text, to look at: `cargo test failed_update_pictures --
/// --ignored --nocapture`.
#[test]
#[ignore]
fn failed_update_pictures() {
    for offline in [false, true] {
        let mut a = app();
        a.set_snapshot(with_failed_update(offline));
        for w in [120, 80] {
            println!("== list {offline} {w}\n{}", screen(&a, w, 16));
            println!(
                "== machines {offline} {w}\n{}",
                machines_page(&a, w.into()).join("\n")
            );
        }
    }
}

#[test]
fn the_machines_screen_shows_open_shells() {
    let mut a = app();
    let mut snap = a.snap.clone();
    snap.ssh_sessions = vec![crate::fleet::proto::SshSessionInfo {
        machine: "mini-1".into(),
        from: "machine laptop".into(),
        since_ms: NOW - 5 * 60_000,
    }];
    a.set_snapshot(snap);
    a.mode = super::model::ViewMode::Machines;
    let s = screen(&a, 120, 30);
    let lines: Vec<&str> = s.lines().collect();
    let mini = lines.iter().position(|l| l.contains("mini-1")).unwrap();
    let shell = lines
        .iter()
        .position(|l| l.contains("ssh from machine laptop · 5m"))
        .unwrap_or_else(|| panic!("{s}"));
    assert!(shell > mini, "{s}");
    // Only under the machine the shell is on.
    assert_eq!(s.matches("ssh from").count(), 1, "{s}");
}

/// One machine with `free` of its 1000 GB disk free, and what takes the rest.
fn with_disk(free: u64) -> App {
    use crate::fleet::proto::{Cleanup, DiskUse};
    let mut a = app();
    let mut snap = a.snap.clone();
    snap.machines.truncate(1);
    let m = &mut snap.machines[0];
    m.online = true;
    let r = &mut m.resources;
    r.worktrees.clear();
    r.disk_total_bytes = Some(1000 << 30);
    r.disk_free_bytes = Some(free << 30);
    let used = |name: &str, gb: u64, trimmed: bool| DiskUse {
        name: name.into(),
        bytes: gb << 30,
        trimmed,
    };
    r.disk_use = vec![
        used("Worktrees", 126, true),
        used("Gradle", 129, true),
        used("Android emulators", 29, false),
        used("Claude Code conversations", 20, false),
        used("Android SDK", 15, false),
        used("Rust", 2, false),
        used("Unused", 0, false),
    ];
    let gone = |path: &str, hours: u64, mb: u64| Cleanup {
        at: NOW - hours * 3_600_000,
        path: path.into(),
        bytes: mb << 20,
        reason: "5130 entries not written to for 3 days".into(),
    };
    r.cleaned = vec![
        gone("~/.gradle/caches/build-cache-1", 2, 21 << 10),
        gone("~/git/app/.claude/worktrees/fix-login", 5, 3174),
        gone("~/git/app/.claude/worktrees/old", 30, 9 << 10),
    ];
    a.set_snapshot(snap);
    a
}

#[test]
fn machines_say_what_takes_the_disk_under_half_free() {
    let page = machines_page(&with_disk(460), 130);
    let text = page.join("\n");
    assert!(page[0].contains("disk 460 GB free (46%)"), "{text}");
    let at = page.iter().position(|l| l.contains("pooltime clears"));
    let at = at.unwrap_or_else(|| panic!("{text}"));
    assert_eq!(
        page[at..at + 3],
        [
            "    pooltime clears  Gradle 129 GB · Worktrees 126 GB",
            "    pooltime keeps   Android emulators 29 GB · Claude Code conversations 20 GB · \
             Android SDK 15 GB · Rust 2 GB",
            "    cleaned 24 GB in 24h · build-cache-1 2h ago (21 GB, 5130 entries not written to \
             for 3 days)",
        ]
    );
    // Names that don't fit are added up, and the reason goes.
    let page = machines_page(&with_disk(460), 72);
    let text = page.join("\n");
    assert!(
        text.contains("keeps   Android emulators 29 GB · + 3 smaller 37 GB\n"),
        "{text}"
    );
    assert!(text.contains("build-cache-1 2h ago (21 GB)"), "{text}");
    assert!(page[at..].iter().all(|l| l.chars().count() <= 72), "{text}");
}

#[test]
fn sizes_round_once() {
    let gb = |v: f64| super::machines::short_bytes((v * f64::from(1 << 30)) as u64);
    assert_eq!(gb(15.46), "15 GB");
    assert_eq!(gb(3.1), "3.1 GB");
    assert_eq!(gb(5.0), "5 GB");
}

#[test]
fn a_half_free_disk_adds_no_lines_and_a_full_one_is_amber() {
    let text = machines_page(&with_disk(500), 130).join("\n");
    assert!(text.contains("disk 500 GB free"), "{text}");
    assert!(
        !text.contains('%') && !text.contains("pooltime clears"),
        "{text}"
    );
    assert!(text.contains("cleaned 24 GB in 24h"), "{text}");
    // Just under the limits never reads as the limit.
    let text = machines_page(&with_disk(499), 130).join("\n");
    assert!(text.contains("free (49%)"), "{text}");
    let text = machines_page(&with_disk(99), 130).join("\n");
    assert!(text.contains("disk 99 GB free (9%)"), "{text}");

    let color = |free: u64, has: &str| {
        let lines = super::machines::machine_lines(&with_disk(free), 130, NOW);
        let spans = lines.into_iter().flat_map(|l| l.spans);
        let of: Vec<_> = spans.filter(|s| s.content.contains(has)).collect();
        assert_eq!(of.len(), 1, "{has}");
        of[0].style.fg
    };
    assert_eq!(color(460, "GB free"), Some(super::ui::GREY));
    assert_eq!(color(460, "(46%)"), None);
    assert_eq!(color(460, "Android emulators"), Some(super::ui::GREY));
    assert_eq!(color(60, "GB free"), Some(super::ui::AMBER));
    assert_eq!(color(60, "Android emulators"), Some(super::ui::AMBER));
    assert_eq!(color(60, "Worktrees 126"), Some(super::ui::GREY));

    // Not measured yet, or an older agent.
    let mut a = with_disk(460);
    let mut snap = a.snap.clone();
    snap.machines[0].resources.disk_use.clear();
    a.set_snapshot(snap);
    let text = machines_page(&a, 130).join("\n");
    assert!(
        !text.contains("pooltime clears") && !text.contains("pooltime keeps"),
        "{text}"
    );
}

/// Two minis and a laptop: one busy, one on an agent too old to say, one offline.
fn machines_with_usage() -> super::app::App {
    use crate::fleet::proto::{Usage, UsageGroup};
    let mut a = app();
    let mut snap = a.snap.clone();
    let session = snap
        .sessions
        .iter()
        .find(|s| s.machine == "mini-1")
        .expect("a session on mini-1")
        .info
        .session_id
        .clone();
    let group = |kind: &str, detail: &str, cores: f64, gb: u64| UsageGroup {
        kind: kind.into(),
        detail: (!detail.is_empty()).then(|| detail.into()),
        project: Some("app".into()),
        worktree: Some("nav".into()),
        cores,
        mem_bytes: gb << 30,
        procs: 1,
        pid: 48211,
        age_secs: 2100,
        ..UsageGroup::default()
    };
    for m in &mut snap.machines {
        m.online = true;
        m.load.cores = 18;
        m.load.load1 = Some(4.0);
        m.load.mem_free = Some(0.5);
        m.resources.mem_total_bytes = Some(64 << 30);
        m.pooltime_version = Some("1.58.0".into());
        m.load.usage = None;
        if m.name == "mini-1" {
            m.load.load1 = Some(105.4);
            m.load.usage = Some(Usage {
                cores: 21.7,
                secs: 60,
                other_cores: 1.6,
                groups: vec![
                    UsageGroup {
                        session: Some(session.clone()),
                        warning: Some("draws on the CPU: started without -gpu host".into()),
                        ..group("emulator", "driver", 12.5, 2)
                    },
                    UsageGroup {
                        worktree: Some("b".into()),
                        ..group("gradle daemon", "", 3.0, 5)
                    },
                    group("gradle daemon", "", 1.5, 4),
                    UsageGroup {
                        session: Some("gone".into()),
                        left_behind: true,
                        ..group("emulator", "old", 0.1, 1)
                    },
                    group("zsh", "", 0.2, 0),
                    group("node", "", 0.1, 1),
                ],
            });
        }
    }
    a.set_snapshot(snap);
    a.mode = super::model::ViewMode::Machines;
    a
}

#[test]
fn the_machines_screen_says_what_uses_a_busy_machine() {
    let a = machines_with_usage();
    for width in [80, 120] {
        let s = screen(&a, width, 60);
        eprintln!("{s}");
        let at = |what: &str| {
            s.lines()
                .position(|l| l.contains(what))
                .unwrap_or_else(|| panic!("no {what:?} at {width}:\n{s}"))
        };
        assert!(
            s.contains("cpu 21.7/18 cores · load 105 · mem 32/64 GB"),
            "{s}"
        );
        assert!(at("by project  app 17.4 cores 13.0 GB") < at("emulator driver"));
        // The two daemons are one row, under the emulator that takes more.
        assert!(at("emulator driver") < at("gradle daemon ×2"));
        assert!(at("app · 2 worktrees") == at("gradle daemon ×2"));
        assert_eq!(at("draws on the CPU"), at("emulator driver") + 1);
        // Ten cores and more keep the columns and the age.
        let row = s.lines().nth(at("emulator driver")).unwrap();
        assert!(
            row.contains("    12.5 cores") && row.trim_end().ends_with(" 35m"),
            "{s}"
        );
        // Small, but left behind: shown, with what stops it.
        assert_eq!(at("no live session"), at("emulator old"));
        at("left behind in app · stop it: pooltime ssh mini-1 -- kill 48211");
        at("+ 2 smaller · 0.3 cores · 1.0 GB");
        at("1.6 cores           system and everything else");
        // The others can't say.
        at("what uses it is not reported by pooltime 1.58.0: update this machine");
        assert!(s.lines().all(|l| l.chars().count() <= width as usize));
    }
}

/// The commonest waste: a finished session's emulator. Its long name never hides that it is done.
#[test]
fn a_done_sessions_emulator_says_so_and_how_to_stop_it() {
    let mut a = machines_with_usage();
    let mut snap = a.snap.clone();
    let m = snap
        .machines
        .iter()
        .position(|m| m.name == "mini-1")
        .unwrap();
    let groups = &mut snap.machines[m].load.usage.as_mut().unwrap().groups;
    let id = groups[0].session.clone();
    // The same session started a daemon, which others use too, and a small shell.
    for g in groups.iter_mut().filter(|g| g.kind != "emulator") {
        g.session = id.clone();
    }
    for s in snap
        .sessions
        .iter_mut()
        .filter(|s| Some(&s.info.session_id) == id.as_ref())
    {
        s.info.name = "a session with quite a long name to cut".into();
        s.info.state = SessionState::Done;
        s.info.activity = None;
    }
    a.set_snapshot(snap);
    for width in [80, 120] {
        let s = screen(&a, width, 60);
        assert!(s.contains("… (done)"), "{s}");
        let stop = "its session is done · stop it: pooltime ssh mini-1 -- kill 48211";
        assert_eq!(s.matches(stop).count(), 1, "{s}");
    }
}

/// Several sessions may use one simulator: the row names one still at work, and how it is stopped
/// is never cut.
#[test]
fn a_simulator_says_who_uses_it_and_how_to_shut_it_down() {
    use crate::fleet::proto::UsageGroup;
    let device = "81124D84-ABB2-4158-8844-4BC3875B4860";
    let shown = |ids: &[&str], left_behind: bool, width: u16| {
        let mut a = machines_with_usage();
        let mut snap = a.snap.clone();
        let here = snap.sessions.iter().find(|s| s.machine == "mini-1");
        let mut s = here.unwrap().clone();
        for (id, state) in [
            ("live", SessionState::Working),
            ("done-1", SessionState::Done),
            ("done-2", SessionState::Done),
        ] {
            s.info.session_id = id.into();
            s.info.name = format!("web {id}");
            s.info.state = state;
            s.info.activity = None;
            snap.sessions.push(s.clone());
        }
        let m = snap.machines.iter_mut().find(|m| m.name == "mini-1");
        let groups = &mut m.unwrap().load.usage.as_mut().unwrap().groups;
        *groups = vec![UsageGroup {
            kind: "ios simulator".into(),
            detail: Some("iPhone 17".into()),
            device: Some(device.into()),
            session: ids.first().map(|s| (*s).to_owned()),
            shared_with: ids.iter().skip(1).map(|s| (*s).to_owned()).collect(),
            left_behind,
            cores: 1.0,
            mem_bytes: 3 << 30,
            procs: 200,
            ..UsageGroup::default()
        }];
        a.set_snapshot(snap);
        let s = screen(&a, width, 60);
        assert!(s.lines().all(|l| l.chars().count() <= width as usize));
        s
    };
    let stop = format!("xcrun simctl shutdown {device}");
    for width in [80, 100, 140] {
        let s = shown(&["done-1", "live"], false, width);
        assert!(s.contains("web live +1") && !s.contains(&stop), "{s}");
        let s = shown(&["done-1", "done-2"], false, width);
        assert!(s.contains("web done-1 +1 (done)"), "{s}");
        assert!(s.contains("its 2 sessions are done"), "{s}");
        assert!(s.contains(&stop), "{s}");
        // One nobody lists may be another profile's.
        let s = shown(&["done-1", "x"], false, width);
        assert!(s.contains("web done-1") && !s.contains(&stop), "{s}");
        let s = shown(&["x", "y"], true, width);
        assert!(s.contains("no live session") && s.contains(&stop), "{s}");
        let s = shown(&[], false, width);
        assert!(s.contains("no session known") && !s.contains(&stop), "{s}");
    }
}

#[test]
fn the_machines_screen_scrolls_to_its_end() {
    use crossterm::event::KeyCode;
    let mut a = machines_with_usage();
    let area = ratatui::layout::Rect::new(0, 0, 100, 20);
    let hit = crate::fleet::view::ui::hit(&a, area, Instant::now(), NOW);
    assert!(hit.machines_overflow > 0);
    a.set_machines_overflow(hit.machines_overflow);
    let top = screen(&a, 100, 20);
    assert!(top.contains(" more"), "{top}");
    assert!(top.contains("↑/↓ to scroll"), "{top}");
    let key = |a: &mut super::app::App, code| {
        press(a, code);
    };
    key(&mut a, KeyCode::Down);
    assert_eq!(a.machines_scroll, 1);
    key(&mut a, KeyCode::End);
    assert_eq!(a.machines_scroll, hit.machines_overflow);
    key(&mut a, KeyCode::Down);
    assert_eq!(a.machines_scroll, hit.machines_overflow);
    let end = screen(&a, 100, 20);
    assert!(!end.contains(" more"), "{end}");
    key(&mut a, KeyCode::Home);
    assert_eq!(a.machines_scroll, 0);
    // A taller terminal leaves nothing below.
    key(&mut a, KeyCode::End);
    a.set_machines_overflow(0);
    assert_eq!(a.machines_scroll, 0);
}

#[test]
fn an_offline_machine_is_one_line_and_a_new_one_is_measuring() {
    let mut a = machines_with_usage();
    let mut snap = a.snap.clone();
    let last = snap.machines.len() - 1;
    snap.machines[last].online = false;
    let name = snap.machines[last].name.clone();
    for m in &mut snap.machines[..last] {
        m.load.usage = Some(Default::default());
    }
    a.set_snapshot(snap);
    let s = screen(&a, 100, 60);
    assert!(s.contains("measuring what uses it…"), "{s}");
    let lines: Vec<&str> = s.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.contains(&name) && l.contains("offline"))
        .unwrap();
    assert!(lines[at + 1].trim().is_empty(), "{s}");
}

// ---- the assistant's settings, end to end: the view's keys, a real server, the fetch back ----

mod assistant_settings {
    use std::sync::Arc;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::config::{AssistantCfg, Level};
    use crate::fleet::proto::{MachineReport, ProfileInfo, PROTOCOL_VERSION, VERSION_HEADER};
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
    use crate::fleet::server::{FleetState, Settings};
    use crate::fleet::view::app::Action;
    use crate::fleet::view::assistant::Scope;
    use crate::fleet::view::client::{tests::at, Client, Field};
    use crate::fleet::view::model::{ProfileFilter, ViewMode};

    struct Server {
        _dir: tempfile::TempDir,
        state: Arc<FleetState>,
        base: String,
        token: String,
        view: Client,
    }

    fn token(state: &FleetState, role: Role, name: &str) -> String {
        let code = state
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                "https://fleet.example",
                CodeTrust::System,
            )
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        state.auth.redeem(&code).unwrap().0
    }

    /// A fleet server on loopback with the assistant on, and machine `m1` reporting `sessions`
    /// (profile, session id, project) through its own route.
    async fn serve(sessions: &[(&str, &str, &str)]) -> Server {
        let dir = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let settings = Settings {
            stale_after: Duration::from_secs(3600),
            assistant: AssistantCfg {
                enabled: true,
                ..AssistantCfg::default()
            },
            assistant_dir: Some(dir.path().join("assistant")),
            ..Settings::default()
        };
        let state = FleetState::new(auth, settings);
        let machine = token(&state, Role::Machine, "m1");
        let view = token(&state, Role::View, "laptop");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let router = crate::fleet::server::router(Arc::clone(&state));
        tokio::spawn(async move { axum::serve(listener, router).await });
        let profiles: Vec<ProfileInfo> = ["default", "claude-personal"]
            .iter()
            .map(|id| ProfileInfo {
                id: (*id).into(),
                label: (*id).into(),
                default: *id == "default",
                pooled: true,
                ..ProfileInfo::default()
            })
            .collect();
        let report = MachineReport {
            machine: "m1".into(),
            capabilities: ["peek", "reply", "judge", "stop"]
                .iter()
                .map(|c| c.to_string())
                .collect(),
            profiles,
            sessions: sessions
                .iter()
                .map(|(profile, id, project)| SessionInfo {
                    session_id: (*id).into(),
                    name: format!("{id} work"),
                    project: (*project).into(),
                    state: SessionState::Working,
                    profile: Some((*profile).into()),
                    ..SessionInfo::default()
                })
                .collect(),
            ..MachineReport::default()
        };
        let resp = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{base}/fleet/v1/report"))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&machine)
            .json(&report)
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_success(), "{}", resp.status());
        Server {
            _dir: dir,
            state,
            view: at(base.clone(), view.clone()),
            token: view,
            base,
        }
    }

    /// The fetch the view asks for, if any, as the event loop runs it.
    async fn fetch(app: &mut App, s: &Server) {
        if let Some(req) = app.assistant_wanted(Instant::now()) {
            let got = super::super::fetch_assistant(&s.view, req).await.unwrap();
            app.assistant_loaded(got);
        }
    }

    /// What the event loop does between keys: take the server's snapshot, then fetch.
    async fn refresh(app: &mut App, s: &Server) {
        app.set_snapshot(s.view.snapshot().await.unwrap());
        fetch(app, s).await;
    }

    /// What the event loop does with a settings action: the PUT, and its answer back to the
    /// view, as `mod.rs` does.
    async fn perform(app: &mut App, s: &Server, action: Action) {
        let Action::AssistantSetting { scope, level, care } = action else {
            panic!("not a setting: {action:?}");
        };
        let set = s
            .view
            .assistant_set(
                &scope,
                level.map_or(Field::Keep, Field::Set),
                care.map_or(Field::Keep, Field::Set),
            )
            .await;
        match set {
            // As the event loop does.
            Ok(answer) => {
                app.assistant_setting_said(&scope, level, care, &answer, Instant::now());
                app.assistant_setting_stored(&scope, level, care);
            }
            Err(e) => panic!("the PUT failed: {e:#}"),
        }
    }

    fn key(app: &mut App, code: KeyCode) -> Action {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
    }

    /// `c` or `l`, one step right, `enter`.
    fn pick(app: &mut App, c: char) -> Action {
        key(app, KeyCode::Char(c));
        key(app, KeyCode::Right);
        key(app, KeyCode::Enter)
    }

    /// The Assistant mode on the server's data under `filter`, the cursor on project `name`.
    async fn on_project(s: &Server, name: &str, filter: ProfileFilter) -> App {
        let mut app = App::new(Some("laptop".into()));
        app.old_assistant = true;
        app.connected = true;
        app.profile = filter;
        refresh(&mut app, s).await;
        app.mode = ViewMode::Assistant;
        refresh(&mut app, s).await;
        for _ in 0..20 {
            if screen(&app, 140, 40)
                .lines()
                .any(|l| l.contains('❯') && l.contains(name))
            {
                return app;
            }
            key(&mut app, KeyCode::Down);
        }
        panic!("no row for {name}:\n{}", screen(&app, 140, 40));
    }

    fn words(row: &str) -> Vec<&str> {
        row.split_whitespace().filter(|w| *w != "❯").collect()
    }

    /// Project `name`'s row as shown: its name and its level cell.
    fn row(app: &App, name: &str) -> [String; 2] {
        let text = screen(app, 140, 40);
        let row = text
            .lines()
            .find(|l| words(l).first() == Some(&name))
            .unwrap_or_else(|| panic!("no row for {name}:\n{text}"));
        // name, what it needs, sessions, level, wait: at least two spaces apart.
        let cells: Vec<&str> = row
            .split("  ")
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        [name.to_owned(), cells.last().unwrap().to_string()]
    }

    #[tokio::test]
    async fn a_level_and_a_care_set_from_the_picker_show_in_the_projects_row() {
        let s = serve(&[("default", "s1", "o/homelab"), ("default", "s2", "o/shop")]).await;
        let mut app = on_project(&s, "o/homelab", ProfileFilter::All).await;
        assert_eq!(row(&app, "o/homelab"), ["o/homelab", "watch"]);

        // watch → shadow: shown at once as the change until the server answers, then what it
        // did, and the level still after the server's snapshot and fetch.
        let set = pick(&mut app, 'l');
        assert_eq!(row(&app, "o/homelab"), ["o/homelab", "watch → shadow…"]);
        perform(&mut app, &s, set).await;
        assert_eq!(row(&app, "o/homelab"), ["o/homelab", "shadow"]);
        assert_eq!(
            app.assistant_said(),
            Some("o/homelab is now at shadow (was watch). It applies to what comes next.")
        );
        refresh(&mut app, &s).await;
        assert_eq!(row(&app, "o/homelab"), ["o/homelab", "shadow"]);

        // normal → relaxed, the same way (a care shows at once, with no arrow).
        let set = pick(&mut app, 'c');
        assert_eq!(row(&app, "o/homelab"), ["o/homelab", "shadow · relaxed"]);
        perform(&mut app, &s, set).await;
        refresh(&mut app, &s).await;
        assert_eq!(row(&app, "o/homelab"), ["o/homelab", "shadow · relaxed"]);
        // Nothing sent is left over: the rows are the server's.
        assert!(app.assistant_wanted(Instant::now()).is_none());
    }

    #[tokio::test]
    async fn a_stored_setting_is_fetched_without_waiting_for_a_snapshot() {
        let s = serve(&[("claude-personal", "s1", "o/homelab")]).await;
        let filter = ProfileFilter::Only("claude-personal".into());
        let mut app = on_project(&s, "o/homelab", filter).await;
        let set = pick(&mut app, 'c');
        perform(&mut app, &s, set).await;
        // The snapshot stream is slow or down: the brief's version the view has is the old one.
        // The PUT's answer alone gets the rows fetched again, and they show what was stored.
        fetch(&mut app, &s).await;
        assert_eq!(row(&app, "o/homelab"), ["o/homelab", "watch · relaxed"]);
        assert!(app.assistant_wanted(Instant::now()).is_none());
        let set = pick(&mut app, 'l');
        perform(&mut app, &s, set).await;
        fetch(&mut app, &s).await;
        assert_eq!(row(&app, "o/homelab"), ["o/homelab", "shadow · relaxed"]);
    }

    /// What the event loop does with a dismissal, and what comes back of it.
    async fn dismiss(s: &Server, action: Action) -> Option<super::super::Msg> {
        let (tx, rx) = std::sync::mpsc::channel();
        let rt = tokio::runtime::Handle::current();
        let sent = super::super::send_answer(&rt.into(), &s.view, &tx, (action, Vec::new()));
        // Quitting waits for it.
        sent.expect("sent").await.unwrap();
        rx.try_recv().ok()
    }

    #[tokio::test]
    async fn a_dismissed_flag_is_gone_from_the_server_and_a_refusal_is_said() {
        let s = serve(&[("default", "s1", "o/homelab")]).await;
        s.state.raise_flag("s1", "Plug in the disk", false).unwrap();
        let mut app = App::new(Some("laptop".into()));
        app.connected = true;
        refresh(&mut app, &s).await;
        let group = |app: &App| {
            let text = super::screen(app, 100, 30);
            ["Needs input", "Working"].map(|g| text.contains(g))
        };
        assert_eq!(group(&app), [true, false]);
        let now = Instant::now();
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), now);
        let action = app.held_due(now, true).pop().unwrap();
        let taken = |m| matches!(m, Some(super::super::Msg::Dismissed { error: None, .. }));
        assert!(taken(dismiss(&s, action.clone()).await));
        refresh(&mut app, &s).await;
        assert_eq!(group(&app), [false, true]);
        // One raised since is not the one it was for.
        s.state.raise_flag("s1", "Add the key", false).unwrap();
        assert!(taken(dismiss(&s, action.clone()).await));
        refresh(&mut app, &s).await;
        assert_eq!(group(&app), [true, false]);
        let Action::DismissFlag(mut gone) = action else {
            panic!("{action:?}")
        };
        gone.info.session_id = "s2".into();
        match dismiss(&s, Action::DismissFlag(gone)).await {
            Some(super::super::Msg::Dismissed {
                session_id,
                error: Some(why),
                ..
            }) => {
                assert_eq!(session_id, "s2");
                assert!(why.contains("no machine has that session"), "{why}");
            }
            _ => panic!("a refusal is said"),
        }
    }

    #[tokio::test]
    async fn a_setting_reaches_the_views_stream_as_a_newer_brief() {
        let s = serve(&[("default", "s1", "o/homelab")]).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let c = at(s.base.clone(), s.token.clone());
        let follower = tokio::spawn(async move {
            c.follow(|snap| {
                let _ = tx.send(snap);
            })
            .await
        });
        let first = rx.recv().await.unwrap().expect("a snapshot");
        let before = first.assistant.expect("the brief").version;
        let mut app = App::new(None);
        perform(
            &mut app,
            &s,
            Action::AssistantSetting {
                scope: Scope::Project {
                    profile: "default".into(),
                    project: "o/homelab".into(),
                },
                level: Some(Level::Shadow),
                care: None,
            },
        )
        .await;
        loop {
            let snap = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .expect("a newer snapshot in time")
                .unwrap();
            if snap
                .and_then(|s| s.assistant)
                .is_some_and(|b| b.version > before)
            {
                break;
            }
        }
        follower.abort();
    }
}

#[test]
fn the_automated_group_shows_folded_with_what_is_inside() {
    let mut a = app();
    let mut snap = a.snap.clone();
    snap.server_capabilities = vec!["automated".into()];
    let auto = |name: &str, state, text: &str| {
        let mut s = sess("mini-1", name, state, 600, text);
        s.info.automated = Some(Default::default());
        s
    };
    snap.sessions.extend([
        auto("item 1", SessionState::Blocked, "asked in the thread"),
        auto("item 2", SessionState::Working, "fixing"),
        auto("item 3", SessionState::Done, "fixed"),
    ]);
    a.set_snapshot(snap);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("Automated 3 · 1 waiting · 1 working · 1 completed"),
        "{text}"
    );
    assert!(text.contains(" · 3 automated"), "{text}");
    assert!(!text.contains("item 1"), "{text}");
    a.help = true;
    assert!(screen(&a, 120, 40).contains("opt+a to mark automated"));
    a.help = false;
    a.collapsed.clear();
    let open = screen(&a, 120, 40);
    assert!(
        open.contains("item 1") && open.contains("asked in the thread"),
        "{open}"
    );
}

/// A laptop at hand and two minis, one of them with a repo of its own, on a server that starts
/// sessions on remote machines.
fn remote_first() -> App {
    use crate::fleet::proto::{MachineLocation, StartOn};
    let repo = |name: &str| Repo {
        name: name.into(),
        path: format!("/r/{name}"),
        project: Some(format!("acme/{name}")),
    };
    let mut snap = fleet();
    snap.start_on = Some(StartOn::Remote);
    snap.machines.truncate(2);
    snap.machines[0].location = Some(MachineLocation::Local);
    snap.machines[0].repos = vec![repo("app"), repo("notes")];
    snap.machines[1].repos = vec![repo("app"), repo("web")];
    let mut two = snap.machines[1].clone();
    two.name = "mini-2".into();
    two.repos = vec![repo("app")];
    snap.machines.push(two);
    for m in &mut snap.machines {
        m.online = true;
        m.capabilities.push(capability::DISPATCH.into());
    }
    snap.sessions.clear();
    let mut a = app();
    a.set_snapshot(snap);
    a
}

fn typed(a: &mut App, text: &str) {
    a.input.clear();
    for c in text.chars() {
        a.handle_key(
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            Instant::now(),
        );
    }
}

fn press(a: &mut App, code: KeyCode) -> Action {
    a.handle_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
}

fn ctrl_o(a: &mut App) {
    let k = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
    a.handle_key(k, Instant::now());
}

/// Where the next session goes is said the same in the header, the hint and what is sent.
#[test]
fn every_place_a_new_session_can_go_is_said_before_enter() {
    use crate::fleet::proto::{MachineLocation, StartOn};
    struct Case {
        what: &'static str,
        set: fn(&mut crate::fleet::proto::Snapshot),
        place: Option<&'static str>,
        text: &'static str,
        header: &'static str,
        hint: &'static str,
        warning: Option<&'static str>,
        sent: Option<&'static str>,
    }
    let base = Case {
        what: "the default",
        set: |_| {},
        place: None,
        text: "fix it @app",
        header: "New sessions: @remote",
        hint: "on @remote → mini-1 in app",
        warning: None,
        sent: None,
    };
    let cases = [
        Case {
            what: "the laptop chosen by location",
            place: Some("@local"),
            header: "New sessions: @local (default @remote)",
            hint: "on @local → laptop in app",
            sent: Some("@local"),
            ..base
        },
        Case {
            what: "a machine chosen",
            place: Some("mini-2"),
            header: "New sessions: mini-2 (default @remote)",
            hint: "on mini-2 in app",
            sent: Some("mini-2"),
            ..base
        },
        Case {
            what: "a word typed wins over the choice",
            place: Some("mini-2"),
            text: "fix it @app @local",
            header: "New sessions: mini-2 (default @remote)",
            hint: "on @local → laptop in app",
            sent: Some("@local"),
            ..base
        },
        Case {
            what: "a machine typed",
            text: "fix it @app @laptop",
            hint: "on laptop (@mention) in app",
            sent: Some("laptop"),
            ..base
        },
        Case {
            what: "no remote online",
            set: |s| s.machines[1..].iter_mut().for_each(|m| m.online = false),
            header: "New sessions: @remote (none online)",
            hint: "on laptop (no remote online) in app",
            warning: Some("no remote machine is online: this starts on laptop"),
            ..base
        },
        Case {
            what: "no remote has the repo",
            text: "fix it @notes",
            hint: "on laptop (no remote can take it) in notes",
            warning: Some("no remote machine has notes or can clone it: this starts on laptop"),
            ..base
        },
        Case {
            what: "the choice lacks the repo",
            place: Some("mini-2"),
            text: "fix it @web",
            header: "New sessions: mini-2 (default @remote)",
            hint: "on @remote → mini-1 (mini-2 can't take it) in web",
            warning: Some("mini-2 doesn't have web: this starts on mini-1"),
            ..base
        },
        Case {
            what: "the location chosen lacks the repo",
            place: Some("@local"),
            text: "fix it @web",
            header: "New sessions: @local (default @remote)",
            hint: "on @remote → mini-1 (no local can take it) in web",
            warning: Some("no local machine has web or can clone it: this starts on mini-1"),
            ..base
        },
        Case {
            what: "the choice went offline",
            set: |s| s.machines[0].online = false,
            place: Some("@local"),
            header: "New sessions: @local (default @remote)",
            hint: "on @remote → mini-1 (no local online) in app",
            warning: Some("no local machine is online: this starts on mini-1"),
            ..base
        },
        Case {
            what: "the default is local",
            set: |s| s.start_on = Some(StartOn::Local),
            header: "New sessions: @local",
            hint: "on @local → laptop in app",
            ..base
        },
        Case {
            what: "the default is any",
            set: |s| s.start_on = Some(StartOn::Any),
            header: "New sessions: any machine",
            hint: "on any machine in app",
            ..base
        },
        Case {
            what: "an older server",
            set: |s| s.start_on = None,
            header: "New sessions: any machine",
            hint: "on any machine in app",
            ..base
        },
        Case {
            what: "every machine is local",
            set: |s| {
                for m in &mut s.machines {
                    m.location = Some(MachineLocation::Local);
                }
            },
            header: "New sessions: any machine",
            hint: "on any machine in app",
            ..base
        },
        base,
    ];
    for c in cases {
        let mut a = remote_first();
        let mut snap = a.snap.clone();
        (c.set)(&mut snap);
        a.set_snapshot(snap);
        a.place = c.place.map(str::to_owned);
        typed(&mut a, c.text);
        let shown = screen(&a, 150, 20);
        assert!(
            shown.lines().any(|l| l.ends_with(c.header)),
            "{}: {shown}",
            c.what
        );
        let last = shown.lines().last().unwrap();
        assert!(
            last.ends_with(&format!("{} · ctrl+o", c.hint)),
            "{}: {last}",
            c.what
        );
        assert_eq!(a.placement_warning().as_deref(), c.warning, "{}", c.what);
        if let Some(w) = c.warning {
            assert!(last.contains(w), "{}: {last}", c.what);
        }
        // Narrower, the line gives up detail, never overflows.
        for width in [80, 90, 100, 120] {
            let narrow = screen(&a, width, 20);
            let last = narrow.lines().last().unwrap();
            assert!(last.chars().count() <= width as usize, "{width}: {last}");
            if let Some(w) = c.warning {
                assert!(last.contains(w), "{} {width}: {last}", c.what);
            } else {
                assert!(last.ends_with(" · ctrl+o"), "{} {width}: {last}", c.what);
            }
        }
        match press(&mut a, KeyCode::Enter) {
            Action::Dispatch { machine, .. } => {
                assert_eq!(machine.as_deref(), c.sent, "{}", c.what)
            }
            other => panic!("{}: {other:?}", c.what),
        }
    }
}

#[test]
fn ctrl_o_picks_remote_local_or_a_machine() {
    let mut a = remote_first();
    typed(&mut a, "fix it @app");
    ctrl_o(&mut a);
    let (rows, at) = a.place_choices().unwrap();
    let labels: Vec<_> = rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["@remote", "@local", "laptop", "mini-1", "mini-2"]);
    assert_eq!(at, 0);
    let shown = screen(&a, 120, 24);
    for want in [
        "❯ @remote          fleet default · → mini-1 (least loaded remote machine · busy 2/8",
        "  @local           → laptop (least loaded local machine · busy 2/8",
        "  laptop           local · busy 2/8",
        "  mini-2           remote · busy 2/8",
        "new sessions: ↑/↓ to choose · enter to set · esc to cancel",
    ] {
        assert!(shown.contains(want), "{want}: {shown}");
    }
    // Esc changes nothing, and the typed task is still there.
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Esc);
    assert!(a.place_pick.is_none() && a.place.is_none());
    assert_eq!(a.input.text, "fix it @app");
    // ctrl+o again moves on, as it did when it cycled.
    ctrl_o(&mut a);
    ctrl_o(&mut a);
    press(&mut a, KeyCode::Enter);
    assert_eq!(a.place.as_deref(), Some("@local"));
    assert_eq!(
        a.status.as_ref().unwrap().text,
        "new sessions start on @local"
    );
    // It opens on the choice; a machine leaving doesn't move the row it is on.
    ctrl_o(&mut a);
    assert_eq!(a.place_choices().unwrap().1, 1);
    press(&mut a, KeyCode::Up);
    press(&mut a, KeyCode::Up);
    assert_eq!(a.place_pick.as_ref().unwrap().on.as_deref(), Some("mini-2"));
    let mut snap = a.snap.clone();
    snap.machines[1].online = false;
    a.set_snapshot(snap);
    let (rows, at) = a.place_choices().unwrap();
    assert_eq!(rows[at].label, "mini-2");
    press(&mut a, KeyCode::Esc);
    // The first row is back to the fleet's default.
    ctrl_o(&mut a);
    press(&mut a, KeyCode::Up);
    press(&mut a, KeyCode::Enter);
    assert_eq!(a.place, None);
    assert_eq!(
        a.status.as_ref().unwrap().text,
        "new sessions start on the fleet default, @remote"
    );
}

#[test]
fn the_ctrl_o_picker_fits_the_fleet() {
    use crate::fleet::proto::StartOn;
    let labels = |a: &mut App| {
        ctrl_o(a);
        let rows = a.place_choices().map(|(rows, _)| rows);
        rows.map(|r| r.into_iter().map(|r| r.label).collect::<Vec<_>>())
    };
    // Any machine by default: both locations can still be picked.
    let mut a = remote_first();
    let mut snap = a.snap.clone();
    snap.start_on = Some(StartOn::Any);
    a.set_snapshot(snap.clone());
    let got = labels(&mut a).unwrap();
    assert_eq!(got[..3], ["any machine", "@remote", "@local"]);
    // All at one location: no locations to pick.
    let mut a = remote_first();
    snap.start_on = Some(StartOn::Remote);
    snap.machines[0].location = None;
    a.set_snapshot(snap.clone());
    let got = labels(&mut a).unwrap();
    assert_eq!(got, ["any machine", "laptop", "mini-1", "mini-2"]);
    // One machine: said, nothing to pick.
    let mut a = remote_first();
    snap.machines.truncate(1);
    a.set_snapshot(snap);
    assert_eq!(labels(&mut a), None);
    assert_eq!(
        a.status.as_ref().unwrap().text,
        "laptop is the only machine online"
    );
    // On the machines screen too.
    let mut a = remote_first();
    a.mode = crate::fleet::view::model::ViewMode::Machines;
    assert!(labels(&mut a).is_some());
    assert!(screen(&a, 120, 24).contains("❯ @remote"));
}

/// A remote machine that doesn't serve the profile shown is passed over, and that is why.
#[test]
fn the_default_goes_to_a_machine_that_serves_the_profile() {
    let profile = |id: &str, label: &str| ProfileInfo {
        id: id.into(),
        label: label.into(),
        ..ProfileInfo::default()
    };
    let (mine, work) = (profile("mine", "Mine"), profile("work", "Work"));
    let mut a = remote_first();
    let mut snap = a.snap.clone();
    snap.server_capabilities = vec![server_capability::PROFILES.into()];
    for m in &mut snap.machines {
        m.capabilities.push(capability::PROFILES.into());
        m.profiles = vec![mine.clone()];
    }
    snap.machines[0].profiles.push(work.clone());
    a.set_snapshot(snap.clone());
    a.profile = only("work");
    typed(&mut a, "fix it @app");
    let d = a.destination();
    assert_eq!(d.place.as_deref(), Some("laptop"));
    assert_eq!(
        d.warning.as_deref(),
        Some("no remote machine serves profile Work: this starts on laptop")
    );
    ctrl_o(&mut a);
    let (rows, _) = a.place_choices().unwrap();
    let mini = rows.iter().find(|r| r.label == "mini-1").unwrap();
    assert_eq!(mini.detail, "remote · doesn't serve profile Work");
    press(&mut a, KeyCode::Esc);
    // One remote serves it: that one, though another has the repo too.
    snap.machines[2].profiles.push(work);
    a.set_snapshot(snap);
    assert_eq!(a.destination().likely.as_deref(), Some("mini-2"));
}

#[test]
fn closing_the_ctrl_o_picker_keeps_what_was_typed() {
    let mut a = remote_first();
    typed(&mut a, "fix it");
    ctrl_o(&mut a);
    let k = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    a.handle_key(k, Instant::now());
    assert!(a.place_pick.is_none());
    assert_eq!(a.input.text, "fix it");
    // A peek box comes back with its half-typed reply.
    let mut a = remote_first();
    let mut snap = a.snap.clone();
    snap.sessions = fleet().sessions;
    a.set_snapshot(snap);
    press(&mut a, KeyCode::Char(' '));
    assert!(a.peek);
    press(&mut a, KeyCode::Char('y'));
    ctrl_o(&mut a);
    assert!(a.place_pick.is_some() && !a.peek);
    press(&mut a, KeyCode::Esc);
    assert!(a.peek);
    assert_eq!(a.reply.text, "y");
    // Not on another row: the reply was for the session it was typed to.
    ctrl_o(&mut a);
    let was = a.selected.clone();
    a.selected = a
        .snap
        .sessions
        .iter()
        .map(|s| super::model::RowId::session(&s.info.session_id))
        .find(|id| Some(id) != was.as_ref());
    press(&mut a, KeyCode::Esc);
    assert!(!a.peek && a.reply.is_empty());
}

#[test]
fn the_ctrl_o_choice_is_kept_between_runs() {
    let d = tempfile::tempdir().unwrap();
    for place in [Some("@local".to_owned()), Some("mini-1".into()), None] {
        let state = super::ViewState {
            place: place.clone(),
            assistant_seen: Some(7),
        };
        state.save(d.path());
        let back = super::ViewState::load(d.path());
        assert_eq!((back.place, back.assistant_seen), (place, Some(7)));
    }
}

/// A second click, or a key meant for the session just left, must not act on the list that shows
/// for a moment before a linked session opens.
#[test]
fn nothing_typed_acts_on_the_list_while_a_linked_session_opens() {
    use super::app::Action;
    use super::relay::End;
    use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
    let size = ratatui::layout::Rect::new(0, 0, 120, 30);
    let (mut a, now) = (app(), Instant::now());
    let mut hit = super::ui::hit(&a, size, now, NOW);
    let (_, row) = find(&rendered(&a, 120, 30), "api refactor");
    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 10,
        row,
        modifiers: KeyModifiers::NONE,
    });
    let key = |c| Event::Key(KeyEvent::new(c, KeyModifiers::NONE));
    let from = a.snap.sessions[1].clone();
    let to = a.snap.sessions[2].info.session_id.clone();
    a.follow(&from, &End::Open(to.clone()), Vec::new());
    let selected = a.selected.clone();
    for ev in [
        click.clone(),
        key(KeyCode::Enter),
        key(KeyCode::Char('x')),
        key(KeyCode::Esc),
        Event::Paste("hello".into()),
    ] {
        let done = super::act_on(&mut a, ev.clone(), &mut hit, size, &mut false, now);
        assert_eq!(done, Action::None, "{ev:?}");
    }
    assert_eq!(a.selected, selected);
    assert!(a.input.is_empty());
    assert!(matches!(a.open_linked(now), Action::Attach(s) if s.info.session_id == to));
    // From then on the same click opens its row, as ever.
    let done = super::act_on(&mut a, click, &mut hit, size, &mut false, now);
    assert!(matches!(done, Action::Attach(s) if s.info.name == "api refactor"));
}
