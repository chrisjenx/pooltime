//! `pooltime open`: print the dashboard URL (`http://127.0.0.1:<port>/?k=<management key>`) and
//! open it in the browser. The key in the URL is the user's own local secret: it goes to stdout
//! only (the dashboard trades it for a session cookie), never to a log.
//!
//! For a pool on another machine (`pooltime pool use-remote`) the URL carries a one-time unlock
//! code instead (never the remote admin key), and points at this machine's loopback: the
//! dashboard only answers a loopback `Host` (DNS-rebinding protection), so it is reached through
//! an SSH tunnel or a relay listening here. Without one, the command says how to open a tunnel.

use serde_json::json;

use super::client::{self, Client, Located};
use crate::config::Paths;

pub async fn run(paths: &Paths) -> anyhow::Result<i32> {
    let c = client::require(paths).await?;
    if c.is_remote() {
        return remote(paths, &c).await;
    }
    let url = format!("{}/?k={}", c.base(), c.mgmt_key()?);
    println!("{url}");
    client::open_browser(&url);
    Ok(0)
}

async fn remote(paths: &Paths, c: &Client) -> anyhow::Result<i32> {
    c.check_manage().await?;
    let (code, mins) = unlock_code(c).await?;
    // A pool answering here that does not take this machine's key is the tunnel or relay.
    if let Ok(Located::Daemon(local)) = client::locate(paths).await {
        let url = format!("{}/?code={code}", local.base());
        println!("{url}");
        eprintln!(
            "opens the dashboard of the pool at {} (works once, for {mins} minutes)",
            c.label()
        );
        client::open_browser(&url);
        return Ok(0);
    }
    let port = crate::config::Config::load(paths)
        .map(|cfg| cfg.port)
        .unwrap_or(3460);
    let (host, remote_port) = reqwest::Url::parse(&c.base())
        .ok()
        .map(|u| {
            (
                u.host_str().unwrap_or("<pool-host>").to_string(),
                u.port_or_known_default().unwrap_or(3460),
            )
        })
        .unwrap_or_else(|| ("<pool-host>".into(), 3460));
    eprintln!(
        "the dashboard of the pool at {} answers only on that machine's loopback address. In \
         another terminal, forward it here:\n  ssh -N -L {port}:127.0.0.1:{remote_port} {host}\n\
         then open (works once, for {mins} minutes):",
        c.label()
    );
    println!("http://127.0.0.1:{port}/?code={code}");
    Ok(0)
}

/// A one-time dashboard unlock code and its lifetime in minutes.
pub async fn unlock_code(c: &Client) -> anyhow::Result<(String, u64)> {
    let v = c.post("/api/v1/session/code", json!({})).await?;
    let code = v["code"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("the daemon returned no unlock code"))?
        .to_string();
    Ok((
        code,
        v["expires_in_secs"].as_u64().unwrap_or(300).div_ceil(60),
    ))
}
