//! Do all who show a session end up with what the fleet server has, whatever happened on the way?
//! A real fleet server, made-up machines and sessions ([`world`]) and the clients' real code.

mod net;
mod rig;
mod world;

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;

use crate::fleet_agent::Server;
use crate::support::eventually;
use world::World;

fn server() -> Server {
    let settings = Settings {
        stale_after: Duration::from_secs(2),
        command_wait: Duration::from_secs(3),
        ..Settings::default()
    };
    Server::start_with(Arc::new(tempfile::tempdir().unwrap()), 0, settings)
}

/// A conversation that is on a screen goes on there when its session moves to another machine.
#[ignore = "shows a fault that is being fixed: the stream stays with the machine it was opened on"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_conversation_follows_its_session_to_another_machine() {
    let server = server();
    let world = World::new();
    world.add("s1", "one");
    let _one = world::machine(&server, &world, "one").await;
    let _two = world::machine(&server, &world, "two").await;
    let (client, token) = world::join(&server, Role::View, "phone").await;
    let url = format!("{}/fleet/v1/sessions/s1/transcript", server.base);
    let stream = client
        .get(url)
        .header(pooltime::fleet::proto::VERSION_HEADER, "1")
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let task = {
        let seen = seen.clone();
        let mut body = stream.bytes_stream();
        tokio::spawn(async move {
            while let Some(Ok(b)) = body.next().await {
                seen.lock().unwrap().push_str(&String::from_utf8_lossy(&b));
            }
        })
    };
    eventually("the conversation", async || {
        seen.lock().unwrap().contains("On it.")
    })
    .await;
    eventually("a watch", async || world.watches("one", "s1")).await;
    world.with("s1", |s| s.says("Still on the first machine."));
    eventually("live rows", async || {
        seen.lock().unwrap().contains("first machine")
    })
    .await;

    world.move_to("s1", "two", Duration::from_millis(500)).await;
    // The server renews what it follows every 20 seconds.
    tokio::time::sleep(Duration::from_secs(25)).await;
    let (ended, shown) = (
        task.is_finished(),
        seen.lock().unwrap().contains("I go on here."),
    );
    assert!(
        shown || ended,
        "25 s after the move the stream is still open and shows nothing of it"
    );
}
