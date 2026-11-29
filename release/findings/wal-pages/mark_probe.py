#!/usr/bin/env python3
"""What a durable mark in the log's header costs a commit, at the syscall:
a commit as the log makes it (a write at the tail of a file written ahead,
then one fdatasync), against the same with 16 bytes written at offset 8 of
the file first (the mark, in the header's sector), every commit or every
eighth. Arms alternate in blocks so the host's drift falls on each alike.
Prints each arm's median and mean latency a commit and the sectors the
device was sent a commit (/sys/block/DEV/stat)."""
import os, sys, time, statistics
path = sys.argv[1]; dev = sys.argv[2]
SIZE = 64 << 20
def sectors():
    return int(open(f'/sys/block/{dev}/stat').read().split()[6])
fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
z = bytes(1 << 20)
for _ in range(SIZE >> 20): os.write(fd, z)
os.fsync(fd)
mark = bytes(16)
ARMS = [('none', 0), ('every commit', 1), ('every 8th', 8)]
for S in (128, 4096, 131072):
    buf = os.urandom(S)
    lat = {a: [] for a, _ in ARMS}; sec = {a: 0 for a, _ in ARMS}; n = {a: 0 for a, _ in ARMS}
    off = 4096
    blocks, per = (12, 100) if S < 100000 else (12, 40)
    for b in range(blocks):
        for arm, k in ARMS[b % 3:] + ARMS[:b % 3]:
            s0 = sectors()
            for i in range(per):
                if off + S > SIZE: off = 4096
                t = time.perf_counter_ns()
                os.pwrite(fd, buf, off)
                if k and i % k == 0: os.pwrite(fd, mark, 8)
                os.fdatasync(fd)
                lat[arm].append(time.perf_counter_ns() - t)
                off += S
            sec[arm] += sectors() - s0; n[arm] += per
    print(f'commit of {S} bytes:')
    base = statistics.median(lat['none'])
    for arm, _ in ARMS:
        m = statistics.median(lat[arm])
        print(f'  {arm:13} median {m/1000:8.1f} us  mean {statistics.mean(lat[arm])/1000:8.1f} us  x{m/base:5.3f}   {sec[arm]*512/n[arm]:9.0f} bytes to the device a commit  ({n[arm]} commits)')
os.close(fd); os.unlink(path)
