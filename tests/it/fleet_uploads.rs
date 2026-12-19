//! Uploads from a view to a session's machine, through the fleet server over real TLS on
//! loopback: the server's side, with the test playing the agent.

use std::time::Duration;

use pooltime::fleet::proto::{
    Command as FleetCommand, QueuedCommand, UploadState, UploadStatus, PROTOCOL_VERSION,
    UPLOAD_CHUNK_BYTES, VERSION_HEADER,
};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::uploads::UploadSettings;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::fleet_server::{machine, start, start_in, Fleet};

const CHUNK: usize = UPLOAD_CHUNK_BYTES as usize;

/// A fleet server taking uploads (`total_cap` bytes at once), a machine `mini` that fetches them
/// with one session `mini-s0`, and a view `phone`. Tokens: (machine, view).
async fn fleet(total_cap: u64, finish_wait: Duration) -> (Fleet, String, String) {
    let f = start_in(|dir| Settings {
        uploads: Some(UploadSettings {
            total_cap,
            finish_wait,
            ..UploadSettings::under(dir.join("uploads"))
        }),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "phone").await;
    let mut r = machine("mini", &["app"], 1);
    r.capabilities.push("uploads".into());
    f.report(&m, &r).await;
    (f, m, v)
}

fn data(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 % 251) as u8).collect()
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn create_body(name: &str, bytes: &[u8]) -> Value {
    json!({"name": name, "size": bytes.len(), "sha256": sha(bytes), "mime": "video/mp4"})
}

async fn create(f: &Fleet, v: &str, session: &str, body: Value) -> (u16, Value) {
    let r = f
        .req(
            "POST",
            &format!("/fleet/v1/sessions/{session}/uploads"),
            Some(v),
            Some(body),
        )
        .await;
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

async fn put(f: &Fleet, token: &str, id: &str, index: usize, bytes: &[u8]) -> u16 {
    f.client
        .put(format!("{}/fleet/v1/uploads/{id}/chunks/{index}", f.base))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .header("content-type", "application/octet-stream")
        .bearer_auth(token)
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn put_all(f: &Fleet, v: &str, id: &str, bytes: &[u8]) {
    for (i, c) in bytes.chunks(CHUNK).enumerate() {
        assert_eq!(put(f, v, id, i, c).await, 204, "chunk {i}");
    }
}

async fn status(f: &Fleet, v: &str, id: &str) -> (u16, Value) {
    let r = f
        .req("GET", &format!("/fleet/v1/uploads/{id}"), Some(v), None)
        .await;
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

fn finish(f: &Fleet, v: &str, id: &str) -> tokio::task::JoinHandle<(u16, Value)> {
    let (client, url, token) = (
        f.client.clone(),
        format!("{}/fleet/v1/uploads/{id}/finish", f.base),
        v.to_owned(),
    );
    tokio::spawn(async move {
        let r = client
            .post(url)
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    })
}

async fn content(f: &Fleet, token: &str, id: &str, from: Option<u64>) -> (u16, Vec<u8>) {
    let mut b = f
        .client
        .get(format!("{}/fleet/v1/uploads/{id}/content", f.base))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(token);
    if let Some(n) = from {
        b = b.header("range", format!("bytes={n}-"));
    }
    let r = b.send().await.unwrap();
    (
        r.status().as_u16(),
        r.bytes().await.unwrap_or_default().to_vec(),
    )
}

/// The agent's next command (waiting up to 10 s for one).
async fn next_command(f: &Fleet, m: &str) -> QueuedCommand {
    let cmds: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=10", Some(m), None)
        .await
        .json()
        .await
        .unwrap();
    cmds.into_iter().next().expect("a command")
}

async fn answer(f: &Fleet, m: &str, id: &str, result: Value) {
    let r = f
        .req(
            "POST",
            &format!("/fleet/v1/commands/{id}/result"),
            Some(m),
            Some(result),
        )
        .await;
    assert_eq!(r.status(), 204);
}

#[tokio::test]
async fn a_view_uploads_in_chunks_resumes_and_the_machine_fetches_it() {
    let (f, m, v) = fleet(1 << 30, Duration::from_secs(20)).await;
    let snap: Value = f
        .req("GET", "/fleet/v1/sessions", Some(&v), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(snap["server_capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("uploads")));

    let file = data(CHUNK + 1000);
    let (code, st) = create(&f, &v, "mini-s0", create_body("clip.mp4", &file)).await;
    assert_eq!(code, 200, "{st}");
    let st: UploadStatus = serde_json::from_value(st).unwrap();
    assert_eq!((st.chunks, st.chunk_size), (2, UPLOAD_CHUNK_BYTES));
    assert_eq!(st.state, UploadState::Receiving);
    let id = st.upload_id;

    // The second chunk first; the connection "drops" and the view asks what the server has.
    assert_eq!(put(&f, &v, &id, 1, &file[CHUNK..]).await, 204);
    let (code, st) = status(&f, &v, &id).await;
    assert_eq!((code, st["received"].clone()), (200, json!([1])));
    // Sending a chunk again is fine.
    assert_eq!(put(&f, &v, &id, 0, &file[..CHUNK]).await, 204);
    assert_eq!(put(&f, &v, &id, 0, &file[..CHUNK]).await, 204);

    let finishing = finish(&f, &v, &id);
    let q = next_command(&f, &m).await;
    let FleetCommand::FetchUpload {
        upload_id,
        session_id,
        name,
        size,
        sha256,
    } = q.command
    else {
        panic!("{:?}", q.command)
    };
    assert_eq!(
        (upload_id.as_str(), session_id.as_str(), name.as_str()),
        (id.as_str(), "mini-s0", "clip.mp4")
    );
    assert_eq!((size, sha256), (file.len() as u64, sha(&file)));
    // The agent fetches it, and picks up after a cut connection with a range.
    let (code, body) = content(&f, &m, &id, None).await;
    assert_eq!((code, body.len()), (200, file.len()));
    assert_eq!(body, file);
    let (code, body) = content(&f, &m, &id, Some(100)).await;
    assert_eq!(code, 206);
    assert_eq!(body, &file[100..]);
    answer(
        &f,
        &m,
        &q.id,
        json!({"ok": true, "path": ".pooltime-uploads/clip.mp4"}),
    )
    .await;
    let (code, out) = finishing.await.unwrap();
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["state"], "done");
    assert_eq!(out["path"], ".pooltime-uploads/clip.mp4");
    // Deleted right after the fetch: nothing to fetch again, and finishing again just answers.
    assert_eq!(content(&f, &m, &id, None).await.0, 409);
    let (code, out) = finish(&f, &v, &id).await.unwrap();
    assert_eq!(
        (code, out["path"].clone()),
        (200, json!(".pooltime-uploads/clip.mp4"))
    );
    assert_eq!(f.auth.uploads.as_ref().unwrap().held(), 0);
}

#[tokio::test]
async fn uploads_are_refused_clearly() {
    let (f, m, v) = fleet(CHUNK as u64 * 2, Duration::from_secs(20)).await;
    let file = data(10);
    // No such session.
    let (code, _) = create(&f, &v, "nope", create_body("a.bin", &file)).await;
    assert_eq!(code, 404);
    // A machine whose agent can't fetch uploads.
    let old = f.join(Role::Machine, "old").await;
    f.report(&old, &machine("old", &["app"], 1)).await;
    let (code, out) = create(&f, &v, "old-s0", create_body("a.bin", &file)).await;
    assert_eq!(code, 409);
    assert!(out["error"].as_str().unwrap().contains("old"), "{out}");
    // Over 100 MiB.
    let mut big = create_body("big.mov", &file);
    big["size"] = json!(100u64 * 1024 * 1024 + 1);
    assert_eq!(create(&f, &v, "mini-s0", big).await.0, 413);
    // Over the server's total.
    let mut most = create_body("most.mov", &file);
    most["size"] = json!(CHUNK + CHUNK / 2);
    assert_eq!(create(&f, &v, "mini-s0", most).await.0, 200);
    let mut more = create_body("more.mov", &file);
    more["size"] = json!(CHUNK);
    let (code, out) = create(&f, &v, "mini-s0", more).await;
    assert_eq!(code, 507);
    assert!(out["error"].as_str().unwrap().contains("full"), "{out}");
    // A machine token can't start one.
    assert_eq!(
        create(&f, &m, "mini-s0", create_body("a", &file)).await.0,
        403
    );
}

#[tokio::test]
async fn only_its_view_adds_chunks_and_only_its_machine_fetches() {
    let (f, m, v) = fleet(1 << 30, Duration::from_secs(20)).await;
    let other_view = f.join(Role::View, "tablet").await;
    let other_machine = f.join(Role::Machine, "mini2").await;
    let file = data(1000);
    let (_, st) = create(&f, &v, "mini-s0", create_body("a.bin", &file)).await;
    let id = st["upload_id"].as_str().unwrap().to_owned();
    assert_eq!(put(&f, &other_view, &id, 0, &file).await, 403);
    assert_eq!(status(&f, &other_view, &id).await.0, 403);
    assert_eq!(finish(&f, &other_view, &id).await.unwrap().0, 403);
    // A view can't fetch content, and a machine can't add chunks.
    assert_eq!(content(&f, &v, &id, None).await.0, 403);
    assert_eq!(put(&f, &m, &id, 0, &file).await, 403);
    put_all(&f, &v, &id, &file).await;
    let finishing = finish(&f, &v, &id);
    let q = next_command(&f, &m).await;
    assert_eq!(content(&f, &other_machine, &id, None).await.0, 403);
    assert_eq!(content(&f, &m, &id, None).await.1, file);
    answer(
        &f,
        &m,
        &q.id,
        json!({"ok": true, "path": ".pooltime-uploads/a.bin"}),
    )
    .await;
    assert_eq!(finishing.await.unwrap().0, 200);
    // A chunk past the end, or longer than its part of the file.
    let (_, st) = create(&f, &v, "mini-s0", create_body("b.bin", &file)).await;
    let id = st["upload_id"].as_str().unwrap().to_owned();
    assert_eq!(put(&f, &v, &id, 1, &file).await, 413);
    let mut long = file.clone();
    long.push(0);
    assert_eq!(put(&f, &v, &id, 0, &long).await, 413);
    assert_eq!(put(&f, &v, &id, 0, &[0; CHUNK + 1]).await, 413);
    // Cancelled: gone.
    let r = f
        .req("DELETE", &format!("/fleet/v1/uploads/{id}"), Some(&v), None)
        .await;
    assert_eq!(r.status(), 204);
    assert_eq!(status(&f, &v, &id).await.0, 404);
}

#[tokio::test]
async fn a_wrong_sha256_or_missing_chunks_are_refused_at_finish() {
    let (f, _m, v) = fleet(1 << 30, Duration::from_secs(20)).await;
    let file = data(CHUNK + 5);
    let mut body = create_body("a.bin", &file);
    body["sha256"] = json!(sha(b"something else"));
    let (_, st) = create(&f, &v, "mini-s0", body).await;
    let id = st["upload_id"].as_str().unwrap().to_owned();
    assert_eq!(put(&f, &v, &id, 0, &file[..CHUNK]).await, 204);
    let (code, out) = finish(&f, &v, &id).await.unwrap();
    assert_eq!(code, 409, "{out}");
    assert!(out["error"].as_str().unwrap().contains("missing"));
    assert_eq!(put(&f, &v, &id, 1, &file[CHUNK..]).await, 204);
    let (code, out) = finish(&f, &v, &id).await.unwrap();
    assert_eq!(code, 422, "{out}");
    assert!(out["error"].as_str().unwrap().contains("sha256"));
    assert_eq!(status(&f, &v, &id).await.0, 404);
}

#[tokio::test]
async fn finish_answers_while_the_machine_is_slow_and_a_failed_fetch_can_be_retried() {
    let (f, m, v) = fleet(1 << 30, Duration::from_millis(300)).await;
    let file = data(100);
    let (_, st) = create(&f, &v, "mini-s0", create_body("a.bin", &file)).await;
    let id = st["upload_id"].as_str().unwrap().to_owned();
    put_all(&f, &v, &id, &file).await;
    // Nobody fetches yet: the view hears it's being fetched and asks again.
    let (code, out) = finish(&f, &v, &id).await.unwrap();
    assert_eq!((code, out["state"].clone()), (202, json!("fetching")));
    let q = next_command(&f, &m).await;
    // Asking again doesn't queue a second fetch.
    assert_eq!(finish(&f, &v, &id).await.unwrap().0, 202);
    answer(&f, &m, &q.id, json!({"ok": false, "error": "disk full"})).await;
    // The failure is told once; finishing again queues a new fetch.
    let (code, out) = finish(&f, &v, &id).await.unwrap();
    assert_eq!(code, 502, "{out}");
    assert!(
        out["error"].as_str().unwrap().contains("disk full"),
        "{out}"
    );
    assert_eq!(status(&f, &v, &id).await.1["state"], "failed");
    assert_eq!(finish(&f, &v, &id).await.unwrap().0, 202);
    let q2 = next_command(&f, &m).await;
    assert_ne!(q2.id, q.id);
    assert!(matches!(q2.command, FleetCommand::FetchUpload { .. }));
    answer(
        &f,
        &m,
        &q2.id,
        json!({"ok": true, "path": ".pooltime-uploads/a.bin"}),
    )
    .await;
    let (code, out) = finish(&f, &v, &id).await.unwrap();
    assert_eq!(
        (code, out["path"].clone()),
        (200, json!(".pooltime-uploads/a.bin"))
    );
}

#[tokio::test]
async fn a_server_without_uploads_says_so() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let v = f.join(Role::View, "phone").await;
    let mut r = machine("mini", &["app"], 1);
    r.capabilities.push("uploads".into());
    f.report(&m, &r).await;
    let snap: Value = f
        .req("GET", "/fleet/v1/sessions", Some(&v), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(!snap["server_capabilities"]
        .as_array()
        .is_some_and(|c| c.contains(&json!("uploads"))));
    let (code, out) = create(&f, &v, "mini-s0", create_body("a", &data(5))).await;
    assert_eq!(code, 404, "{out}");
}

#[tokio::test]
async fn a_machine_uploads_a_move_pack_for_its_target() {
    let (f, mini, v) = fleet(1 << 30, Duration::from_secs(20)).await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let other = f.join(Role::Machine, "mini2").await;
    let pack = data(CHUNK + 100);
    let req = serde_json::from_value(create_body("pack.tar.zst", &pack)).unwrap();
    let up = f.auth.uploads.as_ref().unwrap();
    let id = up
        .create_pack(
            "machine:laptop",
            "mv1",
            "mini",
            &req,
            std::time::Instant::now(),
        )
        .unwrap()
        .upload_id;
    // Only the source machine sends chunks or asks how far it got.
    assert_eq!(put(&f, &v, &id, 0, &pack[..CHUNK]).await, 403);
    assert_eq!(put(&f, &mini, &id, 0, &pack[..CHUNK]).await, 403);
    assert_eq!(put(&f, &laptop, &id, 0, &pack[..CHUNK]).await, 204);
    assert_eq!(status(&f, &v, &id).await.0, 403);
    let (code, st) = status(&f, &laptop, &id).await;
    assert_eq!(code, 200, "{st}");
    let st: UploadStatus = serde_json::from_value(st).unwrap();
    assert_eq!((st.chunks, st.received), (2, vec![0]));
    assert_eq!(content(&f, &mini, &id, None).await.0, 409, "not complete");
    assert_eq!(put(&f, &laptop, &id, 1, &pack[CHUNK..]).await, 204);
    up.check("machine:laptop", &id, std::time::Instant::now())
        .unwrap();
    let (_, st) = status(&f, &laptop, &id).await;
    assert_eq!(st["state"], "complete");
    // Only the target fetches it.
    assert_eq!(content(&f, &laptop, &id, None).await.0, 403);
    assert_eq!(content(&f, &other, &id, None).await.0, 403);
    assert_eq!(content(&f, &mini, &id, None).await.1, pack);
    let (code, rest) = content(&f, &mini, &id, Some(CHUNK as u64)).await;
    assert_eq!((code, rest.as_slice()), (206, &pack[CHUNK..]));
}
