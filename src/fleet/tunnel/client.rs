//! Dialing a tunnel websocket on the fleet server, on the same path ([`crate::fleet::route`]) and
//! with the same trust and token as the rest of the agent's calls.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::WebSocketStream;

use crate::fleet::proto::{PROTOCOL_VERSION, VERSION_HEADER};
use crate::fleet::retry::{retry_after, Refused};
use crate::fleet::route::Route;
use crate::fleet::tls::{self, Trust};

pub type Ws = WebSocketStream<TlsStream<TcpStream>>;

/// The largest frame either way (the server allows as much).
pub const FRAME_LIMIT: usize = 1 << 20;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Dials websockets on one fleet server.
#[derive(Clone)]
pub struct Dialer {
    tls: Arc<rustls::ClientConfig>,
    host: String,
    port: u16,
    token: String,
    route: Arc<Route>,
}

impl Dialer {
    /// For the server at `server` (`https://host[:port]`), trusted as `trust` says (the pinned
    /// certificate at `cert`), sending `token`.
    pub fn new(server: &str, trust: Trust, cert: &Path, token: &str) -> anyhow::Result<Dialer> {
        let url = reqwest::Url::parse(server).context("invalid server URL")?;
        if url.scheme() != "https" {
            bail!("fleet server URL must be https");
        }
        let host = url
            .host_str()
            .ok_or_else(|| anyhow!("server URL has no host"))?
            .to_owned();
        Ok(Dialer {
            tls: tls::rustls_client_for(trust, cert)?,
            port: url.port_or_known_default().unwrap_or(443),
            host,
            token: token.to_owned(),
            route: Route::of(server, trust, cert, token)?,
        })
    }

    async fn by_name(&self) -> anyhow::Result<TlsStream<TcpStream>> {
        let bare = self.host.trim_matches(['[', ']']);
        let name = match bare.parse::<IpAddr>() {
            Ok(ip) => ServerName::IpAddress(ip.into()),
            Err(_) => ServerName::try_from(bare.to_owned()).context("bad server host")?,
        };
        let connect = async {
            let found = self.route.resolve().await?;
            TcpStream::connect(&found[..]).await
        };
        let tcp = tokio::time::timeout(CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| anyhow!("connecting to the fleet server timed out"))
            .and_then(|r| r.context("connect to the fleet server"))
            .with_context(|| format!("dialed {}", self.route.dialed()))?;
        let _ = tcp.set_nodelay(true);
        tokio::time::timeout(
            CONNECT_TIMEOUT,
            TlsConnector::from(self.tls.clone()).connect(name, tcp),
        )
        .await
        .map_err(|_| anyhow!("TLS handshake timed out"))
        .and_then(|r| r.context("TLS handshake"))
        .with_context(|| format!("dialed {}", self.route.dialed()))
    }

    /// Open the websocket at `path` (`/fleet/v1/tunnels/<id>/agent`).
    pub async fn dial(&self, path: &str) -> anyhow::Result<Ws> {
        // Nothing has been sent when the direct path fails: the name is tried at once.
        if let Some(via) = self.route.choose().await {
            match self.route.connect(via.at).await {
                Ok(stream) => match self.upgrade(stream, path).await {
                    // Not taken, and no server of this machine's: the one by the name is.
                    Err(Refusal(Some(401), _)) => via.refused(),
                    r => return r.map_err(|r| r.1),
                },
                Err(e) => {
                    tracing::debug!("fleet server, directly: {e:#}");
                    via.lost();
                }
            }
        }
        let stream = self.by_name().await?;
        self.upgrade(stream, path).await.map_err(|r| r.1)
    }

    async fn upgrade(&self, stream: TlsStream<TcpStream>, path: &str) -> Result<Ws, Refusal> {
        let req = self.upgrade_request(path)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(FRAME_LIMIT))
            .max_frame_size(Some(FRAME_LIMIT));
        let handshake = tokio_tungstenite::client_async_with_config(req, stream, Some(config));
        match tokio::time::timeout(CONNECT_TIMEOUT, handshake).await {
            Err(_) => Err(anyhow!("websocket handshake timed out").into()),
            Ok(Ok((ws, _))) => Ok(ws),
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp))) => {
                let body = resp
                    .body()
                    .as_deref()
                    .map(String::from_utf8_lossy)
                    .unwrap_or_default();
                let status = resp.status();
                // Anything but the server's own words is a page of what stands before it.
                let message = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v["error"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| status.to_string());
                let refused = Refused {
                    status,
                    retry_after: retry_after(resp.headers()),
                    message,
                    code: None,
                };
                // Said once where it has no words beside its status.
                let said = refused.message != status.to_string();
                let mut e = anyhow::Error::from(refused);
                if said {
                    e = e.context(format!("server answered {status}"));
                }
                Err(Refusal(Some(status.as_u16()), e))
            }
            Ok(Err(e)) => Err(anyhow::Error::from(e).context("websocket handshake").into()),
        }
    }

    fn upgrade_request(&self, path: &str) -> anyhow::Result<http::Request<()>> {
        let mut req = format!("wss://{}:{}{path}", self.host, self.port)
            .into_client_request()
            .context("websocket request")?;
        let h = req.headers_mut();
        h.insert(
            "authorization",
            format!("Bearer {}", self.token)
                .parse()
                .context("token is not a valid header")?,
        );
        h.insert(VERSION_HEADER, PROTOCOL_VERSION.into());
        Ok(req)
    }
}

/// Why a websocket didn't open, with the server's status when it answered.
struct Refusal(Option<u16>, anyhow::Error);

impl From<anyhow::Error> for Refusal {
    fn from(e: anyhow::Error) -> Refusal {
        Refusal(None, e)
    }
}
