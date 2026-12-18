#!/bin/bash
# Same as interference.sh (background starts together with foreground, scheduler none), fresh profile each run.
cd "$(dirname "$0")"; REPS=${REPS:-7}
cold() { sync; echo 3 > /proc/sys/vm/drop_caches; sleep 0.5; }
fg() { local d; d=$(mktemp -d /tmp/exp-prof.XXXX); local s e; s=$(date +%s%N); timeout 180 /opt/pw-browsers/chromium-1243/real/chrome-linux64/chrome --headless=new --no-sandbox --disable-gpu --user-data-dir=$d --dump-dom about:blank >/dev/null 2>&1; e=$(date +%s%N); rm -rf $d; echo $(( (e-s)/1000000 )); }
med() { tr ' ' '\n' | grep . | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}'; }
for mode in alone burst paced20 paced5 psi5; do T=""
  for i in $(seq $REPS); do cold
    case $mode in burst) (./fadvise_chunked 128 < out/bg.list 2>/dev/null &);; paced20) (./fadvise_paced 20 < out/bg.list 2>/dev/null &);;
      paced5) (./fadvise_paced 5 < out/bg.list 2>/dev/null &);; psi5) (./fadvise_paced 0 5 < out/bg.list 2>/dev/null &);; esac
    T="$T $(fg)"; pkill -x fadvise_paced; sleep 2; done
  echo "$mode: chromium_cold_start_ms=$(echo $T|med) [$T ]"; done
