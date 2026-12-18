// Measure latency from t0 (written to a file by the launcher) to a PSI io trigger firing.
// usage: psitrig "some 20000 500000"  -> prints ms since process start when trigger fires (up to 5 events)
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <fcntl.h>
#include <poll.h>
#include <unistd.h>
#include <time.h>
static double ms(){ struct timespec t; clock_gettime(CLOCK_MONOTONIC,&t); return t.tv_sec*1e3+t.tv_nsec/1e6; }
int main(int c,char**v){ int fd=open("/proc/pressure/io",O_RDWR|O_NONBLOCK); if(fd<0){perror("open");return 1;}
  if(write(fd,v[1],strlen(v[1])+1)<0){perror("write trigger");return 1;}
  struct pollfd p={fd,POLLPRI,0}; printf("armed %.1f\n",ms()); fflush(stdout);
  for(int i=0;i<3;i++){ int r=poll(&p,1,10000); if(r<=0) break; if(p.revents&POLLERR) break; printf("fired %.1f\n",ms()); fflush(stdout); }
  return 0; }
