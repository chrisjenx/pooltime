//! The machine setup script: one POSIX `sh` script that installs pooltime and Claude Code, joins
//! the fleet, configures the agent, clones its repos, installs its service and says what is left
//! to do at the console. It is the one setup path, run two ways:
//!
//! - on the machine: `curl … /fleet/v1/join/<secret>/install.sh | sh`, the one-liner
//!   `pooltime server add-machine` prints (the fleet server renders the script for an unused,
//!   unexpired machine join code);
//! - from an admin view: `pooltime fleet onboard me@host`, which fetches the same script and runs it
//!   over SSH.
//!
//! On every machine but a `light` one (a laptop that is set up by hand and usually the seed),
//! the script also turns config sync through the fleet server on as a joining machine
//! (`pooltime agent share --server --join`) and has the fleet server's secrets delivered into
//! the profile it serves (`--secrets-profile <its id>`), so a new machine comes up with the
//! fleet's Claude settings, memory, MCP servers (and the broker's sign-ins) and secrets.
//! On every Mac, a `light` one too, it first asks whether the machine may use the fleet's secrets.
//! `--no-share` / `--no-secrets` (or `POOLTIME_SETUP_NO_SHARE=1` / `POOLTIME_SETUP_NO_SECRETS=1`
//! before `sh`) leave either off.
//!
//! The script carries the join code and gives it to `pooltime agent join --code-file -` on stdin
//! only: the script never puts it on a command line, a log line or its output. The one-liner's
//! URL is the secret, though: it is on `curl`'s command line (visible in the process list while
//! it runs) and in shell history, which is why it works only until the code is used, for 10
//! minutes at most, and `add-machine` suggests starting the line with a space.

use serde::{Deserialize, Serialize};

/// Why an assistant has no tools on a machine that is its own fleet.
pub fn relay_gone(port: u16) -> String {
    format!("The assistant can't reach its tools: another program on this Mac uses port {port}")
}

#[cfg(test)]
mod tests;

/// The script's body; [`script`] puts the settings above it.
const BODY: &str = include_str!("agent-setup.sh");
/// The project's installer, run by the script when there is no Homebrew.
const INSTALL_SH: &str = include_str!("../../../install.sh");
/// Where the body inlines [`INSTALL_SH`].
const INSTALL_MARK: &str = "@INSTALL_SH@";
/// The Homebrew formula.
pub const FORMULA: &str = "chrisjenx/tap/pooltime";
/// The profile a machine serves unless told otherwise: the fleet groups sessions by a profile's
/// id (its folder's name), and this is the fleet's.
pub const DEFAULT_PROFILE: &str = "~/.claude-personal";

/// What the admin chose for a machine when making its join code: kept with the code on the
/// server and written into the machine's setup script.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SetupOptions {
    /// Placement role: `heavy` or `light`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Sessions the machine takes at once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<u32>,
    /// Repos to clone into `~/git/<name>` and offer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<RepoSpec>,
    /// The Claude Code profile (settings dir) the agent serves; default [`DEFAULT_PROFILE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// A login-session service (iOS simulators, Android emulators) instead of the headless one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gui: bool,
    /// `[user@]host` views attach with; default `<user>@<hostname>` on the machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh: Option<String>,
    /// Leave config sync off (on by default for every role but `light`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_share: bool,
    /// Leave secrets delivery off (on by default for every role but `light`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_secrets: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSpec {
    pub name: String,
    /// What `git clone` / `gh repo clone` takes.
    pub url: String,
}

/// A word the script may carry: no whitespace, control characters or shell quoting.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`' | '\\'))
}

impl SetupOptions {
    /// Refuse what the script couldn't carry as plain words.
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(r) = &self.role {
            if r != "heavy" && r != "light" {
                anyhow::bail!("role {r:?}: heavy or light");
            }
        }
        if self.capacity == Some(0) {
            anyhow::bail!("capacity must be at least 1");
        }
        for r in &self.repos {
            if !crate::fleet::server::auth::valid_name(&r.name) || r.name.starts_with('.') {
                anyhow::bail!(
                    "repo {:?}: the name must be letters, digits, `-`, `_` or `.` (not leading)",
                    r.name
                );
            }
            if !plain(&r.url) || r.url.contains('$') {
                anyhow::bail!("repo {}: {:?} is not a git URL", r.name, r.url);
            }
        }
        if self
            .repos
            .iter()
            .enumerate()
            .any(|(i, r)| self.repos[..i].iter().any(|o| o.name == r.name))
        {
            anyhow::bail!("a repo name is given twice");
        }
        if let Some(p) = &self.profile {
            if !plain(p) || p.contains('$') {
                anyhow::bail!("profile {p:?}: a folder without spaces or quotes");
            }
        }
        if let Some(s) = &self.ssh {
            if !plain(s) || s.contains('$') {
                anyhow::bail!("ssh {s:?} is not an SSH target (`[user@]host`)");
            }
        }
        Ok(())
    }

    pub fn profile(&self) -> &str {
        self.profile.as_deref().unwrap_or(DEFAULT_PROFILE)
    }

    fn light(&self) -> bool {
        self.role.as_deref() == Some("light")
    }

    /// Whether the script turns config sync through the fleet server on.
    pub fn share(&self) -> bool {
        !self.no_share && !self.light()
    }

    /// The profile id the script has secrets delivered into, if any: the served profile's.
    pub fn secrets_profile(&self) -> Option<String> {
        let id = crate::fleet::onboard::profile_id(self.profile());
        (!self.no_secrets && !self.light() && crate::fleet::sync::valid_profile(&id)).then_some(id)
    }

    /// What the admin turned off with the code (`--no-share`, `--no-secrets`), as words the
    /// script records on the machine so a later run never turns them on.
    fn opted_out(&self) -> String {
        let mut off = Vec::new();
        if self.no_share && !self.light() {
            off.push("share");
        }
        if self.no_secrets {
            off.push("secrets");
        }
        off.join(" ")
    }

    /// What the script does about config sync and secrets, for `add-machine` and `onboard`.
    pub fn sync_summary(&self) -> String {
        let share = if self.share() {
            "turns config sync through the fleet server on (pooltime agent share --server --join)"
                .to_owned()
        } else {
            "leaves config sync off".to_owned()
        };
        let secrets = match self.secrets_profile() {
            Some(id) => format!("has the fleet server's secrets delivered into {id}"),
            None => "leaves secrets delivery off".to_owned(),
        };
        let login = if self.no_secrets {
            ""
        } else {
            "; on a Mac it asks first whether it may use the fleet's secrets"
        };
        format!("{share} and {secrets}{login}")
    }
}

/// Parse `NAME=GIT_URL` (a `--repo` flag).
pub fn parse_repo(s: &str) -> Result<RepoSpec, String> {
    match s.split_once('=') {
        Some((n, u)) if !n.is_empty() && !u.is_empty() => Ok(RepoSpec {
            name: n.into(),
            url: u.into(),
        }),
        _ => Err("expected NAME=GIT_URL".into()),
    }
}

/// Where the script looks for things; [`Default`] is the real machine. Tests point it at a
/// sandbox.
#[derive(Clone, Debug)]
pub struct Render {
    /// Put before `PATH`: where Homebrew, Claude Code and the installer put their commands (a
    /// non-login shell has none of them). Expanded by the script (`$HOME` allowed).
    pub path_prefix: String,
    /// Where a headless macOS service's definition lives.
    pub daemon_dir: String,
}

impl Default for Render {
    fn default() -> Render {
        Render {
            path_prefix: "$HOME/.local/bin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/home/linuxbrew/.linuxbrew/bin".into(),
            daemon_dir: "/Library/LaunchDaemons".into(),
        }
    }
}

/// `s` quoted for a POSIX shell (single quotes; a quote inside becomes `'\''`).
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The setup script for machine `name`, carrying `join_code` (the whole `ptj…` code). `spki`
/// pins the server's key (as in [`one_liner`]) for the one request the script makes to the
/// server itself: dropping the code when the machine has joined already ([`cancel_path`]).
pub fn script(
    name: &str,
    join_code: &str,
    opts: &SetupOptions,
    render: &Render,
    spki: Option<&str>,
) -> String {
    // A placeholder code (a dry run) has no server to tell.
    let cancel = crate::fleet::server::auth::JoinCode::decode(join_code)
        .map(|c| format!("{}{}", c.url.trim_end_matches('/'), cancel_path(&c.code)))
        .unwrap_or_default();
    let repos: Vec<String> = opts
        .repos
        .iter()
        .map(|r| format!("{} {}", r.name, r.url))
        .collect();
    let vars = [
        ("P_NAME", name.to_string()),
        ("P_CODE", join_code.to_string()),
        ("P_PROFILE", opts.profile().to_string()),
        ("P_ROLE", opts.role.clone().unwrap_or_default()),
        (
            "P_CAPACITY",
            opts.capacity.map(|c| c.to_string()).unwrap_or_default(),
        ),
        ("P_GUI", if opts.gui { "1" } else { "0" }.to_string()),
        ("P_SSH", opts.ssh.clone().unwrap_or_default()),
        ("P_SHARE", if opts.share() { "1" } else { "0" }.to_string()),
        ("P_SECRETS", opts.secrets_profile().unwrap_or_default()),
        ("P_OFF", opts.opted_out()),
        ("P_REPOS", repos.join("\n")),
        ("P_FORMULA", FORMULA.to_string()),
        ("P_DAEMON_DIR", render.daemon_dir.clone()),
        ("P_CANCEL_URL", cancel),
        ("P_PIN", spki.unwrap_or_default().to_string()),
    ];
    let mut out = format!(
        "#!/bin/sh\n\
         # pooltime: set this machine up as fleet agent {name}. Made by the fleet server for this\n\
         # one machine; safe to run again. It carries a single-use join code: don't save or share it.\n\
         set -eu\n"
    );
    for (k, v) in vars {
        out.push_str(&format!("{k}={}\n", sh_quote(&v)));
    }
    // Expanded by the script: `$HOME` in it is the machine's.
    out.push_str(&format!("P_PATH_PREFIX=\"{}\"\n", render.path_prefix));
    out.push_str(&BODY.replace(INSTALL_MARK, INSTALL_SH.trim_end()));
    out
}

/// The path of the script route for the code whose secret is `secret`.
pub fn script_path(secret: &str) -> String {
    format!("/fleet/v1/join/{secret}/install.sh")
}

/// The path that drops the unused code whose secret is `secret` (`DELETE`).
pub fn cancel_path(secret: &str) -> String {
    format!("/fleet/v1/join/{secret}")
}

/// The command to run on machine `name`: fetch its script from `server` (the join code's URL)
/// and run it. `spki` (`sha256//…`) pins the server's own key for a self-signed server; `None`
/// trusts the system's certificate authorities (a server behind a proxy with a public
/// certificate).
pub fn one_liner(server: &str, secret: &str, spki: Option<&str>, name: &str) -> String {
    let url = format!("{}{}", server.trim_end_matches('/'), script_path(secret));
    // `-s` without `-S`: curl's own `curl: (22) …` line is replaced by the one below.
    let fetch = match spki {
        // `-k` skips the CA check only: curl still refuses any key but the pinned one.
        Some(pin) => format!(
            "curl -fsLk --pinnedpubkey {} {}",
            sh_quote(pin),
            sh_quote(&url)
        ),
        None => format!("curl -fsL {}", sh_quote(&url)),
    };
    // A plain `curl … | sh` whose fetch fails (a used or expired code is a bare 404) feeds `sh`
    // nothing and exits 0: say why and fail instead. `$?` is curl's exit status: 22 for the
    // 404, or 56 when curl, failing on it, drops the connection first (HTTP/2).
    format!(
        "{{ {fetch} || echo \"c=$?;\" {}; }} | sh",
        sh_quote(&fetch_failed(name))
    )
}

/// What the one-liner runs when its script can't be fetched; `$c` is curl's exit status.
fn fetch_failed(name: &str) -> String {
    format!(
        "if [ \"$c\" = 22 ] || [ \"$c\" = 56 ]; then echo \"pooltime: no setup script at that link: it works once, until the machine joins, and for 10 minutes at most. Make a new one on the fleet server: pooltime server add-machine {name}\" >&2; else echo \"pooltime: couldn't fetch the setup script from the fleet server (curl error $c): is the server up and reachable from here?\" >&2; fi; exit 1"
    )
}
