#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
#include <errno.h>
#include <sys/ioctl.h>
#include <linux/fs.h>
#include <linux/fiemap.h>
#include <fcntl.h>
/* Every sync takes SYNC_US at the least; each is kept (thread, name, call, file, from, to) and written to SYNC_LOG at the end. */
static struct { int tid; char th[16]; char f[72]; const char *c; double a, b; long ta, tb, fa, fb, at; } R[400000]; static int n;
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec * 1e-9; }
static int jf = -2, bf = -2;
static void counts(long *t, long *f) { char b[512]; ssize_t k; *t = *f = -1;
  if (jf == -2) { const char *j = getenv("JBD_INFO"), *d = getenv("BLK_STAT"); int y = d ? open(d, O_RDONLY | O_CLOEXEC) : -1; bf = y; jf = j ? 0 : -1; }
  if (jf >= 0) { int x = open(getenv("JBD_INFO"), O_RDONLY | O_CLOEXEC); if ((k = pread(x, b, 511, 0)) > 0) { b[k] = 0; *t = atol(b); } close(x); }
  if (bf >= 0 && (k = pread(bf, b, 511, 0)) > 0) { b[k] = 0; char *p = b; for (int i = 0; i < 15; i++) strtol(p, &p, 10); *f = strtol(p, &p, 10); } }
static long place(int fd) { struct { struct fiemap m; struct fiemap_extent e; } q; memset(&q, 0, sizeof q); q.m.fm_length = ~0ULL; q.m.fm_extent_count = 1; return ioctl(fd, FS_IOC_FIEMAP, &q) == 0 && q.m.fm_mapped_extents ? (long)(q.e.fe_physical >> 20) : -1; }
static int go(int nr, int fd, const char *c) {
  long ta, tb, fa, fb; counts(&ta, &fa); double a = now(); int rc = syscall(nr, fd), e = errno; const char *d = getenv("SYNC_US");
  double left = (d ? atof(d) : 0) * 1e-6 - (now() - a);
  if (left > 0) { struct timespec t = {0, (long)(left * 1e9)}; nanosleep(&t, 0); }
  double z = now(); counts(&tb, &fb);
  int i = __atomic_fetch_add(&n, 1, __ATOMIC_RELAXED);
  if (i < 400000) { char p[64], b[4096]; snprintf(p, 64, "/proc/self/fd/%d", fd); ssize_t k = readlink(p, b, 4095); b[k > 0 ? k : 0] = 0; char *s = strrchr(b, '/');
    snprintf(R[i].f, 72, "%s", s ? s + 1 : b); prctl(PR_GET_NAME, R[i].th); R[i].tid = syscall(SYS_gettid); R[i].c = c; R[i].a = a; R[i].b = z; R[i].ta = ta; R[i].tb = tb; R[i].fa = fa; R[i].fb = fb; R[i].at = nr == SYS_fdatasync ? place(fd) : -1; }
  errno = e; return rc;
}
int fdatasync(int fd) { return go(SYS_fdatasync, fd, "fdatasync"); }
int fsync(int fd) { return go(SYS_fsync, fd, "fsync"); }
int syncfs(int fd) { return go(SYS_syncfs, fd, "syncfs"); }
__attribute__((destructor)) static void out(void) { const char *l = getenv("SYNC_LOG"); if (!l || !n) return; char p[300]; snprintf(p, 300, "%s.%d", l, getpid()); FILE *f = fopen(p, "w"); if (!f) return;
  for (int i = 0; i < n && i < 400000; i++) fprintf(f, "%d|%s|%s|%s|%.7f|%.7f|%ld|%ld|%ld|%ld|%ld\n", R[i].tid, R[i].th, R[i].c, R[i].f, R[i].a, R[i].b, R[i].ta, R[i].tb, R[i].fa, R[i].fb, R[i].at); fclose(f); }
