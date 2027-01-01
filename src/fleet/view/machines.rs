//! The machines screen: how busy each machine is, what its processor and memory go to, and its
//! sessions, worktrees and recent cleanups.

use std::collections::{BTreeMap, BTreeSet};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::app::App;
use super::model::{age, pad, state_group, truncate, Group};
use super::ui::{grey, AMBER, DARK_GREY, GREEN, GREY};
use crate::fleet::agent::usage::{DISPOSABLE, SIMULATOR};
use crate::fleet::proto::{
    capability, Cleanup, DiskUse, MachineInfo, MachineUpdate, NotResumed, RestartResult,
    UpdateProblem, UpdateState, UsageGroup,
};
use crate::util::human_bytes;

const INDENT: &str = "    ";
/// From this many columns up a row has a project and a session cell; under it, one of them, as
/// a session's name needs some 20.
const WIDE: usize = 110;
/// A row of its own from this much on; the rest are added up in one line.
const SHOWN_CORES: f64 = 0.5;
const SHOWN_MEM: u64 = 2 << 30;
/// Rows on a machine that isn't busy.
const CALM_ROWS: usize = 3;

/// One row: a group, or several that are one thing to a person (a project's build daemons).
struct UsageRow {
    what: String,
    /// The project, and its worktree when there is just one.
    place: String,
    session: Option<Owner>,
    cores: f64,
    mem: u64,
    age_secs: u64,
    warning: Option<String>,
    /// Nobody needs it any more: why, and the command that stops it.
    stop: Option<(String, String)>,
}

/// Whose a row is.
enum Owner {
    /// A session, and how many others use it.
    Session(String, usize),
    /// The same when all are done, which have no use for an emulator any more.
    Done(String, usize),
    /// Its session isn't there any more.
    Gone,
    /// Nothing says whose it is.
    Unknown,
}

impl Owner {
    /// In `width` columns; what is wrong is never cut, the name is.
    fn text(&self, width: usize) -> String {
        let marked = |name: &str, more: usize, mark: &str| {
            let mark = match more {
                0 => mark.to_owned(),
                n => format!(" +{n}{mark}"),
            };
            format!("{}{mark}", truncate(name, width.saturating_sub(mark.len())))
        };
        match self {
            Owner::Session(name, more) => marked(name, *more, ""),
            Owner::Done(name, more) => marked(name, *more, " (done)"),
            Owner::Unknown => truncate("no session known", width),
            Owner::Gone => truncate("no live session", width),
        }
    }
}

/// Rounded as shown, so rows don't trade places over what nobody can see.
fn tenths(cores: f64) -> i64 {
    (cores * 10.0).round() as i64
}

fn cores_text(cores: f64) -> String {
    format!("{cores:.1} cores")
}

/// The distinct values among `of`, as one name or a count (`4 worktrees`).
fn one_or_count<'a>(of: impl Iterator<Item = Option<&'a str>>, plural: &str) -> Option<String> {
    let mut all: Vec<&str> = of.flatten().collect();
    all.sort_unstable();
    all.dedup();
    match all[..] {
        [] => None,
        [one] => Some(one.to_owned()),
        _ => Some(format!("{} {plural}", all.len())),
    }
}

/// The groups as rows, the costliest first.
fn usage_rows(app: &App, m: &MachineInfo, by_mem: bool) -> Vec<UsageRow> {
    // Build daemons and Claude Code itself come one per worktree or session; apart they hide
    // how much they take together.
    let mut merged: BTreeMap<(&str, [Option<&str>; 4]), Vec<&UsageGroup>> = BTreeMap::new();
    for g in m.load.usage.iter().flat_map(|u| &u.groups) {
        let project = g.project.as_deref();
        let rest = match g.kind.as_str() {
            // Two may have the same name.
            SIMULATOR => [g.detail.as_deref(), project, g.device.as_deref(), None],
            _ if g.left_behind || g.warning.is_some() => [
                g.detail.as_deref(),
                project,
                g.worktree.as_deref(),
                g.session.as_deref(),
            ],
            "claude" => [None; 4],
            "gradle daemon" | "kotlin daemon" => [None, project, None, None],
            _ => [
                g.detail.as_deref(),
                project,
                g.worktree.as_deref(),
                g.session.as_deref(),
            ],
        };
        merged.entry((g.kind.as_str(), rest)).or_default().push(g);
    }
    let mut rows: Vec<UsageRow> = merged
        .into_iter()
        .map(|((kind, [detail, _, _, session]), gs)| {
            let mut what = kind.to_owned();
            if let Some(d) = detail {
                what.push_str(&format!(" {d}"));
            }
            let count = match kind {
                "claude" => gs.len() as u32,
                "gradle daemon" | "kotlin daemon" => gs.iter().map(|g| g.procs).sum(),
                _ => 1,
            };
            if count > 1 {
                what.push_str(&format!(" ×{count}"));
            }
            let mut place = one_or_count(gs.iter().map(|g| g.project.as_deref()), "projects")
                .unwrap_or_default();
            if gs.iter().all(|g| g.project == gs[0].project) {
                if let Some(w) = one_or_count(gs.iter().map(|g| g.worktree.as_deref()), "worktrees")
                {
                    place.push_str(&format!(" · {w}"));
                }
            }
            let session = if gs.iter().any(|g| g.left_behind) {
                Some(Owner::Gone)
            } else if kind == SIMULATOR {
                simulator_owner(app, m, gs[0])
            } else {
                session.and_then(|id| owner(app, m, id))
            };
            let why = match &session {
                Some(Owner::Gone) => Some(match &gs[0].project {
                    Some(p) => format!("left behind in {p}"),
                    None => "left behind".to_owned(),
                }),
                Some(Owner::Done(_, more)) if DISPOSABLE.contains(&kind) => Some(match more {
                    0 => "its session is done".to_owned(),
                    n => format!("its {} sessions are done", n + 1),
                }),
                _ => None,
            };
            // Whoever isn't listed, or booted a simulator without saying so, may still want it.
            let unsure = |g: &UsageGroup| {
                let ids = || g.session.iter().chain(&g.shared_with);
                g.session.is_none() || ids().any(|id| owner(app, m, id).is_none())
            };
            let why = why.filter(|_| kind != SIMULATOR || gs[0].left_behind || !unsure(gs[0]));
            let stop = match &gs[0].device {
                Some(d) => format!("xcrun simctl shutdown {d}"),
                None => format!("kill {}", gs[0].pid),
            };
            UsageRow {
                what,
                place,
                session,
                cores: gs.iter().map(|g| g.cores).sum(),
                mem: gs.iter().map(|g| g.mem_bytes).sum(),
                age_secs: gs.iter().map(|g| g.age_secs).max().unwrap_or(0),
                warning: gs.iter().find_map(|g| g.warning.clone()),
                stop: why.map(|w| (w, stop)),
            }
        })
        .collect();
    // The names' order is kept among equals.
    rows.sort_by_key(|r| {
        let (cores, mem) = (-tenths(r.cores), -((r.mem >> 27) as i64));
        if by_mem {
            (mem, cores)
        } else {
            (cores, mem)
        }
    });
    rows
}

/// The session that started something, when it is listed.
fn owner(app: &App, m: &MachineInfo, id: &str) -> Option<Owner> {
    let s = app.snap.sessions.iter().find(|s| {
        s.machine == m.name && (s.info.session_id == id || s.info.other_ids.iter().any(|o| o == id))
    })?;
    let name = s.info.name.clone();
    Some(if state_group(&s.info) == Group::Completed {
        Owner::Done(name, 0)
    } else {
        Owner::Session(name, 0)
    })
}

/// Whose a simulator is, which several sessions may use: one still at work names it.
fn simulator_owner(app: &App, m: &MachineInfo, g: &UsageGroup) -> Option<Owner> {
    let ids: Vec<&String> = g.session.iter().chain(&g.shared_with).collect();
    if ids.is_empty() {
        return Some(Owner::Unknown);
    }
    let mut listed: Vec<Owner> = ids.iter().filter_map(|id| owner(app, m, id)).collect();
    let more = listed.len().saturating_sub(1);
    let live = listed.iter().position(|o| matches!(o, Owner::Session(..)));
    if listed.is_empty() {
        return None;
    }
    Some(match listed.swap_remove(live.unwrap_or(0)) {
        Owner::Session(name, _) => Owner::Session(name, more),
        Owner::Done(name, _) => Owner::Done(name, more),
        other => other,
    })
}

/// Cores in use at or over this share of them is busy.
const BUSY: f64 = 0.85;
const MEM_FULL: f64 = 0.9;

/// How strained a machine is, once for its health line and its rows.
struct Strain {
    cpu: bool,
    mem: bool,
    /// It takes long to respond, which the load doesn't say.
    slow: bool,
}

fn strain(m: &MachineInfo) -> Strain {
    let cores = f64::from(m.load.cores);
    Strain {
        cpu: cores > 0.0
            && m.load
                .usage
                .as_ref()
                .is_some_and(|u| u.cores >= cores * BUSY),
        mem: m.load.mem_pressure == Some(true)
            || m.load.mem_free.is_some_and(|f| 1.0 - f >= MEM_FULL),
        slow: m.load.starts.as_ref().is_some_and(|s| s.slow),
    }
}

/// That the machine is slow to respond, and the likeliest cause, in the words of the app's pills.
fn slow_text(m: &MachineInfo, s: &Strain) -> Option<String> {
    let starts = m.load.starts.as_ref().filter(|_| s.slow)?;
    let why = if s.mem {
        "memory low".to_owned()
    } else if let Some(n) = starts.per_sec {
        let who = match &starts.project {
            Some(p) => format!("{p} starts {n} programs a second"),
            None => format!("{n} programs start a second"),
        };
        // What the free cores beside it leave open.
        let queue = "; they queue in macOS, not for cores";
        format!("{who}{}", if s.cpu { "" } else { queue })
    } else if s.cpu {
        "cpu busy".to_owned()
    } else {
        "no cause found".to_owned()
    };
    Some(format!("slow to respond: {why}"))
}

/// The health line's parts, each with whether it needs a look.
fn health(m: &MachineInfo, s: &Strain) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let cores = m.load.cores;
    let used = m.load.usage.as_ref().filter(|u| u.secs > 0);
    if cores > 0 {
        match (used, m.load.load1) {
            (Some(u), load) => {
                out.push((format!("cpu {:.1}/{cores} cores", u.cores), s.cpu));
                // Alone it reads as trouble where there is none.
                if let Some(l) = load.filter(|l| s.slow && *l > f64::from(cores)) {
                    out.push((format!("load {l:.0}"), false));
                }
            }
            (None, Some(l)) => out.push((format!("load {l:.1}/{cores}"), false)),
            (None, None) => out.push((format!("{cores} cores"), false)),
        }
    }
    match (m.load.mem_free, m.resources.mem_total_bytes) {
        (Some(f), Some(total)) if used.is_some() => {
            let gb = |b: f64| (b / f64::from(1 << 30)).round();
            let total = total as f64;
            out.push((
                format!("mem {}/{} GB", gb(total * (1.0 - f)), gb(total)),
                s.mem,
            ));
        }
        (Some(f), _) => out.push((format!("mem {:.0}% free", f * 100.0), s.mem)),
        _ => {}
    }
    // The kernel says the machine is short of memory, whatever the free share reads.
    if m.load.mem_pressure == Some(true) {
        out.push(("memory pressure".to_owned(), true));
    }
    if let Some((free, share)) = disk_free(m) {
        let mut text = format!("disk {} free", short_bytes(free));
        if share < DISK_LOW {
            text.push_str(&format!(" ({}%)", percent(share)));
        }
        out.push((text, share < DISK_LOW));
    }
    out
}

/// Below this share free, a disk needs a look.
const DISK_LOW: f64 = 0.10;
/// Below this share free, the screen says what takes the space.
const DISK_HALF: f64 = 0.50;

/// The machine's free disk space, in bytes and as a share of the disk.
fn disk_free(m: &MachineInfo) -> Option<(u64, f64)> {
    let (free, total) = (m.resources.disk_free_bytes?, m.resources.disk_total_bytes?);
    Some((free, free as f64 / total.max(1) as f64))
}

/// In whole percent. Just under a limit never reads as the limit.
fn percent(share: f64) -> u64 {
    let near = (share * 100.0).round() as u64;
    [DISK_LOW, DISK_HALF]
        .into_iter()
        .map(|limit| (limit, (limit * 100.0) as u64))
        .find(|(limit, pct)| share < *limit && near >= *pct)
        .map_or(near, |(_, pct)| pct - 1)
}

/// `29 GB`, `3.1 GB`, `5 GB`: a decimal only where it says something (the app's `diskSize`).
pub(super) fn short_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    let tenths = (v * 10.0).round() as u64;
    let text = if tenths >= 100 || tenths.is_multiple_of(10) {
        format!("{}", v.round())
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    };
    format!("{text} {}", UNITS[unit])
}

fn amber_if(on: bool) -> Style {
    if on {
        Style::new().fg(AMBER)
    } else {
        grey()
    }
}

fn dark() -> Style {
    Style::new().fg(DARK_GREY)
}

/// How a command is run on `m` from here: what is said before it (`, on mini-1`) and what it starts
/// with. A machine can't open a shell on itself through the fleet, nor on one that takes none.
fn run_on(app: &App, m: &MachineInfo) -> (String, String) {
    let shell = m.capabilities.iter().any(|c| c == capability::SSH);
    if app.local_machine() == Some(m.name.as_str()) {
        (String::new(), String::new())
    } else if shell {
        (String::new(), format!("pooltime ssh {} -- ", m.name))
    } else {
        (format!(", on {}", m.name), String::new())
    }
}

/// What the machine's processor and memory go to.
fn usage_lines(app: &App, m: &MachineInfo, s: &Strain, width: usize) -> Vec<Line<'static>> {
    let Some(u) = &m.load.usage else {
        // Nothing reported a load at all: a machine this screen knows little about anyway.
        if m.load.cores == 0 {
            return Vec::new();
        }
        let by = m
            .pooltime_version
            .as_ref()
            .map_or("this pooltime".to_owned(), |v| format!("pooltime {v}"));
        let mut out = Vec::new();
        let text = format!("what uses it is not reported by {by}: update this machine");
        wrapped(&text, INDENT, grey(), width, &mut out);
        return out;
    };
    if u.secs == 0 {
        return vec![Line::styled(
            format!("{INDENT}measuring what uses it…"),
            grey(),
        )];
    }
    let mut out = Vec::new();
    let busy = s.cpu || s.slow || s.mem;
    let mut projects: BTreeMap<&str, (f64, u64)> = BTreeMap::new();
    for g in &u.groups {
        if let Some(p) = &g.project {
            let at = projects.entry(p).or_default();
            at.0 += g.cores;
            at.1 += g.mem_bytes;
        }
    }
    if busy && !projects.is_empty() {
        let mut projects: Vec<_> = projects.into_iter().collect();
        projects.sort_by_key(|(_, (c, m))| (-tenths(*c), std::cmp::Reverse(m >> 27)));
        let mut lead = format!("{INDENT}by project  ");
        let room = width.saturating_sub(lead.width());
        // A project's numbers stay beside it, whole.
        let text = projects.iter().map(|(p, (c, m))| {
            let uses = format!(" {} {}", cores_text(*c), human_bytes(*m, true));
            format!("{}{uses}", truncate(p, room.saturating_sub(uses.width())))
        });
        let mut lines: Vec<String> = Vec::new();
        for t in text {
            match lines.last_mut() {
                Some(l) if l.width() + 3 + t.width() <= room => l.push_str(&format!(" · {t}")),
                _ => lines.push(t),
            }
        }
        for l in lines {
            let blank = " ".repeat(lead.width());
            out.push(Line::from(vec![
                Span::styled(std::mem::replace(&mut lead, blank), dark()),
                Span::styled(truncate(&l, room), grey()),
            ]));
        }
    }
    let mut rows = usage_rows(app, m, s.mem && !s.cpu);
    let mut calm_room = CALM_ROWS;
    let (shown, small): (Vec<_>, Vec<_>) = rows.drain(..).partition(|r| {
        let big = r.cores >= SHOWN_CORES || r.mem >= SHOWN_MEM;
        // A done session's shell or two is no news; what a session that is gone left is.
        let stop = r.stop.is_some() && (big || matches!(r.session, Some(Owner::Gone)));
        if r.warning.is_some() || stop {
            return true;
        }
        if !busy && big {
            let room = calm_room > 0;
            calm_room = calm_room.saturating_sub(1);
            return room;
        }
        big
    });
    for r in shown {
        out.push(usage_row(&r, width));
        if let Some(w) = &r.warning {
            out.push(Line::styled(
                format!("{INDENT}  {w}"),
                Style::new().fg(AMBER),
            ));
        }
        if let Some((why, stop)) = &r.stop {
            let why = Span::styled(format!("{INDENT}  {why}"), Style::new().fg(AMBER));
            let (on, ssh) = run_on(app, m);
            let one = format!(" · stop it{on}: {ssh}{stop}");
            if why.content.chars().count() + one.chars().count() <= width {
                out.push(Line::from(vec![why, Span::styled(one, dark())]));
                continue;
            }
            // A command that is cut is no use.
            out.push(Line::from(why));
            let own = format!("{INDENT}  stop it{on}: {ssh}{stop}");
            if own.chars().count() <= width {
                out.push(Line::styled(own, dark()));
            } else {
                let cont = if ssh.is_empty() { "" } else { "\\" };
                let lead = format!("{INDENT}  stop it{on}: {ssh}{cont}");
                out.push(Line::styled(lead.trim_end().to_owned(), dark()));
                out.push(Line::styled(format!("{INDENT}    {stop}"), dark()));
            }
        }
    }
    if !small.is_empty() {
        out.push(Line::styled(
            format!(
                "{INDENT}+ {} smaller · {} · {}",
                small.len(),
                cores_text(small.iter().map(|r| r.cores).sum()),
                human_bytes(small.iter().map(|r| r.mem).sum(), true)
            ),
            dark(),
        ));
    }
    if tenths(u.other_cores) > 0 {
        out.push(Line::styled(
            format!(
                "{INDENT}{:>10}           system and everything else",
                cores_text(u.other_cores)
            ),
            dark(),
        ));
    }
    out
}

fn usage_row(r: &UsageRow, width: usize) -> Line<'static> {
    let wide = width >= WIDE;
    let what_w = if wide { 28 } else { 24 };
    let age = crate::util::human_duration(std::time::Duration::from_secs(r.age_secs));
    let mut spans = vec![
        Span::raw(format!(
            "{INDENT}{:>10}  {:>7}  {}",
            cores_text(r.cores),
            human_bytes(r.mem, true),
            pad(&truncate(&r.what, what_w), what_w)
        )),
        Span::raw("  "),
    ];
    let used = INDENT.len() + 10 + 2 + 7 + 2 + what_w + 2;
    // The age and a space before it.
    let room = width.saturating_sub(used + 5);
    let look = matches!(r.session, Some(Owner::Done(..) | Owner::Gone));
    let name = |w: usize| r.session.as_ref().map(|o| o.text(w)).unwrap_or_default();
    if wide {
        let place_w = 30;
        let name_w = room.saturating_sub(place_w + 2);
        spans.push(Span::styled(
            pad(&truncate(&r.place, place_w), place_w + 2),
            grey(),
        ));
        spans.push(Span::styled(pad(&name(name_w), name_w), amber_if(look)));
    } else {
        let text = match &r.session {
            Some(_) => name(room),
            None => truncate(&r.place, room),
        };
        spans.push(Span::styled(pad(&text, room), amber_if(look)));
    }
    spans.push(Span::styled(format!(" {age:>4}"), dark()));
    Line::from(spans)
}

/// `line` cut to `width`, each part keeping its style.
fn fit(line: Line<'static>, width: usize) -> Line<'static> {
    let len = |s: &Span| s.content.chars().count();
    if line.spans.iter().map(len).sum::<usize>() <= width {
        return line;
    }
    let mut left = width;
    let mut spans = Vec::new();
    for s in line.spans {
        let n = len(&s);
        if n < left {
            left -= n;
            spans.push(s);
            continue;
        }
        // At least the `…`, as more was cut.
        let cut: String = s.content.chars().take(left.saturating_sub(1)).collect();
        spans.push(Span::styled(format!("{cut}…"), s.style));
        break;
    }
    Line {
        spans,
        style: line.style,
        alignment: line.alignment,
    }
}

/// How far the screen can scroll with `height` rows.
pub(super) fn overflow(app: &App, width: usize, height: usize, now_ms: u64) -> usize {
    machine_lines(app, width, now_ms)
        .len()
        .saturating_sub(height)
}

/// The rows on screen: scrolled, the last one saying how many are below.
pub(super) fn visible(app: &App, width: usize, height: usize, now_ms: u64) -> Vec<Line<'static>> {
    let all = machine_lines(app, width, now_ms);
    let offset = app.machines_scroll.min(all.len().saturating_sub(height));
    let below = all.len().saturating_sub(offset + height);
    let mut out: Vec<_> = all.into_iter().skip(offset).take(height).collect();
    if below > 0 {
        out.pop();
        out.push(Line::styled(
            format!("{INDENT}↓ {} more", below + 1),
            grey(),
        ));
    }
    out
}

pub(super) fn machine_lines(app: &App, width: usize, now_ms: u64) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let name_w = app
        .snap
        .machines
        .iter()
        .map(|m| m.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut lost = lost_plugins(&app.snap.machines);
    for m in &app.snap.machines {
        one_machine(app, m, (name_w, width), now_ms, &mut lost, &mut out);
        out.push(Line::raw(""));
    }
    out.pop();
    if out.is_empty() {
        out.push(Line::styled("  no machines have joined yet", grey()));
    }
    out.into_iter().map(|l| fit(l, width)).collect()
}

/// `update to 1.71.0 failed, still on 1.70.0`.
fn failed_words(p: &UpdateProblem) -> String {
    match p.still() {
        Some(on) => format!("{}, {on}", p.what()),
        None => p.what(),
    }
}

/// Lines a failure's reason may take.
const REASON_LINES: usize = 2;

/// Under a machine whose update failed: why, and what is next.
fn failed_lines(p: &UpdateProblem, local: bool, width: usize, out: &mut Vec<Line<'static>>) {
    let room = width.saturating_sub(INDENT.len());
    if let Some(why) = &p.reason {
        let mut lines = super::model::wrap(why, room);
        if lines.len() > REASON_LINES {
            lines.truncate(REASON_LINES);
            let last = lines.last_mut().expect("some");
            *last = truncate(&format!("{last} …"), room);
        }
        let amber = Style::new().fg(AMBER);
        out.extend(
            lines
                .into_iter()
                .map(|l| Line::styled(format!("{INDENT}{l}"), amber)),
        );
    }
    let next = match (p.offline, local) {
        (true, true) => "run pooltime agent doctor".to_owned(),
        (true, false) => format!("check that it is on, then {}", p.todo()),
        (false, _) => format!("{} to try again", p.todo()),
    };
    // A command that is cut is no use; who waits says so itself.
    let next = match p.waits().map(|w| format!("{w} · {next}")) {
        Some(all) if all.chars().count() <= room => all,
        _ => next,
    };
    out.push(Line::styled(format!("{INDENT}{next}"), grey()));
}

/// `update to 1.84.0 on its way`, or what keeps it from coming, and whether that needs a look.
fn update_text(u: &MachineUpdate) -> Option<(String, bool)> {
    if !u.auto_update {
        return None;
    }
    // What Homebrew was told not to look for never comes by itself.
    let stuck = u.detail.as_deref().unwrap_or_default();
    let stuck = stuck.contains("HOMEBREW_NO_AUTO_UPDATE");
    match (u.state, &u.target) {
        (UpdateState::Behind | UpdateState::Deferred, Some(to)) if !stuck => {
            Some((format!("update to {to} on its way"), false))
        }
        (
            UpdateState::Behind
            | UpdateState::Deferred
            | UpdateState::Failed
            | UpdateState::Blocked,
            _,
        ) => Some((crate::fleet::server::update::update_words(u), true)),
        _ => None,
    }
}

/// Sessions that did not resume that get rows of their own.
const NOT_RESUMED_ROWS: usize = 5;

/// A machine's last restart in a line: what it says, what of it needs a look, and what goes first when
/// there is no room.
fn restart_words(r: &RestartResult, now_ms: u64) -> (String, Option<String>, Option<String>) {
    let ago = age(now_ms, Some(r.at));
    let mut text = match (r.rebooted, r.down_ms) {
        (true, Some(ms)) => {
            let down = crate::util::human_duration(std::time::Duration::from_millis(ms));
            format!("restarted {ago} ago, down {down}")
        }
        (true, None) => format!("restarted {ago} ago"),
        (false, _) => format!("sessions were cut off {ago} ago"),
    };
    let failed = r.failed.len() as u32;
    let all = r.resumed + r.to_come + failed;
    match all {
        0 => text.push_str(" · no session to resume"),
        1 => text.push_str(&format!(" · {} of 1 session resumed", r.resumed)),
        n => text.push_str(&format!(" · {} of {n} sessions resumed", r.resumed)),
    }
    if r.to_come > 0 {
        text.push_str(&format!(", {} to come", r.to_come));
    }
    let others = match (r.others, all) {
        (0, _) => None,
        (n, 0) => Some(format!("{n} idle or done")),
        (1, _) => Some("1 other idle or done".to_owned()),
        (n, _) => Some(format!("{n} others idle or done")),
    };
    (
        text,
        (failed > 0).then(|| format!("{failed} did not")),
        others,
    )
}

/// What the machine's last restart came to; each session that did not resume, why, and what to do.
fn restart_lines(m: &MachineInfo, now_ms: u64, width: usize, out: &mut Vec<Line<'static>>) {
    let Some(r) = &m.restart else {
        return;
    };
    let head = |r: &RestartResult| {
        let (text, look, others) = restart_words(r, now_ms);
        let mut line = Line::styled(format!("{INDENT}{text}"), grey());
        if let Some(l) = look {
            line.push_span(Span::raw(" · "));
            line.push_span(Span::styled(l, Style::new().fg(AMBER)));
        }
        (line, others)
    };
    let (mut line, others) = head(r);
    if line.width() > width {
        // For how long it was down says the least.
        let short = RestartResult {
            down_ms: None,
            ..r.clone()
        };
        line = head(&short).0;
    }
    if let Some(o) = others.map(|o| format!(" · {o}")) {
        if line.width() + o.chars().count() <= width {
            line.push_span(Span::raw(o));
        }
    }
    out.push(line);
    // A line that says "1 more" takes the room of that one.
    let shown = match r.failed.len() {
        n if n <= NOT_RESUMED_ROWS + 1 => n,
        _ => NOT_RESUMED_ROWS,
    };
    for s in &r.failed[..shown] {
        not_resumed(s, width, out);
    }
    if r.failed.len() > shown {
        let more = r.failed.len() - shown;
        let text = format!(
            "{INDENT}+ {more} more · pooltime agent doctor on {} lists them",
            m.name
        );
        out.push(Line::styled(text, grey()));
    }
}

/// In one line if it fits, else the name has one to itself.
fn not_resumed(s: &NotResumed, width: usize, out: &mut Vec<Line<'static>>) {
    let name = Span::styled(format!("{INDENT}{}", s.name), Style::new().fg(AMBER));
    let why = format!("was {} · {}", s.was, s.why);
    let next = s.next.as_ref().map(|n| format!(" · {n}"));
    let next = Span::styled(next.unwrap_or_default(), grey());
    let one = Line::from(vec![
        name.clone(),
        Span::raw(format!(" · {why}")),
        next.clone(),
    ]);
    if one.width() <= width {
        out.push(one);
        return;
    }
    out.push(Line::from(name));
    let two = Line::from(vec![Span::raw(format!("{INDENT}  {why}")), next.clone()]);
    if two.width() <= width {
        out.push(two);
        return;
    }
    // What to do is never cut.
    out.push(Line::raw(format!("{INDENT}  {why}")));
    let next = next.content.trim_start_matches(" · ").to_owned();
    if !next.is_empty() {
        out.push(Line::styled(format!("{INDENT}  {next}"), grey()));
    }
}

/// What the list says above its rows about sessions of `m` that did not resume, in `width` columns. One
/// alone is named where it can be found in the list, and something can be done about it there.
pub(super) fn restart_banner(app: &App, m: &MachineInfo, width: usize) -> Option<String> {
    let r = m.restart.as_ref().filter(|_| m.online)?;
    let listed = |id: &str| {
        let mut all = app.snap.sessions.iter();
        all.any(|s| s.info.session_id == id && app.profile.matches(&s.info))
    };
    if let [one] = r.failed.as_slice() {
        if let Some(next) = one.next.as_ref().filter(|_| listed(&one.session_id)) {
            let line = |name: &str| format!("{}: {name} did not resume · {next}", m.name);
            let room = width.saturating_sub(line("").chars().count());
            return Some(line(&truncate(&one.name, room)));
        }
    }
    let n = match r.failed.len() {
        0 => return None,
        1 => "1 session".to_owned(),
        n => format!("{n} sessions"),
    };
    // The list by folder comes before the machines.
    let keys = match app.mode {
        super::model::ViewMode::State => "ctrl+s twice",
        _ => "ctrl+s",
    };
    let line = format!("{}: {n} did not resume · {keys}", m.name);
    let all = format!("{line} to see the machines");
    Some(if all.width() <= width { all } else { line })
}

/// `lost`: what is said once for the whole fleet, under the first machine it is about.
fn one_machine(
    app: &App,
    m: &MachineInfo,
    (name_w, width): (usize, usize),
    now_ms: u64,
    lost: &mut Option<String>,
    out: &mut Vec<Line<'static>>,
) {
    let (glyph, color) = if m.online {
        ("●", GREEN)
    } else {
        ("○", GREY)
    };
    let mut spans = vec![
        Span::styled(format!("  {glyph} "), Style::new().fg(color)),
        Span::styled(
            pad(&m.name, name_w + 2),
            Style::new().add_modifier(Modifier::BOLD),
        ),
    ];
    let amber = Style::new().fg(AMBER);
    let problem = app.snap.update_problem.as_ref();
    let failed = problem.filter(|p| p.machine == m.name);
    let local = app.local_machine() == Some(m.name.as_str());
    if !m.online {
        let (text, style) = match failed {
            Some(p) if p.offline && local => {
                let v = &p.version;
                (
                    format!("agent not connected since its update to {v}"),
                    amber,
                )
            }
            Some(p) if p.offline => (p.what(), amber),
            _ if local => ("agent not connected".to_owned(), amber),
            _ => ("offline".to_owned(), grey()),
        };
        spans.push(Span::styled(text, style));
        // It failed, and was turned off since.
        if let Some(p) = failed.filter(|p| !p.offline) {
            spans.push(Span::styled(format!(" · {}", failed_words(p)), amber));
        }
        out.push(Line::from(spans));
        if let Some(p) = failed {
            failed_lines(p, local, width, out);
        }
        return;
    }
    let s = strain(m);
    for (i, (text, look)) in health(m, &s).into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", grey()));
        }
        spans.push(Span::styled(text, amber_if(look)));
    }
    // The disk is the health line's last part.
    if let Some((_, share)) = disk_free(m).filter(|(_, s)| (DISK_LOW..DISK_HALF).contains(s)) {
        spans.push(Span::raw(format!(" ({}%)", percent(share))));
    }
    // Only an update that is on its way or needs a look.
    let update = if let Some(p) = failed {
        Some((failed_words(p), amber))
    } else if let Some(p) = problem.filter(|p| p.waiting.contains(&m.name)) {
        Some((format!("waits for {} to update", p.machine), grey()))
    } else {
        let text = m.update.as_ref().and_then(update_text);
        text.map(|(text, look)| (text, amber_if(look)))
    };
    // Under the machine where its line has no room for all of it.
    let mut under = None;
    if let Some((text, style)) = update {
        let used: usize = spans.iter().map(Span::width).sum();
        if used + 3 + text.width() <= width {
            spans.push(Span::styled(format!(" · {text}"), style));
        } else {
            under = Some((text, style));
        }
    }
    let versions: Vec<String> = [
        m.cc_version.as_ref().map(|v| format!("Claude Code {v}")),
        m.pooltime_version
            .as_ref()
            .filter(|_| failed.is_none())
            .map(|v| format!("pooltime {v}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    let text = format!("   {}", versions.join(" · "));
    // The first thing to go when there is no room.
    if !versions.is_empty() && used + text.chars().count() <= width {
        spans.push(Span::styled(text, dark()));
    }
    out.push(Line::from(spans));
    if let Some((text, style)) = under {
        wrapped(&text, INDENT, style, width, out);
    }
    if let Some(p) = failed {
        failed_lines(p, local, width, out);
    }
    if let Some(slow) = slow_text(m, &s) {
        let lines = super::model::wrap(&slow, width.saturating_sub(INDENT.len()));
        let lines = lines.into_iter();
        out.extend(lines.map(|l| Line::styled(format!("{INDENT}{l}"), amber)));
    }
    restart_lines(m, now_ms, width, out);
    out.extend(usage_lines(app, m, &s, width));
    let count = |g: Group| {
        app.snap
            .sessions
            .iter()
            .filter(|s| s.machine == m.name && state_group(&s.info) == g)
            .count()
    };
    let mut line = format!(
        "{INDENT}{} working · {} waiting",
        count(Group::Working),
        count(Group::NeedsInput),
    );
    let idle = count(Group::Idle);
    if idle > 0 {
        line.push_str(&format!(" · {idle} idle"));
    }
    line.push_str(&format!(" · {} done", count(Group::Completed)));
    let scheduled = count(Group::Scheduled);
    if scheduled > 0 {
        line.push_str(&format!(" · {scheduled} scheduled"));
    }
    out.push(Line::styled(line, grey()));
    housekeeping(app, m, width, now_ms, lost, out);
    disk_lines(m, now_ms, width, out);
}

/// Worktrees, open shells, shared files and deploy keys.
fn housekeeping(
    app: &App,
    m: &MachineInfo,
    width: usize,
    now_ms: u64,
    lost: &mut Option<String>,
    out: &mut Vec<Line<'static>>,
) {
    let r = &m.resources;
    if !r.worktrees.is_empty() {
        let total: u64 = r.worktrees.iter().filter_map(|w| w.bytes).sum();
        let removable: Vec<_> = r.worktrees.iter().filter(|w| w.removable).collect();
        let mut text = format!(
            "{} ({})",
            counted(r.worktrees.len(), "worktree"),
            human_bytes(total, true)
        );
        if !removable.is_empty() {
            let reclaim = r
                .reclaimable_bytes
                .unwrap_or_else(|| removable.iter().filter_map(|w| w.bytes).sum());
            text.push_str(&format!(
                " · {} safe to remove ({})",
                removable.len(),
                human_bytes(reclaim, true)
            ));
        }
        let dirty = r.worktrees.iter().filter(|w| w.dirty || w.unpushed).count();
        if dirty > 0 {
            text.push_str(&format!(" · {dirty} with unsaved work"));
        }
        wrapped(&text, INDENT, grey(), width, out);
    }
    // Shells open on this machine through the fleet server, from whom and for how long.
    for sh in app.snap.ssh_sessions.iter().filter(|s| s.machine == m.name) {
        out.push(Line::styled(
            format!(
                "{INDENT}ssh from {} · {}",
                sh.from,
                age(now_ms, Some(sh.since_ms))
            ),
            Style::new().fg(AMBER),
        ));
    }
    if let Some(sh) = &r.share {
        share_lines(sh, &m.name, run_on(app, m), width, out);
        if sh.online && !sh.lost_plugins.is_empty() {
            if let Some(text) = lost.take() {
                problem_lines(&text, &format!("{INDENT}  "), width, out);
            }
        }
    }
    if let Some(l) = &r.secrets_login {
        let (text, warn) = secrets_login_text(l);
        wrapped(&text, INDENT, amber_if(warn), width, out);
    }
}

/// What takes a disk's space when less than half of it is free, and what the cleanup removed.
fn disk_lines(m: &MachineInfo, now_ms: u64, width: usize, out: &mut Vec<Line<'static>>) {
    let r = &m.resources;
    if let Some((_, share)) = disk_free(m).filter(|(_, s)| *s < DISK_HALF) {
        for (label, trimmed) in [("pooltime clears  ", true), ("pooltime keeps   ", false)] {
            let mut uses: Vec<&DiskUse> = r
                .disk_use
                .iter()
                .filter(|u| u.trimmed == trimmed && u.bytes > 0)
                .collect();
            if uses.is_empty() {
                continue;
            }
            uses.sort_by_key(|u| std::cmp::Reverse(u.bytes));
            let room = width.saturating_sub(INDENT.len() + label.len());
            out.push(Line::from(vec![
                Span::styled(format!("{INDENT}{label}"), dark()),
                Span::styled(
                    disk_uses(&uses, room),
                    // Only the owner can free what pooltime keeps.
                    amber_if(!trimmed && share < DISK_LOW),
                ),
            ]));
        }
    }
    if let Some(text) = cleaned_text(&r.cleaned, now_ms, width.saturating_sub(INDENT.len())) {
        out.push(Line::styled(format!("{INDENT}{text}"), dark()));
    }
}

/// `Gradle 129 GB · Worktrees 126 GB · + 2 smaller 9 GB`: as many names as fit, at least one.
fn disk_uses(uses: &[&DiskUse], room: usize) -> String {
    let text = |shown: usize| {
        let mut parts: Vec<String> = uses[..shown]
            .iter()
            .map(|u| format!("{} {}", u.name, short_bytes(u.bytes)))
            .collect();
        let rest = &uses[shown..];
        if !rest.is_empty() {
            let bytes = rest.iter().map(|u| u.bytes).sum();
            parts.push(format!("+ {} smaller {}", rest.len(), short_bytes(bytes)));
        }
        parts.join(" · ")
    };
    (1..=uses.len())
        .rev()
        .map(text)
        .find(|t| t.chars().count() <= room)
        .unwrap_or_else(|| text(1))
}

/// A folder's name, and the one it is in where the name alone says nothing (`daemon/9.9.2`,
/// `.gradle/.tmp`). The app's `cleanedName`.
fn cleaned_name(path: &str) -> &str {
    let last = path.rfind('/').map_or(0, |i| i + 1);
    if !path[last..].starts_with(|c: char| c == '.' || c.is_ascii_digit()) {
        return &path[last..];
    }
    let above = path[..last.saturating_sub(1)].rfind('/');
    &path[above.map_or(0, |i| i + 1)..]
}

/// The most a machine reports of its cleanups ([`Resources::cleaned`]).
const CLEANED_KEPT: usize = 20;

/// The day's total when there was more than one cleanup, then the last one; its reason only when
/// it fits. `cleaned` is most recent first.
fn cleaned_text(cleaned: &[Cleanup], now_ms: u64, room: usize) -> Option<String> {
    let last = cleaned.first()?;
    let day: Vec<_> = cleaned
        .iter()
        .filter(|c| now_ms.saturating_sub(c.at) < 24 * 3_600_000)
        .collect();
    let mut text = "cleaned ".to_owned();
    if day.len() > 1 {
        let total = short_bytes(day.iter().map(|c| c.bytes).sum());
        // Older ones of the day are no longer reported.
        let over = if day.len() >= CLEANED_KEPT {
            "over "
        } else {
            ""
        };
        text.push_str(&format!("{over}{total} in 24h · "));
    }
    let name = cleaned_name(&last.path);
    let ago = age(now_ms, Some(last.at));
    let bytes = short_bytes(last.bytes);
    text.push_str(&format!("{name} {ago} ago ({bytes}"));
    let full = format!("{text}, {})", last.reason);
    Some(if full.chars().count() <= room {
        full
    } else {
        text + ")"
    })
}

/// A machine's Bitwarden login for `pooltime secrets`, in words, and whether it needs a look.
pub(super) fn secrets_login_text(l: &crate::fleet::proto::SecretsLoginStatus) -> (String, bool) {
    let has = match l.state.as_str() {
        "fleet" => "the fleet's Bitwarden login",
        "own" if l.pending => "a Bitwarden login typed here (the fleet's replaces it)",
        "own" if l.takes => "a Bitwarden login typed here",
        "own" => "its own Bitwarden login",
        _ => "no Bitwarden login",
    };
    match (&l.problem, &l.note) {
        (Some(p), _) => (format!("deploy keys: {has} · {p}"), true),
        (None, Some(n)) => (format!("deploy keys: {has} · {n}"), false),
        (None, None) => (format!("deploy keys: {has}"), false),
    }
}

/// The most problems with the shared files said under one machine.
const PROBLEMS_SHOWN: usize = 4;

/// The plugins that can't be installed on any machine, and the repos that want each.
fn lost_plugins(machines: &[MachineInfo]) -> Option<String> {
    let mut lost: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let shares = machines.iter().filter(|m| m.online);
    let shares = shares.filter_map(|m| m.resources.share.as_ref().filter(|s| s.online));
    for p in shares.clone().flat_map(|s| &s.lost_plugins) {
        let repos = lost.entry(&p.id).or_default();
        repos.extend(p.repo.as_deref());
    }
    let what = match lost.len() {
        0 => return None,
        1 => "1 plugin can't be installed, as no machine knows its marketplace".to_owned(),
        n => format!("{n} plugins can't be installed, as no machine knows their marketplaces"),
    };
    let project = lost.values().any(|repos| !repos.is_empty());
    // In the profile's own settings.
    let there = shares
        .flat_map(|s| &s.lost_plugins)
        .any(|p| p.repo.is_none());
    let off = match (there, project) {
        (true, false) => "there",
        (true, true) => "there or in the project's .claude settings",
        (false, _) => "in the project's .claude settings",
    };
    let each: Vec<String> = lost
        .into_iter()
        .map(|(id, repos)| match repos.is_empty() {
            true => id.to_owned(),
            false => {
                let repos: Vec<&str> = repos.into_iter().collect();
                format!("{id} (for {})", repos.join(", "))
            }
        })
        .collect();
    Some(format!(
        "{what}: {} · add the marketplace to extraKnownMarketplaces in the profile's \
         settings.json, or turn the plugin off {off}",
        each.join(", ")
    ))
}

/// A machine's shared Claude files in a line, then what is wrong with them. `on` and `own`: how a
/// command is run there ([`run_on`]).
fn share_lines(
    sh: &crate::fleet::proto::ShareStatus,
    name: &str,
    (on, own): (String, String),
    width: usize,
    out: &mut Vec<Line<'static>>,
) {
    if !sh.online {
        let text = match (sh.server, sh.error.as_deref()) {
            (true, why) => why.unwrap_or("fleet server unreachable").to_owned(),
            (false, why) => format!("{} ({})", why.unwrap_or("share not mounted"), sh.dir),
        };
        problem_lines(&format!("claude files: {text}"), INDENT, width, out);
        return;
    }
    let role = if sh.seed { "seed" } else { "shared" };
    let (mut text, place) = if sh.server {
        let text = format!(
            "claude files {role} via the fleet server · {}",
            counted(sh.files as usize, "file")
        );
        (text, "on the server")
    } else {
        let text = format!(
            "claude files {role} via {} · {} linked",
            sh.dir,
            counted(sh.linked as usize, "folder")
        );
        (text, "in the share")
    };
    match sh.conflicts.len() {
        0 => {}
        1 => text.push_str(&format!(" · 1 conflict kept {place}")),
        n => text.push_str(&format!(" · {n} conflicts kept {place}")),
    }
    let look = amber_if(!sh.conflicts.is_empty());
    wrapped(&text, INDENT, look, width, out);
    let under = format!("{INDENT}  ");
    // Agents write the command as for a machine that takes shells.
    let ssh = format!(": pooltime ssh {name} -- ");
    let direct = format!("{on}: {own}");
    for p in sh.problems.iter().take(PROBLEMS_SHOWN) {
        problem_lines(&p.replace(&ssh, &direct), &under, width, out);
    }
    if sh.problems.len() > PROBLEMS_SHOWN {
        let more = sh.problems.len() - PROBLEMS_SHOWN;
        out.push(Line::styled(format!("{under}+ {more} more"), grey()));
    }
}

/// `1 file`, `2 files`.
fn counted(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// `what is wrong · what to do`, as agents write a problem.
fn what_and_todo(problem: &str) -> (&str, Option<&str>) {
    match problem.split_once(" · ") {
        Some((what, todo)) => (what, Some(todo)),
        None => (problem, None),
    }
}

/// A problem and what to do about it: in one line, or a line or more each.
fn problem_lines(problem: &str, indent: &str, width: usize, out: &mut Vec<Line<'static>>) {
    let (what, todo) = what_and_todo(problem);
    let amber = Style::new().fg(AMBER);
    if let Some(todo) = todo {
        if indent.len() + problem.chars().count() <= width {
            out.push(Line::from(vec![
                Span::styled(format!("{indent}{what}"), amber),
                Span::styled(format!(" · {todo}"), dark()),
            ]));
            return;
        }
    }
    wrapped(what, indent, amber, width, out);
    let Some(todo) = todo else {
        return;
    };
    // A command that is broken over two lines can't be copied.
    match todo.split_once(": pooltime ") {
        Some((lead, command)) if indent.len() + todo.chars().count() > width => {
            wrapped(&format!("{lead}:"), indent, dark(), width, out);
            let command = format!("pooltime {command}");
            wrapped(&command, &format!("{indent}  "), dark(), width, out);
        }
        _ => wrapped(todo, indent, dark(), width, out),
    }
}

fn wrapped(text: &str, indent: &str, style: Style, width: usize, out: &mut Vec<Line<'static>>) {
    let room = width.saturating_sub(indent.len());
    out.extend(
        super::model::wrap(text, room)
            .into_iter()
            .map(|l| Line::styled(format!("{indent}{l}"), style)),
    );
}
