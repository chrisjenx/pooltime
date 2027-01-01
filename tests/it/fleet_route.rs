//! Whole agents beside a fleet server they can reach two ways: by the name they joined with, and
//! directly. Each way goes through a gate that can be shut.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use futures_util::StreamExt;
use pooltime::config::FleetCfg;
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::direct::Direct;
use pooltime::fleet::server::Settings;
use pooltime::fleet::ssh::client::Creds;
use pooltime::fleet::tls;
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::fleet_rig::{agent_named, Agent};
use crate::fleet_server::{start_in, Fleet};
use crate::support::eventually;
use crate::support::procs::free_port;

const FAKE_CLAUDE: &str = r#"case "$1" in
  --version) echo "2.1.99 (Claude Code)" ;;
  agents) cat "$FAKE_DIR/agents.json" ;;
esac
"#;

/// A way to the server's port (set once it is known). Shut, it ends its connections and takes
/// no new one.
struct Gate {
    port: u16,
    open: watch::Sender<bool>,
    /// Connections carried so far.
    seen: Arc<AtomicUsize>,
}

async fn gate(to: Arc<OnceLock<u16>>) -> Gate {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let (open, way) = watch::channel(true);
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = l.accept().await {
            let (mut way, to, count) = (way.clone(), to.clone(), count.clone());
            if !*way.borrow() {
                continue;
            }
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let Ok(mut up) = TcpStream::connect(("127.0.0.1", *to.get().unwrap())).await else {
                    return;
                };
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut tcp, &mut up) => {}
                    _ = way.wait_for(|open| !open) => {}
                }
            });
        }
    });
    Gate { port, open, seen }
}

struct Net {
    f: Fleet,
    admin: String,
    name: Gate,
    near: Gate,
    mini: Agent,
    laptop: Agent,
}

/// A server, and two machines that joined it by its name.
async fn net(direct: bool) -> Net {
    let to = Arc::new(OnceLock::new());
    let (name, near) = (gate(to.clone()).await, gate(to.clone()).await);
    let near_port = near.port;
    let mut f = start_in(|dir| {
        let own = tls::load_or_create(&dir.join("tls"), None).unwrap();
        let cfg = FleetCfg {
            direct: true,
            direct_addresses: vec![format!("127.0.0.1:{near_port}").parse().unwrap()],
            ..FleetCfg::default()
        };
        Settings {
            // An older server says nothing of it.
            direct: direct.then(|| Direct::new(&cfg, &own.fingerprint)),
            ..Settings::default()
        }
    })
    .await;
    let port = f.base.rsplit(':').next().unwrap().parse().unwrap();
    to.set(port).unwrap();
    let admin = f.join(Role::Admin, "owner").await;
    // What the machines join, while this test asks the server itself.
    let own = std::mem::replace(&mut f.base, format!("https://localhost:{}", name.port));
    let mini = agent_named(&f, "mini", FAKE_CLAUDE, json!([]), |_| {}).await;
    let laptop = agent_named(&f, "laptop", FAKE_CLAUDE, json!([]), |_| {}).await;
    f.base = own;
    Net {
        f,
        admin,
        name,
        near,
        mini,
        laptop,
    }
}

impl Net {
    /// The laptop opens a shell connection to the mini: through both machines' connections to
    /// the server, by a request, a poll and two websockets.
    async fn shell_answers(&self) -> bool {
        let Ok(creds) = Creds::load(self.laptop.fleet_dir()) else {
            return false;
        };
        let Ok(mut ws) = creds.connect("mini").await else {
            return false;
        };
        let first = tokio::time::timeout(std::time::Duration::from_secs(20), ws.next()).await;
        matches!(first, Ok(Some(Ok(m))) if m.clone().into_data().starts_with(b"SSH-2.0"))
    }

    async fn online(&self) -> bool {
        let r = self
            .f
            .req("GET", "/fleet/v1/ssh/hosts", Some(&self.admin), None)
            .await;
        let v: serde_json::Value = r.json().await.unwrap_or_default();
        let on = |h: &serde_json::Value| h["online"] == true;
        v["hosts"]
            .as_array()
            .is_some_and(|h| h.len() == 2 && h.iter().all(on))
    }

    fn heard(&self) -> bool {
        [&self.mini, &self.laptop]
            .iter()
            .all(|a| a.fleet_dir().join("agent-server.direct.json").exists())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn machines_near_the_server_need_no_name_and_go_back_to_it() {
    let mut n = net(true).await;
    eventually("both machines heard the direct path", || async {
        n.heard() && n.online().await
    })
    .await;
    // The internet line goes: what a machine does with the server goes on, also after its agent
    // started again meanwhile.
    n.name.open.send_replace(false);
    let by_name = n.name.seen.load(Ordering::SeqCst);
    assert!(n.shell_answers().await);
    n.mini.restart().await;
    eventually("a shell on the machine that started again", || {
        n.shell_answers()
    })
    .await;
    assert_eq!(n.name.seen.load(Ordering::SeqCst), by_name);
    // The machines leave the network, where the name works.
    n.name.open.send_replace(true);
    n.near.open.send_replace(false);
    eventually("a shell by the name", || n.shell_answers()).await;
    let near = n.near.seen.load(Ordering::SeqCst);
    assert!(n.name.seen.load(Ordering::SeqCst) > by_name);
    // And come back.
    n.near.open.send_replace(true);
    eventually("the direct path again", || async {
        n.shell_answers().await && n.near.seen.load(Ordering::SeqCst) > near + 2
    })
    .await;
    assert!(n.online().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_server_is_reached_as_before() {
    let n = net(false).await;
    eventually("a shell by the name", || async {
        n.online().await && n.shell_answers().await
    })
    .await;
    assert!(!n.heard());
    assert_eq!(n.near.seen.load(Ordering::SeqCst), 0);
}

/// A computer whose remote pool is set by a name that doesn't resolve, while its agent reaches the
/// fleet server directly: pool commands say which setting and why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_remote_pool_by_an_unknown_name_says_so_while_the_direct_path_works() {
    let n = net(true).await;
    eventually("both machines heard the direct path", || async {
        n.heard() && n.online().await
    })
    .await;
    n.name.open.send_replace(false);
    let home = tempfile::tempdir().unwrap();
    let pt = home.path().join("pooltime");
    std::fs::create_dir(&pt).unwrap();
    std::os::unix::fs::symlink(n.laptop.fleet_dir(), pt.join("fleet")).unwrap();
    std::fs::write(
        pt.join("remote-pool.toml"),
        format!(
            "url = \"http://pool-name.invalid:3460\"\nkey = \"{}\"\n",
            "a".repeat(64)
        ),
    )
    .unwrap();
    // Nothing listens there: no pool of this computer's own.
    let port = free_port().to_string();
    for args in [&["keys", "add", "ci"][..], &["keys", "list"], &["status"]] {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.args(args)
            .env_clear()
            .env("HOME", home.path())
            .env("POOLTIME_HOME", &pt)
            .env("POOLTIME_PORT", &port)
            .kill_on_drop(true);
        let out = tokio::time::timeout(std::time::Duration::from_secs(30), c.output())
            .await
            .unwrap()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && out.stdout.is_empty(), "{err}");
        for said in [
            "the name pool-name.invalid can't be resolved",
            "`url` in remote-pool.toml",
            "pooltime pool use-remote http://<address>:3460",
        ] {
            assert!(err.contains(said), "{args:?}: {err}");
        }
        assert!(!err.contains(&"a".repeat(64)), "never printed");
    }
    assert!(n.shell_answers().await);
}
