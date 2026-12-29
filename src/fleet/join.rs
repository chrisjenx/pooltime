//! Redeeming a join code: the one exchange agents and views share.

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::proto::{PROTOCOL_VERSION, VERSION_HEADER};
use super::server::auth::{CodeTrust, JoinCode};
use super::tls;

#[derive(Serialize)]
struct JoinRequest<'a> {
    code: &'a str,
}

#[derive(Deserialize)]
struct JoinResponse {
    token: String,
    role: String,
    name: String,
    #[serde(default)]
    inference_url: Option<String>,
    #[serde(default)]
    proxy_key: Option<String>,
}

pub struct Joined {
    pub server: String,
    /// How the client trusts the server from now on.
    pub trust: tls::Trust,
    /// Under [`tls::Trust::Pinned`], the server certificate, trusted only because its fingerprint
    /// matched the code's; `None` under system trust.
    pub pem: Option<String>,
    pub token: String,
    pub role: String,
    pub name: String,
    /// The pool's inference URL and this machine's key there, when the server hands them out.
    pub inference: Option<(String, String)>,
}

/// How long the server has to present its certificate and to answer a join code: the code is spent by then, so
/// a wait with no end would leave a machine standing still with a code it can't use again.
const REDEEM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// What a failure after the request went out has to say: redeeming revokes the machine's old token.
const MAYBE_SPENT: &str = "the server may have used this code, and this machine's old token may no longer work: make a new code on the fleet server and join again";

pub async fn redeem(code: &str) -> anyhow::Result<Joined> {
    redeem_with_roots(code, &[]).await
}

/// [`redeem`], also trusting the CA certificates in `extra_roots` for a system-trust code
/// (tests' throwaway CA). A pinned code ignores them: it trusts its fingerprint only.
pub async fn redeem_with_roots(code: &str, extra_roots: &[&str]) -> anyhow::Result<Joined> {
    redeem_within(code, extra_roots, REDEEM_TIMEOUT).await
}

/// [`redeem_with_roots`] with `limit` for each of the two exchanges (a test's short one).
async fn redeem_within(
    code: &str,
    extra_roots: &[&str],
    limit: std::time::Duration,
) -> anyhow::Result<Joined> {
    let jc = JoinCode::decode(code)?;
    let (trust, pem, http) = match jc.trust_mode() {
        CodeTrust::Pinned(fp) => {
            let pem = tokio::time::timeout(limit, tls::join_trust(&jc.url, fp))
                .await
                .map_err(|_| {
                    anyhow::anyhow!("the fleet server did not present its certificate in time")
                })??;
            let http = tls::pinned_client(&pem)?;
            (tls::Trust::Pinned, Some(pem), http)
        }
        CodeTrust::System => (
            tls::Trust::System,
            None,
            tls::system_client_with_roots(extra_roots)?,
        ),
    };
    let body = serde_json::to_vec(&JoinRequest { code: &jc.code })?;
    let resp = http
        .post(format!("{}/fleet/v1/join", jc.url.trim_end_matches('/')))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .header("content-type", "application/json")
        .timeout(limit)
        .body(body)
        .send()
        .await
        .map_err(|e| {
            // Not reaching the server at all costs nothing; anything later may have reached it.
            let reached = !e.is_connect();
            let e = reach_error(e, trust);
            if reached {
                e.context(MAYBE_SPENT)
            } else {
                e
            }
        })?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| anyhow::Error::new(e).context(MAYBE_SPENT))?;
    if !status.is_success() {
        let msg = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| status.to_string());
        let refused = anyhow::anyhow!("the server refused the join code: {msg}");
        // A failure on its side (or a proxy's) can come after it spent the code; a refusal of ours cannot.
        return Err(if status.is_server_error() {
            refused.context(MAYBE_SPENT)
        } else {
            refused
        });
    }
    let joined: JoinResponse = serde_json::from_slice(&bytes)
        .context("decode join response")
        .map_err(|e| e.context(MAYBE_SPENT))?;
    Ok(Joined {
        server: jc.url,
        trust,
        pem,
        token: joined.token,
        role: joined.role,
        name: joined.name,
        inference: joined.inference_url.zip(joined.proxy_key),
    })
}

/// "reach the fleet server", with the TLS cause spelled out (reqwest's `Display` hides it).
fn reach_error(e: reqwest::Error, trust: tls::Trust) -> anyhow::Error {
    let mut cause = String::new();
    let mut src: Option<&dyn std::error::Error> = Some(&e);
    while let Some(s) = src {
        cause = s.to_string();
        src = s.source();
    }
    let hint = if trust == tls::Trust::System && cause.to_lowercase().contains("certificate") {
        " (this join code trusts the system's certificate authorities: the server, or the proxy in front of it, must present a publicly trusted certificate for the URL's host name)"
    } else {
        ""
    };
    anyhow::Error::new(e).context(format!("reach the fleet server: {cause}{hint}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::server::auth::{FleetAuth, Role, JOIN_TTL};
    use crate::fleet::server::{self, FleetState, Settings};
    use crate::fleet::tls::test_ca::TestCa;

    /// A fleet server presenting `material` (as a reverse proxy with a public certificate
    /// would), on loopback.
    async fn fleet_with(material: &tls::TlsMaterial) -> (tempfile::TempDir, FleetAuth, u16) {
        let dir = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let state = FleetState::new(auth.clone(), Settings::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let cfg = tls::server_config(material).unwrap();
        tokio::spawn(server::serve(listener, cfg, server::router(state)));
        (dir, auth, port)
    }

    fn code(auth: &FleetAuth, url: &str, trust: CodeTrust<'_>) -> String {
        auth.create_join_code(Role::View, "phone", JOIN_TTL, url, trust)
            .unwrap()
    }

    const SHORT: std::time::Duration = std::time::Duration::from_millis(300);
    const SAYS: &str = "make a new code on the fleet server and join again";

    /// `router` behind TLS under `ca`, on loopback: the URL of it, and a system-trust code for it.
    async fn serving(ca: &TestCa, router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let cfg = tls::server_config(&ca.leaf(&["localhost"])).unwrap();
        tokio::spawn(server::serve(listener, cfg, router));
        format!("https://localhost:{port}")
    }

    fn a_code(url: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        code(&auth, url, CodeTrust::System)
    }

    #[tokio::test]
    async fn a_server_that_never_answers_may_have_used_the_code_and_the_message_says_so() {
        let ca = TestCa::new();
        // Takes the request and answers long after the limit.
        let slow = axum::Router::new().route(
            "/fleet/v1/join",
            axum::routing::post(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                "late"
            }),
        );
        let url = serving(&ca, slow).await;
        let err = redeem_within(&a_code(&url), &[&ca.pem], SHORT)
            .await
            .err()
            .expect("no answer in time");
        assert!(format!("{err:#}").contains(SAYS), "{err:#}");
    }

    #[tokio::test]
    async fn a_refused_connection_and_a_refused_code_say_nothing_of_a_spent_code() {
        let ca = TestCa::new();
        // Nobody listens on a reserved port: the request never went out.
        let url = format!("https://localhost:{}", crate::test_ports::reserve());
        let err = redeem_with_roots(&a_code(&url), &[&ca.pem])
            .await
            .err()
            .unwrap();
        assert!(!format!("{err:#}").contains(SAYS), "{err:#}");
        // A real server that has used the code already: it says so, and no more.
        let (_d, auth, port) = fleet_with(&ca.leaf(&["localhost"])).await;
        let c = code(
            &auth,
            &format!("https://localhost:{port}"),
            CodeTrust::System,
        );
        redeem_with_roots(&c, &[&ca.pem]).await.unwrap();
        let err = redeem_with_roots(&c, &[&ca.pem]).await.err().unwrap();
        assert!(format!("{err:#}").contains("refused"), "{err:#}");
        assert!(!format!("{err:#}").contains(SAYS), "{err:#}");
    }

    /// The server (or a proxy before it) fails after it may have redeemed the code: every 5xx says so,
    /// no 4xx does.
    #[tokio::test]
    async fn an_error_answer_from_the_server_side_says_the_code_may_be_spent() {
        use axum::http::StatusCode;
        let ca = TestCa::new();
        for (status, spent) in [
            (500, true),
            (502, true),
            (503, true),
            (504, true),
            (599, true),
            (400, false),
            (403, false),
            (404, false),
            (429, false),
        ] {
            let code_status = StatusCode::from_u16(status).unwrap();
            let router = axum::Router::new().route(
                "/fleet/v1/join",
                axum::routing::post(move || async move {
                    (code_status, axum::Json(serde_json::json!({"error": "no"})))
                }),
            );
            let url = serving(&ca, router).await;
            let err = redeem_with_roots(&a_code(&url), &[&ca.pem])
                .await
                .err()
                .unwrap();
            let said = format!("{err:#}");
            assert_eq!(said.contains(SAYS), spent, "{status}: {said}");
            assert!(said.contains("refused the join code"), "{status}: {said}");
        }
    }

    #[tokio::test]
    async fn a_server_that_never_presents_its_certificate_ends_the_join_in_time() {
        // Accepts the connection and says nothing: the handshake never ends.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _mute = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok(c) = listener.accept().await {
                held.push(c);
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let url = format!("https://127.0.0.1:{port}");
        let c = code(&auth, &url, CodeTrust::Pinned("00"));
        let done = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            redeem_within(&c, &[], SHORT),
        )
        .await
        .expect("the join ends in time");
        let err = done.err().unwrap();
        assert!(format!("{err:#}").contains("in time"), "{err:#}");
    }

    #[tokio::test]
    async fn a_system_trust_code_joins_a_server_with_a_ca_signed_certificate() {
        let ca = TestCa::new();
        let (_d, auth, port) = fleet_with(&ca.leaf(&["localhost"])).await;
        let url = format!("https://localhost:{port}");
        let joined = redeem_with_roots(&code(&auth, &url, CodeTrust::System), &[&ca.pem])
            .await
            .unwrap();
        assert_eq!(joined.trust, tls::Trust::System);
        assert!(joined.pem.is_none());
        assert_eq!(joined.server, url);
        assert_eq!(joined.role, "view");
        assert!(joined.token.starts_with("ptf_"));
    }

    #[tokio::test]
    async fn a_system_trust_code_refuses_an_untrusted_or_misnamed_certificate() {
        let ca = TestCa::new();
        let (_d, auth, port) = fleet_with(&ca.leaf(&["localhost"])).await;
        // Without the CA (the system store doesn't have it): refused, with a hint.
        let url = format!("https://localhost:{port}");
        let err = redeem(&code(&auth, &url, CodeTrust::System))
            .await
            .err()
            .expect("refused");
        let text = format!("{err:#}");
        assert!(text.contains("publicly trusted certificate"), "{text}");
        // A name the certificate doesn't carry: refused even with the CA trusted.
        let by_ip = format!("https://127.0.0.1:{port}");
        assert!(
            redeem_with_roots(&code(&auth, &by_ip, CodeTrust::System), &[&ca.pem])
                .await
                .is_err()
        );
        // Neither attempt spent a code: the secret never got past the handshake.
        assert_eq!(auth.pending_codes().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_pinned_code_ignores_extra_roots_and_still_pins() {
        // A pinned code for the server's own certificate works as before...
        let d = tempfile::tempdir().unwrap();
        let own = tls::load_or_create(d.path(), None).unwrap();
        let (_d, auth, port) = fleet_with(&own).await;
        let url = format!("https://127.0.0.1:{port}");
        let joined = redeem(&code(&auth, &url, CodeTrust::Pinned(&own.fingerprint)))
            .await
            .unwrap();
        assert_eq!(joined.trust, tls::Trust::Pinned);
        assert_eq!(joined.pem.as_deref(), Some(own.cert_pem.as_str()));
        // ...and a wrong fingerprint is refused even when the caller trusts some CA.
        let ca = TestCa::new();
        let err = redeem_with_roots(
            &code(&auth, &url, CodeTrust::Pinned(&"0".repeat(64))),
            &[&ca.pem],
        )
        .await
        .err()
        .expect("refused");
        assert!(err.to_string().contains("does not match"), "{err:#}");
    }
}
