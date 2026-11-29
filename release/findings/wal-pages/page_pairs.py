#!/usr/bin/env python3
"""The same two commits as page_probe.py, alternated commit by commit so
the host's drift falls on both alike: plain, then with page headers, 2000
pairs a size, five times over. Only the writes and the fdatasync are inside
the clock. Prints, a repetition, each arm's median, their ratio, and in how
many pairs the page-header commit was the slower."""
import os, sys, time, statistics
path = sys.argv[1]
SIZE = 64 << 20; PAGE = 4096; HDR = 16
fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_TRUNC, 0o600)
z = bytes(1 << 20)
for _ in range(SIZE >> 20): os.write(fd, z)
os.fsync(fd)
def lay(off, buf, seq):
    hdr = seq.to_bytes(8, 'little') + bytes(8)
    out = bytearray(); at = off; i = 0
    while i < len(buf):
        if at % PAGE == 0:
            out += hdr; at += HDR
        n = min(len(buf) - i, PAGE - at % PAGE)
        out += buf[i:i + n]; i += n; at += n
    return hdr, bytes(out), at
for S in (128, 4096, 131072):
    buf = os.urandom(S); pairs = 2000 if S < 100000 else 600
    print(f'commit of {S} bytes:')
    for rep in range(5):
        a = []; b = []; off = PAGE + HDR; seq = 0
        for i in range(pairs):
            for arm in ((0, 1) if i % 2 == 0 else (1, 0)):
                if off + S + (S // PAGE + 2) * HDR > SIZE: off = PAGE + HDR
                if arm == 0:
                    t = time.perf_counter_ns()
                    os.pwrite(fd, buf, off); off += S
                    os.fdatasync(fd)
                    a.append(time.perf_counter_ns() - t)
                else:
                    seq += 1
                    hdr, out, at = lay(off, buf, seq)
                    t = time.perf_counter_ns()
                    os.pwrite(fd, hdr, off - off % PAGE)
                    os.pwrite(fd, out, off); off = at
                    os.fdatasync(fd)
                    b.append(time.perf_counter_ns() - t)
        ma, mb = statistics.median(a), statistics.median(b)
        slower = sum(1 for x, y in zip(a, b) if y > x)
        print(f'  plain {ma/1000:7.1f} us  page headers {mb/1000:7.1f} us  x{mb/ma:5.3f}  slower in {slower} of {pairs} pairs')
os.close(fd); os.unlink(path)
