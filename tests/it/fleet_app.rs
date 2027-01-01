//! The phone app the fleet server hands out (`/fleet/v1/app`), over real TLS on loopback.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use pooltime::fleet::server::app::AppSource;
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use pooltime::release::{sha256_hex, Fetch, ReleaseKeys};
use pooltime::version::Version;
use serde_json::{json, Value};

use crate::fleet_server::{start, start_in};

struct Files(HashMap<String, Vec<u8>>);

#[async_trait]
impl Fetch for Files {
    async fn get(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        self.0
            .get(url)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("{url}: HTTP 404"))
    }
}

/// Release 1.90.0 at `B`, carrying `apk`, and the keys its list is signed with.
fn release(apk: &[u8]) -> (Files, ReleaseKeys) {
    use aws_lc_rs::encoding::AsDer;
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair, PqdsaKeyPair, ML_DSA_65_SIGNING};
    let ed = Ed25519KeyPair::generate().unwrap();
    let ml = PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).unwrap();
    let sums = format!("{}  pooltime-1.90.0-android.apk\n", sha256_hex(apk)).into_bytes();
    let mut ml_sig = vec![0; 8192];
    let n = ml.sign(&sums, &mut ml_sig).unwrap();
    ml_sig.truncate(n);
    let keys = ReleaseKeys::from_der(
        ed.public_key().as_der().unwrap().as_ref().to_vec(),
        ml.public_key().as_der().unwrap().as_ref().to_vec(),
    );
    let at = |name: &str| format!("B/v1.90.0/{name}");
    let files = HashMap::from([
        (
            at("SHA256SUMS.ed25519.sig"),
            ed.sign(&sums).as_ref().to_vec(),
        ),
        (at("SHA256SUMS.mldsa65.sig"), ml_sig),
        (at("SHA256SUMS"), sums),
        (at("pooltime-1.90.0-android.apk"), apk.to_vec()),
    ]);
    (Files(files), keys)
}

#[tokio::test]
async fn a_joined_phone_gets_the_app_in_parts_and_nobody_else_does() {
    let apk: Vec<u8> = (0..100_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let (files, keys) = release(&apk);
    let f = start_in(|dir| Settings {
        app: Some(AppSource {
            dir: dir.join("app"),
            version: Version::parse("1.90.0").unwrap(),
            base: "B".into(),
            keys: Arc::new(keys),
            fetch: Arc::new(files),
            signer: "ab".repeat(32),
        }),
        ..Settings::default()
    })
    .await;
    let phone = f.join(Role::View, "phone").await;
    let mini = f.join(Role::Machine, "mini").await;
    let part = "/fleet/v1/app/1.90.0?offset=0&len=10";
    for path in ["/fleet/v1/app", part] {
        assert_eq!(f.req("GET", path, None, None).await.status(), 401, "{path}");
        assert_eq!(
            f.req("GET", path, Some(&mini), None).await.status(),
            403,
            "{path}"
        );
    }
    assert_eq!(f.req("GET", part, Some(&phone), None).await.status(), 404);

    let answer: Value = loop {
        let r = f.req("GET", "/fleet/v1/app", Some(&phone), None).await;
        let v: Value = r.json().await.unwrap();
        if v["preparing"] == json!(false) {
            break v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(
        answer["app"],
        json!({"version": "1.90.0", "code": 1_090_000, "size": 100_000, "signer": "ab".repeat(32)})
    );
    let mut got = Vec::new();
    while got.len() < apk.len() {
        let path = format!("/fleet/v1/app/1.90.0?offset={}&len=30000", got.len());
        let r = f.req("GET", &path, Some(&phone), None).await;
        assert_eq!(r.headers()["x-pooltime-size"], "100000");
        got.extend(r.bytes().await.unwrap());
    }
    assert_eq!(got, apk);
    for other in ["1.89.0", "..%2F..%2Ffleet.db"] {
        let path = format!("/fleet/v1/app/{other}?offset=0&len=10");
        let r = f.req("GET", &path, Some(&phone), None).await;
        assert_eq!(r.status(), 404, "{other}");
    }
}

#[tokio::test]
async fn a_server_without_one_says_so() {
    let f = start(Settings::default()).await;
    let phone = f.join(Role::View, "phone").await;
    let r = f.req("GET", "/fleet/v1/app", Some(&phone), None).await;
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({"app": null, "preparing": false})
    );
}
