//! Sending a moved session's files straight to the target with rsync over fleet SSH, instead of
//! in the pack through the server. Only the transfer changes: the source still stops the
//! session, picks its files and writes their manifest; the files go first, then a pack holding
//! only the manifest ([`super::pack::write_manifest`]), so the server's part of the move is as
//! it was and the target takes the files from its inbox ([`super::inbox`]) instead of the pack.
//!
//! - The files are gathered in a folder of links (`<agent folder>/moves/<id>.out/`, the pack's
//!   layout: [`farm`]) with the list of them ([`LIST`]). rsync copies only the files listed
//!   (`--files-from`, never recursing), following the links (`-L`), with their modes and times;
//!   each is checked to be a plain file still just before ([`recheck`]), so a link whose file
//!   became a folder sends nothing of that folder.
//! - SSH goes through the fleet server's relay as `pooltime ssh` does: a config written for
//!   the move (`<id>.ssh/`) with the target's host key pinned from the server and
//!   `pooltime ssh --proxy` as its `ProxyCommand`. Never a direct connection.
//! - `ssh <target> "$POOLTIME_BIN" agent move-inbox <id>` makes the target's inbox and names it
//!   ([`super::inbox::open`]); rsync then copies into it.
//! - Anything that goes wrong (the target takes no shells from here, rsync or ssh missing,
//!   rsync failing after its tries, the files over [`RSYNC_MAX`]) is a reason for the whole
//!   pack instead, which the source makes and uploads as before ([`Fallback`]). What the
//!   owner sees of it says no paths or file names ([`reason`]).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use super::looked::Looked;
use super::pack::Sent;
use crate::fleet::proto::SshHost;
use crate::fleet::ssh::client::Creds;
use crate::fleet::ssh::config::{self, Files, RenderOpts};

/// The most a move copies with rsync, in all (the code bundle, conversation and ignored files):
/// past it the move sends the pack instead.
pub const RSYNC_MAX: u64 = 10 << 30;
/// rsync gives up when nothing moves for this long (`--timeout`).
const IO_TIMEOUT: Duration = Duration::from_secs(300);
/// The longest the inbox command may take.
const INBOX_TIMEOUT: Duration = Duration::from_secs(90);
/// Tries of the inbox command, and of rsync (it picks up where a cut one stopped).
const INBOX_TRIES: u32 = 2;
const COPY_TRIES: u32 = 3;

/// `10 GiB`, `41.0 MiB`.
pub fn size_word(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        let g = bytes as f64 / f64::from(1 << 30);
        if bytes.is_multiple_of(1 << 30) {
            format!("{} GiB", bytes >> 30)
        } else {
            format!("{g:.1} GiB")
        }
    } else {
        format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20))
    }
}

/// Why a move's files go as the pack instead of with rsync: said to the owner with the upload,
/// so it names no path or file (see [`reason`]).
#[derive(Debug)]
pub struct Fallback(pub String);

impl std::fmt::Display for Fallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fallback {}

/// What the owner is told of `e` when the files go as the pack: a [`Fallback`]'s or a failed
/// rsync's own words (no paths, no file names; a home folder said `~`), else a plain reason, the
/// whole error going to this agent's log only.
pub fn reason(e: &anyhow::Error) -> String {
    for c in e.chain() {
        if let Some(f) = c.downcast_ref::<Fallback>() {
            return scrub(&f.0);
        }
        if let Some(c) = c.downcast_ref::<Copy>() {
            return scrub(&c.why);
        }
    }
    tracing::warn!(error = %format!("{e:#}"), "rsync over ssh could not be set up");
    "rsync over ssh could not be set up here (this machine's agent log says why)".into()
}

/// [`reason`]'s words for `e` without the log line: a [`Fallback`]'s or a failed rsync's own
/// words, else the error's.
pub fn reason_of(e: &anyhow::Error) -> String {
    for c in e.chain() {
        if let Some(f) = c.downcast_ref::<Fallback>() {
            return scrub(&f.0);
        }
    }
    scrub(&format!("{e:#}"))
}

/// `s` with this user's home folder said `~`.
fn scrub(s: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) => scrub_home(s, h.trim_end_matches('/')),
        Err(_) => s.to_owned(),
    }
}

/// `s` with `home` said `~` where it is a whole path: followed by `/`, a sentence's full stop or
/// nothing of a name (`/home/user` is not changed in `/home/username/x`).
fn scrub_home(s: &str, home: &str) -> String {
    if home.len() < 2 {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find(home) {
        let after = &rest[at + home.len()..];
        let mut next = after.chars();
        let whole = match next.next() {
            None | Some('/') => true,
            // A sentence's full stop: at the end, or before a space.
            Some('.') => next.next().is_none_or(char::is_whitespace),
            Some(c) => !(c.is_alphanumeric() || "_-+@".contains(c)),
        };
        out.push_str(&rest[..at]);
        out.push_str(if whole { "~" } else { home });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The list of the files in a [`farm`], relative to it and each ended by a NUL
/// (`--files-from`, `--from0`).
pub const LIST: &str = ".files";

/// Whether `name` is an executable file in a folder of `PATH`.
fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| {
            std::fs::metadata(d.join(name))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

/// Whether `rsync` and `ssh` are installed here (looked for once).
pub fn tools_found() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| on_path("rsync") && on_path("ssh"))
}

/// Gather the files in the folder `farm` (made empty, 0700; the code bundle may be in it
/// already) as links in the pack's layout: `ignored/<rel>` to `top/<rel>` and
/// `conversation/<name>` to where it is. A file gone (or not a plain file) is left out, as a pack
/// leaves it out. What is in it, the bundle included.
pub fn farm(
    farm: &Path,
    top: &Path,
    ignored: &[PathBuf],
    conv: &[(PathBuf, PathBuf)],
) -> Result<Sent> {
    use super::clean_rel;
    use std::os::unix::ffi::OsStrExt;
    let mut sent = Sent::default();
    let mut list: Vec<u8> = Vec::new();
    if let Ok(m) = std::fs::metadata(farm.join("code.bundle")) {
        sent.files += 1;
        sent.bytes += m.len();
        list.extend_from_slice(b"code.bundle\0");
    }
    let mut link = |from: &Path, name: &Path| -> Result<()> {
        if !super::pack::allowed(name) {
            bail!("a file to send has a bad name");
        }
        let Ok(m) = std::fs::symlink_metadata(from) else {
            return Ok(());
        };
        if m.is_symlink() {
            // Picked as a plain file, a link now: it could point anywhere (`~/.ssh`).
            bail!("a file to send became a link");
        }
        if !m.is_file() {
            return Ok(());
        }
        let to = farm.join(name);
        if let Some(parent) = to.parent() {
            super::create_dirs(parent)
                .map_err(|e| anyhow::anyhow!("making a folder: {}", e.root_cause()))?;
        }
        std::os::unix::fs::symlink(from, &to)
            .map_err(|e| anyhow::anyhow!("linking a file: {e}"))?;
        sent.files += 1;
        sent.bytes += m.len();
        list.extend_from_slice(name.as_os_str().as_bytes());
        list.push(0);
        Ok(())
    };
    for rel in ignored {
        if !clean_rel(rel) {
            bail!("an ignored file's path is not inside the checkout");
        }
        link(&top.join(rel), &Path::new("ignored").join(rel))?;
    }
    for (from, name) in conv {
        if !clean_rel(name) {
            bail!("a conversation file's name is not relative");
        }
        link(from, &Path::new("conversation").join(name))?;
    }
    crate::fsutil::atomic_write(&farm.join(LIST), &list, 0o600)
        .map_err(|e| anyhow::anyhow!("listing the files: {e}"))?;
    Ok(sent)
}

/// The list, in the farm, of its files that were looked through for secrets ([`Looked`]).
const LOOKED: &str = ".looked";

/// Keep in `farm` how its files were looked at, for [`recheck`].
pub fn keep_looked(farm: &Path, looked: &[Looked]) -> Result<()> {
    crate::fsutil::atomic_write(&farm.join(LOOKED), &serde_json::to_vec(looked)?, 0o600)
        .map_err(|e| anyhow::anyhow!("listing the files looked at: {e}"))
}

/// Check, just before rsync reads them, that every file listed in `farm` is a plain file
/// still, not a link: one that became a folder, a link (which could point anywhere, `~/.ssh`)
/// or anything else, or went, sends the pack instead. So does one changed since it was looked
/// through that holds a secret now ([`Looked::may_go`]): the pack gathers again, and leaves it.
pub fn recheck(farm: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let list = std::fs::read(farm.join(LIST))
        .map_err(|e| Fallback(format!("reading the list of files to send: {e}")))?;
    let changed = || -> anyhow::Error {
        Fallback(
            "a file to send changed into something else (a folder or a link), or went, before \
             it was copied"
                .into(),
        )
        .into()
    };
    for name in list.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let at = farm.join(std::ffi::OsStr::from_bytes(name));
        let m = std::fs::symlink_metadata(&at).map_err(|_| changed())?;
        // The farm's own link to the file (the bundle is a file there): the file itself must be
        // a plain one, not a link.
        let file = if m.is_symlink() {
            std::fs::read_link(&at).map_err(|_| changed())?
        } else {
            at
        };
        if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
            return Err(changed());
        }
    }
    still_clean(farm)
}

/// Check that no file of `farm` turned into a secret since it was looked through: before rsync
/// reads them, and after, for one written while it ran.
fn still_clean(farm: &Path) -> Result<()> {
    let looked = std::fs::read(farm.join(LOOKED))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<Looked>>(&b).ok())
        .ok_or_else(|| Fallback("the list of files looked at can't be read".into()))?;
    if !looked.iter().all(Looked::may_go) {
        return Err(Fallback("a file to send changed and holds a secret now".into()).into());
    }
    Ok(())
}

/// Where the machines' host keys come from.
pub enum Hosts {
    /// The fleet server's list (`GET /fleet/v1/ssh/hosts`), with this agent's token.
    Server(Creds),
    /// A fixed list, this machine's name (tests).
    Fixed(Vec<SshHost>, String),
}

/// How a source reaches a target with ssh and rsync.
pub struct Ship {
    pub hosts: Hosts,
    /// This pooltime binary (`ProxyCommand`).
    pub exe: PathBuf,
    /// Its home, passed on to the proxy.
    pub pooltime_home: PathBuf,
    pub ssh: PathBuf,
    pub rsync: PathBuf,
    /// More environment for ssh and rsync (tests).
    pub env: Vec<(String, String)>,
    /// The first pause between tries (doubled each time).
    pub pause: Duration,
}

impl Ship {
    /// The agent `cfg`'s (its pooltime home `pooltime_home`): `None` when it takes no shells
    /// (a machine asking for one must take them too) or rsync or ssh is missing here.
    pub fn for_agent(
        cfg: &crate::fleet::agent::config::AgentConfig,
        pooltime_home: &Path,
    ) -> Option<Ship> {
        if !cfg.shell.enabled || !tools_found() {
            return None;
        }
        Some(Ship {
            hosts: Hosts::Server(Creds {
                server: cfg.server.clone(),
                token: cfg.token.clone(),
                trust: cfg.trust,
                cert: cfg.cert.clone(),
                machine: Some(cfg.machine.clone()),
            }),
            exe: crate::fsutil::current_bin().ok()?,
            pooltime_home: pooltime_home.to_path_buf(),
            ssh: "ssh".into(),
            rsync: "rsync".into(),
            env: Vec::new(),
            pause: Duration::from_secs(5),
        })
    }

    /// Write the SSH config for `machine` into `dir` (0700): its host key pinned, reached
    /// through the fleet server. Its path.
    async fn config(&self, dir: &Path, machine: &str) -> Result<PathBuf> {
        let (hosts, me) = match &self.hosts {
            Hosts::Server(creds) => {
                let h = creds
                    .hosts()
                    .await
                    .context("asking the fleet server for the machines' host keys")?;
                (h.hosts, h.me.or_else(|| creds.machine.clone()))
            }
            Hosts::Fixed(hosts, me) => (hosts.clone(), Some(me.clone())),
        };
        let files = Files {
            dir: dir.to_path_buf(),
            config: dir.join("config"),
            known_hosts: dir.join("known_hosts"),
        };
        let rendered = config::render(
            &hosts,
            &RenderOpts {
                exe: &self.exe,
                pooltime_home: Some(&self.pooltime_home),
                known_hosts: &files.known_hosts,
                me: me.as_deref(),
                me_local: false,
                locations: false,
                taken: &Default::default(),
            },
        );
        if !rendered.machines.iter().any(|(m, _)| m == machine) {
            return Err(Fallback(format!(
                "{machine} takes no shells through the fleet server"
            ))
            .into());
        }
        config::write(&files, &rendered)?;
        Ok(files.config)
    }

    /// How git reaches `machine` over fleet SSH ([`super::gitssh`]), with the SSH config written
    /// into `dir`.
    pub async fn git_ssh(&self, dir: &Path, machine: &str) -> Result<GitSsh> {
        let config = self.config(dir, machine).await?;
        let words = self.ssh_words(&config);
        if words
            .iter()
            .any(|w| w.contains(|c: char| c.is_whitespace() || c == '\'' || c == '"'))
        {
            return Err(Fallback(
                "the agent's folder has a space or a quote in its path, which git can't pass to \
                 ssh"
                .into(),
            )
            .into());
        }
        Ok(GitSsh {
            command: words.join(" "),
            alias: config::alias(machine),
            env: self.env.clone(),
        })
    }

    /// `ssh -F <config> -o BatchMode=yes`, as one word list.
    fn ssh_words(&self, config: &Path) -> Vec<String> {
        vec![
            self.ssh.to_string_lossy().into_owned(),
            "-F".into(),
            config.to_string_lossy().into_owned(),
            "-o".into(),
            "BatchMode=yes".into(),
        ]
    }

    /// Ask `machine` (by its config `config`) to make move `id`'s inbox: its path there.
    async fn inbox(&self, config: &Path, machine: &str, id: &str) -> Result<String> {
        let words = self.ssh_words(config);
        let mut cmd = tokio::process::Command::new(&words[0]);
        cmd.args(&words[1..])
            .arg("--")
            .arg(config::alias(machine))
            .arg(format!("\"$POOLTIME_BIN\" agent move-inbox {id}"))
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let out = tokio::time::timeout(INBOX_TIMEOUT, cmd.output())
            .await
            .map_err(|_| Fallback(format!("ssh to {machine} did not answer in time")))?
            .map_err(|e| Fallback(format!("running ssh: {e}")))?;
        if !out.status.success() {
            return Err(Fallback(failure("ssh", out.status.code(), &out.stderr, machine)).into());
        }
        inbox_path(&String::from_utf8_lossy(&out.stdout), id)
            .map_err(|e| Fallback(format!("{e}")).into())
    }

    /// rsync the folder `from` (links followed) into `to` on `machine`.
    async fn copy(&self, config: &Path, machine: &str, from: &Path, to: &str) -> Result<()> {
        let out = tokio::process::Command::new(&self.rsync)
            .args(rsync_args(&self.ssh_words(config), from, machine, to))
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| Fallback(format!("running rsync: {e}")))?;
        if !out.status.success() {
            return Err(Copy {
                code: out.status.code(),
                why: failure("rsync", out.status.code(), &out.stderr, machine),
            }
            .into());
        }
        Ok(())
    }

    /// Send the folder `from` to move `id`'s inbox on `machine`, with the SSH config written
    /// into `dir`: make the inbox there (tried twice), then rsync into it (three times: a cut
    /// connection picks up where it was).
    pub async fn send(&self, dir: &Path, machine: &str, id: &str, from: &Path) -> Result<()> {
        let config = self.config(dir, machine).await?;
        if self
            .ssh_words(&config)
            .iter()
            .any(|w| w.contains(|c: char| c.is_whitespace() || c == '\'' || c == '"'))
        {
            return Err(Fallback("the agent's folder has a space or a quote in its path, which rsync can't pass to ssh".into()).into());
        }
        let mut pause = self.pause;
        let mut tries = 0;
        let to = loop {
            tries += 1;
            match self.inbox(&config, machine, id).await {
                Ok(to) => break to,
                Err(e) if tries >= INBOX_TRIES => {
                    return Err(Fallback(format!(
                        "asking {machine} for the move's inbox: {}",
                        reason(&e)
                    ))
                    .into())
                }
                Err(e) => {
                    tracing::info!(move_id = %id, "asking for the move's inbox: {e:#}; trying again");
                    tokio::time::sleep(pause).await;
                    pause *= 2;
                }
            }
        };
        let mut pause = self.pause;
        let mut tries = 0;
        loop {
            tries += 1;
            recheck(from)?;
            match self.copy(&config, machine, from, &to).await {
                // Else the pack goes, and the target drops this copy once it has that.
                Ok(()) => return still_clean(from),
                Err(e) => {
                    let again = e.downcast_ref::<Copy>().is_some_and(Copy::passing);
                    if !again || tries >= COPY_TRIES {
                        return Err(e);
                    }
                    tracing::info!(move_id = %id, "rsync to {machine}: {e:#}; trying again");
                    tokio::time::sleep(pause).await;
                    pause *= 2;
                }
            }
        }
    }
}

/// How git reaches another machine over fleet SSH: `GIT_SSH_COMMAND` (the move's own config,
/// through the fleet server) and the machine's host alias in it.
#[derive(Clone, Debug)]
pub struct GitSsh {
    pub command: String,
    pub alias: String,
    /// More environment for git and ssh (tests).
    pub env: Vec<(String, String)>,
}

/// A failed rsync: its exit code and what it means.
#[derive(Debug)]
struct Copy {
    code: Option<i32>,
    why: String,
}

impl std::fmt::Display for Copy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Copy {}

impl Copy {
    /// A failure trying again may get past: the connection (socket, stream, timeout, ssh). macOS's
    /// rsync also says 20 when it writes to an ssh that is just gone (SIGPIPE), and 16 when ssh
    /// was killed.
    fn passing(&self) -> bool {
        matches!(self.code, Some(10 | 12 | 16 | 20 | 30 | 35 | 255) | None)
    }
}

/// rsync's arguments: only the files [`LIST`]ed (never recursing into a folder), links
/// followed, times and modes kept, a cut file kept to pick up from, over `ssh` (its words).
fn rsync_args(ssh: &[String], from: &Path, machine: &str, to: &str) -> Vec<std::ffi::OsString> {
    let mut src = from.as_os_str().to_owned();
    src.push("/");
    let mut list = std::ffi::OsString::from("--files-from=");
    list.push(from.join(LIST));
    vec![
        "--from0".into(),
        list,
        "-L".into(),
        "-t".into(),
        "-p".into(),
        "--partial".into(),
        format!("--timeout={}", IO_TIMEOUT.as_secs()).into(),
        "-e".into(),
        ssh.join(" ").into(),
        src,
        format!("{}:{}/", config::alias(machine), to.trim_end_matches('/')).into(),
    ]
}

/// The inbox path the target printed (its last line): absolute, move `id`'s, and only of
/// characters rsync passes through a remote shell unquoted.
fn inbox_path(stdout: &str, id: &str) -> Result<String> {
    let line = stdout
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .context("the target named no inbox")?;
    if !line.starts_with('/') || !line.ends_with(&format!("/{id}.{}", super::inbox::EXT)) {
        bail!("the target named an odd inbox");
    }
    if !line
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._+-@,".contains(&b))
    {
        bail!("the target's agent folder has a space or another character rsync can't pass");
    }
    Ok(line.to_owned())
}

/// What a failed `what` (ssh or rsync) with exit `code` means, for the owner: pooltime's own
/// line from the proxy when there is one (never a file name), else the code's meaning.
fn failure(what: &str, code: Option<i32>, stderr: &[u8], machine: &str) -> String {
    let err = String::from_utf8_lossy(stderr);
    if let Some(l) = err.lines().find(|l| l.starts_with("pooltime ssh:")) {
        let l: String = l.chars().take(300).collect();
        return format!("{what} failed: {l}");
    }
    if err.contains("move-inbox") || err.contains("unrecognized subcommand") {
        return format!("{what} failed: the pooltime on {machine} can't take a move's files");
    }
    if err.contains("command not found") {
        return format!(
            "{what} failed: rsync is missing on {machine}, or its startup files print something"
        );
    }
    let meaning = match code {
        None => "it was stopped",
        Some(1) => "a usage error (an option the other side's rsync lacks)",
        Some(2) => "the two rsyncs don't speak the same protocol",
        Some(3 | 11) => "it could not write the files there",
        Some(5) => "it could not start (a startup file that prints something breaks it)",
        Some(10) => "the connection broke",
        Some(12) => "the connection broke, or the other side is not rsync",
        Some(16) => "ssh was stopped",
        Some(20) => "the connection broke, or it was stopped",
        Some(23) => "some files could not be copied",
        Some(24) => "some files vanished while they were copied",
        Some(30) => "nothing moved for 5 minutes",
        Some(35) => "the other side did not answer",
        Some(255) => "ssh could not connect through the fleet server",
        Some(_) => "it failed",
    };
    match code {
        Some(c) => format!("{what} failed (exit {c}): {meaning}"),
        None => format!("{what} failed: {meaning}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_well() {
        assert_eq!(size_word(RSYNC_MAX), "10 GiB");
        assert_eq!(size_word(3 << 29), "1.5 GiB");
        assert_eq!(size_word(41 << 20), "41.0 MiB");
    }

    #[test]
    fn the_inbox_line_is_checked() {
        let id = "m0123456789abcdef";
        let p = format!("/Users/me/.pooltime/fleet/moves/{id}.in");
        assert_eq!(inbox_path(&format!("{p}\n"), id).unwrap(), p);
        // A startup file's noise before it is skipped.
        assert_eq!(inbox_path(&format!("welcome\n{p}\n\n"), id).unwrap(), p);
        let under = format!("/home/user/my_pooltime/fleet/moves/{id}.in");
        assert_eq!(inbox_path(&under, id).unwrap(), under);
        for bad in [
            String::new(),
            "relative/m0123456789abcdef.in".into(),
            "/Users/me/other.in".into(),
            format!("/Users/me/My Pooltime/fleet/moves/{id}.in"),
            format!("/tmp/$(x)/moves/{id}.in"),
            format!("/tmp/'x'/moves/{id}.in"),
        ] {
            assert!(inbox_path(&bad, id).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rsync_sends_only_the_listed_files_following_links_through_the_config() {
        let ssh = vec![
            "ssh".to_owned(),
            "-F".into(),
            "/s/m.ssh/config".into(),
            "-o".into(),
            "BatchMode=yes".into(),
        ];
        let args: Vec<String> = rsync_args(&ssh, Path::new("/s/m.out"), "mini-1", "/h/m.in/")
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "--from0",
                "--files-from=/s/m.out/.files",
                "-L",
                "-t",
                "-p",
                "--partial",
                "--timeout=300",
                "-e",
                "ssh -F /s/m.ssh/config -o BatchMode=yes",
                "/s/m.out/",
                "mini-1.pooltime:/h/m.in/",
            ]
        );
    }

    #[test]
    fn failures_say_why_without_file_names() {
        let f = failure(
            "ssh",
            Some(255),
            b"pooltime ssh: mini-1: mini-1 takes shells only from the machines in its [shell] allow_from\n",
            "mini-1",
        );
        assert!(f.contains("allow_from"), "{f}");
        let f = failure(
            "rsync",
            Some(23),
            b"rsync: open \"/Users/me/secret-plan.md\" failed\n",
            "mini-1",
        );
        assert!(!f.contains("secret-plan"), "{f}");
        assert!(f.contains("exit 23"), "{f}");
        let f = failure(
            "rsync",
            Some(12),
            b"zsh:1: command not found: rsync\n",
            "mini-1",
        );
        assert!(f.contains("rsync is missing on mini-1"), "{f}");
        // What the owner sees: a reason without paths; a home folder said `~`.
        let home = std::env::var("HOME").unwrap();
        let e = anyhow::Error::new(Fallback(format!("pooltime ssh: reading {home}/.x failed")));
        assert_eq!(reason(&e), "pooltime ssh: reading ~/.x failed");
        let e = anyhow::anyhow!("No such file").context(format!("creating {home}/secret-plan"));
        let r = reason(&e);
        assert!(!r.contains("secret-plan") && !r.contains(&home), "{r}");
        // Only a whole home folder is said `~`.
        assert_eq!(
            scrub_home("/home/user/x, /home/username/y, /home/user", "/home/user"),
            "~/x, /home/username/y, ~"
        );
        assert_eq!(
            scrub_home("at /home/user: gone", "/home/user"),
            "at ~: gone"
        );
        assert_eq!(
            scrub_home("in /home/user. Then /home/user.", "/home/user"),
            "in ~. Then ~."
        );
        assert_eq!(
            scrub_home("/home/user.old/x", "/home/user"),
            "/home/user.old/x"
        );
        let passing = |code| {
            let why = String::new();
            Copy { code, why }.passing()
        };
        for cut in [Some(12), Some(16), Some(20), Some(255), None] {
            assert!(passing(cut), "{cut:?}");
        }
        assert!(!passing(Some(23)));
    }

    #[test]
    fn the_farm_links_what_is_there_in_the_pack_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        let put = |p: &Path, b: &[u8]| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b).unwrap();
        };
        put(&top.join("notes/plan.md"), b"plan");
        put(&tmp.path().join("t.jsonl"), b"{}\n");
        let task = tmp.path().join("task.json");
        put(&task, b"{}");
        let farm_dir = tmp.path().join("m.out");
        std::fs::create_dir(&farm_dir).unwrap();
        put(&farm_dir.join("code.bundle"), b"bundle");
        let sent = farm(
            &farm_dir,
            &top,
            &["notes/plan.md".into(), "gone.txt".into()],
            &[
                (tmp.path().join("t.jsonl"), "projects/s.jsonl".into()),
                (task.clone(), "tasks/s/1.json".into()),
            ],
        )
        .unwrap();
        assert_eq!(
            sent,
            Sent {
                files: 4,
                bytes: 6 + 4 + 3 + 2
            }
        );
        let link = std::fs::read_link(farm_dir.join("ignored/notes/plan.md")).unwrap();
        assert_eq!(link, top.join("notes/plan.md"));
        assert!(farm_dir.join("conversation/projects/s.jsonl").exists());
        assert!(farm_dir.join("conversation/tasks/s/1.json").exists());
        assert!(!farm_dir.join("ignored/gone.txt").exists());
        // The list: every file gathered, nothing else.
        let list = std::fs::read(farm_dir.join(LIST)).unwrap();
        assert_eq!(
            list,
            b"code.bundle\0ignored/notes/plan.md\0conversation/projects/s.jsonl\0conversation/tasks/s/1.json\0"
        );
        // Without the list of what was looked at, nothing goes.
        assert!(recheck(&farm_dir).is_err());
        let plan = top.join("notes/plan.md");
        let how = super::super::looked::How::Ignored("notes/plan.md".into());
        let m = std::fs::metadata(&plan).unwrap();
        keep_looked(&farm_dir, &[Looked::new(&plan, &m, how)]).unwrap();
        recheck(&farm_dir).unwrap();
        // One written since goes while it holds no secret (a log grows).
        put(&plan, b"the plan, and more");
        recheck(&farm_dir).unwrap();
        let secret = format!("api_token: {}", "A1b2C3d4E5".repeat(3));
        put(&plan, secret.as_bytes());
        let e = recheck(&farm_dir).unwrap_err();
        assert!(e.downcast_ref::<Fallback>().is_some(), "{e:#}");
        put(&plan, b"plan");
        recheck(&farm_dir).unwrap();
        // A file that became a folder before rsync reads it: the pack goes instead, and
        // nothing of that folder.
        std::fs::remove_file(&task).unwrap();
        put(&task.join("inner"), b"x");
        let e = recheck(&farm_dir).unwrap_err();
        assert!(e.downcast_ref::<Fallback>().is_some(), "{e:#}");
        assert!(!reason(&e).contains("task.json"), "{}", reason(&e));
        // A file swapped for a link (to a key, say) before rsync reads it: never sent.
        std::fs::remove_dir_all(&task).unwrap();
        put(&tmp.path().join("key"), b"secret");
        std::os::unix::fs::symlink(tmp.path().join("key"), &task).unwrap();
        let e = recheck(&farm_dir).unwrap_err();
        assert!(e.downcast_ref::<Fallback>().is_some(), "{e:#}");
        // And one that is a link when gathered: the farm refuses it.
        let farm2 = tmp.path().join("m2.out");
        std::fs::create_dir(&farm2).unwrap();
        let e = farm(
            &farm2,
            &top,
            &[],
            &[(task.clone(), "tasks/s/1.json".into())],
        )
        .unwrap_err();
        assert!(e.to_string().contains("became a link"), "{e:#}");
        // Nothing from outside the pack's places is sent.
        assert!(farm(&farm_dir, &top, &["../t.jsonl".into()], &[]).is_err());
    }

    #[tokio::test]
    async fn a_file_that_turned_into_a_secret_while_rsync_ran_sends_the_pack() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let id = "m0123456789abcdef";
        let log = tmp.path().join("run.log");
        std::fs::write(&log, "started\n").unwrap();
        let from = tmp.path().join("out");
        std::fs::create_dir(&from).unwrap();
        std::fs::write(from.join(LIST), b"run.log\0").unwrap();
        std::os::unix::fs::symlink(&log, from.join("run.log")).unwrap();
        let m = std::fs::metadata(&log).unwrap();
        let how = super::super::looked::How::Ignored("run.log".into());
        keep_looked(&from, &[Looked::new(&log, &m, how)]).unwrap();
        let inbox = tmp.path().join(format!("moves/{id}.in"));
        let script = |name: &str, body: String| {
            let p = tmp.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let secret = format!("api_token={}", "A1b2C3d4E5".repeat(3));
        let ship = Ship {
            hosts: Hosts::Fixed(
                vec![SshHost {
                    name: "mini-1".into(),
                    host_key: crate::fleet::ssh::hostkey::public_from_bytes([7; 32]),
                    online: true,
                    location: None,
                }],
                "laptop".into(),
            ),
            exe: tmp.path().join("pooltime"),
            pooltime_home: tmp.path().join("home"),
            ssh: script("ssh", format!("echo {}", inbox.display())),
            rsync: script("rsync", format!("echo '{secret}' > {}", log.display())),
            env: Vec::new(),
            pause: Duration::from_millis(1),
        };
        let e = ship
            .send(&tmp.path().join("cfg"), "mini-1", id, &from)
            .await
            .expect_err("the copy may hold the secret");
        assert!(e.downcast_ref::<Fallback>().is_some(), "{e:#}");
    }
}
