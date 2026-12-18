#!/bin/bash
cd "$(dirname "$0")"; REPS=${REPS:-5}
FG='/opt/pw-browsers/chromium-1243/real/chrome-linux64/chrome --headless=new --no-sandbox --disable-gpu --user-data-dir=$(mktemp -d /tmp/exp-prof.XXXX) --dump-dom about:blank'
cold() { sync; echo 3 > /proc/sys/vm/drop_caches; sleep 0.5; }
t() { local s e; s=$(date +%s%N); timeout 180 bash -c "$1" >/dev/null 2>&1; e=$(date +%s%N); echo $(( (e-s)/1000000 )); }
med() { tr ' ' '\n' | grep . | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}'; }
for mode in ${MODES:-"0" "200" "50" "0 10"}; do T=""
  for i in $(seq $REPS); do cold; [ "$mode" = none ] || (./fadvise_paced $mode < out/bg.list 2>>out/pacing.log &); sleep 0.3; T="$T $(t "$FG")"; pkill -x fadvise_paced; sleep 2; done
  echo "rate_MBps/psi='$mode': chromium_cold_start_ms=$(echo $T|med) [$T ]"
done
