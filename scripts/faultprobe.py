#!/usr/bin/env python3
"""What a major fault takes of its thread's CPU, beside its wall.

    python3 scripts/faultprobe.py DIR [ROUNDS]

Maps a file of 1 GiB it writes in DIR, drops it from the page cache and
reads a byte of 20,000 pages drawn at random, with the readahead off. A
round prints the major faults, and the microseconds of wall and of the
thread's CPU clock a fault. The CPU of the same walk over pages that are
mapped is taken off, so the loop's own is not in it. DIR is on the device
in question, not a tmpfs. Linux only. `FAULT_CPU` (`src/db/zselect.rs`) is
held to this.
"""
import mmap
import os
import random
import resource
import sys
import time

BYTES = 1 << 30
READS = 20_000


def walk(m, at):
    faults = resource.getrusage(resource.RUSAGE_SELF).ru_majflt
    wall, cpu = time.monotonic(), time.thread_time()
    for a in at:
        m[a]
    cpu, wall = time.thread_time() - cpu, time.monotonic() - wall
    return resource.getrusage(resource.RUSAGE_SELF).ru_majflt - faults, wall, cpu


def main():
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    rounds = int(sys.argv[2]) if len(sys.argv) == 3 else 4
    path = os.path.join(sys.argv[1], "faultprobe-%d" % os.getpid())
    try:
        with open(path, "wb") as f:
            for _ in range(BYTES >> 20):
                f.write(os.urandom(1 << 20))
            f.flush()
            os.fsync(f.fileno())
        for _ in range(rounds):
            fd = os.open(path, os.O_RDONLY)
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
            m = mmap.mmap(fd, BYTES, mmap.MAP_SHARED, mmap.PROT_READ)
            m.madvise(mmap.MADV_RANDOM)
            at = [random.randrange(BYTES >> 12) << 12 for _ in range(READS)]
            n, wall, cpu = walk(m, at)
            _, _, own = walk(m, at)
            if n < READS // 2:
                sys.exit("%d major faults of %d reads: DIR is not on a device" % (n, READS))
            print("%d major faults, %.1f us wall and %.1f us CPU a fault"
                  % (n, wall / n * 1e6, (cpu - own) / n * 1e6))
            m.close()
            os.close(fd)
    finally:
        if os.path.exists(path):
            os.remove(path)


if __name__ == "__main__":
    main()
