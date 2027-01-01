# The body of the machine setup script (`pooltime server add-machine`, `pooltime fleet onboard`).
# The fleet server puts the P_* settings above it (see src/fleet/setup/mod.rs). POSIX sh.
# Everything runs inside main, so the whole script has been read before anything runs: a
# command that reads stdin can't eat the rest of a `curl … | sh`.
#
# Settings from the environment (put them before `sh` in the one-liner: `… | POOLTIME_SETUP_YES=1 sh`):
#   POOLTIME_SETUP_YES=1         approve the service step's sudo without asking (a terminal is
#                                still needed: without one nothing runs as root)
#   POOLTIME_SETUP_NO_SERVICE=1  skip the service step (no sudo at all)
#   POOLTIME_SETUP_NO_BREW=1     never use Homebrew: pooltime goes into ~/.local/bin (a shared
#                                machine whose Homebrew belongs to someone else)
#   POOLTIME_SETUP_NO_SHARE=1    leave config sync off (Claude settings, memory, MCP servers)
#   POOLTIME_SETUP_NO_SECRETS=1  leave the fleet's secrets off, without asking
#   POOLTIME_SETUP_SECRETS=1     let this Mac use the fleet's secrets, without asking

LABEL=dev.pooltime.fleet-agent
UNIT=pooltime-fleet-agent.service
LEFT=''
# Set once this machine has joined: from then on the one-liner's code is used up.
JOINED=0
# Where sudo can ask for a password. Under `curl … | sh` stdin is the pipe, not the terminal.
TTY=${POOLTIME_SETUP_TTY:-/dev/tty}
# The pooltime command, as an absolute path once it is installed: printed commands work in a
# shell whose PATH lacks ~/.local/bin.
pt=pooltime

say() { printf '%s\n' "$*"; }
step() { printf '\n%s\n' "$*"; }
ok() { printf '  \342\234\223 %s\n' "$*"; }
doing() { printf '  \342\206\222 %s\n' "$*"; }
note() { printf '    %s\n' "$*"; }
# Something for the user to do by hand, listed at the end.
left() {
    LEFT="$LEFT
  ! $*"
}
# Stop here: say why, list what is left, exit 1. Running the script again carries on.
blocker() {
    printf '  ! %s\n' "$*"
    finish 1
}
finish() {
    if [ -n "$LEFT" ]; then
        step "Left for you"
        printf '%s\n' "$LEFT" | sed 1d
    fi
    if [ "$1" != 0 ] && [ "$JOINED" = 1 ]; then
        say ""
        say "stopped: this machine has joined the fleet as $P_NAME, so the code this script came with is used up and its one-liner won't fetch it again."
        say "Do what the ! above says, then either finish by hand here (the pooltime command it names, then $pt agent doctor),"
        say "or make a new code on the fleet server (pooltime server add-machine $P_NAME, with the same options) and run its one-liner: it skips the join and carries on."
    elif [ "$1" != 0 ]; then
        say ""
        say "stopped: do what the ! above says, then run this again; it carries on from there."
    fi
    exit "$1"
}
has() { command -v "$1" >/dev/null 2>&1; }
# Homebrew, unless POOLTIME_SETUP_NO_BREW=1.
brew_ok() { [ "${POOLTIME_SETUP_NO_BREW:-}" != 1 ] && has brew; }
# Whether there is a terminal to ask on. In a subshell: a failed redirection on `:` (a special
# builtin) ends dash itself.
has_tty() { (: <"$TTY") 2>/dev/null; }
# Run a command that may need sudo with the terminal as stdin, so sudo can ask for a password
# (pooltime only lets sudo ask when stdin is a terminal). Only called when has_tty.
on_tty() { "$@" <"$TTY"; }
# Before anything runs as root: say what, and ask on the terminal (y/N), unless
# POOLTIME_SETUP_YES=1 approved it already. Only called when has_tty.
approve() {
    note "$1"
    if [ "${POOLTIME_SETUP_YES:-}" = 1 ]; then
        note "approved by POOLTIME_SETUP_YES=1"
        return 0
    fi
    printf '    Go ahead? [y/N] '
    answer=''
    IFS= read -r answer <"$TTY" || true
    case "$answer" in
    y | Y | yes | Yes | YES) return 0 ;;
    esac
    printf '\n'
    return 1
}

# Whether this Mac gets the fleet's secrets: its Bitwarden login (pooltime secrets), and what the
# server delivers. The user decides, once: `login` is on, off, or `unasked` with no terminal (off
# for now, and the next run asks); '' when it was decided before, or on Linux. A machine that
# joined before setup asked isn't asked and keeps what it has, but a light one, which has nothing,
# is asked. Needs $cfg.
ask_secrets() {
    login=''
    ask_mark="$(dirname "$cfg")/setup-login.ask"
    [ "$os" = Darwin ] && ! secrets_off || return 0
    if [ -f "$cfg" ]; then
        # Also when it was turned on by hand after a run that couldn't ask.
        if grep -q '^fleet_login = true' "$cfg"; then
            rm -f "$ask_mark"
            return 0
        fi
        if [ ! -e "$ask_mark" ]; then
            if grep -q '^fleet_login' "$cfg" || [ -e "$(dirname "$cfg")/setup-secrets.done" ] ||
                ! grep -q '^role = "light"' "$cfg"; then
                return 0
            fi
        fi
    fi
    note "the fleet's secrets: with its Bitwarden login, sessions on this Mac can use the keys kept there (pooltime secrets)"
    if [ "${POOLTIME_SETUP_SECRETS:-}" = 1 ]; then
        note "approved by POOLTIME_SETUP_SECRETS=1"
        login=on
    elif has_tty; then
        printf "    Let this Mac use the fleet's secrets? [y/N] "
        answer=''
        IFS= read -r answer <"$TTY" || true
        case "$answer" in
        y | Y | yes | Yes | YES) login=on ;;
        *) login=off ;;
        esac
        printf '\n'
    else
        login=unasked
    fi
}

# Write `fleet_login = $1` under [secrets] in agent.toml. Not with `agent set`: an older pooltime
# has no --fleet-login. The new file, which holds the token too, is the user's alone and has the
# name pooltime gives its own (the guard rules keep sessions from it).
write_login() {
    new="$(dirname "$cfg")/.agent.toml.tmp-$$"
    (
        umask 077
        if grep -q '^fleet_login' "$cfg"; then
            sed "s/^fleet_login.*/fleet_login = $1/" "$cfg"
        elif grep -q '^\[secrets\]' "$cfg"; then
            awk -v v="$1" '{ print } /^\[secrets\]/ { print "fleet_login = " v }' "$cfg"
        else
            cat "$cfg" && printf '\n[secrets]\nfleet_login = %s\n' "$1"
        fi >"$new"
    ) && mv "$new" "$cfg" || {
        rm -f "$new"
        blocker "couldn't save the answer about the fleet's secrets in $cfg"
    }
}

# Save what ask_secrets heard, as soon as the machine has joined: a later step may stop the
# script, and on a machine that isn't light an unset key takes the login.
save_login() {
    case "$login" in
    on)
        write_login true
        rm -f "$ask_mark"
        ok "this Mac may use the fleet's secrets: its agent fetches the Bitwarden login once the fleet server has one"
        ;;
    off)
        write_login false
        rm -f "$ask_mark"
        left "this Mac doesn't use the fleet's secrets, as you answered: to change that, $pt agent set --fleet-login on, and brew install bitwarden-cli"
        ;;
    unasked)
        : >"$ask_mark"
        write_login false
        left "the fleet's secrets are off here, since there was no terminal to ask you on: run this again on one, or $pt agent set --fleet-login on, and brew install bitwarden-cli"
        ;;
    *) if [ "$JOINED" = 1 ] && [ "$os" = Darwin ] && secrets_off; then write_login false; fi ;;
    esac
}

# A checksum of agent.toml without its token: changes when its settings do.
settings_sum() {
    if [ -f "$1" ]; then grep -v '^token' "$1" | cksum; fi
}

# Tell the fleet server this script's code isn't needed (the machine has joined already), so
# it can't join another machine as this one. The URL holds the secret: it goes to curl in a
# config on stdin, never on a command line. Best effort: the code expires anyway.
cancel_code() {
    [ -n "$P_CANCEL_URL" ] || return 0
    if [ -n "$P_PIN" ]; then
        set -- -k --pinnedpubkey "$P_PIN"
    else
        set --
    fi
    if printf 'url = "%s"\n' "$P_CANCEL_URL" | curl -fs -X DELETE "$@" -K - >/dev/null 2>&1; then
        note "this script's new code isn't needed: dropped it on the fleet server"
    else
        note "couldn't drop this script's unused code on the fleet server; it expires within 10 minutes"
    fi
}

# The [share] table of agent.toml.
share_cfg() {
    sed -n '/^\[share\]/,/^\[/p' "$cfg" 2>/dev/null || true
}

# What this pooltime's `agent share` takes, asked only when something needs turning on.
share_help() {
    if [ -z "${sharehelp+x}" ]; then
        sharehelp=$("$pt" agent share --help 2>/dev/null || true)
    fi
}

# Config sync through the fleet server, as a joining machine, and the fleet server's secrets in
# the served profile (P_SHARE, P_SECRETS: what the admin chose; light machines get neither).
# A machine already sharing (or sharing through a folder) is left as it is.
#
# Each is decided once per machine: once setup has turned it on, found it set, or been told to
# leave it off (P_OFF, or POOLTIME_SETUP_NO_SHARE / _NO_SECRETS), a marker beside agent.toml
# records that, and later runs only report. So turning sync off on the machine (`agent share
# --off`, `--secrets-profile ""`) or opting out once is never undone by running setup again.
# Not recorded when it couldn't be turned on (an older pooltime, a failure): a later run tries.
# Secrets left off for this machine (POOLTIME_SETUP_NO_SECRETS=1, --no-secrets, or a no to
# ask_secrets).
secrets_off() {
    [ "${login:-}" = off ] || [ "${POOLTIME_SETUP_NO_SECRETS:-}" = 1 ] || case " $P_OFF " in *" secrets "*) true ;; *) false ;; esac
}

config_sync() {
    marks=$(dirname "$cfg")
    if [ "$P_SHARE" != 1 ] && [ -z "$P_OFF" ]; then
        :
    elif [ -e "$marks/setup-share.done" ]; then
        if share_cfg | grep -q '^server = true'; then
            ok "config sync through the fleet server is on"
        elif share_cfg | grep -q '^dir = "..*"'; then
            ok "Claude files are shared through a folder (left as it is)"
        else
            note "config sync is off here, as it was left after an earlier setup (setup doesn't turn it on again): $pt agent share --server --join turns it on"
        fi
    elif [ "${POOLTIME_SETUP_NO_SHARE:-}" = 1 ] || case " $P_OFF " in *" share "*) true ;; *) false ;; esac; then
        note "config sync left off (as asked); setup won't turn it on on a later run"
        left "config sync is off: to get the fleet's Claude settings, memory and MCP servers, $pt agent share --server --join"
        : >"$marks/setup-share.done" 2>/dev/null || true
    elif [ "$P_SHARE" != 1 ]; then
        :
    elif share_cfg | grep -q '^server = true'; then
        ok "config sync through the fleet server is on"
        : >"$marks/setup-share.done" 2>/dev/null || true
    elif share_cfg | grep -q '^dir = "..*"'; then
        ok "Claude files are shared through a folder (left as it is)"
        : >"$marks/setup-share.done" 2>/dev/null || true
    else
        share_help
        case "$sharehelp" in
        *--server*)
            if "$pt" agent share --server --join </dev/null >/dev/null; then
                ok "config sync through the fleet server on: this machine takes the fleet's Claude settings, memory and MCP servers (its own are backed up)"
                : >"$marks/setup-share.done" 2>/dev/null || true
            else
                left "turning config sync on failed (above): $pt agent share --server --join"
            fi
            ;;
        *) left "config sync isn't on: this pooltime's agent share has no --server yet; once it updates: $pt agent share --server --join" ;;
        esac
    fi
    if [ "$login" = unasked ] || { [ -z "$P_SECRETS" ] && [ -z "$P_OFF" ] && ! secrets_off; }; then
        :
    elif [ -e "$marks/setup-secrets.done" ]; then
        if share_cfg | grep -q '^secrets_profile = "..*"'; then
            ok "secrets from the fleet server go into $(share_cfg | sed -n 's/^secrets_profile = "\(.*\)"$/\1/p' | head -n 1)"
        else
            note "secrets delivery is off here, as it was left after an earlier setup (setup doesn't turn it on again)"
        fi
    elif secrets_off; then
        note "secrets delivery left off (as asked); setup won't turn it on on a later run"
        [ -z "$P_SECRETS$P_OFF" ] || left "secrets delivery is off: to get the fleet server's secrets, $pt agent share --secrets-profile ${P_SECRETS:-<profile id>}"
        # Nor the fleet server's Bitwarden login (pooltime secrets): the machine keeps its own.
        if [ -f "$cfg" ] && ! grep -q '^\[secrets\]' "$cfg"; then
            printf '\n[secrets]\nfleet_login = false\n' >>"$cfg" &&
                note "this machine keeps its own Bitwarden login: fleet_login = false under [secrets] in $cfg"
        fi
        : >"$marks/setup-secrets.done" 2>/dev/null || true
        rm -f "$ask_mark"
    elif [ -z "$P_SECRETS" ]; then
        :
    elif share_cfg | grep -q "^secrets_profile = \"$P_SECRETS\""; then
        ok "secrets from the fleet server go into $P_SECRETS"
        : >"$marks/setup-secrets.done" 2>/dev/null || true
    elif share_cfg | grep -q '^secrets_profile = "..*"'; then
        ok "secrets from the fleet server go into another profile (left as it is)"
        : >"$marks/setup-secrets.done" 2>/dev/null || true
    else
        share_help
        case "$sharehelp" in
        *--secrets-profile*)
            if "$pt" agent share --secrets-profile "$P_SECRETS" </dev/null >/dev/null; then
                ok "secrets from the fleet server go into $P_SECRETS"
                : >"$marks/setup-secrets.done" 2>/dev/null || true
            else
                left "turning secrets delivery on failed (above): $pt agent share --secrets-profile $P_SECRETS"
            fi
            ;;
        *) left "secrets delivery isn't on: this pooltime's agent share has no --secrets-profile yet; once it updates: $pt agent share --secrets-profile $P_SECRETS" ;;
        esac
    fi
}

# Put ~/.local/bin on PATH for new login shells, once: ~/.zprofile for zsh (macOS's shell),
# else ~/.profile.
local_bin_on_path() {
    case "${SHELL:-}" in
    */zsh) rc="$HOME/.zprofile" ;;
    */*) rc="$HOME/.profile" ;;
    *) if [ "$os" = Darwin ]; then rc="$HOME/.zprofile"; else rc="$HOME/.profile"; fi ;;
    esac
    if grep -qs '\.local/bin' "$rc"; then
        ok "~/.local/bin is on PATH in new shells (${rc#"$HOME"/})"
    else
        doing "put ~/.local/bin on PATH in new shells (${rc#"$HOME"/})"
        # shellcheck disable=SC2016
        printf '\n# Added by pooltime fleet setup: pooltime and claude live here.\nexport PATH="$HOME/.local/bin:$PATH"\n' >>"$rc"
    fi
}

# pooltime from its latest release into ~/.local/bin, checked against the release's checksum
# (the project's install.sh, verbatim).
install_pooltime() {
    sh <<'POOLTIME_INSTALL_SH'
@INSTALL_SH@
POOLTIME_INSTALL_SH
}

gui_notes() {
    note "--gui: the agent runs in $user's login session, so iOS simulators and Android emulators get the GUI they need; it stops when $user logs out."
    note "To come back by itself after a restart it needs automatic login (System Settings > Users & Groups > Automatically log in as $user), which macOS offers only with FileVault off (System Settings > Privacy & Security > FileVault)."
    note "The trade-off: FileVault off and automatic login means whoever holds this Mac gets an unencrypted disk and a logged-in session; FileVault on means logging in at the console after every restart (sudo fdesetup authrestart for planned ones)."
    note "After logging in, lock the screen rather than log out (System Settings > Lock Screen)."
}

main() {
    PATH="$P_PATH_PREFIX:$PATH"
    export PATH
    # `pooltime fleet onboard` copies this script to a private temp file: gone once read.
    case "$0" in */pooltime-setup.*) rm -f "$0" ;; esac
    os=$(uname -s)
    arch=$(uname -m)
    user=$(id -un)
    case "$P_PROFILE" in
    "~/"*) profile_dir="$HOME/${P_PROFILE#??}" ;;
    *) profile_dir=$P_PROFILE ;;
    esac
    cfg="${POOLTIME_HOME:-$HOME/.pooltime}/fleet/agent.toml"
    say "pooltime fleet setup: this machine joins the fleet as $P_NAME (safe to run again)"

    step "[1/6] Prerequisites"
    case "$os" in
    Darwin)
        if ! xcode-select -p >/dev/null 2>&1; then
            blocker "the Command Line Tools (git) are missing: in Terminal on this Mac run xcode-select --install, click Install, wait for it to finish, then run this again"
        fi
        ;;
    Linux) ;;
    *) blocker "this is $os: only macOS and Linux can be fleet agents" ;;
    esac
    for t in git curl tar; do
        has "$t" || blocker "$t is missing: install it (e.g. sudo apt-get install -y $t), then run this again"
    done
    ok "$os $arch, user $user"

    step "[2/6] pooltime and Claude Code"
    if has pooltime; then
        ok "pooltime present"
    elif [ "$os" = Darwin ] && [ "$arch" = x86_64 ] &&
        [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" != 1 ]; then
        blocker "this is an Intel Mac: pooltime releases are built for Apple silicon only. Build it from source (cargo install --locked --git https://github.com/chrisjenx/pooltime pooltime), then run this again"
    elif brew_ok; then
        doing "brew install $P_FORMULA"
        brew install "$P_FORMULA" </dev/null
    else
        doing "install pooltime from its latest release (checksum verified) into ~/.local/bin"
        install_pooltime
    fi
    has pooltime || blocker "pooltime was installed but isn't on PATH ($PATH)"
    if ! pooltime agent join --help 2>/dev/null | grep -q -- --code-file; then
        doing "update pooltime (this release can't read a join code from stdin)"
        if brew_ok && brew list --versions pooltime >/dev/null 2>&1; then
            brew upgrade "$P_FORMULA" </dev/null || true
        else
            install_pooltime || true
        fi
        if ! pooltime agent join --help 2>/dev/null | grep -q -- --code-file; then
            blocker "$(pooltime --version 2>/dev/null) is too old for this setup and no newer release was found"
        fi
    fi
    pt=$(command -v pooltime)
    ok "$(pooltime --version) ($pt)"
    if has claude; then
        ok "Claude Code present"
    else
        doing "install Claude Code (official installer, into ~/.local/bin)"
        curl -fsSL https://claude.ai/install.sh | bash
        has claude || blocker "Claude Code was installed but claude isn't on PATH"
        ok "Claude Code installed"
    fi
    # The service gets this exact path: a launchd job's PATH has no ~/.local/bin.
    claude_bin=$(command -v claude)
    if [ "${pt%/*}" = "$HOME/.local/bin" ] || [ "${claude_bin%/*}" = "$HOME/.local/bin" ]; then
        local_bin_on_path
    fi
    ask_secrets
    # The Bitwarden CLI for pooltime secrets, on a Mac that takes the fleet server's Bitwarden
    # login: its agent saves the login, bw reads the keys with it.
    want_bw=''
    if ! has bw; then
        case "$login" in
        on) want_bw=1 ;;
        # Decided before.
        '')
            if grep -qs '^fleet_login = true' "$cfg"; then
                want_bw=1
            elif [ "$os" = Darwin ] && [ "$P_ROLE" != light ] && ! secrets_off &&
                ! grep -qs '^fleet_login = false' "$cfg"; then
                want_bw=1
            fi
            ;;
        esac
    fi
    if brew_ok; then
        missing=''
        for t in gh jq; do has "$t" || missing="$missing $t"; done
        if [ -n "$want_bw" ]; then missing="$missing bitwarden-cli"; fi
        if [ -n "$missing" ]; then
            doing "brew install$missing"
            # shellcheck disable=SC2086
            brew install $missing </dev/null
        fi
    else
        for t in gh jq; do
            has "$t" || left "$t isn't installed (optional: gh lets sessions open PRs and views show them)"
        done
        if [ -n "$want_bw" ]; then
            left "the Bitwarden CLI (bw) isn't installed: pooltime secrets needs it (brew install bitwarden-cli)"
        fi
    fi

    step "[3/6] Join the fleet"
    joined=''
    if [ -f "$cfg" ]; then
        joined=$(sed -n 's/^machine = "\(.*\)"$/\1/p' "$cfg" | head -n 1)
    else
        # A machine joining afresh (agent.toml removed, or never there): what an earlier setup
        # decided about config sync and secrets was for the machine as it was then.
        rm -f "$(dirname "$cfg")/setup-share.done" "$(dirname "$cfg")/setup-secrets.done" "$ask_mark"
    fi
    if [ "$joined" = "$P_NAME" ]; then
        ok "joined as $P_NAME"
        cancel_code
    elif [ -n "$joined" ]; then
        cancel_code
        blocker "this machine is already joined as $joined: set it up under that name, or revoke it on the fleet server (pooltime server revoke $joined --role machine) and remove $cfg first"
    else
        mkdir -p "$profile_dir"
        doing "join as $P_NAME (with a single-use code, read from stdin)"
        # printf is a builtin: the code is never on a command line. CLAUDE_CONFIG_DIR: a key the
        # server hands out lands in the profile the agent serves.
        if out=$(printf '%s\n' "$P_CODE" | CLAUDE_CONFIG_DIR="$profile_dir" "$pt" agent join --code-file - 2>&1); then
            ok "joined as $P_NAME"
            JOINED=1
        else
            printf '%s\n' "$out" | grep -v -F -e "$P_CODE" | sed 's/^/    /' || true
            blocker "joining failed: a code works once, within 10 minutes of being made; make a new one on the fleet server and run its new one-liner"
        fi
    fi
    P_CODE=''
    P_CANCEL_URL=''
    save_login

    step "[4/6] Configure"
    mkdir -p "$profile_dir" "$HOME/git"
    gh_ok=0
    if has gh && gh auth status >/dev/null 2>&1; then gh_ok=1; fi
    before=$(settings_sum "$cfg")
    ssh_target=$P_SSH
    if [ -z "$ssh_target" ]; then ssh_target="$user@$(hostname)"; fi
    set -- --profile "$P_PROFILE" --claude "$claude_bin" --ssh "$ssh_target"
    repo_names=''
    old_ifs=$IFS
    IFS='
'
    set -f
    for line in $P_REPOS; do
        name=${line%% *}
        url=${line#* }
        dir="$HOME/git/$name"
        if [ -d "$dir/.git" ]; then
            ok "~/git/$name is cloned"
        elif [ "$gh_ok" = 1 ]; then
            doing "clone $name into ~/git/$name (gh)"
            gh repo clone "$url" "$dir" </dev/null || blocker "cloning $name failed (above); fix it"
            ok "~/git/$name cloned"
        else
            doing "clone $name into ~/git/$name (git over HTTPS)"
            git clone "$url" "$dir" </dev/null || blocker "cloning $name failed: a private repo needs GitHub credentials here (gh auth login --insecure-storage, then gh auth setup-git)"
            ok "~/git/$name cloned"
        fi
        set -- "$@" --repo "$name=$dir"
        repo_names="$repo_names $name"
    done
    set +f
    IFS=$old_ifs
    sethelp=$("$pt" agent set --help 2>/dev/null || true)
    if [ -n "$P_ROLE" ]; then
        case "$sethelp" in
        *--role*) set -- "$@" --role "$P_ROLE" ;;
        *) left "role $P_ROLE isn't set: this pooltime's agent set has no --role yet; once it updates: $pt agent set --role $P_ROLE" ;;
        esac
    fi
    if [ -n "$P_CAPACITY" ]; then
        case "$sethelp" in
        *--capacity*) set -- "$@" --capacity "$P_CAPACITY" ;;
        *) left "capacity $P_CAPACITY isn't set: this pooltime's agent set has no --capacity yet; once it updates: $pt agent set --capacity $P_CAPACITY" ;;
        esac
    fi
    "$pt" agent set "$@" </dev/null >/dev/null || blocker "saving the agent settings failed (above): $pt agent set $*"
    # A pooltime from before the setting drops it when it saves.
    if ! grep -q '^fleet_login' "$cfg"; then
        case "$login" in
        on) write_login true ;;
        off | unasked) write_login false ;;
        esac
    fi
    ok "settings saved: profile $P_PROFILE, ssh $ssh_target, repos:${repo_names:- none}"
    if [ -n "$P_SSH" ]; then
        note "ssh target $ssh_target, used only when sessions here can't open through the fleet server; to change it: $pt agent set --ssh USER@HOST"
    else
        note "ssh target $ssh_target (this machine's user@hostname), used only when sessions here can't open through the fleet server; to change it: $pt agent set --ssh USER@HOST"
    fi
    if [ -n "$repo_names" ]; then
        if "$pt" agent trust --help >/dev/null 2>&1; then
            if "$pt" agent trust --all </dev/null; then
                ok "repos trusted in Claude Code"
            else
                left "trusting the repos in Claude Code failed (above): $pt agent trust --all"
            fi
        else
            for name in $repo_names; do
                left "trust ~/git/$name once in Claude Code (sessions refuse an untrusted folder): cd ~/git/$name && CLAUDE_CONFIG_DIR=$profile_dir $claude_bin, accept, quit"
            done
        fi
    fi
    changed=0
    if [ "$before" != "$(settings_sum "$cfg")" ]; then changed=1; fi
    # After `changed`: a running agent picks share settings up without a restart.
    config_sync
    if grep -q ANTHROPIC_BASE_URL "$profile_dir/settings.json" 2>/dev/null; then
        ok "Claude Code here uses the pool ($P_PROFILE)"
    else
        left "inference not configured: point Claude Code at the pool with $pt agent setup --base-url URL --auth-token-file FILE --claude-config-dir $profile_dir (the fleet server hands out no key: no [fleet] inference_url)"
    fi

    step "[5/6] Agent service"
    if [ "$P_GUI" = 1 ]; then svc_flag=''; else svc_flag=' --headless'; fi
    # Nothing runs as root without a terminal to ask on: this says how to finish instead.
    no_tty="there is no terminal here to ask for $user's password, so nothing was run as root: run this again on a terminal (ssh -t, or at the console), or finish by hand: $pt agent service install$svc_flag, then $pt agent doctor"
    if [ "${POOLTIME_SETUP_NO_SERVICE:-}" = 1 ]; then
        note "skipped (POOLTIME_SETUP_NO_SERVICE=1)"
        left "the agent service isn't installed (POOLTIME_SETUP_NO_SERVICE=1): to run the agent from boot, $pt agent service install$svc_flag (it uses sudo on a terminal); or run $pt agent run in a terminal"
    elif [ "$os" = Darwin ]; then
        daemon="$P_DAEMON_DIR/$LABEL.plist"
        login_agent="$HOME/Library/LaunchAgents/$LABEL.plist"
        if [ "$P_GUI" = 1 ]; then
            if ! launchctl print "gui/$(id -u)" >/dev/null 2>&1; then
                gui_notes
                blocker "nobody is logged in at this Mac's console as $user, so a login-session agent (--gui) can't start: log in there (or turn on automatic login, above)"
            fi
            if [ -f "$login_agent" ] && [ ! -f "$daemon" ] && [ "$changed" = 0 ]; then
                ok "installed as a login-session agent"
            else
                if [ -f "$daemon" ]; then
                    has_tty || blocker "a headless daemon from an earlier setup ($daemon) has to go first, which needs sudo, and $no_tty"
                    approve "next: sudo removes the headless daemon $daemon (sudo asks for $user's password), then the agent is installed as a login-session agent" ||
                        blocker "not approved, so nothing was run as root: to finish by hand, $pt agent service uninstall, then $pt agent service install"
                    doing "remove the headless daemon first"
                    on_tty "$pt" agent service uninstall || blocker "removing the headless daemon failed (above): $pt agent service uninstall, then $pt agent service install"
                fi
                doing "install the agent as a login-session agent"
                "$pt" agent service install </dev/null || blocker "installing the service failed (above): $pt agent service install"
                ok "installed as a login-session agent"
            fi
            gui_notes
        elif [ -f "$daemon" ] && [ "$changed" = 0 ]; then
            ok "installed as a headless launchd daemon (starts at boot, nobody logged in)"
        else
            has_tty || blocker "the agent service is a launchd daemon in $P_DAEMON_DIR, which needs sudo, and $no_tty"
            approve "next: sudo installs $daemon, a launchd daemon that runs $pt agent launch as $user from boot, with nobody logged in (sudo asks for $user's password)" ||
                blocker "not approved, so nothing was run as root: to finish by hand, $pt agent service install --headless, then $pt agent doctor (or run this again with POOLTIME_SETUP_NO_SERVICE=1 to skip the service)"
            doing "install the agent as a headless launchd daemon"
            on_tty "$pt" agent service install --headless || blocker "installing the service failed (above): $pt agent service install --headless"
            ok "installed as a headless launchd daemon (starts at boot, nobody logged in)"
        fi
    else
        unit="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/$UNIT"
        lingers=0
        if has loginctl && loginctl show-user "$user" -p Linger 2>/dev/null | grep -q yes; then lingers=1; fi
        if [ -f "$unit" ] && { [ "$P_GUI" = 1 ] || [ "$lingers" = 1 ]; } && [ "$changed" = 0 ]; then
            ok "installed as a systemd user unit"
        elif [ "$P_GUI" = 1 ] || [ "$lingers" = 1 ]; then
            # No root needed: a plain user unit, or lingering is on already.
            doing "install the agent as a systemd user unit"
            # shellcheck disable=SC2086
            "$pt" agent service install $svc_flag </dev/null || blocker "installing the service failed (above): $pt agent service install$svc_flag"
            ok "installed as a systemd user unit"
        elif has_tty; then
            approve "next: install a systemd user unit and turn on lingering for $user (loginctl enable-linger), so it starts at boot; if polkit doesn't allow that, sudo asks for $user's password" ||
                blocker "not approved, so nothing was run as root: to finish by hand, $pt agent service install --headless, then $pt agent doctor (or run this again with POOLTIME_SETUP_NO_SERVICE=1 to skip the service)"
            doing "install the agent as a systemd user unit that starts at boot"
            on_tty "$pt" agent service install --headless || blocker "installing the service failed (above): $pt agent service install --headless"
            ok "installed as a systemd user unit"
        elif "$pt" agent service install --help 2>/dev/null | grep -q -- --yes; then
            # This pooltime never runs sudo without a terminal: lingering may still need none.
            doing "install the agent as a systemd user unit that starts at boot (without sudo: no terminal)"
            "$pt" agent service install --headless </dev/null || blocker "installing the service failed (above): turning on lingering needs sudo, and $no_tty"
            ok "installed as a systemd user unit"
        else
            blocker "the agent service needs lingering (loginctl enable-linger), which may need sudo, and $no_tty"
        fi
    fi

    step "[6/6] Check"
    # Shells to the other fleet machines through the fleet server (an older pooltime has none).
    # This runs on the machine being set up only: its ~/.ssh/config and its served profiles.
    if "$pt" ssh setup --help >/dev/null 2>&1; then
        note "on this machine only ($P_NAME): an Include line in ~/.ssh/config, and the SSH classifier rules in the profiles it serves"
        if "$pt" ssh setup </dev/null; then
            ok "ssh from $P_NAME to the other fleet machines through the fleet server: ssh NAME.pooltime, or $pt ssh NAME"
        else
            left "setting up ssh from $P_NAME to the other fleet machines failed (above): $pt ssh setup"
        fi
    fi
    if "$pt" agent doctor --help >/dev/null 2>&1; then
        "$pt" agent doctor </dev/null || left "$pt agent doctor found problems (above)"
    else
        ok "agent configured; it shows online in views within seconds"
    fi

    if [ "$os" = Darwin ]; then
        if [ -z "${SSH_CONNECTION:-}" ]; then
            left "optional: Remote Login, for a plain ssh or pooltime fleet onboard from another machine (views and pooltime ssh don't need it): System Settings > General > Sharing > Remote Login (on for $user)"
        fi
        left "System Settings > Energy: prevent automatic sleep, and have this Mac start by itself when the power is back: set \"Start up when power is connected\" to Always or, on a Mac without that setting, turn on \"Start up automatically after a power failure\""
        if [ "$P_GUI" = 1 ]; then
            left "automatic login vs FileVault: pick one (see the service step above)"
        else
            left "FileVault: with it on, a restart waits at the unlock screen until someone unlocks it at the console; plan restarts with sudo fdesetup authrestart"
        fi
        left "Xcode, for iOS and macOS builds: the App Store, or brew install xcodesorg/made/xcodes && xcodes install --latest; then sudo xcodebuild -license accept and sudo xcodebuild -runFirstLaunch"
        left "simulator runtimes: xcodebuild -downloadPlatform iOS (and any other platform you build for)"
        left "Android: Android Studio (brew install --cask android-studio), then the SDK and emulator images from its SDK Manager"
    fi
    if [ "$gh_ok" != 1 ]; then
        left "sign gh in without the Keychain (a headless agent can't open it), so sessions can push and views show PRs: gh auth login --insecure-storage, then gh auth setup-git"
    fi
    step "Done: $P_NAME is set up."
    finish 0
}

main "$@"
