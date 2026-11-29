#!/usr/bin/env python3
"""What a number at the start of every log page costs a commit, at the
syscall: a commit as the log makes it (a write at the tail of a file written
ahead, then one fdatasync), against the same bytes laid around a 16-byte
header at the start of every 4096-byte page, with the header of the page the
tail is in written again each commit (the last synced commit's number moves).
Arms alternate in blocks. Prints each arm's median and mean latency a commit
and the bytes the device was sent a commit (/sys/block/DEV/stat)."""
import os, sys, time, statistics
path = sys.argv[1]; dev = sys.argv[2]
SIZE = 64 << 20; PAGE = 4096; HDR = 16
def sectors():
    return int(open(f'/sys/block/{dev}/stat').read().split()[6])
fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
z = bytes(1 << 20)
for _ in range(SIZE >> 20): os.write(fd, z)
os.fsync(fd)
def plain(off, buf):
    os.pwrite(fd, buf, off)
    return off + len(buf)
def lay(off, buf, seq):
    hdr = seq.to_bytes(8, 'little') + bytes(8)
    out = bytearray(); at = off; i = 0
    while i < len(buf):
        if at % PAGE == 0:
            out += hdr; at += HDR
        n = min(len(buf) - i, PAGE - at % PAGE)
        out += buf[i:i + n]; i += n; at += n
    return hdr, bytes(out), at
ARMS = ['plain', 'page headers']
for S in (128, 4096, 131072):
    buf = os.urandom(S)
    lat = {a: [] for a in ARMS}; sec = {a: 0 for a in ARMS}; n = {a: 0 for a in ARMS}
    off = PAGE + HDR; seq = 0
    blocks, per = (12, 100) if S < 100000 else (12, 40)
    for b in range(blocks):
        for arm in (ARMS if b % 2 == 0 else ARMS[::-1]):
            s0 = sectors()
            for i in range(per):
                if off + S + (S // PAGE + 2) * HDR > SIZE: off = PAGE + HDR
                if arm == 'plain':
                    t = time.perf_counter_ns()
                    off = plain(off, buf)
                else:
                    # laid out before the clock starts: the layout's cost
                    # is the compiled probe's to say
                    seq += 1
                    hdr, out, at = lay(off, buf, seq)
                    t = time.perf_counter_ns()
                    os.pwrite(fd, hdr, off - off % PAGE)
                    os.pwrite(fd, out, off)
                    off = at
                os.fdatasync(fd)
                lat[arm].append(time.perf_counter_ns() - t)
            sec[arm] += sectors() - s0; n[arm] += per
    print(f'commit of {S} bytes:')
    base = statistics.median(lat['plain'])
    for arm in ARMS:
        m = statistics.median(lat[arm])
        print(f'  {arm:13} median {m/1000:8.1f} us  mean {statistics.mean(lat[arm])/1000:8.1f} us  x{m/base:5.3f}   {sec[arm]*512/n[arm]:9.0f} bytes to the device a commit  ({n[arm]} commits)')
os.close(fd); os.unlink(path)
