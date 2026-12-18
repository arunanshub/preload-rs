// Like fadvise.c but issues WILLNEED in CHUNK-sized pieces across the whole range.
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <fcntl.h>
#include <unistd.h>
#include <sys/stat.h>
int main(int c,char**v){ long long chunk=(c>1?atoll(v[1]):2048)*1024; char b[4096]; long n=0,calls=0;
 while(fgets(b,sizeof b,stdin)){ b[strcspn(b,"\n")]=0; char p[4096]; long long off=0,len=0;
  if(sscanf(b,"%4095s %lld %lld",p,&off,&len)<1) continue;
  int fd=open(p,O_RDONLY|O_NOATIME|O_NOCTTY); if(fd<0) fd=open(p,O_RDONLY|O_NOCTTY); if(fd<0) continue;
  if(len==0){ struct stat st; fstat(fd,&st); len=st.st_size-off; }
  for(long long o=off;o<off+len;o+=chunk){ posix_fadvise(fd,o,(o+chunk>off+len)?off+len-o:chunk,POSIX_FADV_WILLNEED); calls++; }
  close(fd); n++; }
 fprintf(stderr,"advised %ld files, %ld calls\n",n,calls); return 0; }
