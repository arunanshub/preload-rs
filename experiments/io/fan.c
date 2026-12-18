// fanotify experiments.
//   fan record SECONDS            : log "ms pid event path" for FAN_OPEN|FAN_OPEN_EXEC on the root filesystem
//   fan trigger EXE LIST          : when EXE is exec'd (FAN_OPEN_EXEC), immediately WILLNEED every file in LIST (128KiB chunks)
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
#include <time.h>
#include <limits.h>
#include <sys/fanotify.h>
#include <sys/stat.h>
static double ms(){ struct timespec t; clock_gettime(CLOCK_MONOTONIC,&t); return t.tv_sec*1e3+t.tv_nsec/1e6; }
static void prefetch_list(const char *list){ FILE*f=fopen(list,"r"); char b[4096]; long calls=0;
  while(f&&fgets(b,sizeof b,f)){ b[strcspn(b,"\n")]=0; int fd=open(b,O_RDONLY|O_NOATIME); if(fd<0) continue; struct stat st; fstat(fd,&st);
    for(off_t o=0;o<st.st_size;o+=131072){ posix_fadvise(fd,o,131072,POSIX_FADV_WILLNEED); calls++; } close(fd); }
  if(f) fclose(f); fprintf(stderr,"[fan] prefetch issued (%ld calls)\n",calls); }
int main(int c,char**v){
  int trig = c>1 && !strcmp(v[1],"trigger");
  int fan=fanotify_init(FAN_CLASS_NOTIF|FAN_CLOEXEC|FAN_UNLIMITED_QUEUE, O_RDONLY|O_LARGEFILE|O_NOATIME);
  if(fan<0){ perror("fanotify_init"); return 1; }
  if(fanotify_mark(fan,FAN_MARK_ADD|FAN_MARK_FILESYSTEM,(trig?0:FAN_OPEN)|FAN_OPEN_EXEC,AT_FDCWD,"/")<0){ perror("fanotify_mark"); return 1; }
  double end = trig ? 1e18 : ms()+atof(v[2])*1e3; long n=0, nexec=0; char buf[65536], path[PATH_MAX], lnk[64];
  fprintf(stderr,"[fan] ready\n");
  while(ms()<end){ ssize_t len=read(fan,buf,sizeof buf); if(len<=0) break;
    for(struct fanotify_event_metadata*m=(void*)buf; FAN_EVENT_OK(m,len); m=FAN_EVENT_NEXT(m,len)){
      if(m->fd<0) continue; snprintf(lnk,sizeof lnk,"/proc/self/fd/%d",m->fd); ssize_t k=readlink(lnk,path,sizeof path-1); path[k>0?k:0]=0;
      n++; if(m->mask&FAN_OPEN_EXEC) nexec++;
      if(trig){ if((m->mask&FAN_OPEN_EXEC) && !strcmp(path,v[2])){ fprintf(stderr,"[fan] exec seen pid=%d\n",m->pid); prefetch_list(v[3]); } }
      else printf("%.1f %d %s %s\n",ms(),m->pid,(m->mask&FAN_OPEN_EXEC)?"EXEC":"OPEN",path);
      close(m->fd); } }
  fprintf(stderr,"[fan] events=%ld exec=%ld\n",n,nexec); return 0; }
