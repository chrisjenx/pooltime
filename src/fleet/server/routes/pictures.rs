//! The pictures of a question on an assistant's list: copied when it is asked, and shown from that copy.
//! A question never changes once it is asked, and neither does what was shown with it.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;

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
/// How long a question's pictures are waited for when it is asked.
const WAIT: Duration = Duration::from_secs(20);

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
    /// No picture, by its name: it is not copied.
    NotPicture,
    /// Of a session of whose profile nothing may be kept. It is not even read.
    NotKept,
    TooLarge,
    /// Its machine didn't answer, so nobody knows whether it is there.
    Unreached,
    /// Why nobody will see it.
    Missing(String),
}

/// Read `p` where its session runs, by the same rules as for its owner.
async fn fetch(state: &Shared, p: &Picture) -> Got {
    let its = p.session.as_deref().unwrap_or_default();
    let snap = state.snapshot();
    let Some(s) = session(&snap, its) else {
        return Got::Missing(format!("there is no session {its}"));
    };
    if let Some(profile) = s.info.profile.clone() {
        let kept = with(state, move |l| Ok(!l.refuses(&profile))).await;
        if !matches!(kept, Ok(true)) {
            return Got::NotKept;
        }
    }
    if !is_picture(&p.path) {
        return Got::NotPicture;
    }
    if snap.offline_sessions.iter().any(|o| o.info.is(its)) {
        return Got::Unreached;
    }
    let span = (Some(0), Some(LARGEST));
    let its = Some(s.info.session_id.clone());
    let got = read_file(state, &s.machine, &p.path, its, span, Instant::now()).await;
    let (result, _) = match got {
        Ok(got) => got,
        Err(e) if e.status() == StatusCode::NOT_FOUND => {
            return Got::Missing(e.message().to_owned())
        }
        Err(_) => return Got::Unreached,
    };
    if !meant(&result, &p.path) {
        return Got::Missing("there is no file there".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(result.data.unwrap_or_default());
    match bytes {
        Ok(b) if b.is_empty() => Got::Missing("it is empty".into()),
        // An older machine sends it whole, and no size.
        Ok(b) if result.size.unwrap_or(b.len() as u64) > LARGEST => Got::TooLarge,
        Ok(b) => Got::Copy(b),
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
        let one = async |p: &Picture| {
            let got = tokio::time::timeout(WAIT, fetch(&state, p)).await;
            got.unwrap_or(Got::Unreached)
        };
        let got = futures_util::future::join_all(pictures.iter().map(one)).await;
        let (mut kept, mut room) = (Vec::new(), TOGETHER);
        let [mut missing, mut large, mut no_room, mut others, mut private, mut unreached] =
            [const { String::new() }; 6];
        for (at, (p, got)) in pictures.iter().zip(got).enumerate() {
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
                "The fleet server has no room for more copies".into(),
            ),
            (
                others,
                "Only pictures are copied (png, jpg, gif, webp, svg), none of these".into(),
            ),
            (
                private,
                "Not copied, as nothing of their session's profile may be kept".into(),
            ),
            (
                unreached,
                "Their machine didn't answer, so there is no copy of these yet".into(),
            ),
        ] {
            if !these.is_empty() {
                let _ = write!(said, "\n\n{why}, {stay}:{these}");
            }
        }
        said
    });
    work.await.unwrap_or_default()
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
