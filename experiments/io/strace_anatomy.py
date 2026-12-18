#!/usr/bin/env python3
"""Classify an app's startup file I/O from an `strace -f -y` log.

A file counts as "mmapped" if any mmap() used its fd (what preload's /proc/<pid>/maps scan
can learn). A file counts as "read-only" if it was read() but never mmapped (invisible to preload).
"""
import re, sys, os, collections

FD = r'(-?\d+)<([^>]*)>'
mmap_re = re.compile(r'mmap\([^,]*, (\d+), [^,]*, [^,]*, ' + FD)
read_re = re.compile(r'\b(read|pread64|readv|preadv|preadv2)\(' + FD + r'.*\)\s+=\s+(\d+)')
open_re = re.compile(r'\b(openat|open)\(.*\)\s+=\s+' + FD)
stat_re = re.compile(r'\b(statx|newfstatat|stat|lstat|access|faccessat2?|readlink|readlinkat)\(')
dents_re = re.compile(r'\bgetdents64\(')

def regular(path):
    return path.startswith('/') and not path.startswith(('/proc', '/sys', '/dev')) and 'socket:' not in path and 'pipe:' not in path

def analyze(log):
    mmapped = collections.Counter(); read_bytes = collections.Counter(); opened = set()
    stats = dents = 0
    for line in open(log, errors='replace'):
        if (m := mmap_re.search(line)) and regular(m.group(3)):
            mmapped[m.group(3)] += int(m.group(1))
        if (m := read_re.search(line)) and regular(m.group(3)):
            read_bytes[m.group(3)] += int(m.group(4))
        if (m := open_re.search(line)) and regular(m.group(3)):
            opened.add(m.group(3))
        if stat_re.search(line): stats += 1
        if dents_re.search(line): dents += 1
    def size(p):
        try: return os.stat(p).st_size
        except OSError: return 0
    mm_files = set(mmapped)
    ro_files = {p for p in read_bytes if p not in mm_files}
    opened_only = opened - mm_files - ro_files
    return dict(
        mmapped_files=len(mm_files), mmapped_file_bytes=sum(size(p) for p in mm_files),
        readonly_files=len(ro_files), readonly_read_bytes=sum(read_bytes[p] for p in ro_files),
        readonly_file_bytes=sum(size(p) for p in ro_files),
        opened_untouched=len(opened_only), stat_calls=stats, getdents_calls=dents,
        top_readonly=sorted(((read_bytes[p], p) for p in ro_files), reverse=True)[:8],
        readonly_files_list=sorted(ro_files), mmapped_files_list=sorted(mm_files))

if __name__ == '__main__':
    import json
    r = analyze(sys.argv[1])
    out = {k: v for k, v in r.items() if not k.endswith('_list')}
    print(json.dumps(out, indent=1))
    if len(sys.argv) > 2:
        json.dump(r, open(sys.argv[2], 'w'), indent=1)
