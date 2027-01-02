//! The pictures of a question on an assistant's list: copied when it is asked, and shown from that copy.
//! A question never changes once it is asked, and neither does what was shown with it.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use futures_util::StreamExt;

use super::elsewhere::closeness;
use super::lists::{bad, owner, with};
use super::{read_file, ApiError, Shared};
use crate::fleet::list::work::number;
use crate::fleet::list::Picture;
use crate::fleet::looks::is_picture;
use crate::fleet::proto::{CommandResult, FleetSession, Snapshot};
use crate::fleet::server::lists::{ListStore, PICTURES_IN_ALL};

/// The largest picture that is copied: what a machine sends in one part.
const LARGEST: u64 = crate::fleet::agent::files::MAX_SPAN;
/// The most of all pictures of one question.
const TOGETHER: usize = 40 << 20;
/// How long one picture is waited for when its question is asked.
const WAIT: Duration = Duration::from_secs(20);
/// The same for all of them: less than a caller waits for the answer.
const IN_ALL: Duration = Duration::from_secs(40);
/// How many pictures are on their way at once: a question has 20, and each takes memory until it is kept.
const AT_ONCE: usize = 3;

fn session<'a>(snap: &'a Snapshot, id: &str) -> Option<&'a FleetSession> {
    let here = snap.sessions.iter().find(|s| s.info.is(id));
    here.or_else(|| snap.offline_sessions.iter().find(|s| s.info.is(id)))
}

/// Whether the file that `got` read is the one that was asked for, not one of its name that its machine found
/// elsewhere. A relative path is read from the session's folder, wherever that puts it.
fn meant(got: &CommandResult, path: &str) -> bool {
    let full = path.starts_with(['/', '~']);
    let at = got.path.as_deref().filter(|at| !at.is_empty());
    !full || at.is_none_or(|at| at == path)
}

/// What became of one picture.
enum Got {
    Copy(Vec<u8>),
    /// No picture, by its name or by what is in it: it is not copied.
    NotPicture,
    /// Of a session of whose profile nothing may be kept. What is known to be is not even read.
    NotKept,
    TooLarge,
    /// Its machine didn't answer, so nobody knows whether it is there.
    Unreached,
    /// The others took all the time there is: nobody asked for it, or not for long enough.
    Late,
    /// Why nobody will see it.
    Missing(String),
}

/// Whether the file `path` for `s` is one of a session of whose profile nothing may be kept: it lies in a
/// folder of one on the same machine more than in one of `s`'s own. Through any session of that machine it can
/// be read.
async fn of_others(state: &Shared, snap: &Snapshot, s: &FleetSession, path: &str) -> bool {
    // What climbs out of a folder says nothing about where it ends.
    let climbs = path.split('/').any(|part| part == "..");
    let own = closeness(s, path);
    let all = snap.sessions.iter().chain(&snap.offline_sessions);
    let there = all.filter(|o| o.machine == s.machine);
    let there = there.filter(|o| climbs || closeness(o, path) > own);
    let profiles: Vec<String> = there.filter_map(|o| o.info.profile.clone()).collect();
    !kept(state, profiles).await
}

/// Whether text of each of `profiles` may be kept.
async fn kept(state: &Shared, profiles: Vec<String>) -> bool {
    if profiles.is_empty() {
        return true;
    }
    let all = with(state, move |l| Ok(!profiles.iter().any(|p| l.refuses(p)))).await;
    matches!(all, Ok(true))
}

/// Whether `bytes` start as a picture of one of the kinds that are copied does.
fn is_one(bytes: &[u8]) -> bool {
    let webp = bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP");
    let starts = [&b"\x89PNG"[..], b"\xff\xd8\xff", b"GIF8"];
    if webp || starts.iter().any(|s| bytes.starts_with(s)) {
        return true;
    }
    is_svg(&String::from_utf8_lossy(bytes))
}

/// What follows the type of a document, which `text` starts with: its own declarations in brackets end where a
/// `>` follows the closing one.
fn after_type(text: &str) -> Option<&str> {
    let end = text.find('>')?;
    if !text[..end].contains('[') {
        return Some(&text[end + 1..]);
    }
    let mut closes = text.match_indices(']').map(|(at, _)| &text[at + 1..]);
    closes.find_map(|after| after.trim_start().strip_prefix('>'))
}

/// Whether the first element of `text` is an `svg`, with a prefix or without.
fn is_svg(text: &str) -> bool {
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        // What may stand before it: declarations, comments and the type of the document.
        let after = match () {
            () if rest.starts_with("<?") => rest.split_once("?>").map(|(_, after)| after),
            () if rest.starts_with("<!--") => rest.split_once("-->").map(|(_, after)| after),
            () if rest.starts_with("<!") => after_type(rest),
            () => break,
        };
        let Some(after) = after else {
            return false;
        };
        rest = after.trim_start();
    }
    let Some(tag) = rest.strip_prefix('<') else {
        return false;
    };
    let name = tag.split(|c: char| c.is_whitespace() || c == '>' || c == '/');
    let name = name.into_iter().next().unwrap_or_default();
    name.rsplit(':').next() == Some("svg")
}

/// Read `p` where its session runs, by the same rules as for its owner.
async fn fetch(state: &Shared, p: &Picture, end: Instant) -> Got {
    let its = p.session.as_deref().unwrap_or_default();
    let snap = state.snapshot();
    let Some(s) = session(&snap, its) else {
        return Got::Missing(format!("there is no session {its}"));
    };
    if !kept(state, s.info.profile.clone().into_iter().collect()).await {
        return Got::NotKept;
    }
    if !is_picture(&p.path) {
        return Got::NotPicture;
    }
    if of_others(state, &snap, s, &p.path).await {
        return Got::NotKept;
    }
    if snap.offline_sessions.iter().any(|o| o.info.is(its)) {
        return Got::Unreached;
    }
    let since = Instant::now();
    if since >= end {
        return Got::Late;
    }
    let span = (Some(0), Some(LARGEST));
    let its = Some(s.info.session_id.clone());
    let until = end.min(since + WAIT);
    let read = read_file(state, &s.machine, &p.path, its, span, since);
    let Ok(got) = tokio::time::timeout_at(until.into(), read).await else {
        return match until == end {
            true => Got::Late,
            false => Got::Unreached,
        };
    };
    let (result, from) = match got {
        Ok(got) => got,
        // Not when a machine that may have it was not heard from.
        Err(e) if e.status() == StatusCode::NOT_FOUND && !e.message().contains("may have it") => {
            return Got::Missing(e.message().to_owned())
        }
        Err(_) => return Got::Unreached,
    };
    // Found on another machine, in the folder of another session.
    let found = from.and_then(|(_, id)| session(&snap, &id)?.info.profile.clone());
    if !kept(state, found.into_iter().collect()).await {
        return Got::NotKept;
    }
    if !meant(&result, &p.path) {
        return Got::Missing("there is no file there".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(result.data.unwrap_or_default());
    match bytes {
        Ok(b) if b.is_empty() => Got::Missing("it is empty".into()),
        // An older machine sends it whole, and no size.
        Ok(b) if result.size.unwrap_or(b.len() as u64) > LARGEST => Got::TooLarge,
        Ok(b) if is_one(&b) => Got::Copy(b),
        Ok(_) => Got::NotPicture,
        Err(_) => Got::Missing("its machine sent a broken file".into()),
    }
}

/// Copy the `pictures` of question `n`, which was just asked on `list`; what its assistant is told of those
/// that are not there, or not copied. It goes on when nobody waits for the answer any more.
pub(super) async fn copy(state: &Shared, list: &str, n: u64, pictures: Vec<Picture>) -> String {
    if pictures.is_empty() {
        return String::new();
    }
    let (state, list) = (state.clone(), list.to_owned());
    let work = tokio::spawn(async move {
        // What needs no machine is told of each, however long the others took.
        let end = Instant::now() + IN_ALL;
        let one = async |p: &Picture| fetch(&state, p, end).await;
        // In their order, and only as many read ahead as are on their way.
        let mut got = futures_util::stream::iter(pictures.iter().map(one)).buffered(AT_ONCE);
        let (mut kept, mut room) = (Vec::new(), TOGETHER);
        let [mut missing, mut large, mut no_room, mut others, mut private, mut unreached, mut late] =
            [const { String::new() }; 7];
        let mut failed = false;
        let mut each = pictures.iter().enumerate();
        while let Some(got) = got.next().await {
            let Some((at, p)) = each.next() else { break };
            match got {
                Got::Copy(b) if b.len() <= room => {
                    room -= b.len();
                    kept.push((at + 1, b));
                }
                Got::Copy(_) | Got::TooLarge => {
                    let _ = write!(large, "\n- {}", p.path);
                }
                Got::NotPicture => {
                    let _ = write!(others, "\n- {}", p.path);
                }
                Got::NotKept => {
                    let _ = write!(private, "\n- {}", p.path);
                }
                Got::Unreached => {
                    let _ = write!(unreached, "\n- {}", p.path);
                }
                Got::Late => {
                    let _ = write!(late, "\n- {}", p.path);
                }
                Got::Missing(why) => {
                    let _ = write!(missing, "\n- {}: {why}", p.path);
                }
            }
        }
        if !kept.is_empty() {
            let its: Vec<usize> = kept.iter().map(|(at, _)| *at).collect();
            let keep = move |l: &ListStore| l.keep_pictures(&list, n, &kept, PICTURES_IN_ALL);
            let done = with(&state, keep).await;
            if let Err(e) = &done {
                tracing::warn!(
                    why = e.message(),
                    "the pictures of a question were not copied"
                );
            }
            failed = done.is_err();
            if !matches!(done, Ok(true)) {
                for at in its {
                    let _ = write!(no_room, "\n- {}", pictures[at - 1].path);
                }
            }
        }
        let mut said = String::new();
        if !missing.is_empty() {
            let _ = write!(
                said,
                "\n\nYOUR USER CAN'T SEE THESE, and a question can't be changed: make them, take Q{n} back \
                 (list_settle) and ask it again.{missing}"
            );
        }
        let stay = "so your user sees these only as long as their files stay where they are";
        let (one, all) = (LARGEST >> 20, TOGETHER >> 20);
        for (these, why) in [
            (
                large,
                format!("Too large to be copied ({one} MB each, {all} MB together)"),
            ),
            (
                no_room,
                match failed {
                    true => "The fleet server couldn't keep copies".into(),
                    false => "The fleet server has no room for more copies".into(),
                },
            ),
            (
                others,
                "Only pictures are copied (png, jpg, gif, webp, svg), none of these".into(),
            ),
            (
                private,
                "Not copied, as nothing of a profile may be kept whose session they are of or lie with".into(),
            ),
            (
                unreached,
                "Their machine didn't answer, so there is no copy of these".into(),
            ),
            (
                late,
                "There was no time left to copy these, and nobody knows whether they are there"
                    .into(),
            ),
        ] {
            if !these.is_empty() {
                let _ = write!(said, "\n\n{why}, {stay}:{these}");
            }
        }
        said
    });
    let lost =
        |_| "\n\nThe pictures may not have been copied, so keep their files where they are.".into();
    work.await.unwrap_or_else(lost)
}

/// `GET /fleet/v1/lists/{id}/questions/{question}/pictures/{picture}`: a picture of a question, by its
/// place among them (from 1). From the copy; one that has none, from the machine of its session.
pub(super) async fn show(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, question, picture)): Path<(String, String, String)>,
) -> Result<Response, ApiError> {
    owner(&state, &headers)?;
    let since = Instant::now();
    let n = number('Q', &question).map_err(bad)?;
    let at: usize = picture
        .parse()
        .map_err(|_| bad("that is no picture's number"))?;
    let (copy, p) = with(&state, move |l| {
        let (_, list) = l.read(&id)?;
        let q = list.questions.get(&n);
        let p = q.and_then(|q| q.pictures.get(at.checked_sub(1)?)).cloned();
        let p = p.map(|p| Picture {
            session: p.session.or(list.about.assistant),
            ..p
        });
        Ok((l.picture(&id, n, at)?, p))
    })
    .await?;
    let gone = |why: &str| ApiError::new(StatusCode::NOT_FOUND, why);
    let p = p.ok_or_else(|| gone("there is no such picture"))?;
    let bytes = match copy {
        Some(b) => b,
        None => {
            let its = p.session.unwrap_or_default();
            let snap = state.snapshot();
            let s = session(&snap, &its).ok_or_else(|| gone("the session that had it is gone"))?;
            let its = Some(s.info.session_id.clone());
            let got = read_file(&state, &s.machine, &p.path, its, (None, None), since).await?;
            if !meant(&got.0, &p.path) {
                return Err(gone("there is no file there"));
            }
            let got =
                base64::engine::general_purpose::STANDARD.decode(got.0.data.unwrap_or_default());
            got.map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "the agent sent a broken file"))?
        }
    };
    Ok(([("content-type", "application/octet-stream")], bytes).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_known_by_how_it_starts() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;
        let pictures = [
            "\u{feff}<?xml version=\"1.0\"?>\n<!-- drawn -->\n<!DOCTYPE svg [ <!ENTITY a \"b\"> ]>\n<svg/>",
            r#"<ns0:svg xmlns:ns0="http://www.w3.org/2000/svg"/>"#,
            svg,
            // Space may stand before the end of the document type, and a bracket inside it.
            "<!DOCTYPE svg [ <!ENTITY a \"]\"> ]\n>\n<svg/>",
            "GIF89a",
            "RIFF\0\0\0\0WEBPVP8 ",
        ];
        for p in pictures {
            assert!(is_one(p.as_bytes()), "{p}");
        }
        assert!(is_one(b"\x89PNG\r\n\x1a\n") && is_one(b"\xff\xd8\xff\xe0"));
        let others = [
            "",
            "what I know",
            "<!doctype html><html><body><svg/></body></html>",
            "<notes>about <svg></notes>",
            "<!-- <svg> -->",
            "RIFF\0\0\0\0WAVEfmt ",
        ];
        for o in others {
            assert!(!is_one(o.as_bytes()), "{o}");
        }
    }
}
