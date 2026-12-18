// Emit resident ranges ("path off len") of each file at WINDOW granularity using cachestat(2).
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
#include <stdint.h>
#include <sys/syscall.h>
#include <sys/stat.h>
struct R { uint64_t off, len; }; struct S { uint64_t c, d, w, e, re; };
int main(int c,char**v){ long long W=(c>1?atoll(v[1]):128)*1024; char b[4096];
  while(fgets(b,sizeof b,stdin)){ b[strcspn(b,"\n")]=0; int fd=open(b,O_RDONLY|O_NOATIME); if(fd<0) continue; struct stat st; fstat(fd,&st);
    long long rs=-1; for(long long o=0;o<st.st_size;o+=W){ struct R r={o,W}; struct S s; syscall(451,fd,&r,&s,0);
      if(s.c){ if(rs<0) rs=o; } else if(rs>=0){ printf("%s %lld %lld\n",b,rs,o-rs); rs=-1; } }
    if(rs>=0) printf("%s %lld %lld\n",b,rs,st.st_size-rs); close(fd); } return 0; }
