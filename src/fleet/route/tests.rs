use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::watch;

use super::*;
use crate::config::FleetCfg;
use crate::fleet::agent::inference::{bind, relay_url, Relay};
use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
use crate::fleet::server::direct::Direct;
use crate::fleet::server::{FleetState, Pool, Settings};
use crate::fleet::tls::test_ca::TestCa;
use crate::fleet::tls::TlsMaterial;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Way {
    Open,
    /// Connections end at once, the open ones too.
    Cut,
    /// Nothing answers, the open connections stand still.
    Silent,
    /// A connection stands still once it carried 20 KB: a check passes, a large request doesn't.
    Narrow,
}

/// A path to the server that can be taken away: every byte of it passes here.
struct Gate {
    port: u16,
    way: watch::Sender<Way>,
    /// Bytes that came from machines.
    bytes: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Gate {
    /// To the server's `port`; with `proxy`, a proxy that ends TLS with that certificate and
    /// speaks TLS to the server itself.
    async fn to(port: u16, proxy: Option<&TlsMaterial>) -> Gate {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let own = l.local_addr().unwrap().port();
        let (way, seen) = watch::channel(Way::Open);
        let bytes = Arc::new(AtomicUsize::new(0));
        let ends = proxy.map(|m| {
            let mut cfg = (*tls::server_config(m).unwrap()).clone();
            cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
            tokio_rustls::TlsAcceptor::from(Arc::new(cfg))
        });
        let count = bytes.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = l.accept().await else {
                    return;
                };
                let (way, count, ends) = (seen.clone(), count.clone(), ends.clone());
                tokio::spawn(async move {
                    let up = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                    match ends {
                        None => carry(tcp, up, way, count).await,
                        Some(ends) => {
                            let Ok(tcp) = ends.accept(tcp).await else {
                                return;
                            };
                            // Whatever certificate: the test's own server.
                            let any = trusting_all();
                            let name = rustls::pki_types::ServerName::try_from("localhost");
                            let up = any.connect(name.unwrap(), up).await.unwrap();
                            carry(tcp, up, way, count).await
                        }
                    }
                });
            }
        });
        Gate {
            port: own,
            way,
            bytes,
            task,
        }
    }

    fn set(&self, way: Way) {
        self.way.send_replace(way);
    }

    fn carried(&self) -> usize {
        self.bytes.load(Ordering::SeqCst)
    }
}

fn trusting_all() -> TlsConnector {
    #[derive(Debug)]
    struct Any;
    impl rustls::client::danger::ServerCertVerifier for Any {
        fn verify_server_cert(
            &self,
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &[rustls::pki_types::CertificateDer<'_>],
            _: &rustls::pki_types::ServerName<'_>,
            _: &[u8],
            _: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &rustls::pki_types::CertificateDer<'_>,
            _: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            rustls::crypto::aws_lc_rs::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Any))
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    TlsConnector::from(Arc::new(cfg))
}

/// Pass bytes both ways as long as the way is open.
async fn carry<A, B>(a: A, b: B, mut way: watch::Receiver<Way>, count: Arc<AtomicUsize>)
where
    A: tokio::io::AsyncRead + tokio::io::AsyncWrite,
    B: tokio::io::AsyncRead + tokio::io::AsyncWrite,
{
    use tokio::io::AsyncReadExt;
    let narrow = way.clone();
    let ((mut ar, mut aw), (mut br, mut bw)) = (tokio::io::split(a), tokio::io::split(b));
    let both = async {
        let up = async {
            let mut buf = vec![0u8; 16 << 10];
            let mut carried = 0;
            while let Ok(n @ 1..) = ar.read(&mut buf).await {
                carried += n;
                if carried > 20_000 && *narrow.borrow() == Way::Narrow {
                    std::future::pending::<()>().await;
                }
                count.fetch_add(n, Ordering::SeqCst);
                if bw.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        };
        let down = async {
            let _ = tokio::io::copy(&mut br, &mut aw).await;
        };
        tokio::select! { _ = up => {}, _ = down => {} }
    };
    let mut both = std::pin::pin!(both);
    loop {
        let now = *way.borrow_and_update();
        match now {
            Way::Cut => return,
            Way::Silent => {
                // For good: what was open then never comes back.
                std::future::pending::<()>().await;
            }
            Way::Open | Way::Narrow => tokio::select! {
                () = &mut both => return,
                r = way.changed() => if r.is_err() { return },
            },
        }
    }
}

/// A server in its pool, behind a proxy with a certificate of its own (`public`, at
/// `https://localhost`), and the way straight to it (`near`).
struct Net {
    dir: tempfile::TempDir,
    state: Arc<FleetState>,
    ca: TestCa,
    fingerprint: String,
    public: Gate,
    near: Gate,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Drop for Net {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// Requests the pool refused.
static ASKED: AtomicUsize = AtomicUsize::new(0);

/// A pool that refuses `refuse` with a 401 of its own, and else one whose answer takes `events` events, 20 ms apart; the body says how many.
fn pool() -> Router {
    Router::new().route(
        "/v1/messages",
        post(|req: Request| async move {
            let body = axum::body::to_bytes(req.into_body(), 1 << 20)
                .await
                .unwrap();
            let body = String::from_utf8_lossy(&body);
            if body == "refuse" {
                ASKED.fetch_add(1, Ordering::SeqCst);
                return Response::builder()
                    .status(401)
                    .header(crate::server::inference::REQUEST_ID_HEADER, "r")
                    .body(Body::empty())
                    .unwrap();
            }
            if body == "think" {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            let events: usize = body.parse().unwrap_or(1);
            let each = futures_util::stream::unfold(0, move |i| async move {
                (i < events).then_some(())?;
                tokio::time::sleep(Duration::from_millis(20)).await;
                Some((Ok::<_, std::io::Error>(Bytes::from("data: x\n\n")), i + 1))
            });
            Response::builder()
                .header(crate::server::inference::REQUEST_ID_HEADER, "r")
                .body(Body::from_stream(each))
                .unwrap()
        }),
    )
}

/// What the server says of itself: this, given the port of the way straight to it.
type Says = fn(u16, &str) -> Option<Direct>;

fn direct_on(port: u16, cert: &str) -> Option<Direct> {
    let cfg = FleetCfg {
        direct: true,
        direct_addresses: vec![format!("127.0.0.1:{port}").parse().unwrap()],
        ..FleetCfg::default()
    };
    Some(Direct::new(&cfg, cert))
}

impl Net {
    async fn start(says: Says) -> Net {
        let dir = tempfile::tempdir().unwrap();
        let own = tls::load_or_create(&dir.path().join("tls"), None).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let ca = TestCa::new();
        let public = Gate::to(port, Some(&ca.leaf(&["localhost"]))).await;
        let near = Gate::to(port, None).await;
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let settings = Settings {
            direct: says(near.port, &own.fingerprint),
            ..Settings::default()
        };
        let state = FleetState::new(auth, settings);
        let _ = state.pool.set(Pool {
            router: pool(),
            mgmt_key: "mgmt".into(),
            host: "127.0.0.1:3460".into(),
            mcp_key: None,
            mcp_full: false,
        });
        let server = tokio::spawn(crate::fleet::server::serve(
            listener,
            tls::server_config(&own).unwrap(),
            crate::fleet::server::router(state.clone()),
        ));
        Net {
            dir,
            state,
            ca,
            fingerprint: own.fingerprint,
            public,
            near,
            server,
        }
    }

    fn url(&self) -> String {
        format!("https://localhost:{}", self.public.port)
    }

    fn token(&self, name: &str) -> String {
        let auth = &self.state.auth;
        let code = auth
            .create_join_code(
                Role::Machine,
                name,
                JOIN_TTL,
                &self.url(),
                CodeTrust::Pinned("00"),
            )
            .unwrap();
        auth.redeem(&JoinCode::decode(&code).unwrap().code)
            .unwrap()
            .0
    }

    /// Where machine `name` would have a pinned certificate; it trusts the proxy's authority.
    fn cert(&self, name: &str) -> PathBuf {
        let dir = self.dir.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("agent-server.pem")
    }

    fn http(&self, name: &str, token: &str) -> Http {
        let route = Route::of(&self.url(), Trust::System, &self.cert(name), token).unwrap();
        let ca = reqwest::Certificate::from_pem(self.ca.pem.as_bytes()).unwrap();
        let named = reqwest::Client::builder().tls_certs_only([ca]);
        Http::on(route, named, |b| b).unwrap()
    }

    /// A call as the agent makes them; the status.
    async fn call(&self, http: &Http, token: &str) -> Result<u16, Error> {
        http.get(format!("{}/fleet/v1/whoami", self.url()))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(token)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map(|r| r.status().as_u16())
    }
}

/// Wait until `is`; a wait that never ends is a failure.
async fn until(what: &str, is: impl Fn() -> bool) {
    for _ in 0..3000 {
        if is() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never: {what}");
}

/// Sessions at work: `n` that each make one request after the other through the relay, as Claude
/// Code does, trying one again that failed.
struct Work {
    done: Arc<AtomicUsize>,
    /// Tries that failed.
    failed: Arc<AtomicUsize>,
    /// A request failed again and again.
    lost: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Work {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}

/// One request through the relay at `url` with an answer of `events` events.
async fn ask(url: &str, events: usize) -> bool {
    let sent = reqwest::Client::new()
        .post(format!("{url}/v1/messages"))
        .body(events.to_string())
        .send()
        .await;
    let Ok(r) = sent else { return false };
    r.status() == 200 && r.bytes().await.is_ok_and(|b| b.len() == events * 9)
}

impl Work {
    fn start(url: &str, n: usize) -> Work {
        let (done, failed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let lost = Arc::new(AtomicBool::new(false));
        let tasks = (0..n)
            .map(|_| {
                let (url, done, failed, lost) =
                    (url.to_owned(), done.clone(), failed.clone(), lost.clone());
                tokio::spawn(async move {
                    let mut again = 0;
                    loop {
                        if ask(&url, 5).await {
                            again = 0;
                            done.fetch_add(1, Ordering::SeqCst);
                            continue;
                        }
                        failed.fetch_add(1, Ordering::SeqCst);
                        again += 1;
                        // Claude Code tries ten times.
                        if again > 5 {
                            lost.store(true, Ordering::SeqCst);
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                })
            })
            .collect();
        Work {
            done,
            failed,
            lost,
            tasks,
        }
    }

    /// Until `n` more requests are done.
    async fn more(&self, n: usize) {
        let from = self.done.load(Ordering::SeqCst);
        until("the sessions go on", || {
            self.done.load(Ordering::SeqCst) >= from + n
        })
        .await;
    }

    fn failed(&self) -> usize {
        self.failed.load(Ordering::SeqCst)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_go_on_while_the_direct_path_goes_and_comes_back() {
    // Both ways to lose it, at once: each mostly waits.
    tokio::join!(
        goes_and_comes_back(Way::Cut),
        goes_and_comes_back(Way::Silent)
    );
}

/// Until 20 requests in a row are done with nothing by the name (on a busy machine a connection may
/// take too long now and then, and one goes by the name).
async fn only_directly(net: &Net, work: &Work) {
    for _ in 0..20 {
        let public = net.public.carried();
        work.more(20).await;
        if net.public.carried() == public {
            return;
        }
    }
    panic!("requests go on by the name");
}

async fn goes_and_comes_back(gone: Way) {
    const SESSIONS: usize = 4;
    let net = Net::start(direct_on).await;
    let token = net.token("mini");
    let http = net.http("mini", &token);
    assert!(http.ask(&net.url(), &token).await);
    let relay = Relay::with_client(http.clone(), &net.url(), &token);
    let listener = bind(0).await.unwrap();
    let url = relay_url(listener.local_addr().unwrap().port());
    let relay = tokio::spawn(relay.serve(listener));
    let work = Work::start(&url, SESSIONS);

    // Directly, and nothing by the name.
    work.more(20).await;
    only_directly(&net, &work).await;
    assert_eq!(work.failed(), 0, "{gone:?}");
    let public = net.public.carried();

    // Gone, with requests under way: those fail at most, once each, and all go on by the name.
    net.near.set(gone);
    until("the name is used", || net.public.carried() > public).await;
    work.more(20).await;
    assert!(work.failed() <= SESSIONS, "{gone:?}: {}", work.failed());
    let failed = work.failed();

    // Back, with a long answer under way by the name: it ends whole, new requests go directly.
    let long = tokio::spawn({
        let url = url.clone();
        async move { ask(&url, 600).await }
    });
    let near = net.near.carried();
    work.more(4).await;
    net.near.set(Way::Open);
    until("the direct path is used again", || {
        net.near.carried() > near + 10_000
    })
    .await;
    work.more(20).await;
    only_directly(&net, &work).await;
    assert!(long.await.unwrap(), "{gone:?}: the long answer was cut");
    assert_eq!(
        work.failed(),
        failed,
        "{gone:?}: coming back failed a request"
    );
    assert!(
        !work.lost.load(Ordering::SeqCst),
        "{gone:?}: a session failed"
    );
    relay.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_internet_line_can_go_once_the_server_was_heard() {
    let net = Net::start(direct_on).await;
    let token = net.token("mini");
    let http = net.http("mini", &token);
    assert!(http.ask(&net.url(), &token).await);
    net.public.set(Way::Cut);
    assert_eq!(net.call(&http, &token).await.unwrap(), 200);
    // The name can't be asked: what is known stays, for a process that starts now too.
    assert!(!http.ask(&net.url(), &token).await);
    let route = http.route().unwrap();
    let after = Route {
        file: route.file.clone(),
        server: route.server.clone(),
        host: route.host.clone(),
        port: route.port,
        pin: None,
        token: route.token.clone(),
        state: Mutex::new(State::new()),
        checks: Default::default(),
        resolved: Default::default(),
    };
    let at = Arc::new(after).direct_now().await;
    assert_eq!(at, Some(SocketAddr::from(([127, 0, 0, 1], net.near.port))));
    // Without the direct path, the error says what was dialed.
    net.near.set(Way::Cut);
    let dialed = format!("127.0.0.1:{}", net.public.port);
    let e = loop {
        // The first may still go out on the direct connection that is being cut.
        let e = net.call(&http, &token).await.unwrap_err();
        if !e.dialed().unwrap().contains(&net.near.port.to_string()) {
            break e;
        }
    };
    assert!(e.dialed().unwrap().contains(&dialed), "{e:?}");
    let e = anyhow::Error::from(e);
    assert!(format!("{e:#}").contains(&dialed), "{e:#}");
    assert!(crate::fleet::retry::retryable(&e).is_some());
}

/// TLS with the certificate of one and the key of another, as someone has it who copied the
/// server's certificate.
fn copied(cert: &TlsMaterial, key: &TlsMaterial) -> Arc<rustls::ServerConfig> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    #[derive(Debug)]
    struct One(Arc<rustls::sign::CertifiedKey>);
    impl rustls::server::ResolvesServerCert for One {
        fn resolve(
            &self,
            _: rustls::server::ClientHello<'_>,
        ) -> Option<Arc<rustls::sign::CertifiedKey>> {
            Some(self.0.clone())
        }
    }
    let der = CertificateDer::from_pem_slice(cert.cert_pem.as_bytes()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(key.key_pem.as_bytes()).unwrap();
    let key = rustls::crypto::aws_lc_rs::sign::any_supported_type(&key).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let one = One(Arc::new(rustls::sign::CertifiedKey::new(vec![der], key)));
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(one));
    Arc::new(cfg)
}

/// Reads what a stranger at the direct address is sent.
async fn stranger(tls: Arc<rustls::ServerConfig>) -> (u16, Arc<AtomicUsize>) {
    use tokio::io::AsyncReadExt;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let read = Arc::new(AtomicUsize::new(0));
    let count = read.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = l.accept().await {
            let (tls, count) = (tls.clone(), count.clone());
            tokio::spawn(async move {
                let ends = tokio_rustls::TlsAcceptor::from(tls);
                if let Ok(mut s) = ends.accept(tcp).await {
                    let mut buf = [0u8; 1024];
                    while let Ok(n @ 1..) = s.read(&mut buf).await {
                        count.fetch_add(n, Ordering::SeqCst);
                    }
                }
            });
        }
    });
    (port, read)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stranger_at_the_address_gets_nothing() {
    let net = Net::start(|_, _| None).await;
    let token = net.token("mini");
    let http = net.http("mini", &token);
    let route = http.route().unwrap();
    // Another key, whatever its certificate says of itself; and the server's certificate, which
    // anyone can have, without its key.
    let other = net.ca.leaf(&["localhost", "127.0.0.1"]);
    let own = tls::load_or_create(&net.dir.path().join("tls"), None).unwrap();
    let (one, read_one) = stranger(tls::server_config(&other).unwrap()).await;
    let (two, read_two) = stranger(copied(&own, &other)).await;
    for port in [one, two] {
        route.learn(Some(&DirectPath {
            addrs: vec![format!("127.0.0.1:{port}")],
            cert: net.fingerprint.clone(),
            on: true,
        }));
        assert_eq!(net.call(&http, &token).await.unwrap(), 200);
        assert_eq!(route.direct_now().await, None);
        assert!(route.connect(([127, 0, 0, 1], port).into()).await.is_err());
        // Not even when it is taken for the direct path.
        {
            let mut st = lock(&route.state);
            st.now = Now::Direct(([127, 0, 0, 1], port).into(), Instant::now());
        }
        assert_eq!(net.call(&http, &token).await.unwrap(), 200);
    }
    assert!([read_one, read_two]
        .iter()
        .all(|r| r.load(Ordering::SeqCst) == 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_name_teaches_and_a_refused_token_forgets() {
    let net = Net::start(direct_on).await;
    let token = net.token("mini");
    let http = net.http("mini", &token);
    let route = http.route().unwrap().clone();
    // An old copy of the server: the same certificate, but it never heard of this machine.
    let dir = tempfile::tempdir().unwrap();
    let own = tls::load_or_create(&net.dir.path().join("tls"), None).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let copy = l.local_addr().unwrap().port();
    let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
    let state = FleetState::new(auth, Settings::default());
    let router = crate::fleet::server::router(state);
    let tls = tls::server_config(&own).unwrap();
    let old = tokio::spawn(crate::fleet::server::serve(l, tls, router));
    route.learn(Some(&DirectPath {
        addrs: vec![format!("127.0.0.1:{copy}")],
        cert: net.fingerprint.clone(),
        on: true,
    }));
    let there = SocketAddr::from(([127, 0, 0, 1], copy));
    assert_eq!(route.direct_now().await, Some(there));
    // Its refusal is not the answer: the name's is, and the copy is forgotten.
    assert_eq!(net.call(&http, &token).await.unwrap(), 200);
    assert!(!route.offered() && !route.file.exists());
    old.abort();
    // Asked by the name even while the direct path works; the answer replaces what is known.
    route.learn(Some(&DirectPath {
        addrs: vec![format!("127.0.0.1:{}", net.near.port), "127.0.0.1:1".into()],
        cert: net.fingerprint.clone(),
        on: true,
    }));
    assert!(route.direct_now().await.is_some());
    let public = net.public.carried();
    assert!(http.ask(&net.url(), &token).await);
    assert!(net.public.carried() > public);
    let near = SocketAddr::from(([127, 0, 0, 1], net.near.port));
    assert_eq!(lock(&route.state).known.as_ref().unwrap().addrs, [near]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_401_of_the_pool_is_an_answer() {
    let net = Net::start(direct_on).await;
    let token = net.token("mini");
    let http = net.http("mini", &token);
    assert!(http.ask(&net.url(), &token).await);
    assert!(http.route().unwrap().direct_now().await.is_some());
    let r = http
        .post(format!("{}/fleet/v1/inference/v1/messages", net.url()))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&token)
        .body("refuse")
        .send()
        .await
        .unwrap();
    assert_eq!(
        (r.status().as_u16(), ASKED.load(Ordering::SeqCst)),
        (401, 1)
    );
    assert!(http.route().unwrap().offered());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_path_that_stalls_under_requests_is_given_up() {
    let net = Net::start(direct_on).await;
    let token = net.token("mini");
    let http = net.http("mini", &token);
    assert!(http.ask(&net.url(), &token).await);
    assert!(http.route().unwrap().direct_now().await.is_some());
    net.near.set(Way::Narrow);
    // `5` events, in a body of 100 KB.
    let body = format!("{}5", "0".repeat(100_000));
    let mut answers = Vec::new();
    for _ in 0..3 {
        let sent = http
            .post(format!("{}/fleet/v1/inference/v1/messages", net.url()))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&token)
            .body(body.clone())
            .send()
            .await;
        answers.push(sent.is_ok());
    }
    // The first may be this machine leaving the network; the second time it is the path.
    assert_eq!(answers, [false, false, true]);
}

/// The server is only slow: the connection is a good one, and the name may not even lead anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_runs_out_of_its_own_time_is_no_break_of_the_direct_path() {
    let net = Net::start(direct_on).await;
    let token = net.token("mini");
    let http = net.http("mini", &token);
    assert!(http.ask(&net.url(), &token).await);
    assert!(http.route().unwrap().direct_now().await.is_some());
    net.public.set(Way::Cut);
    for _ in 0..3 {
        let sent = http
            .post(format!("{}/fleet/v1/inference/v1/messages", net.url()))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&token)
            .timeout(Duration::from_millis(600))
            .body("think")
            .send()
            .await;
        let e = sent.expect_err("answered in time");
        assert!(e.is_timeout() && !e.is_connect(), "{e:?}");
    }
    let now = lock(&http.route().unwrap().state).now;
    assert!(matches!(now, Now::Direct(..)));
}

#[test]
fn a_check_that_falls_due_as_the_program_ends_holds_nothing_up() {
    let d = tempfile::tempdir().unwrap();
    let cert = d.path().join("agent-server.pem");
    let route = Route::of("https://fleet.example.com", Trust::System, &cert, "t").unwrap();
    route.learn(Some(&DirectPath {
        addrs: vec!["127.0.0.1:9".into()],
        cert: "ab".repeat(32),
        on: true,
    }));
    // Settled once, so that the check below is due and nothing else changed.
    assert!(route.settled().is_none());
    lock(&route.state).now = Now::Public(Instant::now());
    // Asked as a runtime ends: it drops at once what is spawned then.
    struct AtTheEnd(Arc<Route>);
    impl Drop for AtTheEnd {
        fn drop(&mut self) {
            assert!(matches!(self.0.settled(), Some(None)));
        }
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let end = AtTheEnd(route.clone());
    rt.spawn(async move {
        let _end = end;
        std::future::pending::<()>().await;
    });
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        rt.block_on(tokio::task::yield_now());
        drop(rt);
        let _ = done.send(());
    });
    ended
        .recv_timeout(Duration::from_secs(60))
        .expect("it hangs");
    assert!(!lock(&route.state).checking);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_server_or_one_with_it_off_is_reached_by_the_name() {
    let off: Says = |port, cert| {
        let cfg = FleetCfg {
            direct_addresses: vec![format!("127.0.0.1:{port}").parse().unwrap()],
            ..FleetCfg::default()
        };
        Some(Direct::new(&cfg, cert))
    };
    for says in [|_: u16, _: &str| None, off] {
        let net = Net::start(says).await;
        let token = net.token("mini");
        let http = net.http("mini", &token);
        // Heard when it still had one.
        http.route().unwrap().learn(Some(&DirectPath {
            addrs: vec![format!("127.0.0.1:{}", net.near.port)],
            cert: net.fingerprint.clone(),
            on: true,
        }));
        assert!(http.ask(&net.url(), &token).await);
        assert_eq!(net.call(&http, &token).await.unwrap(), 200);
        assert_eq!(net.near.carried(), 0);
        assert!(!http.route().unwrap().offered());
    }
}

#[test]
fn what_is_kept_is_one_machines_and_one_servers() {
    let d = tempfile::tempdir().unwrap();
    let cert = d.path().join("agent-server.pem");
    let own = tls::load_or_create(&d.path().join("tls"), None).unwrap();
    std::fs::write(&cert, &own.cert_pem).unwrap();
    let at = "https://fleet.example.com";
    let said = |cert: &str| DirectPath {
        addrs: vec!["[fd00::7]:3470".into()],
        cert: cert.into(),
        on: true,
    };
    let of = |server: &str, trust, token: &str| Route::of(server, trust, &cert, token).unwrap();
    let mini = of(at, Trust::System, "t1");
    mini.learn(Some(&said(&"ab".repeat(32))));
    assert!(mini.offered());
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(&mini.file).unwrap().permissions().mode()
    };
    assert_eq!(mode & 0o777, 0o600);
    assert!(!std::fs::read_to_string(&mini.file)
        .unwrap()
        .contains("t1\""));
    // Another process of the machine has it from the file; another server, a new token (joined
    // again) or a pin that differs do not.
    assert!(of("https://FLEET.example.com/", Trust::System, "t1").offered());
    assert!(!of("https://other.example.com", Trust::System, "t1").offered());
    assert!(!of(at, Trust::System, "t2").offered());
    let pinned = of(at, Trust::Pinned, "t1");
    assert!(!pinned.offered());
    pinned.learn(Some(&said(&"cd".repeat(32))));
    assert!(!pinned.offered(), "not the certificate it pinned");
    pinned.learn(Some(&said(&own.fingerprint)));
    assert!(pinned.offered());
    // A server that can't tell its address right now; one that has none any more; a new join.
    pinned.learn(Some(&DirectPath {
        addrs: vec![],
        ..said(&own.fingerprint)
    }));
    assert!(pinned.offered());
    pinned.learn(None);
    assert!(!pinned.offered() && !pinned.file.exists());
    mini.learn(Some(&said(&own.fingerprint)));
    forget(&cert);
    assert!(!mini.offered());
}

#[test]
fn only_addresses_inside_a_network_are_taken() {
    let known = |addrs: &[&str]| {
        Known::of(&DirectPath {
            addrs: addrs.iter().map(|a| (*a).to_owned()).collect(),
            cert: "AB".repeat(32),
            on: true,
        })
        .map(|k| k.addrs.len())
    };
    assert_eq!(known(&["[fd00::7]:3470", "[fd00::7]:3470"]), Some(1));
    for odd in [
        "203.0.113.7:3470",
        "fleet.example.com:3470",
        "0.0.0.0:3470",
        "169.254.1.1:80",
        "[fe80::1]:3470",
        "[fd00::7]:0",
        "[2001:db8::7]:3470",
    ] {
        assert_eq!(known(&[odd]), None, "{odd}");
    }
    let many: Vec<String> = (1..20).map(|i| format!("[fd00::{i}]:3470")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(known(&many), Some(MAX_ADDRS));
    assert!(is_lan("fd00::7".parse().unwrap()));
    assert!(!is_lan("fd7a:115c:a1e0::7".parse().unwrap()));
    assert!(!is_lan("203.0.113.7".parse().unwrap()));
}

#[test]
fn a_name_leads_out_when_nothing_it_gives_is_inside() {
    for (gives, out) in [
        (&["203.0.113.7"][..], true),
        (&["203.0.113.7", "2001:db8::7"], true),
        (&["::ffff:203.0.113.7"], true),
        // A network's own address among them, a VPN's, this host: no detour.
        (&["203.0.113.7", "fd00::7"], false),
        (&["fd7a:115c:a1e0::7"], false),
        (&["127.0.0.1"], false),
        (&[], false),
    ] {
        let ips: Vec<IpAddr> = gives.iter().map(|a| a.parse().unwrap()).collect();
        assert_eq!(leads_out(&ips), out, "{gives:?}");
    }
}

#[tokio::test]
async fn a_path_that_keeps_breaking_is_left_alone_for_longer() {
    let d = tempfile::tempdir().unwrap();
    let cert = d.path().join("agent-server.pem");
    let route = Route::of("https://fleet.example.com", Trust::System, &cert, "t").unwrap();
    let at = SocketAddr::from(([127, 0, 0, 1], 9));
    let breaks = |silent: bool| {
        let mut st = lock(&route.state);
        st.now = Now::Direct(at, Instant::now());
        let via = Via {
            route: route.clone(),
            at,
            epoch: st.epoch,
        };
        drop(st);
        via.broke(silent);
        // The others that were under way say the same, and it counts once.
        via.broke(silent);
        match lock(&route.state).now {
            Now::Unknown => 0.0,
            Now::Public(until) => until
                .saturating_duration_since(Instant::now())
                .as_secs_f64(),
            _ => panic!("still direct"),
        }
    };
    assert!(breaks(true) < 0.1);
    let (second, third) = (breaks(false), breaks(true));
    assert!((10.0..=15.0).contains(&second), "{second}");
    assert!((25.0..=30.0).contains(&third), "{third}");
    for _ in 0..12 {
        breaks(false);
    }
    assert!(breaks(false) <= 600.0);
}

#[tokio::test]
async fn why_there_is_no_answer_is_said_in_plain_words() {
    use anyhow::Context;
    let ask = |port: u16| async move {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let sent = http.get(format!("http://127.0.0.1:{port}/fleet/v1/x"));
        let sent = sent.timeout(Duration::from_millis(300)).send().await;
        in_words(&sent.context("reach the fleet server").unwrap_err())
    };
    // Nothing can listen on port 0.
    assert_eq!(ask(0).await, "the fleet server can't be reached");
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    assert_eq!(ask(port).await, "the fleet server didn't answer in time");
    let cut = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = cut.local_addr().unwrap().port();
    tokio::spawn(async move { while cut.accept().await.is_ok() {} });
    let said = ask(port).await;
    assert_eq!(said, "the connection to the fleet server broke off");
    // What is no transport error keeps its words.
    let own = anyhow::anyhow!("no such machine").context("rename it");
    assert_eq!(in_words(&own), "rename it: no such machine");
}

/// The server was reached, so nobody should look at the network; the same by either way to it.
#[tokio::test]
async fn a_certificate_that_is_not_trusted_is_named_and_so_is_a_stream_that_gets_nowhere() {
    use crate::fleet::tunnel::client::Dialer;
    use anyhow::Context;
    let (ca, dir) = (TestCa::new(), tempfile::tempdir().unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cfg = crate::fleet::tls::server_config(&ca.leaf(&["localhost"])).unwrap();
    tokio::spawn(crate::fleet::server::serve(listener, cfg, Router::new()));
    let other = dir.path().join("other.pem");
    std::fs::write(&other, &ca.leaf(&["localhost"]).cert_pem).unwrap();
    let pem = std::fs::read_to_string(&other).unwrap();
    let wrong = "the fleet server's certificate isn't one that this machine trusts";

    let http = crate::fleet::tls::pinned_client(&pem).unwrap();
    let sent = http.get(format!("https://localhost:{port}/x")).send().await;
    let e = sent.context("reach the fleet server").unwrap_err();
    assert_eq!(in_words(&e), wrong, "{e:#}");

    let dial = |port: u16| {
        let url = format!("https://localhost:{port}");
        let d = Dialer::new(&url, Trust::Pinned, &other, "token").unwrap();
        async move { in_words(&d.dial("/x").await.err().unwrap()) }
    };
    assert_eq!(dial(port).await, wrong);
    assert_eq!(dial(0).await, "the fleet server can't be reached");
}

/// What comes after TLS fails in plain words too: a proxy's page, a connection cut in the middle of the
/// upgrade. What the server itself says stays as it is.
#[tokio::test]
async fn a_stream_that_is_not_upgraded_says_why_in_plain_words() {
    use crate::fleet::tunnel::client::Dialer;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (ca, dir) = (TestCa::new(), tempfile::tempdir().unwrap());
    let leaf = ca.leaf(&["localhost"]);
    let pem = dir.path().join("cert.pem");
    std::fs::write(&pem, &ca.pem).unwrap();
    let cfg = crate::fleet::tls::server_config(&leaf).unwrap();
    for (answer, want) in [
        (
            "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 27\r\n\r\n<html><h1>Bad</h1></html>\r\n",
            "the fleet server didn't answer: what stands before it says 502 Bad Gateway",
        ),
        (
            "HTTP/1.1 409 Conflict\r\ncontent-length: 29\r\n\r\n{\"error\": \"mini is offline\"}\n",
            "mini is offline",
        ),
        ("", "the connection to the fleet server broke off"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let tls = tokio_rustls::TlsAcceptor::from(cfg.clone());
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let Ok(mut s) = tls.accept(tcp).await else {
                    continue;
                };
                let mut asked = Vec::new();
                let mut buf = [0u8; 1024];
                while !asked.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf).await {
                        Ok(n) if n > 0 => asked.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let _ = s.write_all(answer.as_bytes()).await;
                let _ = s.shutdown().await;
            }
        });
        let url = format!("https://localhost:{port}");
        let d = Dialer::new(&url, Trust::Pinned, &pem, "token").unwrap();
        let e = d.dial("/x").await.err().unwrap();
        assert_eq!(in_words(&e), want, "{e:#}");
    }
}
