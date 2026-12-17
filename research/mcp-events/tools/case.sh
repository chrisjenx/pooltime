#!/bin/bash
# usage: case.sh <name> "<EXTRA_ENV K=V ...>"  -> runs one interactive startup in a fresh scratch config dir,
# accepts folder trust, waits, prints the MCP client extensions and the banner line.
N=$1; X=$2; KIT=$(cd "$(dirname "$0")/.." && pwd); J=${CLAUDE_JOB_DIR:?}/tmp; R=$J/m/$N
rm -rf "$R"; mkdir -p "$R/cfg"
python3 -c "import json,sys;json.dump({'hasCompletedOnboarding':True,'theme':'dark','lastOnboardingVersion':'2.1.351','numStartups':5,'autoUpdates':False,'installMethod':'native'},open(sys.argv[1],'w'))" "$R/cfg/.claude.json"
CFGDIR=${CFG_OVERRIDE:-$R/cfg}
L0=$(wc -l < $J/cproxy.log 2>/dev/null || echo 0)
tmux -L evp kill-session -t "$N" 2>/dev/null
tmux -L evp new-session -d -s "$N" -x 200 -y 50 -e EXTRA_ENV="HTTPS_PROXY=${PROXY_URL:-http://127.0.0.1:3472} NO_PROXY=127.0.0.1,localhost $X" -e EXTRA_ARGS="$EXTRA_ARGS" "$KIT/launch2.sh $R none $CFGDIR"
for i in $(seq 1 20); do sleep 1; tmux -L evp capture-pane -p -t "$N" | grep -q "trust this folder" && { tmux -L evp send-keys -t "$N" Down Enter; break; }; done
sleep ${WAIT:-14}
echo "== $N"
python3 -I "$KIT/tools/caps.py" "$R/evsrv.log"
tmux -L evp capture-pane -p -t "$N" | grep -m1 -E "Billing|Claude (Max|Pro)|API|·" | sed 's/^ *//'
tail -n +$((L0+1)) $J/cproxy.log | grep -o '"connect": "[^"]*"' | sort | uniq -c | tr "\n" " "; echo
[ -z "$KEEP" ] && tmux -L evp kill-session -t "$N"
