//! The fleets that the phone app's own code is tried against, from a program of its own
//! (`StateSyncTest.kt` in `apps/mobile/core`): it starts this test binary with the one test
//! [`serve`], reads the port from its output, and opens one connection for each fleet. On it, it
//! sends one JSON object a line and gets one back.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::time::Duration;

use pooltime::fleet::proto::Snapshot;
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::view::model;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::net::{Mode, Net};
use super::world::{self, At, Machine, World};
use crate::fleet_agent::Server;

struct Fleet {
    server: Option<Server>,
    world: Arc<World>,
    net: Net,
    _machines: Vec<Machine>,
}

impl Fleet {
    async fn new(ask: &Value) -> (Fleet, Value) {
        let server = super::server();
        let world = World::new();
        let names = |k: &str| -> Vec<String> {
            let all = ask[k].as_array().cloned().unwrap_or_default();
            all.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        };
        let machines = names("machines");
        for (i, id) in names("sessions").iter().enumerate() {
            world.add(id, &machines[i % machines.len()]);
        }
        let mut agents = Vec::new();
        for m in &machines {
            agents.push(world::machine(&server, &world, m).await);
        }
        let (_, token) = world::join(&server, Role::View, "phone").await;
        let port = server.base.rsplit(':').next().unwrap().parse().unwrap();
        let net = Net::to(port);
        let said = json!({
            "url": format!("https://127.0.0.1:{}", net.port),
            "fingerprint": server.fingerprint(),
            "token": token,
        });
        let fleet = Fleet {
            server: Some(server),
            world,
            net,
            _machines: agents,
        };
        (fleet, said)
    }

    /// What is true now, in the made-up sessions and at the server.
    fn truth(&self) -> Value {
        let snap: Snapshot = self.server.as_ref().unwrap().state.snapshot();
        let groups: BTreeMap<&str, &str> = snap
            .sessions
            .iter()
            .map(|s| {
                (
                    s.info.session_id.as_str(),
                    model::state_group(&s.info).title(),
                )
            })
            .collect();
        let st = self.world.state();
        let sessions: BTreeMap<&String, Value> = st
            .sessions
            .iter()
            .map(|(id, s)| {
                let (at, call, n, hook) = match &s.at {
                    At::Working => ("working", None, 0, false),
                    At::Done => ("done", None, 0, false),
                    At::Stopped => ("stopped", None, 0, false),
                    At::Question { id, n, hook, .. } => ("question", Some(id), *n, *hook),
                    At::Plan { id } => ("plan", Some(id), 0, false),
                    At::Prompt { id } => ("prompt", Some(id), 0, true),
                };
                let rows: Vec<&str> = s.rows.iter().map(|r| r.uuid.as_str()).collect();
                let v = json!({"machine": s.machine, "at": at, "call": call, "n": n, "hook": hook,
                               "rows": rows, "texts": s.texts(), "given": s.given, "away": s.away});
                (id, v)
            })
            .collect();
        json!({"snapshot": snap, "groups": groups, "sessions": sessions})
    }

    async fn act(&mut self, ask: &Value) -> Value {
        let w = self.world.clone();
        let text = |k: &str| ask[k].as_str().unwrap_or_default().to_owned();
        let ms = |k: &str| Duration::from_millis(ask[k].as_u64().unwrap_or(0));
        let (s, m) = (text("s"), text("m"));
        let on = ask["on"].as_bool().unwrap_or(false);
        match text("do").as_str() {
            "ask" => {
                let n = ask["n"].as_u64().unwrap_or(1) as usize;
                let call = w.ask(&s, n, ask["hook"] == true, ask["written"] != false);
                return json!({ "call": call });
            }
            "plan" => return json!({"call": w.plan(&s)}),
            "prompt" => return json!({"call": w.prompt(&s)}),
            "answer_there" => w.answer_there(&s),
            "interrupt" => w.interrupt(&s),
            "finish" => w.finish(&s),
            "work" => w.work(&s),
            "stop" => w.stop(&s),
            "schedule" => drop(w.with(&s, |s| s.scheduled = on)),
            "quiet" => w.state().quiet = on,
            "stale_hook" => drop(w.with(&s, |s| s.stale_hook = on)),
            "says" => drop(w.with(&s, |s| s.says("Something new."))),
            "move" => {
                let (to, gap) = (text("to"), ms("gap_ms"));
                tokio::spawn(async move { w.move_to(&s, &to, gap).await });
            }
            "silent" => {
                let all = &mut w.state().silent;
                if on {
                    all.insert(m);
                } else {
                    all.remove(&m);
                }
            }
            "agent_restarts" => w.forget_watches(&m),
            "lose_result" => drop(w.state().lose_result.insert(m)),
            "net" => match text("mode").as_str() {
                "up" => self.net.set(Mode::Up),
                "down" => self.net.set(Mode::Down),
                "stall" => self.net.set(Mode::Stall),
                _ => self.net.cut(),
            },
            "server_restarts" => {
                let old = self.server.take().unwrap();
                let new = tokio::task::spawn_blocking(move || old.restart())
                    .await
                    .unwrap();
                self.server = Some(new);
            }
            "truth" => return self.truth(),
            other => return json!({"error": format!("{other}: unknown")}),
        }
        json!({})
    }
}

async fn fleet(conn: TcpStream) {
    let (r, mut w) = conn.into_split();
    let mut lines = BufReader::new(r).lines();
    let mut fleet: Option<Fleet> = None;
    while let Ok(Some(line)) = lines.next_line().await {
        let ask: Value = serde_json::from_str(&line).unwrap();
        let said = match &mut fleet {
            Some(f) => f.act(&ask).await,
            None => {
                let (f, said) = Fleet::new(&ask).await;
                fleet = Some(f);
                said
            }
        };
        if w.write_all(format!("{said}\n").as_bytes()).await.is_err() {
            break;
        }
    }
    // Its server's runtime can't be dropped on an async worker.
    let _ = tokio::task::spawn_blocking(move || drop(fleet)).await;
}

/// Serves fleets until the program that started it closes its standard input.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "started by the phone app's StateSyncTest"]
async fn serve() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut out = std::io::stdout();
    writeln!(
        out,
        "\nSTATE SYNC RIG {}",
        listener.local_addr().unwrap().port()
    )
    .unwrap();
    out.flush().unwrap();
    let ended = tokio::task::spawn_blocking(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
    });
    tokio::pin!(ended);
    loop {
        tokio::select! {
            got = listener.accept() => drop(tokio::spawn(fleet(got.unwrap().0))),
            _ = &mut ended => return,
        }
    }
}
