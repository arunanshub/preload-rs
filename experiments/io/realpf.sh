#!/bin/bash
# Real PosixFadvisePrefetcher vs chunked fadvise over the same learned map list; residency + startup time.
cd "$(dirname "$0")"; LIST=$1; CMD=$2; REPS=${REPS:-5}
pgin() { awk '/^pgpgin /{print $2}' /proc/vmstat; }
settle() { local a b; a=$(pgin); while sleep 0.5; b=$(pgin); [ "$a" != "$b" ]; do a=$b; done; }
cold() { sync; echo 3 > /proc/sys/vm/drop_caches; sleep 0.5; }
t() { local s e; s=$(date +%s%N); timeout 180 bash -c "$1" >/dev/null 2>&1; e=$(date +%s%N); echo $(( (e-s)/1000000 )); }
med() { tr ' ' '\n' | grep . | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}'; }
files() { awk '{print $1}' $LIST | sort -u; }
for mode in cold real chunked; do T=""; R=""
  for i in $(seq $REPS); do cold; a=$(pgin)
    case $mode in real) ./probe/target/release/probe prefetch $LIST >/dev/null;; chunked) ./fadvise_chunked 2048 < $LIST 2>/dev/null;; esac
    settle; R="$R $(( ($(pgin)-a)/1024 ))"; T="$T $(t "$CMD")"; done
  echo "$mode: prefetched_MB=$(echo $R|med) startup_ms=$(echo $T|med)"
done
