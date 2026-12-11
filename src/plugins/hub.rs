//! One differ per source (D5): follows the source, turns each new snapshot into events once,
//! and fans them out to every subscription. A subscription's baseline and the events after it
//! are taken under one lock, so a plugin never misses or double-counts a change.

use std::sync::{Arc, Mutex};

use pooltime_plugin::Event;
use tokio::sync::broadcast;

use super::diff::{diff, source_status};
use super::now_ms;
use super::source::{Snap, Source, SourceState, Task};

const CAPACITY: usize = 4096;

struct State {
    snap: Option<Arc<Snap>>,
    /// Why the source is down, while it is.
    error: Option<String>,
    tx: broadcast::Sender<Arc<Event>>,
}

pub struct Hub {
    source: Arc<dyn Source>,
    state: Arc<Mutex<State>>,
    _follow: Task,
}

fn lock(m: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Hub {
    pub fn new(source: Arc<dyn Source>) -> Arc<Hub> {
        let (tx, _) = broadcast::channel(CAPACITY);
        let state = Arc::new(Mutex::new(State {
            snap: None,
            error: None,
            tx,
        }));
        let mut rx = source.subscribe();
        let st = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let cur = rx.borrow_and_update().clone();
                apply(&st, cur, now_ms());
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
        Arc::new(Hub {
            source,
            state,
            _follow: Task(task),
        })
    }

    pub fn source(&self) -> &Arc<dyn Source> {
        &self.source
    }

    /// The baseline (empty before the source first answered) and the events from then on.
    pub fn subscribe(&self) -> (Arc<Snap>, broadcast::Receiver<Arc<Event>>) {
        let st = lock(&self.state);
        (st.snap.clone().unwrap_or_default(), st.tx.subscribe())
    }

    /// The latest snapshot, or why there is none.
    pub fn current(&self) -> Result<Arc<Snap>, String> {
        let st = lock(&self.state);
        match (&st.snap, &st.error) {
            (_, Some(e)) => Err(format!("the session source is down: {e}")),
            (Some(s), None) => Ok(s.clone()),
            (None, None) => Err("the session source has not answered yet".into()),
        }
    }
}

fn apply(st: &Mutex<State>, cur: SourceState, now: u64) {
    let mut st = lock(st);
    match cur {
        SourceState::Starting => {}
        SourceState::Up(next) => {
            let mut out = Vec::new();
            if st.error.take().is_some() {
                out.push(source_status(true, None, now));
            }
            let empty = Snap::default();
            let prev = st.snap.as_deref().unwrap_or(&empty);
            out.extend(diff(prev, &next, now));
            st.snap = Some(next);
            for e in out {
                let _ = st.tx.send(Arc::new(e));
            }
        }
        SourceState::Down(e) => {
            if st.error.as_deref() != Some(e.as_str()) {
                let first = st.error.is_none();
                st.error = Some(e.clone());
                if first {
                    let _ = st.tx.send(Arc::new(source_status(false, Some(e), now)));
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use async_trait::async_trait;
    use pooltime_plugin::{Peek, Repo, Session, StartParams, StartResult};
    use tokio::sync::watch;

    /// A source driven by the test: `set` publishes a state; actions are recorded.
    pub struct FakeSource {
        pub tx: watch::Sender<SourceState>,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeSource {
        pub fn new() -> Arc<FakeSource> {
            Arc::new(FakeSource {
                tx: watch::channel(SourceState::Starting).0,
                calls: Mutex::default(),
            })
        }

        pub fn set(&self, sessions: Vec<Session>) {
            let snap = Snap {
                sessions,
                machines: vec![pooltime_plugin::Machine {
                    name: "mini-1".into(),
                    online: true,
                    ..Default::default()
                }],
            };
            self.tx.send_replace(SourceState::Up(Arc::new(snap)));
        }

        pub fn down(&self, why: &str) {
            self.tx.send_replace(SourceState::Down(why.into()));
        }

        fn call(&self, c: String) -> anyhow::Result<String> {
            self.calls.lock().unwrap().push(c);
            Ok("mini-1".into())
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    pub fn session(id: &str, state: &str) -> Session {
        Session {
            session_id: id.into(),
            machine: "mini-1".into(),
            state: state.into(),
            ..Session::default()
        }
    }

    #[async_trait]
    impl Source for FakeSource {
        fn kind(&self) -> &'static str {
            "local"
        }
        fn machine(&self) -> Option<String> {
            Some("mini-1".into())
        }
        fn subscribe(&self) -> watch::Receiver<SourceState> {
            self.tx.subscribe()
        }
        async fn snapshot(&self) -> anyhow::Result<Snap> {
            match &*self.tx.borrow() {
                SourceState::Up(s) => Ok((**s).clone()),
                _ => anyhow::bail!("down"),
            }
        }
        async fn peek(&self, session_id: &str, _tools: Option<u32>) -> anyhow::Result<Peek> {
            if session_id == "missing" {
                return Err(crate::plugins::source::NotFound("no such session".into()).into());
            }
            Ok(Peek {
                session_id: session_id.into(),
                machine: "mini-1".into(),
                last_text: Some("which one?".into()),
                transcript: true,
                ..Peek::default()
            })
        }
        async fn reply(&self, session_id: &str, text: &str) -> anyhow::Result<String> {
            self.call(format!("reply {session_id} {text}"))
        }
        async fn stop(&self, session_id: &str) -> anyhow::Result<String> {
            if session_id == "broken" {
                anyhow::bail!("machine mini-1 is offline");
            }
            self.call(format!("stop {session_id}"))
        }
        async fn remove(&self, session_id: &str) -> anyhow::Result<String> {
            self.call(format!("remove {session_id}"))
        }
        async fn pin(&self, session_id: &str, pinned: bool) -> anyhow::Result<String> {
            self.call(format!("pin {session_id} {pinned}"))
        }
        async fn rename(&self, session_id: &str, name: &str) -> anyhow::Result<String> {
            self.call(format!("rename {session_id} {name}"))
        }
        async fn start(&self, p: &StartParams) -> anyhow::Result<StartResult> {
            self.call(format!("start {} {}", p.repo, p.prompt))?;
            Ok(StartResult {
                machine: "mini-1".into(),
                session_id: Some("new".into()),
                job_id: None,
            })
        }
        async fn read_file(&self, machine: &str, path: &str) -> anyhow::Result<Vec<u8>> {
            self.call(format!("file {machine} {path}"))?;
            Ok(b"png".to_vec())
        }
        async fn repos(&self) -> anyhow::Result<Vec<Repo>> {
            Ok(vec![Repo {
                machine: Some("mini-1".into()),
                name: "app".into(),
                path: "/src/app".into(),
                project: None,
            }])
        }
    }

    async fn next(rx: &mut broadcast::Receiver<Arc<Event>>) -> Arc<Event> {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("an event")
            .unwrap()
    }

    #[tokio::test]
    async fn first_snapshot_adds_everything_then_changes_follow() {
        let src = FakeSource::new();
        let hub = Hub::new(src.clone());
        let (base, mut rx) = hub.subscribe();
        assert!(base.sessions.is_empty());
        assert!(hub.current().is_err());
        src.set(vec![session("a", "blocked")]);
        assert_eq!(next(&mut rx).await.kind, "machine.online");
        assert_eq!(next(&mut rx).await.kind, "session.added");
        assert_eq!(next(&mut rx).await.kind, "session.waiting");
        src.set(vec![session("a", "done")]);
        assert_eq!(next(&mut rx).await.kind, "session.changed");
        assert_eq!(next(&mut rx).await.kind, "session.finished");
        assert_eq!(hub.current().unwrap().sessions[0].state, "done");
        let (base, _) = hub.subscribe();
        assert_eq!(base.sessions.len(), 1);
    }

    #[tokio::test]
    async fn source_outages_are_reported_once_and_changes_while_down_are_caught_up() {
        let src = FakeSource::new();
        let hub = Hub::new(src.clone());
        let (_, mut rx) = hub.subscribe();
        src.set(vec![session("a", "working")]);
        assert_eq!(next(&mut rx).await.kind, "machine.online");
        assert_eq!(next(&mut rx).await.kind, "session.added");
        src.down("stream closed");
        let e = next(&mut rx).await;
        assert_eq!((e.kind.as_str(), e.ok), ("source.status", Some(false)));
        assert!(hub.current().unwrap_err().contains("stream closed"));
        src.down("still closed");
        src.set(vec![]);
        let e = next(&mut rx).await;
        assert_eq!((e.kind.as_str(), e.ok), ("source.status", Some(true)));
        assert_eq!(next(&mut rx).await.kind, "session.removed");
    }
}
