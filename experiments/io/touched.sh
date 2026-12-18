#!/bin/bash
# For each app: cold start, then measure how many bytes of its mmapped vs read-only files became resident,
# and the total disk read (pgpgin delta) caused by the start.
cd "$(dirname "$0")"
pgin() { awk '/^pgpgin /{print $2}' /proc/vmstat; }
printf "%-12s %10s %12s %12s %12s %12s\n" app disk_read_MB mm_touched_MB mm_filesz_MB ro_touched_MB other_MB
while IFS='|' read -r name cmd; do [[ $name == \#* || -z $name ]] && continue
  sync; echo 3 > /proc/sys/vm/drop_caches; sleep 1
  a=$(pgin); timeout 180 bash -c "$cmd" >/dev/null 2>&1; b=$(pgin)
  disk=$(( (b-a) ))   # kB
  python3 - "$name" "$disk" <<'PY'
import json, subprocess, sys
name, disk_kb = sys.argv[1], int(sys.argv[2])
r = json.load(open(f"out/{name}.anatomy.json"))
def cs(files):
    out = subprocess.run(["./cachestat", "-q"], input="\n".join(files), capture_output=True, text=True).stdout
    t = out.strip().splitlines()[-1].split()
    return int(t[2].split("=")[1]), int(t[3].split("=")[1])
mm_c, mm_f = cs(r["mmapped_files_list"]); ro_c, ro_f = cs(r["readonly_files_list"])
MB = 1 << 20
other = max(0, disk_kb * 1024 - mm_c - ro_c)
print(f"{name:<12} {disk_kb*1024/MB:10.1f} {mm_c/MB:12.1f} {mm_f/MB:12.1f} {ro_c/MB:12.1f} {other/MB:12.1f}")
PY
done < apps.sh
