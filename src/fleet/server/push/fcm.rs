//! Firebase Cloud Messaging over the HTTP v1 API, signed in with a service account: an RS256 JWT
//! exchanged for an OAuth access token (the JWT-bearer grant), cached until a minute before it
//! expires. Nothing here logs or returns tokens, keys or the service account's contents.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RsaKeyPair, RSA_PKCS1_SHA256};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

/// The OAuth scope that lets a service account send FCM messages.
pub const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
/// An access token is refreshed this long before it expires.
const TOKEN_SKEW: Duration = Duration::from_secs(60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);

/// The fields of a Firebase service account JSON that signing in needs. `Debug` shows only the
/// project.
#[derive(Clone, Deserialize)]
pub struct ServiceAccount {
    pub client_email: String,
    pub private_key: String,
    pub token_uri: String,
    pub project_id: String,
}

impl std::fmt::Debug for ServiceAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceAccount")
            .field("project_id", &self.project_id)
            .finish_non_exhaustive()
    }
}

/// Whether `path` can be read by its group or others (the service account holds a private key).
pub fn loose_permissions(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

impl ServiceAccount {
    /// Read the service account at `path`. Errors name the file and the problem, never its
    /// content.
    pub fn load(path: &Path) -> anyhow::Result<ServiceAccount> {
        if loose_permissions(path) {
            tracing::warn!(
                path = %path.display(),
                "the Firebase service account is readable by group or others; chmod 600 it"
            );
        }
        let bytes = std::fs::read(path)
            .with_context(|| format!("cannot read the service account {}", path.display()))?;
        let sa: ServiceAccount = serde_json::from_slice(&bytes).map_err(|_| {
            anyhow!(
                "{} is not a Firebase service account JSON (it needs client_email, private_key, \
                 token_uri and project_id)",
                path.display()
            )
        })?;
        for (field, v) in [
            ("client_email", &sa.client_email),
            ("token_uri", &sa.token_uri),
            ("project_id", &sa.project_id),
        ] {
            if v.trim().is_empty() {
                bail!(
                    "the service account {} has an empty {field}",
                    path.display()
                );
            }
        }
        Ok(sa)
    }
}

/// The DER of the first `-----BEGIN PRIVATE KEY-----` (PKCS#8) block in `pem`.
pub fn pkcs8_der(pem: &str) -> anyhow::Result<Vec<u8>> {
    const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
    const END: &str = "-----END PRIVATE KEY-----";
    let start = pem
        .find(BEGIN)
        .ok_or_else(|| anyhow!("private_key is not a PKCS#8 PEM key"))?
        + BEGIN.len();
    let len = pem[start..]
        .find(END)
        .ok_or_else(|| anyhow!("private_key is not a PKCS#8 PEM key"))?;
    let body: String = pem[start..start + len]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|_| anyhow!("private_key is not valid PEM"))
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The signed JWT a service account trades for an access token, issued at `iat` (Unix seconds).
pub fn jwt(sa: &ServiceAccount, key: &RsaKeyPair, iat: i64) -> anyhow::Result<String> {
    let header = b64url(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = json!({
        "iss": sa.client_email,
        "scope": SCOPE,
        "aud": sa.token_uri,
        "iat": iat,
        "exp": iat + 3600,
    });
    let signing_input = format!("{header}.{}", b64url(claims.to_string().as_bytes()));
    let mut sig = vec![0; key.public_modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signing_input.as_bytes(),
        &mut sig,
    )
    .map_err(|_| anyhow!("signing the service account JWT failed"))?;
    Ok(format!("{signing_input}.{}", b64url(&sig)))
}

/// What became of one message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// FCM says the device token is gone or invalid: forget it.
    Unregistered,
    /// Rate limited or FCM unavailable: wait (this long, when FCM said) before sending more.
    RetryLater(Option<Duration>),
    /// Anything else, in words without secrets.
    Failed(String),
}

/// A signed-in FCM sender for one Firebase project.
pub struct Fcm {
    http: reqwest::Client,
    sa: ServiceAccount,
    key: RsaKeyPair,
    endpoint: String,
    token: tokio::sync::Mutex<Option<(String, Instant)>>,
}

impl Fcm {
    /// A sender for the service account at `path`, sending to `endpoint` (the FCM base URL).
    pub fn load(path: &Path, endpoint: &str) -> anyhow::Result<Fcm> {
        let sa = ServiceAccount::load(path)?;
        let der = pkcs8_der(&sa.private_key)
            .with_context(|| format!("the service account {}", path.display()))?;
        let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| {
            anyhow!(
                "the service account {} has a private_key that is not an RSA key",
                path.display()
            )
        })?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(HTTP_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("http client")?;
        Ok(Fcm {
            http,
            sa,
            key,
            endpoint: endpoint.trim_end_matches('/').to_string(),
            token: tokio::sync::Mutex::new(None),
        })
    }

    pub fn project_id(&self) -> &str {
        &self.sa.project_id
    }

    /// A valid access token: the cached one, or a new one when `fresh` or it is about to expire.
    async fn access_token(&self, fresh: bool) -> anyhow::Result<String> {
        let mut cached = self.token.lock().await;
        if let Some((tok, until)) = cached.as_ref() {
            if !fresh && Instant::now() < *until {
                return Ok(tok.clone());
            }
        }
        let assertion = jwt(&self.sa, &self.key, crate::util::now_secs())?;
        // The JWT is base64url and dots, which need no form encoding.
        let body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={assertion}"
        );
        let resp = self
            .http
            .post(&self.sa.token_uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| anyhow!("token endpoint unreachable: {}", e.without_url()))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("the token endpoint refused the service account (HTTP {status})");
        }
        #[derive(Deserialize)]
        struct TokenResponse {
            access_token: String,
            #[serde(default)]
            expires_in: Option<u64>,
        }
        let bytes = resp.bytes().await.context("token response")?;
        let t: TokenResponse = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow!("the token endpoint sent no access token"))?;
        let life = Duration::from_secs(t.expires_in.unwrap_or(3600));
        let until = Instant::now() + life.saturating_sub(TOKEN_SKEW);
        *cached = Some((t.access_token.clone(), until));
        Ok(t.access_token)
    }

    /// Send one `message` (the FCM `Message` object, its `token` set). A 401 refreshes the access
    /// token and tries once more.
    pub async fn send(&self, message: &Value) -> Outcome {
        let body = json!({ "message": message }).to_string();
        let url = format!(
            "{}/v1/projects/{}/messages:send",
            self.endpoint, self.sa.project_id
        );
        let mut fresh = false;
        loop {
            let token = match self.access_token(fresh).await {
                Ok(t) => t,
                Err(e) => return Outcome::Failed(e.to_string()),
            };
            let resp = match self
                .http
                .post(&url)
                .bearer_auth(&token)
                .header("content-type", "application/json")
                .body(body.clone())
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    tracing::debug!(error = %e.without_url(), "fcm unreachable");
                    return Outcome::RetryLater(None);
                }
            };
            let status = resp.status().as_u16();
            if status == 401 && !fresh {
                fresh = true;
                continue;
            }
            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|s| Duration::from_secs(s.min(3600)));
            let bytes = resp.bytes().await.unwrap_or_default();
            return classify(status, retry_after, &bytes);
        }
    }
}

/// What an FCM answer means (see FCM's `ErrorCode`).
pub fn classify(status: u16, retry_after: Option<Duration>, body: &[u8]) -> Outcome {
    if (200..300).contains(&status) {
        return Outcome::Sent;
    }
    let err: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let err = &err["error"];
    let details = err["details"].as_array().cloned().unwrap_or_default();
    let fcm_code = details
        .iter()
        .find_map(|d| d["errorCode"].as_str().map(str::to_owned));
    let names_token = details.iter().any(|d| {
        d["fieldViolations"]
            .as_array()
            .is_some_and(|v| v.iter().any(|f| f["field"] == "message.token"))
    });
    // Only an answer about this token drops it. Any other 404 (a wrong project id or endpoint)
    // is a configuration error that would otherwise wipe every device.
    match (status, fcm_code.as_deref()) {
        (_, Some("UNREGISTERED")) => Outcome::Unregistered,
        (400, _) if names_token => Outcome::Unregistered,
        (404, _) => Outcome::Failed(
            "FCM answered HTTP 404: check the service account's project_id and the FCM endpoint"
                .into(),
        ),
        (429, _) => Outcome::RetryLater(Some(retry_after.unwrap_or(Duration::from_secs(60)))),
        (500..=599, _) => Outcome::RetryLater(retry_after),
        _ => Outcome::Failed(format!(
            "FCM answered HTTP {status}{}",
            fcm_code.map(|c| format!(" ({c})")).unwrap_or_default()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::encoding::{AsDer, Pkcs8V1Der};
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{KeyPair, UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};

    fn pem_of(der: &[u8]) -> String {
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        let lines: Vec<&str> = b64
            .as_bytes()
            .chunks(64)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines.join("\n")
        )
    }

    #[test]
    fn jwt_has_the_service_account_claims_and_a_valid_rs256_signature() {
        let kp = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let der = AsDer::<Pkcs8V1Der>::as_der(&kp).unwrap();
        let pem = pem_of(der.as_ref());
        let key = RsaKeyPair::from_pkcs8(&pkcs8_der(&pem).unwrap()).unwrap();
        let sa = ServiceAccount {
            client_email: "push@example.iam.gserviceaccount.com".into(),
            private_key: pem,
            token_uri: "https://oauth2.example.test/token".into(),
            project_id: "my-project".into(),
        };
        let jwt = jwt(&sa, &key, 1_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let dec = |s: &str| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(s)
                .unwrap()
        };
        let header: Value = serde_json::from_slice(&dec(parts[0])).unwrap();
        assert_eq!(header, json!({"alg": "RS256", "typ": "JWT"}));
        let claims: Value = serde_json::from_slice(&dec(parts[1])).unwrap();
        assert_eq!(
            claims,
            json!({
                "iss": "push@example.iam.gserviceaccount.com",
                "scope": SCOPE,
                "aud": "https://oauth2.example.test/token",
                "iat": 1000,
                "exp": 4600,
            })
        );
        let public = UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, kp.public_key().as_ref());
        let signed = format!("{}.{}", parts[0], parts[1]);
        public.verify(signed.as_bytes(), &dec(parts[2])).unwrap();
        assert!(public.verify(b"tampered", &dec(parts[2])).is_err());
        assert!(!format!("{sa:?}").contains("PRIVATE"));
    }

    #[test]
    fn a_broken_service_account_names_the_file_not_its_content() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sa.json");
        std::fs::write(&p, r#"{"private_key":"secret-material"}"#).unwrap();
        let e = Fcm::load(&p, "http://127.0.0.1:1")
            .err()
            .unwrap()
            .to_string();
        assert!(
            e.contains("sa.json") && !e.contains("secret-material"),
            "{e}"
        );
        std::fs::write(
            &p,
            r#"{"client_email":"a@b","private_key":"secret-material","token_uri":"http://x","project_id":"p"}"#,
        )
        .unwrap();
        let e = format!("{:#}", Fcm::load(&p, "http://127.0.0.1:1").err().unwrap());
        assert!(!e.contains("secret-material"), "{e}");
        assert!(Fcm::load(&d.path().join("missing.json"), "x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_service_account_readable_by_others_is_flagged() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sa.json");
        std::fs::write(&p, "{}").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(loose_permissions(&p));
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!loose_permissions(&p));
    }

    #[test]
    fn fcm_answers_are_classified() {
        assert_eq!(classify(200, None, b"{}"), Outcome::Sent);
        let unreg = br#"{"error":{"code":404,"status":"NOT_FOUND","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"UNREGISTERED"}]}}"#;
        assert_eq!(classify(404, None, unreg), Outcome::Unregistered);
        let bad_token = br#"{"error":{"code":400,"status":"INVALID_ARGUMENT","message":"The registration token is not a valid FCM registration token","details":[{"@type":"type.googleapis.com/google.rpc.BadRequest","fieldViolations":[{"field":"message.token","description":"Invalid registration token"}]}]}}"#;
        assert_eq!(classify(400, None, bad_token), Outcome::Unregistered);
        let bad_payload = br#"{"error":{"code":400,"status":"INVALID_ARGUMENT","message":"Invalid JSON payload","details":[{"@type":"type.googleapis.com/google.rpc.BadRequest","fieldViolations":[{"field":"message.data"}]}]}}"#;
        assert!(matches!(
            classify(400, None, bad_payload),
            Outcome::Failed(_)
        ));
        assert_eq!(
            classify(429, None, b""),
            Outcome::RetryLater(Some(Duration::from_secs(60)))
        );
        assert_eq!(
            classify(503, Some(Duration::from_secs(7)), b""),
            Outcome::RetryLater(Some(Duration::from_secs(7)))
        );
        assert_eq!(classify(500, None, b""), Outcome::RetryLater(None));
        assert!(matches!(classify(403, None, b""), Outcome::Failed(m) if m.contains("403")));
        // A 404 without UNREGISTERED is a wrong project or endpoint: keep the tokens.
        let not_found = br#"{"error":{"code":404,"status":"NOT_FOUND","message":"Requested entity was not found."}}"#;
        assert!(
            matches!(classify(404, None, not_found), Outcome::Failed(m) if m.contains("project_id"))
        );
        assert!(matches!(classify(404, None, b""), Outcome::Failed(_)));
    }
}
