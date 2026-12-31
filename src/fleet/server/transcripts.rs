//! Fan-out of agents' transcript posts to the views streaming that session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

/// Buffered batches per session before a slow view is dropped (it reconnects and catches up).
const BUFFER: usize = 64;

type Map = HashMap<String, broadcast::Sender<Arc<str>>>;

#[derive(Default)]
pub struct Hubs(Arc<Mutex<Map>>);

fn lock(m: &Mutex<Map>) -> std::sync::MutexGuard<'_, Map> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Hubs {
    pub fn subscribe(&self, session_id: &str) -> Subscription {
        let rx = lock(&self.0)
            .entry(session_id.to_owned())
            .or_insert_with(|| broadcast::channel(BUFFER).0)
            .subscribe();
        Subscription {
            rx: Some(rx),
            hubs: self.0.clone(),
            session_id: session_id.to_owned(),
        }
    }

    /// Whether a view has the session's conversation on its screen.
    pub fn watched(&self, session_id: &str) -> bool {
        let map = lock(&self.0);
        map.get(session_id)
            .is_some_and(|tx| tx.receiver_count() > 0)
    }

    /// Send `batch` to the session's views; how many got it (0 drops the session's hub).
    pub fn publish(&self, session_id: &str, batch: Arc<str>) -> usize {
        let mut map = lock(&self.0);
        let n = map
            .get(session_id)
            .map_or(0, |tx| tx.send(batch).unwrap_or(0));
        if n == 0 {
            map.remove(session_id);
        }
        n
    }
}

/// One view's place in a session's hub; the hub goes when its last view does.
pub struct Subscription {
    rx: Option<broadcast::Receiver<Arc<str>>>,
    hubs: Arc<Mutex<Map>>,
    session_id: String,
}

impl Subscription {
    pub async fn recv(&mut self) -> Result<Arc<str>, broadcast::error::RecvError> {
        match self.rx.as_mut() {
            Some(rx) => rx.recv().await,
            None => Err(broadcast::error::RecvError::Closed),
        }
    }

    #[cfg(test)]
    fn try_recv(&mut self) -> Option<Arc<str>> {
        self.rx.as_mut()?.try_recv().ok()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut map = lock(&self.hubs);
        drop(self.rx.take());
        if map
            .get(&self.session_id)
            .is_some_and(|tx| tx.receiver_count() == 0)
        {
            map.remove(&self.session_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_reach_subscribers_and_idle_hubs_go() {
        let hubs = Hubs::default();
        assert_eq!(hubs.publish("s", Arc::from("x")), 0);
        let mut a = hubs.subscribe("s");
        let mut b = hubs.subscribe("s");
        assert_eq!(hubs.publish("s", Arc::from("one")), 2);
        assert_eq!(&*a.try_recv().unwrap(), "one");
        assert_eq!(&*b.try_recv().unwrap(), "one");
        drop(a);
        assert_eq!(lock(&hubs.0).len(), 1, "one view still watches");
        drop(b);
        assert!(
            lock(&hubs.0).is_empty(),
            "the last view leaving drops the hub"
        );
        assert_eq!(hubs.publish("s", Arc::from("two")), 0);
        assert!(lock(&hubs.0).is_empty());
    }
}
