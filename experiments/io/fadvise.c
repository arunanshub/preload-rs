// Emulate preload's prefetcher: posix_fadvise(WILLNEED) over whole files read from stdin ("path" or "path off len").
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
int main(void){ char b[4096]; long n=0; while(fgets(b,sizeof b,stdin)){ b[strcspn(b,"\n")]=0; char p[4096]; long long off=0,len=0;
  if(sscanf(b,"%4095s %lld %lld",p,&off,&len)<1) continue;
  int fd=open(p,O_RDONLY|O_NOATIME|O_NOCTTY); if(fd<0) fd=open(p,O_RDONLY|O_NOCTTY); if(fd<0) continue;
  posix_fadvise(fd,off,len,POSIX_FADV_WILLNEED); close(fd); n++; }
  fprintf(stderr,"advised %ld\n",n); return 0; }
