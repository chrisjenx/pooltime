//! Words for the assistant with pictures. A message on a list is text only, so each picture is first put
//! into the folder of the assistant's session ([`Client::upload`], which also reaches one that sleeps), and
//! the words name it where its tag stands: `[Image #1: .pooltime-uploads/picture-1.png]`.

use std::collections::HashMap;
use std::future::Future;

use anyhow::Context;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::super::client::Client;
use super::super::clipboard::{self, MAX_IMAGE};
use super::super::images::Images;
use super::super::upgrade::Tasks;
use crate::fleet::retry;

/// The pictures that go with words for the assistant.
#[derive(Clone, Debug, PartialEq)]
pub struct Pictures {
    pub images: Images,
    /// The assistant's session.
    pub to: String,
    /// The words as they went before, with the pictures already there.
    pub wrote: Option<String>,
}

/// Why the words did not go, as the page says it.
#[derive(Debug)]
pub struct NotSent(pub String);

impl std::fmt::Display for NotSent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotSent {}

/// Words on their way to assistants. Those of one list go one after the other: none overtakes one whose
/// pictures are still being put there.
#[derive(Default)]
pub struct Queue {
    /// By list, what ends once the last words for it have gone.
    last: HashMap<String, oneshot::Receiver<()>>,
    /// Those with pictures, and any that wait behind one, with their lists: they take longer than other
    /// answers.
    slow: Vec<(String, JoinHandle<()>)>,
}

impl Queue {
    pub fn push(
        &mut self,
        rt: &Tasks,
        list: &str,
        pictures: bool,
        send: impl Future<Output = ()> + Send + 'static,
    ) -> Option<JoinHandle<()>> {
        let (done, after) = oneshot::channel::<()>();
        let before = self.last.insert(list.to_owned(), after);
        self.slow.retain(|(_, h)| !h.is_finished());
        let slow = pictures || self.slow.iter().any(|(l, _)| l == list);
        let task = rt.spawn(async move {
            if let Some(before) = before {
                // It ends with its sender dropped.
                let _ = before.await;
            }
            send.await;
            drop(done);
        });
        match slow {
            true => {
                self.slow.push((list.to_owned(), task));
                None
            }
            false => Some(task),
        }
    }

    /// Those that the end of the view has to wait longer for.
    pub fn slow(&mut self) -> Vec<JoinHandle<()>> {
        self.slow.retain(|(_, h)| !h.is_finished());
        self.slow.drain(..).map(|(_, h)| h).collect()
    }
}

/// `text` with the pictures of `with` in the assistant's folder, and their paths in their tags.
pub async fn compose(client: &Client, text: &str, with: &Pictures) -> Result<String, NotSent> {
    if let Some(wrote) = &with.wrote {
        return Ok(wrote.clone());
    }
    let mut out = text.to_owned();
    for (id, path) in &with.images {
        let (ext, bytes) = read(*id, path).map_err(|e| NotSent(format!("{e:#}")))?;
        let name = format!("picture-{id}.{ext}");
        let there = client.upload(&with.to, &name, &bytes).await;
        let there = there.map_err(not_taken)?;
        out = out.replace(
            &format!("[Image #{id}]"),
            &format!("[Image #{id}: {there}]"),
        );
    }
    Ok(out)
}

fn read(id: u32, path: &std::path::Path) -> anyhow::Result<(String, bytes::Bytes)> {
    let ext = clipboard::check(id, path)?;
    let bytes = std::fs::read(path).with_context(|| format!("image #{id}"))?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_IMAGE,
        "image #{id} is over {} MB",
        MAX_IMAGE >> 20
    );
    Ok((ext, bytes.into()))
}

fn not_taken(e: anyhow::Error) -> NotSent {
    let why = match retry::refused(&e) {
        Some(r) => r.message.clone(),
        None if e.chain().any(|c| c.is::<reqwest::Error>()) => {
            return NotSent("the fleet server doesn't answer".into())
        }
        None => format!("{e:#}"),
    };
    NotSent(format!("the picture can't go there: {why}"))
}

/// `text` as the page shows it: a picture's tag without where it is.
pub fn shown(text: &str) -> std::borrow::Cow<'_, str> {
    const PATH: &str = ": .pooltime-uploads/";
    if !text.contains(PATH) {
        return text.into();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(PATH) {
        let (before, after) = rest.split_at(at);
        out.push_str(before);
        let tag = before.rfind("[Image #").is_some_and(|open| {
            let n = &before[open + "[Image #".len()..];
            !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
        });
        rest = match after.find(']').filter(|_| tag) {
            Some(close) => &after[close..],
            None => {
                out.push_str(PATH);
                &after[PATH.len()..]
            }
        };
    }
    out.push_str(rest);
    out.into()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::fleet::view::client::ViewConfig;

    #[test]
    fn a_tag_is_shown_without_where_its_picture_is() {
        let text = "a [Image #1: .pooltime-uploads/picture-1.png] b \
                    [Image #12: .pooltime-uploads/picture-12 (2).jpg]";
        assert_eq!(shown(text), "a [Image #1] b [Image #12]");
        for same in [
            "see: .pooltime-uploads/x.png",
            "[Image #: .pooltime-uploads/x.png]",
            "[Image #1]",
        ] {
            assert_eq!(shown(same), same);
        }
    }

    /// A fleet server that takes files for a session, or answers `refuses`.
    async fn server(refuses: Option<&'static str>) -> (tempfile::TempDir, Client) {
        use axum::extract::{Json, Path};
        use axum::response::IntoResponse;
        use axum::routing::{post, put};
        let done = |state: &str| {
            json!({"upload_id": "u1", "name": "n", "size": 1, "sha256": "", "mime": "", "chunk_size": 64,
                "chunks": 1, "received": [], "state": state, "path": ".pooltime-uploads/picture-1.png"})
        };
        let start = move |Path(id): Path<String>| async move {
            match refuses {
                Some(why) => (
                    axum::http::StatusCode::CONFLICT,
                    Json(json!({"error": why})),
                )
                    .into_response(),
                None => {
                    assert_eq!(id, "s-1");
                    Json(done("receiving")).into_response()
                }
            }
        };
        let app = axum::Router::new()
            .route("/fleet/v1/sessions/{id}/uploads", post(start))
            .route("/fleet/v1/uploads/{id}/chunks/{i}", put(async || ()))
            .route(
                "/fleet/v1/uploads/{id}/finish",
                post(move || async move { Json(done("done")) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let dir = tempfile::tempdir().unwrap();
        let cert = dir.path().join("cert.pem");
        let key = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        std::fs::write(&cert, key.cert.pem()).unwrap();
        let client = Client::new(&ViewConfig {
            server: url,
            token: "t".into(),
            name: "desk".into(),
            cert,
            trust: Default::default(),
        })
        .unwrap();
        (dir, client)
    }

    fn with(dir: &tempfile::TempDir) -> Pictures {
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"\x89PNG made up").unwrap();
        Pictures {
            images: vec![(1, path)],
            to: "s-1".into(),
            wrote: None,
        }
    }

    #[tokio::test]
    async fn words_behind_a_picture_wait_for_it() {
        use std::sync::{Arc, Mutex};
        let rt = Tasks::from(tokio::runtime::Handle::current());
        let (mut queue, sent) = (Queue::default(), Arc::new(Mutex::new(Vec::new())));
        let (upload, uploaded) = oneshot::channel::<()>();
        let to = sent.clone();
        let quick = queue.push(&rt, "l1", true, async move {
            uploaded.await.unwrap();
            to.lock().unwrap().push("with a picture");
        });
        assert!(quick.is_none());
        let to = sent.clone();
        let quick = queue.push(
            &rt,
            "l1",
            false,
            async move { to.lock().unwrap().push("words") },
        );
        assert!(quick.is_none(), "it waits as long as what it is behind");
        let other = queue.push(&rt, "l2", false, async {});
        other
            .expect("another list waits for nothing")
            .await
            .unwrap();
        upload.send(()).unwrap();
        for task in queue.slow() {
            task.await.unwrap();
        }
        assert_eq!(*sent.lock().unwrap(), ["with a picture", "words"]);
        assert!(queue.push(&rt, "l1", false, async {}).is_some());
    }

    #[tokio::test]
    async fn the_words_name_each_picture_where_it_was_put() {
        let (dir, client) = server(None).await;
        let got = compose(&client, "too close? [Image #1] or not", &with(&dir)).await;
        assert_eq!(
            got.unwrap(),
            "too close? [Image #1: .pooltime-uploads/picture-1.png] or not"
        );
        let before = Pictures {
            wrote: Some("as they went".into()),
            ..with(&dir)
        };
        let got = compose(&client, "[Image #1]", &before).await;
        assert_eq!(got.unwrap(), "as they went");
    }

    #[tokio::test]
    async fn a_picture_that_can_not_go_says_why() {
        let (dir, client) = server(Some("that machine can't take uploads")).await;
        let got = compose(&client, "[Image #1]", &with(&dir)).await;
        assert_eq!(
            got.unwrap_err().0,
            "the picture can't go there: that machine can't take uploads"
        );
        let mut large = with(&dir);
        std::fs::File::create(&large.images[0].1)
            .unwrap()
            .set_len(MAX_IMAGE + 1)
            .unwrap();
        let got = compose(&client, "[Image #1]", &large).await;
        assert_eq!(got.unwrap_err().0, "image #1 is over 25 MB");
        large.images[0].1 = dir.path().join("gone.png");
        let got = compose(&client, "[Image #1]", &large).await;
        assert!(got.unwrap_err().0.starts_with("image #1 ("));
    }
}
