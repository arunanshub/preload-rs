#!/bin/bash
cd "$(dirname "$0")"; REPS=${REPS:-7}; EXE=/opt/pw-browsers/chromium-1243/real/chrome-linux64/chrome
cold() { sync; echo 3 > /proc/sys/vm/drop_caches; sleep 0.5; }
fg() { local d; d=$(mktemp -d /tmp/exp-prof.XXXX); local s e; s=$(date +%s%N); timeout 180 $EXE --headless=new --no-sandbox --disable-gpu --user-data-dir=$d --dump-dom about:blank >/dev/null 2>&1; e=$(date +%s%N); rm -rf $d; echo $(( (e-s)/1000000 )); }
med() { tr ' ' '\n' | grep . | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}'; }
for mode in cold fan-record exec-trigger warm; do T=""
  case $mode in fan-record) ./fan record 100000 >/dev/null 2>&1 & P=$!;; exec-trigger) ./fan trigger $EXE out/chromium.files 2>>out/trigger.log & P=$!;; esac
  sleep 1
  for i in $(seq $REPS); do [ $mode = warm ] || cold; T="$T $(fg)"; sleep 1; done
  [ -n "$P" ] && kill $P 2>/dev/null; P=""; wait 2>/dev/null
  echo "$mode: chromium_start_ms=$(echo $T|med) [$T ]"; done
