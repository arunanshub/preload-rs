#!/bin/bash
# Foreground cold Chromium start while a background prefetch of other apps' files runs, under various I/O classes.
cd "$(dirname "$0")"; REPS=${REPS:-5}
FG="/opt/pw-browsers/chromium-1243/real/chrome-linux64/chrome --headless=new --no-sandbox --disable-gpu --user-data-dir=/tmp/exp-chromium-profile --dump-dom about:blank"
cold() { sync; echo 3 > /proc/sys/vm/drop_caches; sleep 0.5; }
t() { local s e; s=$(date +%s%N); timeout 180 bash -c "$1" >/dev/null 2>&1; e=$(date +%s%N); echo $(( (e-s)/1000000 )); }
med() { tr ' ' '\n' | grep . | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}'; }
for sched in none mq-deadline; do echo $sched > /sys/block/vda/queue/scheduler
  for mode in alone bg-besteffort bg-idle; do T=""
    for i in $(seq $REPS); do cold
      case $mode in
        bg-besteffort) (ionice -c2 -n7 ./fadvise_chunked 128 < out/bg.list 2>/dev/null &) ;;
        bg-idle)       (ionice -c3 ./fadvise_chunked 128 < out/bg.list 2>/dev/null &) ;;
      esac
      T="$T $(t "$FG")"; sleep 3; done
    echo "sched=$sched $mode: chromium_cold_start_ms=$(echo $T|med)  [$T ]"
  done
done
echo none > /sys/block/vda/queue/scheduler
