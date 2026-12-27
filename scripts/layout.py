#!/usr/bin/env python3
"""An independent reader of a supdb store, written from docs/layout.md alone.

    python3 scripts/layout.py DIR          read DIR/store, check it against
                                           DIR/expected.txt (and, for a store
                                           of files, DIR/segments.txt)
    python3 scripts/layout.py --red DIR    copy DIR, damage a live segment (a
                                           byte of its key section, its
                                           extension's magic, the extension's
                                           payload, a block's entry), its slot,
                                           its log and its run, and require
                                           each time that the reader exits 1
                                           and says so

DIR may also be the store directory itself; then expected.txt and
segments.txt are looked for beside it.

Exit status: 0 everything matched, 1 a difference (the message names the
first), 2 could not run.

Section numbers in comments (section 6.6 and so on) are those of
docs/layout.md.  Python 3 standard library only.
"""

import os
import shutil
import struct
import sys
import tempfile


class Bad(Exception):
    """A difference or damage: exit 1."""


class CannotRun(Exception):
    """Missing files or bad arguments: exit 2."""


M64 = (1 << 64) - 1


def u16(b, o):
    return struct.unpack_from("<H", b, o)[0]


def u32(b, o):
    return struct.unpack_from("<I", b, o)[0]


def u64(b, o):
    return struct.unpack_from("<Q", b, o)[0]


def need(cond, msg):
    if not cond:
        raise Bad(msg)


def align4(x):
    return (x + 3) & ~3


def align8(x):
    return (x + 7) & ~7


def align4096(x):
    return (x + 4095) & ~4095


def hexk(b):
    """A key or value as the fixtures' text writes it: '-' when empty."""
    return b.hex() if b else "-"


# ---------------------------------------------------------------- section 1


def _crc_table():
    t = []
    for i in range(256):
        c = i
        for _ in range(8):
            c = (c >> 1) ^ (0x82F63B78 if c & 1 else 0)
        t.append(c)
    return t


_CRC_T = _crc_table()


def crc32c(b, crc=0):
    """CRC-32C (section 1): reflected 0x82F63B78, init and xor 0xFFFFFFFF."""
    c = crc ^ 0xFFFFFFFF
    t = _CRC_T
    for x in b:
        c = t[(c ^ x) & 0xFF] ^ (c >> 8)
    return c ^ 0xFFFFFFFF


def uvarint(b, p, limit=10):
    """LEB128 (section 1). Returns (value, new position) or raises Bad."""
    v = 0
    shift = 0
    for i in range(limit):
        need(p < len(b), "uvarint runs past its bytes")
        x = b[p]
        p += 1
        v |= (x & 0x7F) << shift
        shift += 7
        if not x & 0x80:
            return v, p
    raise Bad("uvarint longer than %d bytes" % limit)


def splitmix(x):
    """Section 1.1."""
    z = (x + 0x9E3779B97F4A7C15) & M64
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & M64
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & M64
    return z ^ (z >> 31)


def fnv_super(b):
    """Superblock FNV (section 1.1): FNV-1a with multiplier 0x1000000001B3."""
    h = 0xCBF29CE484222325
    for x in b:
        h = ((h ^ x) * 0x00001000000001B3) & M64
    return h


def fnv_name(b):
    """Name FNV (section 1.1): standard FNV-1a 64."""
    h = 0xCBF29CE484222325
    for x in b:
        h = ((h ^ x) * 0x00000100000001B3) & M64
    return h


def _fold(a, b):
    p = a * b
    return (p & M64) ^ (p >> 64)


def _rotl(x, r):
    return ((x << r) | (x >> (64 - r))) & M64


class Seed:
    """The seeded key hash of section 1.1."""

    def __init__(self, w0, w1):
        self.s0 = splitmix(w0)
        self.s1 = splitmix(w1 ^ 0xBB67AE8584CAA73B)
        self.s2 = splitmix(w0 ^ _rotl(w1, 32))
        self.s3 = splitmix(w1 ^ 0x6A09E667F3BCC909)

    def hash(self, key):
        n = len(key)

        def rd64(i):
            return int.from_bytes(key[i:i + 8], "little")

        def rd32(i):
            return int.from_bytes(key[i:i + 4], "little")

        if n == 16:
            a, b = rd64(0), rd64(8)
        elif n > 16:
            acc = 0
            i = 0
            while n - i > 16:
                acc = _fold(rd64(i) ^ self.s0, rd64(i + 8) ^ self.s1 ^ acc)
                i += 16
            a, b = rd64(n - 16), rd64(n - 8) ^ acc
        elif n >= 8:
            a, b = rd64(0), rd64(n - 8)
        elif n >= 4:
            a, b = rd32(0), rd32(n - 4)
        elif n > 0:
            a, b = key[0] | key[n // 2] << 8 | key[n - 1] << 16, 0
        else:
            a, b = 0, 0
        return _fold(_fold(a ^ self.s0, b ^ self.s1) ^ self.s2, n ^ self.s3)


def bloom_hash(seed, key):
    """Section 1.1, Bloom hash: finalize(seeded hash)."""
    x = seed.hash(key)
    y = ((x ^ (x >> 30)) * 0xBF58476D1CE4E5B9) & M64
    return y ^ (y >> 31)


def bloom_bits(h, blocks):
    """Section 8.1: the block and the four (word, bit) pairs a key sets."""
    bi = (h >> 32) % blocks
    x = h
    out = []
    for _ in range(4):
        x = (x * 0x9E3779B97F4A7C15 + 1) & M64
        bit = (x >> 55) & 511
        out.append((bit >> 6, bit & 63))
    return bi, out


def bloom_check(filt, blocks, seed, keys, what):
    """Every key of the segment must be 'maybe present' in the filter."""
    need(len(filt) == 64 * blocks, "%s: filter is %d bytes, want %d" % (what, len(filt), 64 * blocks))
    for k in keys:
        bi, pairs = bloom_bits(bloom_hash(seed, k), blocks)
        for w, bit in pairs:
            word = u64(filt, 64 * bi + 8 * w)
            need(word >> bit & 1, "%s: Bloom filter misses key %s" % (what, hexk(k)))


def lz4_block(src, ulen, dictionary=b""):
    """LZ4 block format (section 1.2). `dictionary` is placed before the output
    (section 9.2, record coding)."""
    out = bytearray(dictionary)
    base = len(dictionary)
    p = 0
    n = len(src)
    while True:
        need(p < n, "LZ4: input ends before a token")
        tok = src[p]
        p += 1
        lit = tok >> 4
        if lit == 15:
            while True:
                need(p < n, "LZ4: literal length runs past input")
                x = src[p]
                p += 1
                lit += x
                if x != 255:
                    break
        need(p + lit <= n, "LZ4: literals run past input")
        out += src[p:p + lit]
        p += lit
        if p == n:
            break  # the last sequence: literals only
        need(p + 2 <= n, "LZ4: offset runs past input")
        off = src[p] | src[p + 1] << 8
        p += 2
        need(1 <= off <= len(out), "LZ4: bad offset %d" % off)
        ml = (tok & 15) + 4
        if tok & 15 == 15:
            while True:
                need(p < n, "LZ4: match length runs past input")
                x = src[p]
                p += 1
                ml += x
                if x != 255:
                    break
        s = len(out) - off
        for i in range(ml):  # byte by byte: a match may overlap its output
            out.append(out[s + i])
    res = bytes(out[base:])
    need(len(res) == ulen, "LZ4: decoded %d bytes, want %d" % (len(res), ulen))
    return res


# ------------------------------------------------- the document's own examples


def selftest():
    """Check this reader's primitives against the worked examples the document
    gives. A failure here is a fault of the reader or of the document."""
    assert crc32c(b"123456789") == 0xE3069283 and crc32c(b"") == 0  # section 1
    assert crc32c(b"abc" + struct.pack("<I", crc32c(b"abc"))) == 0x48674BC7
    assert fnv_super(b"a") == 0xAF74D84C8601EC8C  # section 1.1
    assert fnv_super(b"0000000000000001") == 0x2B6C55FB486502B2
    assert fnv_name(b"a") == 0xAF63DC4C8601EC8C
    s = Seed(1, 2)
    assert s.hash(b"apple") == 0x0D477CE1535D332D
    assert s.hash(b"0123456789abcdefXYZ") == 0x14461507FE59E438
    assert Seed(0, 0).hash(b"a") == 0x9A606F28A6D323AD
    h = bloom_hash(s, b"0000000000000001")
    assert h == 0x97BF9B4136A1F224
    assert bloom_bits(h, 20) == (17, [(6, 2), (3, 31), (5, 0), (2, 2)])  # section 8.1
    # section 2.3: the fitted name.
    long = "par-00000001-0000000000000005-" + "61" * 60 + "-" + "62" * 60 + ".sup"
    assert len(long) == 275 and fitted_name(long) == "par-00000001-0000000000000005-=4e0db7c9257f9220.sup"
    # section 3.3: the worked slot.
    ex = bytes.fromhex(
        "53555044424d414e04" "0700000000000000" "92000000" "63ad13e1"
        "0900000000000000" "04000000"
        "01" "0100000000000000" "0500000000000000" "0000" "00000000" "01" "0000" "02000000" "6b6d"
        "01" "0200000000000000" "0500000000000000" "0200" "00000000" "00"
        "82" "0400000000000000" "0900000000000000" "0200" "00000000" "00"
        "00" "21000000") + b"seg-00000003-0000000000000009.sup" + bytes.fromhex(
        "04000000" "0300000000000000" "01000000")
    assert len(ex) == 171
    slot = parse_slot(ex, "example")
    assert slot["seq"] == 7 and slot["covered"] == 9 and slot["needs_log"] == 3
    assert [n for n, _ in slot["names"]] == [
        "par-00000001-0000000000000005--6b6d.sup", "par-00000002-0000000000000005-6b6d-.sup",
        "pcs-00000004-0000000000000009-6b6d-.sup", "seg-00000003-0000000000000009.sup"]
    assert [p for _, p in slot["names"]] == [False, False, True, False]
    # The creation slot of section 3.3.
    cr = bytes.fromhex("53555044424d414e04" + "00" * 8 + "1c000000" "0003005e" + "00" * 8 +
                       "00000000" "04000000" + "00" * 8 + "03000000")
    cr = parse_slot(cr, "creation")
    assert (cr["format"], cr["needs_log"], cr["checks"], cr["table_at"]) == (4, 0, 3, 53)
    # section 4: the first 16 bytes of store.one.
    one = bytes.fromhex("5355504442 4f4e45 01000000 efaca7c1".replace(" ", ""))
    assert u32(one, 12) == crc32c(one[:12])
    # section 5.2: a page header.
    assert page_header(7, 1, 5) == bytes.fromhex("53555047050000000000000098 6d7a7c".replace(" ", ""))
    assert [wal_seed(i) for i in (0, 1, 5, 7)] == [0x7B1DCDAF, 0x89025CC1, 0xA389C35A, 0x59320DD7]
    # section 5.4: the first 84 bytes of a new log.
    wal = bytes.fromhex(
        "53555044425 74c14 53555047 0000000000000000 8b393d9a"
        "0c000000 00000000 0000000000000000 00 01 6b 76"
        "0b000000 00000000 0100000000000000 01 01 6b"
        "0d000000 c4c264d3 0200000000000000 02 56f0b62e".replace(" ", ""))
    assert len(wal) == 84
    _, batches, _ = walk_log_bytes(wal, 0)
    assert [(s, k, key, v) for s, k, key, v in batches[0][0]] == [(0, 0, b"k", b"v"), (1, 1, b"k", None)]
    # section 6.3: notes.
    note = bytes.fromhex("334e555244505553 6400000000000000 efcdab8967452301 3b24a1cf00000000".replace(" ", ""))
    assert parse_run_note(note) == (0x5355504452554E33, 100, 0x0123456789ABCDEF)
    mn = bytes.fromhex("3147524d44505553 f401000000000000 eb06a76100000000".replace(" ", ""))
    assert u64(mn, 16) == crc32c(mn[:16])
    # section 6.6: records.
    r = bytes.fromhex("05000080 6170706c65000000 0800 0240 4141414142424242".replace(" ", ""))
    assert parse_record(r, 0, len(r))[1:4] == (b"apple", [b"AAAA", b"BBBB"], False)
    r = bytes.fromhex("010000800000000000000080")
    assert parse_record(r, 0, len(r))[1:4] == (b"\x00", [], True)
    # section 6.7: the prefixed run.
    assert split_run(bytes.fromhex("0178027979037a7a7a"), 3, False) == [b"x", b"yy", b"zzz"]
    # section 7.2: the marker.
    rec = bytes.fromhex("020000806b31000001000140 76000000".replace(" ", ""))
    assert crc32c(struct.pack("<Q", 0x0123456789ABCDEF)) == 0x65B0D823
    mk = bytes.fromhex("00000000 53555045 04d31dbd 10000000 01000000 00000000".replace(" ", ""))
    assert run_marker_crc(rec, mk, 0x0123456789ABCDEF) == u32(mk, 8)
    # section 8: a head.
    assert ord_head(b"0000000000000123", 12) == 0x3031323300000000
    # section 9.1, 9.3.
    assert bind32(7, 1000, 300, 0xDEADBEEF) == 0xC666F105
    assert stride_page_crc(bytes(4096), 0xC666F105, 3) == 0x8439DDA7


def selftest_chunks():
    """Section 6.11's chunked blocks and section 6.1's chunk size, which no
    checked-in store has."""
    sizes = [file_chunk(k << 8) for k in range(256)]
    assert sizes == [4096] + [0] * 8 + [0 if k == 12 else 1 << k for k in range(9, 17)] + [0] * 239
    assert file_chunk(1) == 4096 and file_chunk(0x901) == 512
    assert not any(file_chunk(1 << b) for b in list(range(1, 8)) + list(range(16, 64)))

    def block(cs, chunks, sums=True):
        out = struct.pack("<II", cs, len(chunks)) + struct.pack("<I", 0)
        for j in range(len(chunks)):
            out += struct.pack("<I", sum(map(len, chunks[:j + 1])))
        return out + b"".join(struct.pack("<I", crc32c(c) if sums else 0) for c in chunks) + b"".join(chunks)

    seg = Segment.__new__(Segment)
    seg.name, seg.chunk, seg.no_block_sums = "a block", 512, False
    # A chunk that did not shrink, as it is, then 100 bytes of one letter: a
    # literal, a match of 4 + 15 + 75 one back, and five literals.
    first, last = bytes(range(256)) * 2, b"\x1fa\x01\x00\x4b\x50aaaaa"
    whole = block(512, [first, last])
    assert seg.chunked(whole, 612, 0) == first + b"a" * 100
    for why, raw in (("chunk header", block(600, [first, last])), ("chunk header", block(512, [first])),
                     ("CRC fails", whole[:-1] + b"b"), ("CRC fails", block(512, [first, last], False)),
                     ("starts decrease", whole[:8] + struct.pack("<I", 1 << 20) + whole[12:])):
        try:
            seg.chunked(raw, 612, 0)
        except Bad as e:
            assert why in str(e), str(e)
            continue
        raise AssertionError("a block that must be refused was read: " + why)
    seg.no_block_sums = True
    assert seg.chunked(block(512, [first, last], False), 612, 0) == first + b"a" * 100


def selftest_runs():
    """Sections 3.6, 5.6 and 7 over histories made here, for the states no
    checked-in store is in."""
    SEED = 0x0123456789ABCDEF

    def run(start, keys, chained=False, named=0):
        """A run of one record a key, in one batch."""
        body = b"".join(struct.pack("<HH", len(k), 0x8000) + k.ljust(align4(4 + len(k)) - 4, b"\0")
                        + struct.pack("<HH", 1, 0x4001) + b"r\0\0\0" for k in keys)
        note = struct.pack("<QQQ", 0x5355504452554E34 if chained else 0x5355504452554E33, start, SEED)
        note += struct.pack("<Q", crc32c(note))
        mark = b"\0\0\0\0SUPE" + bytes(4) + struct.pack("<III", len(body), len(keys), named)
        mark = mark[:8] + struct.pack("<I", run_marker_crc(body, mark, SEED)) + mark[12:]
        return bytes(2048) + note + bytes(992) + note + bytes(4288 - 3104) + body + mark

    def log(wid, kind, batches):
        """A log of one page of batches [(first sequence, [(kind, key, value)])]."""
        out = b"SUPDBWL" + bytes([0x10 | kind]) + page_header(wid, 0, 0)
        for seq, ops in batches:
            b = b""
            for k, key, val in ops:
                body = struct.pack("<QB", seq, k) + bytes([len(key)]) + key + val
                b += struct.pack("<II", len(body), 0) + body
                seq += 1
            body = struct.pack("<QBI", seq, 2, crc32c(b) ^ wal_seed(wid))
            out += b + struct.pack("<II", 13, crc32c(body) ^ wal_seed(wid)) + body
        assert len(out) <= 4096
        return out

    class Seg:
        def __init__(self, kv):
            self.kv = kv

    def read(files, segs=(), covered=5):
        """The contents of a store of `files` whose slot names `segs`."""
        st = Store.__new__(Store)
        st.names = sorted(files)
        st.read = lambda nm: files[nm]
        st.slot = {"covered": covered}
        st.segs = [(nm, Seg(kv)) for nm, kv in segs]
        st.walk_runs()
        st.walk_logs()
        return st.contents(), st.log_reached

    def refused(why, files, segs=()):
        try:
            read(files, segs)
        except Bad as e:
            assert why in str(e), str(e)
            return
        raise AssertionError("a store that must be refused was read: " + why)

    WAL, RUN = "wal-00000001", "direct-00000007.tmp"
    A, B, ONE = b"ka", b"kb", {b"ka": [b"r"], b"kb": [b"r"]}
    seg = [("seg-00000007-0000000000000005.sup", [(A, [b"r"], False), (B, [b"r"], False)])]
    # A run between two batches, and what is written after it on top of it.
    after = log(1, 4, [(5, [(0, b"a", b"1")]), (9, [(1, A, b""), (0, B, b"2")])])
    want = {b"a": [b"1"], B: [b"r", b"2"]}
    assert read({WAL: after, RUN: run(7, [A, B])}) == (want, 12)
    # The same run named by its id, and by its range alone.
    assert read({WAL: after, RUN: run(7, [A, B])}, seg) == (want, 12)
    cov = "cov-%016d-%016d" % (7, 9)
    assert read({WAL: after, cov: A}, seg) == (want, 12)
    # A delete from before the run, of a key the run or its segment holds.
    before = log(1, 4, [(5, [(1, B, b"")])])
    assert read({WAL: before, RUN: run(7, [A, B])}) == (ONE, 9)
    assert read({WAL: before, RUN: run(7, [A, B])}, seg) == (ONE, 9)
    assert read({WAL: before, cov: A}, seg) == (ONE, 9)
    other = [("seg-00000009-0000000000000005.sup", seg[0][1])]
    # The same with the key behind its magic and CRC, and with no key, which
    # says nothing of a delete.
    note = b"SUPDBCOV" + struct.pack("<I", crc32c(A)) + A
    assert read({WAL: after, cov: note}, seg) == (want, 12)
    assert read({WAL: before, cov: note}, seg) == (ONE, 9)
    assert read({WAL: before, cov: b""}, seg) == ({A: [b"r"]}, 9)
    # A note whose CRC fails, one with no key behind its magic, one of a key no
    # named segment has: refused, unless a file of the run has every record.
    torn = note[:8] + b"\0" + note[9:]
    assert torn != note
    for bad in (torn, note[:12], note[:10], b"zz", note[:8] + struct.pack("<I", crc32c(b"zz")) + b"zz"):
        refused("no file of the run has its records", {WAL: before, cov: bad}, seg)
        refused("no file of the run has its records", {WAL: before, cov: bad, RUN: run(7, [A])}, other)
        assert read({WAL: before, cov: bad, RUN: run(7, [A, B])}, []) == (ONE, 9)
    assert read({WAL: before, cov: b"", RUN: run(7, [A, B])}, []) == (ONE, 9)
    # A run below what the slot covers holds nothing the segments do not.
    assert read({RUN: run(3, [A, B])}, other) == (ONE, 5)
    # And one whose range is noted, under a segment of another id.
    assert read({WAL: after, cov: A, RUN: run(7, [A, B])}, other) == (want, 12)
    # A run the history does not reach, whole, begun behind a sync, and with
    # a sync of its own said by its word and by its marker.
    assert read({RUN: run(8, [A])}) == ({}, 5)
    refused("everything before 8 was synced", {RUN: run(8, [A], chained=True)})
    refused("everything before 8 was synced", {RUN: run(8, [A], named=1)})
    word = struct.pack("<QQ", 0x5355504452555359, 8)
    word += struct.pack("<Q", crc32c(word))
    whole = run(8, [A])
    refused("everything before 8 was synced", {RUN: whole[:2560] + word + whole[2584:]})
    # A run it reaches and one it does not, with a sync's marker past where
    # the walk of the run stops.
    for start in (5, 8):
        whole = run(start, [A])
        refused("a durable commit is missing",
                {RUN: whole[:-1] + b"\1" + run(start, [A], named=99)[4288:]})
    # A run whose word says a sync covered a commit, and none reads.
    said = whole[:2560] + word + whole[2584:4288]
    refused("a sync covered one, and none reads", {RUN: said})
    # A run inside the log's frames, one too long for its gap, a gap no run fills.
    refused("inside the log's frames", {WAL: before, RUN: run(6, [A])})
    refused("more records than the gap", {WAL: after, RUN: run(7, [A, B, b"kc"])})
    refused("sequences jump from 7 to 9", {WAL: after})
    # The gap ends a log that says it may: the second file, and any after a run.
    first = log(0, 4, [(5, [(0, b"a", b"1")])])
    for kind in (5, 6):
        got = read({"wal-00000000": first, WAL: log(1, kind, [(9, [(0, b"b", b"2")])])})
        assert got == ({b"a": [b"1"]}, 7)
    # The files after the one that ended it are not walked.
    got = read({"wal-00000000": first, WAL: log(1, 5, [(9, [(0, b"b", b"2")])]),
                "wal-00000002": log(2, 4, [(7, [(0, b"c", b"3")])])})
    assert got == ({b"a": [b"1"]}, 7)
    refused("sequences jump", {WAL: log(1, 5, [(9, [(0, b"b", b"2")])])})
    assert read({WAL: log(1, 6, [(9, [(0, b"b", b"2")])])}) == ({}, 5)
    # A run with no note to read, which no sync is known to have covered, and one.
    bare = bytes(4096) + run(5, [A])[4096:]
    assert read({RUN: bare}) == ({}, 5)
    synced = bytes(4096) + run(5, [A], named=24)[4096:]
    refused("a marker names a sync", {RUN: synced})
    assert read({RUN: synced}, seg) == (ONE, 5)


# ---------------------------------------------------------------- section 2


def fitted_name(name):
    """Section 2.3: the directory's name for a manifest name over 200 bytes."""
    if len(name) <= 200:
        return name
    parts = name.split("-")
    head = "-".join(parts[:3])
    if len(head) > 64:
        head = name[:64]
    dot = name.rfind(".")
    ext = name[dot:] if dot >= 0 else ""
    if len(ext) > 8 or "-" in ext:
        ext = ""
    return head + "-=" + "%016x" % fnv_name(name.encode()) + ext


def number(name, prefix, suffix=""):
    """Section 2.1: the id in a log's or a run's name, or None where the name
    differs in any byte from what the grammar gives, and is not the store's."""
    if not (name.startswith(prefix) and name.endswith(suffix)):
        return None
    t = name[len(prefix):len(name) - len(suffix)]
    if not (t.isascii() and t.isdigit()) or t != "%08d" % int(t) or int(t) > M64:
        return None
    return int(t)


def parse_seg_name(name):
    """Section 2.1: (prefix, id, end) of a seg-/par-/pcs- name."""
    base = name[:-4] if name.endswith(".sup") else name
    f = base.split("-")
    need(f[0] in ("seg", "par", "pcs") and len(f) >= 3, "not a segment name: %s" % name)
    return f[0], int(f[1]), int(f[2])


def name_fits(name, keys):
    """Section 3.5 step 7: whether the keys lie in the range the name gives."""
    f = name[:-4].split("-")
    if f[0] == "seg" or not keys:
        return True
    lo, hi = bytes.fromhex(f[3]), bytes.fromhex(f[4])
    if hi and keys[-1] >= hi:
        return False
    return keys[0] >= lo or f[0] == "pcs" and (not hi or keys[-1] >= lo)


# ---------------------------------------------------------------- section 3


def parse_slot(d, what):
    """Section 3.1-3.3. Returns a dict, or raises Bad when the slot is torn."""
    need(len(d) >= 25, "%s: shorter than 25 bytes" % what)
    need(d[:9] in (b"SUPDBMAN\x04", b"SUPDBMAN\x03"), "%s: magic %r" % (what, d[:9]))
    wide = d[8] == 4  # section 11: version 3 writes each name whole
    seq, body_len, crc = struct.unpack_from("<QII", d, 9)
    need(25 + body_len <= len(d), "%s: body runs past the file" % what)
    body = d[25:25 + body_len]
    need(crc32c(d[9:17] + body) == crc, "%s: CRC fails" % what)
    covered, n = struct.unpack_from("<QI", body, 0)
    p = 12
    names = []
    prev = b""  # section 3.3: front coding carries across names, lo and hi alike

    def fence(p, prev):
        shared, rest_len = struct.unpack_from("<HI", body, p)
        p += 6
        need(shared <= len(prev), "%s: fence shares %d of %d bytes" % (what, shared, len(prev)))
        need(p + rest_len <= len(body), "%s: fence runs past the body" % what)
        f = prev[:shared] + body[p:p + rest_len]
        return f, p + rest_len

    for _ in range(0 if wide else n):
        ln = u16(body, p)
        name = body[p + 2:p + 2 + ln].decode("utf-8")
        p += 2 + ln
        names.append((name, bool(body[p] & 1)))
        p += 1
    for _ in range(n if wide else 0):
        k = body[p]
        p += 1
        kind = k & 0x7F
        pending = bool(k & 0x80)
        if kind == 0:
            ln = u32(body, p)
            p += 4
            names.append((body[p:p + ln].decode("utf-8"), pending))
            p += ln
        elif kind in (1, 2):
            sid, end = struct.unpack_from("<QQ", body, p)
            p += 16
            lo, p = fence(p, prev)
            prev = lo
            tag = body[p]
            p += 1
            need(tag in (0, 1), "%s: hi tag %d" % (what, tag))
            hi = b""
            if tag == 1:
                hi, p = fence(p, prev)
                prev = hi
            names.append(("%s-%08d-%016d-%s-%s.sup" % ("par" if kind == 1 else "pcs", sid, end,
                                                      lo.hex(), hi.hex()), pending))
        else:
            raise Bad("%s: name kind %d" % (what, kind))
    need(p + 16 <= len(body), "%s: body too short for its tail" % what)
    fmt, needs_log, checks = struct.unpack_from("<IQI", body, p)
    return {"seq": seq, "covered": covered, "names": names, "format": fmt,
            "needs_log": needs_log, "checks": checks, "table_at": 25 + body_len}


def parse_table(d, at, seq, what):
    """Section 3.4: the table of places. Returns (end, rows)."""
    need(len(d) >= at + 16, "%s: no table" % what)
    need(d[at:at + 8] in (b"SUPDBEX4", b"SUPDBEXT"), "%s: table magic %r" % (what, d[at:at + 8]))
    wide = d[at:at + 8] == b"SUPDBEX4"  # section 11: format 3's lengths are u16
    tlen, tcrc = struct.unpack_from("<II", d, at + 8)
    need(at + 16 + tlen <= len(d), "%s: table runs past the file" % what)
    tb = d[at + 16:at + 16 + tlen]
    need(crc32c(struct.pack("<Q", seq) + tb) == tcrc, "%s: table CRC fails" % what)
    end, count = struct.unpack_from("<QI", tb, 0)
    p = 12
    rows = []
    for _ in range(count):
        ln = u32(tb, p) if wide else u16(tb, p)
        p += 4 if wide else 2
        name = tb[p:p + ln].decode("utf-8")
        p += ln
        base, length, head_crc = struct.unpack_from("<QQI", tb, p)
        p += 20
        need(p <= len(tb), "%s: row runs past the table" % what)
        rows.append((name, base, length, head_crc))
    return end, rows


# ---------------------------------------------------------------- section 5


def wal_seed(i):
    return splitmix(i) & 0xFFFFFFFF


def page_header(wid, page, durable):
    """Section 5.2: the 16-byte page header."""
    c = crc32c(b"SUPG" + struct.pack("<QQQ", durable, wid, page)) ^ wal_seed(wid)
    return b"SUPG" + struct.pack("<QI", durable, c)


def walk_log_bytes(d, wid):
    """Sections 5.1-5.6 for one file. Returns (kind, batches, durables), where
    each batch is ([(seq, kind, key, value)], commit_seq) and durables lists
    the `durable` of every page header that verifies. An empty log's kind is
    None."""
    if len(d) == 0 or not any(d[:512]):
        return None, [], []  # section 5.6 steps 1-2
    if len(d) < 8:
        need(b"SUPDBWL".startswith(d), "log %d: short file that is not a prefix of the magic" % wid)
        return None, [], []
    need(d[:7] == b"SUPDBWL", "log %d: magic %r" % (wid, d[:7]))
    kb = d[7]
    need(kb in (0x14, 0x15, 0x16), "log %d: kind byte 0x%02x" % (wid, kb))
    seed = wal_seed(wid)
    durables = []
    # Section 5.2: the stream is the file with the headers removed.
    parts = [d[24:4096]]
    hdrs = [(0, d[8:24])]
    k = 1
    while 4096 * k < len(d):
        hdrs.append((k, d[4096 * k:4096 * k + 16]))
        parts.append(d[4096 * k + 16:4096 * (k + 1)])
        k += 1
    stream = b"".join(parts)
    for k, h in hdrs:
        if len(h) == 16 and h[:4] == b"SUPG":
            dur = u64(h, 4)
            if page_header(wid, k, dur) == h:
                durables.append(dur)
    batches = []
    pending = []
    pos = 0
    while pos + 8 <= len(stream):  # step 4
        ln, crc = struct.unpack_from("<II", stream, pos)
        if ln < 9 or pos + 8 + ln > len(stream):  # step 5
            break
        body = stream[pos + 8:pos + 8 + ln]
        seq = u64(body, 0)
        kind = body[8]
        if kind == 2 and ln == 13:  # step 6
            if crc32c(body) ^ seed != crc:
                break
            bstart = pending[0][0] if pending else pos
            if crc32c(stream[bstart:pos]) ^ seed != u32(body, 9):
                break
            recs = []
            for fpos, fcrc, fseq, fkind, fpay in pending:
                # Step 7: a malformed frame inside a batch that verifies fails the open.
                need(fcrc == 0, "log %d: record frame seq %d has crc %08x" % (wid, fseq, fcrc))
                klen, q = uvarint(fpay, 0)
                need(q + klen <= len(fpay), "log %d: key runs past its frame" % wid)
                key = fpay[q:q + klen]
                if fkind == 0:
                    recs.append((fseq, 0, key, fpay[q + klen:]))
                else:
                    need(q + klen == len(fpay), "log %d: delete with bytes after its key" % wid)
                    recs.append((fseq, 1, key, None))
            batches.append((recs, seq))
            pending = []
        elif kind in (0, 1):
            pending.append((pos, crc, seq, kind, body[9:]))  # step 7
        else:
            pass  # step 8: malformed, passed by len
        pos += 8 + ln
    return kb & 0xF, batches, durables  # step 9: `pending` never committed


# ---------------------------------------------------------------- section 6


def parse_record(region, off, end):
    """Section 6.6. Parse the record at `off` of the record region, no record
    reaching past `end`. Returns (length, key, values-or-extents, tomb, raw)
    where for a full-form record values is None and `exts` is returned in raw."""
    need(off + 4 <= end, "record at %d runs past the region" % off)
    klen, n = struct.unpack_from("<HH", region, off)
    E = align4(4 + klen)
    need(off + E <= end, "record at %d: key runs past the region" % off)
    key = bytes(region[off + 4:off + 4 + klen])
    need(not any(region[off + 4 + klen:off + E]), "record %s: key pad not zero" % hexk(key))
    if n == 0x8000:
        need(off + E + 4 <= end, "record %s runs past the region" % hexk(key))
        L, c = struct.unpack_from("<HH", region, off + E)
        length = E + 4 + align4(L)
        need(off + length <= end, "record %s runs past the region" % hexk(key))
        run = bytes(region[off + E + 4:off + E + 4 + L])
        need(not any(region[off + E + 4 + L:off + length]), "record %s: run pad not zero" % hexk(key))
        count = c & 0x3FFF
        fixed = bool(c & 0x4000)
        tomb = bool(c & 0x8000)
        need(count <= max(L, 1), "record %s: count %d > max(L, 1)" % (hexk(key), count))
        vals = split_run(run, count, fixed)
        return length, key, vals, tomb, None
    need(not n & 0x8000, "record %s: n = 0x%04x" % (hexk(key), n))
    need(off + E + 20 * n <= end, "record %s: extents run past the region" % hexk(key))
    exts = [struct.unpack_from("<IIIII", region, off + E + 20 * i) for i in range(n)]
    T = 0
    for b, o, ln, last, cnt in exts:
        if b == 0xFFFFFFFF:
            T = max(T, o + ln)
    length = E + 20 * n + align4(T)
    need(off + length <= end, "record %s runs past the region" % hexk(key))
    tail = bytes(region[off + E + 20 * n:off + length])
    tomb = any(cnt & 0x80000000 for _, _, _, _, cnt in exts)
    return length, key, None, tomb, (exts, tail)


def split_run(run, count, fixed):
    """Section 6.7: a run's values."""
    if fixed:
        need(count != 0 and len(run) % count == 0 and len(run) // count != 0,
             "FIXED run of %d bytes and count %d" % (len(run), count))
        w = len(run) // count
        return [run[i * w:(i + 1) * w] for i in range(count)]
    vals = []
    p = 0
    while p < len(run):
        ln, p = uvarint(run, p)
        need(p + ln <= len(run), "prefixed run: value runs past the run")
        vals.append(run[p:p + ln])
        p += ln
    need(len(vals) == count, "prefixed run holds %d values, count says %d" % (len(vals), count))
    return vals


def run_last(run, count, fixed):
    """Section 6.7: `last`, the offset in the run of the last value."""
    if count <= 1:
        return 0
    if fixed:
        return (count - 1) * (len(run) // count)
    p = 0
    lastp = 0
    while p < len(run):
        lastp = p
        ln, p = uvarint(run, p)
        p += ln
    return lastp


def file_chunk(flags):
    """Section 6.1, field 9: the chunk size a segment's superblock flags name,
    0 where they hold a bit or a size this document does not give."""
    k = flags >> 8
    if flags & 0xFE or not (k == 0 or 9 <= k <= 16 and k != 12):
        return 0
    return 1 << (k or 12)


class Segment:
    """A segment file (section 6), read and checked whole."""

    def __init__(self, data, name):
        self.d = d = data
        self.name = name
        need(len(d) >= 4096, "%s: shorter than 4096 bytes" % name)
        self.superblock()
        synced_word(d, name)
        self.extension_and_header()
        self.records()
        self.hash_table()
        self.fence()
        self.blocks()
        self.values()
        self.extension_check()

    # -- section 6.1
    def superblock(self):
        d, name = self.d, self.name
        good, other = [], None
        for at in (0, 512):
            f = struct.unpack_from("<16Q", d, at)
            magic, ck = struct.unpack_from("<QQ", d, at + 128)
            if magic in (0x5355504442000008, 0x5355504442000007) and fnv_super(d[at:at + 136]) == ck:
                good.append((f, magic, at))
            elif magic >> 16 == 0x535550444200 and fnv_super(d[at:at + 136]) == ck:
                other = magic & 0xffff
        if not good and other is not None:
            raise Bad("%s: a segment of format %d" % (name, other))
        need(good, "%s: no valid superblock slot" % name)
        f, magic, at = max(good, key=lambda g: (g[0][0], -g[2]))  # greater generation, A on a tie
        if len(good) == 2:
            need(d[0:144] == d[512:656], "%s: slot B differs from slot A" % name)
        self.sb = f
        self.sb_magic = magic
        (self.generation, _, self.timestamp, self.key_off, self.key_stored, key_unc,
         self.blk_off, self.blk_stored, blk_unc, flags, _, _, self.high_water,
         log_off, log_len, _) = f
        need(key_unc == self.key_stored, "%s: field 5 != field 4" % name)
        need(blk_unc == self.blk_stored, "%s: field 8 != field 7" % name)
        self.chunk = file_chunk(flags)
        if not self.chunk:
            raise Bad("%s: superblock flags 0x%x" % (name, flags))
        self.no_block_sums = bool(flags & 1)
        need(len(d) >= self.high_water, "%s: file shorter than high_water" % name)
        need(self.key_off + self.key_stored <= self.high_water, "%s: key section past high_water" % name)
        need(self.blk_off + self.blk_stored <= self.high_water, "%s: block table past high_water" % name)
        if log_len >= 4:
            need(d[log_off:log_off + 4] == bytes(4), "%s: log word not zero" % name)

    # -- sections 6.4, 6.10
    def extension_and_header(self):
        d, name = self.d, self.name
        ko = self.key_off
        self.ks = ks = d[ko:ko + self.key_stored]
        need(len(ks) >= 192, "%s: key section shorter than its header" % name)
        need(u32(ks, 0) == 0x58494653, "%s: key section magic" % name)
        ver = u32(ks, 4)
        need((ver, self.sb_magic) in ((4, 0x5355504442000008), (3, 0x5355504442000007)),
             "%s: section version %d with superblock magic %x" % (name, ver, self.sb_magic))
        self.version = ver
        h = struct.unpack_from("<23Q", ks, 8)
        (_, _, _, _, _, _, self.nkeys, self.hash_cap, self.hash_off, self.dir_off, self.recs_off,
         self.recs_len, self.recs_cap, _, self.fence_offs_off, self.fence_n, self.fence_stride,
         self.dir_cap, self.dir_state, self.crc_off, self.piece_shift, self.w0, self.w1) = h
        L = len(ks)
        hc = self.hash_cap
        need(hc != 0 and hc & (hc - 1) == 0, "%s: hash_cap %d" % (name, hc))
        need(self.nkeys <= hc, "%s: nkeys > hash_cap" % name)
        need(192 <= self.hash_off and self.hash_off + 8 * hc <= L, "%s: hash table out of section" % name)
        need(self.fence_stride != 0, "%s: fence_stride 0" % name)
        need(self.dir_cap == 0, "%s: double directory (section 6.13) not handled" % name)
        need(192 <= self.crc_off <= L, "%s: crc_off %d" % (name, self.crc_off))
        need(10 <= self.piece_shift <= 24, "%s: piece_shift %d" % (name, self.piece_shift))
        # Section 6.10: the checksum row. Pieces are cut on boundaries of the file.
        P = 1 << self.piece_shift
        base = ko
        pieces = []
        s = 0
        e = min(P - base % P, self.crc_off)
        while s < self.crc_off:
            pieces.append((s, e))
            s = e
            e = min(s + P, self.crc_off)
        nrow = (base % P + self.crc_off + P - 1) // P
        need(len(pieces) == nrow, "reader: piece count")
        row = ks[self.crc_off:self.crc_off + 4 * nrow]
        need(len(row) == 4 * nrow, "%s: checksum row runs past the section" % name)
        need(self.crc_off + 4 * nrow == L, "%s: key_stored %d != crc_off + row %d" % (name, L, self.crc_off + 4 * nrow))
        for i, (s, e) in enumerate(pieces):
            need(crc32c(ks[s:e]) == u32(row, 4 * i),
                 "%s: key section checksum fails on piece %d [%d, %d)" % (name, i, s, e))
        self.row_crc = crc32c(row)
        self.row_len = 4 * nrow
        self.seed = Seed(self.w0, self.w1)

    # -- sections 6.5, 6.6, 6.8
    def records(self):
        ks, name = self.ks, self.name
        ro = self.recs_off
        rend = ro + max(self.recs_cap, self.recs_len)
        need(rend <= len(ks), "%s: record region past the section" % name)
        region = ks[ro:rend]
        need(self.dir_off + 4 * self.nkeys <= len(ks), "%s: directory past the section" % name)
        self.dir = [u32(ks, self.dir_off + 4 * i) for i in range(self.nkeys)]
        self.recs = []  # (rel offset, length, key, vals-or-None, tomb, full)
        prev = None
        for i, rel in enumerate(self.dir):
            need(rel % 4 == 0, "%s: record %d not 4-aligned" % (name, i))
            ln, key, vals, tomb, full = parse_record(region, rel, len(region))
            if prev is not None:
                need(prev < key, "%s: keys out of order at rank %d" % (name, i))
            prev = key
            self.recs.append((rel, ln, key, vals, tomb, full))
        self.keys = [r[2] for r in self.recs]

    # -- section 6.9
    def hash_table(self):
        ks, name = self.ks, self.name
        hc = self.hash_cap
        slots = [u64(ks, self.hash_off + 8 * i) for i in range(hc)]
        used = sum(1 for v in slots if v)
        need(used == self.nkeys, "%s: %d hash slots used for %d keys" % (name, used, self.nkeys))
        for rel, _, key, _, _, _ in self.recs:
            if self.version == 4:
                h = self.seed.hash(key)
            else:
                h = fnv_super(key)  # section 11
            tag = ((h >> 56) | 1) & 0xFF
            s = h & (hc - 1)
            found = False
            for _ in range(hc):
                v = slots[s]
                need(v != 0, "%s: key %s not found through the hash table" % (name, hexk(key)))
                if v >> 56 == tag and v & 0x00FFFFFFFFFFFFFF == rel:
                    found = True
                    break
                s = (s + 1) & (hc - 1)
            need(found, "%s: key %s not found through the hash table" % (name, hexk(key)))

    # -- section 6.8
    def fence(self):
        ks, name = self.ks, self.name
        n = self.nkeys
        stride = self.fence_stride
        want_stride = 16
        while want_stride < max(-(-n // 16384), 16):
            want_stride *= 2
        need(stride == want_stride, "%s: fence_stride %d, want %d" % (name, stride, want_stride))
        need(self.fence_n == -(-n // stride), "%s: fence_n %d" % (name, self.fence_n))
        self.fence_end = self.fence_offs_off
        if self.fence_n == 0:
            return
        fo = self.fence_offs_off
        offs = [u32(ks, fo + 4 * i) for i in range(self.fence_n + 1)]
        blob = fo + 4 * (self.fence_n + 1)
        need(offs[0] == 0, "%s: fence offset 0 is %d" % (name, offs[0]))
        for i in range(self.fence_n):
            fk = ks[blob + offs[i]:blob + offs[i + 1]]
            need(fk == self.keys[i * stride], "%s: fence key %d is not the key of rank %d" % (name, i, i * stride))
        self.fence_end = blob + offs[-1]

    # -- sections 6.11, 6.12
    def blocks(self):
        d, name = self.d, self.name
        bo = self.blk_off
        need(bo % 8 == 0, "%s: blk_off not a multiple of 8" % name)
        need(d[bo:bo + 4] == b"SBLK", "%s: block table magic" % name)
        need(u32(d, bo + 4) == 32, "%s: block entry size %d" % (name, u32(d, bo + 4)))
        nb = u64(d, bo + 8)
        need(self.blk_stored == 16 + 96 * nb, "%s: blk_stored %d for %d blocks" % (name, self.blk_stored, nb))
        self.payloads = []
        self.entry_sums = 0
        for i in range(nb):
            e = bo + 16 + 32 * i
            off, stored, unc, cap, crc = struct.unpack_from("<QIIII", d, e)
            flags = d[e + 24]
            need(unc <= 255 * stored, "%s: block %d uncompressed > 255 * stored" % (name, i))
            raw = d[off:off + stored]
            need(len(raw) == stored, "%s: block %d runs past the file" % (name, i))
            need(not stored or off + stored <= self.key_off or off >= self.key_off + self.key_stored,
                 "%s: block %d lies over the key section" % (name, i))
            row = d[bo + 16 + 32 * nb + 64 * i:bo + 16 + 32 * nb + 64 * (i + 1)]
            need(not flags & 4 or not flags & 10, "%s: block %d flags 0x%02x" % (name, i, flags))
            if flags & 8 and not self.no_block_sums:
                need(u32(row, 0) == crc32c(d[e:e + 32]), "%s: block %d entry checksum fails" % (name, i))
                need(not any(row[4:]), "%s: block %d row past its entry's checksum not zero" % (name, i))
                self.entry_sums += 1
            if flags & 2:
                pay = self.chunked(raw, unc, i)
            else:
                if not self.no_block_sums:
                    need(crc32c(raw) == crc, "%s: block %d CRC fails" % (name, i))
                pay = raw if stored == unc else lz4_block(raw, unc)
                if flags & 4:
                    need(stored == unc, "%s: block %d has chunk checksums and is not plain" % (name, i))
                    nch = -(-stored // 4096)
                    for j in range(16):
                        w = u32(row, 4 * j)
                        if j < nch:
                            need(w == crc32c(raw[4096 * j:4096 * (j + 1)]),
                                 "%s: block %d chunk row word %d fails" % (name, i, j))
                        else:
                            need(w == 0, "%s: block %d chunk row word %d not zero" % (name, i, j))
            self.payloads.append(pay)

    def chunked(self, raw, unc, i):
        cs, n = struct.unpack_from("<II", raw, 0)
        need(cs == self.chunk and 1 <= n <= 1 << 20 and n == -(-unc // cs), "%s: block %d chunk header" % (self.name, i))
        start = [u32(raw, 8 + 4 * j) for j in range(n + 1)]
        crcs = [u32(raw, 8 + 4 * (n + 1) + 4 * j) for j in range(n)]
        at = 8 + 8 * n + 4
        out = []
        for j in range(n):
            need(start[j] <= start[j + 1], "%s: block %d chunk starts decrease" % (self.name, i))
            c = raw[at + start[j]:at + start[j + 1]]
            if not self.no_block_sums:
                need(crc32c(c) == crcs[j], "%s: block %d chunk %d CRC fails" % (self.name, i, j))
            dl = min((j + 1) * cs, unc) - j * cs
            out.append(c if len(c) == dl else lz4_block(c, dl))
        return b"".join(out)

    # -- sections 6.6, 6.7
    def values(self):
        """Resolve every record to (key, values, tomb)."""
        self.kv = []
        nb = len(self.payloads)
        for rel, ln, key, vals, tomb, full in self.recs:
            if vals is None:
                exts, tail = full
                vals = []
                for b, o, l, last, cnt in exts:
                    count = cnt & 0x3FFFFFFF
                    fixed = bool(cnt & 0x40000000)
                    if b == 0xFFFFFFFF:
                        run = tail[o:o + l]
                        need(len(run) == l, "%s: key %s inline extent past its tail" % (self.name, hexk(key)))
                    elif b == nb and l == 0:
                        run = b""  # section 6.11: the empty block
                    else:
                        need(b < nb, "%s: key %s names block %d of %d" % (self.name, hexk(key), b, nb))
                        run = self.payloads[b][o:o + l]
                        need(len(run) == l, "%s: key %s extent past its block" % (self.name, hexk(key)))
                    vs = split_run(run, count, fixed) if (count or l) else []
                    need(last == run_last(run, count, fixed),
                         "%s: key %s extent last %d, run says %d" % (self.name, hexk(key), last, run_last(run, count, fixed)))
                    vals += vs
            self.kv.append((key, vals, tomb))

    # -- section 6.2
    def extension_check(self):
        d, name = self.d, self.name
        ext = d[1024:1384]
        w = struct.unpack_from("<20Q", ext, 0)
        self.ext_ok = (w[0] == 0x5355504442535831 and w[1] == self.generation
                       and fnv_super(d[1024:1376]) == u64(d, 1376))
        if not self.ext_ok:
            return  # "no extension" is not an error
        ko = self.key_off
        need(ext[160:352] == self.ks[:192], "%s: extension's header copy differs" % name)
        if self.fence_n:
            nxt = [x for x in (self.hash_off, self.dir_off, self.recs_off, self.crc_off, len(self.ks))
                   if x > self.fence_offs_off]
            flen = min(nxt) - self.fence_offs_off
            fence = (ko + self.fence_offs_off, flen)
        else:
            fence = (ko, 0)
        want = [fence, (ko + self.dir_off, 4 * self.nkeys), (ko + self.hash_off, 8 * self.hash_cap),
                (ko + self.crc_off, self.row_len)]
        got = [(w[2], w[3]), (w[4], w[5]), (w[6], w[7]), (w[8], w[9])]
        need(got == want, "%s: extension spans %s, want %s" % (name, got, want))
        need(not any(w[10:18]) and w[19] == 0, "%s: extension reserve words not zero" % name)
        payload = sum(len(k) * len(vs) + sum(len(v) for v in vs) + (len(k) + 16 if tomb else 0)
                      for k, vs, tomb in self.kv)
        need(w[18] == payload, "%s: extension payload %d, the records sum to %d" % (name, w[18], payload))


# ---------------------------------------------------------------- section 6.3, 7


def parse_run_note(n):
    """Section 6.3: (kind, start, seed) of a run note, or None. The seed is
    None in the notes of section 11."""
    kind, start, seed, crc = struct.unpack_from("<QQQQ", n, 0)
    if kind in (0x5355504452554E31, 0x5355504452554E32) and seed == crc32c(n[:16]):
        return kind, start, None
    if kind not in (0x5355504452554E33, 0x5355504452554E34):
        return None
    if crc != crc32c(n[:24]):
        return None
    return kind, start, seed


def synced_word(d, name):
    """Section 6.3: whether a run's word that a sync of it returned stands at
    2560. It is written whole, for the run the note names."""
    w = d[2560:2584]
    if len(d) < 3104 or not any(w):
        return False
    kind, start, crc = struct.unpack("<QQQ", w)
    need(kind == 0x5355504452555359 and crc == crc32c(w[:16]), "%s: the word at 2560 does not hold" % name)
    for at in (2048, 3072):
        note = parse_run_note(d[at:at + 32])
        need(not note or note[1] == start, "%s: the word at 2560 is of another run" % name)
    return True


def run_marker_crc(batch, marker, seed):
    base = 0 if seed is None else crc32c(struct.pack("<Q", seed))
    if marker[4:8] == b"SUPD":  # section 11
        return crc32c(batch) ^ base
    return crc32c(batch + marker[12:24]) ^ base


def walk_run(d, name):
    """Sections 7.1-7.4. Returns (note, batches, commit, named), each batch a
    list of (key, value), `commit` where the last good marker ends and `named`
    the greatest place a marker past it names. With no valid note, None."""
    note = None
    for at in (2048, 3072):
        if len(d) >= at + 32:
            note = parse_run_note(d[at:at + 32])
            if note and (at == 2048 or note[2] is not None):
                break
            note = None
    synced_word(d, name)
    if note is None:
        return None
    _, start, seed = note
    BASE = 4288
    p = BASE
    bstart = BASE
    count = 0
    batch = []
    batches = []
    commit = BASE
    n = len(d)
    while p + 4 <= n:
        klen, nn = struct.unpack_from("<HH", d, p)
        if klen == 0 and nn == 0:
            if not (p + 24 <= n and d[p + 4:p + 8] in (b"SUPE", b"SUPD")
                    and u32(d, p + 12) == p - bstart
                    and (u32(d, p + 16) if d[p + 7:p + 8] == b"E" else u64(d, p + 16)) == count
                    and run_marker_crc(d[bstart:p], d[p:p + 24], seed) == u32(d, p + 8)):
                break
            p += 24
            commit = p
            bstart = p
            batches.append(batch)
            batch = []
            continue
        try:
            ln, key, vals, tomb, full = parse_record(d, p, n)
        except Bad:
            break
        if vals is None or tomb or len(vals) != 1:
            break
        batch.append((key, vals[0]))
        count += 1
        p += ln
    # Section 7.4: search past the end for a marker a returned sync named.
    named = 0
    if commit < n:
        for q in range(commit, n - 23):
            if d[q:q + 8] != b"\0\0\0\0SUPE":
                continue
            ln = u32(d, q + 12)
            if ln > q - BASE:
                continue
            if run_marker_crc(d[q - ln:q], d[q:q + 24], seed) == u32(d, q + 8):
                named = max(named, BASE + u32(d, q + 20))
    return note, batches, commit, named


def run_range_key(d):
    """Section 7.7: the key a `cov-` file holds, empty where it holds none and
    None where its CRC fails."""
    if d[:8] != b"SUPDBCOV":
        return d
    key = d[12:]
    return key if key and u32(d, 8) == crc32c(key) else None


def run_names_a_sync(d, seed, name):
    """Section 7.5: whether the run says a sync of it returned, by its word or
    by any marker that holds in its file."""
    if synced_word(d, name):
        return True
    if seed is None:
        return noteless_names_a_sync(d)
    for q in range(4288, len(d) - 23):
        if d[q:q + 8] == b"\0\0\0\0SUPE" and u32(d, q + 12) <= q - 4288 and u32(d, q + 20):
            if run_marker_crc(d[q - u32(d, q + 12):q], d[q:q + 24], seed) == u32(d, q + 8):
                return True
    return False


def noteless_names_a_sync(d):
    """Section 7.3 step 1: whether a marker of a run with no valid note names
    a sync. With no seed a marker is known by its length and count alone."""
    p = bstart = 4288
    count = 0
    while p + 4 <= len(d):
        if d[p:p + 4] == b"\0\0\0\0":
            if p + 24 > len(d) or d[p + 4:p + 8] != b"SUPE":
                return False
            if u32(d, p + 12) != p - bstart or u32(d, p + 16) != count:
                return False
            if u32(d, p + 20):
                return True
            p += 24
            bstart = p
            continue
        try:
            p += parse_record(d, p, len(d))[0]
        except Bad:
            return False
        count += 1
    return False


# ---------------------------------------------------------------- section 8


def ord_head(key, pfx):
    tail = key[min(pfx, len(key)):]
    return int.from_bytes(tail[:8].ljust(8, b"\0"), "big")


def check_ord(o, seg, what):
    """Section 8: the ordered index against its segment."""
    need(len(o) >= 68, "%s: too short" % what)
    need(o[:8] == b"SUPDORD2", "%s: magic %r" % (what, o[:8]))
    n, pfx, heads_at, uniform, facts_at, facts_len, source = struct.unpack_from("<7Q", o, 8)
    need(crc32c(o[:-4]) == u32(o, len(o) - 4), "%s: CRC fails" % what)
    need(n == seg.nkeys, "%s: n %d, segment holds %d" % (what, n, seg.nkeys))
    need(heads_at == 64, "%s: heads_at %d" % (what, heads_at))
    # Bit 32: bound. Bit 33: synced before it had its name, which a store of
    # an older release does not say.
    need(source & ~(1 << 33) == (1 << 32) | seg.row_crc,
         "%s: source %x, segment row CRC %08x" % (what, source, seg.row_crc))
    keys = seg.keys
    if n:
        a, b = keys[0], keys[-1]
        cp = 0
        while cp < min(len(a), len(b)) and a[cp] == b[cp]:
            cp += 1
        need(pfx == cp, "%s: pfx %d, want %d" % (what, pfx, cp))
    else:
        need(pfx == 0, "%s: pfx %d with no keys" % (what, pfx))
    lens = set(len(k) for k in keys)
    want_u = 0
    if len(lens) == 1 and list(lens)[0] <= pfx + 8:
        want_u = list(lens)[0] + 1
    need(uniform == want_u, "%s: uniform %d, want %d" % (what, uniform, want_u))
    for i, k in enumerate(keys):
        need(struct.unpack_from(">Q", o, 64 + 8 * i)[0] == ord_head(k, pfx), "%s: head of rank %d" % (what, i))
    if facts_at == 0 and facts_len == 0:
        need(len(o) == 64 + 8 * n + 4, "%s: length %d with no facts" % (what, len(o)))
        return False
    need(facts_at == 64 + 8 * n and facts_at + facts_len == len(o) - 4, "%s: facts span" % what)
    f = o[facts_at:facts_at + facts_len]
    sig, blocks, flags, row = struct.unpack_from("<4Q", f, 0)
    need(sig == 2, "%s: facts sig %d" % (what, sig))
    need(blocks == max(1, -(-10 * n // 512)), "%s: facts blocks %d" % (what, blocks))
    want_flags = (1 if any(t for _, _, t in seg.kv) else 0) | (2 if any(not v for _, v, _ in seg.kv) else 0)
    need(flags & 3 == want_flags, "%s: facts flags %d, segment says %d" % (what, flags & 3, want_flags))
    bare = sum(1 for _, v, _ in seg.kv if not v)
    need(flags >> 2 == bare, "%s: facts count %d records with no value, the segment %d" % (what, flags >> 2, bare))
    need(row == seg.row_crc, "%s: facts row" % what)
    need(len(f) == 32 + 64 * blocks + 4, "%s: facts length %d" % (what, len(f)))
    need(crc32c(f[:-4]) == u32(f, len(f) - 4), "%s: facts CRC fails" % what)
    bloom_check(f[32:32 + 64 * blocks], blocks, seg.seed, keys, what)
    return True


# ---------------------------------------------------------------- section 9


def bind32(sid, send, nkeys, row_crc):
    return crc32c(struct.pack("<QQQI", sid, send, nkeys, row_crc))


def stride_page_crc(page, b32, p):
    return crc32c(page) ^ b32 ^ ((p * 0x9E3779B9) & 0xFFFFFFFF)


def check_identity(t, at, seg, sid, send, what, order):
    """Section 9.1: the trailer's copy of the segment's identity."""
    want = {"seg_id": sid, "seg_end": send, "nkeys": seg.nkeys, "recs_len": seg.recs_len,
            "crc_off": seg.crc_off, "key_off": seg.key_off, "hash_cap": seg.hash_cap,
            "file_len": len(seg.d), "timestamp": seg.timestamp, "generation": seg.generation,
            "row_crc": seg.row_crc, "rec_version": 3, "rec_magic": 0x5355504442000007}
    for field, off, size in order:
        v = int.from_bytes(t[at + off:at + off + size], "little")
        need(v == want[field], "%s: trailer %s = %d, segment says %d" % (what, field, v, want[field]))


def record_image(seg, rank):
    rel, ln = seg.recs[rank][0], seg.recs[rank][1]
    return seg.ks[seg.recs_off + rel:seg.recs_off + rel + ln]


def check_zpg(z, seg, sid, send, what):
    """Section 9: the form file against its segment. Returns its form."""
    need(len(z) >= 4096 and len(z) % 4096 == 0, "%s: length %d" % (what, len(z)))
    t = z[-4096:]
    need(crc32c(t[:4092]) == u32(t, 4092), "%s: trailer CRC fails" % what)
    need(u32(t, 12) == 4096, "%s: page size %d" % (what, u32(t, 12)))
    b32 = bind32(sid, send, seg.nkeys, seg.row_crc)
    if t[:8] == b"SUPDZPG2":
        check_zpg_block(z, t, seg, sid, send, b32, what)
        return "block"
    if t[:8] == b"SUPDZST1":
        check_zpg_stride(z, t, seg, sid, send, b32, what)
        return "stride"
    raise Bad("%s: trailer magic %r" % (what, t[:8]))


def check_zpg_block(z, t, seg, sid, send, b32, what):
    """Section 9.2."""
    need(u32(t, 8) == 2, "%s: block form version %d" % (what, u32(t, 8)))
    (P, E, nkeys, res_off, res_len, keys_len, filter_off, filter_blocks) = struct.unpack_from("<8Q", t, 16)
    res_crc, flags = struct.unpack_from("<II", t, 80)
    need(nkeys == seg.nkeys, "%s: nkeys %d" % (what, nkeys))
    check_identity(t, 0, seg, sid, send, what, [
        ("recs_len", 96, 8), ("crc_off", 104, 8), ("key_off", 112, 8), ("hash_cap", 120, 8),
        ("file_len", 128, 8), ("timestamp", 136, 8), ("generation", 144, 8), ("row_crc", 152, 4),
        ("rec_version", 156, 4), ("rec_magic", 160, 8), ("seg_id", 176, 8), ("seg_end", 184, 8)])
    need(u32(t, 168) == 4072 and u32(t, 172) == 256, "%s: page_cap/max_count" % what)
    need(u32(t, 192) == b32, "%s: bind32 %08x, want %08x" % (what, u32(t, 192), b32))
    need(u32(t, 196) == 4 and u64(t, 200) == 2 and u32(t, 208) == 10, "%s: Bloom parameters" % what)
    need(not any(t[212:4092]), "%s: trailer 212..4092 not zero" % what)
    need(flags == 1, "%s: trailer flags %d" % (what, flags))
    need(res_off == 4096 * P, "%s: res_off" % what)
    need(len(z) == res_off + align4096(res_len) + 4096, "%s: length vs res_len" % what)
    res = z[res_off:res_off + res_len]
    need(crc32c(res) == res_crc, "%s: res_crc fails" % what)
    need(not any(z[res_off + res_len:len(z) - 4096]), "%s: resident pad not zero" % what)
    first = [u32(res, 4 * i) for i in range(E)]
    pages = [u32(res, 4 * E + 4 * i) for i in range(E)]
    koffs = [u32(res, 8 * E + 4 * i) for i in range(E + 1)]
    kb = 12 * E + 4
    need(koffs[0] == 0 and koffs[-1] == keys_len, "%s: key offsets" % what)
    need(filter_off == align8(kb + keys_len), "%s: filter_off" % what)
    need(not any(res[kb + keys_len:filter_off]), "%s: pad before the filter" % what)
    need(filter_blocks == max(1, -(-10 * nkeys // 512)), "%s: filter_blocks" % what)
    need(res_len == filter_off + 64 * filter_blocks, "%s: res_len %d" % (what, res_len))
    bloom_check(res[filter_off:filter_off + 64 * filter_blocks], filter_blocks, seg.seed, seg.keys, what)
    need(E == 0 or first[0] == 0, "%s: first_rank[0]" % what)
    npage = 0
    lastp = -1
    total_ulen = 0
    for i in range(E):
        lo = first[i]
        hi = first[i + 1] if i + 1 < E else nkeys
        need(lo < hi, "%s: ranks do not increase at entry %d" % (what, i))
        ek = res[kb + koffs[i]:kb + koffs[i + 1]]
        need(ek == seg.keys[lo], "%s: entry %d key is not rank %d's" % (what, i, lo))
        if pages[i] == 0xFFFFFFFF:
            need(hi - lo == 1, "%s: ZNOPAGE entry %d covers %d records" % (what, i, hi - lo))
            continue
        need(pages[i] > lastp, "%s: page numbers do not increase" % what)
        lastp = pages[i]
        npage += 1
        pg = z[4096 * pages[i]:4096 * (pages[i] + 1)]
        total_ulen += check_zpg_page(pg, seg, lo, hi, b32, "%s page %d" % (what, pages[i]))
    need(npage == P, "%s: %d page entries for %d pages" % (what, npage, P))
    need(u64(t, 88) == total_ulen, "%s: total_ulen %d, groups sum %d" % (what, u64(t, 88), total_ulen))


def check_zpg_page(pg, seg, lo, hi, b32, what):
    """Section 9.2, a page: each group's decoded bytes must be the segment's
    record images of its ranks, byte for byte."""
    need(crc32c(pg[4:]) ^ b32 == u32(pg, 0), "%s: CRC fails" % what)
    need(pg[4:8] == b"ZPG2", "%s: tag" % what)
    fr, count, stored, ulen, used, groups, z23 = struct.unpack_from("<IHHIHBB", pg, 8)
    need(fr == lo and count == hi - lo, "%s: first_rank %d count %d, entry says %d %d" % (what, fr, count, lo, hi - lo))
    need(1 <= count <= 256 and 1 <= groups <= 16 and z23 == 0, "%s: header" % what)
    need(stored >> groups == 0, "%s: stored bits past groups" % what)
    need(ulen and ulen % 4 == 0 and used <= 4072, "%s: ulen/used" % what)
    dirs = [struct.unpack_from("<HHHH", pg, 24 + 8 * j) for j in range(groups)]
    p = 24 + 8 * groups
    covered = bytearray(24 + 8 * groups)  # bytes named so far; the rest must be zero
    gkeys = [None]
    for j in range(1, groups):
        kl = u16(pg, p)
        gkeys.append(pg[p + 2:p + 2 + kl])
        p += 2 + kl
    named = [(0, p)]
    out_sum = 0
    expect_coff = align4(p)
    for j, (gfirst, coff, clen, ulen4) in enumerate(dirs):
        need(coff == expect_coff, "%s: group %d payload at %d, want %d" % (what, j, coff, expect_coff))
        need(clen > 0, "%s: group %d clen 0" % (what, j))
        g_lo = gfirst
        g_hi = dirs[j + 1][0] if j + 1 < groups else count
        need((j == 0 and gfirst == 0) or (j > 0 and gfirst > dirs[j - 1][0]), "%s: group firsts" % what)
        if j > 0:
            need(gkeys[j] == seg.keys[lo + gfirst], "%s: group %d key" % (what, j))
        glen = (ulen4 & 0x7FFF) * 4
        pay = pg[coff:coff + clen]
        if stored >> j & 1:
            need(clen == glen, "%s: stored group %d clen != decoded" % (what, j))
            dec = pay
        elif ulen4 & 0x8000:
            dec = record_decode(pay, g_hi - g_lo, glen, what)
        else:
            dec = lz4_block(pay, glen)
        want = b"".join(record_image(seg, lo + r) for r in range(g_lo, g_hi))
        need(dec == want, "%s: group %d's records differ from the segment's" % (what, j))
        out_sum += glen
        named.append((coff, coff + clen))
        expect_coff = align4(coff + clen)
    need(out_sum == ulen, "%s: ulen %d, groups sum %d" % (what, ulen, out_sum))
    need(named[-1][1] == 24 + used, "%s: used %d, last payload ends %d" % (what, used, named[-1][1]))
    mask = bytearray(4096)
    for a, b in named:
        mask[a:b] = b"\1" * (b - a)
    need(not any(pg[i] for i in range(4096) if not mask[i]), "%s: unnamed bytes not zero" % what)
    return ulen


def record_decode(pay, count, glen, what):
    """Section 9.2, a record-coded group."""
    offs = [u16(pay, 2 * i) for i in range(count)]
    out = bytearray()
    head0 = None
    tail0 = None
    for i in range(count):
        p = offs[i]
        plen, p = uvarint(pay, p, 5)
        slen, p = uvarint(pay, p, 5)
        suf = pay[p:p + slen]
        p += slen
        ulen_i, p = uvarint(pay, p, 5)
        clen_i, p = uvarint(pay, p, 5)
        tail = pay[p:p + clen_i]
        head = (head0[:plen] if head0 else b"") + suf
        if i == 0:
            head0 = head
        img_head = head.ljust(align4(len(head)), b"\0")
        rest = ulen_i - len(img_head)
        if clen_i == rest:
            raw = tail
        else:
            raw = lz4_block(tail, rest, tail0)
        if i == 0:
            tail0 = raw
        out += img_head + raw
    need(len(out) == glen, "%s: record-coded group decodes to %d bytes, want %d" % (what, len(out), glen))
    return bytes(out)


def render(num, codec, D):
    if codec == 1:
        s = str(num).encode()
        need(len(s) <= D, "render: number too wide")
        return s.rjust(D, b"0")
    if codec == 2:
        return num.to_bytes(8, "big")[8 - D:]
    if codec in (3, 4):
        s = ("%x" if codec == 3 else "%X") % num
        need(len(s) <= D, "render: number too wide")
        return s.encode().rjust(D, b"0")
    raise Bad("stride codec %d" % codec)


def check_zpg_stride(z, t, seg, sid, send, b32, what):
    """Section 9.3."""
    ver = u32(t, 8)
    need(ver in (1, 2), "%s: stride version %d" % (what, ver))
    codec, D, L, P = t[16], t[17], t[18], t[19]
    W, base, V, res_off, res_len = struct.unpack_from("<IQQQQ", t, 20)
    res_crc, tb32 = struct.unpack_from("<II", t, 56)
    check_identity(t, 64, seg, sid, send, what, [
        ("seg_id", 0, 8), ("seg_end", 8, 8), ("nkeys", 16, 8), ("recs_len", 24, 8), ("crc_off", 32, 8),
        ("key_off", 40, 8), ("hash_cap", 48, 8), ("file_len", 56, 8), ("timestamp", 64, 8),
        ("generation", 72, 8), ("row_crc", 80, 4), ("rec_version", 84, 4), ("rec_magic", 88, 8)])
    need(tb32 == b32, "%s: bind32" % what)
    need(L == P + D and 1 <= L <= 64 and 1 <= W <= 4096, "%s: L/P/D/W" % what)
    prefix = t[160:160 + P]
    need(not any(t[160 + P:224]), "%s: prefix room not zero" % what)
    n = seg.nkeys
    need(V == -(-n * W // 4096), "%s: V %d" % (what, V))
    K = u64(t, 224) if ver == 2 else 0
    if ver == 2:
        need(K == -(-8 * n // 4096), "%s: K" % what)
        need(u32(t, 244) == 64 and u32(t, 240) <= -(-n // 64), "%s: sample/eps" % what)
        need(not any(t[248:4092]), "%s: trailer 248..4092 not zero" % what)
        need(res_len == align8(4 * (V + K)) + 8 * -(-n // 64), "%s: res_len" % what)
    else:
        need(not any(t[224:4092]), "%s: trailer 224..4092 not zero" % what)
        need(res_len == 4 * V, "%s: res_len" % what)
    need(res_off == 4096 * (V + K), "%s: res_off" % what)
    res = z[res_off:res_off + res_len]
    need(crc32c(res) ^ b32 == res_crc, "%s: res_crc fails" % what)
    need(not any(z[res_off + res_len:align4096(res_off + res_len)]), "%s: resident pad not zero" % what)
    need(len(z) == align4096(res_off + res_len) + 4096, "%s: length" % what)
    for p in range(V + K):
        need(stride_page_crc(z[4096 * p:4096 * (p + 1)], b32, p) == u32(res, 4 * p),
             "%s: page %d CRC fails" % (what, p))
    nums = []
    if ver == 2:
        nums = [u64(z, 4096 * V + 8 * r) for r in range(n)]
        for i in range(0, n, 64):
            need(u64(res, align8(4 * (V + K)) + 8 * (i // 64)) == nums[i], "%s: sample %d" % (what, i))
        need(n == 0 or u64(t, 232) == nums[-1], "%s: last" % what)
        need(all(a < b for a, b in zip(nums, nums[1:])), "%s: numbers do not increase" % what)
    for r, (key, vals, tomb) in enumerate(seg.kv):
        num = base + r if ver == 1 else nums[r]
        need(key == prefix + render(num, codec, D), "%s: rank %d key %s" % (what, r, hexk(key)))
        need(not tomb and len(vals) == 1, "%s: rank %d is not one value" % (what, r))
        need(z[r * W:(r + 1) * W] == vals[0], "%s: rank %d value differs" % (what, r))


# ---------------------------------------------------------------- the store


class Store:
    def __init__(self, sdir):
        self.dir = sdir
        self.notes = []  # what the reader saw, for -v
        if not os.path.isdir(sdir):
            raise CannotRun("no store directory %s" % sdir)
        self.names = sorted(os.listdir(sdir))

    def read(self, name):
        with open(os.path.join(self.dir, name), "rb") as f:
            return f.read()

    # -- section 3.5
    def take_slot(self):
        valid = []
        torn = []
        for idx, nm in enumerate(("manifest", "manifest.alt")):
            if nm not in self.names:
                continue
            d = self.read(nm)
            if not d:
                continue
            if d[:8] == b"SUPDBMAN" and len(d) > 8 and d[8] > 4:
                raise Bad("%s: a newer release's slot" % nm)
            try:
                s = parse_slot(d, nm)
            except Bad as e:
                torn.append(str(e))
                continue
            s["file"] = nm
            s["idx"] = idx
            s["raw"] = d
            need(s["format"] in (2, 3, 4, 5), "%s: format %d" % (nm, s["format"]))
            if s["format"] in (3, 5):
                try:
                    s["table"] = parse_table(d, s["table_at"], s["seq"], nm)
                except Bad as e:
                    torn.append(str(e))
                    continue
            valid.append(s)
        if not valid:
            raise Bad("no valid slot: %s" % ("; ".join(torn) or "no slot at all"))
        valid.sort(key=lambda s: (-s["seq"], s["idx"]))
        if any(p for _, p in valid[0]["names"]):
            raise Bad("%s: the newest slot has a pending name" % valid[0]["file"])
        return valid[0]

    def file_of(self, s, name):
        """A file named by the slot: a directory file in format 4, an extent of
        store.one in format 5 (section 4), where one with no row, which began
        as a run, is a directory file (section 3.4)."""
        if s["format"] in (3, 5) and name in self.rows:
            row = self.rows[name]
            return self.one[row[0]:row[0] + row[1]]
        return self.read(fitted_name(name))

    def open(self):
        s = self.slot = self.take_slot()
        self.format = s["format"]
        self.one_file = self.format in (3, 5)
        if self.one_file:
            need("store.one" in self.names, "one file with no store.one")
            self.one = self.read("store.one")
            one = self.one
            need(one[:8] == b"SUPDBONE" and u32(one, 12) == crc32c(one[:12]), "store.one: header")  # section 4
            _, rows = s["table"]
            self.rows = {}
            spans = {}
            for nm, base, ln, hc in rows:
                need(base % 4096 == 0 and base >= 1 << 20, "table: %s base %d" % (nm, base))
                need(base + ln <= len(one), "table: %s past end" % nm)
                if base in spans:
                    need(spans[base] == ln, "table: rows share base %d with lengths %d and %d" % (base, spans[base], ln))
                spans[base] = ln
                self.rows[nm] = (base, ln, hc)
            # Extents do not overlap except rows that share a base.
            sp = sorted(spans.items())
            for (b1, l1), (b2, _) in zip(sp, sp[1:]):
                need(b1 + l1 <= b2, "table: extents at %d and %d overlap" % (b1, b2))
            # Section 3.4: row order = each manifest name, then each name's ord- and zpg-.
            order = [nm for nm, *_ in rows]
            want = [nm for nm, _ in s["names"] if nm in self.rows]
            for nm, _ in s["names"]:
                _, sid, send = parse_seg_name(nm)
                for extra in ("ord-%08d-%016d.oidx" % (sid, send), "zpg-%08d-%016d.zpg" % (sid, send)):
                    if extra in self.rows:
                        want.append(extra)
            need(order == want, "table: row order %s, want %s" % (order, want))
            self.table_rows = rows
        # Section 3.5 step 6.
        logs = [i for i in (number(n, "wal-") for n in self.names) if i is not None]
        if s["needs_log"] or self.format >= 4 and any(logs):
            need(s["needs_log"] in logs, "wal-%08d is missing" % s["needs_log"])
        need(logs or not s["checks"] & 2, "the slot says a log stands, and there is no log file")
        # Section 3.5 step 7.
        self.segs = []
        for nm, _ in s["names"]:
            if self.one_file and nm in self.rows:
                base, ln, hc = self.rows[nm]
                need(crc32c(self.one[base:base + min(ln, 4096)]) == hc, "%s: head_crc fails" % nm)
            else:
                need(fitted_name(nm) in self.names, "%s is not in the directory%s" % (
                    nm, " and has no row" if self.one_file else ""))
            seg = Segment(self.file_of(s, nm), nm)
            need(name_fits(nm, seg.keys), "%s holds keys outside the range its name gives" % nm)
            self.segs.append((nm, seg))
        # Section 3.2: MANIFEST_CLEAN says no named partition (par-) holds a
        # record with no value. Pieces (pcs-) may; the fixtures' do.
        if s["checks"] & 1:
            for nm, seg in self.segs:
                if nm.startswith("par-"):
                    need(all(v for _, v, _ in seg.kv), "%s holds a record with no value under MANIFEST_CLEAN" % nm)
        if self.one_file:
            for nm, base, ln, hc in self.table_rows:
                if nm.startswith(("ord-", "zpg-")):
                    first = crc32c(self.one[base:base + min(ln, 4096)])
                    self.notes.append("%s head_crc %08x, CRC of first page %08x%s" % (
                        nm, hc, first, " (residue)" if hc == 0x48674BC7 else ""))
                    need(hc == first, "%s: head_crc %08x is not the CRC of its first page %08x" % (nm, hc, first))

    def side_file(self, name):
        if self.one_file:
            if name not in self.rows:
                return None
            b, l, _ = self.rows[name]
            return self.one[b:b + l]
        if name in self.names:
            return self.read(name)
        return None

    # -- sections 8, 9
    def check_sidecars(self):
        self.ords = self.zpgs = 0
        old = self.format in (2, 3)  # section 11: older side files are set aside
        for nm, seg in self.segs:
            _, sid, send = parse_seg_name(nm)
            o = self.side_file("ord-%08d-%016d.oidx" % (sid, send))
            if o is not None and not (old and o[:8] == b"SUPDORD1"):
                check_ord(o, seg, "ord of " + nm)
                self.ords += 1
            z = self.side_file("zpg-%08d-%016d.zpg" % (sid, send))
            if z is not None and not (old and z[-4096:][:7] == b"SUPDZPG" and (
                    z[-4096:][:8] != b"SUPDZPG2" or u32(z[-4096:], 8) == 1)):
                form = check_zpg(z, seg, sid, send, "zpg of " + nm)
                self.zpgs += 1
                self.notes.append("zpg %08d: %s form" % (sid, form))

    # -- section 7
    def range_held(self, nm, a, b):
        """Section 7.7: whether the named segments hold the run of `nm`'s
        range. False where the run's own file is to be taken again."""
        runs = [d for n in self.names if number(n, "direct-", ".tmp") is not None
                for d in [self.read(n)] if d]
        again = [w for w in (walk_run(d, nm) for d in runs) if w and w[0][1] == a]
        key = run_range_key(self.read(nm))
        if key == b"" and not again:
            return True
        if key and any(k == key for _, seg in self.segs for k, _, _ in seg.kv):
            return True
        need(any(sum(map(len, w[1])) >= b - a for w in again),
             "%s: %s, and no file of the run has its records" % (
                 nm, "a damaged note" if key is None else "its key is in no named segment"))
        return False

    def walk_runs(self):
        """Sorts the runs by section 3.6: `runs` holds the ones the walk may
        take, by start, and `held` the ranges [a, b) whose records the named
        segments have, each with the run's first key or None."""
        covered = self.slot["covered"]
        live = {parse_seg_name(nm)[1] for nm, _ in self.segs}
        self.runs = {}
        self.held = []
        self.run_lines = []
        for nm in self.names:
            if nm.startswith("cov-"):
                a, b = (int(x) for x in nm[4:].split("-"))
                if b > covered and self.range_held(nm, a, b):
                    self.held.append((a, b, run_range_key(self.read(nm)) or None))
        noted = [(a, b) for a, b, _ in self.held]
        for nm in self.names:
            rid = number(nm, "direct-", ".tmp")
            if rid is None:
                continue
            d = self.read(nm)
            if not d:
                continue  # the next run's spare
            walked = walk_run(d, nm)
            if walked is None:  # section 7.3 step 1
                need(rid in live or not synced_word(d, nm), "%s: no valid run note, and a sync had covered it" % nm)
                need(rid in live or not noteless_names_a_sync(d),
                     "%s: no valid note, and a marker names a sync" % nm)
                self.run_lines.append("run %s: no note, passed over" % nm)
                continue
            note, batches, commit, named = walked
            kind, start, seed = note
            recs = [r for b in batches for r in b]
            end = start + len(recs)
            what = "in the named segments"
            if not (start < covered or any(a <= start < b for a, b in noted)):
                need(named <= commit, "%s: a durable commit is missing (named %d past commit %d)" % (nm, named, commit))
                need(recs or not synced_word(d, nm), "%s: a durable commit is missing: a sync covered one, and none reads" % nm)
                if rid in live:
                    what = "in the named segments, by its id"
                    self.held.append((start, end, recs[0][0] if recs else None))
                else:
                    what = "taken where the walk reaches it"
                    need(start not in self.runs, "two runs start at sequence %d" % start)
                    self.runs[start] = {"name": nm, "recs": recs,
                                        "chained": kind in (0x5355504452554E32, 0x5355504452554E34)
                                        or run_names_a_sync(d, seed, nm)}
            self.run_lines.append("run %s: start %d, %d batches, commit at %d of %d, %s" % (
                nm, start, len(batches), commit, len(d), what))

    def fill(self, at, upto):
        """Section 5.6, "Filling a gap": the sequence the runs and noted ranges
        from `at` reach, short of `upto`; None for no bound."""
        while upto is None or at < upto:
            b = [b for a, b, _ in self.held if a == at and b > a and (upto is None or b <= upto)]
            if b:
                at = b[0]
                continue
            run = self.runs.get(at)
            if run is None:
                break
            if not run["recs"]:
                break
            end = at + len(run["recs"])
            need(upto is None or end <= upto, "%s holds more records than the gap leaves numbers" % run["name"])
            self.taken.append((at, run["recs"]))
            del self.runs[at]
            at = end
        return at

    # -- section 5
    def walk_logs(self):
        covered = self.slot["covered"]
        ids = sorted(i for i in (number(n, "wal-") for n in self.names) if i is not None)
        self.log_batches = []  # (records, commit seq), every record with seq >= covered
        self.taken = []  # (start, records) of each run the walk took
        self.durables = []
        at = covered
        ended = False
        for i, wid in enumerate(ids):
            kind, batches, durables = walk_log_bytes(self.read("wal-%08d" % wid), wid)
            self.durables += durables
            if ended:
                continue
            start = at
            applied = False
            for recs, cseq in batches:
                seqs = [r[0] for r in recs] + [cseq]
                need(seqs == list(range(seqs[0], seqs[0] + len(seqs))),
                     "log %d: sequences in a batch do not run on" % wid)
                if cseq < start:
                    continue
                first = max(seqs[0], start)
                need(first >= at, "log %d: sequence goes back from %d to %d" % (wid, at, first))
                if first > at:
                    at = self.fill(at, first)
                if first > at:
                    # Section 5.1's table, for a gap no run fills.
                    ends = not applied and (kind == 6 or (kind == 5 and i > 0))
                    need(ends, "log %d: sequences jump from %d to %d" % (wid, at, first))
                    ended = True
                    break
                applied = True
                at = cseq + 1
                kept = [r for r in recs if r[0] >= start]
                if kept:
                    self.log_batches.append((kept, cseq))
        if not ended:
            at = self.fill(at, None)
        # Section 7.5: a run the walk did not reach.
        for start, run in self.runs.items():
            if run["recs"]:
                need(start >= at, "%s starts inside the log's frames" % run["name"])
            need(start < at or not run["chained"],
                 "%s: the history ends at %d, and everything before %d was synced" % (run["name"], at, start))
        self.log_reached = at
        return at

    # -- section 3.6
    def contents(self):
        state = {}
        for nm, seg in sorted(self.segs, key=lambda x: parse_seg_name(x[0])[2]):
            for key, vals, tomb in seg.kv:
                if tomb:
                    state[key] = list(vals)
                else:
                    state.setdefault(key, []).extend(vals)
        firsts = [(a, first) for a, _, first in self.held if first is not None]
        # The log's records and the taken runs', as one history by sequence.
        records = [r for recs, _ in self.log_batches for r in recs]
        for start, recs in self.taken:
            records += [(start + i, 0, k, v) for i, (k, v) in enumerate(recs)]
        for seq, kind, key, val in sorted(records, key=lambda r: r[0]):
            if kind == 0:
                state.setdefault(key, []).append(val)
            elif not any(seq < start and key >= first for start, first in firsts):
                state[key] = []
        return {k: v for k, v in state.items() if v}


# ---------------------------------------------------------------- checks


def scan_text(seg_files):
    """segments.txt's body: for each segment file, in name order."""
    out = []
    for nm, seg in seg_files:
        if seg is None:
            out.append("unread %s" % nm)
            continue
        out.append("seg %s %d" % (nm, seg.nkeys))
        for key, vals, _ in seg.kv:
            for v in vals:
                out.append("kv %s %s" % (hexk(key), hexk(v)))
    return out


def extended(segs):
    """A reader takes a segment with no extension; every one a store writes
    has it, and one that reads as absent here is section 6.2 not checked."""
    for nm, seg in segs:
        need(seg is None or seg.ext_ok, "%s: no extension (magic, generation or checksum)" % nm)


def compare_segments(store, path):
    with open(path) as f:
        want = [l.rstrip("\n") for l in f if not l.startswith("#")]
    files = []
    for nm in store.names:
        if nm.endswith(".sup") or number(nm, "direct-", ".tmp") is not None:
            try:
                files.append((nm, Segment(store.read(nm), nm)))
            except Bad:
                files.append((nm, None))
    got = scan_text(files)
    for i, (a, b) in enumerate(zip(got, want)):
        need(a == b, "segments.txt line %d: reader says %r, file says %r" % (i + 1, a, b))
    need(len(got) == len(want), "segments.txt: reader has %d lines, file %d" % (len(got), len(want)))
    return len(files)


def compare_expected(got, path):
    keys = {}
    batches = []
    with open(path) as f:
        for line in f:
            w = line.split()
            if not w or w[0].startswith("#"):
                continue
            if w[0] == "key":
                k = b"" if w[1] == "-" else bytes.fromhex(w[1])
                keys[k] = [b"" if v == "-" else bytes.fromhex(v) for v in w[2:]]
            elif w[0] == "batch":
                kv = []
                for p in w[3:]:
                    a, b = p.split("=")
                    kv.append((bytes.fromhex(a), bytes.fromhex(b)))
                batches.append((int(w[1]), w[2], kv))
            elif w[0] == "cipher":
                need(w[1] == "0", "expected.txt: a store under a cipher")
    rest = dict(got)
    for k, vs in sorted(keys.items()):
        need(k in rest, "key %s: expected %s, reader has nothing" % (hexk(k), [hexk(v) for v in vs]))
        need(rest[k] == vs, "key %s: expected %s, reader has %s" % (
            hexk(k), [hexk(v) for v in vs], [hexk(v) for v in rest[k]]))
        del rest[k]
    maybe_present = None
    for n, how, kv in batches:
        present = [k in rest for k, _ in kv]
        if how == "acked":
            for k, v in kv:
                need(k in rest, "batch %d (acked): key %s missing" % (n, hexk(k)))
        else:
            need(all(present) or not any(present), "batch %d (maybe): only part present" % n)
            maybe_present = all(present)
        for k, v in kv:
            if k in rest:
                need(rest[k] == [v], "batch %d: key %s holds %s, want [%s]" % (
                    n, hexk(k), [hexk(x) for x in rest[k]], hexk(v)))
                del rest[k]
    need(not rest, "reader has keys expected.txt does not: %s" % ", ".join(hexk(k) for k in sorted(rest)[:5]))
    return len(keys), len(batches), maybe_present


def run(target, verbose=False):
    target = os.path.abspath(target)
    if os.path.isdir(os.path.join(target, "store")):
        top, sdir = target, os.path.join(target, "store")
    else:
        top, sdir = os.path.dirname(target), target
    expected = os.path.join(top, "expected.txt")
    if not os.path.isfile(expected):
        raise CannotRun("no expected.txt beside %s" % sdir)
    st = Store(sdir)
    st.open()
    st.check_sidecars()
    extended(st.segs)
    st.walk_runs()
    reached = st.walk_logs()
    # Section 5.6: a verified page header naming a durable past the walk refuses the open.
    for dur in st.durables:
        need(dur <= reached, "a page header names durable %d past the walk's %d" % (dur, reached))
    got = st.contents()
    nkeys, nb, maybe = compare_expected(got, expected)
    msg = ["format %d, slot %s seq %d covered %d, %d segments, %d ord, %d zpg" % (
        st.format, st.slot["file"], st.slot["seq"], st.slot["covered"], len(st.segs), st.ords, st.zpgs)]
    msg.append("%d block entries under their own checksums" % sum(seg.entry_sums for _, seg in st.segs))
    msg.append("log: %d batches at or past covered, reached %d" % (len(st.log_batches), reached))
    msg += st.run_lines
    segs_txt = os.path.join(top, "segments.txt")
    if os.path.isfile(segs_txt):
        n = compare_segments(st, segs_txt)
        msg.append("segments.txt: %d files match" % n)
    msg.append("expected.txt: %d keys, %d batches match%s" % (
        nkeys, nb, "" if maybe is None else ", maybe batch %s" % ("present" if maybe else "absent")))
    if verbose:
        msg += st.notes
    return msg


def resum(st, path, name, crc):
    """The table of places given a row's new `head_crc`, and its own checksum
    again, so that what the damage reaches is the segment's own check."""
    d, at = bytearray(st.slot["raw"]), st.slot["table_at"]
    base, length, _ = st.rows[name]
    row = d.index(name.encode() + struct.pack("<QQ", base, length), at) + len(name) + 16
    struct.pack_into("<I", d, row, crc)
    tlen = u32(d, at + 8)
    struct.pack_into("<I", d, at + 12, crc32c(struct.pack("<Q", st.slot["seq"]) + bytes(d[at + 16:at + 16 + tlen])))
    with open(path, "wb") as f:
        f.write(d)


def unrow(st, name):
    """The segment `name` of a store in one file as one that began as a run
    has it (section 3.4): no row in the table of places, and a file of the
    directory."""
    d, at = st.slot["raw"], st.slot["table_at"]
    base, length, crc = st.rows[name]
    # A row's length of its name is a u32, and a u16 in format 3 (section 11).
    n = struct.pack("<I" if d[at:at + 8] == b"SUPDBEX4" else "<H", len(name))
    row = n + name.encode() + struct.pack("<QQI", base, length, crc)
    tb = d[at + 16:at + 16 + u32(d, at + 8)]
    need(tb.count(row) == 1, "the premise: one row of %s" % name)
    tb = tb[:8] + struct.pack("<I", u32(tb, 8) - 1) + tb[12:].replace(row, b"")
    crc = crc32c(struct.pack("<Q", st.slot["seq"]) + tb)
    with open(os.path.join(st.dir, st.slot["file"]), "wb") as f:
        f.write(d[:at + 8] + struct.pack("<II", len(tb), crc) + tb)
    with open(os.path.join(st.dir, fitted_name(name)), "wb") as f:
        f.write(st.one[base:base + length])


def reslot(st, needs_log, checks):
    """The slot the reader took, saying another `needs_log` and `checks`, its
    checksum taken again."""
    d, end = bytearray(st.slot["raw"]), st.slot["table_at"]
    # Section 3.2: the body's tail, which a writer ends the body with.
    struct.pack_into("<QI", d, end - 12, needs_log, checks)
    struct.pack_into("<I", d, 21, crc32c(bytes(d[9:17]) + bytes(d[25:end])))
    with open(os.path.join(st.dir, st.slot["file"]), "wb") as f:
        f.write(d)


def red_store(top):
    """--red's inputs past a segment's own: what sections 2.1, 3.5, 5.1 and
    6.3 have an open refuse, or pass over. Each is what is changed of a copy
    of the store, and what the reader has to say; None, that it reads it."""
    st = Store(os.path.join(top, "store"))
    st.open()
    logs = [n for n in st.names if number(n, "wal-") is not None]
    runs = [n for n in st.names if number(n, "direct-", ".tmp") is not None and st.read(n)]
    live = {parse_seg_name(nm)[1] for nm, _ in st.segs}

    def no_log(c):
        reslot(c, 0, c.slot["checks"] | 2)
        for n in logs:
            os.remove(os.path.join(c.dir, n))

    def first_log_gone(c):
        reslot(c, 0, c.slot["checks"])

    def unpaged(c):
        with open(os.path.join(c.dir, logs[-1]), "r+b") as f:
            f.seek(7)
            f.write(b"\x04")

    def strangers(c):
        for n in ("wal-9", "wal-0000000000099", "wal-00000099 ", "direct-9.tmp"):
            with open(os.path.join(c.dir, n), "wb") as f:
                f.write(b"not the store's")

    def another(word, to):
        def change(c):
            with open(os.path.join(c.dir, fitted_name(c.slot["names"][0][0])), "r+b") as f:
                b = bytearray(f.read(4096))
                for at in (0, 512):
                    struct.pack_into("<Q", b, at + 8 * word, to)
                    struct.pack_into("<Q", b, at + 136, fnv_super(bytes(b[at:at + 136])))
                f.seek(0)
                f.write(b)
        return change

    def marked(c):
        # The slot's first name, marked pending: its kind byte (3.3).
        d = bytearray(c.slot["raw"])
        d[25 + 12] |= 0x80
        struct.pack_into("<I", d, 21, crc32c(bytes(d[9:17]) + bytes(d[25:c.slot["table_at"]])))
        # The slot taken alone, the other left as it is.
        with open(os.path.join(c.dir, c.slot["file"]), "wb") as f:
            f.write(d)

    cases = [("files of names no store writes", strangers, None)]
    if any(st.read(n) for n in logs[-1:]):
        cases.append(("a log of an unpaged kind", unpaged, "kind byte 0x04"))
    if st.slot["needs_log"]:
        cases.append(("a slot that says a log, and none", no_log, "says a log stands"))
    if st.slot["needs_log"] and st.format >= 4:
        cases.append(("a slot that needs the first log, and a later one", first_log_gone, "wal-00000000 is missing"))
    if st.one_file:
        first = st.segs[0][0]

        def lost(c):
            unrow(c, first)
            os.remove(os.path.join(c.dir, fitted_name(first)))

        cases += [
            ("a segment that began as a run, in the directory with no row", lambda c: unrow(c, first), None),
            ("a segment with no row, and no file", lost, "is not in the directory and has no row"),
        ]
    if st.format == 4:
        cases += [
            ("a newest slot that has a pending name", marked, "the newest slot has a pending name"),
            ("a segment of flags no release here knows", another(9, 0x80), "superblock flags 0x80"),
            ("a segment of another format", another(16, 0x5355504442000009), "a segment of format 9"),
        ]
    if runs:
        def said(start):
            w = struct.pack("<QQ", 0x5355504452555359, start)
            return w + struct.pack("<Q", crc32c(w))

        start = parse_run_note(st.read(runs[0])[2048:2080])[1]
        word = said(start)

        def put(c, *writes):
            with open(os.path.join(c.dir, runs[0]), "r+b") as f:
                for at, b in writes:
                    f.seek(at)
                    f.write(b)

        cases += [
            ("a run's word that a sync returned", lambda c: put(c, (2560, word)), None),
            ("that word under a wrong checksum", lambda c: put(c, (2560, word[:16] + b"\1" * 8)), "does not hold"),
            ("another run's word", lambda c: put(c, (2560, said(start + 1))), "is of another run"),
            # Of a run a named segment holds the word says nothing (section
            # 7.3), and the log goes on past the numbers its note gave it.
            ("that word, and no note", lambda c: put(c, (2560, word), (2048, bytes(32)), (3072, bytes(32))),
             "sequences jump" if number(runs[0], "direct-", ".tmp") in live else "a sync had covered it"),
        ]
    return cases


def red(target):
    """--red: a live segment of a copy damaged, a byte of its key section, its
    extension's magic, the extension's payload under a checksum that holds,
    and a block's entry under a wrong checksum of its own; then `red_store`'s
    inputs."""
    target = os.path.abspath(target)
    top = target if os.path.isdir(os.path.join(target, "store")) else os.path.dirname(target)
    if not os.path.isdir(os.path.join(top, "store")):
        raise CannotRun("no store in %s" % target)
    import subprocess
    # What is changed of the segment's bytes, and what the reader has to say.
    def key_byte(d, seg):
        # Inside the record region, past the header: covered by the row.
        d[seg.key_off + seg.recs_off + seg.recs_len // 2] ^= 1

    def magic(d, seg):
        d[1024] ^= 1

    def payload(d, seg):
        struct.pack_into("<Q", d, 1024 + 8 * 18, u64(d, 1024 + 8 * 18) + 1)
        struct.pack_into("<Q", d, 1376, fnv_super(bytes(d[1024:1376])))

    def entry(d, seg):
        # The first block's entry says it is under its own checksum, and the
        # row's first word is another.
        n = u64(d, seg.blk_off + 8)
        need(n, "the premise: a segment with a block")
        d[seg.blk_off + 16 + 24] = 8
        d[seg.blk_off + 16 + 32 * n:seg.blk_off + 16 + 32 * n + 64] = b"\1" + bytes(63)

    def reads(copy, what, words):
        # The verdict is the reader's own exit status, run as a separate process.
        r = subprocess.run([sys.executable, os.path.abspath(__file__), copy],
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, universal_newlines=True)
        said = (r.stdout.strip().splitlines()[-1:] or [""])[0]
        print("layout red: %s; the reader exited %d: %s" % (what, r.returncode, said))
        return r.returncode == 0 if words is None else r.returncode == 1 and words in said

    for what, damage, words in (
        ("a byte of the key section", key_byte, ""),
        ("the extension's magic", magic, "no extension"),
        ("the extension's payload", payload, "extension payload"),
        ("a block's entry", entry, "entry checksum"),
    ):
        tmp = tempfile.mkdtemp(prefix="layout-red-")
        try:
            copy = os.path.join(tmp, "fixture")
            shutil.copytree(top, copy)
            st = Store(os.path.join(copy, "store"))
            st.open()
            nm, seg = st.segs[len(st.segs) // 2]
            if damage is entry:
                blocks = [(n, s) for n, s in st.segs if s.payloads]
                if not blocks:
                    print("layout red: %s: not made, no segment here has a block" % what)
                    continue
                nm, seg = blocks[0]
            if st.one_file:
                path, at = os.path.join(copy, "store", "store.one"), st.rows[nm][0]
            else:
                path, at = os.path.join(copy, "store", fitted_name(nm)), 0
            d = bytearray(seg.d)
            damage(d, seg)
            with open(path, "r+b") as f:
                f.seek(at)
                f.write(d)
            if st.one_file and words:
                resum(st, os.path.join(copy, "store", st.slot["file"]), nm, crc32c(bytes(d[:4096])))
            if not reads(copy, "%s of %s" % (what, nm), words):
                return 1
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    for what, change, words in red_store(top):
        tmp = tempfile.mkdtemp(prefix="layout-red-")
        try:
            copy = os.path.join(tmp, "fixture")
            shutil.copytree(top, copy)
            st = Store(os.path.join(copy, "store"))
            st.open()
            change(st)
            if not reads(copy, what, words):
                return 1
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    print("layout red: ok")
    return 0


def main(argv):
    args = argv[1:]
    verbose = "-v" in args
    args = [a for a in args if a != "-v"]
    try:
        selftest()
        selftest_chunks()
        selftest_runs()
        if len(args) == 2 and args[0] == "--red":
            return red(args[1])
        if len(args) != 1 or args[0].startswith("-"):
            raise CannotRun("usage: layout.py [-v] DIR | --red DIR")
        for line in run(args[0], verbose):
            print("layout: " + line)
        print("layout: ok")
        return 0
    except Bad as e:
        print("layout: %s" % e)
        return 1
    except CannotRun as e:
        print("layout: %s" % e, file=sys.stderr)
        return 2
    except OSError as e:
        print("layout: %s" % e, file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
