//! The screen as text, from a fixed fleet.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;

use super::app::App;
use super::model::{RowId, ViewMode};
use super::ui::render;
use crate::fleet::proto::{
    FleetSession, MachineInfo, PrInfo, Repo, SessionInfo, SessionState, SessionStatus, Snapshot,
};

mod allow;
mod edges;
mod flags;
mod lists;
mod looks;
mod news;
mod plans;
mod replies;
mod restart;
mod upgrade;
mod wide;

const NOW: u64 = 1_800_000_000_000;

fn machine(name: &str, host: &str, online: bool) -> MachineInfo {
    MachineInfo {
        update: None,
        ssh_open: None,
        restart: None,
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
    screen_at(app, Instant::now(), w, h)
}

fn screen_at(app: &App, now: Instant, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| {
        render(f, app, now, NOW);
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

const OPT_P: KeyEvent = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT);

#[test]
fn opt_p_cycles_all_then_each_profile() {
    let mut a = profiled_app(ProfileFilter::All);
    let now = Instant::now();
    a.handle_key(OPT_P, now);
    assert_eq!(a.profile, only("claude-personal"));
    assert!(screen(&a, 120, 20).contains("Personal ▾"));
    a.handle_key(OPT_P, now);
    assert_eq!(a.profile, only("claude-work"));
    assert!(screen(&a, 120, 20).contains("Work ▾"));
    a.handle_key(OPT_P, now);
    assert_eq!(a.profile, ProfileFilter::All);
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
        a.handle_key(OPT_P, now);
        assert_eq!(a.profile, want);
    }
}

#[test]
fn a_task_that_starts_with_p_keeps_its_first_letter() {
    let mut a = profiled_app(ProfileFilter::All);
    let now = Instant::now();
    for mode in [ViewMode::State, ViewMode::Folder, ViewMode::Machines] {
        a.mode = mode;
        for c in "please".chars() {
            a.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
        }
        assert_eq!(
            (a.input.text.as_str(), &a.profile),
            ("please", &ProfileFilter::All),
            "{mode:?}"
        );
        // The task goes to the profile shown, so it can still be changed with the task typed.
        a.handle_key(OPT_P, now);
        assert_eq!(
            (a.input.text.as_str(), &a.profile),
            ("please", &only("claude-personal")),
            "{mode:?}"
        );
        a.input.clear();
        a.profile = ProfileFilter::All;
    }
}

/// [`profiled_fleet`] with one profile, its sessions' too.
fn one_profile() -> Snapshot {
    let mut one = profiled_fleet();
    one.machines[0].profiles.truncate(1);
    one.sessions
        .retain(|s| s.info.profile.as_deref() != Some("claude-work"));
    one
}

#[test]
fn opt_p_leaves_an_open_reply_and_a_single_profile_alone() {
    let now = Instant::now();
    let mut a = profiled_app(ProfileFilter::All);
    a.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE), now);
    assert!(a.peek, "the box is open");
    a.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE), now);
    a.handle_key(OPT_P, now);
    assert_eq!(
        (a.reply.text.as_str(), a.peek, &a.profile),
        ("o", true, &ProfileFilter::All)
    );
    // Nothing to switch between: it isn't typed either.
    for (known, snap) in [(0, fleet()), (1, one_profile())] {
        let mut a = App::new(Some("laptop".into()));
        a.set_snapshot(snap);
        assert_eq!(a.profiles().len(), known);
        a.handle_key(OPT_P, now);
        assert_eq!(
            (a.input.text.as_str(), &a.profile),
            ("", &ProfileFilter::All),
            "{known}"
        );
    }
}

/// What a Mac terminal types for opt+p unless it is told otherwise.
#[test]
fn a_pi_on_the_empty_prompt_is_opt_p_and_a_letter_elsewhere() {
    let now = Instant::now();
    let key = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    for mode in [ViewMode::State, ViewMode::Folder, ViewMode::Machines] {
        let mut a = profiled_app(ProfileFilter::All);
        a.mode = mode;
        for want in [
            only("claude-personal"),
            only("claude-work"),
            ProfileFilter::All,
        ] {
            a.handle_key(key('π'), now);
            assert_eq!((a.input.text.as_str(), &a.profile), ("", &want), "{mode:?}");
        }
        // In a text that has begun it is a letter.
        a.handle_key(key('2'), now);
        a.handle_key(key('π'), now);
        assert_eq!(
            (a.input.text.as_str(), &a.profile),
            ("2π", &ProfileFilter::All),
            "{mode:?}"
        );
    }
    // Words to find, and a reply.
    let mut a = profiled_app(ProfileFilter::All);
    a.handle_key(
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
        now,
    );
    a.handle_key(key('π'), now);
    assert_eq!(
        (a.filter_text.text.as_str(), &a.profile),
        ("π", &ProfileFilter::All)
    );
    let mut a = profiled_app(ProfileFilter::All);
    a.handle_key(key(' '), now);
    assert!(a.peek, "the box is open");
    a.handle_key(key('π'), now);
    assert_eq!(
        (a.reply.text.as_str(), &a.profile),
        ("π", &ProfileFilter::All)
    );
    // Nothing to switch between.
    for (known, snap) in [(0, fleet()), (1, one_profile())] {
        let mut a = App::new(Some("laptop".into()));
        a.set_snapshot(snap);
        assert_eq!(a.profiles().len(), known);
        a.handle_key(key('π'), now);
        assert_eq!(a.input.text, "π", "{known}");
    }
}

#[test]
fn a_link_to_a_session_of_another_profile_names_the_key_that_shows_it() {
    let now = Instant::now();
    let mut a = profiled_app(only("claude-work"));
    let (to, from) = (
        a.snap.sessions[0].info.session_id.clone(),
        a.snap.sessions[1].clone(),
    );
    a.follow(&from, &super::relay::End::Open(to), Vec::new());
    assert_eq!(a.open_linked(now), Action::None);
    let text = screen(&a, 120, 20);
    assert!(
        text.contains("a profile not shown here (opt+p changes it)"),
        "{text}"
    );
}

#[test]
fn the_help_names_opt_p_where_there_is_more_than_one_profile() {
    let mut a = profiled_app(ProfileFilter::All);
    a.help = true;
    let help = screen(&a, 120, 30);
    assert!(help.contains("opt+p to switch profiles"), "{help}");
    let mut a = App::new(Some("laptop".into()));
    a.set_snapshot(fleet());
    a.help = true;
    let help = screen(&a, 120, 30);
    assert!(!help.contains("switch profiles"), "{help}");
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
    a.handle_key(OPT_P, Instant::now());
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
fn a_session_here_whose_folder_is_gone_opens_through_the_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let server = [server_capability::ATTACH.to_string()];
    let mut m = machine("laptop", "laptop", true);
    m.capabilities = vec![capability::ATTACH.into()];
    let mut s = sess("laptop", "fix", SessionState::Done, 60, "");
    for (folder, here) in [(tmp.path().to_owned(), true), (tmp.path().join("x"), false)] {
        s.info.cwd = folder.display().to_string();
        assert_eq!(super::opens_here(&server, &m, &s), here, "{folder:?}");
        // No way through the agent: as ever.
        assert!(super::opens_here(&[], &m, &s));
    }
}

/// A message is often longer than the window is wide, and its end says what to do.
#[test]
fn what_the_view_says_is_shown_whole() {
    let said = "could not open There it is: its folder is gone. Make it again on the session's \
                machine, then try again: mkdir -p '/Users/me/git/app-of-mine/worktrees/a-long-name'";
    let words = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    for (w, h) in [(60, 24), (80, 24), (120, 30), (200, 50)] {
        for peek in [false, true] {
            let mut a = app();
            let before = screen(&a, w, h);
            a.peek = peek;
            a.set_status(said, true, Instant::now());
            let text = screen(&a, w, h);
            assert!(words(&text).contains(said), "{w}x{h} peek={peek}:\n{text}");
            a.peek = false;
            a.status = None;
            assert_eq!(screen(&a, w, h), before);
        }
    }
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

/// The Assistant was removed: whatever a server that still runs it says, the view shows what it
/// shows without it, and `ctrl+n` changes nothing.
#[test]
fn an_older_servers_assistant_is_not_shown() {
    let ctrl = |a: &mut App, c| {
        a.handle_key(
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
            Instant::now(),
        );
    };
    for (w, h) in [(120, 30), (49, 30)] {
        let (mut plain, mut a) = (app(), app());
        // As it comes from such a server.
        let mut snap = serde_json::to_value(&a.snap).unwrap();
        snap["server_capabilities"] = serde_json::json!(["assistant", "assistant_dialog"]);
        snap["assistant"] = serde_json::json!({"version": 4, "needs_you": 5, "paused": true,
            "judging": ["laptop-api refactor"], "levels": {"laptop-api refactor": "autopilot"}});
        a.set_snapshot(serde_json::from_value(snap).unwrap());
        assert_eq!(rendered(&a, w, h), rendered(&plain, w, h));
        for _ in 0..3 {
            ctrl(&mut a, 'n');
            assert_eq!(a.mode, plain.mode);
            assert!(a.status.is_none());
            assert_eq!(rendered(&a, w, h), rendered(&plain, w, h));
            ctrl(&mut a, 's');
            ctrl(&mut plain, 's');
        }
        // The table of keys, and what is typed.
        for a in [&mut a, &mut plain] {
            press(a, KeyCode::Char('?'));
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
        ctrl(&mut a, 'n');
        assert_eq!(rendered(&a, w, h), rendered(&plain, w, h));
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
    assert_eq!(super::refuse_offline(&Action::Stop(s.clone()), &a), None);
    s.offline_since = Some(NOW);
    let why = super::refuse_offline(&Action::Stop(s.clone()), &a).unwrap();
    assert!(why.starts_with("mini-04 is offline"), "{why}");
    a = App::new(Some("mini-04".into()));
    let why = super::refuse_offline(&Action::Reply(s, "hi".into(), vec![], None), &a).unwrap();
    assert!(why.starts_with("this machine's agent is not"), "{why}");
}

#[test]
fn a_session_whose_machine_is_offline_can_be_removed_with_a_server_that_does_it_later() {
    use super::app::Action;
    let mut a = App::new(None);
    let mut s = sess("mini-04", "slack watcher", SessionState::Done, 60, "");
    s.offline_since = Some(NOW);
    let why = super::refuse_offline(&Action::Remove(vec![s.clone()]), &a).unwrap();
    assert!(why.starts_with("mini-04 is offline"), "{why}");
    let mut snap = fleet();
    snap.server_capabilities = vec!["remove_away".into()];
    a.set_snapshot(snap);
    assert!(super::refuse_offline(&Action::Remove(vec![s.clone()]), &a).is_none());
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

/// Three machines whose shared files have `problems`, each with those of its place in the list.
fn with_share_problems(problems: [&[&str]; 3]) -> App {
    use crate::fleet::proto::ShareStatus;
    let mut a = app();
    let mut snap = a.snap.clone();
    snap.machines = ["laptop", "mini-1", "mini-2"]
        .iter()
        .zip(problems)
        .map(|(name, problems)| {
            let mut m = machine(name, "x.local", true);
            m.resources = Default::default();
            m.resources.share = Some(ShareStatus {
                online: true,
                server: true,
                files: 551,
                problems: problems.iter().map(|p| p.to_string()).collect(),
                ..Default::default()
            });
            m
        })
        .collect();
    a.set_snapshot(snap);
    a
}

#[test]
fn a_problem_with_shared_files_is_said_whole_under_its_machine() {
    let gone = |on: &str| {
        format!(
            "53 files deleted on {on} are still on the other machines (app memory) · if you meant \
             to delete them everywhere: pooltime ssh {on} -- pooltime agent share --confirm-deletes"
        )
    };
    let (here, there, same) = (gone("laptop"), gone("mini-1"), "app MCP servers: not valid");
    let shells = |on: bool| {
        let mut a = with_share_problems([&[&here], &[&there, same], &[same]]);
        let mut snap = a.snap.clone();
        snap.machines[1].capabilities = match on {
            true => vec![crate::fleet::proto::capability::SSH.into()],
            false => Vec::new(),
        };
        a.set_snapshot(snap);
        a
    };
    let text = machines_page(&shells(false), 200).join("\n");
    let on_it = "everywhere, on mini-1: pooltime agent share --confirm-deletes";
    assert!(text.contains(on_it), "{text}");
    let a = shells(true);
    for width in [80, 100, 120, 200] {
        let page = machines_page(&a, width);
        let text = page.join("\n");
        assert!(!text.contains('…'), "{width}: {text}");
        // Two machines may have the same problem; each says it.
        assert_eq!(text.matches(same).count(), 2, "{text}");
        // The command is whole on its line, and needs no shell on the machine the view is on.
        let command = "pooltime ssh mini-1 -- pooltime agent share --confirm-deletes";
        assert!(page.iter().any(|l| l.contains(command)), "{text}");
        assert!(!text.contains("pooltime ssh laptop"), "{text}");
        assert_eq!(
            text.matches("pooltime agent share --confirm-deletes")
                .count(),
            2,
            "{text}"
        );
    }
    let page = machines_page(&a, 120);
    for h in page.iter().filter(|l| l.contains("claude files")) {
        assert_eq!(
            h,
            "    claude files shared via the fleet server · 551 files"
        );
    }
    // Many are counted.
    let many = ["a", "b", "c", "d", "e", "f"];
    let text = machines_page(&with_share_problems([&many, &[], &[]]), 100).join("\n");
    assert!(text.contains("      d\n      + 2 more"), "{text}");
}

#[test]
fn a_plugin_no_machine_can_find_is_said_once_with_every_project_that_wants_it() {
    use crate::fleet::proto::LostPlugin;
    let mut a = with_share_problems([&[], &[], &[]]);
    assert!(!machines_page(&a, 120).join("\n").contains("plugin"));
    let mut snap = a.snap.clone();
    let mut want = |machine: usize, id: &str, repo: Option<&str>| {
        let share = snap.machines[machine].resources.share.as_mut().unwrap();
        share.lost_plugins.push(LostPlugin {
            id: id.into(),
            repo: repo.map(str::to_owned),
        });
    };
    want(1, "voice@acme", Some("web"));
    want(2, "voice@acme", Some("app"));
    want(2, "voice@acme", Some("web"));
    want(2, "seo@acme", None);
    a.set_snapshot(snap);
    let page = machines_page(&a, 300);
    let at: Vec<usize> = (0..page.len())
        .filter(|i| page[*i].contains("can't be installed"))
        .collect();
    assert_eq!(at.len(), 1, "{page:?}");
    assert!(page[at[0]].starts_with(
        "      2 plugins can't be installed, as no machine knows their marketplaces: seo@acme, \
         voice@acme (for app, web) · add the marketplace to"
    ));
    assert!(page[at[0]].ends_with("off there or in the project's .claude settings"));
    // Under the first machine that lacks one.
    let machine = |name: &str| page.iter().position(|l| l.contains(name)).unwrap();
    assert!(at[0] > machine("● mini-1") && at[0] < machine("● mini-2"));
}

#[test]
fn an_update_that_comes_by_itself_is_no_warning() {
    use crate::fleet::proto::{MachineUpdate, UpdateState};
    let line = |state, detail: &str, auto_update| {
        let mut a = app();
        let mut snap = a.snap.clone();
        snap.machines.truncate(1);
        snap.machines[0].online = true;
        snap.machines[0].update = Some(MachineUpdate {
            auto_update,
            state,
            target: Some("1.84.0".into()),
            detail: Some(detail.into()),
            ..Default::default()
        });
        a.set_snapshot(snap);
        machines_page(&a, 200)[0].clone()
    };
    for state in [UpdateState::Behind, UpdateState::Deferred] {
        let l = line(
            state,
            "3 session turns running; it updates once they finish",
            true,
        );
        assert!(l.contains(" · update to 1.84.0 on its way"), "{l}");
        assert!(!l.contains("turns"), "{l}");
        assert!(!line(state, "x", false).contains("update"));
    }
    let l = line(
        UpdateState::Behind,
        "Homebrew still offers 1.83.0 (HOMEBREW_NO_AUTO_UPDATE is set)",
        true,
    );
    assert!(l.contains("HOMEBREW_NO_AUTO_UPDATE is set"), "{l}");
    let l = line(UpdateState::Failed, "no space left", true);
    assert!(
        l.contains("update failed (to 1.84.0): no space left"),
        "{l}"
    );
}

#[test]
fn a_cleaned_folder_whose_name_says_nothing_comes_with_the_one_above() {
    for (path, name) in [
        ("~/.gradle/daemon/9.9.2", "daemon/9.9.2"),
        ("~/.gradle/.tmp", ".gradle/.tmp"),
        ("~/.gradle/caches/build-cache-1", "build-cache-1"),
        (".tmp", ".tmp"),
        ("/.tmp", "/.tmp"),
    ] {
        let mut a = with_disk(900);
        let mut snap = a.snap.clone();
        snap.machines[0].resources.cleaned.truncate(1);
        snap.machines[0].resources.cleaned[0].path = path.into();
        a.set_snapshot(snap);
        let text = machines_page(&a, 130).join("\n");
        assert!(text.contains(&format!("cleaned {name} 2h ago")), "{text}");
    }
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

/// [`machines_with_usage`] as text, in a view on `local`; `shell`: the machines take shells.
fn machines_with_usage_seen_from(local: &str, shell: bool) -> String {
    let from = machines_with_usage();
    let mut snap = from.snap.clone();
    for m in &mut snap.machines {
        if !shell {
            m.capabilities.clear();
        }
    }
    let mut a = App::new(Some(local.into()));
    a.set_snapshot(snap);
    machines_page(&a, 200).join("\n")
}

#[test]
fn the_command_that_stops_something_is_one_that_can_be_run() {
    for (local, shell, stop) in [
        ("laptop", true, "stop it: pooltime ssh mini-1 -- kill 48211"),
        ("laptop", false, "stop it, on mini-1: kill 48211"),
        ("mini-1", true, "stop it: kill 48211"),
        ("mini-1", false, "stop it: kill 48211"),
    ] {
        let text = machines_with_usage_seen_from(local, shell);
        assert!(text.contains(stop), "{local} {shell}: {text}");
    }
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
        m.capabilities
            .push(crate::fleet::proto::capability::SSH.into());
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
        assert!(s.contains("cpu 21.7/18 cores · mem 32/64 GB"), "{s}");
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

/// The load alone says nothing a person can use: it shows, never in amber, only beside what it means.
#[test]
fn a_machine_that_is_slow_to_respond_says_so_and_why() {
    use crate::fleet::proto::Starts;
    let queue = "; they queue in macOS, not for cores";
    let web = Some("webshop");
    // Cores in use of 18, memory free, how it starts programs (none: an older agent) → the line.
    let slow = |per_sec, project: Option<&str>| {
        Some(Starts {
            slow: true,
            per_sec,
            project: project.map(Into::into),
        })
    };
    let many = "webshop starts 620 programs a second";
    for (cores, free, starts, want) in [
        (
            9.3,
            0.6,
            slow(Some(620), web),
            Some(format!("{many}{queue}")),
        ),
        (
            9.3,
            0.6,
            slow(Some(620), None),
            Some(format!("620 programs start a second{queue}")),
        ),
        // With no core free that would be wrong.
        (17.9, 0.6, slow(Some(620), web), Some(many.to_owned())),
        (17.9, 0.6, slow(None, None), Some("cpu busy".to_owned())),
        (
            17.9,
            0.04,
            slow(Some(620), web),
            Some("memory low".to_owned()),
        ),
        (
            3.0,
            0.6,
            slow(None, None),
            Some("no cause found".to_owned()),
        ),
        (3.0, 0.6, Some(Starts::default()), None),
        (17.9, 0.6, Some(Starts::default()), None),
        (3.0, 0.6, None, None),
    ] {
        let mut a = machines_with_usage();
        let mut snap = a.snap.clone();
        snap.machines.retain(|m| m.name == "mini-1");
        let load = &mut snap.machines[0].load;
        load.load1 = Some(140.0);
        load.mem_free = Some(free);
        load.usage.as_mut().unwrap().cores = cores;
        load.starts = starts;
        a.set_snapshot(snap);
        for width in [60, 80, 120] {
            let s = screen(&a, width, 60);
            // As one line, however it wraps.
            let words: Vec<&str> = s.split_whitespace().collect();
            let words = words.join(" ");
            assert_eq!(words.contains("· load 140 ·"), want.is_some(), "{s}");
            assert_eq!(words.contains("slow to respond"), want.is_some(), "{s}");
            if let Some(why) = &want {
                let line = format!("slow to respond: {why} by project");
                assert!(words.contains(&line), "no {line:?} at {width}:\n{s}");
            }
        }
        let buf = rendered(&a, 120, 60);
        if want.is_some() {
            let (x, y) = find(&buf, "load 140");
            assert_eq!(buf[(x, y)].fg, super::ui::GREY);
            let (x, y) = find(&buf, "slow to respond");
            assert_eq!(buf[(x, y)].fg, super::ui::AMBER);
        }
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
            set_up_hidden: place.is_some(),
        };
        state.save(d.path());
        let back = super::ViewState::load(d.path());
        assert_eq!(back.place, place);
        assert_eq!(back.set_up_hidden, place.is_some());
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

/// While a task is typed the list shows no cursor, so no key changes the session it was on last.
#[test]
fn no_key_changes_a_session_while_a_task_is_typed() {
    let key = |c: char, m: KeyModifiers| KeyEvent::new(KeyCode::Char(c), m);
    let (ctrl, alt) = (KeyModifiers::CONTROL, KeyModifiers::ALT);
    let mut all: Vec<KeyEvent> = ['x', 't', 'r', 'l', 'g', 'p'].map(|c| key(c, ctrl)).into();
    all.extend(['a', 'd'].map(|c| key(c, alt)));
    for k in all {
        let now = Instant::now();
        let mut a = App::new(Some("laptop".into()));
        a.connected = true;
        a.set_snapshot(fleet());
        let on = a.selected_session().unwrap().info.session_id.clone();
        let before = a.snap.clone();
        a.handle_key(key('f', KeyModifiers::NONE), now);
        assert!(!screen(&a, 120, 30).contains("\n❯ ✻"), "no cursor");
        assert_eq!(a.handle_key(k, now), Action::None, "{k:?}");
        assert_eq!(a.input.text, "f", "{k:?}");
        assert!(
            a.armed(now).is_empty() && a.renaming.is_none() && a.move_pick.is_none(),
            "{k:?}"
        );
        assert_eq!(a.snap, before, "{k:?}");
        let text = screen(&a, 120, 30);
        assert!(
            text.contains("no session is picked while you type a task"),
            "{k:?}\n{text}"
        );
        assert_eq!(a.selected_session().unwrap().info.session_id, on, "{k:?}");
        // With the task gone they work as ever.
        a.handle_key(key('u', ctrl), now);
        a.handle_key(k, now);
        let text = screen(&a, 120, 30);
        assert!(!text.contains("while you type a task"), "{k:?}\n{text}");
    }
}
