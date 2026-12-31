use std::io::Write as _;
use std::sync::Arc;

use serde_json::{json, Value};

use super::*;
use crate::fleet::agent::profiles::fake::FakeProfiles;
use crate::fleet::list::Source;
use crate::fleet::proto::MachineReport;
use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
use crate::fleet::server::{FleetState, Settings};

const ID: &str = "aaaa1111-0000-0000-0000-000000000001";

/// A machine with one session of `o/shop`, and its server, which has a list for that project.
struct Rig {
    fake: FakeProfiles,
    set: ProfileSet,
    _dir: tempfile::TempDir,
    state: Arc<FleetState>,
    list: String,
    link: Link,
    words: Words,
}

fn machine(state: &FleetState, name: &str) -> String {
    let url = "https://fleet.example";
    let auth = &state.auth;
    let code = auth.create_join_code(Role::Machine, name, JOIN_TTL, url, CodeTrust::System);
    let code = JoinCode::decode(&code.unwrap()).unwrap().code;
    auth.redeem(&code).unwrap().0
}

async fn serve(state: &Arc<FleetState>) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let app = crate::fleet::server::router(state.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

fn row(id: &str, text: &str) -> Value {
    let at = time::OffsetDateTime::now_utc() + time::Duration::seconds(1);
    let at = at.format(&time::format_description::well_known::Rfc3339);
    json!({"type": "user", "uuid": id, "timestamp": at.unwrap(), "origin": {"kind": "human"},
           "promptSource": "typed", "message": {"role": "user", "content": text}})
}

impl Rig {
    async fn new() -> Rig {
        let fake = FakeProfiles::new(&[".claude"]);
        let set = fake.set();
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("fleet.db");
        let settings = Settings {
            fleet_db: Some(db.clone()),
            ..Settings::default()
        };
        let state = FleetState::new(FleetAuth::open(&db).unwrap(), settings);
        let lists = state.lists.clone().unwrap();
        let list = lists
            .make(&set.default().id, "o/shop", "Shop", 1)
            .unwrap()
            .id;
        let link = Link::plain(&serve(&state).await, &machine(&state, "m1"));
        std::fs::create_dir_all(fake.dir(0).join("projects/-w-shop")).unwrap();
        Rig {
            fake,
            set,
            _dir: dir,
            state,
            list,
            link,
            words: Words::default(),
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.fake.root().join("fleet")
    }

    fn transcript(&self, id: &str) -> PathBuf {
        let folder = self.fake.dir(0).join("projects/-w-shop");
        folder.join(format!("{id}.jsonl"))
    }

    fn types(&self, file: &str, id: &str, text: &str) {
        let path = self.transcript(file);
        let mut f = std::fs::File::options()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(f, "{}", row(id, text)).unwrap();
    }

    /// Report as `machine` through `link`, with the session or without it.
    async fn report(&self, words: &Words, (machine, link): (&str, &Link), there: bool) {
        let s = SessionInfo {
            session_id: ID.into(),
            job_id: "aaaa1111".into(),
            project: "o/shop".into(),
            profile: Some(self.set.default().id.clone()),
            ..SessionInfo::default()
        };
        let sessions = if there { vec![s] } else { vec![] };
        let r = MachineReport {
            machine: machine.into(),
            sessions: sessions.clone(),
            ..MachineReport::default()
        };
        let path = "/fleet/v1/report";
        let answer = link.send(reqwest::Method::POST, path, Some(&r), SEND).await;
        let answer: crate::fleet::proto::ReportAnswer = answer.unwrap().json().await.unwrap();
        words.want(answer.words, &sessions, &self.set);
    }

    async fn here(&self, there: bool) {
        self.report(&self.words, ("m1", &self.link), there).await;
    }

    async fn look(&self) -> bool {
        self.words.look(&self.link, &self.state_dir()).await
    }

    fn kept(&self) -> Vec<String> {
        let l = self
            .state
            .lists
            .clone()
            .unwrap()
            .read(&self.list)
            .unwrap()
            .1;
        assert!(l.messages.values().all(|m| m.source == Source::Typed));
        l.messages.into_values().map(|m| m.text).collect()
    }
}

/// From the conversation to the list, once: over a restart of the agent, a new file of the same
/// session, and the last words before it is gone.
#[tokio::test]
async fn what_is_typed_gets_to_the_list_once() {
    let r = Rig::new().await;
    r.types(ID, "a", "paint it");
    assert!(r.look().await);
    assert!(r.kept().is_empty(), "nobody asked for it");
    r.here(true).await;
    r.look().await;
    r.types(ID, "b", "ok");
    r.look().await;
    r.look().await;
    assert_eq!(r.kept(), ["paint it", "ok"]);
    // Restarted: it goes on where it was, and without its notes from the start.
    for file in [true, false] {
        if !file {
            std::fs::remove_file(r.state_dir().join(FILE)).unwrap();
        }
        let anew = Words::default();
        anew.load(&r.state_dir());
        assert_eq!(anew.known().places.is_empty(), !file);
        r.report(&anew, ("m1", &r.link), true).await;
        anew.look(&r.link, &r.state_dir()).await;
    }
    assert_eq!(r.kept().len(), 2);
    // It goes on in another file, and something was typed in the old one before that was seen.
    let job = r.fake.dir(0).join("jobs/aaaa1111");
    std::fs::create_dir_all(&job).unwrap();
    let next = "bbbb2222-0000-0000-0000-000000000002";
    r.types(ID, "c", "and the roof");
    r.types(next, "b", "ok");
    r.types(next, "d", "red");
    let state = json!({"sessionId": ID, "resumeSessionId": next, "name": "x"});
    std::fs::write(job.join("state.json"), state.to_string()).unwrap();
    r.look().await;
    assert_eq!(r.kept()[2..], ["and the roof", "red"]);
    // Removed right after.
    r.types(next, "e", "thanks, bye");
    r.here(false).await;
    r.look().await;
    assert_eq!(r.kept()[4..], ["thanks, bye"]);
    assert!(r.words.known().places.is_empty());
}

#[tokio::test]
async fn the_last_words_go_before_the_session_does() {
    let r = Rig::new().await;
    r.here(true).await;
    r.types(ID, "a", "never mind");
    r.words.last(&r.link, ID).await;
    std::fs::remove_file(r.transcript(ID)).unwrap();
    assert_eq!(r.kept(), ["never mind"]);
    r.here(false).await;
    assert!(r.look().await);
    assert!(r.words.known().places.is_empty());
    r.words.last(&r.link, "another").await;
}

/// What a server that is away didn't take is sent when it is back, also when the session is gone by
/// then and the agent was restarted.
#[tokio::test]
async fn nothing_is_lost_while_the_server_is_away() {
    let r = Rig::new().await;
    r.here(true).await;
    r.types(ID, "a", "paint it");
    let away = Link::plain("http://127.0.0.1:9", "t");
    assert!(!r.words.look(&away, &r.state_dir()).await);
    let anew = Words::default();
    anew.load(&r.state_dir());
    assert!(anew.look(&r.link, &r.state_dir()).await);
    assert!(r.kept().is_empty(), "not before it has reported");
    r.report(&anew, ("m1", &r.link), false).await;
    anew.look(&r.link, &r.state_dir()).await;
    assert_eq!(r.kept(), ["paint it"]);
}

/// Another machine has the conversation with all its rows.
#[tokio::test]
async fn a_moved_session_says_nothing_twice() {
    let r = Rig::new().await;
    r.here(true).await;
    r.types(ID, "a", "paint it");
    r.look().await;
    r.types(ID, "b", "faster");
    let (m2, words) = (
        Link::plain(&serve(&r.state).await, &machine(&r.state, "m2")),
        Words::default(),
    );
    r.report(&words, ("m2", &m2), true).await;
    let its = tempfile::tempdir().unwrap();
    words.look(&m2, its.path()).await;
    r.look().await;
    assert_eq!(r.kept(), ["paint it", "faster"]);
    // The list is gone: nothing is read any more.
    r.state.lists.clone().unwrap().delete(&r.list).unwrap();
    r.types(ID, "c", "hello?");
    r.look().await;
    assert!(r.words.known().places.is_empty());
}

/// A list that can't be read keeps back no other's words.
#[tokio::test]
async fn one_that_is_refused_holds_up_no_other() {
    use axum::{http::StatusCode, routing::post, Json, Router};
    let r = Rig::new().await;
    let got: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = got.clone();
    let take = move |Json(h): Json<Heard>| async move {
        if h.session == ID {
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
        log.lock().unwrap().push(h.typed[0].text.clone());
        StatusCode::NO_CONTENT
    };
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = Link::plain(&format!("http://{}", l.local_addr().unwrap()), "t");
    let app = Router::new().route(PATH, post(take));
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let next = "bbbb2222-0000-0000-0000-000000000002";
    let of = |id: &str| SessionInfo {
        session_id: id.into(),
        job_id: id[..8].into(),
        ..SessionInfo::default()
    };
    let want = |id: &str| Wanted {
        session: id.into(),
        list: "l".into(),
        since: 0,
    };
    r.types(ID, "a", "lost?");
    r.types(next, "b", "paint it");
    let words = &r.words;
    words.want(vec![want(ID), want(next)], &[of(ID), of(next)], &r.set);
    assert!(!words.look(&link, &r.state_dir()).await);
    assert_eq!(*got.lock().unwrap(), ["paint it"]);
    assert_eq!(words.known().places[ID].to, 0, "it is sent again");
}
