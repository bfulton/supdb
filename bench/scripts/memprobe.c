// What fresh memory costs this machine, by the way it is asked for.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#ifndef MADV_POPULATE_WRITE
#define MADV_POPULATE_WRITE 23
#endif
#define M (1ul << 20)
#define R 120
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e6 + t.tv_nsec / 1e3; }
static int cmp(const void *a, const void *b) { double x = *(double *)a, y = *(double *)b; return x < y ? -1 : x > y; }
static void say(const char *w, double *v, int n) {
  qsort(v, n, sizeof *v, cmp);
  printf("%-34s us: least %7.1f  tenth %7.1f  median %7.1f  ninth tenth %7.1f\n", w, v[0], v[n / 10], v[n / 2], v[n * 9 / 10]);
}
static char *map(size_t len) { char *p = mmap(0, len, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0); if (p == MAP_FAILED) abort(); return p; }
static char *al(char *p) { return (char *)(((size_t)p + 2 * M - 1) & ~(2 * M - 1)); }
static void *idle(void *x) { return x; }
static char *kept[R]; static size_t klen; static int nk;
static char *fresh(size_t len) { klen = len; return kept[nk++] = map(len); }
static void done(void) { while (nk) munmap(kept[--nk], klen); }
int main(void) {
  static double v[R], w[R * 32]; int n;
  // the file's buffer is copied out between two steps, as a commit's write does: the caches are not left to the pages alone
  static char out[128 << 10];
  for (int r = 0; r < R; r++) { char *p = fresh(2 * M); double a = now(); for (size_t o = 0; o < 2 * M; o += 4096) p[o] = 1; v[r] = now() - a; }
  done(); say("2 MiB, a fault a page", v, R);
  n = 0;
  for (int r = 0; r < R; r++) { char *p = fresh(2 * M); double s = 0; for (size_t o = 0; o < 2 * M; o += 65536) { double a = now(); if (madvise(p + o, 65536, MADV_POPULATE_WRITE)) { perror("populate"); return 0; } double d = now() - a; s += d; w[n++] = d; memset(p + o, r, 65536); memcpy(out, p + o, 65536); } v[r] = s; }
  done(); say("2 MiB, 32 steps of 64 KiB", v, R); say("  one step", w, n);
  for (int r = 0; r < R; r++) { char *p = fresh(2 * M); double a = now(); madvise(p, 2 * M, MADV_POPULATE_WRITE); v[r] = now() - a; }
  done(); say("2 MiB, small pages, one step", v, R);
  for (int r = 0; r < R; r++) { char *b = fresh(4 * M), *p = al(b); madvise(p, 2 * M, MADV_HUGEPAGE); double a = now(); madvise(p, 2 * M, MADV_POPULATE_WRITE); v[r] = now() - a; }
  done(); say("2 MiB, one huge page", v, R);
  for (int r = 0; r < R; r++) { char *p = map(2 * M); memset(p, 1, 2 * M); double a = now(); memset(p, r, 2 * M); v[r] = now() - a; munmap(p, 2 * M); }
  say("2 MiB, memset of pages in place", v, R);
  for (int r = 0; r < R; r++) { pthread_t t; double a = now(); pthread_create(&t, 0, idle, 0); v[r] = now() - a; pthread_join(t, 0); }
  say("a thread started", v, R);
  return 0;
}
