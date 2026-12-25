//! What there is to look at for a decision: the row that names each thing as a link, and `v`,
//! which opens them all from whatever machine the session is on. Files come the way the links in a
//! session do ([`super::super::links`]). Before anything opens each file is asked for on its
//! machine, so that what is gone says so here and not in the browser.

use std::collections::HashMap;
use std::time::Instant;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use unicode_width::UnicodeWidthStr;

use super::asks::cut_cols;
use super::block::Frame;
use super::brief::{Brief, Rec};
use super::rich::{CardLines, CardLink};
use super::{clock, AItem, App};
use crate::fleet::looks::{self, Look};
use crate::fleet::proto::server_capability;
use crate::fleet::view::app::Action;
use crate::fleet::view::client::Client;
use crate::fleet::view::links::{self, Links, Target};
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{safe_url, AMBER, GREY, LAVENDER};

/// The longest name of one on the page, and the most lines the row takes there and on the card.
const LABEL: usize = 48;
const LINES: usize = 2;
const CARD_LINES: usize = 5;

/// What came of opening what a decision shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Looked {
    /// They are being fetched.
    pub going: bool,
    /// When they opened (Unix ms); none when nothing did.
    pub at: Option<u64>,
    /// Those that did not open, by target, and why.
    pub failed: HashMap<String, String>,
}

/// One thing to open.
#[derive(Clone, Debug, PartialEq)]
pub struct LookAt {
    pub label: String,
    pub target: String,
    /// Where the browser finds it.
    pub url: String,
    /// The path to ask its machine for first; none for a web link.
    pub path: Option<String>,
}

/// What `v` opens: for item `id`, from `session` on `machine`.
#[derive(Clone, Debug, PartialEq)]
pub struct LookOpen {
    pub id: i64,
    pub machine: String,
    pub session: String,
    /// The session is on the view's own machine.
    pub local: bool,
    pub all: Vec<LookAt>,
}

fn is_web(target: &str) -> bool {
    target.starts_with("https://") || target.starts_with("http://")
}

/// Why `l` does not open, as the row says it in brackets.
fn wont(l: &Look) -> Option<&'static str> {
    Some(match l.wont.as_deref()? {
        "gone" => "gone",
        "folder" => "a folder",
        "big" => "too big",
        "refused" => "not allowed",
        looks::NO_ADDRESS => "no address",
        _ => "won't open",
    })
}

/// Why a file could not be fetched, in a few words, from what its machine or the server said.
fn why_not(e: &str, machine: &str) -> String {
    let has = |s: &str| e.contains(s);
    if has("is offline") || has("did not answer") || has("reconnecting") {
        format!("{machine} is offline")
    } else if has("reach the fleet server") {
        "the fleet server can't be reached".into()
    } else if has("no file") {
        "the file is gone".into()
    } else if has("the limit is") {
        "it is too big".into()
    } else if has("is not a file") {
        "it is a folder".into()
    } else if has("is not under") || has("not referenced") || has("referenced by this session") {
        format!("{machine} doesn't share that folder")
    } else {
        cut_cols(e, 80)
    }
}

impl App {
    /// The things to look at of `i` with where each opens; none for one that can't be opened from
    /// here now.
    pub(super) fn look_urls(&self, i: &AItem) -> Vec<Option<String>> {
        let session = self.assistant_session_of(i);
        let target = session
            .filter(|s| s.offline_since.is_none())
            .and_then(|s| self.link_target(s));
        let here = session.is_some_and(|s| self.local_machine() == Some(s.machine.as_str()));
        let url = |l: &Look| {
            if l.wont.is_some() {
                None
            } else if looks::is_own_server(&l.target) {
                // A server the session runs: only on its own machine.
                (here && safe_url(&l.target)).then(|| l.target.clone())
            } else if is_web(&l.target) {
                safe_url(&l.target).then(|| l.target.clone())
            } else {
                let t: &Target = target.as_ref()?;
                let url = t.url(l.target.as_bytes(), None)?;
                // On this machine the system opens it with a program: never one that runs it.
                (t.base.is_some() || links::shows_here(&url)).then_some(url)
            }
        };
        i.looks.iter().map(url).collect()
    }

    /// `v`: open all there is to look at.
    pub(super) fn look(&mut self, i: &AItem, now: Instant) -> Action {
        if i.looks.is_empty() {
            let b = self.assistant_brief_of(i, None, 0);
            if self.page_pr(i, &b).is_some() {
                return self.open_pr(i, now);
            }
            self.set_status("I found nothing here to open", true, now);
            return Action::None;
        }
        if self.assistant.looked.get(&i.id).is_some_and(|l| l.going) {
            return Action::None;
        }
        let urls = self.look_urls(i);
        let all: Vec<LookAt> = i
            .looks
            .iter()
            .zip(urls)
            .filter_map(|(l, url)| {
                Some(LookAt {
                    label: l.label.clone(),
                    target: l.target.clone(),
                    url: url?,
                    path: (!is_web(&l.target)).then(|| l.target.clone()),
                })
            })
            .collect();
        if all.is_empty() {
            let text = self.look_stuck(i).unwrap_or_else(|| "gone".into());
            self.set_status(format!("nothing to open: {text}"), true, now);
            return Action::None;
        }
        let session = self.assistant_session_of(i);
        let machine = session.map(|s| s.machine.clone()).unwrap_or_default();
        self.assistant.looked.insert(
            i.id,
            Looked {
                going: true,
                ..Looked::default()
            },
        );
        Action::AssistantLook(Box::new(LookOpen {
            id: i.id,
            local: self.local_machine() == Some(machine.as_str()),
            machine,
            session: i.session_id.clone(),
            all,
        }))
    }

    /// Why none of them can be opened now.
    fn look_stuck(&self, i: &AItem) -> Option<String> {
        if !Self::has_looks(i) {
            return i.looks.iter().find_map(wont).map(str::to_owned);
        }
        let Some(s) = self.assistant_session_of(i) else {
            return Some("its session is gone".into());
        };
        if s.offline_since.is_some() {
            return Some(format!("{} is offline", s.machine));
        }
        if self.link_target(s).is_some_and(|t| t.base.is_none()) {
            return Some("only opened from its folder".into());
        }
        if i.looks.iter().any(|l| l.target.starts_with("http://")) {
            return Some(format!("only opens on {}", s.machine));
        }
        Some("the view can't serve files".into())
    }

    /// What came of it: `failed` by target, all of `tried` else opened.
    pub fn assistant_looked(&mut self, id: i64, failed: HashMap<String, String>, opened: bool) {
        let at = opened.then(|| self.wall_ms());
        let going = false;
        (self.assistant.looked).insert(id, Looked { going, at, failed });
    }

    /// Whether `v` opens something of the decision that is open.
    pub(super) fn looks_here(&self) -> bool {
        let i = self.assistant.card_item();
        i.is_some_and(|i| self.look_urls(&i).iter().any(Option::is_some))
    }

    /// Whether `i` has something to look at that opens as far as is known.
    pub(super) fn has_looks(i: &AItem) -> bool {
        i.looks.iter().any(|l| l.wont.is_none())
    }

    /// Whether the server says that nothing it is told to look at was linked to, nor anything that may
    /// be it.
    pub(super) fn gave_no_link(&self, i: &AItem, b: &Brief) -> bool {
        let told = |c: &String| c == server_capability::ASSISTANT_LOOKS;
        let pull = || self.page_pr(i, b).is_some();
        let owes = |what: &str| !looks::maybe(&i.looks) && looks::owes(&i.looks, what, pull());
        b.look_first.as_deref().is_some_and(owes) && self.snap.server_capabilities.iter().any(told)
    }

    /// The row of what there is to look at: each by its name, a link, with where it came from.
    pub(super) fn look_row(&self, out: &mut CardLines, i: &AItem, b: &Brief, f: &Frame) {
        let grey = Style::new().fg(GREY);
        let none = self.gave_no_link(i, b);
        if i.looks.is_empty() && !none {
            return;
        }
        let looked = self.assistant.looked.get(&i.id);
        // What else was linked to doesn't stand for it.
        let what = b.look_first.as_deref();
        let other = none && !(i.looks.iter()).any(|l| what.is_some_and(|w| l.may_be(w)));
        let first = what.is_some() && !other && looked.and_then(|l| l.at).is_none();
        // Only its kind fits: it may be another thing.
        let maybe = i.looks.first().is_some_and(|l| l.maybe);
        let mut head = Some(match first {
            _ if maybe => "Maybe",
            true => "Look first",
            false => "Look at",
        });
        let text_w = f.edge.saturating_sub(f.text).max(8);
        if other || i.looks.is_empty() {
            let text = format!(
                "{}: I found no link",
                cut_cols(what.unwrap_or("it"), text_w.saturating_sub(18))
            );
            let l = pad("Look first", f.text - f.indent);
            let l = Span::styled(format!("{}{l}", " ".repeat(f.indent)), grey);
            out.push(Line::from(vec![l, Span::raw(text)]));
        }
        if i.looks.is_empty() {
            return;
        }
        let mut lead = || {
            let l = pad(head.take().unwrap_or_default(), f.text - f.indent);
            vec![Span::styled(format!("{}{l}", " ".repeat(f.indent)), grey)]
        };
        let urls = self.look_urls(i);
        let mut right = self.look_key(i, looked, &urls, text_w);
        if right.iter().map(Span::width).sum::<usize>() + 14 > text_w {
            // The footer has the key.
            right.clear();
        }
        let right_w: usize = right.iter().map(Span::width).sum();
        let most = if f.full { CARD_LINES } else { LINES };

        // Pieces that are never broken: a name with what is said of it.
        struct Name {
            label: String,
            url: Option<String>,
            after: String,
        }
        let dead = |n: usize| {
            let l = &i.looks[n];
            // Where none opened the line under them says so of all.
            let some = looked.filter(|k| k.at.is_some());
            let failed = some.is_some_and(|k| k.failed.contains_key(&l.target));
            wont(l)
                .map(|w| format!(" ({w})"))
                .or(failed.then(|| " (not opened)".to_owned()))
                .or(l.unchecked.then(|| " (not checked)".to_owned()))
                // The session never linked it.
                .or_else(|| {
                    let built = match l.from.as_str() {
                        looks::BUILT => "built, ",
                        looks::TRACKER_ISSUE | looks::TRACKER_OWNER => "",
                        _ => return None,
                    };
                    looks::workspace(&l.target).map(|w| format!(" ({built}{w})"))
                })
        };
        let origin = |l: &Look| {
            let how = if l.from == "made" { "made" } else { "from" };
            l.at.map(|at| format!("  {how} {}", clock(at)))
        };
        let names: Vec<Name> = (i.looks.iter().zip(urls).enumerate())
            .map(|(n, (l, url))| {
                // Said once, after the last of those from the same message.
                let from = origin(l).filter(|_| i.looks.get(n + 1).and_then(origin) != origin(l));
                let room = match n {
                    0 if right_w > 0 => text_w.saturating_sub(right_w + 2),
                    _ => text_w,
                };
                let mut after = dead(n).unwrap_or_default();
                let from = from.unwrap_or_default();
                if room >= after.width() + from.width() + 8 {
                    after += &from;
                }
                let after = cut_cols(&after, room.saturating_sub(8));
                // The last of a line has how many more there are behind it.
                let most = room.saturating_sub(after.width() + 10).max(8.min(room));
                let most = if f.full { most } else { most.min(LABEL) };
                let label = cut_cols(&l.label, most.min(room.saturating_sub(after.width())));
                Name { label, url, after }
            })
            .collect();
        // Those that are not what it is told to look at stand apart.
        let meant = |n: usize| what.is_none_or(|w| i.looks[n].may_be(w));
        let apart = |n: usize| match n.checked_sub(1).is_some_and(meant) && !meant(n) {
            true => " · also ",
            false => " · ",
        };
        let gap_of = |used: usize, n: usize| if used > 0 { apart(n).width() } else { 0 };
        let width = |n: &Name| n.label.width() + n.after.width();
        let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
        let mut used = 0;
        for (n, name) in names.iter().enumerate() {
            let left = if lines.len() == 1 && right_w > 0 {
                text_w.saturating_sub(right_w + 2)
            } else {
                text_w
            };
            let gap = gap_of(used, n);
            // The last line keeps room for how many more there are.
            let more = if lines.len() == most && n + 1 < names.len() {
                10
            } else {
                0
            };
            if used > 0 && used + gap + width(name) + more > left {
                if lines.len() == most {
                    break;
                }
                lines.push(Vec::new());
                used = 0;
            }
            used += gap_of(used, n) + width(name);
            lines.last_mut().expect("one line").push(n);
        }
        let shown: usize = lines.iter().map(Vec::len).sum();
        let last = lines.len() - 1;
        for (row, line) in lines.iter().enumerate() {
            let mut spans = lead();
            let mut col = f.text;
            let mut put = |spans: &mut Vec<Span<'static>>, s: Span<'static>| {
                col += s.width();
                spans.push(s);
                col
            };
            for (k, n) in line.iter().enumerate() {
                if k > 0 {
                    put(&mut spans, Span::styled(apart(*n), grey));
                } else if apart(*n).contains("also") && width(&names[*n]) + 5 <= text_w {
                    put(&mut spans, Span::styled("also ", grey));
                }
                let name = &names[*n];
                let seen = looked.is_some_and(|l| l.at.is_some());
                let style = if name.url.is_none() || seen {
                    grey
                } else {
                    Style::new()
                };
                match &name.url {
                    Some(url) => {
                        let s = style.add_modifier(Modifier::UNDERLINED);
                        let end = put(&mut spans, Span::styled(name.label.clone(), s));
                        out.links.push(CardLink {
                            line: out.lines.len(),
                            col: end - Span::raw(name.label.as_str()).width(),
                            text: name.label.clone(),
                            url: url.clone(),
                            fg: style.fg,
                            bold: false,
                        });
                    }
                    None => {
                        put(&mut spans, Span::styled(name.label.clone(), style));
                    }
                }
                if !name.after.is_empty() {
                    put(&mut spans, Span::styled(name.after.clone(), grey));
                }
            }
            if row == last && shown < names.len() {
                let more = format!(" · +{} more", names.len() - shown);
                let used: usize = spans.iter().map(Span::width).sum();
                if used + more.width() <= f.edge {
                    put(&mut spans, Span::styled(more, grey));
                }
            }
            out.push(Line::from(spans));
            if row == 0 && right_w > 0 {
                out.right_align(right.clone(), f.edge);
            }
        }
        // Each that did not open says why.
        let failed = looked.into_iter().flat_map(|k| {
            let of = |l: &&Look| k.failed.contains_key(&l.target);
            (i.looks.iter().filter(of)).map(|l| (l.label.as_str(), k.failed[&l.target].as_str()))
        });
        let mut why: Vec<(String, Vec<&str>)> = Vec::new();
        for (label, reason) in failed {
            match why.iter_mut().find(|(r, _)| r == reason) {
                Some((_, l)) => l.push(label),
                None => why.push((reason.to_owned(), vec![label])),
            }
        }
        for (reason, labels) in why.iter().take(if f.full { 4 } else { 1 }) {
            let what = match labels.as_slice() {
                [one] => format!("\"{}\"", cut_cols(one, text_w / 2)),
                many => format!("{} of them", many.len()),
            };
            let text = cut_cols(&format!("couldn't open {what}: {reason}"), text_w);
            let mut l = lead();
            l.push(Span::styled(text, Style::new().fg(AMBER)));
            out.push(Line::from(l));
        }
    }

    /// What stands at the right of the row: its key, or what became of it.
    fn look_key(
        &self,
        i: &AItem,
        looked: Option<&Looked>,
        urls: &[Option<String>],
        room: usize,
    ) -> Vec<Span<'static>> {
        let grey = Style::new().fg(GREY);
        let key = |before: String, after: &str| {
            vec![
                Span::styled(before, grey),
                Span::styled("v", Style::new().fg(LAVENDER)),
                Span::styled(format!(" {after}"), grey),
            ]
        };
        let n = urls.iter().flatten().count();
        if n == 0 {
            let stuck = self.look_stuck(i).filter(|_| Self::has_looks(i));
            return stuck.map_or(Vec::new(), |t| vec![Span::styled(t, grey)]);
        }
        let files = |(l, u): (&Look, &Option<String>)| l.wont.is_none() && u.is_none();
        if looked.is_none() && i.looks.iter().zip(urls).any(files) {
            let stuck = self.look_stuck(i).unwrap_or_default();
            return key(format!("{stuck} · "), "the rest");
        }
        match looked {
            Some(l) if l.going => vec![Span::styled("opening…", grey)],
            Some(Looked {
                at: Some(at),
                failed,
                ..
            }) => {
                let some = match failed.len() {
                    0 => format!("opened {} · ", clock(*at)),
                    f => format!("{} of {} opened · ", n.saturating_sub(f), n),
                };
                key(some, "again")
            }
            Some(_) => key("not opened · ".into(), "again"),
            None if room < 80 => key(String::new(), "look"),
            None => key(
                String::new(),
                &match n {
                    1 => "look at it".to_owned(),
                    2 => "look at both".to_owned(),
                    n => format!("look at all {n}"),
                },
            ),
        }
    }

    /// The line that gives no suggestion while there is something to look at.
    pub(super) fn look_lean(&self, i: &AItem, b: &mut Brief) {
        let none = matches!(b.rec, Rec::NoLean(_));
        if !none || b.look_first.is_none() || (i.looks.is_empty() && !self.gave_no_link(i, b)) {
            return;
        }
        let seen = (self.assistant.looked.get(&i.id)).is_some_and(|l| l.at.is_some());
        let there = Self::has_looks(i) && !self.gave_no_link(i, b);
        let text = match (there, seen) {
            (true, false) => "No suggestion: not until you've seen it.",
            (true, true) => "No suggestion: it is yours to judge.",
            (false, _) => "No suggestion: I found nothing to look at.",
        };
        b.rec = Rec::NoLean(text.into());
    }
}

/// Ask for each file of `o` on its machine, then open what came: one thing as it is, several as
/// one page with each under its name. By target what did not open and why, and whether anything did.
pub async fn open(
    client: &Client,
    links: Option<Links>,
    o: &LookOpen,
    browser: impl Fn(&str) -> bool,
) -> (HashMap<String, String>, bool) {
    let mut failed = HashMap::new();
    let ask = |l: LookAt| async move {
        let why = match &l.path {
            None => None,
            Some(p) if o.local => local_wont(p),
            Some(p) => (client
                .file_part(&o.machine, p, Some(&o.session), Some((0, 1)))
                .await)
                .err()
                .map(|e| why_not(&format!("{e:#}"), &o.machine)),
        };
        (l, why)
    };
    let asked = futures_util::future::join_all(o.all.iter().cloned().map(ask)).await;
    let mut there = Vec::new();
    for (l, why) in asked {
        match why {
            None => there.push(l),
            Some(w) => {
                failed.insert(l.target, w);
            }
        }
    }
    let page = || {
        let links = links.as_ref()?;
        links.page(&o.machine, &o.session, |base| page(&there, base))
    };
    let opened = match there.as_slice() {
        [] => return (failed, false),
        [one] => vec![(browser(&one.url), one)],
        many => match page() {
            Some(url) => {
                let ok = browser(&url);
                many.iter().map(|l| (ok, l)).collect()
            }
            None => many.iter().map(|l| (browser(&l.url), l)).collect(),
        },
    };
    let any = opened.iter().any(|(ok, _)| *ok);
    for (_, l) in opened.iter().filter(|(ok, _)| !ok) {
        failed.insert(l.target.clone(), "no browser here".into());
    }
    (failed, any)
}

/// Why a file on this machine does not open.
fn local_wont(path: &str) -> Option<String> {
    let home = crate::config::home_dir();
    let p = crate::fleet::agent::files::expand_tilde(path, home.as_deref());
    if p.is_dir() {
        return Some("it is a folder".into());
    }
    (!p.is_file()).then(|| "the file is gone".into())
}

/// The page that shows `all`, each under its name; files from under `base`.
fn page(all: &[LookAt], base: &str) -> String {
    let esc = links::html_escape;
    let target = Target {
        base: Some(base.to_owned()),
        cwd: String::new(),
    };
    let mut out = String::from(
        "<!doctype html><meta charset=\"utf-8\"><title>To look at</title><style>\
         body{font:16px system-ui;margin:2rem auto;max-width:1200px;padding:0 1rem;\
         color-scheme:light dark}h2{font-size:1rem;margin:2.5rem 0 .5rem}\
         img{max-width:100%;border:1px solid #8884}\
         iframe{width:100%;height:80vh;border:1px solid #8884;background:#fff}</style>",
    );
    for l in all {
        let at = match &l.path {
            Some(p) => target.url(p.as_bytes(), None),
            None => Some(l.url.clone()),
        };
        let Some(at) = at else { continue };
        let (at, name) = (esc(&at), esc(&l.label));
        out.push_str(&format!("<h2><a href=\"{at}\">{name}</a></h2>"));
        let Some(p) = &l.path else {
            out.push_str(&format!("<p>{at}</p>"));
            continue;
        };
        let low = p.to_ascii_lowercase();
        let picture = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg"];
        out.push_str(&if picture.iter().any(|e| low.ends_with(e)) {
            format!("<a href=\"{at}\"><img src=\"{at}\" alt=\"{name}\"></a>")
        } else {
            format!("<iframe src=\"{at}\" title=\"{name}\"></iframe>")
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// A file on this machine is looked for before a browser is opened on it.
    #[test]
    fn a_file_that_is_not_here_says_so() {
        let d = tempfile::tempdir().unwrap();
        let at = |n: &str| d.path().join(n).to_string_lossy().into_owned();
        std::fs::write(at("a.png"), "x").unwrap();
        let one = |n: &str| LookAt {
            label: n.into(),
            target: at(n),
            url: format!("file://{}", at(n)),
            path: Some(at(n)),
        };
        let o = LookOpen {
            id: 1,
            machine: "laptop".into(),
            session: "s1".into(),
            local: true,
            all: vec![one("gone.png"), one(""), one("a.png")],
        };
        let opened = std::sync::Mutex::new(Vec::new());
        let browser = |url: &str| {
            opened.lock().unwrap().push(url.to_owned());
            true
        };
        // Its server is never asked.
        let client = Client::new(&crate::fleet::view::client::ViewConfig {
            server: "http://127.0.0.1:9".into(),
            token: "t".into(),
            name: "laptop".into(),
            cert: d.path().join("cert.pem"),
            trust: crate::fleet::tls::Trust::System,
        })
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (failed, any) = rt.block_on(open(&client, None, &o, browser));
        assert!(any);
        assert_eq!(*opened.lock().unwrap(), [format!("file://{}", at("a.png"))]);
        assert_eq!(failed[&at("gone.png")], "the file is gone");
        assert_eq!(failed[&at("")], "it is a folder");
        assert_eq!(failed.len(), 2);
    }

    /// No row is wider than its room, in columns, however narrow that is.
    #[test]
    fn wide_names_stay_in_a_narrow_room() {
        let wide = "買い物かごの画面をスマートフォンで見たところ";
        let look = |target: &str, more: Value| {
            let mut l = json!({"label": wide, "target": target});
            l.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            l
        };
        let three = json!([
            look("/w/a.png", json!({})),
            look("/w/b.html", json!({"wont": "gone", "at": 60_000})),
            look("/w/c.png", json!({"unchecked": true, "maybe": true})),
        ]);
        let steps = |also: Value, todo: Value| {
            json!({"topic": "Cart", "needs": "Is it done?", "job": true, "todo": todo,
                "recommend_action": "none", "also": also})
        };
        let first = |what: &str| {
            json!({"topic": "Cart", "needs": "Is it good?",
            "recommend_action": "none", "look_first": what})
        };
        let step = json!({"do": format!("{wide}{wide}"), "from": "issue #163",
            "link": "https://github.com/o/shop/issues/163"});
        let mut app = App::new(None);
        for (looks, brief) in [
            (three, first("the drawings")),
            (
                json!([]),
                first("the drawings of 買い物かごの画面をスマートフォンで見たところ"),
            ),
            (json!([look("/w/x.md", json!({}))]), first("the drawings")),
            (
                json!([]),
                steps(
                    json!([{"label": "#163", "why": ["unread"]}, {"label": wide, "why": ["cut"]}]),
                    json!([]),
                ),
            ),
            (json!([]), steps(json!([]), json!([step, step]))),
            (json!([]), {
                let also = json!([
                    {"label": "an earlier message", "at": 60_000},
                    {"label": wide, "link": "https://example.com", "why": ["comments", "stranger"]},
                ]);
                let mut b = steps(also, json!([step]));
                b["passages"] = json!([{"from": wide, "link": "https://example.com", "of": 9, "rest": 2,
                    "lines": [{"n": 1, "text": wide, "over": true},
                        {"n": 4, "text": wide, "step": 0, "deep": 12}]}]);
                b
            }),
        ] {
            let i: AItem = serde_json::from_value(json!({"id": 1, "session_id": "s",
                "kind": "held", "level": "safe", "care": "normal", "question": "Is it good?", "looks": looks, "brief": brief,
                "suggested_answers": ["Done, it is", "Later"]}))
            .unwrap();
            for opened in [false, true] {
                app.assistant.looked.clear();
                if opened {
                    let why = ("/w/a.png".to_owned(), wide.repeat(2));
                    app.assistant_looked(1, [why].into(), true);
                }
                let b = app.assistant_brief_of(&i, None, 0);
                for (edge, full) in (24..90).flat_map(|w| [(w, false), (w, true)]) {
                    let f = Frame {
                        lead: Span::raw(""),
                        indent: 2,
                        text: 13,
                        edge,
                        fit: super::super::block::Fit::ALL,
                        full,
                    };
                    let mut out = CardLines::default();
                    app.look_row(&mut out, &i, &b, &f);
                    let linker = super::super::rich::Linker::default();
                    let done = ["Done, it is".to_owned()];
                    app.todo_row(&mut out, &i, &b, &done, linker, &f);
                    assert!(!out.lines.is_empty());
                    for l in &out.lines {
                        assert!(l.width() <= edge, "{edge} {full}: {l}");
                    }
                }
            }
        }
    }
}
