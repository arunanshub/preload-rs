#!/usr/bin/env python3
"""Learn which file pages a *running* process has touched, from /proc/<pid>/maps + /proc/<pid>/pagemap.
Bit 63 = present in RAM, bit 61 = file-page/shared-anon. Prints per-file touched bytes vs mapped bytes."""
import sys, struct, collections
pid = sys.argv[1]; PAGE = 4096
touched = collections.Counter(); mapped = collections.Counter()
pm = open(f"/proc/{pid}/pagemap", "rb")
for line in open(f"/proc/{pid}/maps"):
    f = line.split(maxsplit=5)
    if len(f) < 6 or not f[5].strip().startswith("/"): continue
    path = f[5].strip(); lo, hi = (int(x, 16) for x in f[0].split("-"))
    n = (hi - lo) // PAGE; mapped[path] += hi - lo
    pm.seek(lo // PAGE * 8); data = pm.read(n * 8)
    for (e,) in struct.iter_unpack("<Q", data):
        if e >> 63 & 1 and e >> 61 & 1: touched[path] += PAGE
T, M = sum(touched.values()), sum(mapped.values())
print(f"pid {pid}: touched {T/2**20:.1f} MiB of {M/2**20:.1f} MiB mapped across {len(mapped)} files")
for p, b in touched.most_common(4): print(f"  {b/2**20:7.1f} / {mapped[p]/2**20:7.1f} MiB  {p}")
