#!/bin/bash
# usage: launch2.sh <rundir> <mode> [config_dir]
#  mode: gw   -> ANTHROPIC_BASE_URL=$GW_URL + ANTHROPIC_AUTH_TOKEN=$POOL_TOK
#        none -> no base URL, no token (whatever sign-in the config dir has)
#  extra env passthrough: $EXTRA_ENV (space separated K=V), $HTTPS_PROXY_URL
R=$1; MODE=$2; CFG=${3:-$HOME/.claude-personal}
KIT=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$R/proj" "$R/trig"
cat > "$R/mcp.json" <<J
{"mcpServers":{"evprobe":{"command":"python3","args":["-I","$KIT/evsrv.py"],"env":{"EVSRV_LOG":"$R/evsrv.log","EVSRV_TRIG":"$R/trig"}}}}
J
cd "$R/proj" || exit 1
ENVV=(HOME="$HOME" USER="$USER" PATH="$HOME/.local/bin:/opt/homebrew/bin:/usr/bin:/bin" TERM=xterm-256color LANG=en_US.UTF-8 CLAUDE_CONFIG_DIR="$CFG" CLAUDE_CODE_EXPERIMENTAL_MCP_EVENTS=1 CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=0)
[ "$MODE" = gw ] && ENVV+=(ANTHROPIC_BASE_URL="$GW_URL" ANTHROPIC_AUTH_TOKEN="$POOL_TOK")
[ -n "$HTTPS_PROXY_URL" ] && ENVV+=(HTTPS_PROXY="$HTTPS_PROXY_URL")
for kv in $EXTRA_ENV; do ENVV+=("$kv"); done
exec env -i "${ENVV[@]}" claude --mcp-config "$R/mcp.json" --strict-mcp-config --permission-mode default --debug-file "$R/debug.log" $EXTRA_ARGS
