// Paced prefetch: WILLNEED in 128KiB chunks, (a) capped at RATE MiB/s, (b) optionally pausing while
// /proc/pressure/io "some avg10" exceeds PSI_LIMIT (percent). usage: fadvise_paced RATE_MBPS [PSI_LIMIT] < list
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
#include <time.h>
#include <sys/stat.h>
static double now(){ struct timespec t; clock_gettime(CLOCK_MONOTONIC,&t); return t.tv_sec+t.tv_nsec/1e9; }
static double io_some_avg10(){ FILE*f=fopen("/proc/pressure/io","r"); double v=0; if(f){ if(fscanf(f,"some avg10=%lf",&v)!=1) v=0; fclose(f);} return v; }
int main(int c,char**v){ double rate=atof(v[1])*1048576, psi=c>2?atof(v[2]):-1; const long long CH=128*1024;
  char b[4096]; double t0=now(), sent=0; long paused=0;
  while(fgets(b,sizeof b,stdin)){ b[strcspn(b,"\n")]=0; int fd=open(b,O_RDONLY|O_NOATIME|O_NOCTTY); if(fd<0) continue;
    struct stat st; fstat(fd,&st);
    for(long long o=0;o<st.st_size;o+=CH){
      if(psi>=0) while(io_some_avg10()>psi){ usleep(100000); paused++; }
      if(rate>0){ double due=t0+sent/rate; double d=due-now(); if(d>0) usleep(d*1e6); }
      posix_fadvise(fd,o,CH,POSIX_FADV_WILLNEED); sent+=CH; }
    close(fd); }
  fprintf(stderr,"sent=%.0fMiB in %.1fs paused=%ld\n",sent/1048576,now()-t0,paused); return 0; }
