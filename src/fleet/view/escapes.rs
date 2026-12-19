//! Escape sequences in a relayed byte stream: where they end (so nothing of ours lands inside
//! one, and one cut across two reads is judged whole), which are a terminal's replies to
//! queries, and which queries a session sends.

use std::time::{Duration, Instant};

/// End (exclusive) of the escape sequence at `buf[i]` (an ESC): CSI to its final byte,
/// OSC/DCS/APC/PM/SOS strings to ST (an OSC also to BEL; another ESC cuts a string short),
/// ESC with intermediates to a final byte, anything else two bytes. None when `buf` ends first.
pub fn seq_end(buf: &[u8], i: usize) -> Option<usize> {
    let n = buf.len();
    let kind = *buf.get(i + 1)?;
    match kind {
        b'[' => buf[i + 2..]
            .iter()
            .position(|b| (0x40..=0x7e).contains(b))
            .map(|p| i + 3 + p),
        b']' | b'P' | b'_' | b'^' | b'X' => (i + 2..n).find_map(|j| match buf[j] {
            0x07 if kind == b']' => Some(j + 1),
            0x1b if j + 1 < n => Some(if buf[j + 1] == b'\\' { j + 2 } else { j }),
            _ => None,
        }),
        0x20..=0x2f => buf[i + 2..]
            .iter()
            .position(|b| (0x30..=0x7e).contains(b))
            .map(|p| i + 3 + p),
        _ => Some(i + 2),
    }
}

/// How much of `buf` is whole: up to an escape sequence or a UTF-8 character that the end of
/// `buf` cuts short.
pub fn whole_len(buf: &[u8]) -> usize {
    let n = buf.len();
    let mut i = 0;
    while i < n {
        let b = buf[i];
        if b == 0x1b {
            match seq_end(buf, i) {
                Some(e) => i = e,
                None => return i,
            }
            continue;
        }
        let len = match b {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        };
        if i + len > n && buf[i + 1..].iter().all(|c| (0x80..=0xbf).contains(c)) {
            return i;
        }
        i += 1;
    }
    n
}

/// `buf` in pieces: each escape sequence alone, text between them; the last piece may be an
/// unfinished sequence.
pub fn pieces(buf: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut i = 0;
    std::iter::from_fn(move || {
        if i >= buf.len() {
            return None;
        }
        let start = i;
        i = if buf[i] == 0x1b {
            seq_end(buf, i).unwrap_or(buf.len())
        } else {
            buf[i..]
                .iter()
                .position(|&b| b == 0x1b)
                .map_or(buf.len(), |p| i + p)
        };
        Some(&buf[start..i])
    })
}

/// The kinds of terminal reply the relay tells apart, each matched to the query it answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Primary device attributes, `CSI ? … c` (asked with `CSI c`).
    Da1,
    /// Secondary device attributes, `CSI > … c` (asked with `CSI > c`).
    Da2,
    /// Cursor position, `CSI row ; col R` (asked with `CSI 6 n`).
    Cpr,
    /// Kitty keyboard flags, `CSI ? flags u` (asked with `CSI ? u`).
    Kitty,
    /// A mode's state, `CSI ? mode ; state $ y` (asked with `CSI ? mode $ p`).
    Mode,
    /// An OSC reply such as a colour, `OSC 11 ; rgb:… ST` (asked with `OSC 11 ; ? ST`).
    Osc,
    /// A DCS reply such as XTVERSION's `DCS > | name ST` (asked with `CSI > q`, `DCS + q`, …).
    Dcs,
    /// A window or cell size in pixels or cells, `CSI 4|6|8 ; … t` (asked with `CSI 14|16|18 t`).
    Window,
    /// A kitty graphics reply, `APC G … ST` (asked with a kitty graphics query, `a=q`).
    Apc,
}

const KINDS: usize = 9;

/// A CSI's parameter bytes and final byte; None for anything else (or one cut short).
fn csi(seq: &[u8]) -> Option<(&[u8], u8)> {
    let body = seq.strip_prefix(b"\x1b[")?;
    let (&fin, params) = body.split_last()?;
    params
        .iter()
        .all(|b| (0x20..=0x3f).contains(b))
        .then_some((params, fin))
}

/// The kind of reply `seq` (one whole or cut-short sequence) is, if it looks like one.
/// OSC and DCS strings are always replies (no key starts one); CSI replies have forms no key
/// takes, except a cursor position report, which modified F3 (`CSI 1 ; 5 R`) shares.
pub fn reply_kind(seq: &[u8]) -> Option<Kind> {
    if seq.starts_with(b"\x1b]") {
        return Some(Kind::Osc);
    }
    if seq.starts_with(b"\x1bP") {
        return Some(Kind::Dcs);
    }
    if seq.starts_with(b"\x1b_") {
        return Some(Kind::Apc);
    }
    let (params, fin) = csi(seq)?;
    let private = params.first() == Some(&b'?');
    let numbers = |p: &[u8]| p.iter().all(|c| c.is_ascii_digit() || *c == b';');
    match fin {
        b'c' if private => Some(Kind::Da1),
        b'c' if params.first() == Some(&b'>') => Some(Kind::Da2),
        b'u' if private => Some(Kind::Kitty),
        b'y' if private && params.ends_with(b"$") => Some(Kind::Mode),
        b'R' if numbers(params.strip_prefix(b"?").unwrap_or(params)) => Some(Kind::Cpr),
        b't' if numbers(params) && params.contains(&b';') => Some(Kind::Window),
        _ => None,
    }
}

/// The kind of reply the query `seq` (one whole sequence a session wrote) asks for.
fn query_kind(seq: &[u8]) -> Option<Kind> {
    if let Some(body) = seq.strip_prefix(b"\x1b]") {
        let body = body
            .strip_suffix(b"\x1b\\")
            .or_else(|| body.strip_suffix(b"\x07"))?;
        return body.ends_with(b"?").then_some(Kind::Osc);
    }
    if let Some(body) = seq.strip_prefix(b"\x1bP") {
        return (body.starts_with(b"$q") || body.starts_with(b"+q")).then_some(Kind::Dcs);
    }
    if let Some(body) = seq.strip_prefix(b"\x1b_G") {
        let keys = body.split(|&b| b == b';').next().unwrap_or_default();
        return keys
            .split(|&b| b == b',')
            .any(|kv| kv == b"a=q")
            .then_some(Kind::Apc);
    }
    let (params, fin) = csi(seq)?;
    match (fin, params) {
        (b'c', b"" | b"0") => Some(Kind::Da1),
        (b'c', b">" | b">0") => Some(Kind::Da2),
        (b'n', b"6" | b"?6") => Some(Kind::Cpr),
        (b'u', b"?") => Some(Kind::Kitty),
        (b'p', p) if p.ends_with(b"$") => Some(Kind::Mode),
        (b'q', b">" | b">0") => Some(Kind::Dcs),
        (b't', b"14" | b"16" | b"18" | b"14;2") => Some(Kind::Window),
        _ => None,
    }
}

/// Whether `seq` (one whole sequence a session wrote) is a terminal query whose answer does
/// not depend on what is on screen, so it can go to the terminal ahead of output held back:
/// every query [`Queries`] knows except the cursor position.
pub fn early_query(seq: &[u8]) -> bool {
    query_kind(seq).is_some_and(|k| k != Kind::Cpr)
}

/// How long after a session asks something its reply is let through to it, even while
/// stray replies are being dropped.
const ASKED_FOR: Duration = Duration::from_secs(5);

/// Which queries the session sent lately, read off its output.
#[derive(Default)]
pub struct Queries {
    carry: Vec<u8>,
    asked: [Option<Instant>; KINDS],
}

impl Queries {
    /// Take in what the session wrote at `now`.
    pub fn saw(&mut self, out: &[u8], now: Instant) {
        if self.carry.is_empty() && !out.contains(&0x1b) {
            return;
        }
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(out);
        let whole = whole_len(&buf);
        for seq in pieces(&buf[..whole]) {
            if let Some(k) = query_kind(seq) {
                self.asked[k as usize] = Some(now);
            }
        }
        // A query is short; a long unfinished string is something else.
        if buf.len() - whole <= 256 {
            self.carry = buf.split_off(whole);
        }
    }

    /// Whether the session asked for a `kind` reply lately.
    pub fn asked(&self, kind: Kind, now: Instant) -> bool {
        self.asked[kind as usize].is_some_and(|t| now.duration_since(t) < ASKED_FOR)
    }
}

/// How long an unfinished sequence typed in while replies are being dropped waits for its
/// rest before it is judged as it is.
pub const CARRY_WAIT: Duration = Duration::from_millis(30);
/// How long a cut-short reply string (`OSC 11 ; rgb:…` so far) waits for its rest: its head
/// is no key (Alt+] alone is two bytes), and dropping it early would type its tail.
pub const STRING_WAIT: Duration = Duration::from_secs(1);

/// Typed input on its way to the session. While stray terminal replies are expected (replies
/// to queries the view or a previous session sent before the hand-off, see
/// [`Replies::session_wrote`]; or just after a `←` went to the session, [`Replies::expect`]),
/// replies the session did not ask for are dropped, whole even when cut across reads: an
/// unfinished sequence waits up to [`CARRY_WAIT`] ([`STRING_WAIT`] for a reply string) for
/// its rest. Otherwise everything passes unchanged.
pub struct Replies {
    /// The session has written nothing yet, so it has asked nothing: every reply is stray.
    before_output: bool,
    until: Option<Instant>,
    carry: Vec<u8>,
    carried_at: Option<Instant>,
}

impl Replies {
    /// Expecting stray replies until the session first writes.
    pub fn new() -> Replies {
        Replies {
            before_output: true,
            until: None,
            carry: Vec::new(),
            carried_at: None,
        }
    }

    /// The session wrote at `now`: the first time, stray replies are still expected for
    /// `grace` (the view's last ones may be on their way), then only when [`Replies::expect`]ed.
    pub fn session_wrote(&mut self, now: Instant, grace: Duration) {
        if std::mem::take(&mut self.before_output) {
            self.expect(now + grace);
        }
    }

    /// Expect stray replies until `until` (or later, if already expecting them longer).
    pub fn expect(&mut self, until: Instant) {
        self.until = Some(self.until.map_or(until, |u| u.max(until)));
    }

    fn expecting(&mut self, now: Instant) -> bool {
        if self.until.is_some_and(|u| now >= u) {
            self.until = None;
        }
        self.before_output || self.until.is_some()
    }

    /// What of `data`, typed at `now`, goes to the session now.
    pub fn input(&mut self, data: &[u8], now: Instant, queries: &Queries) -> Vec<u8> {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(data);
        if !self.expecting(now) {
            self.carried_at = None;
            return buf;
        }
        let whole = whole_len(&buf);
        let tail = buf.split_off(whole);
        if !tail.is_empty() && tail[0] == 0x1b {
            self.carried_at.get_or_insert(now);
            self.carry = tail;
        } else {
            // A cut UTF-8 character: the session puts it together itself.
            buf.extend_from_slice(&tail);
            self.carried_at = None;
        }
        drop_replies(&buf, |k| !queries.asked(k, now))
    }

    /// When an unfinished sequence is waiting: by when it must be let go.
    pub fn due(&self) -> Option<Instant> {
        let string = self.carry.len() > 2 && reply_kind(&self.carry).is_some();
        let wait = if string { STRING_WAIT } else { CARRY_WAIT };
        self.carried_at.map(|t| t + wait)
    }

    /// An unfinished sequence that waited long enough ([`Replies::due`]), judged as it is: a cut-short string
    /// is dropped as a reply while replies are expected, anything else goes (a lone Esc).
    pub fn flush(&mut self, now: Instant, queries: &Queries) -> Option<Vec<u8>> {
        if self.due().is_none_or(|d| now < d) {
            return None;
        }
        self.carried_at = None;
        let buf = std::mem::take(&mut self.carry);
        // Two bytes are a key (Alt+] or Alt+P), never a reply's head.
        let out = if self.expecting(now) && buf.len() > 2 {
            drop_replies(&buf, |k| !queries.asked(k, now))
        } else {
            buf
        };
        Some(out)
    }
}

impl Default for Replies {
    fn default() -> Self {
        Self::new()
    }
}

/// `bytes` without the replies `drop` picks; an unfinished string at the end counts as one.
fn drop_replies(bytes: &[u8], drop: impl Fn(Kind) -> bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for p in pieces(bytes) {
        if p[0] == 0x1b && reply_kind(p).is_some_and(&drop) {
            continue;
        }
        out.extend_from_slice(p);
    }
    out
}

/// `bytes` without terminal replies: DCS and OSC strings (XTVERSION, colour queries), device
/// attributes, cursor position reports, kitty keyboard flags and mode reports. A string cut
/// short is dropped to its end; a CSI cut short is kept.
pub fn strip_terminal_responses(bytes: &[u8]) -> Vec<u8> {
    drop_replies(bytes, |_| true)
}

/// `bytes` without switches between the main and the alternate screen (`CSI ? 1049|1047|47 h|l`,
/// alone or among other modes, which stay): for a session drawn on a screen it does not own.
pub fn without_screen_switches(bytes: &[u8]) -> Vec<u8> {
    const SWITCHES: [&[u8]; 3] = [b"1049", b"1047", b"47"];
    let mut out = Vec::with_capacity(bytes.len());
    for piece in pieces(bytes) {
        let modes = csi(piece).and_then(|(params, fin)| {
            let modes = params.strip_prefix(b"?")?;
            matches!(fin, b'h' | b'l').then_some((modes, fin))
        });
        let Some((modes, fin)) = modes else {
            out.extend_from_slice(piece);
            continue;
        };
        let kept: Vec<&[u8]> = modes
            .split(|&b| b == b';')
            .filter(|m| !SWITCHES.contains(m))
            .collect();
        if kept.len() == modes.split(|&b| b == b';').count() {
            out.extend_from_slice(piece);
        } else if !kept.is_empty() {
            out.extend_from_slice(b"\x1b[?");
            out.extend_from_slice(&kept.join(&b';'));
            out.push(fin);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_switches_are_dropped_and_other_modes_kept() {
        let got = without_screen_switches(
            b"a\x1b[?1049h\x1b[2Jb\x1b[?1049lc\x1b[?47h\x1b[?1047l\x1b[?25;1049;1004h\x1b[?1049;2004l\x1b[?2026h\x1b[1049h",
        );
        assert_eq!(
            got,
            b"a\x1b[2Jbc\x1b[?25;1004h\x1b[?2004l\x1b[?2026h\x1b[1049h".to_vec()
        );
        // Not a switch: a longer mode number, and one cut short.
        assert_eq!(without_screen_switches(b"\x1b[?10490h"), b"\x1b[?10490h");
        assert_eq!(without_screen_switches(b"x\x1b[?104"), b"x\x1b[?104");
    }

    #[test]
    fn whole_len_stops_before_a_cut_sequence_or_character() {
        let cut = |b: &[u8]| whole_len(b);
        assert_eq!(cut(b"ab"), 2);
        assert_eq!(cut(b"ab\x1b"), 2);
        assert_eq!(cut(b"ab\x1b["), 2);
        assert_eq!(cut(b"ab\x1b[38;2;136;"), 2);
        assert_eq!(cut(b"ab\x1b[38;2;136;136;136m"), 21);
        assert_eq!(cut(b"a\x1b]11;?"), 1);
        assert_eq!(cut(b"a\x1b]11;?\x1b"), 1);
        assert_eq!(cut(b"a\x1b]11;?\x1b\\"), 9);
        assert_eq!(cut(b"a\x1b]0;t\x07"), 7);
        assert_eq!(cut(b"a\x1b(B"), 4);
        assert_eq!(cut(b"a\x1b("), 1);
        assert_eq!(cut(b"a\x1b7"), 3);
        assert_eq!(cut("a·".as_bytes()), 3);
        assert_eq!(cut(&"a·".as_bytes()[..2]), 1);
        assert_eq!(cut(&"a↓".as_bytes()[..3]), 1);
        // A stray lead byte that no continuation follows is not waited for.
        assert_eq!(cut(b"a\xe2b"), 3);
    }

    #[test]
    fn terminal_replies_are_dropped_and_keys_kept() {
        let strip = |b: &[u8]| String::from_utf8(strip_terminal_responses(b)).unwrap();
        assert_eq!(strip(b"\x1bP>|iTerm2 3.7.97501\x1b\\"), "");
        assert_eq!(strip(b"a\x1b[?62;4;22cb"), "ab");
        assert_eq!(strip(b"\x1b[>0;95;0c"), "");
        assert_eq!(strip(b"\x1b[24;80R"), "");
        assert_eq!(strip(b"\x1b[?0u"), "");
        assert_eq!(strip(b"\x1b[?2026;2$y"), "");
        assert_eq!(strip(b"\x1b]11;rgb:0000/0000/0000\x07x"), "x");
        assert_eq!(strip(b"\x1b]11;rgb:0/0/0\x1b\\x"), "x");
        assert_eq!(strip(b"\x1bP>|cut off"), "");
        // Keys survive: arrows, modified arrows, Alt+letter, plain text.
        for keys in ["\x1b[D", "\x1b[1;3A", "\x1bb", "hello", "\x1bOD", "\x1b[3~"] {
            assert_eq!(strip(keys.as_bytes()), keys);
        }
        assert_eq!(strip(b"\x1b[?25"), "\x1b[?25");
    }

    #[test]
    fn only_queries_answered_whatever_the_screen_go_early() {
        for q in [
            &b"\x1b[c"[..],
            b"\x1b[>c",
            b"\x1b[>q",
            b"\x1b[?u",
            b"\x1b[?2026$p",
            b"\x1b]11;?\x1b\\",
            b"\x1b]7501;?\x07",
            b"\x1bP+q544e\x1b\\",
            b"\x1b[16t",
            b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
        ] {
            assert!(early_query(q), "{q:?}");
        }
        for not in [
            &b"\x1b[6n"[..],
            b"\x1b[?6n",
            b"\x1b[?2026h",
            b"\x1b]11;rgb:0/0/0\x07",
            b"\x1b[38;2;1;2;3m",
            b"\x1b_Gi=31,a=T;AAAA\x1b\\",
            b"\x1b[8;24;80t",
        ] {
            assert!(!early_query(not), "{not:?}");
        }
    }

    #[test]
    fn queries_are_read_off_the_output_even_when_cut() {
        let t = Instant::now();
        let mut q = Queries::default();
        q.saw(b"text\x1b[38;2;1;2;3m\x1b]11", t);
        assert!(!q.asked(Kind::Osc, t));
        q.saw(b";?\x1b\\\x1b[c\x1b[>q\x1b[?u\x1b[6n\x1b[?2026$p", t);
        for k in [
            Kind::Osc,
            Kind::Da1,
            Kind::Dcs,
            Kind::Kitty,
            Kind::Cpr,
            Kind::Mode,
        ] {
            assert!(q.asked(k, t), "{k:?}");
        }
        assert!(!q.asked(Kind::Da2, t));
        q.saw(b"\x1b[16t\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\", t);
        assert!(q.asked(Kind::Window, t) && q.asked(Kind::Apc, t));
        // Setting a colour, a title or a mode asks nothing.
        let mut q = Queries::default();
        q.saw(
            b"\x1b]11;rgb:0/0/0\x1b\\\x1b]0;t\x07\x1b[?2026h\x1b[1;5R",
            t,
        );
        assert!((0..KINDS).all(|k| q.asked[k].is_none()));
        q.saw(b"\x1b[6n", t);
        assert!(!q.asked(Kind::Cpr, t + ASKED_FOR));
    }

    /// Keys and replies as a terminal sends them; `true` marks a reply.
    const TYPED: &[(&[u8], bool)] = &[
        (b"hi ", false),
        (b"\x1b]11;rgb:8888/8888/8888\x1b\\", true),
        ("·↓".as_bytes(), false),
        (b"\x1b[?62;22;52c", true),
        (b"\x1b[1;3A", false),
        (b"\x1b]10;rgb:ffff/ffff/ffff\x07", true),
        (b"\x1b[24;80R", true),
        (b"x", false),
        (b"\x1b[?1u", true),
        (b"\x1bP>|iTerm2 3.6.1\x1b\\", true),
        (b"\x1b[>0;95;0c", true),
        (b"\x1b[?2026;2$y", true),
        (b"\x1b[6;18;9t", true),
        (b"\x1b_Gi=31;OK\x1b\\", true),
        (b"\x1b[3~", false),
        (b"\x1b[13;2u", false),
        (b"\x1b", false),
    ];

    fn typed_bytes(replies: bool) -> Vec<u8> {
        TYPED
            .iter()
            .filter(|(_, r)| replies || !r)
            .flat_map(|(b, _)| b.to_vec())
            .collect()
    }

    /// Expecting stray replies until `until` (the session wrote at once, with that grace).
    fn expecting(t: Instant, until: Instant) -> Replies {
        let mut r = Replies::new();
        r.session_wrote(t, until - t);
        r
    }

    /// `data` cut at `cut` and typed in two reads (then left to wait out the carry).
    fn feed(r: &mut Replies, q: &Queries, data: &[u8], cut: usize, t: Instant) -> Vec<u8> {
        let mut got = r.input(&data[..cut], t, q);
        got.extend(r.input(&data[cut..], t + Duration::from_millis(1), q));
        got.extend(r.flush(t + Duration::from_secs(1), q).unwrap_or_default());
        got
    }

    #[test]
    fn stray_replies_cut_anywhere_never_reach_the_session_and_keys_do() {
        let data = typed_bytes(true);
        let keys = typed_bytes(false);
        let t = Instant::now();
        for cut in 0..=data.len() {
            let mut r = expecting(t, t + Duration::from_secs(10));
            let got = feed(&mut r, &Queries::default(), &data, cut, t);
            assert_eq!(
                got,
                keys,
                "cut at {cut}: {:?}",
                String::from_utf8_lossy(&got)
            );
        }
    }

    #[test]
    fn replies_the_session_asked_for_reach_it_whole() {
        let data = typed_bytes(true);
        let t = Instant::now();
        let mut q = Queries::default();
        q.saw(
            b"\x1b]11;?\x1b\\\x1b]10;?\x07\x1b[c\x1b[>c\x1b[6n\x1b[?u\x1b[>q\x1b[?2026$p\
              \x1b[16t\x1b_Gi=31,a=q;AAAA\x1b\\",
            t,
        );
        for cut in 0..=data.len() {
            let mut r = expecting(t, t + Duration::from_secs(10));
            assert_eq!(feed(&mut r, &q, &data, cut, t), data, "cut at {cut}");
        }
    }

    #[test]
    fn nothing_is_dropped_or_held_when_no_stray_replies_are_expected() {
        let data = typed_bytes(true);
        let t = Instant::now();
        let mut r = Replies::new();
        r.session_wrote(t, Duration::ZERO);
        // Modified F3 looks like a cursor position report; it is a key here.
        assert_eq!(r.input(b"\x1b[1;5R", t, &Queries::default()), b"\x1b[1;5R");
        for cut in 0..=data.len() {
            let mut got = r.input(&data[..cut], t, &Queries::default());
            assert_eq!(r.due(), None);
            got.extend(r.input(&data[cut..], t, &Queries::default()));
            assert_eq!(got, data, "cut at {cut}");
        }
    }

    #[test]
    fn expecting_replies_ends_and_can_start_again() {
        let t = Instant::now();
        let q = Queries::default();
        let mut r = expecting(t, t + Duration::from_millis(100));
        assert_eq!(r.input(b"\x1b[?1u", t, &q), b"");
        let later = t + Duration::from_millis(100);
        assert_eq!(r.input(b"\x1b[?1u", later, &q), b"\x1b[?1u");
        r.expect(later + Duration::from_millis(50));
        assert_eq!(r.input(b"\x1b[?1u", later, &q), b"");
        assert_eq!(
            r.input(b"\x1b[?1u", later + Duration::from_millis(50), &q),
            b"\x1b[?1u"
        );
    }

    #[test]
    fn a_lone_esc_waits_only_briefly() {
        let t = Instant::now();
        let q = Queries::default();
        let mut r = expecting(t, t + Duration::from_secs(10));
        assert_eq!(r.input(b"\x1b", t, &q), b"");
        assert_eq!(r.due(), Some(t + CARRY_WAIT));
        assert_eq!(r.flush(t, &q), None);
        assert_eq!(r.flush(t + CARRY_WAIT, &q), Some(b"\x1b".to_vec()));
        assert_eq!(r.due(), None);
        // A reply string cut short waits longer, and one that never finishes is dropped.
        assert_eq!(r.input(b"\x1b]11;rgb:88", t, &q), b"");
        assert_eq!(r.flush(t + CARRY_WAIT, &q), None);
        assert_eq!(r.input(b"88/8888/8888\x07x", t + CARRY_WAIT, &q), b"x");
        assert_eq!(r.input(b"\x1b]11;rgb:88", t, &q), b"");
        assert_eq!(r.flush(t + STRING_WAIT, &q), Some(Vec::new()));
        // Alt+] alone is a key.
        assert_eq!(r.input(b"\x1b]", t, &q), b"");
        assert_eq!(r.flush(t + CARRY_WAIT, &q), Some(b"\x1b]".to_vec()));
    }

    #[test]
    fn every_reply_before_the_session_writes_is_stray_then_a_grace_follows() {
        let t = Instant::now();
        let q = Queries::default();
        let mut r = Replies::new();
        // However long the session takes to start.
        let late = t + Duration::from_secs(60);
        assert_eq!(r.input(b"\x1b[?1ua", late, &q), b"a");
        r.session_wrote(late, Duration::from_millis(300));
        assert_eq!(
            r.input(b"\x1b[?1ub", late + Duration::from_millis(299), &q),
            b"b"
        );
        // Writing again does not reopen it.
        r.session_wrote(
            late + Duration::from_millis(300),
            Duration::from_millis(300),
        );
        let after = late + Duration::from_millis(300);
        assert_eq!(r.input(b"\x1b[?1u", after, &q), b"\x1b[?1u");
    }
}
