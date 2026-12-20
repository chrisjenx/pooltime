//! `pooltime secrets add <collection> [--env FILE:NAME,…]… [--file PATH]…`: put keys from env
//! files, and whole small files, into a collection (normally Deploy), using the **owner's own**
//! `bw`, unlocked by the owner (`BW_SESSION` in the environment, never stored). It is what a move
//! that found secrets missing from Deploy asks the owner to run on the source machine.
//!
//! Values go to `bw` only on its stdin (base64 JSON, as `bw encode` makes), never on argv; what
//! `bw` prints back (the new item, value included) is never shown. An item already in the
//! collection under the same name is left as it is; when its value differs from the one given,
//! that is said, by name only (the two are compared by hash, in memory).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;

use super::{envfile, file_item_name, valid_name, Secret, FILE_ITEM_MAX};

/// How long one `bw` step may take.
const STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// What to do when there is no unlocked `bw`.
pub const UNLOCK_FIRST: &str = "unlock your Bitwarden first: export BW_SESSION=\"$(bw unlock \
     --raw)\" in this shell, then run this again (the session is never stored)";

/// What to add.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spec {
    /// Env files (as given, and where they are) and the names to take from each.
    pub env: Vec<(String, PathBuf, Vec<String>)>,
    /// Files (as given, and where they are).
    pub files: Vec<(String, PathBuf)>,
}

/// `FILE:NAME,NAME` (the last `:` splits) into the file and its names.
pub fn parse_env_arg(arg: &str) -> Result<(String, Vec<String>)> {
    let (file, names) = arg
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("--env takes FILE:NAME,NAME…, not {arg:?}"))?;
    let names: Vec<String> = names
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    if file.is_empty() || names.is_empty() {
        bail!("--env takes FILE:NAME,NAME…, not {arg:?}");
    }
    if let Some(bad) = names.iter().find(|n| !valid_name(n)) {
        bail!("{bad:?} is not a variable name");
    }
    Ok((file.to_owned(), names))
}

/// `p` with a leading `~/` (or `$HOME/`) as `home`.
pub fn expand(p: &str, home: &Path) -> PathBuf {
    for pre in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = p.strip_prefix(pre) {
            return home.join(rest);
        }
    }
    PathBuf::from(p)
}

#[derive(Deserialize)]
struct Collection {
    id: String,
    name: String,
    #[serde(default, rename = "organizationId")]
    organization_id: Option<String>,
}

#[derive(Deserialize)]
struct FieldName {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    value: Option<Secret>,
}

/// An item's names, and its values only to compare (never shown or kept).
#[derive(Deserialize)]
struct ItemNames {
    name: String,
    #[serde(default)]
    fields: Option<Vec<FieldName>>,
    #[serde(default)]
    login: Option<LoginValue>,
    #[serde(default)]
    notes: Option<Secret>,
}

#[derive(Deserialize)]
struct LoginValue {
    #[serde(default)]
    password: Option<Secret>,
}

/// A value's hash as values are compared (trimmed), in memory only.
pub(crate) fn digest(s: &str) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(s.trim().as_bytes()).to_vec()
}

struct Out {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// The owner's `bw`.
pub struct OwnerBw {
    pub bw: PathBuf,
    pub session: Secret,
    /// pooltime's private `bw` state folder: never pointed at.
    pub private_state: PathBuf,
}

impl OwnerBw {
    fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
        let mut cmd = Command::new(&self.bw);
        cmd.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, _) in std::env::vars_os() {
            let ks = k.to_string_lossy();
            if ks.starts_with("BW_") || ks == super::bw::PASSWORD_ENV {
                cmd.env_remove(&k);
            }
        }
        if std::env::var_os("BITWARDENCLI_APPDATA_DIR")
            .is_some_and(|d| same_dir(Path::new(&d), &self.private_state))
        {
            bail!(
                "BITWARDENCLI_APPDATA_DIR points at pooltime's own Bitwarden folder: unset it, \
                 so your own bw is used"
            );
        }
        cmd.env("BW_SESSION", self.session.expose())
            .env("BW_NOINTERACTION", "true");
        let step = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        let mut child =
            crate::util::spawn_retrying(&mut cmd).with_context(|| format!("run bw {step}"))?;
        let feed = stdin.map(|b| b.to_vec());
        let mut pipe = child.stdin.take();
        let writer = std::thread::spawn(move || {
            if let (Some(p), Some(b)) = (pipe.as_mut(), feed) {
                let _ = p.write_all(&b);
            }
            drop(pipe);
        });
        let drain = |r: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut b = Vec::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_end(&mut b);
                }
                String::from_utf8_lossy(&b).into_owned()
            })
        };
        let out = drain(child.stdout.take().map(|r| Box::new(r) as _));
        let err = drain(child.stderr.take().map(|r| Box::new(r) as _));
        let status =
            crate::util::wait_with_deadline(&mut child, STEP_TIMEOUT, Duration::from_millis(20))
                .with_context(|| format!("wait for bw {step}"))?;
        let _ = writer.join();
        let stdout = out.join().unwrap_or_default();
        let stderr = err.join().unwrap_or_default();
        let Some(status) = status else {
            bail!(
                "bw {step} did not finish within {}s",
                STEP_TIMEOUT.as_secs()
            );
        };
        Ok(Out {
            ok: status.success(),
            stdout,
            stderr,
        })
    }

    /// Runs a step that must succeed; its stdout. `known` values are taken out of `bw`'s
    /// complaint.
    fn step(&self, args: &[&str], stdin: Option<&[u8]>, known: &[&str]) -> Result<String> {
        let out = self.run(args, stdin)?;
        if out.ok {
            return Ok(out.stdout);
        }
        let mut line = out
            .stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("")
            .to_owned();
        for v in known
            .iter()
            .chain([&self.session.expose()])
            .filter(|v| !v.is_empty())
        {
            line = line.replace(v, "<redacted>");
        }
        let line = crate::redact::redact(&line, "***");
        let line: String = line.chars().take(200).collect();
        let step = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            bail!("bw {step} failed");
        }
        if line.to_ascii_lowercase().contains("locked") {
            bail!("bw {step} failed ({line}): {UNLOCK_FIRST}");
        }
        bail!("bw {step} failed ({line})")
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let c = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    c(a) == c(b)
}

/// One thing to put in the collection.
struct Entry {
    /// The item's name: a variable, or [`file_item_name`].
    name: String,
    /// What the owner is told it is.
    shown: String,
    /// A Login's password, or a Secure Note's notes (a file's bytes in base64).
    value: Secret,
    file: bool,
}

/// Read every value first (so nothing is added when one is missing), then add each entry the
/// collection lacks. Says what it did, by name only.
pub fn add(
    owner: &OwnerBw,
    collection: &str,
    spec: &Spec,
    home: &Path,
    out: &mut dyn Write,
) -> Result<()> {
    if spec.env.is_empty() && spec.files.is_empty() {
        bail!("nothing to add: give --env FILE:NAME,… or --file PATH");
    }
    let mut entries = Vec::new();
    for (shown, path, names) in &spec.env {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        let mut values = envfile::values(&text);
        let missing: Vec<&str> = names
            .iter()
            .filter(|n| !values.contains_key(*n))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            bail!("{shown} has no {}", missing.join(", "));
        }
        for n in names {
            let value = values.remove(n).expect("checked above");
            if value.expose().is_empty() {
                bail!("{n} is empty in {shown}");
            }
            entries.push(Entry {
                name: n.clone(),
                shown: format!("{n} (from {shown})"),
                value,
                file: false,
            });
        }
    }
    for (shown, path) in &spec.files {
        let meta =
            std::fs::metadata(path).map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        if !meta.is_file() {
            bail!("{shown} is not a file");
        }
        if meta.len() > FILE_ITEM_MAX {
            bail!(
                "{shown} is {} bytes, over the {FILE_ITEM_MAX} a Bitwarden item holds",
                meta.len()
            );
        }
        let bytes = std::fs::read(path).map_err(|e| anyhow!("can't read {shown}: {}", e.kind()))?;
        let canon_home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
        let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
        let rel = abs
            .strip_prefix(&canon_home)
            .or_else(|_| path.strip_prefix(home))
            .map_err(|_| anyhow!("{shown} is not in your home folder"))?
            .to_path_buf();
        entries.push(Entry {
            name: file_item_name(&rel),
            shown: format!("file ~/{}", rel.display()),
            value: Secret::new(base64::engine::general_purpose::STANDARD.encode(bytes)),
            file: true,
        });
    }
    let mut seen = BTreeMap::new();
    for e in &entries {
        if seen.insert(e.name.clone(), ()).is_some() {
            bail!("{} is given twice", e.shown);
        }
    }

    owner.step(&["sync"], None, &[])?;
    let cols: Vec<Collection> =
        serde_json::from_str(owner.step(&["list", "collections"], None, &[])?.trim())
            .map_err(|_| anyhow!("bw list collections printed something unexpected"))?;
    let matching: Vec<&Collection> = cols.iter().filter(|c| c.name == collection).collect();
    let col = match matching[..] {
        [c] => c,
        [] => bail!("your Bitwarden has no collection named {collection:?}"),
        _ => bail!("more than one collection is named {collection:?}: rename one in Bitwarden"),
    };
    let org = col
        .organization_id
        .clone()
        .ok_or_else(|| anyhow!("the {collection} collection belongs to no organization"))?;
    let items: Vec<ItemNames> = serde_json::from_str(
        owner
            .step(&["list", "items", "--collectionid", &col.id], None, &[])?
            .trim(),
    )
    .map_err(|_| anyhow!("bw list items printed something unexpected"))?;
    // Each name there, with the hash of its value (an item's password or notes, a field's
    // value).
    let mut have: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    for i in &items {
        let value = i
            .login
            .as_ref()
            .and_then(|l| l.password.as_ref())
            .or(i.notes.as_ref())
            .map(|v| digest(v.expose()));
        have.entry(i.name.clone()).or_insert(value);
        for f in i.fields.iter().flatten() {
            if let Some(n) = &f.name {
                have.entry(n.clone())
                    .or_insert(f.value.as_ref().map(|v| digest(v.expose())));
            }
        }
    }

    let mut added = 0;
    for e in &entries {
        if let Some(there) = have.get(&e.name) {
            if there
                .as_ref()
                .is_some_and(|d| *d != digest(e.value.expose()))
            {
                writeln!(
                    out,
                    "{} is in {collection} already, with a different value; left as it is \
                     (change it in Bitwarden if that one is stale)",
                    e.shown
                )?;
            } else {
                writeln!(out, "{} is in {collection} already; left as it is", e.shown)?;
            }
            continue;
        }
        let item = if e.file {
            json!({
                "organizationId": org, "collectionIds": [col.id], "folderId": null,
                "type": 2, "name": e.name, "notes": e.value.expose(), "favorite": false,
                "fields": [], "secureNote": {"type": 0}, "reprompt": 0,
            })
        } else {
            json!({
                "organizationId": org, "collectionIds": [col.id], "folderId": null,
                "type": 1, "name": e.name, "notes": null, "favorite": false, "fields": [],
                "login": {"uris": [], "username": null, "password": e.value.expose(), "totp": null},
                "reprompt": 0,
            })
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&item)?);
        owner
            .step(
                &["create", "item"],
                Some(encoded.as_bytes()),
                &[e.value.expose(), &encoded],
            )
            .with_context(|| format!("adding {}", e.shown))?;
        writeln!(out, "added {} to {collection}", e.shown)?;
        added += 1;
    }
    if added > 0 {
        owner.step(&["sync"], None, &[])?;
    }
    writeln!(
        out,
        "done: {added} added. Machines read {collection} at once; move the session again."
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stub of the owner's `bw`: logs its argv and BW_SESSION, keeps what `create item` got
    /// on stdin, lists `collections.json` and `items.json`.
    const STUB: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'argv:'; for a in "$@"; do printf ' %s' "$a"; done; printf ' | session=%s\n' "$BW_SESSION"; } >> "$d/log"
case "$1 $2" in
  "sync "*) echo "Syncing complete." ;;
  "list collections") cat "$d/collections.json" ;;
  "list items") cat "$d/items.json" ;;
  "create item") n=$(ls "$d" | grep -c '^created'); cat > "$d/created-$n"; echo '{"id":"new"}' ;;
  *) echo "unknown" >&2; exit 2 ;;
esac
"#;

    fn stub() -> (tempfile::TempDir, OwnerBw) {
        let t = tempfile::tempdir().unwrap();
        let bw = t.path().join("bw");
        std::fs::write(&bw, STUB).unwrap();
        std::fs::set_permissions(&bw, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            t.path().join("collections.json"),
            r#"[{"id":"c-deploy","organizationId":"o-1","name":"Deploy"}]"#,
        )
        .unwrap();
        std::fs::write(
            t.path().join("items.json"),
            r#"[{"name":"HAVE_IT","type":1,"login":{"password":"x"}}]"#,
        )
        .unwrap();
        let owner = OwnerBw {
            bw,
            session: Secret::new("OWNER-SESSION-FAKE"),
            private_state: t.path().join("private"),
        };
        (t, owner)
    }

    #[test]
    fn env_arguments() {
        assert_eq!(
            parse_env_arg("~/.infra.env:A,B").unwrap(),
            (
                "~/.infra.env".to_owned(),
                vec!["A".to_owned(), "B".to_owned()]
            )
        );
        assert!(parse_env_arg("~/.infra.env").is_err());
        assert!(parse_env_arg("f:my-key").is_err());
        let home = Path::new("/home/user");
        assert_eq!(expand("~/.x", home), home.join(".x"));
        assert_eq!(expand("/abs", home), PathBuf::from("/abs"));
    }

    #[test]
    fn adds_keys_and_files_through_stdin_never_argv() {
        let (t, owner) = stub();
        let home = t.path().join("home");
        std::fs::create_dir_all(home.join(".state")).unwrap();
        std::fs::write(
            home.join(".infra.env"),
            "export A_TOKEN=VALUE-A-FAKE\nHAVE_IT=old\nUNRELATED=nope\n",
        )
        .unwrap();
        std::fs::write(home.join(".state/signing.key"), [0u8, 1, 2, 250, 255]).unwrap();
        let spec = Spec {
            env: vec![(
                "~/.infra.env".into(),
                home.join(".infra.env"),
                vec!["A_TOKEN".into(), "HAVE_IT".into()],
            )],
            files: vec![(
                "~/.state/signing.key".into(),
                home.join(".state/signing.key"),
            )],
        };
        let mut out = Vec::new();
        add(&owner, "Deploy", &spec, &home, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("added A_TOKEN (from ~/.infra.env) to Deploy"),
            "{out}"
        );
        assert!(
            out.contains(
                "HAVE_IT (from ~/.infra.env) is in Deploy already, with a different value"
            ),
            "{out}"
        );
        assert!(!out.contains("old") && !out.contains("\"x\""), "{out}");
        assert!(
            out.contains("added file ~/.state/signing.key to Deploy"),
            "{out}"
        );
        assert!(!out.contains("VALUE-A-FAKE"));
        let log = std::fs::read_to_string(t.path().join("log")).unwrap();
        assert!(!log.contains("VALUE-A-FAKE"), "no value on argv: {log}");
        assert!(!log.contains("UNRELATED"));
        assert!(log.contains("session=OWNER-SESSION-FAKE"));
        assert!(!log
            .lines()
            .any(|l| l.split(" | ").next().unwrap().contains("OWNER-SESSION")));
        let created: Vec<serde_json::Value> = (0..2)
            .map(|n| {
                let b64 = std::fs::read_to_string(t.path().join(format!("created-{n}"))).unwrap();
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .unwrap();
                serde_json::from_slice(&raw).unwrap()
            })
            .collect();
        assert_eq!(created[0]["name"], "A_TOKEN");
        assert_eq!(created[0]["login"]["password"], "VALUE-A-FAKE");
        assert_eq!(created[0]["collectionIds"][0], "c-deploy");
        assert_eq!(created[0]["organizationId"], "o-1");
        assert_eq!(created[1]["name"], "file:~/.state/signing.key");
        assert_eq!(created[1]["type"], 2);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(created[1]["notes"].as_str().unwrap())
            .unwrap();
        assert_eq!(bytes, [0u8, 1, 2, 250, 255]);
        assert!(
            !t.path().join("created-2").exists(),
            "HAVE_IT was not added"
        );
    }

    #[test]
    fn a_missing_name_adds_nothing() {
        let (t, owner) = stub();
        let home = t.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".x.env"), "A=1\n").unwrap();
        let spec = Spec {
            env: vec![(
                "~/.x.env".into(),
                home.join(".x.env"),
                vec!["A".into(), "B".into()],
            )],
            files: vec![],
        };
        let err = add(&owner, "Deploy", &spec, &home, &mut Vec::new()).unwrap_err();
        assert_eq!(err.to_string(), "~/.x.env has no B");
        assert!(!t.path().join("log").exists(), "bw never ran");
    }
}
