//! The agent's half of a tunnel: check the port is one it may open, connect to it on loopback,
//! dial the server's websocket and pipe bytes both ways. Each tunnel runs in its own task; a
//! failure never touches the command or report loops.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::bail;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::client::Dialer;
use super::discover::Owned;
use crate::fleet::agent::config::AgentConfig;

/// How long connecting to the local port may take.
const LOCAL_CONNECT: Duration = Duration::from_secs(5);
/// The server pings every 20 s; silence for this long means it is gone.
const SERVER_SILENT: Duration = Duration::from_secs(60);
/// Bytes read from the local port per frame.
const CHUNK: usize = 16 << 10;

/// Where this agent may connect for `port`: tunnels are on, and a session here owns the port
/// (`owned`, from a recent discovery: only the addresses its own listener is on), or
/// `any_port` is asked for and allowed here (either loopback).
pub fn check(
    cfg: &AgentConfig,
    port: u16,
    any_port: bool,
    owned: &Owned,
) -> anyhow::Result<Vec<IpAddr>> {
    if !cfg.tunnel.enabled {
        bail!("port tunnels are off on {}", cfg.machine);
    }
    if let Some(addrs) = owned.get(&port) {
        return Ok(addrs.clone());
    }
    if any_port && cfg.tunnel.any_port {
        return Ok(vec![Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()]);
    }
    if any_port {
        bail!(
            "{} only opens ports its sessions listen on ([tunnel] any_port is off)",
            cfg.machine
        );
    }
    bail!("no session on {} listens on port {port} now", cfg.machine)
}

/// Connect to `port` on the first of `addrs` (loopback addresses) that answers.
pub async fn connect_local(
    port: u16,
    addrs: &[IpAddr],
    machine: &str,
) -> anyhow::Result<TcpStream> {
    for ip in addrs {
        let addr = SocketAddr::new(*ip, port);
        if let Ok(Ok(s)) = tokio::time::timeout(LOCAL_CONNECT, TcpStream::connect(addr)).await {
            let _ = s.set_nodelay(true);
            return Ok(s);
        }
    }
    bail!("nothing is listening on {port} on {machine}")
}

/// Bytes moved by one tunnel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipeStats {
    /// From the local port to the server.
    pub up: u64,
    pub down: u64,
}

/// Pipe `tcp` and `ws` both ways until either ends: the local side closing sends a close
/// frame; a close frame (or the server going silent) closes the local socket. Everything is
/// dropped when this returns.
pub async fn pipe<S>(tcp: TcpStream, ws: WebSocketStream<S>) -> PipeStats
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut tcp_rx, mut tcp_tx) = tcp.into_split();
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (n_up, n_down) = (AtomicU64::new(0), AtomicU64::new(0));
    let up = async {
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = match tcp_rx.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if ws_tx
                .send(Message::Binary(Bytes::copy_from_slice(&buf[..n])))
                .await
                .is_err()
            {
                return;
            }
            n_up.fetch_add(n as u64, Ordering::Relaxed);
        }
        let _ = ws_tx.send(Message::Close(None)).await;
        let _ = ws_tx.close().await;
    };
    let down = async {
        while let Ok(Some(Ok(msg))) = tokio::time::timeout(SERVER_SILENT, ws_rx.next()).await {
            let data = match msg {
                Message::Binary(b) => b,
                Message::Text(t) => Bytes::copy_from_slice(t.as_bytes()),
                Message::Close(_) => break,
                _ => continue,
            };
            if tcp_tx.write_all(&data).await.is_err() {
                break;
            }
            n_down.fetch_add(data.len() as u64, Ordering::Relaxed);
        }
        let _ = tcp_tx.shutdown().await;
    };
    tokio::select! {
        _ = up => {}
        _ = down => {}
    }
    PipeStats {
        up: n_up.into_inner(),
        down: n_down.into_inner(),
    }
}

/// Open tunnel `id` to `port`: refuse without connecting unless [`check`] allows it, connect
/// locally (a clear error when nothing listens), dial the server's agent half, then pipe in a
/// task of its own. Returns once the tunnel is open.
pub async fn open(
    cfg: &AgentConfig,
    dialer: &Dialer,
    id: &str,
    port: u16,
    any_port: bool,
    owned: &Owned,
) -> anyhow::Result<()> {
    let addrs = check(cfg, port, any_port, owned)?;
    let tcp = connect_local(port, &addrs, &cfg.machine).await?;
    let ws = dialer
        .dial(&format!("/fleet/v1/tunnels/{id}/agent"))
        .await?;
    tracing::info!(port, "tunnel open");
    tokio::spawn(async move {
        let stats = pipe(tcp, ws).await;
        tracing::info!(port, up = stats.up, down = stats.down, "tunnel closed");
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn cfg(enabled: bool, any_port: bool) -> AgentConfig {
        let mut c = AgentConfig::new(
            "https://127.0.0.1:1".into(),
            "t".into(),
            "laptop".into(),
            "/nonexistent/server.pem".into(),
        );
        c.tunnel.enabled = enabled;
        c.tunnel.any_port = any_port;
        c
    }

    /// A dialer that would fail if ever used (nothing listens on port 1, no certificate).
    fn dialer() -> Dialer {
        let d = tempfile::tempdir().unwrap();
        let pem = d.path().join("c.pem");
        let ca = crate::fleet::tls::test_ca::TestCa::new();
        std::fs::write(&pem, &ca.pem).unwrap();
        Dialer::new(
            "https://127.0.0.1:1",
            crate::fleet::tls::Trust::Pinned,
            &pem,
            "t",
        )
        .unwrap()
    }

    fn v4() -> Vec<IpAddr> {
        vec![Ipv4Addr::LOCALHOST.into()]
    }

    fn owning(port: u16) -> Owned {
        Owned::from([(port, v4())])
    }

    async fn no_accept(l: &TcpListener) {
        let got = tokio::time::timeout(Duration::from_millis(300), l.accept()).await;
        assert!(got.is_err(), "the port was connected to");
    }

    #[tokio::test]
    async fn refuses_unowned_port_without_connecting() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        // The server still lists the port, but no session here owns it now.
        let e = open(
            &cfg(true, false),
            &dialer(),
            "t1",
            port,
            false,
            &owning(port + 1),
        )
        .await
        .unwrap_err();
        assert_eq!(
            e.to_string(),
            format!("no session on laptop listens on port {port} now")
        );
        no_accept(&l).await;
        // Tunnels off: refused whatever is owned.
        let e = open(
            &cfg(false, true),
            &dialer(),
            "t1",
            port,
            true,
            &owning(port),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("off"), "{e}");
        no_accept(&l).await;
    }

    #[tokio::test]
    async fn refuses_any_port_when_config_disallows() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let e = open(
            &cfg(true, false),
            &dialer(),
            "t1",
            port,
            true,
            &Owned::new(),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("any_port is off"), "{e}");
        no_accept(&l).await;
        assert!(check(&cfg(true, true), port, true, &Owned::new()).is_ok());
        // A config allowing any port still needs the view to ask for it.
        assert!(check(&cfg(true, true), port, false, &Owned::new()).is_err());
    }

    #[tokio::test]
    async fn connect_refused_reports_a_clear_error() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let e = open(
            &cfg(true, false),
            &dialer(),
            "t1",
            port,
            false,
            &owning(port),
        )
        .await
        .unwrap_err();
        assert_eq!(
            e.to_string(),
            format!("nothing is listening on {port} on laptop")
        );
    }

    #[tokio::test]
    async fn the_owned_listener_is_reached_not_another_on_the_other_family() {
        // The session's dev server on [::1]:p; another process holds 127.0.0.1:p.
        let Ok(owned) = TcpListener::bind("[::1]:0").await else {
            return; // No IPv6 loopback here.
        };
        let port = owned.local_addr().unwrap().port();
        let Ok(other) = TcpListener::bind(("127.0.0.1", port)).await else {
            return; // Something else holds the IPv4 side.
        };
        let at = Owned::from([(port, vec![IpAddr::from(Ipv6Addr::LOCALHOST)])]);
        // The dial to the server fails (nothing there); the local connection came first.
        let e = open(&cfg(true, false), &dialer(), "t1", port, false, &at).await;
        assert!(e.is_err());
        let got = tokio::time::timeout(Duration::from_secs(5), owned.accept()).await;
        assert!(got.is_ok(), "the owned listener was not reached");
        no_accept(&other).await;
        // Asked for any port (allowed here), either loopback will do.
        let s = connect_local(
            port,
            &check(&cfg(true, true), port, true, &Owned::new()).unwrap(),
            "laptop",
        )
        .await
        .unwrap();
        assert!(s.peer_addr().unwrap().is_ipv4());
    }

    /// A websocket pair over loopback: (the agent's client side, the server's side).
    async fn ws_pair() -> (WebSocketStream<TcpStream>, WebSocketStream<TcpStream>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            tokio_tungstenite::accept_async(s).await.unwrap()
        });
        let tcp = TcpStream::connect(addr).await.unwrap();
        let (client, _) = tokio_tungstenite::client_async(format!("ws://{addr}/"), tcp)
            .await
            .unwrap();
        (client, server.await.unwrap())
    }

    /// A local "dev server" and the agent's connection to it.
    async fn local_pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let ours = connect_local(port, &v4(), "laptop").await.unwrap();
        let (theirs, _) = l.accept().await.unwrap();
        (ours, theirs)
    }

    #[tokio::test]
    async fn tcp_close_closes_the_websocket() {
        let (client, mut server) = ws_pair().await;
        let (ours, mut dev) = local_pair().await;
        let task = tokio::spawn(pipe(ours, client));
        // Both ways first.
        server
            .send(Message::Binary(Bytes::from_static(
                b"GET / HTTP/1.1\r\n\r\n",
            )))
            .await
            .unwrap();
        let mut got = [0u8; 18];
        dev.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"GET / HTTP/1.1\r\n\r\n");
        dev.write_all(b"HTTP/1.1 200 OK\r\n\r\nbye").await.unwrap();
        // The dev server closes mid-stream: what it sent arrives, then a close.
        drop(dev);
        let mut data = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), server.next())
                .await
                .unwrap()
            {
                Some(Ok(Message::Binary(b))) => data.extend_from_slice(&b),
                Some(Ok(Message::Close(_))) => break,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(data, b"HTTP/1.1 200 OK\r\n\r\nbye");
        let stats = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the pipe ends")
            .unwrap();
        assert_eq!(stats.up, 22);
    }

    #[tokio::test]
    async fn websocket_close_closes_the_tcp_socket() {
        let (client, mut server) = ws_pair().await;
        let (ours, mut dev) = local_pair().await;
        let task = tokio::spawn(pipe(ours, client));
        server.close(None).await.unwrap();
        let mut buf = [0u8; 8];
        let n = tokio::time::timeout(Duration::from_secs(5), dev.read(&mut buf))
            .await
            .expect("the dev server sees the close")
            .unwrap();
        assert_eq!(n, 0);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the pipe ends")
            .unwrap();
    }
}
