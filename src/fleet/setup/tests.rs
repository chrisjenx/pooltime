//! The setup script, run for real by `/bin/sh` (piped in, as `curl … | sh` does) in a sandbox
//! home whose commands are stubs: `pooltime`, `brew`, `git`, `curl`, `launchctl` and friends
//! record what they were asked and change the sandbox as the real ones would. No network.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::*;

/// A join code as the server makes them (made up: no server knows it).
fn code() -> String {
    crate::fleet::server::auth::JoinCode::pinned(
        "https://fleet.example.lan:3470",
        &"ab".repeat(32),
        "0123456789abcdef0123456789abcdef",
    )
    .encode()
}
const NAME: &str = "mini-1";
/// The server key pin the script's one request to the server carries.
const PIN: &str = "sha256//c2VydmVyLWtleQ==";

/// The `pooltime` the sandbox installs (from brew, or the release tarball).
const POOLTIME_STUB: &str = r#"#!/bin/sh
printf 'pooltime %s\n' "$*" >> "$FAKE_LOG"
F="$HOME/.fake"
cfg="$HOME/.pooltime/fleet/agent.toml"
case "$1" in --version) echo "pooltime 9.9.9"; exit 0 ;; esac
if [ "$1" = ssh ]; then
    [ -f "$F/ssh" ] || exit 2
    [ "${3:-}" = --help ] && exit 0
    [ -f "$F/ssh-fails" ] && exit 1
    exit 0
fi
[ "$1" = agent ] || exit 0
sub=$2
shift 2
case "$sub" in
join)
    if [ "${1:-}" = --help ]; then
        [ -f "$F/old-pooltime" ] || echo "      --code-file <FILE>"
        exit 0
    fi
    code=$(cat)
    printf '%s' "$code" > "$F/received-code"
    printf '%s' "${CLAUDE_CONFIG_DIR:-}" > "$F/join-config-dir"
    if [ -f "$F/join-fails" ]; then
        echo "Error: the server refused the join code $code: invalid, used or expired join code" >&2
        exit 1
    fi
    mkdir -p "$(dirname "$cfg")"
    printf 'server = "https://fleet.example.lan:3470"\ntoken = "ptf_0000"\nmachine = "%s"\n' "$FAKE_NAME" > "$cfg"
    if [ -f "$F/inference" ]; then
        mkdir -p "$CLAUDE_CONFIG_DIR"
        echo '{"env":{"ANTHROPIC_BASE_URL":"http://pool.example.lan:3460"}}' > "$CLAUDE_CONFIG_DIR/settings.json"
    fi
    echo "joined https://fleet.example.lan:3470 as machine $FAKE_NAME"
    ;;
set)
    if [ "${1:-}" = --help ]; then
        [ -f "$F/role" ] && echo "      --role <ROLE>  --capacity <N>"
        echo "      --repo <NAME=PATH>  --profile <DIR>"
        exit 0
    fi
    if [ -f "$F/set-fails" ]; then
        echo "Error: cannot write agent.toml" >&2
        exit 1
    fi
    grep -v '^# set' "$cfg" > "$cfg.new"
    printf '# set %s\n' "$*" >> "$cfg.new"
    mv "$cfg.new" "$cfg"
    if [ -f "$F/drops-secrets" ]; then
        grep -v -e '^\[secrets\]' -e '^fleet_login' "$cfg" > "$cfg.new"
        mv "$cfg.new" "$cfg"
    fi
    ;;
share)
    if [ "${1:-}" = --help ]; then
        [ -f "$F/share" ] && echo "      --server  --join  --secrets-profile <ID>"
        exit 0
    fi
    grep -q '^\[share\]' "$cfg" || printf '[share]\ndir = ""\nserver = false\nsecrets_profile = ""\n' >> "$cfg"
    case "$*" in
    "--server --join") sed 's/^server = false$/server = true/' "$cfg" > "$cfg.new" ;;
    "--secrets-profile "*) sed "s/^secrets_profile = \"\"$/secrets_profile = \"$2\"/" "$cfg" > "$cfg.new" ;;
    *) exit 2 ;;
    esac
    mv "$cfg.new" "$cfg"
    ;;
trust)
    [ -f "$F/trust" ] || exit 2
    [ "${1:-}" = --help ] && exit 0
    echo "trusted app in ~/.claude-personal"
    ;;
doctor)
    [ -f "$F/doctor" ] || exit 2
    [ "${1:-}" = --help ] && exit 0
    echo "  ok fleet server reachable"
    ;;
service)
    plist=dev.pooltime.fleet-agent.plist
    if [ "$1 ${2:-}" = "install --help" ]; then
        echo "      --yes  Without a terminal, run sudo anyway"
        exit 0
    fi
    # Like sudo, the headless install and the uninstall ask for a password, so they need the
    # terminal on stdin (the sandbox's stand-in for /dev/tty holds a line); without one this
    # pooltime runs no sudo and fails. On Linux lingering may need no sudo (on already, or
    # polkit allows it).
    root=0
    case "$1 ${2:-}" in
    "install --headless")
        root=1
        if [ "$FAKE_OS" = Linux ] && { [ -f "$F/linger" ] || [ -f "$F/polkit" ]; }; then root=0; fi
        ;;
    "uninstall "*) root=1 ;;
    esac
    if [ "$root" = 1 ]; then
        line=''
        IFS= read -r line || true
        if [ -z "$line" ]; then
            echo "Error: this needs sudo and there is no terminal to ask on, so nothing was run as root" >&2
            exit 1
        fi
        touch "$F/sudo-ran"
    fi
    case "$1 ${2:-}" in
    "install --headless")
        if [ "$FAKE_OS" = Darwin ]; then
            touch "$FAKE_DAEMON_DIR/$plist"
            rm -f "$HOME/Library/LaunchAgents/$plist"
        else
            mkdir -p "$HOME/.config/systemd/user"
            touch "$HOME/.config/systemd/user/pooltime-fleet-agent.service" "$F/linger"
        fi
        ;;
    "install ")
        if [ "$FAKE_OS" = Darwin ]; then
            [ -f "$FAKE_DAEMON_DIR/$plist" ] && { echo "a headless service is installed" >&2; exit 1; }
            mkdir -p "$HOME/Library/LaunchAgents"
            touch "$HOME/Library/LaunchAgents/$plist"
        else
            mkdir -p "$HOME/.config/systemd/user"
            touch "$HOME/.config/systemd/user/pooltime-fleet-agent.service"
        fi
        ;;
    "uninstall "*) rm -f "$FAKE_DAEMON_DIR/$plist" "$HOME/Library/LaunchAgents/$plist" ;;
    esac
    ;;
esac
"#;

/// Commands every sandbox has (`name`, body after the shebang).
const STUBS: &[(&str, &str)] = &[
    // Signature checks. By default an OpenSSL 1.1.1: it reads the keys but has no `pkeyutl
    // -rawin`, so it can't check a signature at all. With the `openssl-ok` flag it can and every
    // signature checks; with `openssl-bad` it can, the installer's probe (a throwaway key's
    // signature of `probe.msg`) checks, but the release's signatures don't.
    (
        "openssl",
        r#"printf 'openssl %s\n' "$1" >> "$FAKE_LOG"
F="$HOME/.fake"
case "$1" in
genpkey | pkey) exit 0 ;;
pkeyutl)
    if [ ! -f "$F/openssl-ok" ] && [ ! -f "$F/openssl-bad" ]; then
        echo "pkeyutl: Unknown option: -rawin" >&2
        exit 1
    fi
    case " $* " in
    *" -verify "*/probe.msg" "*) exit 0 ;;
    *" -verify "*) [ -f "$F/openssl-ok" ] ;;
    *) exit 0 ;;
    esac
    ;;
*) exit 1 ;;
esac"#,
    ),
    (
        "uname",
        // An Apple silicon or arm64 machine, or with the `intel` flag an x86_64 one.
        r#"case "${1:-}" in
-m) if [ -f "$HOME/.fake/intel" ]; then echo x86_64; else echo arm64; fi ;;
*) echo "$FAKE_OS" ;;
esac"#,
    ),
    (
        "xcode-select",
        r#"[ -f "$HOME/.fake/no-clt" ] && exit 2; echo /Library/Developer/CommandLineTools"#,
    ),
    ("hostname", "echo mini-1.local"),
    (
        "launchctl",
        r#"printf 'launchctl %s\n' "$*" >> "$FAKE_LOG"
case "$1" in print) [ -f "$HOME/.fake/gui-session" ] ;; esac"#,
    ),
    (
        "loginctl",
        r#"case "$1" in show-user) if [ -f "$HOME/.fake/linger" ]; then echo Linger=yes; else echo Linger=no; fi ;; esac"#,
    ),
    (
        "git",
        r#"printf 'git %s\n' "$*" >> "$FAKE_LOG"
if [ "$1" = clone ]; then
    if [ -f "$HOME/.fake/clone-fails" ]; then
        rm -f "$HOME/.fake/clone-fails"
        echo "fatal: could not read Username for 'https://github.com'" >&2
        exit 128
    fi
    mkdir -p "$3/.git"
fi"#,
    ),
    (
        "curl",
        r#"printf 'curl %s\n' "$*" >> "$FAKE_LOG"
case " $* " in
*" -X DELETE "*)
    cat > "$HOME/.fake/cancelled"
    [ -f "$HOME/.fake/cancel-fails" ] && exit 22
    exit 0
    ;;
esac
out=''
url=''
prev=''
code=''
for a in "$@"; do
    [ "$prev" = -o ] && out=$a
    [ "$prev" = -w ] && code=1
    prev=$a
    url=$a
done
# `sig-net-down`: the release's signatures can't be fetched (curl: couldn't connect).
case "$url" in *.sig) [ -f "$HOME/.fake/sig-net-down" ] && exit 7 ;; esac
case "$url" in
https://claude.ai/install.sh)
    cat <<'EOF'
mkdir -p "$HOME/.local/bin"
echo 'echo 2.1.0' > "$HOME/.local/bin/claude.body"
ln -f "$HOME/.fake/launcher" "$HOME/.local/bin/claude"
EOF
    ;;
*)
    f="$FAKE_RELEASES/${url##*/}"
    # With -w '%{http_code}' (and no -f) a missing file is a 404 that curl itself doesn't fail.
    if [ -z "$out" ] || [ ! -f "$f" ]; then
        [ -n "$code" ] && { printf 404; exit 0; }
        exit 22
    fi
    cp "$f" "$out"
    if [ -n "$code" ]; then printf 200; fi
    ;;
esac"#,
    ),
];

/// Homebrew, put in the sandbox when it "has" brew: it installs the stubs above, as
/// `test_scripts::script` makes them.
const BREW_STUB: &str = r#"#!/bin/sh
printf 'brew %s\n' "$*" >> "$FAKE_LOG"
F="$HOME/.fake"
bin="$HOME/brew/bin"
stub() { cat > "$bin/$1.body"; ln -f "$F/launcher" "$bin/$1"; }
case "$1" in
install)
    shift
    for f in "$@"; do
        case "$f" in
        chrisjenx/tap/pooltime) stub pooltime < "$F/pooltime-stub"; touch "$F/brewed-pooltime" ;;
        gh) echo '[ "$1 $2" = "auth status" ] && [ -f "$HOME/.fake/gh-auth" ]' | stub gh ;;
        bitwarden-cli) stub bw < /dev/null ;;
        *) stub "$f" < /dev/null ;;
        esac
    done
    ;;
list) [ -f "$F/brewed-$3" ] ;;
upgrade) rm -f "$F/old-pooltime" ;;
esac
"#;

/// Commands the script looks for (or the sandbox stubs): never taken from the host, so a CI
/// runner's `gh`, `jq`, `sudo` or `systemctl` can't change what the script sees.
const HOST_HIDDEN: &[&str] = &[
    "brew",
    "bw",
    "claude",
    "curl",
    "gh",
    "git",
    "hostname",
    "jq",
    "launchctl",
    "loginctl",
    "openssl",
    "pooltime",
    "sudo",
    "systemctl",
    "uname",
    "wget",
    "xcode-select",
];

/// The host's `/usr/bin` and `/bin`, linked into one folder without [`HOST_HIDDEN`]: the
/// sandbox's PATH ends here instead of in the host's folders.
fn host_tools(into: &Path) {
    std::fs::create_dir_all(into).unwrap();
    for dir in ["/usr/bin", "/bin"] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            let Some(n) = name.to_str() else { continue };
            if HOST_HIDDEN.contains(&n) || into.join(n).symlink_metadata().is_ok() {
                continue;
            }
            let _ = std::os::unix::fs::symlink(e.path(), into.join(n));
        }
    }
}

struct Sandbox {
    _dir: tempfile::TempDir,
    home: PathBuf,
    stubs: PathBuf,
    host: PathBuf,
    log: PathBuf,
    releases: PathBuf,
    daemon_dir: PathBuf,
    tty: PathBuf,
    os: &'static str,
}

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Sandbox {
    fn new(os: &'static str) -> Sandbox {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("home");
        let stubs = root.join("stubs");
        let releases = root.join("releases");
        let daemon_dir = root.join("LaunchDaemons");
        for d in [
            &home,
            &stubs,
            &releases,
            &daemon_dir,
            &home.join(".fake"),
            &home.join("brew/bin"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let host = root.join("host");
        host_tools(&host);
        for (name, body) in STUBS {
            crate::test_scripts::script(&stubs.join(name), &format!("#!/bin/sh\n{body}\n"));
        }
        std::fs::write(home.join(".fake/pooltime-stub"), POOLTIME_STUB).unwrap();
        crate::test_scripts::launcher(&home.join(".fake/launcher"), "/bin/sh");
        // What the user types at the terminal: y to the sudo question (and, being a line, what
        // the stub pooltime takes for a terminal).
        let tty = root.join("tty");
        std::fs::write(&tty, "y\n").unwrap();
        Sandbox {
            tty,
            host,
            log: root.join("log"),
            _dir: dir,
            home,
            stubs,
            releases,
            daemon_dir,
            os,
        }
    }

    fn flag(&self, name: &str) {
        std::fs::write(self.home.join(".fake").join(name), "").unwrap();
    }

    fn has_flag(&self, name: &str) -> bool {
        self.home.join(".fake").join(name).exists()
    }

    /// No terminal to ask for a password on (`curl … | sh` from a script, say).
    fn without_tty(&self) {
        std::fs::remove_file(&self.tty).unwrap();
    }

    /// The user answers `answer` to the sudo question.
    fn answer(&self, answer: &str) {
        std::fs::write(&self.tty, format!("{answer}\n")).unwrap();
    }

    fn with_brew(&self) {
        crate::test_scripts::script(&self.home.join("brew/bin/brew"), BREW_STUB);
    }

    /// pooltime already installed (from Homebrew).
    fn with_pooltime(&self) {
        let bin = self.home.join("brew/bin/pooltime");
        crate::test_scripts::script(&bin, POOLTIME_STUB);
        self.flag("brewed-pooltime");
    }

    fn with_claude(&self) {
        std::fs::create_dir_all(self.home.join(".local/bin")).unwrap();
        crate::test_scripts::script(
            &self.home.join(".local/bin/claude"),
            "#!/bin/sh\necho 2.1.0\n",
        );
    }

    fn render(&self, opts: &SetupOptions) -> String {
        script(
            NAME,
            &code(),
            opts,
            &Render {
                path_prefix: format!("$HOME/.local/bin:{}", self.home.join("brew/bin").display()),
                daemon_dir: self.daemon_dir.display().to_string(),
            },
            Some(PIN),
        )
    }

    /// Pipe the script into `sh` as `curl … | sh` does: its exit status and everything it
    /// printed.
    fn run(&self, opts: &SetupOptions) -> (i32, String) {
        self.run_env(opts, &[])
    }

    /// [`Sandbox::run`] with these in the environment (`… | POOLTIME_SETUP_YES=1 sh`).
    fn run_env(&self, opts: &SetupOptions, env: &[(&str, &str)]) -> (i32, String) {
        // `curl … | sh` runs whatever sh the machine has: dash on Debian and Ubuntu, bash on
        // macOS. SETUP_TEST_SH tries another here.
        let shell = std::env::var("SETUP_TEST_SH").unwrap_or_else(|_| "/bin/sh".into());
        let mut child = Command::new(shell)
            .env_clear()
            .env("HOME", &self.home)
            .env(
                "PATH",
                format!("{}:{}", self.stubs.display(), self.host.display()),
            )
            .env("FAKE_LOG", &self.log)
            .env("FAKE_OS", self.os)
            .env("FAKE_NAME", NAME)
            .env("FAKE_RELEASES", &self.releases)
            .env("FAKE_DAEMON_DIR", &self.daemon_dir)
            .env("POOLTIME_SETUP_TTY", &self.tty)
            .env("POOLTIME_VERSION", "9.9.9")
            .env("POOLTIME_RELEASE_BASE", "https://releases.example.invalid")
            .envs(env.iter().copied())
            .current_dir(&self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(self.render(opts).as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn clear_log(&self) {
        let _ = std::fs::remove_file(&self.log);
    }

    fn calls(&self, prefix: &str) -> usize {
        self.log().lines().filter(|l| l.starts_with(prefix)).count()
    }

    /// The code reached `agent join` on stdin, and nowhere else: not in any command's
    /// arguments, not in what the script printed.
    fn assert_code_kept(&self, out: &str) {
        let code = code();
        let secret = crate::fleet::server::auth::JoinCode::decode(&code)
            .unwrap()
            .code;
        let log = self.log();
        for needle in [code.as_str(), secret.as_str()] {
            assert!(!out.contains(needle), "code printed:\n{out}");
            assert!(!log.contains(needle), "code on a command line:\n{log}");
        }
    }

    fn received_code(&self) -> String {
        std::fs::read_to_string(self.home.join(".fake/received-code")).unwrap_or_default()
    }
}

/// A release in the sandbox: a tarball holding the pooltime stub, and its good checksum file.
/// Returns the tarball's name.
fn release(sb: &Sandbox) -> String {
    let asset = "pooltime-9.9.9-aarch64-apple-darwin.tar.gz";
    let stage = sb.releases.join("stage");
    std::fs::create_dir_all(&stage).unwrap();
    write_exec(&stage.join("pooltime"), POOLTIME_STUB);
    let tar = Command::new("tar")
        .arg("-czf")
        .arg(sb.releases.join(asset))
        .arg("-C")
        .arg(&stage)
        .arg("pooltime")
        .status()
        .unwrap();
    assert!(tar.success());
    let bytes = std::fs::read(sb.releases.join(asset)).unwrap();
    let good = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    std::fs::write(
        sb.releases.join("SHA256SUMS"),
        format!("{}  other.tar.gz\n{good}  {asset}\n", "0".repeat(64)),
    )
    .unwrap();
    // The stub openssl decides whether these check.
    for sig in ["SHA256SUMS.ed25519.sig", "SHA256SUMS.mldsa65.sig"] {
        std::fs::write(sb.releases.join(sig), "sig").unwrap();
    }
    asset.to_string()
}

fn opts() -> SetupOptions {
    SetupOptions {
        repos: vec![
            RepoSpec {
                name: "app".into(),
                url: "https://github.com/example/app.git".into(),
            },
            RepoSpec {
                name: "web".into(),
                url: "https://github.com/example/web.git".into(),
            },
        ],
        ..Default::default()
    }
}

#[test]
fn the_script_starts_with_its_settings_quoted() {
    let o = SetupOptions {
        role: Some("heavy".into()),
        capacity: Some(4),
        repos: opts().repos,
        profile: Some("~/.claude-personal".into()),
        gui: true,
        ssh: Some("me@mini-1.example.lan".into()),
        ..Default::default()
    };
    let s = script(NAME, "<join code>", &o, &Render::default(), None);
    let head: Vec<&str> = s.lines().take(21).collect();
    assert_eq!(
        head.join("\n"),
        r#"#!/bin/sh
# pooltime: set this machine up as fleet agent mini-1. Made by the fleet server for this
# one machine; safe to run again. It carries a single-use join code: don't save or share it.
set -eu
P_NAME='mini-1'
P_CODE='<join code>'
P_PROFILE='~/.claude-personal'
P_ROLE='heavy'
P_CAPACITY='4'
P_GUI='1'
P_SSH='me@mini-1.example.lan'
P_SHARE='1'
P_SECRETS='claude-personal'
P_OFF=''
P_REPOS='app https://github.com/example/app.git
web https://github.com/example/web.git'
P_FORMULA='chrisjenx/tap/pooltime'
P_DAEMON_DIR='/Library/LaunchDaemons'
P_CANCEL_URL=''
P_PIN=''
P_PATH_PREFIX="$HOME/.local/bin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/home/linuxbrew/.linuxbrew/bin""#
    );
    // The project's install.sh is inlined whole, and its heredoc can't end early.
    assert!(s.contains(INSTALL_SH.trim_end()));
    assert!(!s.contains(INSTALL_MARK));
    assert!(!INSTALL_SH.lines().any(|l| l == "POOLTIME_INSTALL_SH"));
    assert!(s.trim_end().ends_with("main \"$@\""));
    // Valid sh, for every shell that may run it.
    for sh in ["/bin/sh", "/bin/bash", "/bin/dash", "/usr/bin/dash"] {
        if !Path::new(sh).exists() {
            continue;
        }
        let out = Command::new(sh).args(["-n", "-c", &s]).output().unwrap();
        assert!(
            out.status.success(),
            "{sh}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn defaults_are_the_fleets_profile_and_no_role() {
    let s = script(
        NAME,
        &code(),
        &SetupOptions::default(),
        &Render::default(),
        Some(PIN),
    );
    assert!(s.contains("P_PROFILE='~/.claude-personal'\n"));
    // Where it drops its code when the machine has joined already, and the pin for that.
    assert!(s.contains(
        "P_CANCEL_URL='https://fleet.example.lan:3470/fleet/v1/join/0123456789abcdef0123456789abcdef'\n"
    ));
    assert!(s.contains(&format!("P_PIN='{PIN}'\n")));
    assert!(s.contains("P_ROLE=''\n"));
    assert!(s.contains("P_GUI='0'\n"));
    assert!(s.contains("P_REPOS=''\n"));
}

#[test]
fn one_liners_pin_the_server_or_trust_the_system() {
    let secret = "0123456789abcdef0123456789abcdef";
    let failed = sh_quote(&fetch_failed(NAME));
    assert_eq!(
        one_liner("https://fleet.example.lan:3470/", secret, Some("sha256//AbC+/="), NAME),
        format!("{{ curl -fsLk --pinnedpubkey 'sha256//AbC+/=' 'https://fleet.example.lan:3470/fleet/v1/join/0123456789abcdef0123456789abcdef/install.sh' || echo \"c=$?;\" {failed}; }} | sh")
    );
    assert_eq!(
        one_liner("https://fleet.example.com", secret, None, NAME),
        format!("{{ curl -fsL 'https://fleet.example.com/fleet/v1/join/0123456789abcdef0123456789abcdef/install.sh' || echo \"c=$?;\" {failed}; }} | sh")
    );
}

/// A link whose script can't be fetched fails with a reason (naming the machine), where `curl … |
/// sh` would exit 0 having run nothing; curl's own error line is silenced (`-s`).
#[test]
fn a_one_liner_that_cannot_fetch_fails_saying_why() {
    for (code, says) in [
        (22, "pooltime: no setup script at that link"),
        (56, "pooltime: no setup script at that link"),
        (
            7,
            "couldn't fetch the setup script from the fleet server (curl error 7)",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let curl = dir.path().join("curl");
        // A real curl prints its `curl: (22) …` line only without -s (or with -S).
        crate::test_scripts::script(
            &curl,
            &format!(
                "#!/bin/sh
case \"$1\" in *s*) ;; *) echo 'curl: ({code}) failed' >&2 ;; esac\nexit {code}\n"
            ),
        );
        let line = one_liner("https://fleet.example.com", &"0".repeat(32), None, NAME);
        let out = Command::new("/bin/sh")
            .args(["-c", &line])
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(says), "{err}");
        assert!(!err.contains("curl: ("), "{err}");
        if code != 7 {
            assert!(err.contains("pooltime server add-machine mini-1"), "{err}");
        }
    }
}

#[test]
fn a_fresh_mac_with_homebrew_is_set_up_and_a_second_run_changes_nothing() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    let log = sb.log();
    let order = [
        "brew install chrisjenx/tap/pooltime",
        "curl -fsSL https://claude.ai/install.sh",
        "brew install gh jq bitwarden-cli",
        "pooltime agent join --code-file -",
        "git clone https://github.com/example/app.git",
        "git clone https://github.com/example/web.git",
        "pooltime agent set --profile ~/.claude-personal --claude",
        "pooltime agent service install --headless",
    ];
    let mut at = 0;
    for step in order {
        let found = log[at..]
            .find(step)
            .unwrap_or_else(|| panic!("{step} missing after {at}:\n{log}"));
        at += found + step.len();
    }
    // The code went to `agent join` on stdin, its key into the profile the agent serves.
    assert_eq!(sb.received_code().trim(), code());
    assert_eq!(
        std::fs::read_to_string(sb.home.join(".fake/join-config-dir")).unwrap(),
        sb.home.join(".claude-personal").display().to_string()
    );
    sb.assert_code_kept(&out);
    // The service gets claude's absolute path; views attach with user@hostname.
    let claude = sb.home.join(".local/bin/claude");
    assert!(
        log.contains(&format!("--claude {} --ssh", claude.display())),
        "{log}"
    );
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap();
    assert!(
        log.contains(&format!("--ssh {}@mini-1.local", user.trim())),
        "{log}"
    );
    assert!(log.contains(&format!("--repo app={}", sb.home.join("git/app").display())));
    assert!(sb
        .daemon_dir
        .join("dev.pooltime.fleet-agent.plist")
        .exists());
    // What is left: the console list, inference (the server handed out no key), trust.
    let left = &out[out.find("Left for you").expect(&out)..];
    for item in [
        "Remote Login",
        "Energy",
        "FileVault",
        "Xcode",
        "xcodebuild -downloadPlatform iOS",
        "Android Studio",
        "inference not configured",
        "trust ~/git/app once",
        "gh auth login --insecure-storage",
    ] {
        assert!(left.contains(item), "{item} missing:\n{left}");
    }
    assert!(out.contains("Done: mini-1 is set up."), "{out}");

    sb.clear_log();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    let log = sb.log();
    for not_again in [
        "brew install",
        "curl -fsSL",
        "pooltime agent join --code-file",
        "git clone",
        "pooltime agent service install",
    ] {
        assert!(!log.contains(not_again), "{not_again} ran again:\n{log}");
    }
    for done in [
        "pooltime present",
        "joined as mini-1",
        "~/git/app is cloned",
        "installed as a headless launchd daemon",
    ] {
        assert!(out.contains(done), "{done} missing:\n{out}");
    }
}

#[test]
fn a_failed_step_stops_and_the_next_run_carries_on_from_there() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("clone-fails");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 1, "{out}");
    assert!(out.contains("! cloning app failed"), "{out}");
    // Joined by then: the one-liner's code is spent, so the way on is not that one-liner.
    assert!(
        out.contains("stopped: this machine has joined the fleet as mini-1"),
        "{out}"
    );
    assert!(out.contains("pooltime server add-machine mini-1"), "{out}");
    assert_eq!(sb.calls("pooltime agent service"), 0);
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    // Installed and joined once; the clone tried again.
    assert_eq!(sb.calls("brew install chrisjenx/tap/pooltime"), 1);
    assert_eq!(sb.calls("pooltime agent join --code-file"), 1);
    assert_eq!(sb.calls("git clone https://github.com/example/app.git"), 2);
    assert_eq!(sb.calls("pooltime agent service install --headless"), 1);
}

/// Under `curl … | sh` stdin is the pipe. Without a terminal nothing runs as root, even where
/// sudo needs no password: it stops saying how to finish without the spent code.
#[test]
fn without_a_terminal_nothing_runs_as_root() {
    for os in ["Darwin", "Linux"] {
        let sb = Sandbox::new(os);
        sb.with_brew();
        sb.without_tty();
        // POOLTIME_SETUP_YES approves the question; it can't stand in for the terminal.
        let (status, out) = sb.run_env(&opts(), &[("POOLTIME_SETUP_YES", "1")]);
        assert_eq!(status, 1, "{out}");
        assert!(!sb.has_flag("sudo-ran"), "{out}");
        assert!(out.contains("nothing was run as root"), "{out}");
        let pt = sb.home.join("brew/bin/pooltime");
        assert!(
            out.contains(&format!(
                "{} agent service install --headless",
                pt.display()
            )),
            "{out}"
        );
        assert!(out.contains("agent doctor"), "{out}");
        assert!(out.contains("pooltime server add-machine mini-1"), "{out}");
        sb.assert_code_kept(&out);
        if os == "Darwin" {
            // Not even tried: the daemon needs sudo.
            assert_eq!(sb.calls("pooltime agent service"), 0, "{}", sb.log());
        }
    }

    // On Linux lingering may need no sudo (polkit): a pooltime that never runs sudo without a
    // terminal is let try.
    let sb = Sandbox::new("Linux");
    sb.with_brew();
    sb.without_tty();
    sb.flag("polkit");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(!sb.has_flag("sudo-ran"), "{out}");
    assert!(out.contains("installed as a systemd user unit"), "{out}");
}

/// With a terminal it says what will run as root and asks first; no is a clean stop, and
/// POOLTIME_SETUP_YES=1 answers for the user.
#[test]
fn the_service_step_asks_before_sudo() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.answer("n");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 1, "{out}");
    assert!(out.contains("Go ahead? [y/N]"), "{out}");
    assert!(out.contains("sudo installs"), "{out}");
    assert!(
        out.contains("not approved, so nothing was run as root"),
        "{out}"
    );
    assert_eq!(sb.calls("pooltime agent service"), 0, "{}", sb.log());

    let (status, out) = sb.run_env(&opts(), &[("POOLTIME_SETUP_YES", "1")]);
    assert_eq!(status, 0, "{out}");
    assert!(out.contains("approved by POOLTIME_SETUP_YES=1"), "{out}");
    assert!(!out.contains("Go ahead?"), "{out}");
    assert!(sb.has_flag("sudo-ran"));

    // y at the terminal.
    let sb = Sandbox::new("Linux");
    sb.with_brew();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(out.contains("Go ahead? [y/N]"), "{out}");
    assert!(sb.has_flag("sudo-ran"));
}

#[test]
fn the_service_step_can_be_skipped() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let (status, out) = sb.run_env(&opts(), &[("POOLTIME_SETUP_NO_SERVICE", "1")]);
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent service"), 0, "{}", sb.log());
    assert!(!out.contains("Go ahead?"), "{out}");
    let left = &out[out.find("Left for you").expect(&out)..];
    assert!(
        left.contains("the agent service isn't installed (POOLTIME_SETUP_NO_SERVICE=1)"),
        "{left}"
    );
}

/// A shared machine whose Homebrew is someone else's: POOLTIME_SETUP_NO_BREW keeps out of it,
/// pooltime comes from the release into ~/.local/bin, which new shells then find.
#[test]
fn no_brew_installs_into_the_home_and_puts_it_on_path() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.with_claude();
    release(&sb);
    let (status, out) = sb.run_env(
        &opts(),
        &[("POOLTIME_SETUP_NO_BREW", "1"), ("SHELL", "/bin/zsh")],
    );
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("brew"), 0, "{}", sb.log());
    let pt = sb.home.join(".local/bin/pooltime");
    assert!(pt.exists());
    assert!(out.contains("gh isn't installed"), "{out}");
    // Printed commands name it whole: a new shell may not have ~/.local/bin yet.
    assert!(
        out.contains(&format!("{} agent setup --base-url", pt.display())),
        "{out}"
    );
    let zprofile = sb.home.join(".zprofile");
    let rc = std::fs::read_to_string(&zprofile).unwrap();
    assert_eq!(rc.matches(".local/bin").count(), 1, "{rc}");
    // Once only.
    let (status, out) = sb.run_env(
        &opts(),
        &[("POOLTIME_SETUP_NO_BREW", "1"), ("SHELL", "/bin/zsh")],
    );
    assert_eq!(status, 0, "{out}");
    assert!(
        out.contains("~/.local/bin is on PATH in new shells (.zprofile)"),
        "{out}"
    );
    let rc = std::fs::read_to_string(&zprofile).unwrap();
    assert_eq!(rc.matches(".local/bin").count(), 1, "{rc}");
}

/// An Intel Mac has no release build: setup stops before Homebrew or the installer and says how
/// to build pooltime from source; with pooltime already there (built from source) it carries on.
#[test]
fn an_intel_mac_is_told_to_build_pooltime_from_source() {
    let sb = Sandbox::new("Darwin");
    sb.flag("intel");
    sb.with_brew();
    sb.with_claude();
    release(&sb);
    let (status, out) = sb.run(&opts());
    assert_ne!(status, 0, "{out}");
    assert!(out.contains("this is an Intel Mac"), "{out}");
    assert!(out.contains("cargo install --locked --git"), "{out}");
    assert_eq!(sb.calls("brew install"), 0, "{}", sb.log());
    assert!(!sb.home.join(".local/bin/pooltime").exists());

    sb.with_pooltime();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(!out.contains("this is an Intel Mac"), "{out}");
}

/// Nothing installed in ~/.local/bin: no shell profile is touched.
#[test]
fn shell_profiles_are_left_alone_when_nothing_went_into_local_bin() {
    let sb = Sandbox::new("Linux");
    sb.with_brew();
    sb.with_pooltime();
    std::fs::create_dir_all(sb.home.join("brew/bin")).unwrap();
    crate::test_scripts::script(&sb.home.join("brew/bin/claude"), "#!/bin/sh\necho 2.1.0\n");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(!sb.home.join(".profile").exists(), "{out}");
    assert!(!sb.home.join(".zprofile").exists(), "{out}");
}

/// Run again with a new code on a machine already joined under that name: the join is
/// skipped and the server told to drop the code (by the code itself, kept off command lines).
#[test]
fn a_new_code_for_a_joined_machine_is_dropped() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(!sb.has_flag("cancelled"));
    sb.clear_log();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent join --code-file"), 0);
    let sent = std::fs::read_to_string(sb.home.join(".fake/cancelled")).unwrap();
    assert_eq!(
        sent,
        "url = \"https://fleet.example.lan:3470/fleet/v1/join/0123456789abcdef0123456789abcdef\"\n"
    );
    assert!(
        sb.log()
            .contains(&format!("curl -fs -X DELETE -k --pinnedpubkey {PIN} -K -")),
        "{}",
        sb.log()
    );
    assert!(out.contains("dropped it on the fleet server"), "{out}");
    sb.assert_code_kept(&out);
    // A server that can't be told: said, and setup carries on.
    sb.flag("cancel-fails");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(
        out.contains("couldn't drop this script's unused code"),
        "{out}"
    );
}

/// Views attach with what the script set: said, with how to change it, and with no --ssh it is
/// left to check.
#[test]
fn the_ssh_target_is_said_and_how_to_change_it() {
    let sb = Sandbox::new("Linux");
    sb.with_brew();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(
        out.contains("views attach to sessions here with ssh "),
        "{out}"
    );
    let left = &out[out.find("Left for you").expect(&out)..];
    assert!(left.contains("agent set --ssh USER@HOST"), "{left}");

    let sb = Sandbox::new("Linux");
    sb.with_brew();
    let o = SetupOptions {
        ssh: Some("me@mini-1.example.lan".into()),
        ..opts()
    };
    let (status, out) = sb.run(&o);
    assert_eq!(status, 0, "{out}");
    assert!(
        out.contains("views attach to sessions here with ssh me@mini-1.example.lan; to change it:"),
        "{out}"
    );
    assert!(!out.contains("check views reach this machine"), "{out}");
}

/// A failing `agent set` stops with its error showing, rather than exiting silently.
#[test]
fn failing_to_save_the_settings_stops_with_a_reason() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("set-fails");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 1, "{out}");
    assert!(out.contains("Error: cannot write agent.toml"), "{out}");
    assert!(out.contains("! saving the agent settings failed"), "{out}");
    assert!(
        out.contains("Left for you") || out.contains("stopped:"),
        "{out}"
    );
}

#[test]
fn a_half_done_machine_gets_only_what_is_missing() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.with_pooltime();
    sb.flag("old-pooltime");
    sb.with_claude();
    std::fs::create_dir_all(sb.home.join("git/app/.git")).unwrap();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    let log = sb.log();
    assert!(
        !log.contains("brew install chrisjenx/tap/pooltime"),
        "{log}"
    );
    assert!(log.contains("brew upgrade chrisjenx/tap/pooltime"), "{log}");
    assert!(!log.contains("curl"), "{log}");
    assert!(
        !log.contains("git clone https://github.com/example/app.git"),
        "{log}"
    );
    assert!(
        log.contains("git clone https://github.com/example/web.git"),
        "{log}"
    );
}

#[test]
fn missing_command_line_tools_stop_before_anything_is_installed() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("no-clt");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 1, "{out}");
    assert!(out.contains("xcode-select --install"), "{out}");
    assert_eq!(sb.log(), "");
}

#[test]
fn without_homebrew_pooltime_comes_from_the_release_checked_against_its_checksum() {
    let sb = Sandbox::new("Darwin");
    let asset = release(&sb);
    let bytes = std::fs::read(sb.releases.join(&asset)).unwrap();
    let good = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let sums = sb.releases.join("SHA256SUMS");

    std::fs::write(&sums, format!("{}  {asset}\n", "0".repeat(64))).unwrap();
    let (status, out) = sb.run(&opts());
    assert_ne!(status, 0, "{out}");
    assert!(out.contains("checksum mismatch"), "{out}");
    assert!(!sb.home.join(".local/bin/pooltime").exists());

    // A signature that doesn't check stops it before the checksum is even looked at.
    std::fs::write(&sums, format!("{good}  {asset}\n")).unwrap();
    sb.flag("openssl-bad");
    let (status, out) = sb.run(&opts());
    assert_ne!(status, 0, "{out}");
    assert!(out.contains("signature does not match"), "{out}");
    assert!(!sb.home.join(".local/bin/pooltime").exists());
    std::fs::remove_file(sb.home.join(".fake/openssl-bad")).unwrap();

    // So does a release with no signatures.
    let ml = sb.releases.join("SHA256SUMS.mldsa65.sig");
    std::fs::rename(&ml, sb.releases.join("moved")).unwrap();
    let (status, out) = sb.run(&opts());
    assert_ne!(status, 0, "{out}");
    assert!(out.contains("is not signed"), "{out}");
    std::fs::rename(sb.releases.join("moved"), &ml).unwrap();

    // Signatures that can't be fetched are not "not signed", but it still doesn't install.
    sb.flag("sig-net-down");
    let (status, out) = sb.run(&opts());
    assert_ne!(status, 0, "{out}");
    assert!(
        out.contains("couldn't fetch https://releases.example.invalid/"),
        "{out}"
    );
    assert!(
        out.contains("SHA256SUMS.ed25519.sig (curl error 7)"),
        "{out}"
    );
    assert!(!out.contains("not signed"), "{out}");
    assert!(!sb.home.join(".local/bin/pooltime").exists());
    std::fs::remove_file(sb.home.join(".fake/sig-net-down")).unwrap();

    // An openssl that can't check signatures (OpenSSL 1.1.1 reads the keys but has no
    // `pkeyutl -rawin`): skipped and said so, never taken for a bad signature, and the checksum
    // still holds.
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(out.contains("signatures skipped"), "{out}");
    assert!(out.contains("checksum only"), "{out}");
    assert!(!out.contains("does not match"), "{out}");
    assert!(out.contains("checksum verified"), "{out}");
    std::fs::remove_file(sb.home.join(".local/bin/pooltime")).unwrap();

    sb.flag("openssl-ok");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(
        out.contains("signatures verified (Ed25519 and ML-DSA-65)"),
        "{out}"
    );
    assert!(out.contains("checksum verified"), "{out}");
    assert!(sb.home.join(".local/bin/pooltime").exists());
    // No Homebrew: gh and jq are only suggested.
    assert!(out.contains("gh isn't installed"), "{out}");
}

#[test]
fn linux_gets_a_lingering_systemd_unit() {
    let sb = Sandbox::new("Linux");
    sb.with_brew();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(sb
        .home
        .join(".config/systemd/user/pooltime-fleet-agent.service")
        .exists());
    assert!(out.contains("installed as a systemd user unit"), "{out}");
    assert!(!out.contains("FileVault"), "{out}");
    sb.clear_log();
    let (status, _) = sb.run(&opts());
    assert_eq!(status, 0);
    assert_eq!(sb.calls("pooltime agent service install"), 0);
}

#[test]
fn gui_needs_a_login_session_and_replaces_a_headless_daemon() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let gui = SetupOptions {
        gui: true,
        ..opts()
    };
    let (status, out) = sb.run(&gui);
    assert_eq!(status, 1, "{out}");
    assert!(
        out.contains("nobody is logged in at this Mac's console"),
        "{out}"
    );
    assert!(out.contains("Automatically log in as"), "{out}");
    assert!(out.contains("FileVault off"), "{out}");
    // Logged in now, and a headless daemon from an earlier setup is there.
    sb.flag("gui-session");
    std::fs::write(sb.daemon_dir.join("dev.pooltime.fleet-agent.plist"), "").unwrap();
    sb.clear_log();
    let (status, out) = sb.run(&gui);
    assert_eq!(status, 0, "{out}");
    let log = sb.log();
    let un = log.find("pooltime agent service uninstall").expect(&log);
    let inst = log.find("pooltime agent service install").expect(&log);
    assert!(un < inst, "{log}");
    assert!(!log.contains("install --headless"), "{log}");
    assert!(sb
        .home
        .join("Library/LaunchAgents/dev.pooltime.fleet-agent.plist")
        .exists());
    assert!(out.contains("automatic login vs FileVault"), "{out}");
}

#[test]
fn a_failed_join_never_shows_the_code() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("join-fails");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 1, "{out}");
    assert!(out.contains("joining failed"), "{out}");
    sb.assert_code_kept(&out);
}

#[test]
fn a_machine_joined_under_another_name_is_left_alone() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let cfg = sb.home.join(".pooltime/fleet/agent.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "token = \"t\"\nmachine = \"mini-9\"\n").unwrap();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 1, "{out}");
    assert!(out.contains("already joined as mini-9"), "{out}");
    assert_eq!(sb.calls("pooltime agent join --code-file"), 0);
}

#[test]
fn role_capacity_trust_inference_and_doctor_when_the_agent_has_them() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let o = SetupOptions {
        role: Some("heavy".into()),
        capacity: Some(4),
        ..opts()
    };
    // Not yet: noted as left to do.
    let (status, out) = sb.run(&o);
    assert_eq!(status, 0, "{out}");
    assert!(!sb.log().contains("--role"), "{}", sb.log());
    assert!(out.contains("role heavy isn't set"), "{out}");
    assert!(out.contains("capacity 4 isn't set"), "{out}");
    // An agent that takes them (and trusts repos, and has a doctor): used, and the changed
    // settings reinstall (restart) the service.
    for f in ["role", "trust", "doctor", "inference"] {
        sb.flag(f);
    }
    // Inference comes with a join: pretend this machine joined with a key.
    let settings = sb.home.join(".claude-personal/settings.json");
    std::fs::write(&settings, r#"{"env":{"ANTHROPIC_BASE_URL":"http://pool"}}"#).unwrap();
    sb.clear_log();
    let (status, out) = sb.run(&o);
    assert_eq!(status, 0, "{out}");
    let log = sb.log();
    assert!(log.contains("--role heavy --capacity 4"), "{log}");
    assert!(log.contains("pooltime agent trust --all"), "{log}");
    assert!(log.contains("pooltime agent doctor"), "{log}");
    assert!(
        log.contains("pooltime agent service install --headless"),
        "{log}"
    );
    assert!(out.contains("repos trusted in Claude Code"), "{out}");
    assert!(out.contains("Claude Code here uses the pool"), "{out}");
    assert!(!out.contains("inference not configured"), "{out}");
    assert!(!out.contains("trust ~/git/app once"), "{out}");
    assert!(sb.has_flag("role"));
}

#[test]
fn ssh_is_set_up_when_this_pooltime_has_it() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    // An older pooltime: nothing said, nothing run.
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(!sb.log().contains("pooltime ssh setup\n"), "{}", sb.log());
    assert!(!out.contains("other fleet machines"), "{out}");
    sb.flag("ssh");
    sb.clear_log();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(sb.log().contains("pooltime ssh setup\n"), "{}", sb.log());
    assert!(
        out.contains("to the other fleet machines through the fleet server")
            && out.contains("on this machine only"),
        "{out}"
    );
    sb.flag("ssh-fails");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert!(out.contains("pooltime ssh setup"), "{out}");
    assert!(out.contains("failed (above)"), "{out}");
}

#[test]
fn a_new_machine_joins_config_sync_and_gets_secrets_once() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("share");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    let log = sb.log();
    let set = log.find("pooltime agent set --profile").expect(&log);
    let share = log
        .find("pooltime agent share --server --join")
        .unwrap_or_else(|| panic!("no share:\n{log}"));
    let secrets = log
        .find("pooltime agent share --secrets-profile claude-personal")
        .unwrap_or_else(|| panic!("no secrets:\n{log}"));
    assert!(set < share && share < secrets, "{log}");
    assert!(
        out.contains("config sync through the fleet server on"),
        "{out}"
    );
    assert!(
        out.contains("secrets from the fleet server go into claude-personal"),
        "{out}"
    );
    // Turning sync on doesn't reinstall the service (the agent picks it up running).
    assert_eq!(sb.calls("pooltime agent service install"), 1, "{log}");

    sb.clear_log();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share"), 0, "{}", sb.log());
    assert!(
        out.contains("config sync through the fleet server is on"),
        "{out}"
    );
    assert!(
        out.contains("installed as a headless launchd daemon"),
        "{out}"
    );
}

#[test]
fn sync_and_secrets_can_be_left_off() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("share");
    // A laptop (light): neither, and nothing said about them.
    let light = SetupOptions {
        role: Some("light".into()),
        ..opts()
    };
    assert!(!light.share() && light.secrets_profile().is_none());
    let (status, out) = sb.run(&light);
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share"), 0, "{}", sb.log());
    assert!(!out.contains("config sync"), "{out}");
    // Left off with the code: no bw, and no question.
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let no_secrets = SetupOptions {
        no_secrets: true,
        ..light
    };
    let (status, out) = sb.run(&no_secrets);
    assert_eq!(status, 0, "{out}");
    assert!(!sb.log().contains("bitwarden-cli"), "{}", sb.log());
    assert!(!out.contains("use the fleet's secrets?"), "{out}");
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("share");

    // Chosen with the code.
    let off = SetupOptions {
        no_share: true,
        no_secrets: true,
        ..opts()
    };
    assert!(off.sync_summary().contains("leaves config sync off"));
    assert!(off.sync_summary().contains("leaves secrets delivery off"));
    let s = script(NAME, &code(), &off, &Render::default(), None);
    assert!(s.contains("P_SHARE='0'\n") && s.contains("P_SECRETS=''\n"));
    assert!(s.contains("P_OFF='share secrets'\n"), "{s}");
    let (status, out) = sb.run(&off);
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share"), 0, "{}", sb.log());
    assert!(out.contains("config sync left off (as asked)"), "{out}");
    // Nor the fleet's Bitwarden login: kept off in agent.toml, which still reads.
    let agent_toml = sb.home.join(".pooltime/fleet/agent.toml");
    let text = std::fs::read_to_string(&agent_toml).unwrap();
    assert!(
        text.contains("\n[secrets]\nfleet_login = false\n"),
        "{text}"
    );
    let v: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(v["secrets"]["fleet_login"].as_bool(), Some(false));

    // Or on the machine, before `sh`.
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("share");
    let (status, out) = sb.run_env(
        &opts(),
        &[
            ("POOLTIME_SETUP_NO_SHARE", "1"),
            ("POOLTIME_SETUP_NO_SECRETS", "1"),
        ],
    );
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share"), 0, "{}", sb.log());
    assert!(!sb.log().contains("bitwarden-cli"), "{}", sb.log());
    let text = std::fs::read_to_string(sb.home.join(".pooltime/fleet/agent.toml")).unwrap();
    assert_eq!(text.matches("[secrets]").count(), 1, "{text}");
    let left = &out[out.find("Left for you").expect(&out)..];
    assert!(
        left.contains("config sync is off: ") && left.contains("agent share --server --join"),
        "{left}"
    );
    assert!(
        left.contains("pooltime agent share --secrets-profile claude-personal"),
        "{left}"
    );

    // The opt-out is kept: running setup again without the variables doesn't turn them on.
    sb.clear_log();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share"), 0, "{}", sb.log());
    assert!(out.contains("config sync is off here"), "{out}");
    assert!(out.contains("secrets delivery is off here"), "{out}");
    let text = std::fs::read_to_string(sb.home.join(".pooltime/fleet/agent.toml")).unwrap();
    assert_eq!(text.matches("[secrets]").count(), 1, "written once: {text}");
}

/// Setting a Mac up asks whether it may use the fleet's secrets, a light one too; once.
#[test]
fn a_mac_gets_the_fleets_secrets_only_when_the_user_says_so() {
    let login = |sb: &Sandbox| {
        let text = std::fs::read_to_string(sb.home.join(".pooltime/fleet/agent.toml")).unwrap();
        assert!(text.matches("fleet_login").count() <= 2, "{text}");
        let v: toml::Value = toml::from_str(&text).unwrap();
        v.get("secrets")
            .map(|s| s["fleet_login"].as_bool().unwrap())
    };
    let new = |os: &'static str| {
        let sb = Sandbox::new(os);
        sb.with_brew();
        for f in ["share", "role"] {
            sb.flag(f);
        }
        sb
    };
    let delivery = "pooltime agent share --secrets-profile";
    let yes = [("POOLTIME_SETUP_YES", "1")];
    for role in ["heavy", "light"] {
        let opts = SetupOptions {
            role: Some(role.into()),
            ..opts()
        };
        for (answer, on) in [("y", true), ("n", false), ("what?", false)] {
            let sb = new("Darwin");
            sb.answer(answer);
            let (status, out) = sb.run_env(&opts, &yes);
            assert_eq!(status, 0, "{out}");
            assert!(
                out.contains("Let this Mac use the fleet's secrets? [y/N]"),
                "{out}"
            );
            assert_eq!(login(&sb), Some(on), "{role} {answer:?}");
            assert_eq!(sb.log().contains("bitwarden-cli"), on, "{role} {answer:?}");
            let delivered = usize::from(on && role == "heavy");
            assert_eq!(sb.calls(delivery), delivered, "{role} {answer:?}");
            assert_eq!(out.contains("as you answered"), !on, "{out}");
            // Decided: not asked again.
            sb.answer("y");
            let (_, out) = sb.run_env(&opts, &yes);
            assert!(!out.contains("use the fleet's secrets?"), "{out}");
            assert_eq!(login(&sb), Some(on), "{role} {answer:?}");
            assert_eq!(sb.log().contains("bitwarden-cli"), on, "{role} {answer:?}");
            // Nor when a light one becomes a heavy one.
            let (_, out) = sb.run_env(&self::opts(), &yes);
            assert_eq!(login(&sb), Some(on), "{out}");
            assert_eq!(sb.calls(delivery), usize::from(on), "{role} {answer:?}");
        }
        // Nobody to ask: off, until a run on a terminal asks.
        let sb = new("Darwin");
        sb.without_tty();
        let (_, out) = sb.run(&opts);
        assert!(out.contains("no terminal to ask you on"), "{out}");
        assert_eq!((login(&sb), sb.calls(delivery)), (Some(false), 0));
        sb.answer("y");
        let (status, out) = sb.run(&opts);
        assert_eq!(status, 0, "{out}");
        assert_eq!(login(&sb), Some(true), "{out}");
        assert_eq!(sb.calls(delivery), usize::from(role == "heavy"));
        // Said beforehand.
        let sb = new("Darwin");
        sb.without_tty();
        let (_, out) = sb.run_env(&opts, &[("POOLTIME_SETUP_SECRETS", "1")]);
        assert_eq!(login(&sb), Some(true), "{out}");
    }
    // A later step stops the script: the answer is saved already.
    for (answer, on) in [("y", true), ("n", false)] {
        let sb = new("Darwin");
        sb.answer(answer);
        sb.flag("clone-fails");
        let (status, out) = sb.run_env(&opts(), &yes);
        assert_eq!((status, login(&sb)), (1, Some(on)), "{out}");
    }
    // A pooltime that doesn't know the setting drops it when it saves: written again.
    for (answer, want) in [(Some("y"), true), (Some("n"), false), (None, false)] {
        let sb = new("Darwin");
        sb.flag("drops-secrets");
        match answer {
            Some(a) => sb.answer(a),
            None => sb.without_tty(),
        }
        let (_, out) = sb.run_env(&opts(), &yes);
        assert_eq!(login(&sb), Some(want), "{answer:?}: {out}");
        let left = std::fs::read_dir(sb.home.join(".pooltime/fleet")).unwrap();
        let tmp = |e: std::fs::DirEntry| e.file_name().to_string_lossy().contains(".tmp-");
        assert!(
            !left.flatten().any(tmp),
            "no second copy of the token stays"
        );
    }
    // Couldn't ask, then left off with the code: not asked any more.
    let sb = new("Darwin");
    sb.without_tty();
    sb.run(&opts());
    sb.answer("y");
    sb.run_env(&opts(), &[("POOLTIME_SETUP_NO_SECRETS", "1")]);
    let (_, out) = sb.run(&opts());
    assert!(!out.contains("use the fleet's secrets?"), "{out}");
    assert_eq!(login(&sb), Some(false), "{out}");
    // Turned on by hand after a run that couldn't ask: left on.
    let sb = new("Darwin");
    sb.without_tty();
    sb.run(&opts());
    let cfg = sb.home.join(".pooltime/fleet/agent.toml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(
        &cfg,
        text.replace("fleet_login = false", "fleet_login = true"),
    )
    .unwrap();
    let (_, out) = sb.run(&opts());
    assert_eq!(login(&sb), Some(true), "{out}");
    // Set up before setup asked, with no mark: a heavy one keeps what it has, a light one, which
    // has nothing, is asked.
    for (role, tty, want) in [
        ("heavy", true, None),
        ("heavy", false, None),
        ("light", true, Some(true)),
        ("light", false, Some(false)),
    ] {
        let sb = new("Darwin");
        let opts = SetupOptions {
            role: Some(role.into()),
            ..opts()
        };
        if !tty {
            sb.without_tty();
        }
        let cfg = sb.home.join(".pooltime/fleet/agent.toml");
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        let role_line = if role == "light" {
            "role = \"light\"\n"
        } else {
            ""
        };
        std::fs::write(
            &cfg,
            format!("token = \"t\"\nmachine = \"{NAME}\"\n{role_line}"),
        )
        .unwrap();
        let (_, out) = sb.run(&opts);
        assert_eq!(login(&sb), want, "{role} {tty}: {out}");
    }
    // Left off beforehand on a light one: recorded, so not asked later.
    let sb = new("Darwin");
    let light = SetupOptions {
        role: Some("light".into()),
        ..opts()
    };
    let (_, out) = sb.run_env(&light, &[("POOLTIME_SETUP_NO_SECRETS", "1")]);
    assert_eq!(login(&sb), Some(false), "{out}");
    let (_, out) = sb.run(&light);
    assert!(!out.contains("use the fleet's secrets?"), "{out}");
    // Linux has no pooltime secrets: nothing to ask.
    let sb = new("Linux");
    let (_, out) = sb.run(&opts());
    assert!(!out.contains("use the fleet's secrets?"), "{out}");
    assert_eq!(login(&sb), None);
}

/// Sync turned off on the machine after setup turned it on stays off when setup runs again.
#[test]
fn a_rerun_never_undoes_turning_sync_off_on_the_machine() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    sb.flag("share");
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share --server --join"), 1);
    // `agent share --off`, `agent share --secrets-profile ""`.
    let cfg = sb.home.join(".pooltime/fleet/agent.toml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(
        &cfg,
        text.replace("server = true", "server = false").replace(
            "secrets_profile = \"claude-personal\"",
            "secrets_profile = \"\"",
        ),
    )
    .unwrap();
    sb.clear_log();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share"), 0, "{}", sb.log());
    assert!(out.contains("config sync is off here"), "{out}");
    assert!(out.contains("secrets delivery is off here"), "{out}");

    // The machine leaves the fleet (agent.toml removed) and joins again: decided afresh.
    std::fs::remove_file(&cfg).unwrap();
    let marks = sb.home.join(".pooltime/fleet");
    assert!(marks.join("setup-share.done").exists());
    sb.clear_log();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert_eq!(
        sb.calls("pooltime agent share --server --join"),
        1,
        "{}",
        sb.log()
    );
    assert_eq!(
        sb.calls("pooltime agent share --secrets-profile claude-personal"),
        1,
        "{}",
        sb.log()
    );

    // An older pooltime that couldn't turn it on records nothing: the next run (updated) does.
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let (status, _) = sb.run(&opts());
    assert_eq!(status, 0);
    sb.flag("share");
    sb.clear_log();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share --server --join"), 1, "{out}");
}

#[test]
fn an_older_pooltime_without_sync_is_told_what_to_run() {
    let sb = Sandbox::new("Darwin");
    sb.with_brew();
    let (status, out) = sb.run(&opts());
    assert_eq!(status, 0, "{out}");
    assert_eq!(sb.calls("pooltime agent share --server"), 0);
    let left = &out[out.find("Left for you").expect(&out)..];
    assert!(
        left.contains("once it updates: ") && left.contains("agent share --server --join"),
        "{left}"
    );
}

/// The script reads `[share]` from agent.toml with sed and grep: what the agent writes must
/// look the way it expects.
#[test]
fn the_script_reads_the_share_settings_the_agent_writes() {
    let d = tempfile::tempdir().unwrap();
    let mut c = crate::fleet::agent::config::AgentConfig::new(
        "https://fleet.example.lan".into(),
        "t".into(),
        NAME.into(),
        d.path().join("cert.pem"),
    );
    c.share.server = true;
    c.share.secrets_profile = "claude-personal".into();
    c.save(d.path()).unwrap();
    let text =
        std::fs::read_to_string(crate::fleet::agent::config::AgentConfig::path(d.path())).unwrap();
    let share: Vec<&str> = text
        .lines()
        .skip_while(|l| *l != "[share]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .collect();
    assert!(share.contains(&"server = true"), "{text}");
    assert!(
        share.contains(&"secrets_profile = \"claude-personal\""),
        "{text}"
    );
    assert!(share.contains(&"dir = \"\""), "{text}");
}
