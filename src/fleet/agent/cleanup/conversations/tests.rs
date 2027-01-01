use std::cell::{Cell, RefCell};

use serde_json::json;

use super::*;
use crate::fleet::agent::cleanup::{live, open_files};

const GONE: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const LISTED: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const DAY: u64 = 86_400;

/// A machine with one profile that lists [`LISTED`].
struct World {
    tmp: tempfile::TempDir,
    now: SystemTime,
    ids: RefCell<Option<Vec<&'static str>>>,
    commands: RefCell<Option<Vec<String>>>,
    open: RefCell<Option<Vec<PathBuf>>>,
    /// Runs at the look after the text was saved.
    meanwhile: Cell<Option<fn(&World)>>,
    looks: Cell<usize>,
}

impl Live for World {
    fn cwds(&self) -> Option<Vec<PathBuf>> {
        None
    }
    fn commands(&self) -> Option<Vec<String>> {
        self.commands.borrow().clone()
    }
    fn snapshot(&self) -> live::Snapshot {
        live::Snapshot::default()
    }
    fn open(&self) -> Option<open_files::OpenFiles> {
        let paths = self.open.borrow().clone()?;
        Some(open_files::OpenFiles {
            paths: paths.into_iter().collect(),
            ..Default::default()
        })
    }
    fn listed(&self) -> Option<Vec<Listed>> {
        self.looks.set(self.looks.get() + 1);
        if self.looks.get() == 2 {
            if let Some(f) = self.meanwhile.get() {
                f(self);
            }
        }
        let ids = self.ids.borrow().clone()?;
        Some(vec![Listed {
            profile: self.profile(),
            ids: ids.into_iter().map(str::to_owned).collect(),
        }])
    }
}

impl World {
    /// Both sessions last wrote `ago` days ago, and are off the list for long.
    fn new(ago: u64) -> World {
        let w = World {
            tmp: tempfile::tempdir().unwrap(),
            now: SystemTime::now(),
            ids: RefCell::new(Some(vec![LISTED])),
            commands: RefCell::new(Some(Vec::new())),
            open: RefCell::new(Some(Vec::new())),
            meanwhile: Cell::new(None),
            looks: Cell::new(0),
        };
        for id in [GONE, LISTED] {
            w.put(&format!("{id}.jsonl"), &said("hello"), ago);
            w.put(&format!("{id}/subagents/agent-a1.jsonl"), &said("sub"), ago);
            w.put(&format!("{id}/subagents/agent-a1.meta.json"), "{}", ago);
            w.put(&format!("{id}/tool-results/t.txt"), "output", ago);
        }
        w.put("memory/note.md", "note", ago);
        std::fs::create_dir_all(w.state()).unwrap();
        w.gone_since(9 * DAY);
        w
    }

    fn gone_since(&self, secs: u64) {
        let at = ms(self.now - Duration::from_secs(secs));
        let gone = json!({"looked": ms(self.now) - 60_000, "since": {GONE: at}});
        std::fs::write(self.state().join(GONE_FILE), gone.to_string()).unwrap();
    }

    fn profile(&self) -> PathBuf {
        self.tmp.path().join(".claude-a")
    }

    fn state(&self) -> PathBuf {
        self.tmp.path().join("state")
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.profile().join("projects/-w-app").join(rel)
    }

    fn put(&self, rel: &str, text: &str, ago: u64) {
        let p = self.at(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        let written = self.now - Duration::from_secs(ago * DAY + 60);
        File::open(&p).unwrap().set_modified(written).unwrap();
    }

    fn run(&self, policy: &CleanupConfig, dry: bool) -> PassReport {
        self.looks.set(0);
        let mut report = PassReport::default();
        let state = self.state();
        run(
            policy,
            &Setup::new(&state, self, self.now, dry),
            &mut report,
        );
        report
    }

    fn pass(&self) -> PassReport {
        self.run(&CleanupConfig::default(), false)
    }

    fn text(&self, rel: &str) -> Option<String> {
        let p = self
            .state()
            .join(TEXT_DIR)
            .join("claude-a/-w-app")
            .join(rel);
        let mut s = String::new();
        flate2::read::GzDecoder::new(File::open(p).ok()?)
            .read_to_string(&mut s)
            .unwrap();
        Some(s)
    }

    /// Whether the conversation and its extras of the session that is gone are there.
    fn left(&self) -> (bool, bool) {
        let extras = ["subagents/agent-a1.jsonl", "tool-results/t.txt"]
            .map(|e| self.at(&format!("{GONE}/{e}")).exists());
        assert_eq!(extras[0], extras[1]);
        (self.at(&format!("{GONE}.jsonl")).exists(), extras[0])
    }
}

fn said(text: &str) -> String {
    json!({"type": "user", "message": {"content": text}}).to_string() + "\n"
}

fn whys(r: &PassReport, action: Action) -> Vec<&str> {
    let of = r.decisions.iter().filter(|d| d.action == action);
    of.map(|d| d.why[0].as_str()).collect()
}

#[test]
fn extras_go_after_a_day_and_the_conversation_after_a_week_with_their_text_kept() {
    let w = World::new(2);
    let r = w.pass();
    assert_eq!(r.errors, Vec::<String>::new());
    assert_eq!(w.left(), (true, false));
    assert_eq!(r.removed.len(), 1);
    assert!(w
        .text(&format!("{GONE}/subagents/agent-a1.jsonl.gz"))
        .unwrap()
        .contains("sub"));
    let files = w.text(&format!("{GONE}/files.jsonl.gz")).unwrap();
    assert!(
        files.contains("output") && files.contains("agent-a1.meta.json"),
        "{files}"
    );
    assert_eq!(w.text(&format!("{GONE}.jsonl.gz")), None);

    let w = World::new(8);
    w.pass();
    assert_eq!(w.left(), (false, false));
    assert!(!w.at(GONE).exists());
    assert!(w
        .text(&format!("{GONE}.jsonl.gz"))
        .unwrap()
        .contains("hello"));
    // Listed ones, and what is no session's, keep every file.
    for rel in ["subagents/agent-a1.jsonl", "tool-results/t.txt"] {
        assert!(w.at(&format!("{LISTED}/{rel}")).exists());
    }
    assert!(w.at(&format!("{LISTED}.jsonl")).exists() && w.at("memory/note.md").exists());
}

#[test]
fn nothing_goes_within_a_day_of_the_last_write_or_of_leaving_the_list() {
    let w = World::new(0);
    w.pass();
    assert_eq!(w.left(), (true, true));

    let w = World::new(30);
    std::fs::remove_file(w.state().join(GONE_FILE)).unwrap();
    let r = w.pass();
    assert_eq!(w.left(), (true, true));
    assert!(whys(&r, Action::Kept).contains(&"on no list for less than a day"));
    // From then on its day counts, and starts again once it was listed.
    w.gone_since(DAY + 60);
    w.ids.replace(Some(vec![LISTED, GONE]));
    w.pass();
    w.ids.replace(Some(vec![LISTED]));
    w.pass();
    assert_eq!(w.left(), (true, true));
    w.gone_since(DAY + 60);
    w.pass();
    assert_eq!(w.left(), (false, false));
}

#[test]
fn a_session_that_a_job_a_running_one_or_a_move_names_stays() {
    let named = json!({ "resumeSessionId": GONE }).to_string();
    let files: [&dyn Fn(&World) -> PathBuf; 4] = [
        &|w| w.profile().join("jobs/12345678/state.json"),
        &|w| w.profile().join("jobs").join(&GONE[..8]).join("other.json"),
        &|w| w.profile().join("sessions/77.json"),
        &|w| w.state().join("moves/m1.json"),
    ];
    for f in files {
        let w = World::new(30);
        let p = f(&w);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, &named).unwrap();
        w.pass();
        assert_eq!(w.left(), (true, true), "{}", p.display());
    }
    // A job's folder is named by the start of the id, whatever its files say.
    let w = World::new(30);
    std::fs::create_dir_all(w.profile().join("jobs").join(&GONE[..8])).unwrap();
    w.pass();
    assert_eq!(w.left(), (true, true));
}

#[test]
fn whatever_is_unknown_keeps_everything() {
    let breaks: [&dyn Fn(&World); 3] = [
        &|w| drop(w.ids.replace(None)),
        &|w| drop(w.commands.replace(None)),
        &|w| drop(w.open.replace(None)),
    ];
    for b in breaks {
        let w = World::new(30);
        b(&w);
        let r = w.pass();
        assert_eq!(w.left(), (true, true));
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        assert!(!w.state().join(TEXT_DIR).exists(), "saved for nothing");
    }
}

#[test]
fn one_used_again_while_its_text_was_saved_stays() {
    let uses: [fn(&World); 4] = [
        |w| drop(w.ids.replace(Some(vec![LISTED, GONE]))),
        |w| {
            drop(
                w.commands
                    .replace(Some(vec![format!("claude --resume {GONE}")])),
            )
        },
        |w| drop(w.open.replace(Some(vec![w.at(&format!("{GONE}.jsonl"))]))),
        |w| w.put(&format!("{GONE}.jsonl"), &said("more, and later"), 0),
    ];
    for u in uses {
        let w = World::new(30);
        w.meanwhile.set(Some(u));
        let r = w.pass();
        assert_eq!(w.left(), (true, true));
        assert!(whys(&r, Action::Kept).contains(&"used again meanwhile"));
    }
}

#[test]
fn an_open_conversation_keeps_its_extras() {
    let w = World::new(2);
    w.open.replace(Some(vec![w.at(&format!("{GONE}.jsonl"))]));
    w.pass();
    assert_eq!(w.left(), (true, true));
}

#[test]
fn what_cannot_be_saved_stays() {
    let w = World::new(30);
    std::fs::write(w.state().join(TEXT_DIR), "in the way").unwrap();
    let r = w.pass();
    assert_eq!(w.left(), (true, true));
    assert_eq!(whys(&r, Action::Failed).len(), 1);
}

#[test]
fn text_saved_before_is_never_overwritten() {
    let w = World::new(30);
    w.pass();
    // The same again (it was saved, and the pass got no further) makes no second copy.
    for text in ["hello", "it came back and went on"] {
        w.put(&format!("{GONE}.jsonl"), &said(text), 30);
        w.gone_since(9 * DAY);
        w.pass();
        assert!(!w.at(&format!("{GONE}.jsonl")).exists());
    }
    let first = w.text(&format!("{GONE}.jsonl.gz")).unwrap();
    let second = w.text(&format!("{GONE}.jsonl.2.gz")).unwrap();
    assert!(first.contains("hello") && second.contains("went on"));
    assert_eq!(w.text(&format!("{GONE}.jsonl.3.gz")), None);
}

#[test]
fn text_goes_a_year_after_it_was_saved_unless_kept_for_good() {
    // Untouched for longer than that already.
    let mut w = World::new(400);
    w.pass();
    let text = format!("{GONE}.jsonl.gz");
    assert!(w.text(&text).is_some());
    w.now += Duration::from_secs(366 * DAY);
    let mut policy = CleanupConfig {
        conversation_text_days: 0,
        ..CleanupConfig::default()
    };
    w.run(&policy, false);
    assert!(w.text(&text).is_some());
    policy.conversation_text_days = 365;
    w.run(&policy, false);
    assert!(w.text(&text).is_none());
    assert!(w.at(&format!("{LISTED}.jsonl")).exists());
}

#[test]
fn zero_days_keeps_them() {
    let mut policy = CleanupConfig {
        conversation_days: 0,
        ..CleanupConfig::default()
    };
    let w = World::new(30);
    w.run(&policy, false);
    assert_eq!(w.left(), (true, false));
    policy.conversation_extras_days = 0;
    let w = World::new(30);
    w.run(&policy, false);
    assert_eq!(w.left(), (true, true));
}

#[test]
fn time_in_which_nobody_looked_does_not_count() {
    let mut w = World::new(30);
    w.gone_since(3600);
    // It may have been on the list all the while.
    w.now += Duration::from_secs(5 * DAY);
    w.pass();
    assert_eq!(w.left(), (true, true));
    for _ in 0..12 {
        w.now += Duration::from_secs(2 * 3600);
        w.pass();
    }
    assert_eq!(w.left(), (false, false));
}

#[test]
fn beside_a_listed_session_that_got_a_new_id_everything_stays() {
    let w = World::new(30);
    let job = w.profile().join("jobs/bbbbbbbb");
    std::fs::create_dir_all(&job).unwrap();
    let state = |now: &str| {
        let s = json!({"sessionId": LISTED, "resumeSessionId": now});
        std::fs::write(job.join("state.json"), s.to_string()).unwrap();
    };
    state("cccccccc-0000-4000-8000-000000000003");
    w.pass();
    assert_eq!(w.left(), (true, true));
    state(LISTED);
    w.gone_since(9 * DAY);
    w.pass();
    assert_eq!(w.left(), (false, false));
}

#[test]
fn dry_runs_report_mode_and_off_change_nothing() {
    let report = CleanupConfig {
        report_only: vec![ID.into()],
        ..CleanupConfig::default()
    };
    let off = CleanupConfig {
        off: vec![ID.into()],
        ..CleanupConfig::default()
    };
    for (policy, dry, would) in [
        (&CleanupConfig::default(), true, 1),
        (&report, false, 1),
        (&off, false, 0),
    ] {
        let w = World::new(30);
        let file = w.state().join(GONE_FILE);
        let before = std::fs::read(&file).unwrap();
        let r = w.run(policy, dry);
        assert_eq!(whys(&r, Action::WouldRemove).len(), would);
        assert_eq!(describe(&r.decisions).is_empty(), would == 0);
        assert_eq!(w.left(), (true, true));
        assert!(!w.state().join(TEXT_DIR).exists());
        // Report mode counts the day, or it would never have anything to report.
        assert_eq!(std::fs::read(&file).unwrap() == before, dry || would == 0);
    }
}

#[test]
fn a_dry_run_says_how_much_waits_and_until_when() {
    let day = |w: &World, d: u64| {
        let t = w.now - Duration::from_secs(60) + Duration::from_secs(d * DAY);
        time::OffsetDateTime::from(t).date().to_string()
    };
    // Written just now: the extras go first.
    let w = World::new(0);
    let r = w.run(&CleanupConfig::default(), true);
    let extras = CleanupConfig::default().conversation_extras_days;
    let waits = r.decisions.iter().find(|d| d.why[0].starts_with("not old"));
    let waits = waits.unwrap();
    assert_eq!(
        waits.why[0],
        format!("not old enough, goes on {}", day(&w, extras))
    );
    let extra = said("sub").len() + "{}".len() + "output".len();
    assert_eq!(waits.bytes, Some(extra as u64));
    // A pass says neither: its lines go into the log.
    assert!(whys(&w.pass(), Action::Kept).contains(&"not old enough"));
    // Only the conversation is left: that waits for its own time.
    std::fs::remove_dir_all(w.at(GONE)).unwrap();
    let r = w.run(&CleanupConfig::default(), true);
    let all = CleanupConfig::default().conversation_days;
    let waits = r.decisions.iter().find(|d| d.why[0].starts_with("not old"));
    assert!(waits.unwrap().why[0].ends_with(&day(&w, all)), "{waits:?}");
}

#[test]
fn links_are_neither_followed_nor_removed() {
    let w = World::new(30);
    let outside = w.tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("kept.txt"), "x").unwrap();
    std::fs::remove_dir_all(w.at(GONE)).unwrap();
    std::os::unix::fs::symlink(&outside, w.at(GONE)).unwrap();
    w.pass();
    assert!(outside.join("kept.txt").exists() && w.at(&format!("{GONE}.jsonl")).exists());

    // One inside the folder goes, what it points at stays.
    let w = World::new(30);
    let outside = w.tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("kept.txt"), "x").unwrap();
    let link = w.at(&format!("{GONE}/tool-results/l"));
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let old = filetime::FileTime::from_system_time(w.now - Duration::from_secs(30 * DAY));
    filetime::set_symlink_file_times(&link, old, old).unwrap();
    w.pass();
    assert_eq!(w.left(), (false, false));
    assert!(outside.join("kept.txt").exists());
}

#[test]
fn a_pass_out_of_time_leaves_the_rest_to_the_next() {
    let w = World::new(30);
    let state = w.state();
    let cx = Setup {
        save_for: Duration::ZERO,
        ..Setup::new(&state, &w, w.now, false)
    };
    run(&CleanupConfig::default(), &cx, &mut PassReport::default());
    assert_eq!(w.left(), (true, true));
    w.pass();
    assert_eq!(w.left(), (false, false));
}

#[test]
fn a_profile_that_shares_its_conversations_with_one_nobody_asks_is_left_alone() {
    let w = World::new(30);
    let other = |name: &str| {
        let p = w.tmp.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let (empty, own, linked) = (other(".claude-b"), other(".claude-c"), other(".claude-d"));
    std::fs::create_dir_all(own.join("projects")).unwrap();
    assert!(!shared(
        &w.profile(),
        &[w.profile(), empty.clone(), own.clone()]
    ));
    std::os::unix::fs::symlink(w.profile().join("projects"), linked.join("projects")).unwrap();
    assert!(shared(&w.profile(), &[empty, own, linked.clone()]));
    assert!(shared(&linked, &[w.profile()]));
}
