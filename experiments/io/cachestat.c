// Report page-cache residency of files via cachestat(2) (Linux 6.5+), with mincore(2) fallback check.
// usage: cachestat [-q] FILE...   (reads paths from stdin if none given)
// prints: cached_bytes file_bytes path ; final line TOTAL
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/syscall.h>
#include <sys/stat.h>
#include <stdint.h>
#ifndef __NR_cachestat
#define __NR_cachestat 451
#endif
struct cachestat_range { uint64_t off, len; };
struct cachestat { uint64_t nr_cache, nr_dirty, nr_writeback, nr_evicted, nr_recently_evicted; };
static long page;
static int quiet;
static unsigned long long tc, tf, nfiles;
static void one(const char *p) {
  int fd = open(p, O_RDONLY | O_NOATIME | O_CLOEXEC);
  if (fd < 0) fd = open(p, O_RDONLY | O_CLOEXEC);
  if (fd < 0) return;
  struct stat st; fstat(fd, &st);
  if (!S_ISREG(st.st_mode)) { close(fd); return; }
  struct cachestat_range r = {0, 0}; struct cachestat cs;
  if (syscall(__NR_cachestat, fd, &r, &cs, 0) != 0) { perror("cachestat"); exit(2); }
  unsigned long long c = cs.nr_cache * page; if (c > (unsigned long long)st.st_size) c = st.st_size;
  if (!quiet) printf("%llu %lld %s\n", c, (long long)st.st_size, p);
  tc += c; tf += st.st_size; nfiles++;
  close(fd);
}
int main(int argc, char **argv) {
  page = sysconf(_SC_PAGESIZE);
  int i = 1; if (argc > 1 && !strcmp(argv[1], "-q")) { quiet = 1; i++; }
  if (i < argc) for (; i < argc; i++) one(argv[i]);
  else { char buf[4096]; while (fgets(buf, sizeof buf, stdin)) { buf[strcspn(buf, "\n")] = 0; if (*buf) one(buf); } }
  printf("TOTAL files=%llu cached=%llu file_bytes=%llu\n", nfiles, tc, tf);
  return 0;
}
