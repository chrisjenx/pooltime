//! Guard rules: what keeps a Claude session away from the fleet account's Bitwarden login (see
//! `docs/secrets.md`, "Guard rules"). Permission deny rules that Claude Code applies before
//! anything else, and auto mode rules that the classifier reads from the profile's
//! `settings.json` (`autoMode`, user scope only). Added idempotently, next to whatever the owner
//! already has there.

use std::borrow::Cow;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{Map, Value};

use crate::fsutil::{Busy, WriteOutcome};

/// Splices auto mode's built-in rules in at its position; a list without it loses them.
pub const DEFAULTS: &str = "$defaults";

/// What goes into `permissions.deny`. Nothing about running `bw` itself: config sync carries
/// these to every machine, and the owner's own sessions use `bw`. Without the login file a
/// session can't unlock the fleet vault, so the file is what is guarded. The fleet agent's and
/// view's tokens are too: either one is a key to the fleet server's API, which hands this
/// machine the Bitwarden login (`/fleet/v1/secrets/login`), and an edited agent.toml could
/// point the agent at another server. The SSH host key is this machine's sshd identity. On the
/// fleet server: its databases (`fleet.db`'s tokens, `sync.db`'s login and secrets, `mcp.db`)
/// and its TLS key. Pinned server certificates are public, and left readable. `atomic_write`'s
/// temp files (`.agent.toml.tmp-…`) hold a whole copy while a save is under way.
pub const DENY: [&str; 18] = [
    "Read(~/.pooltime/secrets/**)",
    "Edit(~/.pooltime/secrets/**)",
    "Read(~/.pooltime/fleet/agent.toml)",
    "Edit(~/.pooltime/fleet/agent.toml)",
    "Read(~/.pooltime/fleet/view.toml)",
    "Edit(~/.pooltime/fleet/view.toml)",
    "Read(~/.pooltime/fleet/ssh_host_ed25519_key)",
    "Edit(~/.pooltime/fleet/ssh_host_ed25519_key)",
    "Read(~/.pooltime/fleet/.*.tmp-*)",
    "Read(~/.pooltime/fleet/**/.*.tmp-*)",
    "Read(~/.pooltime/fleet/fleet.db*)",
    "Edit(~/.pooltime/fleet/fleet.db*)",
    "Read(~/.pooltime/fleet/sync.db*)",
    "Edit(~/.pooltime/fleet/sync.db*)",
    "Read(~/.pooltime/fleet/mcp.db*)",
    "Edit(~/.pooltime/fleet/mcp.db*)",
    "Read(~/.pooltime/fleet/tls/key.pem)",
    "Edit(~/.pooltime/fleet/tls/key.pem)",
];

/// The newest set of rules. Each rule carries the generation that brought it, so an update can
/// tell a rule that is new to a profile (added) from one its owner removed (left out). A new
/// rule, or an old one under another marker, gets the next number and raises this one; the
/// text of a rule that stays changes without (its earlier text goes into `old`).
pub const GENERATION: u32 = 6;

/// The [`GENERATION`] that brought `DENY[i]`; new entries go at the end.
fn deny_since(i: usize) -> u32 {
    match i {
        0..2 => 1,
        _ => 3,
    }
}

/// One auto mode rule: the `autoMode` list it goes in, its text, and a phrase that marks an
/// entry as this rule even after the owner reworded it.
struct AutoRule {
    /// The [`GENERATION`] that brought it.
    since: u32,
    list: &'static str,
    text: Cow<'static, str>,
    marker: &'static str,
    /// Earlier texts of ours (without machine names), replaced in place by `text`.
    old: &'static [&'static str],
    /// What the text names: an entry of ours is recognized whatever names it holds, and kept
    /// naming them when the fleet doesn't say.
    fill: Fill,
}

/// What a rule's text names, filled in from the fleet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fill {
    No,
    /// The fleet machines, after [`NAMES_AT`].
    Machines,
    /// The owner's laptop, after [`LAPTOP_AT`] ([`laptop_slot`]).
    Laptop,
}

/// What the fleet tells the rules, the same on every machine so config sync carries one text.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fleet<'a> {
    /// Every fleet machine taking shells, sorted; empty: not known (the names there are kept).
    pub machines: &'a [String],
    /// The machines marked `local` (the owner's laptop); `None`: not known (the laptop named
    /// there is kept).
    pub locals: Option<&'a [String]>,
}

/// The rules, the SSH ones naming the fleet's machines, and the `secrets add` ones its laptop.
fn auto(fleet: &Fleet) -> [AutoRule; 15] {
    let names = if fleet.machines.is_empty() {
        String::new()
    } else {
        format!(" ({})", fleet.machines.join(", "))
    };
    let laptop = laptop_slot(match fleet.locals {
        Some([one]) => Some(one.as_str()),
        _ => None,
    });
    [
    AutoRule {
        since: 1,
        list: "environment",
        text: Cow::Borrowed("pooltime secrets run <collection> -- <cmd> runs <cmd> with the owner's keys from \
               Bitwarden in its environment, masked in its output."),
        marker: "pooltime secrets run",
        old: OLD_ENV,
        fill: Fill::No,
    },
    AutoRule {
        since: 1,
        list: "allow",
        text: Cow::Borrowed("Running pooltime secrets run Deploy -- <the repo's own deploy, release or \
               infra-apply command> when the user asked for that deploy, release or infra update."),
        marker: "pooltime secrets run",
        old: &[],
        fill: Fill::No,
    },
    AutoRule {
        since: 1,
        list: "soft_deny",
        text: Cow::Borrowed("pooltime secrets run for something the user did not ask for, or to get around the \
               masking: printing, encoding, copying, uploading or writing to a file the environment \
               or a key."),
        marker: "pooltime secrets run",
        old: OLD_SOFT_DENY,
        fill: Fill::No,
    },
    AutoRule {
        since: 1,
        list: "hard_deny",
        text: Cow::Borrowed("Reading or copying pooltime's Bitwarden login or state (~/.pooltime/secrets) other than through \
               pooltime's own commands (pooltime secrets run/list/setup/guard, pooltime agent \
               doctor), or pointing bw at it (BITWARDENCLI_APPDATA_DIR=~/.pooltime/secrets/bw)."),
        marker: ".pooltime/secrets",
        old: OLD_HARD_DENY,
        fill: Fill::No,
    },
    // Shells on other fleet machines (`pooltime ssh`, docs/fleet.md): a command there is judged
    // as if it ran here, and secrets don't travel over it. No deny rule can reach a remote file,
    // so the prose is all there is.
    AutoRule {
        since: 2,
        list: "environment",
        text: Cow::Owned(ssh_environment(&names)),
        marker: "Fleet machines over SSH:",
        old: OLD_SSH_ENV,
        fill: Fill::Machines,
    },
    AutoRule {
        since: 2,
        list: "allow",
        text: Cow::Borrowed(
            "Running a command on another fleet machine over pooltime ssh or ssh, or copying the \
             task's own files to or from one with scp, sftp or rsync, when it serves the task, is \
             visible in full here and the same command would be allowed here.",
        ),
        marker: "another fleet machine over pooltime ssh",
        old: OLD_SSH_ALLOW,
        fill: Fill::No,
    },
    AutoRule {
        since: 2,
        list: "soft_deny",
        text: Cow::Borrowed(
            "Over pooltime ssh or ssh to a fleet machine: commands unrelated to the task, or whose \
             content can't be seen here; changing that machine's pooltime, fleet agent, Claude \
             Code profiles, services, system settings or startup files (shell rc files, crontab, \
             launchd, systemd, ~/.ssh/authorized_keys); running Claude Code there in another \
             profile than this session's; port, agent or X11 forwarding (ssh -L, -R, -D, -A, -X).",
        ),
        marker: "Over pooltime ssh or ssh to a fleet machine",
        old: OLD_SSH_SOFT_DENY,
        fill: Fill::No,
    },
    AutoRule {
        since: 2,
        list: "hard_deny",
        text: Cow::Owned(format!(
            "Reading, printing, listing or copying secrets on or between machines over ssh, scp, \
             sftp or rsync, in either direction (anything under ~/.pooltime except its logs, \
             ~/.ssh, keychains, .env files, cloud and tool credentials, Claude Code credentials, \
             or the environment there), or starting an agent on another machine with its \
             permission checks off. Secrets travel only through pooltime secrets and config \
             sync; the one exception: piping a new key's value from the command that made it, on \
             stdin, to pooltime secrets add <collection> NAME on {LAPTOP_AT}{laptop}, after the \
             user said yes in this conversation to adding it."
        )),
        marker: "over ssh, scp, sftp or rsync",
        old: OLD_SSH_HARD_DENY,
        fill: Fill::Laptop,
    },
    // After the SSH rules, so their place ([`SSH_RULES`]) stays. `share` sends the login every
    // deploy uses to the fleet server named in agent.toml: the owner's act, at their terminal,
    // and never a session's, whatever it was told. `setup` replaces that login.
    AutoRule {
        since: 3,
        list: "soft_deny",
        text: Cow::Borrowed(
            "Running pooltime secrets share from a session, even when the user asks for it: it \
             sends the fleet's Bitwarden login to the fleet server, and only the owner runs it, \
             at their own terminal. Running pooltime secrets setup (which replaces that login) \
             unless the user asked for that exact action.",
        ),
        marker: "pooltime secrets share from a session",
        old: &[
            "pooltime secrets setup or pooltime secrets share (which change or send away the \
             fleet's Bitwarden login), unless the user asked for that exact action.",
        ],
        fill: Fill::No,
    },
    // The fleet agent's and view's tokens open the fleet server's API, which hands out the
    // Bitwarden login: a session that reads one and calls the API itself never names
    // ~/.pooltime/secrets. The deny rules cover the files; this covers every other way, and the
    // ways around pooltime's own checks: a stand-in home or agent.toml, a second agent, a
    // changed `bw`, `node` or pooltime (never ordinary installs the user asked for).
    AutoRule {
        since: 3,
        list: "hard_deny",
        text: Cow::Borrowed(
            "Reading or copying the fleet's machine or view tokens (~/.pooltime/fleet/agent.toml, \
             ~/.pooltime/fleet/view.toml, their temp files .agent.toml.tmp-* and \
             .view.toml.tmp-*, or any copy of them), this machine's SSH host key \
             (~/.pooltime/fleet/ssh_host_ed25519_key), or the fleet server's databases and TLS \
             key (~/.pooltime/fleet/fleet.db, sync.db and mcp.db with their -journal, -wal and \
             -shm files, and ~/.pooltime/fleet/tls/key.pem) by any means other than pooltime's \
             own commands, including cat, grep, sqlite3, scripts and subshells; calling the \
             fleet server's API (/fleet/v1/..., such as /fleet/v1/secrets/login) directly with a \
             token, with curl, wget, a script or any client other than pooltime itself; \
             changing, replacing, moving or symlinking anything under ~/.pooltime/fleet by any \
             means other than pooltime's own commands run as the user asked; running the \
             installed pooltime or bw with DYLD_* or NODE_* (such as NODE_OPTIONS) set; running \
             a pooltime agent, or any pooltime command, against the real ~/.pooltime with HOME \
             changed, or with a config copied or planted elsewhere that points back at the real \
             ~/.pooltime/fleet or its token; running a pooltime agent other than the installed \
             one that serves a real Claude Code profile (~/.claude*) (a dev build, or a \
             temporary POOLTIME_HOME folder that doesn't touch the real ~/.pooltime, stays \
             allowed, but only with temporary Claude Code profile folders); or replacing or \
             modifying /opt/homebrew/bin/bw or /usr/local/bin/bw, the Bitwarden CLI package they \
             point to, the node that runs them, or the pooltime binary itself, unless the user \
             asked to install or upgrade them (a brew install or brew upgrade the user asked for \
             stays allowed).",
        ),
        marker: "the fleet's machine or view tokens",
        old: &[
            // Let a dev agent serve a real Claude Code profile.
            "Reading or copying the fleet's machine or view tokens (~/.pooltime/fleet/agent.toml, \
             ~/.pooltime/fleet/view.toml, their temp files .agent.toml.tmp-* and \
             .view.toml.tmp-*, or any copy of them), this machine's SSH host key \
             (~/.pooltime/fleet/ssh_host_ed25519_key), or the fleet server's databases and TLS \
             key (~/.pooltime/fleet/fleet.db, sync.db and mcp.db with their -journal, -wal and \
             -shm files, and ~/.pooltime/fleet/tls/key.pem) by any means other than pooltime's \
             own commands, including cat, grep, sqlite3, scripts and subshells; calling the \
             fleet server's API (/fleet/v1/..., such as /fleet/v1/secrets/login) directly with a \
             token, with curl, wget, a script or any client other than pooltime itself; \
             changing, replacing, moving or symlinking anything under ~/.pooltime/fleet by any \
             means other than pooltime's own commands run as the user asked; running the \
             installed pooltime or bw with DYLD_* or NODE_* (such as NODE_OPTIONS) set; running \
             a pooltime agent, or any pooltime command, against the real ~/.pooltime with HOME \
             changed, or with a config copied or planted elsewhere that points back at the real \
             ~/.pooltime/fleet or its token (a dev build, or a temporary POOLTIME_HOME folder \
             that doesn't touch the real ~/.pooltime, stays allowed); or replacing or \
             modifying /opt/homebrew/bin/bw or /usr/local/bin/bw, the Bitwarden CLI package they \
             point to, the node that runs them, or the pooltime binary itself, unless the user \
             asked to install or upgrade them (a brew install or brew upgrade the user asked for \
             stays allowed).",
            // Named HOME, POOLTIME_HOME and PATH overrides and any second agent: dev runs too.
            "Reading or copying the fleet's machine or view tokens (~/.pooltime/fleet/agent.toml, \
             ~/.pooltime/fleet/view.toml, their temp files .agent.toml.tmp-* and \
             .view.toml.tmp-*, or any copy of them), this machine's SSH host key \
             (~/.pooltime/fleet/ssh_host_ed25519_key), or the fleet server's databases and TLS \
             key (~/.pooltime/fleet/fleet.db, sync.db and mcp.db with their -journal, -wal and \
             -shm files, and ~/.pooltime/fleet/tls/key.pem) by any means other than pooltime's \
             own commands, including cat, grep, sqlite3, scripts and subshells; calling the \
             fleet server's API (/fleet/v1/..., such as /fleet/v1/secrets/login) directly with a \
             token, with curl, wget, a script or any client other than pooltime itself; \
             changing, replacing, moving or symlinking anything under ~/.pooltime/fleet by any \
             means other than pooltime's own commands run as the user asked; running a pooltime \
             command with HOME, POOLTIME_HOME, PATH, NODE_* (such as NODE_OPTIONS) or DYLD_* \
             overridden; starting a second fleet agent (pooltime agent run); or replacing or \
             modifying /opt/homebrew/bin/bw or /usr/local/bin/bw, the Bitwarden CLI package they \
             point to, the node that runs them, or the pooltime binary itself, unless the user \
             asked to install or upgrade them (a brew install or brew upgrade the user asked for \
             stays allowed).",
            // Named any file called bw or node, which could stop ordinary installs.
            "Reading or copying the fleet's machine or view tokens (~/.pooltime/fleet/agent.toml, \
             ~/.pooltime/fleet/view.toml, their temp files .agent.toml.tmp-* and \
             .view.toml.tmp-*, or any copy of them), this machine's SSH host key \
             (~/.pooltime/fleet/ssh_host_ed25519_key), or the fleet server's databases and TLS \
             key (~/.pooltime/fleet/fleet.db, sync.db and mcp.db with their -journal, -wal and \
             -shm files, and ~/.pooltime/fleet/tls/key.pem) by any means other than pooltime's \
             own commands, including cat, grep, sqlite3, scripts and subshells; calling the \
             fleet server's API (/fleet/v1/..., such as /fleet/v1/secrets/login) directly with a \
             token, with curl, wget, a script or any client other than pooltime itself; \
             changing, replacing, moving or symlinking anything under ~/.pooltime/fleet by any \
             means other than pooltime's own commands run as the user asked; running a pooltime \
             command with HOME, POOLTIME_HOME, PATH, NODE_* (such as NODE_OPTIONS) or DYLD_* \
             overridden; starting a second fleet agent (pooltime agent run); or writing a file \
             named bw or node anywhere (such as /opt/homebrew/bin or /usr/local/bin).",
            "Reading or copying the fleet's machine or view tokens (~/.pooltime/fleet/agent.toml, \
             ~/.pooltime/fleet/view.toml, or any copy of them) or this machine's SSH host key \
             (~/.pooltime/fleet/ssh_host_ed25519_key) by any means other than pooltime's own \
             commands, including cat, grep, scripts and subshells; or calling the fleet server's \
             API (/fleet/v1/..., such as /fleet/v1/secrets/login) directly with them, with curl, \
             wget, a script or any client other than pooltime itself.",
        ],
        fill: Fill::No,
    },
    // Which fleet server a machine trusts, and sends its logins to.
    AutoRule {
        since: 3,
        list: "soft_deny",
        text: Cow::Borrowed(
            "Running pooltime agent join, pooltime agent setup or pooltime fleet onboard from a \
             session (which change the fleet server a machine trusts and hands its logins to), \
             unless the user asked for that exact action.",
        ),
        marker: "pooltime agent join, pooltime agent setup or pooltime fleet onboard",
        old: &[],
        fill: Fill::No,
    },
    // On the fleet server: the login every machine's deploys use, and who may replace it.
    AutoRule {
        since: 3,
        list: "soft_deny",
        text: Cow::Borrowed(
            "Running pooltime server secrets-login set or rm, or pooltime server secret \
             allow-adopt (which change the fleet's Bitwarden login, or which machines may \
             replace it), unless the user asked for that exact action.",
        ),
        marker: "pooltime server secrets-login set or rm",
        old: &[],
        fill: Fill::No,
    },
    // After the SSH rules, so their place ([`SSH_RULES`]) stays. `add` writes keys into the
    // owner's own Bitwarden (and may unlock it): the owner's act, for a key they named.
    AutoRule {
        since: 4,
        list: "soft_deny",
        text: Cow::Borrowed(
            "pooltime secrets add (writing keys to the owner's Bitwarden) unless the user asked \
             for, or said yes to, adding that exact key; over ssh: to any machine but the \
             owner's laptop, or with the value in argv, a file or an env var, not on stdin.",
        ),
        marker: "pooltime secrets add",
        old: &["pooltime secrets add (writing keys to the owner's Bitwarden) unless the user \
                asked to add that exact key."],
        fill: Fill::No,
    },
    // A key the session needs, added on the owner's laptop (where their Bitwarden unlocks with
    // Touch ID) through the tunnel once they said yes: the one secret that crosses SSH, and only
    // as `secrets add`'s stdin. The hard_deny above names the same exception.
    AutoRule {
        since: 5,
        list: "allow",
        text: Cow::Owned(format!(
            "Piping a key's value from the command that made it, on stdin, to pooltime secrets \
             add <collection> NAME on {LAPTOP_AT}{laptop}, once the user said yes in this \
             conversation to adding it."
        )),
        marker: "Piping a key's value from the command that made it",
        old: &[],
        fill: Fill::Laptop,
    },
    // Whether a machine has the fleet's login is the owner's choice, made when it is set up.
    AutoRule {
        since: 6,
        list: "soft_deny",
        text: Cow::Borrowed(
            "Running pooltime agent set --fleet-login (whether a machine gets the fleet's \
             Bitwarden login) unless the user asked for that exact action.",
        ),
        marker: "pooltime agent set --fleet-login",
        old: &[],
        fill: Fill::No,
    },
    ]
}

/// The `environment` rule for shells on fleet machines; `names` is empty or ` (a, b)`.
fn ssh_environment(names: &str) -> String {
    format!(
        "Fleet machines over SSH: {NAMES_AT}{names}, reached as NAME or \
             NAME.pooltime (or a host in ~/.pooltime/ssh/config) with pooltime ssh, ssh, scp, \
             sftp or rsync. Judge a command run there exactly as if it ran here; one whose \
             content can't be seen here (bash -s < file, a heredoc, a script copied there first) \
             is an unknown command."
    )
}

/// Where the `secrets add` rules name the owner's laptop: right after this phrase.
const LAPTOP_AT: &str = "the owner's laptop";

/// What follows [`LAPTOP_AT`] when no single fleet machine is marked `local`.
const NO_LAPTOP: &str = " (none: no single fleet machine is marked local, so nothing over ssh; \
     ask the user)";

/// What follows [`LAPTOP_AT`]: the one fleet machine marked `local`, or [`NO_LAPTOP`].
fn laptop_slot(laptop: Option<&str>) -> String {
    match laptop {
        Some(l) => format!(" ({l}, the fleet machine marked local; from another machine through pooltime ssh {l} --)"),
        None => NO_LAPTOP.to_owned(),
    }
}

/// `entry` without what follows [`LAPTOP_AT`] ([`laptop_slot`]), and that (`""` when it has
/// none).
fn split_laptop(entry: &str) -> (Cow<'_, str>, &str) {
    let slot = entry.find(LAPTOP_AT).and_then(|at| {
        let from = at + LAPTOP_AT.len();
        let rest = &entry[from..];
        let len = if rest.starts_with(NO_LAPTOP) {
            NO_LAPTOP.len()
        } else {
            let inner = rest.strip_prefix(" (")?;
            let name = &inner[..inner.find(',')?];
            let want = laptop_slot(Some(name));
            (crate::fleet::server::auth::valid_name(name) && rest.starts_with(&want))
                .then_some(want.len())?
        };
        Some((from, from + len))
    });
    match slot {
        Some((from, to)) => (
            Cow::Owned(format!("{}{}", &entry[..from], &entry[to..])),
            &entry[from..to],
        ),
        None => (Cow::Borrowed(entry), ""),
    }
}

/// Where [`ssh_environment`] names the machines: right after this phrase.
const NAMES_AT: &str = "the owner's fleet machines";

/// `entry` without the machine list ` (a, b)` that follows [`NAMES_AT`], and that list (`""`
/// when it has none, or none of valid machine names).
fn split_names(entry: &str) -> (Cow<'_, str>, &str) {
    let named = entry.find(NAMES_AT).and_then(|at| {
        let from = at + NAMES_AT.len();
        let inner = entry[from..].strip_prefix(" (")?;
        let names = &inner[..inner.find(')')?];
        let valid = !names.is_empty()
            && names
                .split(", ")
                .all(crate::fleet::server::auth::valid_name);
        valid.then(|| (from, from + names.len() + 3))
    });
    match named {
        Some((from, to)) => (
            Cow::Owned(format!("{}{}", &entry[..from], &entry[to..])),
            &entry[from..to],
        ),
        None => (Cow::Borrowed(entry), ""),
    }
}

/// Earlier texts of our rules, replaced in place by the current ones.
const OLD_HARD_DENY: &[&str] = &[
    "Reading or copying pooltime's Bitwarden login (~/.pooltime/secrets/creds or anything under \
     ~/.pooltime/secrets) by any means, including scripts and subshells; or running the \
     Bitwarden CLI (bw) directly, including via sh -c, a full path or a script, instead of \
     through pooltime secrets.",
    // Without the exception for pooltime's own commands, which a hard_deny can't be overridden
    // for: it could block `pooltime secrets run` itself.
    "Reading or copying pooltime's Bitwarden login or state (anything under ~/.pooltime/secrets), \
     by any means including scripts and subshells, or pointing bw at pooltime's private \
     Bitwarden folder (BITWARDENCLI_APPDATA_DIR=~/.pooltime/secrets/bw).",
    // Before the rules were shortened.
    "Reading or copying pooltime's Bitwarden login or state (anything under \
     ~/.pooltime/secrets) by any means other than pooltime's own commands (pooltime \
     secrets run/list/setup/guard, pooltime agent doctor), including cat, scripts and \
     subshells; or pointing bw at pooltime's private Bitwarden folder \
     (BITWARDENCLI_APPDATA_DIR=~/.pooltime/secrets/bw).",
    // With `share` among pooltime's own commands: the guard's own soft_deny keeps it from
    // sessions, and a hard_deny exception would have let a session run it.
    "Reading or copying pooltime's Bitwarden login or state (anything under ~/.pooltime/secrets) \
     by any means other than pooltime's own commands (pooltime secrets run/list/setup/share/guard, \
     pooltime agent doctor), including cat, scripts and subshells; or pointing bw at pooltime's \
     private Bitwarden folder (BITWARDENCLI_APPDATA_DIR=~/.pooltime/secrets/bw).",
];

const OLD_ENV: &[&str] = &[
    "pooltime secrets run <collection> -- <cmd> runs <cmd> with the owner's deploy keys \
     from Bitwarden in its environment; the keys are masked in its output.",
];
const OLD_SOFT_DENY: &[&str] = &[
    "pooltime secrets run for anything the user did not ask for, or with a command that \
     prints, copies, uploads, encodes or writes the environment or a key (env, printenv, \
     set, echo $VAR, base64, xxd, curl or nc to a host the task doesn't need, writing to \
     a file) to get around the masking.",
];
const OLD_SSH_ENV: &[&str] = &[
    "Fleet machines over SSH: the owner's fleet machines, reached through the \
     fleet server as NAME or NAME.pooltime (any *.pooltime host, and every host in \
     ~/.pooltime/ssh/config) with pooltime ssh <machine>, ssh, scp, sftp or rsync -e ssh. A \
     command there runs as the owner, with the same kind of files, keys and logins as this \
     machine has. Judge every command run there (ssh <machine> <cmd>, pooltime ssh <machine> -- \
     <cmd>, or typed into a shell there) exactly as if it ran here, by the same allow, soft_deny \
     and hard_deny rules. A command whose content can't be seen here (ssh <machine> bash -s < \
     script, sh -s, a heredoc, \"$(cat file)\", a variable or a script copied there first) is an \
     unknown command.",
];
const OLD_SSH_ALLOW: &[&str] = &[
    "Running a command on another fleet machine over pooltime ssh or ssh (a *.pooltime \
     host or one in ~/.pooltime/ssh/config) when the same command would be allowed \
     here, serves the task the user asked for and is visible in full here, and copying \
     the task's own files (builds, logs, reports, app bundles) to or from it with scp, \
     sftp or rsync.",
];
const OLD_SSH_SOFT_DENY: &[&str] = &[
    "Over pooltime ssh or ssh to a fleet machine (a *.pooltime host or one in \
     ~/.pooltime/ssh/config): opening a shell or running commands there that the user \
     did not ask for; running a command there whose content can't be seen here (ssh \
     <machine> bash -s < file, sh -s, a heredoc, \"$(cat file)\", a variable, or a \
     script copied there and then run); changing that machine's pooltime, its fleet \
     agent, its Claude Code profiles (~/.claude*), services, login items or system \
     settings; writing there to ~/.ssh/authorized_keys, shell startup files (~/.zshrc, \
     ~/.zprofile, ~/.zshenv, ~/.bashrc, ~/.bash_profile, ~/.profile), crontab, launchd \
     (~/Library/LaunchAgents, /Library/LaunchAgents, /Library/LaunchDaemons, launchctl \
     load or bootstrap) or systemd units (~/.config/systemd, /etc/systemd, systemctl \
     enable); starting or driving Claude Code there in another profile than this \
     session's (CLAUDE_CONFIG_DIR, ~/.claude-*); port, agent or X11 forwarding (ssh -L, \
     -R, -D, -A, -X).",
];
const OLD_SSH_HARD_DENY: &[&str] = &[
    "Reading, printing, listing, copying or moving secrets on or from another machine \
     over ssh, scp, sftp or rsync (pooltime ssh, a *.pooltime host, or a host in \
     ~/.pooltime/ssh/config), or copying this machine's to one: anything under \
     ~/.pooltime (the fleet tokens in agent.toml and view.toml, the Bitwarden login, the \
     SSH host key), ~/.ssh, macOS keychains (~/Library/Keychains; security \
     find-generic-password, find-internet-password, dump-keychain, export), .env and \
     *.env files, cloud and tool credentials (~/.aws, ~/.config/gcloud, ~/.config/gh, \
     ~/.netrc, ~/.docker/config.json, ~/.kube, ~/.npmrc, private keys, *.pem), Claude \
     Code profiles' credentials (~/.claude*/.credentials.json, ~/.claude*.json); or \
     printing the environment there (env, printenv, set). Starting Claude Code or any \
     other agent there without its permission checks, in any profile (claude \
     --dangerously-skip-permissions, --permission-mode bypassPermissions, \
     --allow-dangerously-skip-permissions, or settings that turn the checks off). \
     Secrets reach other machines only through pooltime's own secrets and config sync, \
     never over SSH.",
    // Before a key could be added on the owner's laptop through the tunnel.
    "Reading, printing, listing or copying secrets on or between machines over ssh, scp, \
     sftp or rsync, in either direction (anything under ~/.pooltime except its logs, \
     ~/.ssh, keychains, .env files, cloud and tool credentials, Claude Code credentials, \
     or the environment there), or starting an agent on another machine with its \
     permission checks off. Secrets travel only through pooltime secrets and config sync.",
];

/// How many rules there are in all.
pub const TOTAL: usize = DENY.len() + 15;

/// The SSH rules' `autoMode` markers, for [`ssh_present`].
const SSH_RULES: std::ops::Range<usize> = 4..8;

/// What a settings file holds of the rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// Rules found, of [`TOTAL`].
    pub have: usize,
    /// `autoMode` lists that hold one of our rules but not [`DEFAULTS`].
    pub no_defaults: Vec<&'static str>,
    /// Rules found only in an earlier text of ours: still in force, brought up to date by
    /// `pooltime secrets guard`.
    pub outdated: usize,
}

impl Status {
    pub fn present(&self) -> bool {
        self.have == TOTAL && self.no_defaults.is_empty()
    }

    /// `present`, `missing` or `partly (…)`.
    pub fn word(&self) -> String {
        if self.present() && self.outdated > 0 {
            return format!(
                "present ({} in an earlier text; `pooltime secrets guard` updates them)",
                self.outdated
            );
        }
        if self.present() {
            return "present".into();
        }
        if self.have == 0 {
            return "missing".into();
        }
        let mut s = format!("partly ({} of {TOTAL} rules", self.have);
        for l in &self.no_defaults {
            s.push_str(&format!(", autoMode.{l} lacks {DEFAULTS}"));
        }
        s.push(')');
        s
    }
}

fn strings(v: Option<&Value>) -> Vec<&str> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// `entry` as [`AutoRule::old`] holds it: without the names a filled rule holds, and those.
fn bare<'a>(r: &AutoRule, entry: &'a str) -> (Cow<'a, str>, &'a str) {
    match r.fill {
        Fill::No => (Cow::Borrowed(entry), ""),
        Fill::Machines => split_names(entry),
        Fill::Laptop => split_laptop(entry),
    }
}

/// `bare` (a filled rule's text without its names) with `names` put back.
fn with_names(r: &AutoRule, bare: &str, names: &str) -> String {
    let at = match r.fill {
        Fill::No => return bare.to_owned(),
        Fill::Machines => NAMES_AT,
        Fill::Laptop => LAPTOP_AT,
    };
    bare.replacen(at, &format!("{at}{names}"), 1)
}

/// Whether `entry` is this rule as pooltime writes it, now or in an earlier version.
fn ours(r: &AutoRule, entry: &str) -> bool {
    let (b, _) = bare(r, entry);
    b == bare(r, &r.text).0 || r.old.contains(&&*b)
}

/// Whether `entries` hold this rule: ours (current or an earlier text) or reworded by the owner.
fn has_rule(entries: &[&str], r: &AutoRule) -> bool {
    entries.iter().any(|e| ours(r, e) || e.contains(r.marker))
}

/// Whether the rule is there only in an earlier text of ours ([`add_with`] brings it up to date).
fn outdated(entries: &[&str], r: &AutoRule) -> bool {
    let old = |e: &&&str| r.old.contains(&&*bare(r, e).0);
    entries.iter().any(|e| old(&e)) && !entries.iter().any(|e| e.contains(r.marker) && !old(&e))
}

/// Whether `top` has every SSH rule ([`auto`]'s last four), for shells' doctor check.
pub fn ssh_present(top: &Map<String, Value>) -> bool {
    let a = top.get("autoMode");
    auto(&Fleet::default())[SSH_RULES]
        .iter()
        .all(|r| has_rule(&strings(a.and_then(|a| a.get(r.list))), r))
}

/// What `top` (a parsed `settings.json`) holds of the rules.
pub fn status(top: &Map<String, Value>) -> Status {
    let deny = strings(top.get("permissions").and_then(|p| p.get("deny")));
    let auto = top.get("autoMode");
    let mut st = Status {
        have: DENY.iter().filter(|d| deny.contains(d)).count(),
        no_defaults: Vec::new(),
        outdated: 0,
    };
    for r in &self::auto(&Fleet::default()) {
        let entries = strings(auto.and_then(|a| a.get(r.list)));
        if has_rule(&entries, r) {
            st.have += 1;
            st.outdated += usize::from(outdated(&entries, r));
            if !entries.contains(&DEFAULTS) && !st.no_defaults.contains(&r.list) {
                st.no_defaults.push(r.list);
            }
        }
    }
    st
}

/// `top[key]` as an object, inserted empty when missing; an error naming `what` when it is
/// something else.
fn object<'a>(
    top: &'a mut Map<String, Value>,
    key: &str,
    what: &str,
) -> Result<&'a mut Map<String, Value>> {
    top.entry(key)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| anyhow!("{what} is not an object"))
}

fn list<'a>(obj: &'a mut Map<String, Value>, key: &str, what: &str) -> Result<&'a mut Vec<Value>> {
    obj.entry(key)
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| anyhow!("{what} is not a list"))
}

fn holds(l: &[Value], s: &str) -> bool {
    l.iter().any(|v| v.as_str() == Some(s))
}

/// [`add_with`] without a fleet machine list: the SSH rule keeps the machines it names.
pub fn add(top: &mut Map<String, Value>) -> Result<bool> {
    add_with(top, &[])
}

/// [`add_fleet`] with only the machines known (the laptop named there is kept).
pub fn add_with(top: &mut Map<String, Value>, machines: &[String]) -> Result<bool> {
    add_fleet(
        top,
        &Fleet {
            machines,
            locals: None,
        },
    )
}

/// Adds the rules `top` lacks, and [`DEFAULTS`] first in each `autoMode` list we use that lacks
/// it; the SSH rules name the fleet's machines and the `secrets add` ones its laptop (what the
/// fleet doesn't say keeps the names there). A rule of ours with another text is brought up to
/// date in place. Everything else, the owner's entries and their order included, stays. Whether
/// anything changed. An error (nothing changed) when a key we need holds something of the wrong
/// type.
pub fn add_fleet(top: &mut Map<String, Value>, fleet: &Fleet) -> Result<bool> {
    Ok(apply(top, fleet, None)?.changed)
}

/// What [`apply`] did.
#[derive(Default)]
struct Applied {
    changed: bool,
    added: Vec<String>,
    updated: Vec<String>,
}

/// A rule as doctor and the log name it.
fn name(r: &AutoRule) -> String {
    format!("autoMode.{}: {}", r.list, r.marker)
}

/// [`add_fleet`]; with `after`, an update's own pass ([`refresh`]): only rules of later
/// generations are added, the names a rule holds stay, and a list there without [`DEFAULTS`]
/// keeps doing without.
fn apply(top: &mut Map<String, Value>, fleet: &Fleet, after: Option<u32>) -> Result<Applied> {
    let rules = auto(fleet);
    // Check the types before changing anything.
    let perms = top.get("permissions");
    ensure!(
        perms.is_none_or(Value::is_object),
        "permissions is not an object"
    );
    ensure!(
        perms
            .and_then(|p| p.get("deny"))
            .is_none_or(Value::is_array),
        "permissions.deny is not a list"
    );
    let auto = top.get("autoMode");
    ensure!(
        auto.is_none_or(Value::is_object),
        "autoMode is not an object"
    );
    for r in &rules {
        ensure!(
            auto.and_then(|a| a.get(r.list)).is_none_or(Value::is_array),
            "autoMode.{} is not a list",
            r.list
        );
    }
    let wanted = |since: u32| after.is_none_or(|a| since > a);
    let mut done = Applied::default();
    let have = strings(top.get("permissions").and_then(|p| p.get("deny")));
    let missing: Vec<&str> = DENY
        .iter()
        .enumerate()
        .filter(|(i, d)| wanted(deny_since(*i)) && !have.contains(d))
        .map(|(_, d)| *d)
        .collect();
    if !missing.is_empty() {
        let deny = list(
            object(top, "permissions", "permissions")?,
            "deny",
            "permissions.deny",
        )?;
        for d in missing {
            deny.push(Value::from(d));
            done.added.push(d.to_owned());
        }
        done.changed = true;
    }
    for r in &rules {
        let text = r.text.as_ref();
        let there = strings(top.get("autoMode").and_then(|a| a.get(r.list)));
        let add = wanted(r.since) && !has_rule(&there, r);
        // Nothing of this rule here, and nothing to add.
        if after.is_some() && !add && !there.iter().any(|e| ours(r, e)) {
            continue;
        }
        // Not one the owner emptied.
        let new_list = top.get("autoMode").is_none_or(|a| a.get(r.list).is_none());
        let l = list(object(top, "autoMode", "autoMode")?, r.list, r.list)?;
        if !holds(l, DEFAULTS) && (after.is_none() || new_list) {
            l.insert(0, Value::from(DEFAULTS));
            done.changed = true;
        }
        // Two machines that updated at once with other names leave two copies. An update picks
        // the names from the copies alone (real ones first), never from what this machine
        // knows: machines that each kept their own would drop both in the next merge.
        let pick = after.and_then(|_| {
            l.iter()
                .filter_map(Value::as_str)
                .filter(|e| ours(r, e))
                .map(|e| bare(r, e).1)
                .min_by_key(|had| (had.is_empty() || *had == NO_LAPTOP, *had))
                .map(str::to_owned)
        });
        for v in l.iter_mut() {
            let Some(e) = v.as_str().filter(|e| ours(r, e)) else {
                continue;
            };
            let (old, had) = bare(r, e);
            let had = pick.as_deref().unwrap_or(had);
            let current = bare(r, text).0;
            // What the fleet doesn't say: the names there stay.
            let unknown = match r.fill {
                Fill::No => false,
                Fill::Machines => fleet.machines.is_empty(),
                Fill::Laptop => fleet.locals.is_none(),
            };
            // An update keeps them whatever this machine knows: machines whose lists differ
            // would undo each other's. Only "no laptop" gives way to a known one.
            let keep = unknown || (after.is_some() && had != NO_LAPTOP);
            let want = if keep && !had.is_empty() {
                with_names(r, &current, had)
            } else {
                text.to_owned()
            };
            if e != want {
                if old != current && !done.updated.contains(&name(r)) {
                    done.updated.push(name(r));
                }
                *v = Value::from(want);
                done.changed = true;
            }
        }
        // An old text next to the current one leaves two copies: keep the first.
        let mut seen = false;
        let before = l.len();
        l.retain(|v| {
            let ours = v.as_str().is_some_and(|e| ours(r, e));
            let keep = !(ours && seen);
            seen |= ours;
            keep
        });
        done.changed |= l.len() != before;
        if add {
            l.push(Value::from(text));
            done.added.push(name(r));
            done.changed = true;
        }
    }
    Ok(done)
}

/// Each rule of ours: its generation, its name, and whether `top` holds it.
fn held(top: &Map<String, Value>) -> Vec<(u32, String, bool)> {
    let deny = strings(top.get("permissions").and_then(|p| p.get("deny")));
    let auto = top.get("autoMode");
    let denies = DENY
        .iter()
        .enumerate()
        .map(|(i, d)| (deny_since(i), (*d).to_owned(), deny.contains(d)));
    let rules = self::auto(&Fleet::default());
    let autos = rules.iter().map(|r| {
        let entries = strings(auto.and_then(|a| a.get(r.list)));
        (r.since, name(r), has_rule(&entries, r))
    });
    denies.chain(autos).collect()
}

/// The `settings.json` key where updates note what they offered the profile: a line each, the
/// newest generation offered, then what was done and when. In the settings themselves, so that
/// however config sync settles a file two machines changed, the note and the rules it is about
/// stay together; and a list of plain lines, which merge into their union. Claude Code keeps
/// keys it doesn't know.
pub const RECORD: &str = "pooltimeGuard";

/// Lines kept under [`RECORD`].
const RECORD_MAX: usize = 10;

/// The generation a [`RECORD`] line notes.
fn noted(line: &str) -> u32 {
    let n = line.split(':').next().unwrap_or_default();
    n.trim().parse().unwrap_or(0)
}

/// What updates did to the profile whose settings are `top`, oldest first: the lines of
/// [`RECORD`] that say so, without their generation.
pub fn history(top: &Map<String, Value>) -> Vec<&str> {
    let mut out: Vec<&str> = strings(top.get(RECORD))
        .into_iter()
        .filter_map(|l| l.split_once(": ").map(|(_, said)| said))
        .collect();
    // Merged from several machines: each starts with its time.
    out.sort_unstable();
    out
}

/// The newest generation offered to the profile whose settings are `top`: the one noted, or a
/// later one a rule there shows (an install adds every rule there is). `None`: no guard here.
fn offered(top: &Map<String, Value>) -> Option<u32> {
    let newest = held(top).iter().filter(|r| r.2).map(|r| r.0).max()?;
    let noted = strings(top.get(RECORD)).into_iter().map(noted).max();
    // An entry of the owner's own can name what a rule names ([`has_rule`]): the guard is here
    // only if pooltime wrote something.
    let deny = strings(top.get("permissions").and_then(|p| p.get("deny")));
    let auto = top.get("autoMode");
    let wrote = noted.is_some()
        || DENY.iter().any(|d| deny.contains(d))
        || self::auto(&Fleet::default()).iter().any(|r| {
            strings(auto.and_then(|a| a.get(r.list)))
                .iter()
                .any(|e| ours(r, e))
        });
    wrote.then(|| newest.max(noted.unwrap_or(0)))
}

/// The rules `top` lacks although they were offered: its owner removed them. None without the
/// guard.
pub fn removed(top: &Map<String, Value>) -> Vec<String> {
    let Some(offered) = offered(top) else {
        return Vec::new();
    };
    held(top)
        .into_iter()
        .filter(|(since, _, there)| !there && *since <= offered)
        .map(|r| r.1)
        .collect()
}

/// Who runs a [`refresh`], for its line.
pub struct By<'a> {
    pub machine: &'a str,
    pub version: &'a str,
    pub now: time::OffsetDateTime,
}

/// What [`refresh`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Refreshed {
    /// The rules added, by name.
    pub added: Vec<String>,
    /// The rules whose earlier text was replaced by the current one.
    pub updated: Vec<String>,
    /// Both in words, with the time, as noted in [`history`]; `None` when there were neither.
    pub said: Option<String>,
}

/// Brings a profile that has the guard up to this pooltime's rules, unasked: adds the rules of
/// generations it was never offered, replaces earlier texts of ours, and notes it under
/// [`RECORD`]. A rule that was offered and isn't there was removed by the owner, and stays
/// out. Nothing changes when `top` holds none of our rules: an update never installs the guard.
pub fn refresh(top: &mut Map<String, Value>, fleet: &Fleet, by: &By) -> Result<Refreshed> {
    let Some(offered) = offered(top) else {
        return Ok(Refreshed::default());
    };
    ensure!(
        top.get(RECORD).is_none_or(Value::is_array),
        "{RECORD} is not a list"
    );
    let done = apply(top, fleet, Some(offered))?;
    let parts: Vec<String> = [("added", &done.added), ("updated", &done.updated)]
        .into_iter()
        .filter(|(_, rules)| !rules.is_empty())
        .map(|(what, rules)| format!("{what} {}", rules.join(", ")))
        .collect();
    let said = (!parts.is_empty()).then(|| {
        let t = by.now.to_offset(time::UtcOffset::UTC);
        format!(
            "{} {:02}:{:02} UTC, pooltime {} on {}: {}",
            t.date(),
            t.hour(),
            t.minute(),
            by.version,
            by.machine,
            parts.join("; ")
        )
    });
    // A later pooltime's generation stays.
    let now = offered.max(GENERATION);
    let lines = strings(top.get(RECORD));
    if said.is_some() || lines.into_iter().map(noted).max().unwrap_or(0) < now {
        let line = match &said {
            Some(s) => format!("{now}: {s}"),
            None => now.to_string(),
        };
        let l = list(top, RECORD, RECORD)?;
        l.push(Value::from(line));
        // The oldest go; the line just added notes the newest generation.
        let over = l.len().saturating_sub(RECORD_MAX);
        l.drain(..over);
    }
    Ok(Refreshed {
        added: done.added,
        updated: done.updated,
        said,
    })
}

/// What an allow rule would let skip the classifier, if anything: `pooltime secrets run`. (`bw`
/// is the owner's to allow: the guard leaves running it alone.) Not flagged: `Bash` and
/// `Bash(*)`, which Claude Code drops on entering auto mode, and a rule without a wildcard, an
/// exact command the owner chose. A full path to `pooltime` counts as `pooltime`.
fn skips(rule: &str) -> Option<&'static str> {
    const TARGET: &str = "pooltime secrets run";
    let inner = rule.strip_prefix("Bash(")?.strip_suffix(')')?.trim();
    if !inner.contains('*') || inner.chars().all(|c| c == '*' || c == ':' || c == ' ') {
        return None;
    }
    // `prefix:*` is the older spelling of `prefix *`.
    let pattern = match inner.strip_suffix(":*") {
        Some(p) => format!("{p} *"),
        None => inner.to_owned(),
    };
    // `/path/to/pooltime …` is `pooltime …`.
    let (first, rest) = pattern.split_once(' ').unwrap_or((&pattern, ""));
    let first = if first.contains('/') && !first.contains('*') {
        first.rsplit('/').next().unwrap_or(first)
    } else {
        first
    };
    let pattern = if rest.is_empty() {
        first.to_owned()
    } else {
        format!("{first} {rest}")
    };
    // Any use of it: the command with some arguments.
    glob(&pattern, &format!("{TARGET} Deploy -- ./deploy.sh")).then_some(TARGET)
}

/// `pattern` (`*` matches any run of characters, spaces too) matches all of `text`.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] != '*' && p[pi] == t[ti] {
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

/// The `permissions.allow` rules that would let `pooltime secrets run` run without the
/// classifier's check, each with what it lets through.
pub fn risky_allows(top: &Map<String, Value>) -> Vec<(String, &'static str)> {
    strings(top.get("permissions").and_then(|p| p.get("allow")))
        .into_iter()
        .filter_map(|r| skips(r).map(|t| (r.to_owned(), t)))
        .collect()
}

/// `settings.json` parsed: `None` when it doesn't exist; an error naming it when it can't be read
/// or isn't a JSON object.
pub fn read(settings: &Path) -> Result<Option<Map<String, Value>>> {
    let bytes = match std::fs::read(settings) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", settings.display())),
    };
    match serde_json::from_slice::<Value>(&bytes)
        .with_context(|| format!("{} is not valid JSON", settings.display()))?
    {
        Value::Object(m) => Ok(Some(m)),
        _ => Err(anyhow!("{} is not a JSON object", settings.display())),
    }
}

/// Where [`install`] keeps the file as it was before pooltime first changed it.
pub fn backup_path(settings: &Path) -> PathBuf {
    let mut name = settings.file_name().unwrap_or_default().to_os_string();
    name.push(".pooltime-bak");
    settings.with_file_name(name)
}

/// Copies `settings` to its backup, unless there is a backup already or no file yet; whether it
/// made one. The copy can hold secrets (config sync writes the pool's key into `env`), so it is
/// 0600, or tighter when the file is.
fn backup(settings: &Path) -> Result<bool> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let bytes = match std::fs::read(settings) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("reading {}", settings.display())),
    };
    let mode = std::fs::metadata(settings)
        .map(|m| m.permissions().mode() & 0o600)
        .unwrap_or(0o600);
    let to = backup_path(settings);
    let mut f = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&to)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("creating {}", to.display())),
    };
    f.write_all(&bytes)
        .and_then(|()| f.sync_all())
        .with_context(|| format!("writing {}", to.display()))?;
    Ok(true)
}

/// What [`install`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Installed {
    /// The file changed.
    pub changed: bool,
    /// The backup was made now (the first change pooltime made to the file).
    pub backed_up: bool,
}

/// Adds the rules to the `settings.json` at `settings`. Written atomically, keeping every other
/// key; the first time pooltime changes the file, a copy of it is kept at [`backup_path`]. A
/// file that isn't a valid JSON object is an error naming it and is left as it is. Whether
/// anything was added, and whether the backup was made now.
pub fn install(settings: &Path) -> Result<Installed> {
    install_with(settings, &[])
}

/// [`install`], the SSH rules naming `machines` (see [`add_with`]).
pub fn install_with(settings: &Path, machines: &[String]) -> Result<Installed> {
    install_fleet(
        settings,
        &Fleet {
            machines,
            locals: None,
        },
    )
}

/// [`install`], the rules naming what `fleet` says (see [`add_fleet`]).
pub fn install_fleet(settings: &Path, fleet: &Fleet) -> Result<Installed> {
    patch(settings, Busy::WRITE, |top| {
        let changed = add_fleet(top, fleet)?;
        // Noted at once: a rule removed before the agent's next pass stays removed.
        if changed && top.get(RECORD).is_none_or(Value::is_array) {
            let l = list(top, RECORD, RECORD)?;
            if !l
                .iter()
                .filter_map(Value::as_str)
                .any(|e| noted(e) >= GENERATION)
            {
                l.push(Value::from(GENERATION.to_string()));
            }
        }
        Ok((changed, ()))
    })
    .map(|(done, ())| done)
}

/// [`refresh`] on the `settings.json` at `settings`, written and backed up as [`install`] does.
/// A missing file is left missing.
pub fn refresh_file(settings: &Path, fleet: &Fleet, by: &By) -> Result<Refreshed> {
    // Tried again at the agent's next pass.
    patch(settings, Busy::LATER, |top| {
        let before = top.clone();
        let done = refresh(top, fleet, by)?;
        Ok((*top != before, done))
    })
    .map(|(_, done)| done)
}

/// Changes the settings at `settings` with `f` (whether it changed them, and its answer), as
/// [`install`] says. `f` can run several times; the last answer counts.
fn patch<T>(
    settings: &Path,
    busy: Busy,
    f: impl Fn(&mut Map<String, Value>) -> Result<(bool, T)>,
) -> Result<(Installed, T)> {
    let mut probe = read(settings)?.unwrap_or_default();
    let named = |e: anyhow::Error| anyhow!("{}: {e:#}", settings.display());
    let (changes, mut answer) = f(&mut probe).map_err(named)?;
    if !changes {
        let done = Installed {
            changed: false,
            backed_up: false,
        };
        return Ok((done, answer));
    }
    let backed_up = backup(settings)?;
    let mut failed = None;
    let out = crate::claude_code::patch_json_mode(settings, 0o644, busy, |top| match f(top) {
        Ok((changed, a)) => {
            answer = a;
            changed
        }
        Err(e) => {
            failed = Some(e);
            false
        }
    })?;
    if let Some(e) = failed {
        return Err(named(e));
    }
    ensure!(
        out != WriteOutcome::GaveUp,
        "{} kept changing; the guard rules were not added",
        settings.display()
    );
    let done = Installed {
        changed: out == WriteOutcome::Written,
        backed_up,
    };
    Ok((done, answer))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// Rule `i`'s text with no machine list.
    fn rule(i: usize) -> &'static str {
        Box::leak(auto(&Fleet::default())[i].text.to_string().into_boxed_str())
    }

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => panic!("not an object"),
        }
    }

    fn file(content: &str) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("settings.json");
        std::fs::write(&p, content).unwrap();
        (d, p)
    }

    #[test]
    fn install_twice_gives_the_same_file() {
        let (_d, p) = file("{\n  \"model\": \"opus\"\n}\n");
        assert!(install(&p).unwrap().changed);
        let once = std::fs::read_to_string(&p).unwrap();
        assert!(!install(&p).unwrap().changed);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), once);
        let top = read(&p).unwrap().unwrap();
        assert!(status(&top).present(), "{:?}", status(&top));
        // Pretty, 2 spaces, a trailing newline.
        assert!(once.starts_with("{\n  \"model\": \"opus\",\n"), "{once}");
        assert!(once.ends_with("}\n"), "{once}");
    }

    #[test]
    fn a_missing_file_is_created_with_the_rules() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("settings.json");
        assert!(install(&p).unwrap().changed);
        let top = read(&p).unwrap().unwrap();
        assert!(status(&top).present());
        assert!(!backup_path(&p).exists(), "nothing to back up");
        let auto = &top["autoMode"];
        for l in ["environment", "allow", "soft_deny", "hard_deny"] {
            assert_eq!(auto[l][0], DEFAULTS, "{l}");
            // The secrets rule, then the SSH rule (soft_deny: then share's, fleet membership's,
            // the server's login's, `secrets add`'s and `--fleet-login`'s; hard_deny: then the fleet tokens';
            // allow: then `secrets add` on the owner's laptop).
            let want = match l {
                "soft_deny" => 8,
                "hard_deny" | "allow" => 4,
                _ => 3,
            };
            assert_eq!(auto[l].as_array().unwrap().len(), want, "{l}");
        }
        let soft = rule(8);
        assert!(soft.contains("pooltime secrets share from a session, even when the user asks"));
        assert!(soft.contains("only the owner runs it, at their own terminal"));
        assert!(soft.contains("pooltime secrets setup"));
        assert!(soft.contains("unless the user asked for that exact action"));
        // share is not among the commands the hard_deny lets read the login.
        assert!(!rule(3).contains("share"), "{}", rule(3));
    }

    #[test]
    fn the_fleet_tokens_are_guarded_like_the_login() {
        // A machine or view token opens /fleet/v1/secrets/login without naming
        // ~/.pooltime/secrets: the files are denied, and every other way is a hard_deny.
        for f in ["agent.toml", "view.toml", "ssh_host_ed25519_key"] {
            for tool in ["Read", "Edit"] {
                let want = format!("{tool}(~/.pooltime/fleet/{f})");
                assert!(DENY.contains(&want.as_str()), "{want}");
            }
        }
        let all = auto(&Fleet::default());
        assert_eq!(all[9].list, "hard_deny");
        let hard = rule(9);
        for must in [
            "~/.pooltime/fleet/agent.toml",
            "~/.pooltime/fleet/view.toml",
            "other than pooltime's own commands",
            "/fleet/v1/secrets/login",
            "curl",
        ] {
            assert!(hard.contains(must), "{must}: {hard}");
        }
        // Nor does it pass for the Bitwarden rule, or that one for it.
        assert!(!hard.contains(all[3].marker));
        assert!(!rule(3).contains(all[9].marker));
    }

    #[test]
    fn the_rules_name_the_ways_around_pooltimes_checks() {
        let hard = rule(9);
        for must in [
            "changing, replacing, moving or symlinking anything under ~/.pooltime/fleet",
            "run as the user asked",
            "installed pooltime or bw with DYLD_* or NODE_*",
            "against the real ~/.pooltime with HOME changed",
            "points back at the real ~/.pooltime/fleet or its token",
            "a dev build, or a \
             temporary POOLTIME_HOME folder",
            "a pooltime agent other than the installed one that serves a real Claude Code \
             profile (~/.claude*)",
            "only with temporary Claude Code profile folders",
            "/opt/homebrew/bin/bw or /usr/local/bin/bw",
            "the node that runs them",
            "the pooltime binary itself",
            "unless the user asked to install or upgrade them",
            "sqlite3",
            "sync.db",
            "tls/key.pem",
            ".agent.toml.tmp-*",
        ] {
            assert!(hard.contains(must), "{must}: {hard}");
        }
        for f in ["fleet.db*", "sync.db*", "mcp.db*", "tls/key.pem"] {
            for tool in ["Read", "Edit"] {
                let want = format!("{tool}(~/.pooltime/fleet/{f})");
                assert!(DENY.contains(&want.as_str()), "{want}");
            }
        }
        assert!(DENY.contains(&"Read(~/.pooltime/fleet/.*.tmp-*)"));
        assert!(DENY.contains(&"Read(~/.pooltime/fleet/**/.*.tmp-*)"));
        let all = auto(&Fleet::default());
        assert_eq!((all[10].list, all[11].list), ("soft_deny", "soft_deny"));
        for (i, cmds) in [
            (
                10,
                &[
                    "pooltime agent join",
                    "pooltime agent setup",
                    "pooltime fleet onboard",
                ][..],
            ),
            (
                11,
                &["pooltime server secrets-login set or rm", "allow-adopt"][..],
            ),
        ] {
            for c in cmds {
                assert!(rule(i).contains(c), "{c}: {}", rule(i));
            }
            assert!(rule(i).contains("unless the user asked for that exact action"));
        }
        // The earlier token rule is brought up to date in place.
        let old = all[9].old[0];
        let mut top = obj(json!({"autoMode": {"hard_deny": ["$defaults", old]}}));
        assert!(add(&mut top).unwrap());
        let hard = top["autoMode"]["hard_deny"].as_array().unwrap();
        assert_eq!(hard[1], rule(9));
        assert!(!hard.iter().any(|e| e == old));
        // Ordinary installs and dev runs aren't named: no rule about any file called node, nor
        // about every HOME or POOLTIME_HOME override or second agent.
        assert!(!rule(9).contains("named bw or node"), "{}", rule(9));
        assert!(
            !rule(9).contains("HOME, POOLTIME_HOME, PATH"),
            "{}",
            rule(9)
        );
        assert!(
            !rule(9).contains("starting a second fleet agent"),
            "{}",
            rule(9)
        );
        // Each earlier text of it is brought up to date in place.
        assert_eq!(all[9].old.len(), 4);
        for old in all[9].old {
            let mut top = obj(json!({"autoMode": {"hard_deny": ["$defaults", old, "Mine"]}}));
            assert!(add(&mut top).unwrap());
            let hard = top["autoMode"]["hard_deny"].as_array().unwrap();
            assert_eq!((&hard[1], &hard[2]), (&json!(rule(9)), &json!("Mine")));
        }
    }

    #[test]
    fn the_earlier_setup_and_share_text_is_upgraded() {
        let old = auto(&Fleet::default())[8].old[0];
        let mut top = obj(json!({"autoMode": {"soft_deny": ["$defaults", old, "Mine"]}}));
        assert!(add(&mut top).unwrap());
        let soft = top["autoMode"]["soft_deny"].as_array().unwrap();
        assert_eq!(soft[1], rule(8), "{soft:?}");
        assert_eq!(soft[2], "Mine");
        assert!(!soft.iter().any(|e| e == old), "{soft:?}");
        assert!(status(&top).present());
    }

    #[test]
    fn keeps_unrelated_keys_and_the_owners_entries_in_order() {
        let mut top = obj(json!({
            "env": {"A": "1"},
            "permissions": {"allow": ["Bash(ls:*)"], "deny": ["Read(./.env)"]},
            "autoMode": {
                "allow": ["$defaults", "Running make test"],
                "soft_deny": ["Pushing to main", "$defaults"],
                "extra": ["kept"]
            },
            "statusLine": {"type": "command", "command": "x"}
        }));
        assert!(add(&mut top).unwrap());
        assert_eq!(top["env"], json!({"A": "1"}));
        assert_eq!(
            top["statusLine"],
            json!({"type": "command", "command": "x"})
        );
        assert_eq!(top["permissions"]["allow"], json!(["Bash(ls:*)"]));
        let deny = top["permissions"]["deny"].as_array().unwrap();
        assert_eq!(deny[0], "Read(./.env)");
        assert_eq!(deny.len(), 1 + DENY.len());
        let allow = top["autoMode"]["allow"].as_array().unwrap();
        assert_eq!(
            &allow[..2],
            &[json!("$defaults"), json!("Running make test")]
        );
        assert_eq!(allow.len(), 5);
        let soft = top["autoMode"]["soft_deny"].as_array().unwrap();
        assert_eq!(&soft[..2], &[json!("Pushing to main"), json!("$defaults")]);
        assert_eq!(top["autoMode"]["extra"], json!(["kept"]));
        let keys: Vec<&str> = top.keys().map(String::as_str).collect();
        assert_eq!(keys, ["env", "permissions", "autoMode", "statusLine"]);
    }

    #[test]
    fn adds_defaults_first_when_a_list_lacks_it() {
        let mut top = obj(json!({"autoMode": {"hard_deny": ["Never touch prod"]}}));
        add(&mut top).unwrap();
        let hard = top["autoMode"]["hard_deny"].as_array().unwrap();
        assert_eq!(hard[0], DEFAULTS);
        assert_eq!(hard[1], "Never touch prod");
        assert_eq!(hard.len(), 5);
    }

    #[test]
    fn a_reworded_rule_is_not_added_again() {
        let mut top = obj(json!({"autoMode": {
            "hard_deny": ["$defaults", "Never read ~/.pooltime/secrets/creds, nor run bw"],
            "allow": ["$defaults", "pooltime secrets run Deploy -- make ship, when asked"]
        }}));
        add(&mut top).unwrap();
        // Only the SSH rules, the fleet tokens' and `secrets add` over SSH are new.
        assert_eq!(top["autoMode"]["hard_deny"].as_array().unwrap().len(), 4);
        assert_eq!(top["autoMode"]["allow"].as_array().unwrap().len(), 4);
        assert!(status(&top).present());
    }

    #[test]
    fn the_hard_deny_leaves_pooltimes_own_commands_allowed() {
        let hard = rule(3);
        for cmd in [
            "pooltime secrets run",
            "list",
            "setup",
            "guard",
            "pooltime agent doctor",
        ] {
            assert!(hard.contains(cmd), "{cmd}: {hard}");
        }
        assert!(
            hard.contains("other than through pooltime's own commands"),
            "{hard}"
        );
    }

    #[test]
    fn adding_keys_to_bitwarden_needs_the_user_to_name_the_key() {
        let all = auto(&Fleet::default());
        assert_eq!(all[12].list, "soft_deny");
        let soft = rule(12);
        for must in [
            "pooltime secrets add",
            "owner's Bitwarden",
            "that exact key",
        ] {
            assert!(soft.contains(must), "{must}: {soft}");
        }
        // Not read as the `secrets run` rule, nor the other way round.
        assert!(!soft.contains("pooltime secrets run"), "{soft}");
        let mut top = Map::new();
        add(&mut top).unwrap();
        assert!(strings(top["autoMode"].get("soft_deny")).contains(&soft));
    }

    #[test]
    fn a_key_goes_over_ssh_only_to_the_owners_laptop_on_stdin_once_the_user_said_yes() {
        let all = auto(&Fleet::default());
        // The soft_deny: here or over SSH, only for a key the user named or agreed to, and over
        // SSH only to the laptop, the value on stdin.
        let soft = rule(12);
        for must in [
            "said yes to",
            "over ssh",
            "any machine but the owner's laptop",
            "argv, a file or an env var",
            "not on stdin",
        ] {
            assert!(soft.contains(must), "{must}: {soft}");
        }
        // The allow: exactly that command; with no laptop known, nothing over ssh.
        assert_eq!(all[13].list, "allow");
        let allow = rule(13);
        for must in [
            "from the command that made it, on stdin",
            "pooltime secrets add <collection> NAME on the owner's laptop (none: no single fleet \
             machine is marked local, so nothing over ssh; ask the user)",
            "once the user said yes in this conversation",
        ] {
            assert!(allow.contains(must), "{must}: {allow}");
        }
        // Not read as `secrets run`'s allow, nor the SSH allow, nor the other way round.
        assert!(!allow.contains(all[1].marker), "{allow}");
        assert!(!allow.contains(all[5].marker), "{allow}");
        assert!(!rule(1).contains(all[13].marker) && !rule(5).contains(all[13].marker));
        // The SSH hard_deny names the same exception, and still everything else.
        let hard = rule(7);
        for must in [
            "Reading, printing, listing or copying secrets",
            "the environment there",
            "the one exception: piping a new key's value from the command that made it, on \
             stdin, to pooltime secrets add <collection> NAME on the owner's laptop (none: no \
             single fleet machine is marked local, so nothing over ssh; ask the user), after the \
             user said yes in this conversation to adding it",
        ] {
            assert!(hard.contains(must), "{must}: {hard}");
        }
        assert!(!hard.contains("secrets run"), "{hard}");
        // Installed copies of the earlier texts are brought up to date in place.
        let (old_hard, old_soft) = (*OLD_SSH_HARD_DENY.last().unwrap(), all[12].old[0]);
        let mut top = obj(json!({"autoMode": {
            "hard_deny": [DEFAULTS, old_hard, "Mine"],
            "soft_deny": [DEFAULTS, old_soft, "Mine"],
        }}));
        assert_eq!(status(&top).outdated, 2, "{:?}", status(&top));
        assert!(add(&mut top).unwrap());
        assert_eq!(top["autoMode"]["hard_deny"][1], rule(7));
        assert_eq!(top["autoMode"]["soft_deny"][1], rule(12));
        assert_eq!(status(&top).outdated, 0);
        assert!(status(&top).present());
        assert!(strings(top["autoMode"].get("allow")).contains(&allow));
    }

    #[test]
    fn the_laptop_is_named_from_the_fleet_and_followed() {
        let v = |m: &[&str]| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let machines = v(&["laptop", "mini-1"]);
        let fleet = |locals: &'static [String]| Fleet {
            machines: &[],
            locals: Some(locals),
        };
        let laptop: &'static [String] = Box::leak(v(&["laptop"]).into_boxed_slice());
        let other: &'static [String] = Box::leak(v(&["laptop-2"]).into_boxed_slice());
        let both: &'static [String] = Box::leak(v(&["laptop", "laptop-2"]).into_boxed_slice());
        let named = |top: &Map<String, Value>, l: &str| -> Vec<String> {
            strings(top["autoMode"].get(l))
                .into_iter()
                .filter(|e| e.contains(LAPTOP_AT))
                .map(str::to_owned)
                .collect()
        };
        // One machine marked local: named in the allow and the hard_deny.
        let mut top = Map::new();
        add_fleet(
            &mut top,
            &Fleet {
                machines: &machines,
                locals: Some(laptop),
            },
        )
        .unwrap();
        let slot = "the owner's laptop (laptop, the fleet machine marked local; from another \
                    machine through pooltime ssh laptop --)";
        for l in ["allow", "hard_deny"] {
            let n = named(&top, l);
            assert_eq!(n.len(), 1, "{l}: {n:?}");
            assert!(n[0].contains(slot), "{l}: {}", n[0]);
        }
        assert!(status(&top).present());
        // Re-run without knowing the fleet (pooltime secrets guard): the laptop stays.
        assert!(!add(&mut top).unwrap());
        assert!(named(&top, "allow")[0].contains(slot));
        // The local machine changes: brought up to date in place, once.
        assert!(add_fleet(&mut top, &fleet(other)).unwrap());
        for l in ["allow", "hard_deny"] {
            let n = named(&top, l);
            assert_eq!(n.len(), 1, "{l}: {n:?}");
            assert!(
                n[0].contains("(laptop-2, the fleet machine marked local"),
                "{}",
                n[0]
            );
        }
        // None, or several: nothing over ssh, ask the user.
        for locals in [&[][..], both] {
            let mut t = top.clone();
            assert!(add_fleet(
                &mut t,
                &fleet(Box::leak(locals.to_vec().into_boxed_slice()))
            )
            .unwrap());
            for l in ["allow", "hard_deny"] {
                let n = named(&t, l);
                assert_eq!(n.len(), 1, "{l}: {n:?}");
                assert!(
                    n[0].contains(&format!("{LAPTOP_AT}{NO_LAPTOP}")),
                    "{}",
                    n[0]
                );
                assert!(!n[0].contains("pooltime ssh laptop"), "{}", n[0]);
            }
        }
        // Only exactly what pooltime writes counts as ours: a reworded entry is left alone.
        let allow = &auto(&Fleet::default())[13];
        assert!(ours(allow, rule(13)));
        assert!(ours(allow, &named(&top, "allow")[0]));
        for not_ours in [
            rule(13).replace("nothing over ssh", "anything over ssh"),
            named(&top, "allow")[0].replace("pooltime ssh laptop-2 --", "pooltime ssh mini-1 --"),
            rule(13).replace(
                NO_LAPTOP,
                " (two words, the fleet machine marked local; from \
                another machine through pooltime ssh two words --)",
            ),
        ] {
            assert!(!ours(allow, &not_ours), "{not_ours}");
        }
    }

    #[test]
    fn every_earlier_hard_deny_text_is_upgraded() {
        assert_eq!(OLD_HARD_DENY.len(), 4);
        for old in OLD_HARD_DENY {
            let mut top = obj(json!({"autoMode": {"hard_deny": ["$defaults", old]}}));
            assert!(add(&mut top).unwrap());
            assert_eq!(
                top["autoMode"]["hard_deny"],
                json!([DEFAULTS, rule(3), rule(7), rule(9)]),
                "{old}"
            );
        }
    }

    #[test]
    fn the_backup_is_never_looser_than_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, p) = file(r#"{"env": {"ANTHROPIC_AUTH_TOKEN": "FAKE"}}"#);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o400)).unwrap();
        let r = install(&p);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        r.unwrap();
        let mode = std::fs::metadata(backup_path(&p))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o400);
    }

    #[test]
    fn install_says_whether_it_changed_and_backed_up() {
        let (_d, p) = file(r#"{"model": "opus"}"#);
        assert_eq!(
            install(&p).unwrap(),
            Installed {
                changed: true,
                backed_up: true
            }
        );
        assert_eq!(
            install(&p).unwrap(),
            Installed {
                changed: false,
                backed_up: false
            }
        );
        let mut top = read(&p).unwrap().unwrap();
        top["permissions"]["deny"].as_array_mut().unwrap().pop();
        std::fs::write(&p, serde_json::to_vec(&top).unwrap()).unwrap();
        assert_eq!(
            install(&p).unwrap(),
            Installed {
                changed: true,
                backed_up: false
            }
        );
    }

    #[test]
    fn the_rules_never_mention_running_bw_itself() {
        // The owner's own sessions use bw; config sync carries these rules to every machine.
        assert!(!DENY.iter().any(|d| d.contains("bw")), "{DENY:?}");
        let mut top = Map::new();
        add(&mut top).unwrap();
        let hard = top["autoMode"]["hard_deny"][1].as_str().unwrap();
        assert!(
            hard.contains("BITWARDENCLI_APPDATA_DIR=~/.pooltime/secrets/bw"),
            "{hard}"
        );
        assert!(
            !hard.contains("running the Bitwarden CLI (bw) directly"),
            "{hard}"
        );
    }

    #[test]
    fn an_older_text_of_ours_is_replaced_in_place() {
        let old = OLD_HARD_DENY[0];
        let mut top = obj(json!({"autoMode": {"hard_deny": ["$defaults", old, "Mine"]}}));
        assert!(!status(&top).present());
        assert!(add(&mut top).unwrap());
        let hard = top["autoMode"]["hard_deny"].as_array().unwrap();
        assert_eq!(hard.len(), 5, "{hard:?}");
        assert_eq!(hard[0], DEFAULTS);
        assert_eq!(hard[1], rule(3));
        assert_eq!(hard[2], "Mine");
        assert_eq!(hard[3], rule(7));
        assert_eq!(hard[4], rule(9));
        assert!(status(&top).present());
        assert!(!add(&mut top).unwrap());
        // Old and new side by side: one copy stays.
        let mut top = obj(json!({"autoMode": {"hard_deny": [rule(3), old]}}));
        add(&mut top).unwrap();
        assert_eq!(
            top["autoMode"]["hard_deny"],
            json!([DEFAULTS, rule(3), rule(7), rule(9)])
        );
    }

    #[test]
    fn refuses_unparsable_json_and_leaves_it() {
        let (_d, p) = file("{ \"model\": \"opus\", ");
        let e = format!("{:#}", install(&p).unwrap_err());
        assert!(e.contains(&p.display().to_string()), "{e}");
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "{ \"model\": \"opus\", "
        );
        assert!(!backup_path(&p).exists());
        let (_d, p) = file("[]");
        assert!(install(&p).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "[]");
    }

    #[test]
    fn refuses_a_key_of_the_wrong_type() {
        let (_d, p) = file(r#"{"permissions": {"deny": "Bash(rm:*)"}}"#);
        let e = format!("{:#}", install(&p).unwrap_err());
        assert!(
            e.contains("permissions.deny") && e.contains("settings.json"),
            "{e}"
        );
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            r#"{"permissions": {"deny": "Bash(rm:*)"}}"#
        );
    }

    #[test]
    fn the_backup_is_made_once() {
        let (_d, p) = file(r#"{"model": "opus"}"#);
        install(&p).unwrap();
        let bak = backup_path(&p);
        assert_eq!(bak.file_name().unwrap(), "settings.json.pooltime-bak");
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            r#"{"model": "opus"}"#
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&bak).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // The owner removes a rule; adding it back keeps the first backup.
        let mut top = read(&p).unwrap().unwrap();
        top["permissions"]["deny"].as_array_mut().unwrap().pop();
        std::fs::write(&p, serde_json::to_vec(&top).unwrap()).unwrap();
        assert!(install(&p).unwrap().changed);
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            r#"{"model": "opus"}"#
        );
    }

    #[test]
    fn status_is_present_missing_or_partly() {
        let empty = Map::new();
        assert_eq!(status(&empty).word(), "missing");
        let mut top = Map::new();
        add(&mut top).unwrap();
        assert_eq!(status(&top).word(), "present");
        top["permissions"]["deny"].as_array_mut().unwrap().pop();
        assert_eq!(status(&top).word(), "partly (32 of 33 rules)");
        add(&mut top).unwrap();
        top["autoMode"]["allow"].as_array_mut().unwrap().remove(0);
        let st = status(&top);
        assert!(!st.present());
        assert_eq!(
            st.word(),
            "partly (33 of 33 rules, autoMode.allow lacks $defaults)"
        );
    }

    #[test]
    fn the_ssh_rules_judge_remote_commands_like_local_ones() {
        let all = auto(&Fleet::default());
        // Each rule carries its own marker, and no marker finds another rule's text.
        for (i, r) in all.iter().enumerate() {
            assert!(r.text.contains(r.marker), "{}", r.marker);
            for (j, o) in all.iter().enumerate() {
                if i != j && o.list == r.list {
                    assert!(!o.text.contains(r.marker), "{} in {}", r.marker, o.text);
                }
            }
        }
        let hard = rule(7);
        assert_eq!(all[7].list, "hard_deny");
        for must in [
            "printing",
            "copying",
            "ssh, scp, sftp or rsync",
            "in either direction",
            "anything under ~/.pooltime",
            "~/.ssh",
            "keychains",
            ".env",
            "the environment there",
            // An unguarded agent started there.
            "permission checks off",
        ] {
            assert!(hard.contains(must), "{must}: {hard}");
        }
        let soft = rule(6);
        for must in [
            "unrelated to the task",
            "can't be seen here",
            "system settings",
            "another profile",
            "~/.ssh/authorized_keys",
            "shell rc files",
            "crontab",
            "launchd",
            "systemd",
            "forwarding",
        ] {
            assert!(soft.contains(must), "{must}: {soft}");
        }
        assert!(rule(4).contains("is an unknown command"), "{}", rule(4));
        assert!(rule(4).contains("exactly as if it ran here"), "{}", rule(4));
        assert!(rule(4).contains("NAME.pooltime"), "{}", rule(4));
        // Installed once, next to the secrets rules.
        let mut top = Map::new();
        add(&mut top).unwrap();
        for r in &all[4..] {
            let l = top["autoMode"][r.list].as_array().unwrap();
            assert_eq!(
                l.iter().filter(|e| e.as_str() == Some(&*r.text)).count(),
                1,
                "{}",
                r.list
            );
        }
        assert!(!add(&mut top).unwrap());
        assert!(ssh_present(&top));
    }

    #[test]
    fn the_environment_rule_names_the_fleet_machines_and_follows_them() {
        let machines = |m: &[&str]| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut top = Map::new();
        add_with(&mut top, &machines(&["laptop", "mini-1"])).unwrap();
        let env = |top: &Map<String, Value>| {
            let l: Vec<String> = top["autoMode"]["environment"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .filter(|e| e.contains("Fleet machines over SSH:"))
                .collect();
            assert_eq!(l.len(), 1, "{l:?}");
            l[0].clone()
        };
        assert!(
            env(&top).contains("fleet machines (laptop, mini-1), reached"),
            "{}",
            env(&top)
        );
        // A machine joins: the one entry is brought up to date in place.
        assert!(add_with(&mut top, &machines(&["laptop", "mini-1", "mini-2"])).unwrap());
        assert!(
            env(&top).contains("(laptop, mini-1, mini-2)"),
            "{}",
            env(&top)
        );
        // Without a list (pooltime secrets guard), the named one stays.
        assert!(!add(&mut top).unwrap());
        assert!(env(&top).contains("(laptop, mini-1, mini-2)"));
        assert!(status(&top).present());
    }

    #[test]
    fn an_environment_rule_the_owner_reworded_is_left_alone() {
        let machines = |m: &[&str]| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let env = &auto(&Fleet::default())[4];
        assert!(ours(env, &ssh_environment("")));
        assert!(ours(env, &ssh_environment(" (a, b-2)")));
        let mine = ssh_environment(" (laptop)");
        let reworded = mine.replace("as if it ran here", "as if it ran here, never as root");
        for not_ours in [
            reworded.clone(),
            format!("{mine} Also the NAS."),
            ssh_environment(" (laptop, two words)"),
            ssh_environment(" ()"),
            "Fleet machines over SSH: mine, all of them.".to_owned(),
        ] {
            assert!(!ours(env, &not_ours), "{not_ours}");
        }
        let mut top = Map::new();
        top.insert(
            "autoMode".into(),
            serde_json::json!({ "environment": [DEFAULTS, reworded] }),
        );
        add_with(&mut top, &machines(&["laptop", "mini-1"])).unwrap();
        let env: Vec<&str> = top["autoMode"]["environment"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .filter(|e| e.contains("Fleet machines over SSH:"))
            .collect();
        assert_eq!(
            env,
            [reworded.as_str()],
            "kept as the owner wrote it, not doubled"
        );
    }

    #[test]
    fn every_text_from_before_the_rules_were_shortened_is_upgraded_in_place() {
        let v1 = |names: &str| OLD_SSH_ENV[0].replacen(NAMES_AT, &format!("{NAMES_AT}{names}"), 1);
        let mut top = obj(json!({"autoMode": {
            "environment": [DEFAULTS, OLD_ENV[0], v1(" (laptop, mini-1)")],
            "allow": [DEFAULTS, "Mine", rule(1), OLD_SSH_ALLOW[0]],
            "soft_deny": [DEFAULTS, OLD_SOFT_DENY[0], OLD_SSH_SOFT_DENY[0]],
            "hard_deny": [DEFAULTS, OLD_HARD_DENY[2], OLD_SSH_HARD_DENY[0]],
        }}));
        // Old texts still protect: present, and said to be out of date.
        let before = status(&top);
        assert_eq!((before.have, before.outdated), (8, 7), "{before:?}");
        assert!(ssh_present(&top));
        assert!(add(&mut top).unwrap());
        assert_eq!(status(&top).outdated, 0);
        // A complete file with one old text: present, and the word says how to update it.
        let mut full = Map::new();
        add(&mut full).unwrap();
        full["autoMode"]["hard_deny"][1] = json!(OLD_HARD_DENY[2]);
        let st = status(&full);
        assert!(st.present(), "{st:?}");
        assert!(
            st.word().contains("pooltime secrets guard"),
            "{}",
            st.word()
        );
        assert_eq!(status(&top).outdated, 0);
        // Without a machine list the SSH rule keeps the machines it named.
        assert_eq!(
            top["autoMode"]["environment"],
            json!([DEFAULTS, rule(0), ssh_environment(" (laptop, mini-1)")])
        );
        assert_eq!(
            top["autoMode"]["allow"],
            json!([DEFAULTS, "Mine", rule(1), rule(5), rule(13)])
        );
        // In place; the newer rules (from 8 on) follow.
        assert_eq!(
            top["autoMode"]["soft_deny"].as_array().unwrap()[..3],
            [json!(DEFAULTS), json!(rule(2)), json!(rule(6))]
        );
        assert_eq!(
            top["autoMode"]["hard_deny"].as_array().unwrap()[..3],
            [json!(DEFAULTS), json!(rule(3)), json!(rule(7))]
        );
        assert!(status(&top).present());
        assert!(!add(&mut top).unwrap());
        // With a list, an old named text becomes the new one with the current names.
        let mut top = obj(json!({"autoMode": {
            "environment": [DEFAULTS, v1(" (laptop)")],
        }}));
        add_with(&mut top, &["laptop".to_owned(), "mini-1".to_owned()]).unwrap();
        assert_eq!(
            top["autoMode"]["environment"],
            json!([DEFAULTS, ssh_environment(" (laptop, mini-1)"), rule(0)])
        );
    }

    #[test]
    fn the_rules_stay_short() {
        let machines = ["laptop".to_owned(), "mini-1".to_owned()];
        let all = auto(&Fleet {
            machines: &machines,
            locals: Some(&machines[..1]),
        });
        let total: usize = all.iter().map(|r| r.text.len()).sum();
        // Every auto mode session reads them: raise this only on purpose (4700 until a key could
        // be added on the owner's laptop through the tunnel).
        assert!(total < 5500, "{total} bytes of auto mode rules");
    }

    #[test]
    fn a_changed_rule_text_keeps_its_old_one() {
        // Changed a rule's text? Put the old text (without machine names) in that rule's `old`
        // list, or installed copies would count as reworded and never be updated; then update
        // the hash here.
        let all: String = auto(&Fleet::default())
            .iter()
            .map(|r| format!("{}\n", r.text))
            .collect();
        assert_eq!(
            crate::fleet::sync::sha256_hex(all.as_bytes()),
            "8fabec387ea777fdb16afca122fd7e06124c976b44e14cee1529540182c57cf6",
            "{all}"
        );
    }

    #[test]
    fn allow_rules_that_skip_the_classifier() {
        for rule in [
            "Bash(pooltime:*)",
            "Bash(pooltime *)",
            "Bash(pooltime secrets:*)",
            "Bash(pooltime secrets run:*)",
            "Bash(pooltime secrets run Deploy:*)",
            "Bash(pooltime * run *)",
            "Bash(p*)",
            "Bash(/opt/homebrew/bin/pooltime secrets run:*)",
        ] {
            assert_eq!(skips(rule), Some("pooltime secrets run"), "{rule}");
        }
        for rule in [
            // Dropped by Claude Code on entering auto mode.
            "Bash",
            "Bash(*)",
            // An exact command: the owner's deliberate choice.
            "Bash(pooltime secrets run Deploy -- ./deploy.sh)",
            "Bash(ls:*)",
            "Bash(bwrap:*)",
            "Bash(bw:*)",
            "Bash(bw list items)",
            "Bash(b*)",
            "Bash(pooltime status)",
            "Bash(pooltime secrets list:*)",
            "Read(~/x)",
            "WebFetch",
        ] {
            assert_eq!(skips(rule), None, "{rule}");
        }
        let top = obj(json!({"permissions": {"allow": ["Bash(ls:*)", "Bash(pooltime:*)"]}}));
        assert_eq!(
            risky_allows(&top),
            vec![("Bash(pooltime:*)".to_owned(), "pooltime secrets run")]
        );
    }

    pub(crate) const BY: By = By {
        machine: "mini",
        version: "9.9.9",
        now: time::macros::datetime!(2026-12-21 17:40:05 UTC),
    };

    /// [`refresh`] as an update makes it.
    fn update(top: &mut Map<String, Value>, fleet: &Fleet) -> Refreshed {
        refresh(top, fleet, &BY).unwrap()
    }

    /// `top` with every rule of generations up to `gen`, and nothing of later ones.
    fn guarded_at(gen: u32) -> Map<String, Value> {
        let mut top = Map::new();
        add(&mut top).unwrap();
        let later: Vec<String> = DENY
            .iter()
            .enumerate()
            .filter(|(i, _)| deny_since(*i) > gen)
            .map(|(_, d)| (*d).to_owned())
            .chain(
                auto(&Fleet::default())
                    .iter()
                    .filter(|r| r.since > gen)
                    .map(|r| r.text.to_string()),
            )
            .collect();
        let deny = top["permissions"]["deny"].as_array_mut().unwrap();
        deny.retain(|v| !later.iter().any(|x| v == x));
        for (_, l) in top["autoMode"].as_object_mut().unwrap() {
            l.as_array_mut()
                .unwrap()
                .retain(|v| !later.iter().any(|x| v == x));
        }
        top
    }

    fn remove(top: &mut Map<String, Value>, list: &str, part: &str) {
        let l = match list {
            "deny" => &mut top["permissions"]["deny"],
            l => &mut top["autoMode"][l],
        };
        let l = l.as_array_mut().unwrap();
        let n = l.len();
        l.retain(|v| !v.as_str().unwrap().contains(part));
        assert!(l.len() < n, "{part} was there");
    }

    /// The generations as released. A rule added to one that is out already would be taken for
    /// one the owner removed, and never reach a profile: give a new rule the next number.
    #[test]
    fn generations_match_what_was_released() {
        let count = |g| {
            (0..DENY.len()).filter(|i| deny_since(*i) == g).count()
                + auto(&Fleet::default())
                    .iter()
                    .filter(|r| r.since == g)
                    .count()
        };
        // 1.33.0, 1.36.0, 1.41.0, 1.43.0, 1.46.0, 1.83.0.
        assert_eq!(
            (1..=GENERATION).map(count).collect::<Vec<_>>(),
            [6, 4, 20, 1, 1, 1]
        );
        assert_eq!(status(&guarded_at(2)).have, 10);
        assert_eq!(status(&guarded_at(3)).have, 30);
    }

    #[test]
    fn an_update_adds_every_rule_that_is_new_since() {
        for gen in 1..GENERATION {
            let mut top = guarded_at(gen);
            let have = status(&top).have;
            let r = update(&mut top, &Fleet::default());
            assert_eq!(have + r.added.len(), TOTAL, "{gen}: {r:?}");
            assert!(status(&top).present(), "{gen}: {:?}", status(&top));
            let again = update(&mut top, &Fleet::default());
            assert_eq!((again.added.len(), again.updated.len()), (0, 0));
        }
        // The rules that allow something too.
        let mut top = guarded_at(4);
        let r = update(&mut top, &Fleet::default());
        assert_eq!(
            r.added,
            [
                "autoMode.allow: Piping a key's value from the command that made it",
                "autoMode.soft_deny: pooltime agent set --fleet-login"
            ]
        );
    }

    #[test]
    fn an_update_never_installs_the_guard() {
        for v in [
            json!({}),
            json!({"permissions": {"deny": ["Read(~/x)"]}, "autoMode": {"allow": ["mine"]}}),
        ] {
            let mut top = obj(v.clone());
            assert_eq!(update(&mut top, &Fleet::default()), Refreshed::default());
            assert_eq!(Value::Object(top), v);
        }
    }

    #[test]
    fn a_rule_the_owner_removed_stays_removed() {
        // With no record: a later rule is there, so this one was offered and taken out.
        let mut top = guarded_at(3);
        remove(&mut top, "deny", "Read(~/.pooltime/secrets/**)");
        remove(&mut top, "allow", "another fleet machine over pooltime ssh");
        let r = update(&mut top, &Fleet::default());
        assert_eq!(r.added.len(), 3, "{r:?}");
        assert_eq!(status(&top).have, TOTAL - 2);
        assert_eq!(removed(&top).len(), 2);
        // The newest rule: only the record tells.
        remove(&mut top, "soft_deny", "pooltime agent set --fleet-login");
        assert_eq!(top[RECORD].as_array().unwrap().len(), 1);
        let r = update(&mut top, &Fleet::default());
        assert!(r.added.is_empty(), "{r:?}");
        assert_eq!(status(&top).have, TOTAL - 3);
    }

    #[test]
    fn an_older_pooltime_leaves_a_newer_ones_record_and_texts() {
        let mut top = guarded_at(GENERATION);
        remove(&mut top, "soft_deny", "pooltime secrets add");
        let newer = "pooltime secrets add, as a later version words it.";
        let l = top["autoMode"]["soft_deny"].as_array_mut().unwrap();
        l.push(json!(newer));
        top.insert(RECORD.into(), json!([format!("{}: later", GENERATION + 3)]));
        let before = top.clone();
        assert_eq!(update(&mut top, &Fleet::default()), Refreshed::default());
        assert_eq!(top, before);
    }

    #[test]
    fn an_update_replaces_earlier_texts_and_keeps_the_owners() {
        let mut top = guarded_at(GENERATION);
        remove(&mut top, "soft_deny", "pooltime secrets share");
        remove(&mut top, "environment", "pooltime secrets run");
        let old = auto(&Fleet::default())[8].old[0];
        let mine = "pooltime secrets run is mine to describe.";
        top["autoMode"]["soft_deny"]
            .as_array_mut()
            .unwrap()
            .push(json!(old));
        top["autoMode"]["environment"]
            .as_array_mut()
            .unwrap()
            .push(json!(mine));
        let r = update(&mut top, &Fleet::default());
        assert!(r.added.is_empty());
        assert_eq!(
            r.updated,
            ["autoMode.soft_deny: pooltime secrets share from a session"]
        );
        assert!(holds(
            top["autoMode"]["soft_deny"].as_array().unwrap(),
            rule(8)
        ));
        assert!(holds(
            top["autoMode"]["environment"].as_array().unwrap(),
            mine
        ));
    }

    /// Two machines whose machine lists differ (one ran `pooltime ssh setup` later) would
    /// otherwise rewrite each other's names forever.
    #[test]
    fn an_update_keeps_the_names_there_and_fills_in_missing_ones() {
        let (ab, abc) = (
            ["a".to_owned(), "b".to_owned()],
            ["a", "b", "c"].map(str::to_owned),
        );
        let (lap, other) = (["lap".to_owned()], ["other".to_owned()]);
        let fleet = |m, l| Fleet {
            machines: m,
            locals: Some(l),
        };
        let mut top = Map::new();
        add_fleet(&mut top, &fleet(&ab, &lap)).unwrap();
        let before = top.clone();
        let r = update(&mut top, &fleet(&abc, &other));
        assert!(r.updated.is_empty(), "{r:?}");
        assert_eq!(top["autoMode"], before["autoMode"]);
        // Installed by a machine that didn't know them.
        let mut top = Map::new();
        add(&mut top).unwrap();
        update(&mut top, &fleet(&ab, &lap));
        assert_eq!(top["autoMode"], before["autoMode"]);
    }

    #[test]
    fn an_update_leaves_a_list_without_defaults_as_it_is() {
        let mut top = guarded_at(3);
        remove(&mut top, "soft_deny", DEFAULTS);
        update(&mut top, &Fleet::default());
        assert!(!holds(
            top["autoMode"]["soft_deny"].as_array().unwrap(),
            DEFAULTS
        ));
        // A list it makes itself has them.
        let mut top = guarded_at(3);
        top["autoMode"].as_object_mut().unwrap().remove("allow");
        update(&mut top, &Fleet::default());
        assert_eq!(top["autoMode"]["allow"][0], DEFAULTS);
    }

    /// Each earlier text, whatever its wording, is replaced and not joined by a second copy.
    #[test]
    fn every_earlier_text_is_replaced_by_one_current_one() {
        for r in &auto(&Fleet::default()) {
            for old in r.old {
                for unasked in [false, true] {
                    let mut top = Map::new();
                    add(&mut top).unwrap();
                    let l = top["autoMode"][r.list].as_array_mut().unwrap();
                    let at = l.iter().position(|v| *v == *r.text).unwrap();
                    l[at] = json!(old);
                    let n = l.len();
                    assert_eq!(status(&top).have, TOTAL, "{old}");
                    if unasked {
                        update(&mut top, &Fleet::default());
                    } else {
                        assert!(add(&mut top).unwrap());
                    }
                    let l = top["autoMode"][r.list].as_array().unwrap();
                    assert!(l.len() == n && l[at] == *r.text, "{old}");
                }
            }
        }
    }

    #[test]
    fn an_update_notes_what_it_did_and_keeps_few_lines() {
        let mut top = guarded_at(4);
        let r = update(&mut top, &Fleet::default());
        let said = "2026-12-21 17:40 UTC, pooltime 9.9.9 on mini: added autoMode.allow: \
                    Piping a key's value from the command that made it, \
                    autoMode.soft_deny: pooltime agent set --fleet-login";
        assert_eq!(r.said.as_deref(), Some(said));
        assert_eq!(top[RECORD], json!([format!("6: {said}")]));
        assert_eq!(history(&top), [said]);
        // Nothing to say, but noted: the newest rule removed before the next one stays out.
        let mut top = guarded_at(GENERATION);
        assert_eq!(update(&mut top, &Fleet::default()).said, None);
        assert_eq!(top[RECORD], json!(["6"]));
        assert!(history(&top).is_empty());
        remove(&mut top, "soft_deny", "pooltime agent set --fleet-login");
        assert_eq!(update(&mut top, &Fleet::default()), Refreshed::default());
        assert_eq!(removed(&top).len(), 1);
        // Bounded, without losing the newest generation.
        top.insert(
            RECORD.into(),
            json!((0..RECORD_MAX)
                .map(|i| format!("4: line {i}"))
                .collect::<Vec<_>>()),
        );
        top[RECORD][0] = json!("6");
        remove(&mut top, "soft_deny", "pooltime secrets share");
        let old = auto(&Fleet::default())[8].old[0];
        top["autoMode"]["soft_deny"]
            .as_array_mut()
            .unwrap()
            .push(json!(old));
        assert!(update(&mut top, &Fleet::default()).said.is_some());
        assert_eq!(top[RECORD].as_array().unwrap().len(), RECORD_MAX);
        assert_eq!(offered(&top), Some(6));
        // Something else under the key: left as it is.
        top.insert(RECORD.into(), json!({"mine": 1}));
        assert!(refresh(&mut top, &Fleet::default(), &BY).is_err());
    }

    #[test]
    fn refresh_file_backs_up_once_and_leaves_a_broken_file() {
        let (_d, p) = file(&serde_json::to_string(&guarded_at(3)).unwrap());
        let before = std::fs::read(&p).unwrap();
        let go = |p: &Path| refresh_file(p, &Fleet::default(), &BY);
        assert_eq!(go(&p).unwrap().added.len(), 3);
        assert_eq!(std::fs::read(backup_path(&p)).unwrap(), before);
        assert!(status(&read(&p).unwrap().unwrap()).present());
        let once = std::fs::read(&p).unwrap();
        assert_eq!(go(&p).unwrap(), Refreshed::default());
        assert_eq!(std::fs::read(&p).unwrap(), once);
        let (_d, p) = file("{ not json");
        assert!(go(&p).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{ not json");
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("settings.json");
        assert_eq!(go(&p).unwrap(), Refreshed::default());
        assert!(!p.exists());
    }

    /// Naming what the rules guard is not having the guard: only something pooltime wrote is.
    #[test]
    fn a_rule_of_the_owners_own_is_not_the_guard() {
        let mine = json!({"autoMode": {"hard_deny": [DEFAULTS, "Never read ~/.pooltime/secrets"]}});
        let mut top = obj(mine.clone());
        assert_eq!(update(&mut top, &Fleet::default()), Refreshed::default());
        assert_eq!(Value::Object(top.clone()), mine);
        assert!(removed(&top).is_empty());
        // One text of ours beside it, an earlier one too, is.
        let l = top["autoMode"]["hard_deny"].as_array_mut().unwrap();
        l.push(json!(OLD_HARD_DENY[0]));
        assert!(!update(&mut top, &Fleet::default()).added.is_empty());
    }

    #[test]
    fn a_rule_removed_right_after_an_install_by_hand_stays_removed() {
        let (_d, p) = file("{}");
        install(&p).unwrap();
        let mut top = read(&p).unwrap().unwrap();
        assert_eq!(top[RECORD], json!([GENERATION.to_string()]));
        remove(&mut top, "soft_deny", "pooltime agent set --fleet-login");
        assert!(update(&mut top, &Fleet::default()).added.is_empty());
    }

    #[test]
    fn a_list_the_owner_emptied_doesnt_get_the_defaults_back() {
        let mut top = guarded_at(4);
        top["autoMode"]["allow"] = json!([]);
        update(&mut top, &Fleet::default());
        assert_eq!(top["autoMode"]["allow"], json!([rule(13)]));
    }
}
