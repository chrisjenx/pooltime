//! Signs a pooltime release's `SHA256SUMS`, for the release workflow.
//!
//! Every release is signed twice, with Ed25519 and with ML-DSA-65 (FIPS 204, post-quantum), and
//! pooltime installs a release only when both signatures check against the public keys built
//! into it (`packaging/release-keys/`). Either algorithm failing on its own can't get a forged
//! release installed: an attacker would have to break both.
//!
//! ```text
//! pooltime-release-sign keygen <private.pem> <public-dir>
//! pooltime-release-sign sign <file> <public-dir>      # keys in $POOLTIME_RELEASE_SIGNING_KEYS
//! pooltime-release-sign verify <file> <public-dir>
//! ```
//!
//! `sign` writes `<file>.ed25519.sig` and `<file>.mldsa65.sig` (raw signatures, as
//! `openssl pkeyutl -verify -rawin` takes them) and then checks them against the public keys in
//! `<public-dir>`, so a signing key that doesn't match the keys pooltime ships fails the release
//! instead of publishing signatures nothing accepts.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::signature::{
    Ed25519KeyPair, KeyPair, PqdsaKeyPair, UnparsedPublicKey, ED25519, ML_DSA_65, ML_DSA_65_SIGNING,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;

/// The environment variable the release workflow passes the private keys in (the PEM `keygen`
/// wrote).
const KEYS_ENV: &str = "POOLTIME_RELEASE_SIGNING_KEYS";
const ED25519_PUB: &str = "ed25519.pub.pem";
const MLDSA65_PUB: &str = "mldsa65.pub.pem";
const ED25519_SIG: &str = "ed25519.sig";
const MLDSA65_SIG: &str = "mldsa65.sig";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["keygen", private, public] => keygen(Path::new(private), Path::new(public)),
        ["sign", file, public] => sign(Path::new(file), Path::new(public)),
        ["verify", file, public] => verify(Path::new(file), Path::new(public)),
        _ => Err(
            "usage: pooltime-release-sign keygen <private.pem> <public-dir> | \
                  sign <file> <public-dir> | verify <file> <public-dir>"
                .to_owned(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pooltime-release-sign: {e}");
            ExitCode::FAILURE
        }
    }
}

fn pem(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).expect("base64 is ascii"));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// The DER of every `label` block in `text`, in order.
fn pem_blocks(text: &str, label: &str) -> Result<Vec<Vec<u8>>, String> {
    let (begin, end) = (
        format!("-----BEGIN {label}-----"),
        format!("-----END {label}-----"),
    );
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&begin) {
        let body = &rest[start + begin.len()..];
        let stop = body.find(&end).ok_or("a PEM block has no END line")?;
        let b64: String = body[..stop].split_whitespace().collect();
        out.push(STANDARD.decode(b64).map_err(|e| format!("bad PEM: {e}"))?);
        rest = &body[stop + end.len()..];
    }
    Ok(out)
}

fn write_new(path: &Path, body: &[u8], private: bool) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if private { 0o600 } else { 0o644 })
        .open(path)
        .map_err(|e| format!("creating {}: {e}", path.display()))?;
    f.write_all(body)
        .map_err(|e| format!("writing {}: {e}", path.display()))
}

fn keygen(private: &Path, public: &Path) -> Result<(), String> {
    let ed = Ed25519KeyPair::generate().map_err(|_| "generating the Ed25519 key failed")?;
    let ml = PqdsaKeyPair::generate(&ML_DSA_65_SIGNING)
        .map_err(|_| "generating the ML-DSA-65 key failed")?;
    let ed_pkcs8 = ed
        .to_pkcs8()
        .map_err(|_| "encoding the Ed25519 key failed")?;
    let ml_pkcs8 = ml
        .to_pkcs8v1()
        .map_err(|_| "encoding the ML-DSA-65 key failed")?;
    let ed_pub = ed
        .public_key()
        .as_der()
        .map_err(|_| "encoding the Ed25519 public key failed")?;
    let ml_pub = ml
        .public_key()
        .as_der()
        .map_err(|_| "encoding the ML-DSA-65 public key failed")?;
    // Public keys first: nothing private is written if the directory isn't writable.
    std::fs::create_dir_all(public).map_err(|e| format!("creating {}: {e}", public.display()))?;
    write_new(
        &public.join(ED25519_PUB),
        pem("PUBLIC KEY", ed_pub.as_ref()).as_bytes(),
        false,
    )?;
    write_new(
        &public.join(MLDSA65_PUB),
        pem("PUBLIC KEY", ml_pub.as_ref()).as_bytes(),
        false,
    )?;
    let both = pem("PRIVATE KEY", ed_pkcs8.as_ref()) + &pem("PRIVATE KEY", ml_pkcs8.as_ref());
    write_new(private, both.as_bytes(), true)?;
    Ok(())
}

/// The Ed25519 and ML-DSA-65 keys in the `keygen` PEM (two `PRIVATE KEY` blocks, either order).
fn signing_keys(text: &str) -> Result<(Ed25519KeyPair, PqdsaKeyPair), String> {
    let (mut ed, mut ml) = (None, None);
    for der in pem_blocks(text, "PRIVATE KEY")? {
        if let Ok(k) = Ed25519KeyPair::from_pkcs8(&der) {
            ed = Some(k);
        } else if let Ok(k) = PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, &der) {
            ml = Some(k);
        } else {
            return Err("a private key is neither Ed25519 nor ML-DSA-65".to_owned());
        }
    }
    match (ed, ml) {
        (Some(ed), Some(ml)) => Ok((ed, ml)),
        _ => Err("the signing keys need both an Ed25519 and an ML-DSA-65 private key".to_owned()),
    }
}

fn sig_path(file: &Path, ext: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

fn sign(file: &Path, public: &Path) -> Result<(), String> {
    let keys = std::env::var(KEYS_ENV).map_err(|_| format!("{KEYS_ENV} is not set"))?;
    let (ed, ml) = signing_keys(&keys)?;
    let msg = std::fs::read(file).map_err(|e| format!("reading {}: {e}", file.display()))?;
    let ed_sig = ed.sign(&msg);
    let mut ml_sig = vec![0u8; 8192];
    let n = ml
        .sign(&msg, &mut ml_sig)
        .map_err(|_| "ML-DSA-65 signing failed")?;
    ml_sig.truncate(n);
    std::fs::write(sig_path(file, ED25519_SIG), ed_sig.as_ref())
        .map_err(|e| format!("writing the Ed25519 signature: {e}"))?;
    std::fs::write(sig_path(file, MLDSA65_SIG), &ml_sig)
        .map_err(|e| format!("writing the ML-DSA-65 signature: {e}"))?;
    verify(file, public)
}

fn verify(file: &Path, public: &Path) -> Result<(), String> {
    let msg = std::fs::read(file).map_err(|e| format!("reading {}: {e}", file.display()))?;
    for (alg, pub_file, sig_ext, name) in [
        (
            &ED25519 as &dyn aws_lc_rs::signature::VerificationAlgorithm,
            ED25519_PUB,
            ED25519_SIG,
            "Ed25519",
        ),
        (&ML_DSA_65, MLDSA65_PUB, MLDSA65_SIG, "ML-DSA-65"),
    ] {
        let p = public.join(pub_file);
        let text =
            std::fs::read_to_string(&p).map_err(|e| format!("reading {}: {e}", p.display()))?;
        let der = pem_blocks(&text, "PUBLIC KEY")?
            .into_iter()
            .next()
            .ok_or_else(|| format!("{} holds no public key", p.display()))?;
        let s = sig_path(file, sig_ext);
        let sig = std::fs::read(&s).map_err(|e| format!("reading {}: {e}", s.display()))?;
        UnparsedPublicKey::new(alg, der)
            .verify(&msg, &sig)
            .map_err(|_| format!("the {name} signature does not match {}", p.display()))?;
        println!("{name} signature verified");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_from_keygen_sign_and_verify_and_a_changed_file_fails() {
        let dir = std::env::temp_dir().join(format!("prs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (private, public) = (dir.join("keys.pem"), dir.join("pub"));
        keygen(&private, &public).unwrap();
        let text = std::fs::read_to_string(&private).unwrap();
        let (ed, ml) = signing_keys(&text).unwrap();
        let file = dir.join("SHA256SUMS");
        std::fs::write(&file, b"abc  pooltime-1.0.0-x.tar.gz\n").unwrap();
        let mut ml_sig = vec![0u8; 8192];
        let n = ml
            .sign(&std::fs::read(&file).unwrap(), &mut ml_sig)
            .unwrap();
        std::fs::write(sig_path(&file, MLDSA65_SIG), &ml_sig[..n]).unwrap();
        std::fs::write(
            sig_path(&file, ED25519_SIG),
            ed.sign(&std::fs::read(&file).unwrap()).as_ref(),
        )
        .unwrap();
        verify(&file, &public).unwrap();
        std::fs::write(&file, b"abd  pooltime-1.0.0-x.tar.gz\n").unwrap();
        assert!(verify(&file, &public).is_err());
        // keygen never overwrites a key.
        assert!(keygen(&private, &dir.join("pub2")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
