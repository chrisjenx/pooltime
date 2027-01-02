//! `pooltime accounts export|import` end to end, through the binary, over temp homes (never the
//! real `$HOME`) and ports nothing else uses. No network: the upstreams point at the discard
//! port and usage polling is off.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

use crate::support::procs::{self, free_port};

const DEAD_UPSTREAM: &str = "http://127.0.0.1:9";
const PASSPHRASE: &str = "correct horse battery staple";

/// A temp HOME with a pooltime home under `pt/` on its own port.
struct Home {
    dir: TempDir,
    port: u16,
}

impl Home {
    fn new() -> Home {
        let h = Home {
            dir: tempfile::tempdir().unwrap(),
            port: free_port(),
        };
        std::fs::create_dir_all(h.pt()).unwrap();
        h
    }

    fn pt(&self) -> PathBuf {
        self.dir.path().join("pt")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.args(args)
            .env_clear()
            .envs(crate::support::procs::light())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", std::env::temp_dir())
            .env("HOME", self.dir.path())
            .env("POOLTIME_HOME", self.pt())
            // Pinned here (not only in config.toml): an import may restore another port.
            .env("POOLTIME_PORT", self.port.to_string())
            .env("POOLTIME_NO_BROWSER", "1")
            .env("POOLTIME_ALERTS_NOTIFY", "false")
            .stdin(Stdio::null());
        c
    }

    fn cli(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        procs::assert(&mut self.command(args))
    }

    fn passphrase_file(&self, pw: &str) -> String {
        let p = self.file(&format!("pw-{}", pw.len()));
        std::fs::write(&p, format!("{pw}\n")).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn export(&self, out: &Path, extra: &[&str]) -> assert_cmd::assert::Assert {
        let pw = self.passphrase_file(PASSPHRASE);
        let out = out.to_string_lossy();
        let mut args = vec!["accounts", "export", &out, "--passphrase-file", &pw];
        args.extend_from_slice(extra);
        self.cli(&args)
    }

    fn import(&self, file: &Path, pw: &str, extra: &[&str]) -> assert_cmd::assert::Assert {
        let pw = self.passphrase_file(pw);
        let file = file.to_string_lossy();
        let mut args = vec!["accounts", "import", &file, "--passphrase-file", &pw];
        args.extend_from_slice(extra);
        self.cli(&args)
    }

    fn account_toml(&self, id: &str) -> String {
        std::fs::read_to_string(self.pt().join("accounts").join(id).join("account.toml")).unwrap()
    }

    fn creds(&self, id: &str) -> Option<Value> {
        let p = self.pt().join("accounts").join(id).join("credentials.json");
        std::fs::read(p)
            .ok()
            .map(|b| serde_json::from_slice(&b).unwrap())
    }

    fn write_config(&self) {
        std::fs::write(
            self.pt().join("config.toml"),
            format!(
                "port = {}\n\n[anthropic]\napi_base = \"{DEAD_UPSTREAM}\"\n\
                 token_url = \"{DEAD_UPSTREAM}/v1/oauth/token\"\nusage_refresh = false\n",
                self.port
            ),
        )
        .unwrap();
    }

    fn serve(&self) -> Served {
        let mut child = procs::spawn(
            self.command(&["serve", "--old-pool-stopped"])
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        );
        let start = Instant::now();
        loop {
            if let Some(st) = child.try_wait().unwrap() {
                panic!("daemon exited early: {st}");
            }
            if self.cli(&["status", "--json"]).try_success().is_ok() {
                return Served(child);
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "daemon did not come up"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

struct Served(Child);

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn stdout_of(a: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&a.get_output().stdout).into_owned()
}

fn mode_of(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// The old machine: a Claude account with a live sign-in and custom routing, a Codex account
/// whose sign-in has expired, tuning, a Claude Code profile record and a models.toml.
fn source() -> Home {
    let h = Home::new();
    let acc = h.pt().join("accounts");
    std::fs::create_dir_all(acc.join("acct-a")).unwrap();
    std::fs::create_dir_all(acc.join("acct-b")).unwrap();
    std::fs::write(
        acc.join("acct-a/account.toml"),
        "id = \"acct-a\"\nprovider = \"anthropic\"\npriority = 5\nweight = 2.5\n\
         [identity]\nemail = \"user@example.com\"\n",
    )
    .unwrap();
    std::fs::write(
        acc.join("acct-a/credentials.json"),
        r#"{"provider":"anthropic","access_token":"SECRET-ACCESS-A",
            "refresh_token":"SECRET-REFRESH-A","expires_at":"2020-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    std::fs::write(
        acc.join("acct-b/account.toml"),
        // Not an address the management API accepts on create.
        "id = \"acct-b\"\nprovider = \"openai\"\n[identity]\nemail = \"nobody\"\n",
    )
    .unwrap();
    std::fs::write(
        acc.join("acct-b/credentials.json"),
        r#"{"provider":"openai","access_token":"SECRET-ACCESS-B",
            "expires_at":"2020-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    std::fs::write(
        h.pt().join("config.toml"),
        format!(
            "port = {}\n[routing]\nmin_headroom = 0.25\n[[profiles]]\nid = \"main\"\n\
             settings_dir = \"/old-machine/.claude\"\n",
            h.port
        ),
    )
    .unwrap();
    std::fs::write(h.pt().join("models.toml"), "mapping_enabled = true\n").unwrap();
    h
}

#[test]
fn export_then_import_restores_accounts_and_settings() {
    let src = source();
    let out = src.file("pool.age");
    let a = src.export(&out, &[]).success();
    let text = stdout_of(&a);
    assert!(text.contains("exported 2 accounts"), "{text}");
    assert!(text.contains("refresh tokens"), "{text}");
    assert!(text.contains("pooltime service uninstall"), "{text}");
    assert!(!text.contains("example.com"), "{text}");
    assert_eq!(mode_of(&out), 0o600);
    let raw = std::fs::read(&out).unwrap();
    let raw = String::from_utf8_lossy(&raw);
    assert!(raw.starts_with("age-encryption.org/v1"));
    assert!(!raw.contains("SECRET") && !raw.contains("example.com"));

    // Never overwritten without --force.
    std::fs::write(&out, "keep me").unwrap();
    src.export(&out, &[])
        .failure()
        .stderr(predicate::str::contains("--force"));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "keep me");
    src.export(&out, &["--force"]).success();
    assert_eq!(mode_of(&out), 0o600);

    let dst = Home::new();
    let a = dst.import(&out, PASSPHRASE, &[]).success();
    let text = stdout_of(&a);
    assert!(
        text.contains("2 accounts (1 Claude, 1 ChatGPT/Codex)"),
        "{text}"
    );
    assert!(text.contains("acct-a (anthropic): imported"), "{text}");
    assert!(
        text.contains("acct-b (openai): imported, needs sign-in"),
        "{text}"
    );
    assert!(text.contains("pooltime accounts login acct-b"), "{text}");
    assert!(text.contains("Delete"), "{text}");
    assert!(
        !text.contains("example.com") && !text.contains("SECRET"),
        "{text}"
    );

    let meta = dst.account_toml("acct-a");
    assert!(
        meta.contains("priority = 5") && meta.contains("weight = 2.5"),
        "{meta}"
    );
    assert!(meta.contains("user@example.com"), "identity kept: {meta}");
    let creds = dst.creds("acct-a").expect("live sign-in restored");
    assert_eq!(creds["refresh_token"], "SECRET-REFRESH-A");
    assert_eq!(creds["access_token"], "SECRET-ACCESS-A");
    // An expired login is not restored.
    assert!(dst.creds("acct-b").is_none());
    for f in [
        "accounts/acct-a/credentials.json",
        "accounts/acct-a/account.toml",
        "config.toml",
        "models.toml",
    ] {
        assert_eq!(mode_of(&dst.pt().join(f)), 0o600, "{f}");
    }
    let cfg = std::fs::read_to_string(dst.pt().join("config.toml")).unwrap();
    assert!(cfg.contains("min_headroom = 0.25"), "{cfg}");
    assert!(!cfg.contains("old-machine"), "profiles stay behind: {cfg}");
    // The port (like host and proxy_key) stays this machine's without the opt-in flag.
    assert!(!cfg.contains(&src.port.to_string()), "{cfg}");
    assert!(text.contains("changed: routing.min_headroom"), "{text}");
    assert!(text.contains("kept this machine's port"), "{text}");
    assert!(models_of(&dst).contains("mapping_enabled = true"));

    // Opt in: the export's port comes along.
    let again = Home::new();
    again
        .import(&out, PASSPHRASE, &["--replace-network-settings"])
        .success();
    let cfg = std::fs::read_to_string(again.pt().join("config.toml")).unwrap();
    assert!(cfg.contains(&format!("port = {}", src.port)), "{cfg}");
}

fn models_of(h: &Home) -> String {
    std::fs::read_to_string(h.pt().join("models.toml")).unwrap()
}

#[test]
fn wrong_passphrase_tampering_and_missing_passphrase_fail_cleanly() {
    let src = source();
    let out = src.file("pool.age");
    src.export(&out, &[]).success();
    let dst = Home::new();

    dst.import(&out, "not the passphrase", &[])
        .failure()
        .stderr(predicate::str::contains("wrong passphrase"));
    let mut bytes = std::fs::read(&out).unwrap();
    let n = bytes.len();
    bytes[n - 5] ^= 0x40;
    let bad = dst.file("tampered.age");
    std::fs::write(&bad, &bytes).unwrap();
    dst.import(&bad, PASSPHRASE, &[])
        .failure()
        .stderr(predicate::str::contains("changed or damaged"));
    let junk = dst.file("junk.age");
    std::fs::write(&junk, "not an export").unwrap();
    dst.import(&junk, PASSPHRASE, &[])
        .failure()
        .stderr(predicate::str::contains("not a pooltime export"));
    assert!(
        !dst.pt().join("accounts/acct-a").exists(),
        "nothing written"
    );

    // No passphrase source and no terminal; an empty passphrase is refused.
    let o = out.to_string_lossy();
    dst.cli(&["accounts", "import", &o])
        .failure()
        .stderr(predicate::str::contains("--passphrase-file"));
    dst.import(&out, "", &[])
        .failure()
        .stderr(predicate::str::contains("must not be empty"));
    let fresh = src.file("other.age");
    let empty = src.passphrase_file("");
    src.cli(&[
        "accounts",
        "export",
        &fresh.to_string_lossy(),
        "--passphrase-file",
        &empty,
    ])
    .failure()
    .stderr(predicate::str::contains("must not be empty"));
    assert!(!fresh.exists());
    // The env var works for automation.
    let mut c = dst.command(&["accounts", "import", &o]);
    c.env("POOLTIME_EXPORT_PASSPHRASE", PASSPHRASE);
    procs::assert(&mut c).success();
    assert!(dst.creds("acct-a").is_some());
}

#[test]
fn existing_accounts_are_skipped_unless_replace() {
    let src = source();
    let out = src.file("pool.age");
    src.export(&out, &[]).success();
    let dst = Home::new();
    dst.import(&out, PASSPHRASE, &[]).success();

    // Changed here after the first import.
    let p = dst.pt().join("accounts/acct-a/account.toml");
    std::fs::write(
        &p,
        "id = \"acct-a\"\nprovider = \"anthropic\"\nweight = 9.0\n",
    )
    .unwrap();
    std::fs::write(dst.pt().join("models.toml"), "mapping_enabled = false\n").unwrap();
    let text = stdout_of(&dst.import(&out, PASSPHRASE, &[]).success());
    assert!(text.contains("acct-a (anthropic): skipped"), "{text}");
    assert!(text.contains("imported 0 of 2"), "{text}");
    assert!(text.contains("models.toml: kept"), "{text}");
    assert!(dst.account_toml("acct-a").contains("weight = 9.0"));

    // acct-b signed in here meanwhile; the export's sign-in for it had expired.
    std::fs::write(
        dst.pt().join("accounts/acct-b/credentials.json"),
        r#"{"provider":"openai","access_token":"HERE-ACCESS","refresh_token":"HERE-REFRESH"}"#,
    )
    .unwrap();
    let text = stdout_of(&dst.import(&out, PASSPHRASE, &["--replace"]).success());
    assert!(text.contains("imported 2 of 2"), "{text}");
    assert!(
        text.contains("acct-b (openai): settings replaced; kept this machine's sign-in"),
        "{text}"
    );
    assert!(!text.contains("pooltime accounts login acct-b"), "{text}");
    assert!(dst.account_toml("acct-a").contains("weight = 2.5"));
    assert_eq!(
        dst.creds("acct-b").expect("kept")["refresh_token"],
        "HERE-REFRESH"
    );
    assert!(models_of(&dst).contains("mapping_enabled = true"));
}

/// A stand-in daemon on `port` (answers /health as a pooltime) whose account creation fails
/// for `acct-a`: the delete-then-create of `--replace` breaks halfway.
fn flaky_daemon(port: u16) -> std::thread::JoinHandle<()> {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    listener.set_nonblocking(false).unwrap();
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            s.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            // Headers, then the body by Content-Length.
            loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let req = String::from_utf8_lossy(&buf).into_owned();
            let line = req.lines().next().unwrap_or_default().to_string();
            let (status, body) = if line.starts_with("GET /health") {
                (
                    "200 OK",
                    r#"{"service":"pooltime","status":"ok"}"#.to_string(),
                )
            } else if line.starts_with("POST /api/v1/accounts ") && req.contains("\"acct-a\"") {
                (
                    "500 Internal Server Error",
                    r#"{"error":{"message":"could not create the account"}}"#.to_string(),
                )
            } else if line.starts_with("POST /api/v1/accounts ") {
                ("201 Created", r#"{"ok":true}"#.to_string())
            } else {
                ("200 OK", r#"{"ok":true}"#.to_string())
            };
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            );
            if Instant::now() > deadline {
                break;
            }
        }
    })
}

#[test]
fn a_failed_replace_puts_the_account_back_and_the_rest_carry_on() {
    let src = source();
    let out = src.file("pool.age");
    src.export(&out, &[]).success();
    let dst = Home::new();
    dst.import(&out, PASSPHRASE, &[]).success();
    std::fs::write(
        dst.pt().join("accounts/acct-a/account.toml"),
        "id = \"acct-a\"\nprovider = \"anthropic\"\nweight = 9.0\n",
    )
    .unwrap();
    std::fs::write(
        dst.pt().join("accounts/acct-a/credentials.json"),
        r#"{"provider":"anthropic","access_token":"HERE-A","refresh_token":"HERE-R"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(dst.pt().join("run")).unwrap();
    std::fs::write(dst.pt().join("run/mgmt.key"), "ab".repeat(32)).unwrap();
    let _fake = flaky_daemon(dst.port);

    let a = dst.import(&out, PASSPHRASE, &["--replace"]).failure();
    let text = stdout_of(&a);
    assert!(text.contains("acct-a (anthropic): FAILED"), "{text}");
    assert!(text.contains("put back"), "{text}");
    assert!(
        text.contains("acct-b (openai):"),
        "the rest carried on: {text}"
    );
    assert!(text.contains("1 account could not be imported"), "{text}");
    // acct-a is exactly as it was here.
    assert!(dst.account_toml("acct-a").contains("weight = 9.0"));
    assert_eq!(dst.creds("acct-a").unwrap()["refresh_token"], "HERE-R");
}

#[test]
fn a_pooltime_of_another_home_on_the_port_is_refused_before_any_write() {
    let other = Home::new();
    other.write_config();
    let _d = other.serve();

    let src = source();
    let out = src.file("pool.age");
    src.export(&out, &[]).success();
    // This home's port is the other pooltime's.
    let dst = Home {
        dir: tempfile::tempdir().unwrap(),
        port: other.port,
    };
    std::fs::create_dir_all(dst.pt()).unwrap();
    dst.import(&out, PASSPHRASE, &[])
        .failure()
        .stderr(predicate::str::contains("different home"))
        .stderr(predicate::str::contains("POOLTIME_PORT"));
    assert!(!dst.pt().join("accounts").exists(), "nothing written");
    // A stale key from an earlier run of this home gets a 401: refused the same way.
    std::fs::create_dir_all(dst.pt().join("run")).unwrap();
    std::fs::write(dst.pt().join("run/mgmt.key"), "cd".repeat(32)).unwrap();
    dst.import(&out, PASSPHRASE, &[])
        .failure()
        .stderr(predicate::str::contains("different home"));
    assert!(!dst.pt().join("accounts").exists(), "nothing written");
}

#[test]
fn import_into_a_running_daemon_serves_the_accounts_at_once() {
    let src = source();
    let out = src.file("pool.age");
    src.export(&out, &[]).success();

    let dst = Home::new();
    dst.write_config();
    let _d = dst.serve();
    let text = stdout_of(&dst.import(&out, PASSPHRASE, &[]).success());
    assert!(text.contains("imported 2 of 2"), "{text}");
    // The daemon's own config.toml is kept (it pins the test port and dead upstreams).
    assert!(text.contains("config.toml: kept"), "{text}");

    let a = dst.cli(&["accounts", "list", "--json"]).success();
    let list: Value = serde_json::from_str(&stdout_of(&a)).unwrap();
    let by_id = |id: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} missing: {list}"))
    };
    let a = by_id("acct-a");
    assert_ne!(a["status"], "needs_login", "{a}");
    assert_eq!(a["weight"], 2.5, "{a}");
    assert_eq!(by_id("acct-b")["status"], "needs_login");

    // --replace goes through the daemon's delete + create; acct-b's malformed email (which
    // the daemon's create refuses) is sent as null, and account.toml still keeps it.
    let text = stdout_of(&dst.import(&out, PASSPHRASE, &["--replace"]).success());
    assert!(text.contains("imported 2 of 2"), "{text}");
    assert!(dst.creds("acct-a").is_some());
    assert!(dst.account_toml("acct-b").contains("nobody"));
}

#[test]
fn a_transfer_takes_the_accounts_out_and_reclaim_puts_them_back() {
    let src = source();
    let out = src.file("pool.age");
    let text = stdout_of(&src.export(&out, &["--transfer"]).success());
    assert!(text.contains("took 2 accounts out of this pool"), "{text}");
    assert!(text.contains("accounts reclaim"), "{text}");
    assert!(
        !text.contains("SECRET") && !text.contains("example.com"),
        "{text}"
    );
    // Out of the pool: no account directory left, so nothing here can refresh them.
    let acc = src.pt().join("accounts");
    assert!(!acc.join("acct-a").exists() && !acc.join("acct-b").exists());
    let stash = src.pt().join("transferred");
    let stamps: Vec<_> = std::fs::read_dir(&stash).unwrap().flatten().collect();
    assert_eq!(stamps.len(), 1);
    assert!(stamps[0].path().join("acct-a/credentials.json").is_file());
    assert_eq!(mode_of(&stamps[0].path()), 0o700);
    assert_eq!(mode_of(&stash), 0o700);

    // Nothing left to export.
    src.export(&src.file("again.age"), &["--transfer"])
        .failure()
        .stderr(predicate::str::contains("no accounts"));

    // The other machine sees a transfer.
    let dst = Home::new();
    let text = stdout_of(&dst.import(&out, PASSPHRASE, &[]).success());
    assert!(text.contains("this export was a transfer"), "{text}");
    assert!(dst.creds("acct-a").is_some());

    // Undo here (the other machine never used them).
    let text = stdout_of(&src.cli(&["accounts", "reclaim", "--dry-run"]).success());
    assert!(text.contains("acct-a: would put back"), "{text}");
    assert!(!acc.join("acct-a").exists(), "dry run moves nothing");
    let text = stdout_of(&src.cli(&["accounts", "reclaim", "--yes"]).success());
    assert!(text.contains("put back 2 accounts"), "{text}");
    assert!(text.contains("never used them"), "{text}");
    assert_eq!(
        src.creds("acct-a").unwrap()["refresh_token"],
        "SECRET-REFRESH-A"
    );
    assert!(
        !stash.join(stamps[0].file_name()).exists(),
        "emptied transfer removed"
    );
    src.cli(&["accounts", "reclaim", "--yes"])
        .failure()
        .stderr(predicate::str::contains("no transferred accounts"));
}

fn transferred(h: &Home) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(h.pt().join("transferred"))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn importing_an_older_export_never_touches_the_kept_copies() {
    let src = source();
    let old = src.file("old.age");
    src.export(&old, &[]).success(); // no pool runs: a plain export (made at T0)
    std::thread::sleep(Duration::from_millis(1100));
    let out = src.file("pool.age");
    src.export(&out, &["--transfer"]).success(); // the kept copies are from T1 > T0
    let text = stdout_of(&src.import(&old, PASSPHRASE, &[]).success());
    assert!(!text.contains("older copies"), "{text}");
    let kept = transferred(&src);
    assert_eq!(kept.len(), 1);
    assert!(
        kept[0].join("acct-a/credentials.json").is_file(),
        "the newer copy is kept"
    );
    assert!(!src.pt().join("superseded").exists());
}

#[test]
fn importing_a_newer_export_moves_the_kept_copies_aside() {
    let src = source();
    let out = src.file("pool.age");
    src.export(&out, &["--transfer"]).success();
    // The other machine imports, serves a while, and transfers them back later.
    let dst = Home::new();
    dst.import(&out, PASSPHRASE, &[]).success();
    std::thread::sleep(Duration::from_millis(1100));
    let back = dst.file("back.age");
    dst.export(&back, &["--transfer"]).success();
    let text = stdout_of(&src.import(&back, PASSPHRASE, &[]).success());
    // acct-a came back with a usable sign-in; acct-b had none, so its copy here stays.
    assert!(text.contains("moved 1 older copies"), "{text}");
    let aside: Vec<_> = std::fs::read_dir(src.pt().join("superseded"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(aside.len(), 1);
    assert!(
        aside[0].path().join("acct-a/credentials.json").is_file(),
        "moved, not deleted"
    );
    let kept = transferred(&src);
    assert!(kept[0].join("acct-b").is_dir());
}

#[test]
fn reclaim_skips_accounts_already_here_and_asks_first() {
    let src = source();
    let out = src.file("pool.age");
    src.export(&out, &["--transfer"]).success();
    // Put one back by hand, then reclaim: it is skipped, the other restored.
    let stash = transferred(&src).remove(0);
    std::fs::rename(stash.join("acct-a"), src.pt().join("accounts/acct-a")).unwrap();
    std::fs::create_dir_all(stash.join("acct-a")).unwrap();
    std::fs::write(
        stash.join("acct-a/account.toml"),
        "id = \"acct-a\"\nprovider = \"anthropic\"\n",
    )
    .unwrap();
    // Without a terminal it needs --yes, and names the risk.
    src.cli(&["accounts", "reclaim"]).failure().stderr(
        predicate::str::contains("log each other out").and(predicate::str::contains("--yes")),
    );
    assert!(!src.pt().join("accounts/acct-b").exists(), "nothing moved");
    let text = stdout_of(&src.cli(&["accounts", "reclaim", "--yes"]).success());
    assert!(text.contains("acct-a: skipped"), "{text}");
    assert!(text.contains("acct-b: put back"), "{text}");
    assert!(
        src.creds("acct-a").is_some(),
        "the account here was left alone"
    );
}

#[test]
fn a_plain_export_from_a_running_pool_is_refused() {
    let src = source();
    src.write_config();
    let _d = src.serve();
    let out = src.file("pool.age");
    src.export(&out, &[])
        .failure()
        .stderr(predicate::str::contains("--transfer").and(predicate::str::contains("--copy")));
    assert!(!out.exists(), "nothing written");
    let text = stdout_of(&src.export(&out, &["--copy"]).success());
    assert!(text.contains("still running"), "{text}");
    assert!(
        src.creds("acct-a").is_some(),
        "a copy keeps the accounts here"
    );

    // A transfer from the running pool: the daemon stops serving them.
    std::fs::remove_file(&out).unwrap();
    src.export(&out, &["--transfer"]).success();
    let a = src.cli(&["accounts", "list", "--json"]).success();
    let list: Value = serde_json::from_str(&stdout_of(&a)).unwrap();
    assert_eq!(list.as_array().map(Vec::len), Some(0), "{list}");
}

#[test]
fn usage_history_comes_along_on_request() {
    let src = source();
    src.write_config();
    {
        // A daemon run creates pooltime.db.
        let _d = src.serve();
    }
    assert!(src.pt().join("pooltime.db").exists());
    let out = src.file("pool.age");
    src.export(&out, &["--with-history"]).success();

    let dst = Home::new();
    let text = stdout_of(&dst.import(&out, PASSPHRASE, &[]).success());
    assert!(text.contains("usage history: restored"), "{text}");
    let db = dst.pt().join("pooltime.db");
    assert_eq!(mode_of(&db), 0o600);
    assert!(std::fs::read(&db)
        .unwrap()
        .starts_with(b"SQLite format 3\0"));
    // Again: this machine's history is kept without --replace.
    let text = stdout_of(&dst.import(&out, PASSPHRASE, &[]).success());
    assert!(text.contains("usage history: kept"), "{text}");
    // And the restored database serves.
    dst.write_config();
    let _d = dst.serve();
}

/// The pool-move switch end to end: a "host" pooltime on a test port, a "laptop" home whose
/// profile is pointed at it (`connect --remote`), checked (`doctor`), and taken back to its own
/// login (`connect --direct`).
#[test]
fn a_profile_moves_to_a_remote_pool_and_back_to_its_own_login() {
    let host = Home::new();
    std::fs::write(
        host.pt().join("config.toml"),
        format!(
            "port = {}\nproxy_key = \"HOST-KEY\"\n\n[anthropic]\napi_base = \"{DEAD_UPSTREAM}\"\n\
             token_url = \"{DEAD_UPSTREAM}/v1/oauth/token\"\nusage_refresh = false\n",
            host.port
        ),
    )
    .unwrap();
    let served = host.serve();
    let url = format!("http://127.0.0.1:{}", host.port);

    let laptop = Home::new();
    let prof = laptop.dir.path().join(".claude-personal");
    std::fs::create_dir_all(&prof).unwrap();
    let original = r#"{"theme":"dark","env":{"MY_VAR":"1"}}"#;
    std::fs::write(prof.join("settings.json"), original).unwrap();
    let settings = || -> Value {
        serde_json::from_slice(&std::fs::read(prof.join("settings.json")).unwrap()).unwrap()
    };
    let key = |k: &str| {
        let p = laptop.file(&format!("key-{}", k.len()));
        std::fs::write(&p, format!("{k}\n")).unwrap();
        p.to_string_lossy().into_owned()
    };

    // A dry run checks and changes nothing.
    let right = key("HOST-KEY");
    let text = stdout_of(
        &laptop
            .cli(&[
                "connect",
                "--remote",
                &url,
                "--auth-token-file",
                &right,
                "--dry-run",
                "claude-personal",
            ])
            .success(),
    );
    assert!(text.contains("would point claude-personal"), "{text}");
    assert!(text.contains("accepted"), "{text}");
    assert_eq!(settings(), serde_json::from_str::<Value>(original).unwrap());

    // A wrong key is refused before anything is written.
    let wrong = key("WRONG");
    laptop
        .cli(&[
            "connect",
            "--remote",
            &url,
            "--auth-token-file",
            &wrong,
            "claude-personal",
        ])
        .failure()
        .stderr(predicate::str::contains("refuses the key"));
    assert_eq!(settings(), serde_json::from_str::<Value>(original).unwrap());

    let text = stdout_of(
        &laptop
            .cli(&[
                "connect",
                "--remote",
                &url,
                "--auth-token-file",
                &right,
                "claude-personal",
            ])
            .success(),
    );
    assert!(
        !text.contains("HOST-KEY"),
        "the key is never printed: {text}"
    );
    let s = settings();
    assert_eq!(s["env"]["ANTHROPIC_BASE_URL"], url.as_str());
    assert_eq!(s["env"]["ANTHROPIC_AUTH_TOKEN"], "HOST-KEY");
    assert_eq!(s["env"]["MY_VAR"], "1");

    // Re-pointing with the key the profile already sends needs no key file.
    laptop
        .cli(&["connect", "--remote", &url, "claude-personal"])
        .success();

    let out = laptop
        .command(&["doctor", "--no-version-check"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("uses a pool on another machine"), "{text}");
    assert!(
        text.contains("key accepted; used by claude-personal"),
        "{text}"
    );
    assert!(!text.contains("HOST-KEY"), "{text}");

    // The host goes away: doctor says so, with the way back.
    drop(served);
    let out = laptop
        .command(&["doctor", "--no-version-check"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("unreachable"), "{text}");
    assert!(text.contains("connect --direct claude-personal"), "{text}");
    // Switching to an unreachable pool is refused.
    laptop
        .cli(&["connect", "--remote", &url, "claude-personal"])
        .failure();

    // A local pool here: a plain `connect` takes the profile back and forgets the record.
    {
        laptop.write_config();
        let _local = laptop.serve();
        laptop
            .cli(&["connect", "--remote", &url, "--no-check", "claude-personal"])
            .success();
        assert!(laptop.pt().join("run/remote-profiles.json").exists());
        laptop.cli(&["connect", "claude-personal"]).success();
        assert!(
            !laptop.pt().join("run/remote-profiles.json").exists(),
            "plain connect forgets the remote record"
        );
        assert_eq!(
            settings()["env"]["ANTHROPIC_BASE_URL"],
            format!("http://127.0.0.1:{}", laptop.port).as_str()
        );
        // And a plain disconnect of a remote-pointed profile releases it too.
        laptop
            .cli(&["connect", "--remote", &url, "--no-check", "claude-personal"])
            .success();
        laptop.cli(&["disconnect", "claude-personal"]).success();
        assert!(!laptop.pt().join("run/remote-profiles.json").exists());
        assert_eq!(settings(), serde_json::from_str::<Value>(original).unwrap());
        // Point it remote once more for the break-glass below.
        laptop
            .cli(&[
                "connect",
                "--remote",
                &url,
                "--no-check",
                "--auth-token-file",
                &right,
                "claude-personal",
            ])
            .success();
    }

    // Break glass: back to the profile's own login, exactly as it was.
    let text = stdout_of(
        &laptop
            .cli(&["connect", "--direct", "claude-personal"])
            .success(),
    );
    assert!(text.contains("own login"), "{text}");
    assert_eq!(settings(), serde_json::from_str::<Value>(original).unwrap());
    assert!(!laptop.pt().join("run/remote-profiles.json").exists());

    // No pool here: --local says so instead of writing anything.
    let a = laptop
        .cli(&["connect", "--local", "--dry-run", "claude-personal"])
        .failure();
    assert!(
        stdout_of(&a).contains("does NOT answer"),
        "{}",
        stdout_of(&a)
    );
    laptop
        .cli(&["connect", "--local", "claude-personal"])
        .failure();
    assert_eq!(settings(), serde_json::from_str::<Value>(original).unwrap());
}
