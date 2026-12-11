//! Redeeming a join code: the one exchange agents and views share.

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::proto::{PROTOCOL_VERSION, VERSION_HEADER};
use super::server::auth::JoinCode;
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
    /// The server certificate, trusted only because its fingerprint matched the code's.
    pub pem: String,
    pub token: String,
    pub role: String,
    pub name: String,
    /// The pool's inference URL and this machine's key there, when the server hands them out.
    pub inference: Option<(String, String)>,
}

pub async fn redeem(code: &str) -> anyhow::Result<Joined> {
    let jc = JoinCode::decode(code)?;
    let pem = tls::join_trust(&jc.url, &jc.fingerprint).await?;
    let body = serde_json::to_vec(&JoinRequest { code: &jc.code })?;
    let resp = tls::pinned_client(&pem)?
        .post(format!("{}/fleet/v1/join", jc.url.trim_end_matches('/')))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .context("reach the fleet server")?;
    let status = resp.status();
    let bytes = resp.bytes().await?;
    if !status.is_success() {
        let msg = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| status.to_string());
        bail!("the server refused the join code: {msg}");
    }
    let joined: JoinResponse = serde_json::from_slice(&bytes).context("decode join response")?;
    Ok(Joined {
        server: jc.url,
        pem,
        token: joined.token,
        role: joined.role,
        name: joined.name,
        inference: joined.inference_url.zip(joined.proxy_key),
    })
}
