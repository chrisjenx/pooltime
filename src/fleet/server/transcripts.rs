//! Fan-out of agents' transcript posts to the views streaming that session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

/// Buffered batches per session before a slow view is dropped (it reconnects and catches up).
const BUFFER: usize = 64;

#[derive(Default)]
pub struct Hubs(Mutex<HashMap<String, broadcast::Sender<Arc<str>>>>);

impl Hubs {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, broadcast::Sender<Arc<str>>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn subscribe(&self, session_id: &str) -> broadcast::Receiver<Arc<str>> {
        self.map()
            .entry(session_id.to_owned())
            .or_insert_with(|| broadcast::channel(BUFFER).0)
            .subscribe()
    }

    /// Send `batch` to the session's views; how many got it (0 drops the session's hub).
    pub fn publish(&self, session_id: &str, batch: Arc<str>) -> usize {
        let mut map = self.map();
        let n = map
            .get(session_id)
            .map_or(0, |tx| tx.send(batch).unwrap_or(0));
        if n == 0 {
            map.remove(session_id);
        }
        n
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
        drop((a, b));
        assert_eq!(hubs.publish("s", Arc::from("two")), 0);
        assert!(hubs.map().is_empty());
    }
}
