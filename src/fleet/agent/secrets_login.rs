//! The fleet server's Bitwarden login on this machine (`docs/secrets.md`, "On fleet machines"):
//! each minute the agent asks the server for it (`GET /fleet/v1/secrets/login`, its machine
//! token) and [`crate::secrets::fleet_login::apply`] saves it in `~/.pooltime/secrets/creds`, or
//! takes out the copy it saved once the server has none (or refuses the token). `pooltime
//! secrets share` sends a machine's own login to the server ([`share`]). Values are never
//! logged, reported or put in an error.

use std::path::Path;
use std::time::Duration;

use crate::fleet::proto::{
    SecretsLogin, SecretsLoginAnswer, SecretsLoginShareAnswer, SecretsLoginStatus,
};
use crate::fleet::retry;
use crate::secrets::fleet_login::{self, Applied};
use crate::secrets::store::creds_path;
use crate::secrets::{bw, Creds, FileStore, Secret};

use super::config::AgentConfig;
use super::runner::Link;

/// The server's route.
pub const PATH: &str = "/fleet/v1/secrets/login";

const TIMEOUT: Duration = Duration::from_secs(30);

/// What the server said.
#[derive(Debug)]
pub enum Fetched {
    /// Its login (`None`: it holds none).
    Login(Option<Creds>),
    /// It refused this machine's token (revoked): the copy saved from it goes.
    Revoked,
    /// It has no such route (an older pooltime, or no config store): nothing changes here.
    Unsupported,
    /// It hasn't seen this machine report that it takes the login (403: its first report since
    /// it started taking it is still on its way): nothing changes here, asked again soon.
    NotYet,
    /// It couldn't be reached, or answered oddly: nothing changes here, tried again later.
    Failed,
}

/// Ask the server for the login.
pub async fn fetch(link: &Link) -> Fetched {
    let r = match link
        .send(reqwest::Method::GET, PATH, None::<&()>, TIMEOUT)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return match retry::refused(&e).map(|r| r.status) {
                Some(reqwest::StatusCode::UNAUTHORIZED) => Fetched::Revoked,
                Some(reqwest::StatusCode::NOT_FOUND) => Fetched::Unsupported,
                Some(reqwest::StatusCode::FORBIDDEN) => Fetched::NotYet,
                _ => Fetched::Failed,
            }
        }
    };
    // serde's message could quote a value: never kept.
    let Ok(answer) =
        serde_json::from_slice::<SecretsLoginAnswer>(&r.bytes().await.unwrap_or_default())
    else {
        return Fetched::Failed;
    };
    match answer.login {
        None => Fetched::Login(None),
        Some(l) if crate::fleet::server::sync::check_login(&l).is_ok() => {
            Fetched::Login(Some(creds_of(l)))
        }
        Some(_) => Fetched::Failed,
    }
}

fn creds_of(l: SecretsLogin) -> Creds {
    Creds {
        client_id: Secret::new(l.client_id),
        client_secret: Secret::new(l.client_secret),
        password: Secret::new(l.password),
    }
}

/// What to log after a pass: an info line when the login changed here, a warning for a problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    Info(String),
    Warn(String),
}

/// What the report shows, and what to log, when this agent may not handle the login at all
/// (`why`: its `$HOME` or fleet folder isn't this user's own, [`crate::secrets::home::login_home`]).
/// Nothing is fetched, written or removed.
pub fn refused(home: &Path, takes: bool, why: String) -> (SecretsLoginStatus, Option<Said>) {
    let store = FileStore::new(creds_path(home));
    let status = SecretsLoginStatus {
        state: fleet_login::local_state(&store).to_owned(),
        takes,
        problem: takes.then(|| format!("not taking the fleet's Bitwarden login: {why}")),
        ..Default::default()
    };
    let said = takes.then(|| {
        Said::Warn(format!(
            "secrets: not taking the fleet server's Bitwarden login: {why}"
        ))
    });
    (status, said)
}

/// Brings this machine in line with what the server said (`takes`: this machine takes the
/// login, [`AgentConfig::takes_secrets_login`]); blocking. `bw_found`: the Bitwarden CLI is
/// installed. What the report shows, and what to log.
pub fn settle(
    home: &Path,
    takes: bool,
    fetched: Fetched,
    bw_found: bool,
) -> (SecretsLoginStatus, Option<Said>) {
    let store = FileStore::new(creds_path(home));
    let bw_state = bw::state_dir(home);
    let status = |problem: Option<String>| SecretsLoginStatus {
        state: fleet_login::local_state(&store).to_owned(),
        takes,
        problem,
        ..Default::default()
    };
    if !takes {
        return (status(None), None);
    }
    let (server, revoked) = match fetched {
        Fetched::Login(l) => (l, false),
        Fetched::Revoked => (None, true),
        Fetched::Unsupported => {
            let p = "the fleet server can't hand out the Bitwarden login: update pooltime on it";
            return (status(Some(p.into())), None);
        }
        Fetched::Failed | Fetched::NotYet => return (status(None), None),
    };
    let offered = server.is_some();
    let (said, done) =
        match fleet_login::apply(&store, &bw_state, server.as_ref(), fleet_login::LOCK_WAIT) {
            Ok(Applied::Saved) => (
                Some(Said::Info(
                    "secrets: saved the fleet server's Bitwarden login in \
                     ~/.pooltime/secrets/creds"
                        .into(),
                )),
                true,
            ),
            Ok(Applied::Removed) => (
                Some(Said::Info(if revoked {
                    "secrets: took out the fleet server's Bitwarden login (the server refused \
                     this machine's token)"
                        .into()
                } else {
                    "secrets: took out the fleet server's Bitwarden login (the server no longer \
                     hands it out)"
                        .into()
                })),
                true,
            ),
            Ok(Applied::Unchanged | Applied::Kept) => (None, true),
            // Tried again on the next pass.
            Ok(Applied::Busy) => (None, false),
            Err(e) => {
                let p = format!("couldn't save the fleet server's Bitwarden login: {e:#}");
                let mut st = status(Some(p.clone()));
                st.pending = offered;
                return (st, Some(Said::Warn(format!("secrets: {p}"))));
            }
        };
    let mut st = status(None);
    // The server's login differs from the one here and isn't saved yet.
    st.pending = offered && !done;
    if revoked {
        st.problem = Some(
            "the fleet server refused this machine's token (revoked?): pooltime server tokens \
             there"
                .into(),
        );
    } else if !offered && st.state == "none" {
        // Not a fault: the owner may not have set one (yet). A machine with its own needs none.
        st.note = Some(
            "to give it one, run pooltime secrets share on a machine that has one, or pooltime \
             secrets setup on this one"
                .into(),
        );
    }
    if st.problem.is_none() && st.state != "none" && !bw_found {
        st.problem = Some(bw::INSTALL_HINT.into());
    }
    (st, said)
}

/// `pooltime secrets share`: send `c` to the fleet server, over this machine's own
/// authenticated connection. Whether the server's login changed. Errors never hold a value.
pub async fn share(cfg: &AgentConfig, c: &Creds) -> anyhow::Result<bool> {
    use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
    // The login itself goes by the server's name only.
    let http = crate::fleet::route::Http::by_name_only(cfg)?;
    let body = serde_json::to_vec(&SecretsLogin {
        client_id: c.client_id.expose().to_owned(),
        client_secret: c.client_secret.expose().to_owned(),
        password: c.password.expose().to_owned(),
    })?;
    let r = http
        .put(format!("{}{PATH}", cfg.server.trim_end_matches('/')))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .header("content-type", "application/json")
        .bearer_auth(&cfg.token)
        .timeout(TIMEOUT)
        .body(body)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("the fleet server can't be reached ({})", e.without_url()))?;
    let status = r.status();
    let b = r.bytes().await.unwrap_or_default();
    if status == reqwest::StatusCode::NOT_FOUND {
        anyhow::bail!("the fleet server can't take the Bitwarden login yet: update pooltime on it");
    }
    if !status.is_success() {
        let msg = serde_json::from_slice::<serde_json::Value>(&b)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {status}"));
        anyhow::bail!("the fleet server refused the login: {msg}");
    }
    let a: SecretsLoginShareAnswer = serde_json::from_slice(&b)
        .map_err(|_| anyhow::anyhow!("the fleet server's answer wasn't understood"))?;
    Ok(a.changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_with_another_home_never_touches_the_login() {
        let home = tempfile::tempdir().unwrap();
        let (st, said) = refused(home.path(), true, "HOME (x) is not your home folder".into());
        assert!(st.takes);
        assert!(st.problem.unwrap().contains("not your home folder"));
        assert!(matches!(said, Some(Said::Warn(_))));
        assert!(!home.path().join(".pooltime").exists(), "nothing written");
        let (st, said) = refused(home.path(), false, "x".into());
        assert_eq!((st.problem, said), (None, None));
    }
    use crate::secrets::CredStore;
    use std::sync::{Arc, Mutex};

    fn login(pw: &str) -> SecretsLogin {
        SecretsLogin {
            client_id: "user.FAKE-ID".into(),
            client_secret: "FAKE-SECRET".into(),
            password: pw.into(),
        }
    }

    /// What the stub server answers: a status, and a login for 200.
    type Answer = Arc<Mutex<(u16, Option<SecretsLogin>)>>;

    async fn stub() -> (Answer, String) {
        use axum::extract::State;
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        let answer: Answer = Arc::new(Mutex::new((200, None)));
        let app = axum::Router::new()
            .route(
                PATH,
                axum::routing::get(|State(a): State<Answer>| async move {
                    let (code, login) = a.lock().unwrap().clone();
                    if code != 200 {
                        return StatusCode::from_u16(code).unwrap().into_response();
                    }
                    axum::Json(SecretsLoginAnswer {
                        login,
                        updated_ms: 1,
                    })
                    .into_response()
                }),
            )
            .with_state(answer.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (answer, url)
    }

    #[tokio::test]
    async fn the_servers_answers_are_told_apart() {
        let (answer, url) = stub().await;
        let link = Link::plain(&url, "t");
        assert!(matches!(fetch(&link).await, Fetched::Login(None)));
        answer.lock().unwrap().1 = Some(login("FAKE-PW"));
        match fetch(&link).await {
            Fetched::Login(Some(c)) => assert_eq!(c.password.expose(), "FAKE-PW"),
            other => panic!("{other:?}"),
        }
        // An incomplete login is never saved.
        answer.lock().unwrap().1 = Some(login(""));
        assert!(matches!(fetch(&link).await, Fetched::Failed));
        for (code, want) in [
            (401, "Revoked"),
            (403, "NotYet"),
            (404, "Unsupported"),
            (502, "Failed"),
        ] {
            answer.lock().unwrap().0 = code;
            let got = format!("{:?}", fetch(&link).await);
            assert_eq!(got, want);
        }
        assert!(matches!(
            fetch(&Link::plain("http://127.0.0.1:9", "t")).await,
            Fetched::Failed
        ));
    }

    #[test]
    fn a_pass_saves_the_login_reports_it_and_never_shows_a_value() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let fetched = || Fetched::Login(Some(creds_of(login("FAKE-PW"))));
        let (st, said) = settle(h, true, fetched(), true);
        assert_eq!(
            st,
            SecretsLoginStatus {
                state: "fleet".into(),
                takes: true,
                ..Default::default()
            }
        );
        assert!(matches!(said, Some(Said::Info(_))));
        assert!(!format!("{st:?} {said:?}").contains("FAKE"));
        // Nothing new: nothing said.
        assert_eq!(settle(h, true, fetched(), true).1, None);
        // Without bw, the report says how to install it.
        let (st, _) = settle(h, true, fetched(), false);
        assert!(st.problem.unwrap().contains("brew install bitwarden-cli"));
        // A network failure or an older server changes nothing.
        let (st, said) = settle(h, true, Fetched::Failed, true);
        assert_eq!((st.state.as_str(), said), ("fleet", None));
        let (st, _) = settle(h, true, Fetched::Unsupported, true);
        assert!(st.problem.unwrap().contains("update pooltime"));
        assert!(FileStore::new(creds_path(h)).load().unwrap().is_some());
        // A revoked token takes the saved copy out, and says so.
        let (st, said) = settle(h, true, Fetched::Revoked, true);
        assert_eq!(st.state, "none");
        assert!(matches!(said, Some(Said::Info(l)) if l.contains("refused")));
        assert!(st.problem.unwrap().contains("revoked"));
        assert_eq!(st.note, None);
        // A server with no login is information, not a problem.
        let (st, said) = settle(h, true, Fetched::Login(None), true);
        assert_eq!((st.problem, said), (None, None));
        assert!(st.note.unwrap().contains("pooltime secrets share"));
        // One that has its own login needs nothing from the server.
        FileStore::new(creds_path(h))
            .save(&creds_of(login("FAKE-MINE")))
            .unwrap();
        let (st, _) = settle(h, true, Fetched::Login(None), true);
        assert_eq!(
            (st.state.as_str(), st.note, st.problem),
            ("own", None, None)
        );
    }

    #[test]
    fn a_login_held_back_by_a_running_command_is_pending() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        FileStore::new(creds_path(h))
            .save(&creds_of(login("FAKE-MINE")))
            .unwrap();
        let held = bw::lock_state(&bw::state_dir(h)).unwrap();
        let (st, _) = settle(
            h,
            true,
            Fetched::Login(Some(creds_of(login("FAKE-PW")))),
            true,
        );
        assert_eq!((st.state.as_str(), st.pending), ("own", true));
        drop(held);
        // The same login as the server's, typed here: nothing pending.
        let (st, _) = settle(
            h,
            true,
            Fetched::Login(Some(creds_of(login("FAKE-MINE")))),
            true,
        );
        assert_eq!((st.state.as_str(), st.pending), ("own", false));
    }

    #[test]
    fn a_machine_that_keeps_its_own_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let store = FileStore::new(creds_path(h));
        store.save(&creds_of(login("FAKE-MINE"))).unwrap();
        let (st, said) = settle(
            h,
            false,
            Fetched::Login(Some(creds_of(login("FAKE-PW")))),
            true,
        );
        assert_eq!((st.state.as_str(), st.takes, said), ("own", false, None));
        assert_eq!(
            store.load().unwrap().unwrap().password.expose(),
            "FAKE-MINE"
        );
    }

    #[test]
    fn a_refused_file_is_reported_without_its_content() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("x"), "FAKE-theirs").unwrap();
        std::fs::create_dir_all(h.join(".pooltime/secrets")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("x"), creds_path(h)).unwrap();
        let (st, said) = settle(
            h,
            true,
            Fetched::Login(Some(creds_of(login("FAKE-PW")))),
            true,
        );
        let p = st.problem.unwrap();
        assert!(p.contains("symlink"), "{p}");
        assert!(matches!(said, Some(Said::Warn(w)) if !w.contains("FAKE")));
        assert!(!p.contains("FAKE"));
    }
}
