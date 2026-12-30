//! What a machine's last restart came to, on the machines screen and above the list.

use super::*;
use crate::fleet::proto::{Load, NotResumed, RestartResult};

const MIN: u64 = 60_000;

fn not_resumed(name: &str, why: &str, next: Option<&str>) -> NotResumed {
    NotResumed {
        session_id: format!("mini-1-{name}"),
        name: name.into(),
        why: why.into(),
        next: next.map(Into::into),
    }
}

fn ended(name: &str) -> NotResumed {
    let why = "started 3 times, ended each time";
    not_resumed(name, why, Some("message it to try again"))
}

fn folder_gone(name: &str) -> NotResumed {
    not_resumed(name, "its folder is gone", Some("remove it"))
}

fn result(ago: u64, resumed: u32, to_come: u32, failed: Vec<NotResumed>) -> RestartResult {
    RestartResult {
        at: NOW - ago,
        rebooted: true,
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
            ..Default::default()
        };
        m.resources.disk_free_bytes = Some(620 << 30);
        m.resources.disk_total_bytes = Some(994 << 30);
    }
    snap.machines[1].restart = restart;
    let mut a = app();
    a.set_snapshot(snap);
    a
}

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
        ("one", Some(result(420 * MIN, 4, 0, vec![ended("Fix the login flow")]))),
        ("starting", Some(result(MIN / 3, 2, 3, vec![]))),
        ("long", Some(result(420 * MIN, 9, 0, vec![ended(long), folder_gone(long)]))),
        ("none", Some(result(420 * MIN, 0, 0, vec![]))),
    ];
    for (name, r) in cases {
        for w in [80u16, 120] {
            for mode in [super::super::model::ViewMode::State, super::super::model::ViewMode::Machines] {
                let mut a = with(r.clone());
                a.mode = mode;
                let h = 20;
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
                println!("== {name} {w} {mode:?}\n{}", screen(&a, w, h));
            }
        }
    }
}
