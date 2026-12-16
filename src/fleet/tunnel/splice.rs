//! The server's half of a tunnel: copy websocket frames between the view and the agent,
//! unmodified, until either side closes or stops answering pings.
//!
//! Nothing is buffered beyond one frame per direction: a frame read from one side is only
//! followed by the next read once the other side has taken it, so a slow reader slows the
//! writer (backpressure) and memory stays bounded by the frame size limit.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bytes::Bytes;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use tokio::sync::Mutex;
use tokio::time::Instant;

/// Why a splice ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Side `a` closed (or its connection ended); its close frame's reason, if any.
    AClosed(Option<String>),
    BClosed(Option<String>),
    /// Side `a` sent nothing (not even a pong) for the dead-after time.
    ADead,
    BDead,
}

/// Bytes copied each way, and why it ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpliceStats {
    pub a_to_b: u64,
    pub b_to_a: u64,
    pub end: End,
}

/// How long the closing frames may take to go out.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Splice two websockets: [`splice_halves`] on their halves.
pub async fn splice(
    a: WebSocket,
    b: WebSocket,
    ping: Duration,
    dead_after: Duration,
) -> SpliceStats {
    let (a_tx, a_rx) = a.split();
    let (b_tx, b_rx) = b.split();
    splice_halves(a_rx, a_tx, b_rx, b_tx, ping, dead_after).await
}

fn ms_since(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// What the splice knows about one side's liveness.
#[derive(Default)]
struct Liveness {
    /// When it last sent anything (ms since the start).
    heard: AtomicU64,
    /// Its frame waits for the other side to take it, so it isn't being read: its silence is
    /// the other side's backpressure, not its own.
    held: AtomicBool,
}

/// Copy data frames from `rx` to `tx` until `rx` ends or closes (its close frame's reason) or
/// `tx` fails. Every frame from `rx` counts as hearing from it, and so does the end of a wait
/// for `tx` (it was not read meanwhile).
async fn copy<R, T, E>(
    mut rx: R,
    tx: &Mutex<T>,
    live: &Liveness,
    count: &AtomicU64,
    start: Instant,
) -> Option<String>
where
    R: Stream<Item = Result<Message, E>> + Unpin,
    T: Sink<Message> + Unpin,
{
    while let Some(Ok(msg)) = rx.next().await {
        live.heard.store(ms_since(start), Ordering::Relaxed);
        let len = match &msg {
            Message::Binary(b) => b.len(),
            Message::Text(t) => t.as_str().len(),
            Message::Close(frame) => return frame.as_ref().map(|f| f.reason.as_str().to_owned()),
            // Pings are answered by the websocket itself; pongs only say the side is alive.
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        live.held.store(true, Ordering::Relaxed);
        let sent = tx.lock().await.send(msg).await;
        live.held.store(false, Ordering::Relaxed);
        live.heard.store(ms_since(start), Ordering::Relaxed);
        if sent.is_err() {
            return None;
        }
        count.fetch_add(len as u64, Ordering::Relaxed);
    }
    None
}

/// Whether `side` has been silent for `dead_ms` on its own account. Time it is held up by
/// `other` (its frame waits for `other`, which we still read) doesn't count; when both are held
/// up by each other, neither reads and both count.
fn silent(side: &Liveness, other: &Liveness, now: u64, dead_ms: u64, start: Instant) -> bool {
    if side.held.load(Ordering::Relaxed) && !other.held.load(Ordering::Relaxed) {
        side.heard
            .store(ms_since(start).max(now), Ordering::Relaxed);
        return false;
    }
    now.saturating_sub(side.heard.load(Ordering::Relaxed)) >= dead_ms
}

/// Ping both sides every `ping`; returns once one of them has been silent for `dead_after`.
async fn keepalive<A, B>(
    a_tx: &Mutex<A>,
    b_tx: &Mutex<B>,
    [a, b]: [&Liveness; 2],
    start: Instant,
    ping: Duration,
    dead_after: Duration,
) -> End
where
    A: Sink<Message> + Unpin,
    B: Sink<Message> + Unpin,
{
    let dead_ms = u64::try_from(dead_after.as_millis()).unwrap_or(u64::MAX);
    let mut tick = tokio::time::interval_at(start + ping, ping);
    loop {
        tick.tick().await;
        let now = ms_since(start);
        if silent(a, b, now, dead_ms, start) {
            return End::ADead;
        }
        if silent(b, a, now, dead_ms, start) {
            return End::BDead;
        }
        // A side busy taking a large frame gets its ping after it (the lock is fair); never wait
        // past the next tick for it.
        let _ = tokio::time::timeout(ping, async {
            let _ = a_tx.lock().await.send(Message::Ping(Bytes::new())).await;
        })
        .await;
        let _ = tokio::time::timeout(ping, async {
            let _ = b_tx.lock().await.send(Message::Ping(Bytes::new())).await;
        })
        .await;
    }
}

/// Close frame for the side that didn't end the splice: the other side's reason, if any.
fn close_frame(reason: Option<&str>) -> Message {
    Message::Close(Some(CloseFrame {
        code: axum::extract::ws::close_code::NORMAL,
        reason: reason.map(close_reason).unwrap_or_default().into(),
    }))
}

/// A close reason fits in 123 bytes; cut at a character boundary.
pub fn close_reason(reason: &str) -> String {
    let mut end = reason.len().min(123);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

/// Send `frame` (a close) and close `tx`, giving up after [`CLOSE_WAIT`].
async fn finish<T: Sink<Message> + Unpin>(mut tx: T, frame: Message) {
    let _ = tokio::time::timeout(CLOSE_WAIT, async {
        let _ = tx.send(frame).await;
        let _ = tx.close().await;
    })
    .await;
}

/// Copy frames between `a` and `b` (each given as its read and write halves) both ways,
/// unmodified, until one side closes (the other gets a close frame with its reason) or one side
/// is silent for `dead_after` (it is pinged every `ping`). A side isn't read while its frame
/// waits for the other to take it (backpressure); that time doesn't count as its silence. Both sides get a close frame, and
/// every half is dropped, when this returns.
pub async fn splice_halves<AR, AT, BR, BT, E1, E2>(
    a_rx: AR,
    a_tx: AT,
    b_rx: BR,
    b_tx: BT,
    ping: Duration,
    dead_after: Duration,
) -> SpliceStats
where
    AR: Stream<Item = Result<Message, E1>> + Unpin,
    AT: Sink<Message> + Unpin,
    BR: Stream<Item = Result<Message, E2>> + Unpin,
    BT: Sink<Message> + Unpin,
{
    let start = Instant::now();
    let (live_a, live_b) = (Liveness::default(), Liveness::default());
    let (a_to_b, b_to_a) = (AtomicU64::new(0), AtomicU64::new(0));
    let (a_tx, b_tx) = (Mutex::new(a_tx), Mutex::new(b_tx));
    let end = tokio::select! {
        r = copy(a_rx, &b_tx, &live_a, &a_to_b, start) => End::AClosed(r),
        r = copy(b_rx, &a_tx, &live_b, &b_to_a, start) => End::BClosed(r),
        d = keepalive(&a_tx, &b_tx, [&live_a, &live_b], start, ping, dead_after) => d,
    };
    let (to_a, to_b) = match &end {
        End::AClosed(r) => (close_frame(None), close_frame(r.as_deref())),
        End::BClosed(r) => (close_frame(r.as_deref()), close_frame(None)),
        End::ADead | End::BDead => (
            close_frame(Some("the other side stopped answering")),
            close_frame(Some("the other side stopped answering")),
        ),
    };
    tokio::join!(
        finish(a_tx.into_inner(), to_a),
        finish(b_tx.into_inner(), to_b)
    );
    SpliceStats {
        a_to_b: a_to_b.into_inner(),
        b_to_a: b_to_a.into_inner(),
        end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;
    use std::pin::Pin;
    use tokio::sync::mpsc;

    type Rx = Pin<Box<dyn Stream<Item = Result<Message, Infallible>> + Send>>;
    type Tx = Pin<Box<dyn Sink<Message, Error = ()> + Send>>;

    /// One side of a splice as the test sees it: what it sends in, what comes out to it.
    struct Side {
        input: mpsc::Sender<Message>,
        output: mpsc::Receiver<Message>,
    }

    /// Halves for the splice plus the test's ends; `out_cap` bounds what the side buffers.
    fn side(in_cap: usize, out_cap: usize) -> (Rx, Tx, Side) {
        let (in_tx, in_rx) = mpsc::channel::<Message>(in_cap);
        let (out_tx, out_rx) = mpsc::channel::<Message>(out_cap);
        let rx: Rx = Box::pin(futures_util::stream::unfold(in_rx, |mut rx| async move {
            rx.recv().await.map(|m| (Ok(m), rx))
        }));
        let tx: Tx = Box::pin(futures_util::sink::unfold(
            out_tx,
            |tx, m: Message| async move {
                tx.send(m).await.map_err(|_| ())?;
                Ok(tx)
            },
        ));
        (
            rx,
            tx,
            Side {
                input: in_tx,
                output: out_rx,
            },
        )
    }

    const PING: Duration = Duration::from_secs(20);
    const DEAD: Duration = Duration::from_secs(60);

    async fn next_data(s: &mut Side) -> Message {
        loop {
            match s.output.recv().await.expect("side still open") {
                Message::Ping(_) => continue,
                m => return m,
            }
        }
    }

    #[tokio::test]
    async fn splice_copies_both_ways_unmodified() {
        let (a_rx, a_tx, mut a) = side(8, 8);
        let (b_rx, b_tx, mut b) = side(8, 8);
        let task = tokio::spawn(splice_halves(a_rx, a_tx, b_rx, b_tx, PING, DEAD));
        let all: Vec<u8> = (0..=255).collect();
        a.input
            .send(Message::Binary(Bytes::from(all.clone())))
            .await
            .unwrap();
        a.input
            .send(Message::Text("GET / HTTP/1.1".into()))
            .await
            .unwrap();
        b.input
            .send(Message::Binary(Bytes::from_static(
                b"\0\r\nHTTP/1.1 200 OK",
            )))
            .await
            .unwrap();
        assert_eq!(next_data(&mut b).await, Message::Binary(Bytes::from(all)));
        assert_eq!(
            next_data(&mut b).await,
            Message::Text("GET / HTTP/1.1".into())
        );
        assert_eq!(
            next_data(&mut a).await,
            Message::Binary(Bytes::from_static(b"\0\r\nHTTP/1.1 200 OK"))
        );
        drop(a.input);
        let stats = task.await.unwrap();
        assert_eq!((stats.a_to_b, stats.b_to_a), (256 + 14, 18));
    }

    #[tokio::test]
    async fn close_on_one_side_closes_the_other() {
        let (a_rx, a_tx, mut a) = side(8, 8);
        let (b_rx, b_tx, mut b) = side(8, 8);
        let task = tokio::spawn(splice_halves(a_rx, a_tx, b_rx, b_tx, PING, DEAD));
        b.input
            .send(Message::Binary(Bytes::from_static(b"last")))
            .await
            .unwrap();
        b.input
            .send(Message::Close(Some(CloseFrame {
                code: 1011,
                reason: "nothing is listening on 5173 on laptop".into(),
            })))
            .await
            .unwrap();
        // The data before the close still arrives, then the close with the reason.
        assert_eq!(
            next_data(&mut a).await,
            Message::Binary(Bytes::from_static(b"last"))
        );
        match next_data(&mut a).await {
            Message::Close(Some(f)) => {
                assert_eq!(f.reason.as_str(), "nothing is listening on 5173 on laptop")
            }
            m => panic!("expected a close, got {m:?}"),
        }
        let stats = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("splice ends")
            .unwrap();
        assert!(matches!(stats.end, End::BClosed(Some(_))));
        // The side that closed got a close too, and both outputs are dropped (no task holds
        // them).
        assert!(matches!(next_data(&mut b).await, Message::Close(_)));
        assert!(b.output.recv().await.is_none());
        assert!(a.output.recv().await.is_none());
        // Ending the connection without a close frame counts the same.
        let (a_rx, a_tx, a) = side(8, 8);
        let (b_rx, b_tx, mut b) = side(8, 8);
        let task = tokio::spawn(splice_halves(a_rx, a_tx, b_rx, b_tx, PING, DEAD));
        drop(a.input);
        assert!(matches!(next_data(&mut b).await, Message::Close(_)));
        assert_eq!(task.await.unwrap().end, End::AClosed(None));
    }

    #[tokio::test]
    async fn slow_reader_applies_backpressure() {
        // b takes one frame and is never read again.
        let (a_rx, a_tx, a) = side(1, 8);
        let (b_rx, b_tx, _b) = side(1, 1);
        let task = tokio::spawn(splice_halves(a_rx, a_tx, b_rx, b_tx, PING, DEAD));
        let frame = Message::Binary(Bytes::from(vec![7u8; 64 << 10]));
        let mut accepted = 0;
        for _ in 0..200 {
            match a.input.try_send(frame.clone()) {
                Ok(()) => accepted += 1,
                Err(mpsc::error::TrySendError::Full(_)) => {}
                Err(e) => panic!("{e}"),
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // One frame in b's buffer, one waiting to go in, one in a's input: nothing more is
        // read from a while b doesn't read.
        assert!(accepted <= 4, "splice read {accepted} frames ahead");
        assert!(!task.is_finished());
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_pings_close_after_dead_after() {
        let (a_rx, a_tx, mut a) = side(8, 64);
        let (b_rx, b_tx, mut b) = side(8, 64);
        let task = tokio::spawn(splice_halves(a_rx, a_tx, b_rx, b_tx, PING, DEAD));
        // a answers every ping; b never says anything.
        let answer = tokio::spawn(async move {
            while let Some(m) = a.output.recv().await {
                match m {
                    Message::Ping(_) => {
                        let _ = a.input.send(Message::Pong(Bytes::new())).await;
                    }
                    Message::Close(_) => return true,
                    _ => {}
                }
            }
            false
        });
        let t0 = Instant::now();
        let stats = task.await.unwrap();
        assert_eq!(stats.end, End::BDead);
        let took = t0.elapsed();
        assert!(took >= DEAD && took <= DEAD + PING, "{took:?}");
        assert!(answer.await.unwrap(), "a is told it closed");
        let mut pings = 0;
        while let Some(m) = b.output.recv().await {
            match m {
                Message::Ping(_) => pings += 1,
                Message::Close(_) => break,
                m => panic!("{m:?}"),
            }
        }
        assert!(pings >= 2, "b was pinged {pings} times");
    }

    #[tokio::test(start_paused = true)]
    async fn a_side_held_up_by_a_slow_reader_is_not_dead() {
        // a sends without end; b takes one frame and then stops reading, but keeps answering
        // (it pongs every 10 s). a's pongs queue behind its data, which b holds up: a is not
        // read, and that is the splice's doing, not a's silence.
        let (a_rx, a_tx, a) = side(1, 64);
        let (b_rx, b_tx, b) = side(8, 1);
        let task = tokio::spawn(splice_halves(a_rx, a_tx, b_rx, b_tx, PING, DEAD));
        let frame = Message::Binary(Bytes::from(vec![7u8; 1024]));
        let feed = tokio::spawn({
            let input = a.input.clone();
            async move { while input.send(frame.clone()).await.is_ok() {} }
        });
        let stop_ponging = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ponger = tokio::spawn({
            let (input, stop) = (b.input.clone(), stop_ponging.clone());
            async move {
                while !stop.load(Ordering::Relaxed) {
                    let _ = input.send(Message::Pong(Bytes::new())).await;
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
        });
        tokio::time::sleep(DEAD * 3).await;
        assert!(
            !task.is_finished(),
            "a held up by b's backpressure was called dead"
        );
        // b stops answering too: now it is dead, and the splice ends.
        stop_ponging.store(true, Ordering::Relaxed);
        let t0 = Instant::now();
        let stats = tokio::time::timeout(DEAD * 2, task)
            .await
            .expect("a silent side still closes the splice")
            .unwrap();
        assert_eq!(stats.end, End::BDead);
        assert!(
            t0.elapsed() >= DEAD - Duration::from_secs(10),
            "{:?}",
            t0.elapsed()
        );
        feed.abort();
        ponger.abort();
        drop((a, b));
    }

    #[test]
    fn close_reasons_fit_a_close_frame() {
        assert_eq!(close_reason("short"), "short");
        let long = "é".repeat(100);
        let cut = close_reason(&long);
        assert!(cut.len() <= 123 && long.starts_with(&cut));
    }
}
