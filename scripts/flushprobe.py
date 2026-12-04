#!/usr/bin/env python3
"""What the next sync pays for bytes written and never flushed.

    python3 scripts/flushprobe.py DIR MB WAIT_S [ROUNDS]

A sync asks the device to flush its write cache, and the flush covers
every byte the device took since the last one, whoever wrote it. This
measures that on DIR's device with no engine there. Each round:

  1. syncs a small file, so the round begins with nothing owed;
  2. writes MB mebibytes to a second file a mebibyte at a time, starting
     each one's writeback as it is written, and waits for the writeback
     (`sync_file_range` with both waits): the bytes are on the device as
     far as the kernel knows, and no flush was asked;
  3. sleeps WAIT_S seconds;
  4. writes 4 KiB into the small file and times its `fdatasync`.

Printed for each round: that sync's milliseconds; the device's flush
milliseconds and flush requests across it; the megabytes the device took
since the round began; and the flush requests and flush milliseconds the
device counted during the sleep, which say whether anything in this
kernel paid for the bytes before the sync did. The device's counts are
`/sys/dev/block/<dev>/stat`, the whole disk's where DIR is on a
partition, and read `-1` where that file is not there.

MB 0 is the control: a sync with nothing owed. Linux only.
"""
import ctypes
import os
import sys
import time

WRITE = 2  # SYNC_FILE_RANGE_WRITE
WAITS = 7  # WAIT_BEFORE | WRITE | WAIT_AFTER


def stat_path(d):
    dev = os.stat(d).st_dev
    base = "/sys/dev/block/%d:%d" % (os.major(dev), os.minor(dev))
    if os.path.exists(base + "/partition"):
        base = os.path.realpath(base) + "/.."
    return base + "/stat"


def counts(path):
    """The device's megabytes written, flush requests and flush ms."""
    try:
        w = open(path).read().split()
        return int(w[6]) * 512 / 1e6, int(w[15]), int(w[16])
    except (OSError, IndexError, ValueError):
        return -1.0, -1, -1


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    d, mb, wait = sys.argv[1], int(sys.argv[2]), float(sys.argv[3])
    rounds = int(sys.argv[4]) if len(sys.argv) > 4 else 5
    libc = ctypes.CDLL(None, use_errno=True)
    libc.sync_file_range.argtypes = [ctypes.c_int, ctypes.c_longlong, ctypes.c_longlong, ctypes.c_uint]
    path = stat_path(d)
    small = os.path.join(d, "flushprobe-small-%d" % os.getpid())
    big = os.path.join(d, "flushprobe-big-%d" % os.getpid())
    fs = os.open(small, os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        os.pwrite(fs, b"\0" * (1 << 20), 0)
        os.fsync(fs)
        piece = os.urandom(1 << 20)
        print("%6s %6s %9s %9s %8s %8s %12s %13s" % (
            "MB", "wait_s", "sync_ms", "flush_ms", "flushes", "dev_MB", "wait_flushes", "wait_flush_ms"))
        for r in range(rounds):
            os.fsync(fs)
            begun = counts(path)
            if mb:
                fb = os.open(big, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
                try:
                    for i in range(mb):
                        os.write(fb, piece)
                        libc.sync_file_range(fb, i << 20, 1 << 20, WRITE)
                    if libc.sync_file_range(fb, 0, 0, WAITS) != 0:
                        raise OSError(ctypes.get_errno(), "sync_file_range")
                finally:
                    os.close(fb)
            written = counts(path)
            time.sleep(wait)
            os.pwrite(fs, b"x" * 4096, (r % 200) * 4096)
            before = counts(path)
            t = time.perf_counter()
            os.fdatasync(fs)
            took = time.perf_counter() - t
            after = counts(path)
            print("%6d %6.1f %9.2f %9d %8d %8.1f %12d %13d" % (
                mb, wait, took * 1e3, after[2] - before[2], after[1] - before[1],
                before[0] - begun[0], before[1] - written[1], before[2] - written[2]), flush=True)
            if mb:
                os.unlink(big)
    finally:
        os.close(fs)
        for p in (small, big):
            try:
                os.unlink(p)
            except OSError:
                pass


if __name__ == "__main__":
    main()
