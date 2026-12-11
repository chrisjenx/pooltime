//! The fleet server's self-signed certificate and how clients come to trust exactly that one.
//!
//! The server persists `tls/cert.pem` and `tls/key.pem` (key 0600, directory 0700). A join code
//! carries the certificate's SHA-256 fingerprint; `join_trust` fetches the certificate without
//! any trust, checks it against that fingerprint and returns the PEM the client then pins.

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

/// A client that trusts only `pem` (no system roots).
pub fn pinned_client(pem: &str) -> anyhow::Result<reqwest::Client> {
    let cert =
        reqwest::Certificate::from_pem(pem.as_bytes()).context("parse pinned certificate")?;
    reqwest::Client::builder()
        .tls_certs_only([cert])
        .build()
        .context("build client")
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::TlsAcceptor;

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
