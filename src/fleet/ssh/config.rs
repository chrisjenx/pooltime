//! `~/.pooltime/ssh/config` and `~/.pooltime/ssh/known_hosts`: one OpenSSH `Host` block per
//! fleet machine that takes shells, reached with `pooltime ssh --proxy`, its host key pinned
//! from the fleet server. `pooltime ssh setup` adds one `Include` line for that file at the top
//! of `~/.ssh/config`; nothing else here ever touches the user's own SSH files.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::fleet::proto::SshHost;

/// The alias every machine also gets: `<name>.pooltime`.
pub const ALIAS_SUFFIX: &str = ".pooltime";

/// Where the generated files live.
#[derive(Clone, Debug)]
pub struct Files {
    pub dir: PathBuf,
    pub config: PathBuf,
    pub known_hosts: PathBuf,
}

impl Files {
    /// In `<pooltime home>/ssh`.
    pub fn in_home(pooltime_home: &Path) -> Files {
        let dir = pooltime_home.join("ssh");
        Files {
            config: dir.join("config"),
            known_hosts: dir.join("known_hosts"),
            dir,
        }
    }
}

/// `name`'s alias.
pub fn alias(name: &str) -> String {
    format!("{name}{ALIAS_SUFFIX}")
}

/// The `Host` names in an OpenSSH config's text (exact names only: patterns with `*`, `?` or
/// `!` are left out, since they don't claim a name the way an entry for it does).
pub fn host_names(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim();
        let (key, rest) = split_keyword(line);
        if !key.eq_ignore_ascii_case("host") {
            continue;
        }
        for tok in rest.split_whitespace() {
            let tok = tok.trim_matches('"');
            if !tok.is_empty() && !tok.contains(['*', '?', '!']) {
                out.insert(tok.to_ascii_lowercase());
            }
        }
    }
    out
}

/// `Keyword rest` or `Keyword=rest`, comments and blank lines giving an empty keyword.
fn split_keyword(line: &str) -> (&str, &str) {
    if line.is_empty() || line.starts_with('#') {
        return ("", "");
    }
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let rest = line[end..]
        .trim_start()
        .trim_start_matches('=')
        .trim_start();
    (&line[..end], rest)
}

/// The files an OpenSSH config's text includes (`Include`), as paths: relative ones are under
/// `ssh_dir`, `~` is `home`, and a last component with `*` is matched in its folder.
fn includes(text: &str, ssh_dir: &Path, home: &Path, skip: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in text.lines() {
        let (key, rest) = split_keyword(line.trim());
        if !key.eq_ignore_ascii_case("include") {
            continue;
        }
        for tok in rest.split_whitespace() {
            let tok = tok.trim_matches('"');
            let p = if let Some(r) = tok.strip_prefix("~/") {
                home.join(r)
            } else if tok.starts_with('/') {
                PathBuf::from(tok)
            } else {
                ssh_dir.join(tok)
            };
            if p == skip {
                continue;
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.contains('*') {
                let Some(dir) = p.parent() else { continue };
                let Ok(rd) = std::fs::read_dir(dir) else {
                    continue;
                };
                for e in rd.flatten() {
                    if glob(&name, &e.file_name().to_string_lossy()) {
                        out.push(e.path());
                    }
                }
            } else {
                out.push(p);
            }
        }
    }
    out
}

/// `pattern` (`*` any run, `?` one character) matches all of `text`.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || (p[pi] != '*' && p[pi] == t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// The names the user's own `~/.ssh/config` (and the files it includes, one level, besides
/// ours) already has `Host` entries for.
pub fn user_host_names(ssh_dir: &Path, home: &Path, ours: &Path) -> BTreeSet<String> {
    let main = ssh_dir.join("config");
    let Ok(text) = std::fs::read_to_string(&main) else {
        return BTreeSet::new();
    };
    let mut names = host_names(&text);
    for inc in includes(&text, ssh_dir, home, ours) {
        if let Ok(t) = std::fs::read_to_string(&inc) {
            names.extend(host_names(&t));
        }
    }
    names
}

/// `s` quoted for `sh -c` (OpenSSH runs a `ProxyCommand` with the user's shell), with `%`
/// doubled for OpenSSH's own expansion.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''")).replace('%', "%%")
}

/// A path for a config value: in double quotes when it has a space.
fn config_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s.contains(char::is_whitespace) {
        format!("\"{s}\"")
    } else {
        s.into_owned()
    }
}

/// What [`render`] needs besides the hosts.
#[derive(Clone, Debug)]
pub struct RenderOpts<'a> {
    /// This binary, for `ProxyCommand`.
    pub exe: &'a Path,
    /// `POOLTIME_HOME` to pass on, when it is set (not the default `~/.pooltime`).
    pub pooltime_home: Option<&'a Path>,
    pub known_hosts: &'a Path,
    /// This machine's own fleet name: left out.
    pub me: Option<&'a str>,
    /// This machine is marked `local` (the owner's laptop).
    pub me_local: bool,
    /// The fleet server said where machines are: without, no local machines line is written
    /// (so the laptop the guard names is kept).
    pub locations: bool,
    /// Names the user's `~/.ssh/config` already has entries for: only the alias is ours.
    pub taken: &'a BTreeSet<String>,
}

/// What was written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    pub config: String,
    pub known_hosts: String,
    /// Each machine, with the names its block answers to.
    pub machines: Vec<(String, Vec<String>)>,
    /// Machines whose fleet name the user's own config already has (reached by alias only).
    pub clashing: Vec<String>,
}

/// The config and known_hosts for `hosts`.
pub fn render(hosts: &[SshHost], o: &RenderOpts<'_>) -> Rendered {
    let mut r = Rendered::default();
    r.config.push_str(
        "# Written by pooltime (pooltime ssh config): shells on fleet machines through the fleet\n\
         # server. Rewritten on every pooltime ssh run, so changes here are lost.\n",
    );
    // Only plain names and exactly one Ed25519 key each: a key line goes into known_hosts as
    // it is, so a server (or an agent) can't slip in a second line or a marker there.
    let mut sorted: Vec<(&SshHost, String)> = hosts
        .iter()
        .filter(|h| crate::fleet::server::auth::valid_name(&h.name) && !super::alias_like(&h.name))
        .filter_map(|h| crate::fleet::ssh::hostkey::valid_public(&h.host_key).map(|k| (h, k)))
        .collect();
    sorted.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    // Every fleet machine, this one too: the same list on every machine, for the classifier
    // rules ([`fleet_machines`]).
    let mut all: Vec<&str> = sorted.iter().map(|(h, _)| h.name.as_str()).collect();
    if let Some(me) = o.me.filter(|m| crate::fleet::server::auth::valid_name(m)) {
        all.push(me);
    }
    all.sort_unstable();
    all.dedup();
    r.config
        .push_str(&format!("{MACHINES_LINE}{}\n", all.join(" ")));
    // The ones marked `local` (the owner's laptop), for the `secrets add` rules ([`fleet_locals`]).
    let local = Some(crate::fleet::proto::MachineLocation::Local);
    let mut locals: Vec<&str> = sorted
        .iter()
        .filter(|(h, _)| h.location == local)
        .map(|(h, _)| h.name.as_str())
        .collect();
    if let Some(me) =
        o.me.filter(|m| o.me_local && crate::fleet::server::auth::valid_name(m))
    {
        locals.push(me);
    }
    locals.sort_unstable();
    locals.dedup();
    if o.locations {
        r.config
            .push_str(&format!("{LOCALS_LINE}{}\n", locals.join(" ")).replace(": \n", ":\n"));
    }
    let sorted: Vec<(&SshHost, String)> = sorted
        .into_iter()
        .filter(|(h, _)| o.me != Some(h.name.as_str()))
        .collect();
    let env = o
        .pooltime_home
        .map(|h| format!("env POOLTIME_HOME={} ", sh_quote(&h.to_string_lossy())))
        .unwrap_or_default();
    for (h, key) in sorted {
        let a = alias(&h.name);
        let mut names = Vec::new();
        if o.taken.contains(&h.name.to_ascii_lowercase()) {
            r.clashing.push(h.name.clone());
        } else {
            names.push(h.name.clone());
        }
        names.push(a.clone());
        r.config.push_str(&format!(
            "\nHost {names}\n    \
             ProxyCommand {env}{exe} ssh --proxy {name}\n    \
             HostKeyAlias {a}\n    \
             UserKnownHostsFile {kh}\n    \
             GlobalKnownHostsFile /dev/null\n    \
             StrictHostKeyChecking yes\n    \
             UpdateHostKeys no\n    \
             CheckHostIP no\n    \
             PubkeyAuthentication no\n    \
             PasswordAuthentication no\n    \
             KbdInteractiveAuthentication no\n    \
             IdentityAgent none\n    \
             ForwardAgent no\n    \
             ForwardX11 no\n    \
             ControlMaster no\n    \
             ControlPath none\n    \
             ServerAliveInterval 30\n    \
             ServerAliveCountMax 4\n    \
             LogLevel ERROR\n",
            names = names.join(" "),
            exe = sh_quote(&o.exe.to_string_lossy()),
            name = h.name,
            kh = config_path(o.known_hosts),
        ));
        r.known_hosts.push_str(&format!("{a} {key}\n"));
        r.machines.push((h.name.clone(), names));
    }
    // So nothing after the `Include` line in ~/.ssh/config reads as part of our last block.
    r.config.push_str("\nMatch all\n");
    r
}

/// The header line of the generated config that lists every fleet machine taking shells.
const MACHINES_LINE: &str = "# pooltime fleet machines: ";

/// The header line of the generated config that lists the fleet machines marked `local`.
const LOCALS_LINE: &str = "# pooltime local machines: ";

/// The fleet machines marked `local` a generated config lists (this one included), sorted;
/// `None` when `text` isn't one, or was written before it listed them.
pub fn fleet_locals(text: &str) -> Option<Vec<String>> {
    text.lines()
        .take(10)
        .find_map(|l| l.strip_prefix(LOCALS_LINE.trim_end()))
        .map(|rest| {
            rest.split_whitespace()
                .filter(|n| crate::fleet::server::auth::valid_name(n))
                .map(str::to_owned)
                .collect()
        })
}

/// The fleet machines a generated config lists (this one included), sorted; none when `text`
/// isn't one.
pub fn fleet_machines(text: &str) -> Vec<String> {
    text.lines()
        .take(10)
        .find_map(|l| l.strip_prefix(MACHINES_LINE))
        .map(|rest| {
            rest.split_whitespace()
                .filter(|n| crate::fleet::server::auth::valid_name(n))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Write `rendered` into `files` (0600, the folder 0700, atomically).
pub fn write(files: &Files, rendered: &Rendered) -> anyhow::Result<()> {
    crate::fsutil::create_private_dir(&files.dir)
        .with_context(|| format!("creating {}", files.dir.display()))?;
    crate::fsutil::atomic_write(&files.known_hosts, rendered.known_hosts.as_bytes(), 0o600)
        .with_context(|| format!("writing {}", files.known_hosts.display()))?;
    crate::fsutil::atomic_write(&files.config, rendered.config.as_bytes(), 0o600)
        .with_context(|| format!("writing {}", files.config.display()))?;
    Ok(())
}

/// How the `Include` line names our config: with `~` when it is under `home`.
pub fn include_line(config: &Path, home: &Path) -> String {
    let p = match config.strip_prefix(home) {
        Ok(rel) => format!("~/{}", rel.to_string_lossy()),
        Err(_) => config.to_string_lossy().into_owned(),
    };
    if p.contains(char::is_whitespace) {
        format!("Include \"{p}\"")
    } else {
        format!("Include {p}")
    }
}

/// Whether `text` (an OpenSSH config) includes our config already, however it is spelled.
fn has_include(text: &str, config: &Path, ssh_dir: &Path, home: &Path) -> bool {
    text.lines().any(|line| {
        let (key, rest) = split_keyword(line.trim());
        key.eq_ignore_ascii_case("include")
            && rest.split_whitespace().any(|tok| {
                let tok = tok.trim_matches('"');
                let p = if let Some(r) = tok.strip_prefix("~/") {
                    home.join(r)
                } else if tok.starts_with('/') {
                    PathBuf::from(tok)
                } else {
                    ssh_dir.join(tok)
                };
                p == config
            })
    })
}

/// What [`add_include`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Included {
    Already,
    /// Added; the file as it was is kept at this path (none when there was no file).
    Added {
        backup: Option<PathBuf>,
    },
}

/// Put an `Include` line for `config` at the top of `<ssh_dir>/config`, once. The rest of the
/// file stays as it is; the file as it was before the change is kept as `config.pooltime-bak`
/// (refreshed each time this changes it). The write is guarded: if something else changes the
/// file meanwhile, it is read again.
pub fn add_include(ssh_dir: &Path, home: &Path, config: &Path) -> anyhow::Result<Included> {
    use crate::fsutil::{guarded_patch, Busy, Patch, WriteOutcome};
    use std::os::unix::fs::PermissionsExt;
    let main = ssh_dir.join("config");
    if !ssh_dir.exists() {
        crate::fsutil::create_private_dir(ssh_dir)
            .with_context(|| format!("creating {}", ssh_dir.display()))?;
    }
    let b = ssh_dir.join("config.pooltime-bak");
    let mut backup = None;
    let line = include_line(config, home);
    let out = guarded_patch(&main, 0o600, 3, Busy::WRITE, |current| {
        // Read as text only to look for the line: what is written back keeps every byte, UTF-8
        // or not (a comment in another encoding stays as it was).
        if current.is_some_and(|c| has_include(&String::from_utf8_lossy(c), config, ssh_dir, home))
        {
            return Ok(Patch::Unchanged);
        }
        backup = None;
        if let Some(c) = current {
            let mode = std::fs::metadata(&main)
                .map(|m| m.permissions().mode() & 0o777)
                .unwrap_or(0o600);
            crate::fsutil::atomic_write(&b, c, mode)
                .with_context(|| format!("writing {}", b.display()))?;
            backup = Some(b.clone());
        }
        let mut out = format!(
            "# Added by pooltime ssh setup: fleet machines through the fleet server.\n{line}\n\n"
        )
        .into_bytes();
        out.extend_from_slice(current.unwrap_or_default());
        Ok(Patch::Write(out))
    })
    .with_context(|| format!("writing {}", main.display()))?;
    match out {
        WriteOutcome::Unchanged => Ok(Included::Already),
        WriteOutcome::Written => Ok(Included::Added { backup }),
        WriteOutcome::GaveUp => anyhow::bail!(
            "{} kept changing; the Include line was not added",
            main.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> String {
        let mut k = [0u8; 32];
        for (i, b) in name.bytes().enumerate().take(32) {
            k[i] = b;
        }
        crate::fleet::ssh::hostkey::public_from_bytes(k)
    }

    fn host(name: &str) -> SshHost {
        SshHost {
            name: name.into(),
            host_key: key(name),
            online: true,
            location: None,
        }
    }

    #[test]
    fn host_names_are_exact_names_only() {
        let text = "Host mini-1 192.0.2.10\n  HostName 192.0.2.10\nHost=build.example\nhost *.lan !x\n# Host commented\nMatch host other\n";
        let names = host_names(text);
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["192.0.2.10", "build.example", "mini-1"]
        );
    }

    #[test]
    fn a_name_the_user_has_is_reached_by_its_alias_only() {
        let taken: BTreeSet<String> = ["mini-1".to_owned()].into();
        let kh = PathBuf::from("/home/user/.pooltime/ssh/known_hosts");
        let r = render(
            &[host("mini-2"), host("mini-1"), host("laptop")],
            &RenderOpts {
                exe: Path::new("/opt/pooltime bin/pooltime"),
                pooltime_home: None,
                known_hosts: &kh,
                me: Some("laptop"),
                me_local: false,
                locations: false,
                taken: &taken,
            },
        );
        assert_eq!(
            r.machines,
            [
                ("mini-1".to_owned(), vec!["mini-1.pooltime".to_owned()]),
                (
                    "mini-2".to_owned(),
                    vec!["mini-2".to_owned(), "mini-2.pooltime".to_owned()]
                ),
            ]
        );
        assert_eq!(r.clashing, ["mini-1"]);
        assert!(
            r.config.contains("\nHost mini-1.pooltime\n"),
            "{}",
            r.config
        );
        assert!(r.config.contains("\nHost mini-2 mini-2.pooltime\n"));
        assert!(r
            .config
            .contains("ProxyCommand '/opt/pooltime bin/pooltime' ssh --proxy mini-2\n"));
        assert!(r.config.contains("HostKeyAlias mini-2.pooltime\n"));
        assert!(r.config.contains("StrictHostKeyChecking yes\n"));
        assert!(!r.config.contains("Host laptop"));
        assert!(r.config.ends_with("\nMatch all\n"));
        assert_eq!(
            r.known_hosts,
            format!(
                "mini-1.pooltime {}\nmini-2.pooltime {}\n",
                key("mini-1"),
                key("mini-2")
            )
        );
        // Every machine, this one too, for the classifier rules.
        assert_eq!(fleet_machines(&r.config), ["laptop", "mini-1", "mini-2"]);
    }

    #[test]
    fn the_machines_marked_local_are_listed_for_the_guard() {
        use crate::fleet::proto::MachineLocation::{Local, Remote};
        let kh = PathBuf::from("/home/user/.pooltime/ssh/known_hosts");
        let at = |hosts: &[SshHost], me: Option<&str>, me_local: bool| {
            render(
                hosts,
                &RenderOpts {
                    exe: Path::new("/usr/local/bin/pooltime"),
                    pooltime_home: None,
                    known_hosts: &kh,
                    me,
                    me_local,
                    locations: true,
                    taken: &BTreeSet::new(),
                },
            )
            .config
        };
        let with = |name: &str, l| SshHost {
            location: Some(l),
            ..host(name)
        };
        // Seen from a mini: the laptop is another host, marked local.
        let c = at(
            &[
                with("laptop", Local),
                with("mini-2", Remote),
                host("mini-3"),
            ],
            Some("mini-1"),
            false,
        );
        assert_eq!(fleet_locals(&c), Some(vec!["laptop".to_owned()]));
        // Seen from the laptop itself, which the hosts leave out.
        let c = at(&[host("mini-1")], Some("laptop"), true);
        assert_eq!(fleet_locals(&c), Some(vec!["laptop".to_owned()]));
        // None marked, or several: listed as they are.
        assert_eq!(
            fleet_locals(&at(&[host("mini-1")], Some("m"), false)),
            Some(vec![])
        );
        let c = at(&[with("a", Local), with("b", Local)], None, false);
        assert_eq!(fleet_locals(&c), Some(vec!["a".to_owned(), "b".to_owned()]));
        // A server that doesn't say where machines are: not known.
        let c = render(
            &[with("laptop", Local)],
            &RenderOpts {
                exe: Path::new("/usr/local/bin/pooltime"),
                pooltime_home: None,
                known_hosts: &kh,
                me: None,
                me_local: false,
                locations: false,
                taken: &BTreeSet::new(),
            },
        )
        .config;
        assert_eq!(fleet_locals(&c), None);
        // A config from before the line: not known.
        assert_eq!(fleet_locals("# pooltime fleet machines: a b\n"), None);
    }

    #[test]
    fn pooltime_home_and_odd_paths_are_quoted() {
        let taken = BTreeSet::new();
        let kh = PathBuf::from("/tmp/a b/known_hosts");
        let r = render(
            &[host("m")],
            &RenderOpts {
                exe: Path::new("/x/it's%pooltime"),
                pooltime_home: Some(Path::new("/tmp/a b")),
                known_hosts: &kh,
                me: None,
                me_local: false,
                locations: false,
                taken: &taken,
            },
        );
        assert!(
            r.config.contains(
                r#"ProxyCommand env POOLTIME_HOME='/tmp/a b' '/x/it'\''s%%pooltime' ssh --proxy m"#
            ),
            "{}",
            r.config
        );
        assert!(r
            .config
            .contains("UserKnownHostsFile \"/tmp/a b/known_hosts\"\n"));
    }

    #[test]
    fn hosts_without_a_key_or_with_an_odd_name_are_left_out() {
        let taken = BTreeSet::new();
        let kh = PathBuf::from("/k");
        let mut nokey = host("a");
        nokey.host_key.clear();
        // A key with a second line, or a marker, would put more into known_hosts.
        let mut injected = host("inj");
        injected.host_key = format!("{}\n* ssh-ed25519 AAAAevil", key("inj"));
        let mut revoked = host("rev");
        revoked.host_key = format!("@revoked * {}", key("rev"));
        let mut ca = host("ca");
        ca.host_key = format!("@cert-authority * {}", key("ca"));
        let r = render(
            &[
                nokey,
                host("b c"),
                host("x.pooltime"),
                injected,
                revoked,
                ca,
                host("ok"),
            ],
            &RenderOpts {
                exe: Path::new("/p"),
                pooltime_home: None,
                known_hosts: &kh,
                me: None,
                me_local: false,
                locations: false,
                taken: &taken,
            },
        );
        assert_eq!(r.machines.len(), 1);
        assert_eq!(r.machines[0].0, "ok");
        assert_eq!(r.known_hosts, format!("ok.pooltime {}\n", key("ok")));
        assert_eq!(r.known_hosts.lines().count(), 1);
        assert!(!r.known_hosts.contains('@'));
    }

    #[test]
    fn user_names_come_from_the_config_and_its_includes() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let ssh = home.join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        let ours = home.join(".pooltime/ssh/config");
        std::fs::create_dir_all(ours.parent().unwrap()).unwrap();
        std::fs::write(&ours, "Host fromours\n").unwrap();
        std::fs::write(
            ssh.join("config"),
            "Include ~/.pooltime/ssh/config\nInclude config.d/*.conf\nHost mini-1\n",
        )
        .unwrap();
        std::fs::write(ssh.join("config.d/a.conf"), "Host mini-2\n").unwrap();
        std::fs::write(ssh.join("config.d/b.txt"), "Host skipped\n").unwrap();
        let names = user_host_names(&ssh, home, &ours);
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["mini-1", "mini-2"]);
    }

    #[test]
    fn the_include_goes_on_top_once_and_the_rest_stays() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let ssh = home.join(".ssh");
        std::fs::create_dir(&ssh).unwrap();
        let main = ssh.join("config");
        let before = "Host mini-1\n    HostName 192.0.2.10\n";
        std::fs::write(&main, before).unwrap();
        std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o644)).unwrap();
        let ours = home.join(".pooltime/ssh/config");
        let got = add_include(&ssh, home, &ours).unwrap();
        assert_eq!(
            got,
            Included::Added {
                backup: Some(ssh.join("config.pooltime-bak"))
            }
        );
        let after = std::fs::read_to_string(&main).unwrap();
        assert!(
            after.starts_with("# Added by pooltime ssh setup"),
            "{after}"
        );
        assert!(after.contains("\nInclude ~/.pooltime/ssh/config\n\n"));
        assert!(after.ends_with(before));
        assert_eq!(
            std::fs::read_to_string(ssh.join("config.pooltime-bak")).unwrap(),
            before
        );
        let mode = std::fs::metadata(&main).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
        assert_eq!(add_include(&ssh, home, &ours).unwrap(), Included::Already);
        assert_eq!(std::fs::read_to_string(&main).unwrap(), after);
        // Spelled another way by hand, it is still there.
        std::fs::write(&main, format!("include {}\n", ours.display())).unwrap();
        assert_eq!(add_include(&ssh, home, &ours).unwrap(), Included::Already);
        // Taken out by hand and added again: the backup is the file as it was just before.
        let edited = "Host mini-3\n";
        std::fs::write(&main, edited).unwrap();
        assert!(matches!(
            add_include(&ssh, home, &ours).unwrap(),
            Included::Added { .. }
        ));
        assert_eq!(
            std::fs::read_to_string(ssh.join("config.pooltime-bak")).unwrap(),
            edited
        );
    }

    #[test]
    fn bytes_that_are_not_utf8_are_kept() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let ssh = home.join(".ssh");
        std::fs::create_dir(&ssh).unwrap();
        let main = ssh.join("config");
        // A Latin-1 comment: lossy UTF-8 would turn the 0xe9 into U+FFFD.
        let before = b"# caf\xe9\nHost mini-1\n    HostName 192.0.2.10\n".to_vec();
        std::fs::write(&main, &before).unwrap();
        let ours = home.join(".pooltime/ssh/config");
        assert!(matches!(
            add_include(&ssh, home, &ours).unwrap(),
            Included::Added { .. }
        ));
        let after = std::fs::read(&main).unwrap();
        assert!(after.ends_with(&before));
        assert_eq!(
            std::fs::read(ssh.join("config.pooltime-bak")).unwrap(),
            before
        );
        assert_eq!(add_include(&ssh, home, &ours).unwrap(), Included::Already);
        assert_eq!(std::fs::read(&main).unwrap(), after);
    }

    #[test]
    fn no_ssh_folder_yet_makes_one() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let ssh = home.join(".ssh");
        let ours = home.join(".pooltime/ssh/config");
        assert_eq!(
            add_include(&ssh, home, &ours).unwrap(),
            Included::Added { backup: None }
        );
        let mode = std::fs::metadata(&ssh).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert!(std::fs::read_to_string(ssh.join("config"))
            .unwrap()
            .contains("Include ~/.pooltime/ssh/config"));
    }
}
