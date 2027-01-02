//! A phone's connection to the fleet server: one that can be cut, be down, or hang without a word.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Mode {
    Up,
    /// Nobody answers at the address, and what was open is closed.
    Down,
    /// Connections stay open, and nothing gets through.
    Stall,
}

/// The mode, and how often everything open was cut.
type State = (Mode, u64);

pub(crate) struct Net {
    pub port: u16,
    state: Arc<watch::Sender<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Net {
    fn drop(&mut self) {
        self.task.abort();
        self.cut();
    }
}

impl Net {
    pub(crate) fn to(server: u16) -> Net {
        let port = crate::support::procs::free_port();
        let state = Arc::new(watch::channel((Mode::Up, 0)).0);
        let task = tokio::spawn(listen(port, server, state.clone()));
        Net { port, state, task }
    }

    pub(crate) fn set(&self, mode: Mode) {
        self.state.send_modify(|s| {
            s.0 = mode;
            s.1 += u64::from(mode == Mode::Down);
        });
    }

    pub(crate) fn cut(&self) {
        self.state.send_modify(|s| s.1 += 1);
    }
}

async fn listen(port: u16, server: u16, state: Arc<watch::Sender<State>>) {
    let mut mode = state.subscribe();
    loop {
        if mode.wait_for(|s| s.0 != Mode::Down).await.is_err() {
            return;
        }
        let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        loop {
            tokio::select! {
                got = listener.accept() => if let Ok((phone, _)) = got {
                    tokio::spawn(carry(phone, server, state.subscribe()));
                },
                down = mode.wait_for(|s| s.0 == Mode::Down) => {
                    if down.is_err() {
                        return;
                    }
                    break;
                }
            }
        }
    }
}

async fn carry(phone: TcpStream, server: u16, mut state: watch::Receiver<State>) {
    let cut = state.borrow_and_update().1;
    let through = async {
        let mut open = state.clone();
        if open.wait_for(|s| s.0 == Mode::Up).await.is_err() {
            return;
        }
        let Ok(there) = TcpStream::connect(("127.0.0.1", server)).await else {
            return;
        };
        let (pr, pw) = phone.into_split();
        let (sr, sw) = there.into_split();
        tokio::select! {
            () = pass(pr, sw, state.clone()) => {}
            () = pass(sr, pw, state.clone()) => {}
        }
    };
    let mut gone = state.clone();
    tokio::select! {
        () = through => {}
        _ = gone.wait_for(|s| s.1 != cut) => {}
    }
}

async fn pass(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    mut state: watch::Receiver<State>,
) {
    let mut buf = vec![0; 64 * 1024];
    while let Ok(n @ 1..) = from.read(&mut buf).await {
        if state.wait_for(|s| s.0 == Mode::Up).await.is_err()
            || to.write_all(&buf[..n]).await.is_err()
        {
            return;
        }
    }
}
