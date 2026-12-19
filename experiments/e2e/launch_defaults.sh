#!/bin/bash
# User-facing check: train briefly, then repeatedly drop caches, let the daemon run 2 cycles, and time a chromium launch.
cd "$(dirname "$0")"; BIN=$1; REPS=${REPS:-7}
CH=/opt/pw-browsers/chromium-1243/real/chrome-linux64/chrome
fg() { local d; d=$(mktemp -d /tmp/exp-prof.XXXX); local s e; s=$(date +%s%N); timeout 60 $CH --headless=new --no-sandbox --disable-gpu --user-data-dir=$d --dump-dom about:blank >/dev/null 2>&1; e=$(date +%s%N); rm -rf $d; echo $(( (e-s)/1000000 )); }
med() { tr ' ' '\n' | grep . | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}'; }
if [ "$BIN" != none ]; then $BIN -c defaults.toml --no-persist > launch.log 2>&1 & D=$!; sleep 3
  for r in 1 2 3 4; do /opt/node22/bin/node -e "setTimeout(()=>{},8000)" & sleep 2; timeout 5 $CH --headless=new --no-sandbox --disable-gpu --user-data-dir=$(mktemp -d /tmp/exp-prof.XXXX) --remote-debugging-port=0 about:blank >/dev/null 2>&1; sleep 4; done; pkill -9 -x chrome; pkill -9 -x chrome_crashpad; sleep 1; fi
T=""; for i in $(seq $REPS); do sync; echo 3 > /proc/sys/vm/drop_caches; sleep 5; T="$T $(fg)"; done
[ -n "$D" ] && kill $D; wait 2>/dev/null; rm -rf /tmp/exp-prof.*
echo "daemon=$(basename $(dirname $(dirname $(dirname $BIN))) 2>/dev/null || echo none) chromium_start_after_drop+5s_ms=$(echo $T|med) [$T ]"
