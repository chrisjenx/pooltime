//! A transcript's live conversation. Claude Code's JSONL is a tree: every row has a `uuid` and
//! the `parentUuid` of the row before it, and a rewind (Esc Esc, or pooltime's) parents the next
//! row to the row before the chosen prompt, leaving the old turns in the file as a dead branch.
//! Resume follows the chain back from the newest row.
//!
//! The chain alone is not the conversation: parallel and streamed tool calls hang results and the
//! rest of a message off it as side branches. So a row off the chain is dead only when it, or a
//! row between it and the chain, is a conversation row: a user row that is not only tool
//! results, or an assistant row of a message that is not on the chain. See
//! `docs/superpowers/specs/2026-12-13-session-rewind-design.md`.
//!
//! [`Index`] is built once per file and then extended with the bytes appended since, so a
//! 100+ MB transcript is read in full once per agent process. Read defensively: a line this code
//! does not understand is skipped.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use serde::de::{self, Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// A row id: a UUID as a number, or a hash of whatever else Claude Code wrote.
pub type Id = u128;

/// Transcripts indexed at once; the least recently used goes first.
const CACHE_FILES: usize = 32;

pub fn id_of(s: &str) -> Id {
    let hex: String = s.chars().filter(|c| *c != '-').collect();
    if hex.len() == 32 {
        if let Ok(v) = u128::from_str_radix(&hex, 16) {
            return v;
        }
    }
    let d = Sha256::digest(s.as_bytes());
    u128::from_be_bytes(d[..16].try_into().unwrap_or([0; 16]))
}

/// What a row is, as far as the live conversation is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A prompt of the user's: a rewind point.
    Prompt,
    /// Another user row that is conversation (a local command, a task notification).
    Said,
    /// An assistant row of message `msg` (0 when it has no id).
    Assistant { msg: Id },
    /// A user row holding only tool results.
    ToolResult,
    /// Attachments, system rows, meta rows.
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub offset: u64,
    pub parent: Option<Id>,
    /// The parent is the row before a compaction (`logicalParentUuid`), not a real parent.
    pub logical: bool,
    pub kind: Kind,
}

/// A rewind seen in the file: a dead conversation row at `dead` beside the live branch's first
/// row at `live`, both children of the same chain row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fork {
    pub dead: u64,
    pub live: u64,
}

#[derive(Default)]
struct Live {
    leaf: Option<Id>,
    chain: HashSet<Id>,
    /// Chain rows, leaf first.
    order: Vec<Id>,
    /// Message ids of the chain's assistant rows.
    mids: HashSet<Id>,
    /// Chain row → its child on the chain.
    next: HashMap<Id, Id>,
    forks: Vec<Fork>,
    /// Off-chain rows already judged: whether their path reaches the chain, and whether it holds
    /// a conversation row at or above them.
    dead: HashMap<Id, (bool, bool)>,
}

/// One transcript's rows, indexed up to `indexed_to`.
#[derive(Default)]
pub struct Index {
    ident: Option<(u64, u64)>,
    indexed_to: u64,
    nodes: HashMap<Id, Node>,
    /// The newest row that can be the conversation's end: not a tool result or an attachment,
    /// which can be written after the row the conversation goes on from.
    leaf: Option<Id>,
    /// Rows indexed since the live chain was last worked out.
    fresh: Vec<Id>,
    /// Offsets of `file-history-snapshot` and `file-history-delta` rows.
    history: Vec<u64>,
    live: Live,
}

impl fmt::Debug for Index {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Index")
            .field("indexed_to", &self.indexed_to)
            .field("rows", &self.nodes.len())
            .field("chain", &self.live.order.len())
            .finish_non_exhaustive()
    }
}

/// The top-level fields of a row this module reads; everything else is skipped unparsed. Every
/// field takes any JSON value (one of an unexpected type reads as absent), so a row is never
/// lost to a shape this code did not expect.
#[derive(Deserialize)]
struct Head {
    #[serde(rename = "type", default)]
    kind: Str,
    #[serde(default)]
    uuid: Str,
    #[serde(rename = "parentUuid", default)]
    parent: Str,
    #[serde(rename = "logicalParentUuid", default)]
    logical_parent: Str,
    #[serde(rename = "isSidechain", default)]
    sidechain: Flag,
    #[serde(rename = "isMeta", default)]
    meta: Flag,
    #[serde(rename = "isCompactSummary", default)]
    compact_summary: Flag,
    #[serde(default)]
    origin: Fields,
    #[serde(default)]
    message: Fields,
}

/// A string, or `None` for any other value.
#[derive(Default)]
struct Str(Option<String>);

/// `true`, or `false` for any other value.
#[derive(Default)]
struct Flag(bool);

/// The fields of an object this module reads (`kind` of an origin; `id` and `content` of a
/// message), or nothing for any other value.
#[derive(Default)]
struct Fields {
    kind: Option<String>,
    id: Option<String>,
    content: Option<ContentHead>,
}

/// Consume whatever value comes, keeping nothing.
fn skip<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn skip_map<'de, A: de::MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

macro_rules! ignore_others {
    ($out:expr) => {
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok($out)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok($out)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok($out)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok($out)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok($out)
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok($out)
        }
    };
}

impl<'de> Deserialize<'de> for Str {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Str;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any value")
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Str, E> {
                Ok(Str(Some(s.to_owned())))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Str, A::Error> {
                skip(seq).map(|()| Str(None))
            }
            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Str, A::Error> {
                skip_map(map).map(|()| Str(None))
            }
            ignore_others!(Str(None));
        }
        d.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for Flag {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Flag;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any value")
            }
            fn visit_bool<E: de::Error>(self, b: bool) -> Result<Flag, E> {
                Ok(Flag(b))
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Flag, E> {
                Ok(Flag(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Flag, A::Error> {
                skip(seq).map(|()| Flag(false))
            }
            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Flag, A::Error> {
                skip_map(map).map(|()| Flag(false))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Flag, E> {
                Ok(Flag(false))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Flag, E> {
                Ok(Flag(false))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Flag, E> {
                Ok(Flag(false))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Flag, E> {
                Ok(Flag(false))
            }
            fn visit_none<E: de::Error>(self) -> Result<Flag, E> {
                Ok(Flag(false))
            }
        }
        d.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Fields;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any value")
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
                let mut out = Fields::default();
                while let Some(key) = map.next_key::<Str>()? {
                    match key.0.as_deref() {
                        Some("kind") => out.kind = map.next_value::<Str>()?.0,
                        Some("id") => out.id = map.next_value::<Str>()?.0,
                        Some("content") => out.content = Some(map.next_value()?),
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Fields, E> {
                Ok(Fields::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Fields, A::Error> {
                skip(seq).map(|()| Fields::default())
            }
            ignore_others!(Fields::default());
        }
        d.deserialize_any(V)
    }
}

/// A message's content, reduced to what classifying it needs.
#[derive(Default)]
struct ContentHead {
    /// The start of its text (a string's, or the first text block's).
    start: String,
    tool_result: bool,
}

const START: usize = 64;

/// A content block's `type` and `text`.
#[derive(Default)]
struct BlockHead {
    kind: Option<String>,
    text: Option<String>,
}

impl<'de> Deserialize<'de> for BlockHead {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = BlockHead;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a content block")
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<BlockHead, A::Error> {
                let mut out = BlockHead::default();
                while let Some(key) = map.next_key::<Str>()? {
                    match key.0.as_deref() {
                        Some("type") => out.kind = map.next_value::<Str>()?.0,
                        Some("text") => out.text = map.next_value::<Str>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<BlockHead, E> {
                Ok(BlockHead::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<BlockHead, A::Error> {
                skip(seq).map(|()| BlockHead::default())
            }
            ignore_others!(BlockHead::default());
        }
        d.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for ContentHead {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ContentHead;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("message content")
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<ContentHead, E> {
                Ok(ContentHead {
                    start: s.chars().take(START).collect(),
                    tool_result: false,
                })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ContentHead, A::Error> {
                let mut out = ContentHead::default();
                while let Some(b) = seq.next_element::<BlockHead>()? {
                    match b.kind.as_deref() {
                        Some("tool_result") => out.tool_result = true,
                        Some("text") if out.start.is_empty() => {
                            out.start = b.text.unwrap_or_default().chars().take(START).collect();
                        }
                        _ => {}
                    }
                }
                Ok(out)
            }
            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<ContentHead, A::Error> {
                skip_map(map).map(|()| ContentHead::default())
            }
            ignore_others!(ContentHead::default());
        }
        d.deserialize_any(V)
    }
}

/// Text that marks a user row as Claude Code's own, not something the user typed.
pub(crate) const NOT_TYPED: &[&str] = &[
    "<local-command-",
    "<bash-input",
    "<command-name>",
    "<bash-stdout",
    "<bash-stderr",
    "<task-notification>",
    "<system-reminder>",
];

/// Whether a user row (not meta, not tool results) is a prompt the user typed: Claude Code marks
/// those `origin: {kind: "human"}`; rows without an origin (older versions) count unless their
/// text is one of Claude Code's own.
fn typed(origin: Option<&str>, start: &str) -> bool {
    match origin {
        Some(kind) => kind == "human",
        None => {
            let s = start.trim_start();
            !NOT_TYPED.iter().any(|t| s.starts_with(t))
        }
    }
}

/// One line as a node (with its id, and whether it can be the leaf), when it is a row of the
/// main conversation.
fn node(line: &[u8], offset: u64) -> Option<(Id, Node, bool)> {
    let head: Head = serde_json::from_slice(line).ok()?;
    let uuid = head.uuid.0.as_deref().filter(|u| !u.is_empty())?;
    if head.sidechain.0 {
        return None;
    }
    let content = head.message.content.as_ref();
    let (kind, anchor) = match head.kind.0.as_deref() {
        Some("assistant") => (
            Kind::Assistant {
                msg: head.message.id.as_deref().map_or(0, id_of),
            },
            true,
        ),
        Some("user") => {
            let tool = content.is_some_and(|c| c.tool_result);
            let kind = if tool {
                Kind::ToolResult
            } else if head.meta.0 {
                Kind::Other
            } else if !head.compact_summary.0
                && typed(
                    head.origin.kind.as_deref(),
                    content.map_or("", |c| c.start.as_str()),
                )
            {
                Kind::Prompt
            } else {
                Kind::Said
            };
            (kind, !tool)
        }
        Some("attachment") => (Kind::Other, false),
        _ => (Kind::Other, true),
    };
    let real = head.parent.0.as_deref().filter(|p| !p.is_empty());
    let logical = head.logical_parent.0.as_deref().filter(|p| !p.is_empty());
    let parent = real.or(logical).map(id_of);
    Some((
        id_of(uuid),
        Node {
            offset,
            parent,
            logical: real.is_none() && logical.is_some(),
            kind,
        },
        anchor,
    ))
}

#[cfg(unix)]
fn ident(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn ident(_: &std::fs::Metadata) -> (u64, u64) {
    (0, 0)
}

impl Index {
    /// Read what was appended to `path` since the last call (everything, when the file shrank or
    /// was replaced). Only complete lines are taken.
    pub fn update(&mut self, path: &Path) -> std::io::Result<()> {
        let f = std::fs::File::open(path)?;
        let meta = f.metadata()?;
        let id = ident(&meta);
        if self.ident != Some(id) || meta.len() < self.indexed_to {
            *self = Index {
                ident: Some(id),
                ..Index::default()
            };
        }
        if meta.len() == self.indexed_to {
            return Ok(());
        }
        let mut reader = BufReader::with_capacity(1 << 20, f);
        reader.seek(SeekFrom::Start(self.indexed_to))?;
        let mut pos = self.indexed_to;
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 || line.last() != Some(&b'\n') {
                break;
            }
            self.add_line(&line, pos);
            pos += n as u64;
        }
        self.indexed_to = pos;
        Ok(())
    }

    fn add_line(&mut self, line: &[u8], pos: u64) {
        if contains(line, b"\"file-history-") && kind_is_history(line) {
            self.history.push(pos);
            return;
        }
        if !contains(line, b"\"uuid\"") {
            return;
        }
        if let Some((id, node, anchor)) = node(line, pos) {
            self.nodes.insert(id, node);
            self.fresh.push(id);
            if anchor {
                self.leaf = Some(id);
            }
        }
    }

    /// Bytes indexed so far.
    pub fn indexed_to(&self) -> u64 {
        self.indexed_to
    }

    pub fn node(&self, id: Id) -> Option<&Node> {
        self.nodes.get(&id)
    }

    /// Offsets of the file-history rows, in file order.
    pub fn history(&self) -> &[u64] {
        &self.history
    }

    fn talk(&self, kind: Kind) -> bool {
        match kind {
            Kind::Prompt | Kind::Said => true,
            Kind::Assistant { msg } => msg == 0 || !self.live.mids.contains(&msg),
            Kind::ToolResult | Kind::Other => false,
        }
    }

    /// Work the live chain out again if rows came in since.
    pub fn refresh(&mut self) {
        if self.fresh.is_empty() && self.live.leaf == self.leaf {
            return;
        }
        if !self.extend() {
            self.rebuild();
        }
        self.fresh.clear();
    }

    /// The common case: the new leaf's chain runs into the old leaf, so the old chain still holds.
    fn extend(&mut self) -> bool {
        let (Some(old), Some(new)) = (self.live.leaf, self.leaf) else {
            return false;
        };
        let mut path = Vec::new();
        let mut cur = Some(new);
        while let Some(id) = cur {
            if id == old {
                break;
            }
            if self.live.chain.contains(&id) || path.len() > self.nodes.len() {
                return false;
            }
            path.push(id);
            cur = self.nodes.get(&id).and_then(|n| n.parent);
            if cur.is_none() {
                return false;
            }
        }
        let mut parent = old;
        for &id in path.iter().rev() {
            self.live.chain.insert(id);
            self.live.next.insert(parent, id);
            if let Some(Node {
                kind: Kind::Assistant { msg },
                ..
            }) = self.nodes.get(&id)
            {
                if *msg != 0 {
                    self.live.mids.insert(*msg);
                }
            }
            parent = id;
        }
        let mut order = path;
        order.append(&mut self.live.order);
        self.live.order = order;
        self.live.leaf = Some(new);
        self.live.dead.clear();
        // New rows off the chain may be a rewind's old branch growing, or a retry.
        let fresh = std::mem::take(&mut self.fresh);
        for id in &fresh {
            self.fork_at(*id);
        }
        self.fresh = fresh;
        true
    }

    fn rebuild(&mut self) {
        let mut live = Live {
            leaf: self.leaf,
            ..Live::default()
        };
        let mut cur = self.leaf;
        let mut prev: Option<Id> = None;
        while let Some(id) = cur {
            let Some(n) = self.nodes.get(&id) else { break };
            if !live.chain.insert(id) {
                break; // a parent loop
            }
            live.order.push(id);
            if let Kind::Assistant { msg } = n.kind {
                if msg != 0 {
                    live.mids.insert(msg);
                }
            }
            if let Some(p) = prev {
                live.next.insert(id, p);
            }
            prev = Some(id);
            cur = n.parent;
        }
        self.live = live;
        let ids: Vec<Id> = self.nodes.keys().copied().collect();
        for id in ids {
            self.fork_at(id);
        }
        self.live.forks.sort_by_key(|f| (f.live, f.dead));
        self.live.forks.dedup();
    }

    /// Record a fork when `id` is a dead conversation row whose parent is on the chain.
    fn fork_at(&mut self, id: Id) {
        if self.live.chain.contains(&id) {
            return;
        }
        let Some(n) = self.nodes.get(&id).copied() else {
            return;
        };
        let Some(p) = n.parent.filter(|p| self.live.chain.contains(p)) else {
            return;
        };
        if !self.talk(n.kind) {
            return;
        }
        if let Some(live) = self.live.next.get(&p).and_then(|c| self.nodes.get(c)) {
            let f = Fork {
                dead: n.offset,
                live: live.offset,
            };
            if !self.live.forks.contains(&f) {
                self.live.forks.push(f);
            }
        }
    }

    /// Whether the row `uuid` is part of the live conversation. Rows the index does not know
    /// (no uuid, or written after it was updated) count as live.
    pub fn shows(&mut self, uuid: &str) -> bool {
        if uuid.is_empty() {
            return true;
        }
        let id = id_of(uuid);
        if !self.nodes.contains_key(&id) || self.live.chain.contains(&id) {
            return true;
        }
        !self.is_dead(id)
    }

    fn is_dead(&mut self, id: Id) -> bool {
        let mut path = Vec::new();
        let mut cur = Some(id);
        // Up to the chain. A row is dead when its path reaches the chain and holds a
        // conversation row at or above it (the row itself included). A path that ends anywhere
        // else (a second root, a parent the file does not have) is not a branch of this
        // conversation, and nothing says it is dead.
        let (reaches, mut talk) = loop {
            let Some(c) = cur else { break (false, false) };
            if self.live.chain.contains(&c) {
                break (true, false);
            }
            if let Some(m) = self.live.dead.get(&c) {
                break *m;
            }
            let Some(n) = self.nodes.get(&c).copied() else {
                break (false, false);
            };
            if path.len() > self.nodes.len() {
                break (false, false); // a parent loop
            }
            path.push((c, self.talk(n.kind)));
            cur = n.parent;
        };
        for (c, t) in path.iter().rev() {
            talk |= *t;
            self.live.dead.insert(*c, (reaches, talk));
        }
        reaches && talk
    }

    /// Whether a rewind happened between what a reader at `after` has seen and what follows:
    /// a dead branch before `after` and its live replacement from `after` on.
    pub fn rewound_after(&self, after: u64) -> bool {
        self.live
            .forks
            .iter()
            .any(|f| f.dead < after && after <= f.live)
    }

    /// The live chain's prompts, oldest first, each with whether a compaction lies between it
    /// and the live end.
    pub fn prompts_compacted(&self) -> Vec<(Id, Node, bool)> {
        let mut out = Vec::new();
        let mut crossed = false;
        for id in &self.live.order {
            let Some(n) = self.nodes.get(id) else {
                continue;
            };
            if n.kind == Kind::Prompt {
                out.push((*id, *n, crossed));
            }
            crossed |= n.logical;
        }
        out.reverse();
        out
    }

    /// The live chain's prompts, oldest first.
    pub fn prompts(&self) -> Vec<(Id, Node)> {
        let mut out: Vec<(Id, Node)> = self
            .live
            .order
            .iter()
            .filter_map(|id| self.nodes.get(id).map(|n| (*id, *n)))
            .filter(|(_, n)| n.kind == Kind::Prompt)
            .collect();
        out.reverse();
        out
    }

    /// Whether `id` is on the live chain.
    pub fn on_chain(&self, id: Id) -> bool {
        self.live.chain.contains(&id)
    }

    /// The live chain's leaf.
    pub fn leaf(&self) -> Option<Id> {
        self.live.leaf
    }

    /// Assistant rows written after byte `from`.
    pub fn assistants_after(&self, from: u64) -> usize {
        self.nodes
            .values()
            .filter(|n| n.offset >= from && matches!(n.kind, Kind::Assistant { .. }))
            .count()
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn kind_is_history(line: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct T {
        #[serde(rename = "type", default)]
        kind: Option<String>,
    }
    serde_json::from_slice::<T>(line).is_ok_and(|t| {
        matches!(
            t.kind.as_deref(),
            Some("file-history-snapshot" | "file-history-delta")
        )
    })
}

#[derive(Default)]
struct Cache {
    files: HashMap<PathBuf, (Arc<Mutex<Index>>, u64)>,
    tick: u64,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn cached(path: &Path) -> Arc<Mutex<Index>> {
    let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    c.tick += 1;
    let tick = c.tick;
    if let Some((ix, used)) = c.files.get_mut(path) {
        *used = tick;
        return ix.clone();
    }
    if c.files.len() >= CACHE_FILES {
        if let Some(oldest) = c
            .files
            .iter()
            .min_by_key(|(_, (_, used))| *used)
            .map(|(p, _)| p.clone())
        {
            c.files.remove(&oldest);
        }
    }
    let ix = Arc::new(Mutex::new(Index::default()));
    c.files.insert(path.to_path_buf(), (ix.clone(), tick));
    ix
}

/// The index of `path`, brought up to date, locked for the caller.
pub struct Locked {
    ix: Arc<Mutex<Index>>,
}

impl Locked {
    pub fn get(&self) -> MutexGuard<'_, Index> {
        self.ix.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// `path`'s index, updated with what was appended and its live chain worked out.
pub fn open(path: &Path) -> std::io::Result<Locked> {
    let ix = cached(path);
    {
        let mut g = ix.lock().unwrap_or_else(|p| p.into_inner());
        g.update(path)?;
        g.refresh();
    }
    Ok(Locked { ix })
}

/// Read the line at `offset` in `path` (without its newline).
pub fn line_at(path: &Path, offset: u64) -> std::io::Result<Vec<u8>> {
    let mut f = BufReader::new(std::fs::File::open(path)?);
    f.seek(SeekFrom::Start(offset))?;
    let mut line = Vec::new();
    f.read_until(b'\n', &mut line)?;
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    Ok(line)
}

/// Synthetic branched transcripts for tests here and elsewhere.
#[doc(hidden)]
pub mod sample {
    use serde_json::{json, Value};

    /// A UUID-shaped id for test row `n`.
    pub fn u(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    pub fn prompt(n: u32, parent: Option<u32>, text: &str) -> Value {
        json!({
            "type": "user", "uuid": u(n), "parentUuid": parent.map(u),
            "isSidechain": false, "origin": {"kind": "human"},
            "timestamp": format!("2026-12-13T10:{:02}:00.000Z", n % 60),
            "message": {"role": "user", "content": text},
        })
    }

    pub fn assistant(n: u32, parent: u32, msg: &str, content: Value) -> Value {
        json!({
            "type": "assistant", "uuid": u(n), "parentUuid": u(parent), "isSidechain": false,
            "timestamp": format!("2026-12-13T10:{:02}:30.000Z", n % 60),
            "message": {"id": msg, "role": "assistant", "content": content},
        })
    }

    pub fn text(n: u32, parent: u32, msg: &str, text: &str) -> Value {
        assistant(n, parent, msg, json!([{"type": "text", "text": text}]))
    }

    pub fn tool_use(n: u32, parent: u32, msg: &str, id: &str) -> Value {
        assistant(
            n,
            parent,
            msg,
            json!([{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": "true"}}]),
        )
    }

    pub fn tool_result(n: u32, parent: u32, id: &str) -> Value {
        json!({
            "type": "user", "uuid": u(n), "parentUuid": u(parent), "isSidechain": false,
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]},
        })
    }

    pub fn system(n: u32, parent: u32, subtype: &str) -> Value {
        json!({"type": "system", "subtype": subtype, "uuid": u(n), "parentUuid": u(parent), "isSidechain": false})
    }

    pub fn attachment(n: u32, parent: u32) -> Value {
        json!({"type": "attachment", "uuid": u(n), "parentUuid": u(parent), "isSidechain": false, "attachment": {"type": "date"}})
    }

    /// A session with every kind of side branch:
    ///
    /// - turn 1 (prompt 1): a parallel pair of tool calls (results 4 ← 3 off the chain, 6 ← 5)
    ///   and a streamed pair (11 ← 10 on the chain, 12 → 13 off it, same message);
    /// - turn 2 (prompt 20), rewound: its rows 20-23 are a dead branch;
    /// - an abandoned API retry (31, dead) beside its retry (32);
    /// - turn 3 (prompt 30), the live one, parented where prompt 20 was.
    pub fn branched() -> Vec<Value> {
        vec![
            json!({"type": "permission-mode", "permissionMode": "default"}),
            prompt(1, None, "first prompt"),
            attachment(2, 1),
            tool_use(3, 2, "m1", "t1"),
            tool_use(5, 3, "m1", "t2"),
            tool_result(4, 3, "t1"),
            tool_result(6, 5, "t2"),
            text(7, 6, "m2", "two calls done"),
            tool_use(10, 7, "m3", "t3"),
            tool_use(12, 10, "m3", "t4"),
            tool_result(11, 10, "t3"),
            tool_result(13, 12, "t4"),
            text(14, 11, "m4", "turn one done"),
            system(15, 14, "turn_duration"),
            prompt(20, Some(15), "second prompt, rewound"),
            text(21, 20, "m5", "dead answer"),
            tool_use(22, 21, "m5", "t5"),
            tool_result(23, 22, "t5"),
            prompt(30, Some(15), "third prompt, live"),
            {
                let mut e = text(31, 30, "m6", "API Error: overloaded");
                e["isApiErrorMessage"] = json!(true);
                e
            },
            text(32, 30, "m7", "live answer"),
            system(33, 32, "turn_duration"),
        ]
    }

    pub fn jsonl(rows: &[Value]) -> String {
        rows.iter().map(|r| format!("{r}\n")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::sample::*;
    use super::*;
    use std::io::Write;

    fn index(rows: &[serde_json::Value]) -> (tempfile::TempDir, PathBuf, Index) {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        std::fs::write(&p, jsonl(rows)).unwrap();
        let mut ix = Index::default();
        ix.update(&p).unwrap();
        ix.refresh();
        (dir, p, ix)
    }

    fn live(ix: &mut Index) -> Vec<u32> {
        let mut out = Vec::new();
        for n in 0..100 {
            let id = id_of(&u(n));
            if ix.node(id).is_some() && ix.shows(&u(n)) {
                out.push(n);
            }
        }
        out
    }

    #[test]
    fn ids_are_uuids_or_hashes() {
        assert_eq!(
            id_of("00000000-0000-4000-8000-000000000001"),
            0x0000_0000_0000_4000_8000_0000_0000_0001
        );
        assert_ne!(id_of("not-a-uuid"), id_of("not-a-uuid-2"));
        assert_eq!(id_of("x"), id_of("x"));
    }

    #[test]
    fn dead_branches_go_and_side_branches_of_live_messages_stay() {
        let (_d, _p, mut ix) = index(&branched());
        assert_eq!(
            live(&mut ix),
            [1, 2, 3, 4, 5, 6, 7, 10, 11, 12, 13, 14, 15, 30, 32, 33]
        );
        let prompts: Vec<Id> = ix.prompts().iter().map(|(id, _)| *id).collect();
        assert_eq!(prompts, [id_of(&u(1)), id_of(&u(30))]);
    }

    #[test]
    fn the_leaf_skips_trailing_tool_results_and_attachments() {
        // Mid-turn: the second call's result is written after the first's, before the reply.
        let mut rows = branched()[..7].to_vec();
        rows.swap(5, 6);
        rows.push(attachment(8, 4));
        let (_d, _p, mut ix) = index(&rows);
        assert_eq!(ix.leaf(), Some(id_of(&u(5))));
        assert_eq!(live(&mut ix), [1, 2, 3, 4, 5, 6, 8]);
    }

    #[test]
    fn a_rewind_shows_up_as_a_fork_at_the_new_branch() {
        let rows = branched();
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        // Up to the dead turn: everything is live.
        std::fs::write(&p, jsonl(&rows[..18])).unwrap();
        let mut ix = Index::default();
        ix.update(&p).unwrap();
        ix.refresh();
        assert!(ix.shows(&u(21)));
        let seen = ix.indexed_to();
        assert!(!ix.rewound_after(seen));
        // The rewind's new branch is appended; only the new bytes are read.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(jsonl(&rows[18..]).as_bytes()).unwrap();
        ix.update(&p).unwrap();
        ix.refresh();
        assert!(!ix.shows(&u(20)) && !ix.shows(&u(21)) && !ix.shows(&u(23)));
        assert!(ix.shows(&u(30)));
        assert!(
            ix.rewound_after(seen),
            "a reader at the old end must start over"
        );
        assert!(
            !ix.rewound_after(ix.indexed_to()),
            "a reader past it has the new branch"
        );
    }

    #[test]
    fn a_linear_append_extends_the_chain_without_a_rebuild() {
        let rows = branched();
        let (_d, p, mut ix) = index(&rows);
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(jsonl(&[prompt(40, Some(33), "fourth"), text(41, 40, "m8", "ok")]).as_bytes())
            .unwrap();
        ix.update(&p).unwrap();
        assert!(ix.extend(), "the new leaf runs into the old one");
        ix.fresh.clear();
        assert!(ix.on_chain(id_of(&u(41))) && ix.on_chain(id_of(&u(15))));
        assert_eq!(ix.prompts().len(), 3);
        assert!(!ix.shows(&u(20)));
    }

    #[test]
    fn a_shrunk_or_replaced_file_is_indexed_again() {
        let rows = branched();
        let (_d, p, mut ix) = index(&rows);
        std::fs::write(&p, jsonl(&rows[..3])).unwrap();
        ix.update(&p).unwrap();
        ix.refresh();
        assert_eq!(live(&mut ix), [1, 2]);
    }

    #[test]
    fn a_partial_last_line_waits() {
        let rows = branched();
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        let mut text = jsonl(&rows[..3]);
        text.push_str(&rows[3].to_string()[..20]);
        std::fs::write(&p, &text).unwrap();
        let mut ix = Index::default();
        ix.update(&p).unwrap();
        assert_eq!(ix.indexed_to() as usize, jsonl(&rows[..3]).len());
    }

    #[test]
    fn a_parent_loop_does_not_hang() {
        let mut a = prompt(1, Some(2), "a");
        a["parentUuid"] = serde_json::json!(u(2));
        let b = text(2, 1, "m", "b");
        let (_d, _p, mut ix) = index(&[a, b]);
        assert_eq!(live(&mut ix), [1, 2]);
        assert!(ix.shows(&u(3)), "unknown rows count as live");
    }

    #[test]
    fn rows_of_another_tree_are_not_taken_for_a_dead_branch() {
        // Older files can hold rows with no parent at all; only branches off the live chain are
        // dead.
        let rows = vec![
            prompt(1, None, "a root of its own"),
            text(2, 1, "m1", "its answer"),
            prompt(3, None, "the live root"),
            text(4, 3, "m2", "live answer"),
        ];
        let (_d, _p, mut ix) = index(&rows);
        assert_eq!(live(&mut ix), [1, 2, 3, 4]);
        assert_eq!(ix.prompts().len(), 1, "rewind points are the chain's only");
    }

    #[test]
    fn compaction_is_followed_through_its_logical_parent() {
        let rows = vec![
            prompt(1, None, "before compaction"),
            text(2, 1, "m1", "answer"),
            serde_json::json!({"type": "system", "subtype": "compact_boundary", "uuid": u(3), "parentUuid": null, "logicalParentUuid": u(2)}),
            prompt(4, Some(3), "after compaction"),
        ];
        let (_d, _p, mut ix) = index(&rows);
        assert_eq!(live(&mut ix), [1, 2, 3, 4]);
        assert_eq!(ix.prompts().len(), 2);
        let compacted: Vec<bool> = ix.prompts_compacted().iter().map(|p| p.2).collect();
        assert_eq!(
            compacted,
            [true, false],
            "the first prompt is from before the compaction"
        );
    }

    #[test]
    fn prompts_are_what_the_user_typed() {
        let mut no_origin = prompt(2, Some(1), "typed long ago");
        no_origin.as_object_mut().unwrap().remove("origin");
        let mut command = prompt(3, Some(2), "<command-name>/usage</command-name>");
        command.as_object_mut().unwrap().remove("origin");
        let mut bash = prompt(8, Some(7), "<bash-input>ls</bash-input>");
        bash.as_object_mut().unwrap().remove("origin");
        let mut notification = prompt(4, Some(3), "<task-notification>done</task-notification>");
        notification["origin"] = serde_json::json!({"kind": "task-notification"});
        let mut meta = prompt(5, Some(4), "<local-command-caveat>");
        meta["isMeta"] = serde_json::json!(true);
        let mut summary = prompt(6, Some(5), "This session is being continued");
        summary["isCompactSummary"] = serde_json::json!(true);
        let blocks = {
            let mut p = prompt(7, Some(6), "");
            p["message"]["content"] = serde_json::json!([
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                {"type": "text", "text": "what is this"},
            ]);
            p
        };
        let rows = vec![
            prompt(1, None, "first"),
            no_origin,
            command,
            notification,
            meta,
            summary,
            blocks,
            bash,
        ];
        let (_d, _p, ix) = index(&rows);
        let prompts: Vec<Id> = ix.prompts().iter().map(|(id, _)| *id).collect();
        assert_eq!(prompts, [id_of(&u(1)), id_of(&u(2)), id_of(&u(7))]);
    }

    #[test]
    fn history_rows_are_found() {
        let mut rows = branched();
        rows.insert(
            1,
            serde_json::json!({"type": "file-history-snapshot", "messageId": u(1), "snapshot": {"messageId": u(1), "trackedFileBackups": {}}}),
        );
        let (_d, p, ix) = index(&rows);
        assert_eq!(ix.history().len(), 1);
        let line = line_at(&p, ix.history()[0]).unwrap();
        assert!(String::from_utf8_lossy(&line).contains("trackedFileBackups"));
    }

    #[test]
    fn the_cache_hands_out_one_index_per_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        std::fs::write(&p, jsonl(&branched())).unwrap();
        let a = open(&p).unwrap();
        assert!(!a.get().shows(&u(21)));
        let b = open(&p).unwrap();
        assert!(Arc::ptr_eq(&a.ix, &b.ix));
    }
}
