#!/bin/bash
# Startup wall time: cold / warm / after preload-style prefetch (mmapped files) / after prefetch of mmapped+read-only files.
cd "$(dirname "$0")"; REPS=${REPS:-5}
pgin() { awk '/^pgpgin /{print $2}' /proc/vmstat; }
settle() { local a b; a=$(pgin); while sleep 0.5; b=$(pgin); [ "$a" != "$b" ]; do a=$b; done; }
cold() { sync; echo 3 > /proc/sys/vm/drop_caches; sleep 0.5; }
t() { local s e; s=$(date +%s%N); timeout 180 bash -c "$1" >/dev/null 2>&1; e=$(date +%s%N); echo $(( (e-s)/1000000 )); }
med() { tr ' ' '\n' | grep . | sort -n | awk '{a[NR]=$1} END{print a[int((NR+1)/2)]}'; }
lists() { python3 -c "import json,sys; r=json.load(open('out/$1.anatomy.json')); print('\n'.join(r['mmapped_files_list'] + (r['readonly_files_list'] if '$2'=='all' else [])))"; }
printf "%-12s %8s %8s %10s %10s %12s %12s\n" app cold_ms warm_ms pf_mm_ms pf_all_ms pf_mm_MB pf_mm_s
while IFS='|' read -r name cmd; do [[ $name == \#* || -z $name ]] && continue
  C=""; W=""; M=""; A=""; MB=""; PS=""
  for i in $(seq $REPS); do
    cold; C="$C $(t "$cmd")"; W="$W $(t "$cmd")"
    cold; a=$(pgin); s=$(date +%s%N); lists $name mm | ./fadvise_chunked ${CHUNK_KB:-2048} 2>/dev/null; settle; e=$(date +%s%N); b=$(pgin)
    MB="$MB $(( (b-a)/1024 ))"; PS="$PS $(( (e-s)/1000000 - 500 ))"; M="$M $(t "$cmd")"
    cold; lists $name all | ./fadvise_chunked ${CHUNK_KB:-2048} 2>/dev/null; settle; A="$A $(t "$cmd")"
  done
  printf "%-12s %8s %8s %10s %10s %12s %12s\n" $name $(echo $C|med) $(echo $W|med) $(echo $M|med) $(echo $A|med) $(echo $MB|med) $(echo $PS|med)
done < apps.sh
