//! Tells the fleet server that the owner began to answer a session's question dialog here, so that no
//! assistant closes it under them. Only the ids go: never what is typed.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::app::App;
use super::client::Client;
use crate::fleet::server::covers;

/// How often it is tried where the server can't be reached.
const TRIES: u32 = 5;

/// A session, and its dialog.
pub(super) type Begun = (String, String);

/// Those the server knows of, or is being told.
#[derive(Clone, Default)]
pub(super) struct Told(Arc<Mutex<HashSet<Begun>>>);

impl App {
    /// The dialogs of the sessions that have a reply here which isn't empty, and those that something was
    /// picked or written for on the page of an assistant's list.
    pub(super) fn answers_begun(&self) -> Vec<Begun> {
        let typed = self.replies_begun();
        let its = |id: &&str| {
            let s = self.snap.sessions.iter().find(|s| s.info.is(id))?;
            Some((s.info.session_id.clone(), covers::dialog(&s.info)?))
        };
        let mut all: Vec<Begun> = typed.iter().filter_map(its).collect();
        let on_page = self.page_begun();
        let its = self.snap.sessions.iter().filter_map(|s| {
            let id = covers::dialog(&s.info).filter(|id| on_page.contains(id))?;
            Some((s.info.session_id.clone(), id))
        });
        all.extend(its);
        all
    }
}

/// Tell the server that the owner began to answer `dialog`; whether it heard.
pub(super) async fn tell(client: &Client, session: &str, dialog: &str) -> bool {
    for n in 0..TRIES {
        // An older server has no such route: it has nobody who closes a dialog either.
        if client.begun(session, dialog).await.is_ok() {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(1 << n)).await;
    }
    false
}

impl Told {
    /// Those of `begun` that are new.
    fn new_of(&self, begun: Vec<Begun>) -> Vec<Begun> {
        let mut told = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let new = begun.into_iter().filter(|b| told.insert(b.clone()));
        new.collect()
    }

    /// Tell the server of the new ones among `begun`, beside what else goes on.
    pub fn tell(&self, begun: Vec<Begun>, client: &Client, rt: &super::Tasks) {
        for (session, dialog) in self.new_of(begun) {
            let (client, told) = (client.clone(), self.clone());
            rt.spawn(async move {
                if tell(&client, &session, &dialog).await {
                    return;
                }
                // Again with the next key.
                let mut told = told.0.lock().unwrap_or_else(PoisonError::into_inner);
                told.remove(&(session, dialog));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_is_told_once() {
        let told = Told::default();
        let one = || vec![("s1".to_owned(), "t1".to_owned())];
        assert_eq!(told.new_of(one()), one());
        assert!(told.new_of(one()).is_empty());
        let next = vec![("s1".to_owned(), "t2".to_owned())];
        assert_eq!(told.new_of(next.clone()), next);
    }
}
