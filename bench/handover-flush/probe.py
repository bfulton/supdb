import os, sys, time
def stat():
    f = open('/sys/block/vda/stat').read().split()
    return int(f[4]), int(f[15]), int(f[16])
print('mount:', [l.strip() for l in open('/proc/mounts') if l.split()[1] == '/'][-1])
path = os.path.join(os.environ.get('TMPDIR', '/tmp'), 'flushprobe-%d' % os.getpid())
fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
buf = os.urandom(4096)
before = stat()
ms = []
for i in range(200):
    os.write(fd, buf)
    t = time.monotonic()
    os.fdatasync(fd)
    ms.append((time.monotonic() - t) * 1000)
after = stat()
os.close(fd)
os.unlink(path)
ms.sort()
print('fdatasync x200: median %.3f ms, p99 %.3f ms' % ((ms[99] + ms[100]) / 2, ms[197]))
print('stat writes/flushes/flush_ms before', before, 'after', after, 'flushes moved', after[1] - before[1])
