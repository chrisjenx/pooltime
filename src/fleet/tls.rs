//! The fleet server's self-signed certificate and how clients come to trust exactly that one.
//!
//! The server persists `tls/cert.pem` and `tls/key.pem` (key 0600, directory 0700). A join code
//! carries the certificate's SHA-256 fingerprint; `join_trust` fetches the certificate without
//! any trust, checks it against that fingerprint and returns the PEM the client then pins.
//!
//! A server behind a TLS-terminating reverse proxy presents the proxy's public certificate
//! instead; its join codes say [`Trust::System`], and clients then verify the system trust store
//! and the host name like any HTTPS client ([`system_client`]).

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context};
use base64::Engine;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{aws_lc_rs, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, ServerConfig, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::fsutil;

/// The provider reqwest's rustls also uses, so no second crypto library is built.
fn provider() -> Arc<CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}

pub struct TlsMaterial {
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: String,
}

/// Lowercase hex SHA-256 of a DER certificate.
pub fn fingerprint(der: &[u8]) -> String {
    hex::encode(Sha256::digest(der))
}

/// curl's `--pinnedpubkey` for this certificate's key: `sha256//` and the base64 SHA-256 of its
/// SubjectPublicKeyInfo. Lets `curl -k` trust exactly this self-signed server.
pub fn spki_pin(m: &TlsMaterial) -> anyhow::Result<String> {
    use rcgen::PublicKeyData;
    let key = rcgen::KeyPair::from_pem(&m.key_pem).context("parse the key PEM")?;
    Ok(format!(
        "sha256//{}",
        base64::engine::general_purpose::STANDARD
            .encode(Sha256::digest(key.subject_public_key_info()))
    ))
}

pub fn der_to_pem(der: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

fn cert_der(pem: &str) -> anyhow::Result<CertificateDer<'static>> {
    CertificateDer::from_pem_slice(pem.as_bytes()).context("parse certificate PEM")
}

/// [`fsutil::create_private_dir`], naming `dir` on failure.
pub fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    fsutil::create_private_dir(dir).with_context(|| format!("create {}", dir.display()))
}

/// Load the server certificate from `dir`, generating it when absent. `advertise` is the full
/// list of extra hosts/IPs for the certificate's names: `Some` replaces the persisted list
/// (regenerating the certificate when it changed), `None` keeps whatever was persisted.
pub fn load_or_create(dir: &Path, advertise: Option<&[String]>) -> anyhow::Result<TlsMaterial> {
    create_private_dir(dir)?;
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let list_path = dir.join("advertise.json");
    let persisted: Option<Vec<String>> = std::fs::read(&list_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let wanted = match advertise {
        Some(a) => normalized(a),
        None => persisted.clone().unwrap_or_default(),
    };
    // The certificate's names are a set: a reordered list keeps the certificate, but the new order
    // is saved because the first entry is the join URL's default host.
    if let Some(p) = persisted.as_ref().filter(|p| same_set(p, &wanted)) {
        if let (Ok(cert_pem), Ok(key_pem)) = (
            std::fs::read_to_string(&cert_path),
            std::fs::read_to_string(&key_path),
        ) {
            if let Ok(der) = cert_der(&cert_pem) {
                if *p != wanted {
                    fsutil::atomic_write(&list_path, &serde_json::to_vec(&wanted)?, 0o600)?;
                }
                return Ok(TlsMaterial {
                    fingerprint: fingerprint(&der),
                    cert_pem,
                    key_pem,
                });
            }
        }
    }
    let (cert_pem, key_pem) = generate(&wanted)?;
    fsutil::atomic_write(&key_path, key_pem.as_bytes(), 0o600)?;
    fsutil::atomic_write(&cert_path, cert_pem.as_bytes(), 0o600)?;
    fsutil::atomic_write(&list_path, &serde_json::to_vec(&wanted)?, 0o600)?;
    let fingerprint = fingerprint(&cert_der(&cert_pem)?);
    Ok(TlsMaterial {
        cert_pem,
        key_pem,
        fingerprint,
    })
}

/// Trimmed, blanks dropped, duplicates dropped keeping the first: the order given is kept.
fn normalized(advertise: &[String]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for a in advertise.iter().map(|a| a.trim()).filter(|a| !a.is_empty()) {
        if !v.iter().any(|x| x == a) {
            v.push(a.to_string());
        }
    }
    v
}

fn same_set(a: &[String], b: &[String]) -> bool {
    use std::collections::BTreeSet;
    a.iter().collect::<BTreeSet<_>>() == b.iter().collect::<BTreeSet<_>>()
}

fn generate(advertise: &[String]) -> anyhow::Result<(String, String)> {
    let mut names = vec!["127.0.0.1".to_string(), "localhost".to_string()];
    for a in advertise {
        if !names.contains(a) {
            names.push(a.clone());
        }
    }
    let key = rcgen::KeyPair::generate().context("generate key")?;
    let mut params = rcgen::CertificateParams::new(names).context("certificate names")?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "pooltime fleet");
    let cert = params.self_signed(&key).context("self-sign certificate")?;
    Ok((cert.pem(), key.serialize_pem()))
}

pub fn server_config(m: &TlsMaterial) -> anyhow::Result<Arc<ServerConfig>> {
    let cert = cert_der(&m.cert_pem)?;
    let key = PrivateKeyDer::from_pem_slice(m.key_pem.as_bytes()).context("parse key PEM")?;
    let mut cfg = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

/// How an agent or view trusts its server, saved in `agent.toml` / `view.toml` at join time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    /// Only the certificate saved at join time (the server's own self-signed one).
    #[default]
    Pinned,
    /// The system trust store and the URL's host name (a server behind a reverse proxy with a
    /// public certificate).
    System,
}

impl Trust {
    pub fn is_pinned(&self) -> bool {
        *self == Trust::Pinned
    }
}

/// The settings of the HTTP client that reaches a joined server by its name: pinned to the
/// certificate at `cert`, or the system trust store. [`super::route::Http`] is that client.
pub fn client_builder_for(trust: Trust, cert: &Path) -> anyhow::Result<reqwest::ClientBuilder> {
    match trust {
        Trust::Pinned => {
            let pem = std::fs::read_to_string(cert)
                .with_context(|| format!("read {}", cert.display()))?;
            pinned_builder(&pem)
        }
        Trust::System => system_builder(&[]),
    }
}

/// A client that verifies the server against the system trust store and checks its host name,
/// over HTTPS only.
pub fn system_client() -> anyhow::Result<reqwest::Client> {
    system_client_with_roots(&[])
}

/// [`system_client`], also trusting the CA certificates in `extra_pems` (tests use a throwaway
/// CA, so no real network or system store is involved).
pub fn system_client_with_roots(extra_pems: &[&str]) -> anyhow::Result<reqwest::Client> {
    system_builder(extra_pems)?.build().context("build client")
}

fn system_builder(extra_pems: &[&str]) -> anyhow::Result<reqwest::ClientBuilder> {
    let mut b = reqwest::Client::builder()
        .https_only(true)
        // A redirect would replay the request (a join's one-time secret, a bearer token) to
        // whatever host it names; the fleet API never redirects.
        .redirect(reqwest::redirect::Policy::none());
    if !extra_pems.is_empty() {
        let certs = extra_pems
            .iter()
            .map(|p| reqwest::Certificate::from_pem(p.as_bytes()))
            .collect::<Result<Vec<_>, _>>()
            .context("parse CA certificate")?;
        b = b.tls_certs_merge(certs);
    }
    Ok(b)
}

/// A client that trusts only `pem` (no system roots).
pub fn pinned_client(pem: &str) -> anyhow::Result<reqwest::Client> {
    pinned_builder(pem)?.build().context("build client")
}

fn pinned_builder(pem: &str) -> anyhow::Result<reqwest::ClientBuilder> {
    let cert =
        reqwest::Certificate::from_pem(pem.as_bytes()).context("parse pinned certificate")?;
    Ok(reqwest::Client::builder()
        .tls_certs_only([cert])
        .redirect(reqwest::redirect::Policy::none()))
}

/// The TLS settings of [`client_builder_for`] for a connection made without reqwest (a port tunnel's
/// websocket): only the pinned certificate at `cert`, or the system trust store, with the host
/// name checked either way. Speaks HTTP/1.1 only (websockets upgrade from it).
pub fn rustls_client_for(trust: Trust, cert: &Path) -> anyhow::Result<Arc<ClientConfig>> {
    let builder =
        ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions()?;
    let mut cfg = match trust {
        Trust::Pinned => {
            let pem = std::fs::read_to_string(cert)
                .with_context(|| format!("read {}", cert.display()))?;
            let mut roots = rustls::RootCertStore::empty();
            roots
                .add(cert_der(&pem)?)
                .context("pinned certificate not usable as a trust anchor")?;
            builder.with_root_certificates(roots).with_no_client_auth()
        }
        Trust::System => {
            use rustls_platform_verifier::BuilderVerifierExt;
            builder
                .with_platform_verifier()
                .context("system trust store")?
                .with_no_client_auth()
        }
    };
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

/// The fingerprint of the certificate in `pem`.
pub fn pem_fingerprint(pem: &str) -> anyhow::Result<String> {
    Ok(fingerprint(&cert_der(pem)?))
}

/// Accepts one certificate only, by its fingerprint, and has the server prove that it holds its
/// key. The name and the system's authorities don't come into it.
struct ExactCert {
    /// The fingerprint wanted now; `None`: nothing is accepted.
    want: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    provider: Arc<CryptoProvider>,
}

impl std::fmt::Debug for ExactCert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExactCert")
    }
}

impl ServerCertVerifier for ExactCert {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if (self.want)().is_some_and(|w| w == fingerprint(cert)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algs = &self.provider.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, cert, dss, algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algs = &self.provider.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, cert, dss, algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// TLS that takes only a server with the certificate whose fingerprint `want` gives at that
/// moment. TLS 1.3 only (the certificate isn't shown to who listens in), no server name sent (a
/// stranger at the address learns nothing), and no resumption, so every connection checks it.
pub fn exact_client(
    want: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    alpn: &[&[u8]],
) -> anyhow::Result<ClientConfig> {
    let provider = provider();
    let mut cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(ExactCert { want, provider }))
        .with_no_client_auth();
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    cfg.enable_sni = false;
    cfg.resumption = rustls::client::Resumption::disabled();
    Ok(cfg)
}

/// Accepts any certificate; only `fetch_server_cert` uses it, to read the certificate it will
/// then compare with the pinned fingerprint. Nothing is sent over that connection.
#[derive(Debug)]
struct AcceptAny(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The DER certificate `url`'s server presents, read from a handshake that trusts nothing.
pub async fn fetch_server_cert(url: &str) -> anyhow::Result<Vec<u8>> {
    let url = reqwest::Url::parse(url).context("invalid server URL")?;
    if url.scheme() != "https" {
        bail!("fleet server URL must be https");
    }
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("server URL has no host"))?;
    let port = url.port_or_known_default().unwrap_or(443);
    let name = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => ServerName::IpAddress(ip.into()),
        Err(_) => ServerName::try_from(host.to_string())?,
    };
    let provider = provider();
    let cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
        .with_no_client_auth();
    let tcp = TcpStream::connect((host.trim_matches(['[', ']']), port))
        .await
        .with_context(|| format!("connect to {host}:{port}"))?;
    let tls = TlsConnector::from(Arc::new(cfg))
        .connect(name, tcp)
        .await
        .context("TLS handshake")?;
    let (_, conn) = tls.get_ref();
    let cert = conn
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or_else(|| anyhow!("server presented no certificate"))?;
    Ok(cert.as_ref().to_vec())
}

/// Join-time trust: fetch the server's certificate and return its PEM only if its fingerprint is
/// the one from the join code.
pub async fn join_trust(url: &str, expected_fingerprint: &str) -> anyhow::Result<String> {
    let der = fetch_server_cert(url).await?;
    check_fingerprint(&der, expected_fingerprint)?;
    Ok(der_to_pem(&der))
}

pub fn check_fingerprint(der: &[u8], expected: &str) -> anyhow::Result<()> {
    let actual = fingerprint(der);
    if actual.eq_ignore_ascii_case(expected.trim()) {
        Ok(())
    } else {
        bail!("server certificate fingerprint {actual} does not match the join code ({expected}); refusing to trust it")
    }
}

/// A throwaway certificate authority and the leaf certificates it signs, standing in for a
/// public CA in tests (nothing touches the system trust store or the network).
#[cfg(test)]
pub(crate) mod test_ca {
    use super::TlsMaterial;

    pub struct TestCa {
        pub pem: String,
        params: rcgen::CertificateParams,
        key: rcgen::KeyPair,
    }

    fn validity(p: &mut rcgen::CertificateParams) {
        // Short-lived, like a real CA's: some platform verifiers refuse very long validity.
        let now = time::OffsetDateTime::now_utc();
        p.not_before = now - time::Duration::days(1);
        p.not_after = now + time::Duration::days(30);
    }

    impl TestCa {
        pub fn new() -> TestCa {
            let key = rcgen::KeyPair::generate().unwrap();
            let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, "pooltime test CA");
            params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            params.key_usages = vec![
                rcgen::KeyUsagePurpose::KeyCertSign,
                rcgen::KeyUsagePurpose::CrlSign,
                rcgen::KeyUsagePurpose::DigitalSignature,
            ];
            validity(&mut params);
            let pem = params.self_signed(&key).unwrap().pem();
            TestCa { pem, params, key }
        }

        /// A server certificate for `names`, signed by this CA.
        pub fn leaf(&self, names: &[&str]) -> TlsMaterial {
            let key = rcgen::KeyPair::generate().unwrap();
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            let mut params = rcgen::CertificateParams::new(names).unwrap();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, "fleet.example.com");
            params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
            params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
            validity(&mut params);
            let issuer = rcgen::Issuer::from_params(&self.params, &self.key);
            let cert = params.signed_by(&key, &issuer).unwrap();
            TlsMaterial {
                fingerprint: super::fingerprint(cert.der()),
                cert_pem: cert.pem(),
                key_pem: key.serialize_pem(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::TlsAcceptor;

    /// Every TLS connection pooltime makes or serves (reqwest falls back to this same provider)
    /// offers the hybrid post-quantum key exchange first (rustls' `prefer-post-quantum`).
    #[test]
    fn tls_key_exchange_leads_with_hybrid_post_quantum() {
        assert_eq!(
            provider().kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }

    async fn tls_echo(m: &TlsMaterial) -> u16 {
        let acceptor = TlsAcceptor::from(server_config(m).unwrap());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((s, _)) = l.accept().await else { return };
                let a = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut t) = a.accept(s).await {
                        let mut b = [0u8; 1];
                        if t.read_exact(&mut b).await.is_ok() {
                            let _ = t.write_all(b"ok").await;
                        }
                    }
                });
            }
        });
        port
    }

    #[test]
    fn persists_cert_with_private_modes_and_regenerates_on_advertise_change() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("tls");
        let a = load_or_create(&dir, None).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("key.pem")), 0o600);
        assert_eq!(
            load_or_create(&dir, None).unwrap().fingerprint,
            a.fingerprint
        );
        let b = load_or_create(&dir, Some(&["mini.local".into(), "10.0.0.5".into()])).unwrap();
        assert_ne!(b.fingerprint, a.fingerprint);
        assert_eq!(
            load_or_create(&dir, None).unwrap().fingerprint,
            b.fingerprint
        );
        let same = load_or_create(&dir, Some(&["10.0.0.5".into(), "mini.local".into()])).unwrap();
        assert_eq!(same.fingerprint, b.fingerprint);
        let saved: Vec<String> =
            serde_json::from_slice(&std::fs::read(dir.join("advertise.json")).unwrap()).unwrap();
        assert_eq!(saved, ["10.0.0.5", "mini.local"]);
    }

    #[test]
    fn normalized_keeps_the_given_order() {
        let v = normalized(&[" b ".into(), "a".into(), "".into(), "b".into()]);
        assert_eq!(v, ["b", "a"]);
    }

    #[tokio::test]
    async fn join_trust_accepts_matching_and_refuses_mismatched_fingerprint() {
        let d = tempfile::tempdir().unwrap();
        let m = load_or_create(d.path(), None).unwrap();
        let port = tls_echo(&m).await;
        let url = format!("https://127.0.0.1:{port}");
        let pem = join_trust(&url, &m.fingerprint).await.unwrap();
        assert_eq!(cert_der(&pem).unwrap(), cert_der(&m.cert_pem).unwrap());
        let err = join_trust(&url, &"0".repeat(64)).await.unwrap_err();
        assert!(err.to_string().contains("does not match"), "{err}");
    }

    /// Whether a GET to `url` got through the TLS handshake: the echo server speaks no HTTP, so
    /// success or a protocol error means yes, a certificate error means no.
    async fn handshake_ok(client: &reqwest::Client, url: &str) -> bool {
        match client.get(url).send().await {
            Ok(_) => true,
            Err(e) => {
                let text = format!("{e:?}").to_lowercase();
                !(text.contains("certificate")
                    || text.contains("invalid peer")
                    || text.contains("unknownissuer")
                    || text.contains("notvalidforname"))
            }
        }
    }

    #[tokio::test]
    async fn system_trust_checks_the_ca_chain_and_the_host_name() {
        let ca = test_ca::TestCa::new();
        let other_ca = test_ca::TestCa::new();
        let leaf = ca.leaf(&["localhost"]);
        let port = tls_echo(&leaf).await;
        let by_name = format!("https://localhost:{port}/");
        let by_ip = format!("https://127.0.0.1:{port}/");
        let trusting = system_client_with_roots(&[&ca.pem]).unwrap();
        assert!(
            handshake_ok(&trusting, &by_name).await,
            "CA-signed, right name"
        );
        // The certificate names `localhost` only: the host name is checked.
        assert!(
            !handshake_ok(&trusting, &by_ip).await,
            "wrong name accepted"
        );
        // A CA the client doesn't trust (not in the system store either) is refused.
        let wrong_ca = system_client_with_roots(&[&other_ca.pem]).unwrap();
        assert!(
            !handshake_ok(&wrong_ca, &by_name).await,
            "untrusted CA accepted"
        );
        assert!(!handshake_ok(&system_client().unwrap(), &by_name).await);
        // The server's own self-signed certificate is not trusted by system trust.
        let d = tempfile::tempdir().unwrap();
        let own = load_or_create(d.path(), None).unwrap();
        let own_port = tls_echo(&own).await;
        let own_url = format!("https://localhost:{own_port}/");
        assert!(
            !handshake_ok(&trusting, &own_url).await,
            "self-signed accepted"
        );
        // Plain http is refused outright.
        assert!(trusting.get("http://localhost:1/").send().await.is_err());
    }

    #[tokio::test]
    async fn the_client_has_the_trust_the_trust_the_config_names() {
        let d = tempfile::tempdir().unwrap();
        // Pinned: reads the saved certificate, the server's own self-signed one.
        let own = load_or_create(&d.path().join("tls"), None).unwrap();
        let own_url = format!("https://localhost:{}/", tls_echo(&own).await);
        let cert = d.path().join("server.pem");
        std::fs::write(&cert, &own.cert_pem).unwrap();
        assert!(
            handshake_ok(
                &client_builder_for(Trust::Pinned, &cert)
                    .unwrap()
                    .build()
                    .unwrap(),
                &own_url
            )
            .await
        );
        // System trust ignores that file and refuses the self-signed certificate.
        assert!(
            !handshake_ok(
                &client_builder_for(Trust::System, &cert)
                    .unwrap()
                    .build()
                    .unwrap(),
                &own_url
            )
            .await
        );
        // A missing certificate file is an error under pinned trust, ignored under system trust.
        let missing = d.path().join("none.pem");
        assert!(client_builder_for(Trust::Pinned, &missing).is_err());
        assert!(client_builder_for(Trust::System, &missing).is_ok());
    }

    /// An HTTPS server presenting `m` that answers everything with a 307 to `to`, and one at `to`
    /// counting the requests that reach it.
    async fn redirecting_pair(
        m: &TlsMaterial,
        host: &str,
    ) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let target = axum::Router::new().fallback(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            async { "reached" }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = format!(
            "https://{host}:{}/fleet/v1/join",
            l.local_addr().unwrap().port()
        );
        tokio::spawn(crate::fleet::server::serve(
            l,
            server_config(m).unwrap(),
            target,
        ));
        let loc = to.clone();
        let redirect = axum::Router::new().fallback(move || {
            let loc = loc.clone();
            async move {
                (
                    axum::http::StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, loc)],
                )
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let from = format!(
            "https://{host}:{}/fleet/v1/join",
            l.local_addr().unwrap().port()
        );
        tokio::spawn(crate::fleet::server::serve(
            l,
            server_config(m).unwrap(),
            redirect,
        ));
        (from, hits)
    }

    #[tokio::test]
    async fn fleet_clients_never_follow_redirects() {
        use std::sync::atomic::Ordering;
        // System trust: both hosts carry valid certificates, so a followed 307 would replay the
        // body (a join's secret) to the second one.
        let ca = test_ca::TestCa::new();
        let (from, hits) = redirecting_pair(&ca.leaf(&["localhost"]), "localhost").await;
        let client = system_client_with_roots(&[&ca.pem]).unwrap();
        let resp = client.post(&from).body("secret").send().await.unwrap();
        assert_eq!(resp.status(), 307);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "redirect followed");
        // Pinned: the same certificate on both, so only the policy stops it.
        let d = tempfile::tempdir().unwrap();
        let own = load_or_create(d.path(), None).unwrap();
        let (from, hits) = redirecting_pair(&own, "127.0.0.1").await;
        let resp = pinned_client(&own.cert_pem)
            .unwrap()
            .post(&from)
            .body("secret")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 307);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "redirect followed");
    }

    #[test]
    fn trust_serializes_as_snake_case_and_defaults_to_pinned() {
        #[derive(Serialize, Deserialize)]
        struct C {
            #[serde(default, skip_serializing_if = "Trust::is_pinned")]
            trust: Trust,
        }
        assert_eq!(
            toml::to_string(&C {
                trust: Trust::Pinned
            })
            .unwrap(),
            ""
        );
        assert_eq!(
            toml::to_string(&C {
                trust: Trust::System
            })
            .unwrap()
            .trim(),
            r#"trust = "system""#
        );
        let c: C = toml::from_str("").unwrap();
        assert_eq!(c.trust, Trust::Pinned);
        assert!(toml::from_str::<C>(r#"trust = "nope""#).is_err());
    }

    #[tokio::test]
    async fn pinned_client_trusts_only_the_stored_certificate() {
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        let a = load_or_create(d1.path(), None).unwrap();
        let b = load_or_create(d2.path(), None).unwrap();
        let port = tls_echo(&a).await;
        let url = format!("https://127.0.0.1:{port}/");
        let wrong = pinned_client(&b.cert_pem).unwrap();
        assert!(wrong.get(&url).send().await.is_err());
        let good = pinned_client(&a.cert_pem).unwrap();
        // The echo server speaks no HTTP: a completed handshake is what matters, so any
        // error must be a protocol one, not a certificate one.
        if let Err(e) = good.get(&url).send().await {
            let text = format!("{e:?}");
            assert!(!text.to_lowercase().contains("certificate"), "{text}");
        }
    }
}
