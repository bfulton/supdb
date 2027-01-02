# File layout

This document gives the byte layout of every file a supdb store writes in the clear. Store format 4 is a store of files. Store format 5 is a store kept in one file. [`scripts/layout.py`](../scripts/layout.py) is a reader of the two written from this document alone, and the checks hold it to the stores in the clear under [`tests/data/v4`](../tests/data/v4) and to two that 0.1.0 wrote, `files-clear` and `onefile-clear` under [`tests/data/v0.1.0`](../tests/data/v0.1.0). None of those stores has an ordered index's facts (section 8.1); in a form file, a record with no page, a group stored verbatim or record-coded (section 9.2), the sparse version or a codec but the first (section 9.3); or a slot that is torn, pending or a newer release's. What this document says of those has been read against the source, and no check holds it.

Under a cipher, segments, ordered indexes and form files are envelopes. [`tests/data/crypt-v2.bin`](../tests/data/crypt-v2.bin) holds the envelope's layout on record, and [`src/crypt.rs`](../src/crypt.rs) writes it. The plaintext inside an envelope is the layout given here. The log and the slots are sealed in layouts of their own, which section 2.4 gives beside the names of the cipher's own files. How each key is derived, and what the tags of a slot, a wrapped key and an envelope are bound to, is in [`src/db/vault.rs`](../src/db/vault.rs).

## 1. Conventions

| Item | Rule |
|---|---|
| Integers | Unsigned and little-endian, unless a row says otherwise. `u8`, `u16`, `u32` and `u64` are 1, 2, 4 and 8 bytes. |
| Offsets | From the start of the file, unless a section names another base. |
| `align4(x)`, `align8(x)` | `x` rounded up to a multiple of 4 or of 8. |
| Hex | Bytes are written in file order. `0x…` is an integer. |
| CRC-32C | Castagnoli: reflected polynomial `0x82F63B78`, initial value `0xFFFFFFFF`, final xor `0xFFFFFFFF`. This is the iSCSI CRC (`block::crc32`). Check value: `crc32c("123456789") = 0xE3069283`. `crc32c("") = 0`. Every CRC in this document is this one. A CRC over several pieces is the CRC of their concatenation. |
| CRC residue | The CRC-32C of a message followed by its own CRC (as `u32`) is the constant `0x48674BC7`. |
| uvarint | LEB128 unsigned: 7 bits a byte, the least significant group first, bit 7 set on every byte but the last. A writer emits the shortest form. A reader accepts up to 10 bytes. |
| Key order | Unsigned bytewise lexicographic order. A prefix sorts before every longer key that starts with it. The empty key sorts first. |
| Names | `{x:08}` is `x` in decimal, zero-padded to at least 8 digits. `{x:016}` is padded to at least 16. Fence hex is lower-case, two digits a byte. |

### 1.1 Hashes

These hashes appear. All arithmetic is on `u64` and wraps.

**SplitMix64 finalizer** (`splitmix`):

```
splitmix(x):
  z = x + 0x9E3779B97F4A7C15
  z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9
  z = (z ^ (z >> 27)) * 0x94D049BB133111EB
  return z ^ (z >> 31)
```

**Superblock FNV** (`superblock` checksum; also the key hash of a section-version-3 segment, section 11). This is FNV-1a with the multiplier `0x00001000000001B3`, which is not the standard FNV-64 prime `0x00000100000001B3`. A library FNV-1a gives other values.

```
h = 0xCBF29CE484222325
for each byte b: h = (h ^ b) * 0x00001000000001B3
```

| Input | Value |
|---|---|
| `""` | `0xCBF29CE484222325` |
| `"a"` | `0xAF74D84C8601EC8C` |
| `"foobar"` | `0xF8AC2471F73967E8` |
| `"0000000000000001"` | `0x2B6C55FB486502B2` |

**Name FNV** (fitted names, section 2.3). This is standard FNV-1a 64: the same loop with the multiplier `0x00000100000001B3`. `"a"` gives `0xAF63DC4C8601EC8C`.

**Seeded key hash** (`flatindex::Seed::hash`). It places and finds keys in a segment's hash table and in Bloom filters. The two seed words `w0` and `w1` come from the segment's key-section header (section 6.4).

```
fold(a, b)  = low64(a*b) ^ high64(a*b)          # full 128-bit product
rotl(x, r)  = 64-bit rotate left
s0 = splitmix(w0)
s1 = splitmix(w1 ^ 0xBB67AE8584CAA73B)
s2 = splitmix(w0 ^ rotl(w1, 32))
s3 = splitmix(w1 ^ 0x6A09E667F3BCC909)
rd64(i) = LE u64 of key[i..i+8];  rd32(i) = LE u32 of key[i..i+4]
n = len(key)
if   n == 16: a = rd64(0);       b = rd64(8)
elif n  > 16: acc = 0; i = 0
              while n - i > 16: acc = fold(rd64(i) ^ s0, rd64(i+8) ^ s1 ^ acc); i += 16
              a = rd64(n-16);    b = rd64(n-8) ^ acc
elif n >= 8:  a = rd64(0);       b = rd64(n-8)
elif n >= 4:  a = rd32(0);       b = rd32(n-4)
elif n  > 0:  a = key[0] | key[n/2] << 8 | key[n-1] << 16;  b = 0      # n/2 rounds down
else:         a = 0;             b = 0
hash = fold(fold(a ^ s0, b ^ s1) ^ s2, n ^ s3)
```

For seed words `[1, 2]`: `s0 = 0x910A2DEC89025CC1`, `s1 = 0xC6CCE9D9074559BF`, `s2 = 0xC4858308E5949C49`, `s3 = 0x22BA8126B83056E0`.

| Seed words | Key | Hash |
|---|---|---|
| `[1, 2]` | `""` | `0x35E6818F12761FFB` |
| `[1, 2]` | `"abc"` | `0xF28267EFED2A6783` |
| `[1, 2]` | `"apple"` | `0x0D477CE1535D332D` |
| `[1, 2]` | `"abcdefgh"` | `0xFB9BACD5F909D4A3` |
| `[1, 2]` | `"abcd1234"` | `0x488E2F72FD452062` |
| `[1, 2]` | `"0000000000000001"` | `0x8276A4C4986DE8D6` |
| `[1, 2]` | `"0123456789abcdefXYZ"` | `0x14461507FE59E438` |
| `[1, 2]` | `"hello, world, seeded!"` | `0xFA3102417C7506E6` |
| `[0, 0]` | `"a"` | `0x9A606F28A6D323AD` |
| `[0, 0]` | `"0000000000000001"` | `0xCC1D52627AC0C2DE` |

**Bloom hash.** A Bloom filter takes `h = finalize(seeded hash)`, with `finalize(x) = y ^ (y >> 31)` and `y = (x ^ (x >> 30)) * 0xBF58476D1CE4E5B9`. For seed `[1, 2]` and key `"0000000000000001"`, `h = 0x97BF9B4136A1F224`.

### 1.2 LZ4

Compressed bytes are in the [LZ4](https://github.com/lz4/lz4) **block** format of the LZ4 project: no frame, no size prefix, no checksum. A block is a series of sequences. Each sequence is:

1. A token byte. The high nibble is the literal length and the low nibble is the match length minus 4.
2. If the literal nibble is 15, further bytes follow, each added to the length, until one is not 255.
3. The literals.
4. A 2-byte little-endian offset (1..65535), counted back from the current end of the output.
5. If the match nibble is 15, further bytes as in step 2.
6. The match is copied byte by byte, so it may overlap its own output.

The last sequence has literals only and no offset. The container always gives the compressed length, and the decoder stops when that input is spent. The decoded length must equal the length the container gives. Any other result is damage.

## 2. The directory

### 2.1 Every name

A number in a name of a log, a spare, a run or a `cov-` range is zero-padded as its grammar says and written in no other way. A file whose name differs in any byte is not the store's: the open passes over it and leaves it.

| Name | Grammar | What it is | Format 5 |
|---|---|---|---|
| `LOCK` | literal | The store's lock, held by `flock`, as the directory itself is for a store in the clear, where its filesystem allows it. 0 bytes; never read. | directory |
| `manifest` | literal | Manifest slot 0 (section 3). | directory |
| `manifest.alt` | literal | Manifest slot 1. | directory |
| `manifest.tmp` | literal | A creation's first slot before its rename. | directory |
| `wal-<id>` | `wal-{id:08}` | A log file (section 5). | directory |
| `wal-<id>.aside` | `wal-{id:08}.aside` | A copy of a log whose first sector read zero. Never replayed. | directory |
| `spare-<id>` | `spare-{id:08}` | A log file kept for reuse. Never replayed; the open removes it. | directory |
| `seg-<id>-<end>.sup` | `seg-{id:08}-{end:016}.sup` | A segment of level 0 that holds the writes below sequence `end`, or a run an open took, whose writes are at or above it. | extent (one that began as a run: directory) |
| `par-<id>-<end>-<lo>-<hi>.sup` | `par-{id:08}-{end:016}-{hex lo}-{hex hi}.sup` | A partition: a segment that holds keys in `[lo, hi)`. An empty `hi` means no upper bound. | extent (one that began as a run: directory) |
| `pcs-<id>-<end>-<lo>-<hi>.sup` | as `par-` | A piece: a segment of level 0 cut on the partitions' fences, or at the key section's limit. | extent (one that began as a run: directory) |
| `ord-<id>-<end>.oidx` | `ord-{id:08}-{end:016}.oidx` | The ordered index of the segment with the same `id` and `end` (section 8). | extent |
| `zpg-<id>-<end>.zpg` | `zpg-{id:08}-{end:016}.zpg` | The form file of the segment with the same `id` and `end` (section 9). | extent |
| `direct-<id>.tmp` | `direct-{id:08}.tmp` | A run of ordered ingest (section 7). An empty file of this name is the next run's spare. | directory |
| `cov-<a>-<b>` | `cov-{a:016}-{b:016}` | A run that an open took holds the sequences `[a, b)`. Its bytes are in section 7.7. | directory |
| `seal-<id>.tmp`, `compact-<id>.tmp` | `{id:08}` | A segment before its rename, or an open's copy of a run whose file has another name (section 7.6). The open removes it. | extent |
| `seal-held.tmp`, `x-held.tmp` | literal | An open's copy of a file whose pages the kernel keeps, before its rename, or the filler a store asks the device for room with, bytes that do not compress, removed again; the second under a cipher. The open removes it. | directory |
| `ord-<id>-<end>.oidx.tmp`, `zpg-<id>-<end>.zpg.tmp` | the name of an ordered index or of a form file, then `.tmp` | The file before its rename. The open removes it. | extent |
| `zpg-dead-<n>.zpg` | `zpg-dead-{n:08}.zpg` | A retired form file awaiting removal. | extent |
| `dir-lost` | literal | Marks a failed directory sync. Empty, and in the clear under a cipher too. | directory |
| `<name>.guard` | any name | A hard link made after a failed directory sync. | directory |
| `<name>.guard.guard` | any name | A guarded file caught between its two names, as an open made its entry anew. The open reads it as the guard. | directory |
| `store.one` | literal | The data file of a store in one file (section 4). In a store of files, the open removes it. | directory |
| `manifest.prev-<n>` | `{n}` | A spare slot of a manifest shape this release does not write. The open removes it. | directory |

A name in the "extent" column is a file in format 4. In format 5 it is an extent of `store.one`, found through the manifest's table (section 3.4). Everything else is a file of the directory in both formats.

### 2.2 A fence in a name

A `par-` or `pcs-` name carries its fences as hex. The bytes are the fence key, so `6e3030303030303030303130` is the key `n00000000010`. A fence is a whole key or a prefix of one.

### 2.3 Fitted names

A name longer than 200 bytes is too long for the directory. The directory then holds a fitted name, while the manifest holds the whole name.

```
fitted = head + "-=" + hex16(name_fnv(name)) + ext
head   = the first three '-'-separated fields, joined by '-', if that is at most 64 bytes;
         else the first 64 bytes of the name, cut back to a UTF-8 character boundary
ext    = the last ".xxx" of the name, if it is at most 8 bytes and holds no '-'; else ""
```

`hex16` is 16 lower-case hex digits. `name_fnv` is the name FNV of section 1.1. Example: the 275-byte name `par-00000001-0000000000000005-` + `"61"`×60 + `-` + `"62"`×60 + `.sup` becomes `par-00000001-0000000000000005-=4e0db7c9257f9220.sup`.

### 2.4 Files under a cipher

| Name | What it is |
|---|---|
| `supdb.cipher` | The marker: magic `"supdbCS\0"`, version 3, the key id, the store id, the first log file of the layout, and the wrapped store key. |
| `supdb.cipher.tmp` | The marker before its rename. |
| `x-<32 hex>` | A segment's envelope. |
| `x-<32 hex>.o` | An ordered index's envelope. |
| `x-<32 hex>.z` | A form file's envelope. |
| `x-<32 hex>.o.tmp`, `x-<32 hex>.z.tmp` | An ordered index's or a form file's envelope before its rename; a segment's is written under its own name. The open removes it. |
| `manifest`, `manifest.alt` | A sealed slot: `"SUPDBMAE\x02" ‖ seq u64 ‖ sealed_len u32 ‖ sealed`. The plaintext holds the slot image of section 3, with its table in format 5, and the slot's place in the log. |
| `wal-<id>` | A sealed log: magic `"SUPDBWF"`, the kind byte as in section 5.1, `id u64`, the file's link (16) and its wrapped key (`salt (16) ‖ nonce (12) ‖ ciphertext (32) ‖ tag (16)`), 108 bytes. Page 0's header follows, then the first record at 124. |

A sealed log is one chain of records over all its files. An offset in a sealed file's stream counts the file's own header and leaves out the page headers, so a file's first record is at 108. A record is `len u32 ‖ nonce (12) ‖ ciphertext ‖ tag (16)`, laid around the page headers as frames are (section 5.2); `len` is the ciphertext's length, and the records' plaintexts, end to end, are the frames of section 5.4. Its tag covers, beside the ciphertext, `id u64 ‖ offset u64 ‖ len u32 ‖ previous (16)`: the file's id, where in the file's stream the record begins, and the tag of the record before it. A file's header holds the file's link, 16 bytes at offset 16: the tag of the last record sealed before the file, or that file's own link where it held none, or zeroes in the store's first file. A file's first record has the link as its previous tag.

A slot's `sealed` is `salt (16) ‖ nonce (12) ‖ ciphertext ‖ tag (16)`. Its plaintext is `image_len u32 ‖ image ‖ place (49) ‖ files`, where `files` is, for each named segment, `token (16) ‖ len u8 ‖ wrapped key (len)`. The place is where in the log the sequences the slot covers end:

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 1 | u8 | `flags` | 0x80, plus 2 where the file has a link, plus 4 where the place is exact, plus 8 where a sync of the file had returned. 0, with every other byte zero, for a slot that says no place. |
| 1 | 8 | u64 | `id` | The log file. |
| 9 | 16 | bytes | `own` | That file's link. |
| 25 | 8 | u64 | `at` | Where in the file's stream the last record before the place ends. |
| 33 | 16 | bytes | `tag` | That record's tag, or the file's link where the place is before its first record. |

A place is exact where no record behind it holds a sequence the slot covers. An open reads the log from the place. It passes over a file of a smaller id, page headers and all. Of the place's own file it reads the page headers, for what they name durable (section 5.6), and no record before `at`. Where `at` is past the file's first record and the 16 stream bytes before it are not `tag`, it walks the file from its first record, and refuses it where the records reach `at` or one of them holds a sequence at or above `covered`. The file the place is in may be begun again there: its header then holds the place's `tag` as its link, and it is read from its first record. A record that does not open behind the place ends the file's walk. Where flag 8 is set and the file is the log's last, an open refuses a file whose first 512 bytes are zeroes.

v0.1.0 wrote sealed logs of magic `"SUPDBWE"`, with no link in the header and no previous tag under a record's, and slots of magic `"SUPDBMAE\x01"`, with no place.

In format 5 under a cipher, the table's rows name the `x-` envelopes.

## 3. Manifest slots

The store has two slots, `manifest` (slot 0) and `manifest.alt` (slot 1). Each is written in place from offset 0 and never truncated. A shorter image therefore leaves the tail of a longer, older image behind it. A slot file of length 0 holds nothing.

### 3.1 Slot image

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 9 | bytes | magic | `53 55 50 44 42 4D 41 4E 04` = `"SUPDBMAN\x04"` (`MANIFEST_MAGIC`) |
| 9 | 8 | u64 | `seq` | Publish sequence. Creation writes 0; each publish adds 1. |
| 17 | 4 | u32 | `body_len` | Length of the body. |
| 21 | 4 | u32 | `crc` | CRC-32C of `seq` (8 bytes, LE) followed by the body. |
| 25 | `body_len` | | body | Section 3.2. |
| 25 + `body_len` | | | table | Format 5 only: section 3.4. |
| after | | | stale bytes | Ignored. |

A slot is torn when it is shorter than 25 bytes, its magic is wrong, its body runs past the file, or its CRC fails. A slot whose CRC holds is torn too when its body or table does not parse as sections 3.2 to 3.4 give them. A slot whose first 8 bytes are `SUPDBMAN` and whose 9th byte is above 4 is a newer release's, and the open refuses the store.

### 3.2 Body

| Position | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 8 | u64 | `covered` | Every commit with a sequence below this is in the named segments. |
| 8 | 4 | u32 | `n` | Number of names. |
| 12 | | | names | `n` entries (section 3.3). |
| p | 4 | u32 | `format` | 4 for a store of files, 5 for a store in one file (`STORE_FORMAT`, `STORE_FORMAT_ONE`). |
| p+4 | 8 | u64 | `needs_log` | The id of the oldest `wal-` file this slot needs. In a slot of format 2 or 3, 0 means none is known. |
| p+12 | 4 | u32 | `checks` | Bit 0 (`MANIFEST_CLEAN`): no named `par-` segment holds a record with no value (a delete with nothing written after it). It says nothing of `seg-` and `pcs-` segments. Bit 1 (`MANIFEST_HAS_LOG`): the directory holds a log file. Every slot has it but a checkpoint's, and those an open writes after a slot without it. Other bits are 0. |
| p+16 | | | end | A writer ends the body here. A reader ignores bytes past this point inside `body_len` (section 10). |

### 3.3 Names

Each name starts with a byte `k`. Bit 7 (`0x80`) marks the name *pending*: named before it was durable, as an option of release 0.1.0, off there, had it. No later writer sets it. `k & 0x7F` is the kind:

| Kind | Name |
|---|---|
| 0 | A whole name: `u32 len`, then `len` bytes of UTF-8. |
| 1 | A `par-` name by its fields. |
| 2 | A `pcs-` name by its fields. |

Any other kind is damage. Kinds 1 and 2 are laid out as:

| Size | Type | Field |
|---|---|---|
| 1 | u8 | `k` |
| 8 | u64 | `id` |
| 8 | u64 | `end` |
| 2 | u16 | `lo.shared` |
| 4 | u32 | `lo.rest_len` |
| `rest_len` | bytes | `lo.rest` |
| 1 | u8 | `hi` tag: 0 = no upper bound, 1 = a fence follows. Any other value is damage. |
| 2 + 4 + r | | `hi`, as `lo`, only when the tag is 1 |

Fences are front-coded. The reader keeps `prev`, the last fence decoded. It starts empty and carries from one name to the next. A fence is `prev[0:shared] + rest`, and then `prev` becomes that fence. Both fences set it: `lo` is decoded against the previous name's last fence, and `hi` against this name's `lo`. A whole name (kind 0) leaves `prev` unchanged. A `shared` larger than `prev` is damage. The name is rebuilt as `{par|pcs}-{id:08}-{end:016}-{hex lo}-{hex hi or ""}.sup`.

A worked example with `seq` 7, `covered` 9, `needs_log` 3 and the clean bit set holds four names: `par-00000001-0000000000000005--6b6d.sup`, `par-00000002-0000000000000005-6b6d-.sup`, `pcs-00000004-0000000000000009-6b6d-.sup` (pending) and `seg-00000003-0000000000000009.sup`. Its 171 bytes are:

```
53 55 50 44 42 4d 41 4e 04  07 00 00 00 00 00 00 00  92 00 00 00  63 ad 13 e1
09 00 00 00 00 00 00 00  04 00 00 00
01 | 01 00 00 00 00 00 00 00 | 05 00 00 00 00 00 00 00 | 00 00 | 00 00 00 00 | 01 | 00 00 | 02 00 00 00 | 6b 6d
01 | 02 00 00 00 00 00 00 00 | 05 00 00 00 00 00 00 00 | 02 00 | 00 00 00 00 | 00
82 | 04 00 00 00 00 00 00 00 | 09 00 00 00 00 00 00 00 | 02 00 | 00 00 00 00 | 00
00 | 21 00 00 00 | "seg-00000003-0000000000000009.sup"
04 00 00 00 | 03 00 00 00 00 00 00 00 | 01 00 00 00
```

A creation's slot in a store of files is 53 bytes: `seq` 0, `covered` 0, no names, format 4, `needs_log` 0, and both bits of `checks`.

```
53 55 50 44 42 4d 41 4e 04 | 00×8 | 1c 00 00 00 | 00 03 00 5e |
00×8 | 00 00 00 00 | 04 00 00 00 | 00×8 | 03 00 00 00
```

### 3.4 The table of places (format 5)

The table follows the body directly.

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 8 | bytes | magic | `"SUPDBEX4"` (`SECTION_WIDE`) |
| 8 | 4 | u32 | `tbody_len` | Length of the table body. |
| 12 | 4 | u32 | `tcrc` | CRC-32C of the slot's `seq` (8 bytes, LE) followed by the table body. |
| 16 | 8 | u64 | `end` | The data file's length when the table was made. |
| 24 | 4 | u32 | `count` | Number of rows. |
| 28 | | | rows | `count` rows. |

The table body is the bytes `[16, 16 + tbody_len)`. Each row is:

| Size | Type | Field | Value |
|---|---|---|---|
| 4 | u32 | `name_len` | |
| `name_len` | UTF-8 | name | A file name of section 2.1. |
| 8 | u64 | `base` | The extent's offset in `store.one`. It is a multiple of 4096 and at least 1 MiB. |
| 8 | u64 | `len` | The file's length. The file is `store.one[base : base + len]`. |
| 4 | u32 | `head_crc` | CRC-32C of the file's first `min(len, 4096)` bytes: the first page. This holds for every row, `ord-` and `zpg-` rows included. |

A missing table, a wrong magic, a failed CRC or a malformed row tears the slot. Rows are in this order:

1. One row for each manifest name the table holds, in the manifest's order. A segment that began as a run is a directory file and has no row.
2. After all of them, for each name in the same order, its `ord-` row and then its `zpg-` row. A side row is present only when a sync has covered that file.

Two rows may share a `base`, and then they share a `len`. Otherwise extents do not overlap. Each extent, its `len` rounded up to a multiple of 4096, lies inside `[1 MiB, L)`, where `L` is the length of `store.one`, rounded up the same way. The table's `end` is not used for this check.

A file that ends in its own CRC-32C, as an ordered index does, has `head_crc` equal to the residue `0x48674BC7` whenever it is at most 4096 bytes.

### 3.5 Which slot an open takes

1. Each slot is read whole. A missing or empty file is skipped. A newer release's slot refuses the store. A torn slot is set aside, and so is one whose `seq` or `covered` is 2⁶² or more, or that names anything but one plain file of the directory (an empty name, `.`, `..`, a name with a separator).
2. The valid slots are ordered by `seq`, the greater first. On equal `seq`, `manifest` comes before `manifest.alt`.
3. `format` must be 2, 3, 4 or 5 in every valid slot. Formats 3 and 5 are a store in one file and need a table.
4. If the first slot has a pending name, the open is refused, whatever the next slot holds.
5. With no valid slot, the open fails with the torn slot's error. A store with no slot at all is refused.
6. If `needs_log` is not 0 and `wal-{needs_log:08}` is missing, the open refuses. Where it is 0 in a slot of format 4 or 5, `wal-00000000` is needed once any later `wal-` file is in the directory. A checkpoint's slot is written before that file is made. The open refuses too where bit 1 of `checks` is set and the directory holds no `wal-` file.
7. In a store of files, each named segment must be in the directory. In a store in one file, each segment row's `head_crc` must match the bytes at its place. Each named segment's keys must lie in the range its name gives (section 2). A piece may hold keys below its low fence, and where its high fence is empty all of them may be. Otherwise the open refuses. The slot holds a segment to its name's range and no closer: two segments whose keys fit each other's names, exchanged whole, are not told apart. A `seg-` name gives no range, so any two of those may be exchanged, and a segment that holds no key fits every name, so it may stand for a full one. Nor is any file of another store, or of an earlier or a forked state of this one, that stands under a name this store uses and fits its range and place: no log, run or segment in the clear carries its store's identity. It refuses too where a number in a named segment's name, or in the name of a `wal-`, `direct-` or `cov-` file of the directory, is 2⁶² or more; where a named segment's `end` is above `covered`; where named `par-` segments do not tile the key space, the first `lo` and the last `hi` empty and each other `lo` the `hi` before it; and where, the other slot set aside, a segment in `store.one` does not read whole, since a later file may stand in part of its place.
8. A segment file the slot does not name is one a crash left, and the open removes it. The open refuses instead where such a file shows that the slot is not the store's newest. That is so in two cases, each for a file of `seg-`, `par-` or `pcs-` name:
   - Its `end` is above `covered`, it carries a run's note (section 6.3), no `direct-` file of its id stands, no `cov-` file's range holds the sequence its run starts at, and the open set the other slot aside (step 1). Where it set none aside, the file is the run: the open renames it `direct-<id>.tmp` and takes it as section 7 says.
   - It opens, and its last key is in no segment that may hold it: none the slot names, and no unnamed one whose id has a `direct-` file. This is asked of a file with a merge note whose `end` is above `covered`, of a file whose `end` is `covered` and whose run's note starts at or past it, and of a file whose `end` is at most `covered` and whose id is above every named segment's. So a writer that replaced a file names a segment of a greater id for as long as the file stands. A writer's new ids start past the id of every segment file in the directory, named or not.

The open also refuses for what it finds in the log (section 5.6) and in a run (sections 7.3 to 7.5).

Every named segment has an ordered index (section 8). A missing ordered index, or one that fails a check of section 8, is not damage: the open builds it again from the segment, and reads over it in memory where there is no room to write it. A slot may name a segment whose index is not written yet. An index has its name only once its own sync has returned, so whatever a crash leaves under the name is whole, and a crash between the two leaves an `ord-….oidx.tmp`, which the open removes. A form file (section 9) is optional. A missing form file, or one that fails a check of section 9, is not damage: it is not used, and reads go to the segment.

### 3.6 What a slot makes live

The live store is the slot's named segments, the log records at or above `covered`, and any run's records.

- Segments are ordered by the `end` in their names. Over the same key, the segment with the greater `end` is newer.
- The log's records with a sequence at or above `covered` come after every segment, in sequence order (section 5.6).
- A run's records take sequence numbers from its note's `start` (section 7.5). They stand among the log's records in sequence order: after the log's records below `start`, and before those after the run.
- A run is already in the named segments, and its records are not applied again, in three cases: its note's `start` is below `covered`; its `start` lies inside a `cov-` range; or its id is a named segment's. The third is what a crash leaves when an open has linked the run's file under a segment name and written the slot, and has not yet written the `cov-` file. The run's file then holds a batch at the least, and the open refuses one whose note reads and none of whose batches does. Otherwise the open removes the run's `direct-` file in all three.
- A run in the named segments with records at or above `covered` still has its place in the history. It is a `cov-` range that ends above `covered`, or a run passed over by its id alone. Its numbers fill the gap they leave in the log (section 5.6). A log delete whose sequence is below its `start`, of a key at or above its first key, is passed over. The first key is the least, since a run's keys ascend. A `cov-` file holds it, and an empty one names no key and passes no delete over.

Within a segment, a key's record is the key's state for that segment. If its tombstone flag is set, the record replaces all of the key's values from older sources. Otherwise its values are appended to them. A key left with no values is absent from the store.

## 4. The data file `store.one` (format 5)

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 8 | bytes | magic | `"SUPDBONE"` |
| 8 | 4 | u32 | version | 1 |
| 12 | 4 | u32 | `crc` | CRC-32C of bytes 0..12 |
| 16 | 4080 | | | Zero. |
| 4096 | 1 MiB − 4096 | | | Zero (the file is extended to 1 MiB). |
| 1 MiB | | | extents and free space | |

The first 16 bytes are always `53 55 50 44 42 4f 4e 45 01 00 00 00 ef ac a7 c1`.

- An extent is a whole file of section 2.1, at the `base` its table row names, with its own offsets counted from `base`. A segment, ordered index or form file read out of `store.one` is byte for byte the file a store of files would hold.
- Bytes past `len` in an extent's allotted room, and bytes in free space, are whatever was there before. A reader reads only `[base, base + len)`.
- Free space is not recorded. It is every byte from 1 MiB to the end that no row covers.
- The log, the slots, `LOCK` and runs stay files of the directory.

## 5. Log files `wal-<id>`

### 5.1 File header

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 7 | bytes | magic | `53 55 50 44 42 57 4C` = `"SUPDBWL"` |
| 7 | 1 | u8 | kind | Bits 0-3: the kind. Bit 4 (`0x10`, `WAL_PAGED`): the file has page headers. |

| Byte 7 | Kind | Meaning for a gap in sequence at this file's start |
|---|---|---|
| `0x14` | `WAL_CHAINED` (4), paged | Every frame before this file was synced when it began. A gap is a lost record, and the open refuses. |
| `0x15` | `WAL_LOOSE` (5), paged | A file before this one still held unsynced frames when it began. A gap ends the log, except in the first file of the chain, which reads kind 5 as kind 4. |
| `0x16` | `WAL_LOOSE_RUN` (6), paged | A run closed before this file with records no sync covered. A gap no run fills ends the log, even in the first file. |
| `0x04`, `0x05`, `0x06` | the same kinds, unpaged | No release writes one in a file; the open refuses it. |

Any other byte 7 makes the open fail. A file shorter than 8 bytes whose bytes are a prefix of `SUPDBWL` is an empty log.

### 5.2 Pages

A paged file is cut into 4096-byte pages at offsets 0, 4096, 8192 and so on. Each page starts with a 16-byte page header. Page 0's header follows the file header.

| Page | Layout |
|---|---|
| 0 | File header `[0, 8)`, page header `[8, 24)`, stream `[24, 4096)`. |
| k ≥ 1 | Page header `[4096k, 4096k + 16)`, stream `[4096k + 16, 4096(k + 1))`. |

The **stream** is the file with every header removed. Frames lie in the stream back to back, with no alignment or padding. A page header can split a frame at any byte. A page header exists only for a page the stream reached.

Page header:

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 4 | bytes | magic | `"SUPG"` |
| 4 | 8 | u64 | `durable` | Every commit with a sequence below this was on the device when the header was written, in the log or in a segment a slot on the device names. |
| 12 | 4 | u32 | `check` | `crc32c(magic ‖ durable as u64 ‖ id as u64 ‖ page_index as u64) ^ wal_seed(id)`, where `page_index` = the header's page number (0 for the header at offset 8). |

Page 0's header is written once more where the file began behind a run that closed unsynced (`WAL_LOOSE_RUN`), or behind such a file no sync had covered (`WAL_LOOSE`). The first sync that covers the run writes the chained kind and, in the same sector, a page header whose `durable` is at least the sequence the run ends at.

The header of the last page is written again in place, alone or with the write that begins in its page, to name more.

The frame walk does not read page headers. It skips them by position. Their only use is the open's check that no header that verifies names a `durable` past the history the walk reached (section 5.6).

Example: id 7, page 1, `durable` 5 gives `53 55 50 47 05 00 00 00 00 00 00 00 98 6d 7a 7c`.

### 5.3 The seed

`wal_seed(id)` is the low 32 bits of `splitmix(id)`. The file's id is stored nowhere in the file: a file verifies only under the id its name gives.

| id | `wal_seed` |
|---|---|
| 0 | `0x7B1DCDAF` |
| 1 | `0x89025CC1` |
| 5 | `0xA389C35A` |
| 7 | `0x59320DD7` |

### 5.4 Frames

A frame is `len u32 ‖ crc u32 ‖ body[len]`. `len` counts the body in stream bytes. The body is `seq u64 ‖ kind u8 ‖ payload`.

| Kind | Value | Payload | `crc` |
|---|---|---|---|
| `WAL_PUT` | 0 | `klen` uvarint, the key, then the value: the rest of the body. The record adds one value to the key. | 0 |
| `WAL_DEL` | 1 | `klen` uvarint, then the key; nothing follows it. The record ends every value of the key. | 0 |
| `WAL_COMMIT` | 2 | `batch_crc u32`. `len` is always 13. | `crc32c(body) ^ wal_seed(id)` |

- A replace (`put`) is logged as a `WAL_DEL` and a `WAL_PUT` of the same key in one batch. A `put` of a key above every key of the store has nothing to replace, and is one `WAL_PUT`.
- A batch is one or more record frames followed by one commit frame.
- Every frame takes the next sequence number, the commit frame included. Inside a file, sequences rise by one from frame to frame. A run's records take numbers between two batches, and those numbers are then missing from the log. The walk fills them from the run (section 5.6). Under `SyncPolicy::Explicit` batches that a durable manifest covers may be missing too, a gap below `covered`.
- `batch_crc = crc32c(stream bytes from the start of the frame after the previous commit frame, or the file's first frame, to the commit frame's start) ^ wal_seed(id)`. Every frame in that span counts, a malformed one passed by `len` included. Page headers are not included.

The first 84 bytes of a new file with id 0 and `durable` 0 hold one batch: add `v` to `k` (seq 0), delete `k` (seq 1), and the commit (seq 2).

```
0000  53 55 50 44 42 57 4c 14  53 55 50 47 00 00 00 00   SUPDBWL 0x14 | SUPG durable=0
0010  00 00 00 00 8b 39 3d 9a  0c 00 00 00 00 00 00 00   check | put len=12 crc=0
0020  00 00 00 00 00 00 00 00  00 01 6b 76 0b 00 00 00   seq=0 kind=0 klen=1 'k' 'v' | del len=11
0030  00 00 00 00 01 00 00 00  00 00 00 00 01 01 6b 0d   crc=0 seq=1 kind=1 klen=1 'k' | commit len=13
0040  00 00 00 c4 c2 64 d3 02  00 00 00 00 00 00 00 02   crc | seq=2 kind=2
0050  56 f0 b6 2e                                        batch_crc
```

### 5.5 Bytes past the last frame

The file may end at the last frame. It may also go on with zeros, which read as `len` 0. A reused file can go on with an earlier life's frames and page headers, which fail their CRCs because the seed is another id's.

### 5.6 Walking a file

1. If the file is missing or empty, the log is empty.
2. If the first `min(len, 512)` bytes are all zero, the log is empty.
3. Check the header (section 5.1). Frames start at stream byte 0, which is file offset 24.
4. Read the 8-byte frame header, gathering across a page header if one splits it. Stop if the file ends first.
5. Stop if `len < 9`, or if fewer stream bytes remain than `len`.
6. For a commit frame (kind 2, `len` 13): stop if its `crc` fails, or if `batch_crc` fails. Otherwise the batch is whole. Its frames with a sequence below the file's start sequence (below) are passed over. The rest must run on from the walk's next sequence, with no gap but one the table below allows. Apply each such record. The next sequence becomes the commit's sequence plus 1. The next batch starts after the commit.
7. For a record frame (kind 0 or 1), keep it for its batch. It is malformed if `crc` is not 0, the uvarint does not decode, the key runs past `len`, or a delete has bytes after its key. A malformed frame inside a batch that verifies makes the open fail.
8. Any other kind, or kind 2 with `len` other than 13, is malformed and passed by `len`.
9. Frames after the last good commit belong to a batch that never committed, and are dropped.

Every `wal-<id>` file of the directory is walked, `.aside` copies excepted, in id order. Files below `needs_log` are walked too.

| Item | Rule |
|---|---|
| Start sequence | The first file starts at `covered`. Each later file starts at the sequence the file before it reached. A file's frames may begin at any sequence at or below its start sequence. |
| A gap | A whole batch's first frame at or above the file's start sequence is above the next sequence. Section 5.4 lets a run's records hold the numbers between. Inside a batch, a gap is never filled: the open refuses. |
| Filling a gap | A run whose note's `start` is the missing sequence (section 7.5), or a `cov-` range that starts there, fills the gap to its end. A run passed over by its id (section 3.6) fills it as a `cov-` range does. Fills repeat while one starts where the last ended. A run that holds more records than the gap leaves numbers is damage. |
| A gap left open | Before the first batch the file applies, it is judged by the file's kind (section 5.1): it ends the log, or the open refuses. Anywhere else, the open refuses. When the log ends, the files after it are not walked. |
| A stop | A stop ends the file's walk: a torn tail and damage look the same to it. The next file is walked from the sequence reached. |
| The walk's end | The sequence after the last good commit frame, or `covered` when no batch applied. Runs and `cov-` ranges that fill the sequence from there carry it to their end, unless a gap ended the log. |

After the walk, the open refuses if any page header that verifies names a `durable` greater than the walk's end. This covers every `wal-` file the walk lists, those after the end of the log included.

## 6. The segment

A segment (`seg-`, `par-` and `pcs-` files, and a finished run) is one file:

| Region | Start | Length |
|---|---|---|
| Superblock page | 0 | 4096 |
| Data blocks 0 to `m` − 1, in table order, each at its table offset, up to 7 zero bytes between two of them | 4096 | each block's stored length |
| Zero padding | | to a multiple of 8 |
| Key section, its checksum row last | `key_off` | superblock field 4 |
| Data blocks `m` to the last, in table order, unpadded | right after the key section | each block's stored length |
| Zero padding | | to a multiple of 8 |
| Block table | `blk_off` | `16 + 96·nblocks` |
| End of file | superblock field 12 | |

Every segment a store writes has this order, but for a store opened with `Options::inline_bytes` at 0, whose segments are blocks first. `m` is 0, and `key_off` 4096, in a run and in a segment whose blocks, as it was written, never came to more than both its records and the lesser of a mebibyte and sixteen times the block size: this order is called *records first*. No field names `m`: a reader takes each region from its offset. Section 6.13 gives the blocks-first shape and the others a reader accepts.

### 6.1 Superblock page

| Offset | Size | Content |
|---|---|---|
| 0 | 144 | Superblock slot A |
| 144 | 368 | Zero |
| 512 | 144 | Superblock slot B: the same bytes as slot A |
| 656 | 368 | Zero |
| 1024 | 360 | Extension (section 6.2) |
| 1384 | 664 | Zero |
| 2048 | 32 | Note: a run's note or a merge note (section 6.3), or zero |
| 2080 | 480 | Zero |
| 2560 | 24 | A run's word that a sync of it returned (section 6.3), or zero |
| 2584 | 488 | Zero |
| 3072 | 32 | A copy of a run's note, or zero |
| 3104 | 992 | Zero |

A file shorter than 4096 bytes is not a segment. An unfinished segment has zero slots, which no reader accepts.

Each superblock slot holds 16 `u64` fields followed by a magic and a checksum:

| Offset | Size | Type | Field | Value written | Reader |
|---|---|---|---|---|---|
| 0 | 8 | u64 | 0 `generation` | 1 in a store's segments | Picks the slot. |
| 8 | 8 | u64 | 1 `history_from` | = generation | Ignored. |
| 16 | 8 | u64 | 2 `timestamp` | Unix time in seconds | Bound into the form file (section 9.1). |
| 24 | 8 | u64 | 3 `key_off` | 4096, or past the blocks ahead of the section | Used. |
| 32 | 8 | u64 | 4 `key_stored` | Key section length, checksum row included | Used. |
| 40 | 8 | u64 | 5 `key_uncompressed` | = field 4 | Must equal field 4. |
| 48 | 8 | u64 | 6 `blk_off` | Block table offset, a multiple of 8 | Used. |
| 56 | 8 | u64 | 7 `blk_stored` | `16 + 96·nblocks` | Used. |
| 64 | 8 | u64 | 8 `blk_uncompressed` | = field 7 | Must equal field 7. |
| 72 | 8 | u64 | 9 `flags` | Bit 0 (`SB_NO_BLOCK_SUMS`): blocks carry no CRCs. Bits 8-15: the chunk size of the file's chunked blocks (section 6.11) as a power of two, 9 to 16, and 0 for 4096, which has no other form: a reader refuses 12. 0 with the default `Options::segment`. | Any other bit set, or a chunk size the reader does not know: the segment is refused. |
| 80 | 8 | u64 | 10 | 0 | Ignored. |
| 88 | 8 | u64 | 11 | 0 | Ignored. |
| 96 | 8 | u64 | 12 `high_water` | File length | A file shorter than this is refused. |
| 104 | 8 | u64 | 13 `log_off` | 0 | Read only when field 14 ≥ 4. |
| 112 | 8 | u64 | 14 `log_len` | 0 | If ≥ 4: the 4 bytes at field 13 must be zero. |
| 120 | 8 | u64 | 15 `index_gen` | = generation | Ignored. |
| 128 | 8 | u64 | magic | `0x5355504442000008` (`format::MAGIC`); bytes `08 00 00 42 44 50 55 53` | Must equal it, or `0x5355504442000007` (section 11). |
| 136 | 8 | u64 | checksum | Superblock FNV of slot bytes 0..136 | Must match. |

A slot is valid when its magic and checksum hold. If both slots are valid, the reader takes the one with the greater `generation`, and slot A on a tie. If one is valid, the reader takes it. Nothing compares the two slots, so a damaged slot A beside a valid slot B is silent damage. If neither is valid, the file is not a segment; where a slot's checksum holds under the magic of another version (its low 16 bits not 7 or 8, the rest the same), it is another release's segment. The superblock's magic and the key section's version must agree: `…0008` goes with section version 4.

Also required: `key_off + key_stored ≤ high_water` and `blk_off + blk_stored ≤ high_water`.

### 6.2 Extension (1024..1384)

The extension is 20 `u64` words, then a 192-byte copy of the key-section header, then a `u64` checksum.

| Offset | Word | Field | Value |
|---|---|---|---|
| 1024 | 0 | magic | `0x5355504442535831` (`SX_MAGIC`); bytes `31 58 53 42 44 50 55 53` |
| 1032 | 1 | generation | = the superblock's |
| 1040 | 2 | `fence.off` | `key_off + fence_offs_off`, or `key_off` when there is no fence |
| 1048 | 3 | `fence.len` | From `fence_offs_off` to the start of the next region, its pad included; 0 with no fence |
| 1056 | 4 | `dir.off` | `key_off + dir_off` |
| 1064 | 5 | `dir.len` | `4·nkeys` |
| 1072 | 6 | `hash.off` | `key_off + hash_off` |
| 1080 | 7 | `hash.len` | `8·hash_cap` |
| 1088 | 8 | `row.off` | `key_off + crc_off` |
| 1096 | 9 | `row.len` | Checksum row length |
| 1104 | 10 | `table_copy.off` | Offset of the block table's copy in a head reserve (= `blk_off`); 0 in a store |
| 1112 | 11 | `table_copy.len` | Length of that copy; 0 = no copy |
| 1120 | 12 | `fence_copy.off` | Offset of the fence's copy; 0 in a store |
| 1128 | 13 | `fence_copy.len` | Length of the fence's copy; 0 = no copy |
| 1136 | 14 | `fence_copy.crc` | Low 32 bits: CRC-32C of the fence's copy. High 32 bits: 0. |
| 1144 | 15 | `row_copy.off` | Offset of the checksum row's copy, of length word 9; 0 = no copy |
| 1152 | 16 | `dir_copy.off` | Offset of the directory's copy, of length word 5; 0 = no copy |
| 1160 | 17 | `dir_copy.crc` | Low 32 bits: CRC-32C of the directory's copy. High 32 bits: 0. |
| 1168 | 18 | `payload` | The record bytes the segment holds, as below; 0 if none |
| 1176 | 19 | | 0 |
| 1184 | | header copy | Byte copy of the key section's 192-byte header |
| 1376 | | checksum | Superblock FNV of page bytes 1024..1376 |

The "next region" for word 3 is the nearest of `hash_off`, `dir_off`, `recs_off`, `crc_off` and the section's length that lies past `fence_offs_off`. A wrong magic, a different generation or a failed checksum means "no extension". That is not an error, because every word is also derivable from the segment itself. An extension that is taken must agree with the segment: words 2 to 9 with the places the header gives, word 10 and 11 with the superblock's block table, and the header copy with the key section's header. A reader refuses the file otherwise. One that fetches by range compares the header where it reads the key section's first piece.

Words 10 to 17 are 0 in every segment a store writes. Section 6.13 gives the head reserve they describe. A reader takes each copy as absent when its word 11, 13, 15 or 16 is 0. A reader uses the fence's copy only when its length equals word 3.

Word 18 is the sum over the segment's records of `klen·count + the value bytes`, plus `klen + 16` for a record whose tombstone flag is set. `count` is the record's value count. This is the memtable's count of a put (key and value) and of a delete (key and 16). The store's open reads it as the segment's data size, to size its work. No open checks it against the records, and one takes no more than 2⁴⁸ from it. With word 18 at 0, the store takes five sevenths of the file's length instead (`DATA_PER_FILE`).

### 6.3 Notes at 2048 and 3072

A run's note is written twice, at 2048 and at 3072:

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 8 | u64 | kind | `0x5355504452554E33` (`RUN_NOTE_SEEDED`, bytes `33 4E 55 52 44 50 55 53`), or `0x5355504452554E34` (`RUN_NOTE_SEEDED_CHAINED`) when everything before the run was synced as it began |
| 8 | 8 | u64 | `start` | Sequence of the run's first record |
| 16 | 8 | u64 | `seed` | Random word that seeds the markers' CRC |
| 24 | 8 | u64 | `crc` | CRC-32C of bytes 0..24, zero-extended |

The reader tries 2048, then 3072, and takes the first note whose kind is one of the two and whose CRC matches as a whole `u64`.

Example: unchained, `start` 100, `seed` `0x0123456789ABCDEF`:
`33 4e 55 52 44 50 55 53 64 00 00 00 00 00 00 00 ef cd ab 89 67 45 23 01 3b 24 a1 cf 00 00 00 00`.

Once a sync that covered a commit of the run has returned, the writer puts a word at 2560. It is `kind u64 ‖ start u64 ‖ crc u64`, with kind `0x5355504452555359` (`RUN_SYNCED_MAGIC`, bytes `59 53 55 52 44 50 55 53`), the run's `start`, and the CRC-32C of bytes 0..16, zero-extended. The next sync of the file covers it, and the finish writes it again. An open refuses a run with no valid note that has this word, since the note was on the device before it, and one that starts past the end of the history, since what stood before the run was too (section 7.5).

A merge note marks a merge's output. It is at 2048 only, and 3072 stays zero:

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 8 | u64 | kind | `0x535550444D524731` (`MERGE_NOTE_MAGIC`, bytes `31 47 52 4D 44 50 55 53`) |
| 8 | 8 | u64 | `end` | The sequence the output covers (also in its name) |
| 16 | 8 | u64 | `crc` | CRC-32C of bytes 0..16, zero-extended |
| 24 | 8 | | | Zero |

Example, `end` 500: `31 47 52 4d 44 50 55 53 f4 01 00 00 00 00 00 00 eb 06 a7 61 00 00 00 00 00 00 00 00 00 00 00 00`.

Segment readers do not read notes. The store's open reads them to place a run (section 7).

### 6.4 Key section: header

The key section starts at `key_off`. Offsets in this section are from the section's start, except record offsets, which are from `recs_off`. The header is 192 bytes.

| Offset | Size | Type | Field | Value written | Reader |
|---|---|---|---|---|---|
| 0 | 4 | u32 | magic | `0x58494653`; bytes `53 46 49 58` = `"SFIX"` | Must equal it. |
| 4 | 4 | u32 | version | 4 (`VERSION`) | 4: seeded hash. 3: FNV hash (section 11). Otherwise refused. |
| 8 | 8 | u64 | generation | = the superblock's | Not checked. |
| 16 | 40 | 5 × u64 | `prev_gen`, `prev_ts`, `prev_off`, `prev_stored`, `prev_unc` | 0 | Ignored. |
| 56 | 8 | u64 | `nkeys` | Key count | Must be ≤ `hash_cap`. |
| 64 | 8 | u64 | `hash_cap` | Smallest power of two ≥ ⌈4·nkeys/3⌉, at least 16 | Must be a non-zero power of two. |
| 72 | 8 | u64 | `hash_off` | Hash table offset | `[hash_off, hash_off + 8·hash_cap)` must lie in `[192, len]`, where `len` = `key_stored`, the key section's length. |
| 80 | 8 | u64 | `dir_off` | Directory offset | Used. |
| 88 | 8 | u64 | `recs_off` | 192 | Used. |
| 96 | 8 | u64 | `recs_len` | Bytes of records | Used. |
| 104 | 8 | u64 | `recs_cap` | = `recs_len` | Record region end = `recs_off + max(recs_cap, recs_len)`. |
| 112 | 8 | u64 | `bump` | = `recs_len` | Ignored. |
| 120 | 8 | u64 | `fence_offs_off` | Fence offset array | See section 6.8. |
| 128 | 8 | u64 | `fence_n` | ⌈nkeys / fence_stride⌉ | See section 6.8. |
| 136 | 8 | u64 | `fence_stride` | Section 6.8; 16 when `nkeys` is 0 | See section 6.8. |
| 144 | 8 | u64 | `dir_cap` | 0 | 0: one directory at `dir_off`. Non-zero: see section 6.13. |
| 152 | 8 | u64 | `dir_state` | 0 | Read only when `dir_cap` is not 0. |
| 160 | 8 | u64 | `crc_off` | Checksum row offset = length of the content it covers | Must lie in `[192, len]`, with `len` as for `hash_off`, and past every region it covers. 0 (no row) is refused. |
| 168 | 8 | u64 | `piece_shift` | 14 | Must be in 10..=24. |
| 176 | 8 | u64 | `seed_w0` | Seed word 0 | Used by the seeded hash. |
| 184 | 8 | u64 | `seed_w1` | Seed word 1 | Used by the seeded hash. |

The hash table, the directory (`[dir_off, dir_off + 4·nkeys)`) and the record region must each lie in `[192, len]`, and no two of them may overlap. Each of them, and the fence, must end at or before `crc_off`. Otherwise the section is refused.

### 6.5 Key section: region order

| Region | Start | Length |
|---|---|---|
| Header | 0 | 192 |
| Records | `recs_off` = 192 | `recs_len`; every record is a multiple of 4 |
| Fence offsets, then fence keys | `fence_offs_off` = `align4(192 + recs_len)` | `4·(fence_n + 1)` + blob; absent when `fence_n` is 0 |
| Directory | `dir_off` = `align4(end of fence)` | `4·nkeys` |
| Hash table | `hash_off` = `align8(end of directory)` | `8·hash_cap` |
| Checksum row | `crc_off` = end of hash table | 4 bytes a piece |

A key with an inline run therefore takes its record (section 6.6), 4 bytes of directory, 10.7 to 21.3 of hash table, at most a sixteenth of its length plus 4 in the fence, and 8 in the ordered index (section 8). A 16-byte key with one 100-byte value takes 148 to 159 bytes in all, 1.28 to 1.37 times its own.

Gaps between regions are zero and are covered by the checksum row. The section's length is `key_stored` = `crc_off` + the row length. A reader addresses every region by its header offset and must not assume this order.

### 6.6 Records

A key has exactly one record. Records are 4-aligned, each a multiple of 4 bytes long, and appear in key order. The directory and the hash table give their offsets. Each record ends at or before the next one's offset. A reader that verifies a section it holds whole refuses one whose directory does not ascend. Every walk of the records, and every read by rank, refuses a record running over the next, or two keys naming the same bytes of a block; a read by key reads its own record alone. No reader asks a record's offset to be a multiple of 4: a compact record elsewhere reads as one at a multiple would, and one of the other shape is refused.

The order of the keys is the writer's word. A reader holds the section to its checksum and not to its order, so a file whose keys are out of order under checksums made to match opens; a reader that holds the section whole, the native one or the browser's, reads it without an error and finds only some of its keys, and one that reads the dictionary by range refuses a range where it meets keys out of order. No reader leaves the file for it.

Every record starts:

| Position | Size | Type | Field |
|---|---|---|---|
| 0 | 2 | u16 | `klen` (≤ 65535) |
| 2 | 2 | u16 | `n`: the extent count (0..0x7FFF), or `0x8000` (`COMPACT`) for the short encoding |
| 4 | `klen` | bytes | key |
| 4 + `klen` | | zero | Pad to `E = align4(4 + klen)` |

If bit 15 of `n` is set and `n` is not exactly `0x8000`, the record is malformed.

**Short encoding** (`n == 0x8000`). One run, inline, shorter than 16384 bytes. A record whose one run is inline and under 16384 bytes takes this form, unless `SegmentOptions::compact_records` is off.

| Position | Size | Type | Field |
|---|---|---|---|
| E | 2 | u16 | `L`: run length |
| E + 2 | 2 | u16 | `c`: bits 0-13 the value count, bit 14 `C_FIXED`, bit 15 `C_TOMB` |
| E + 4 | `L` | bytes | The run (section 6.7) |
| E + 4 + `L` | | zero | Pad to a multiple of 4 |

The record's length is `align4(4 + klen) + 4 + align4(L)`. Bit 14 maps to the extent's FIXED flag and bit 15 to TOMBSTONE. A count greater than `max(L, 1)`, or 0 beside a run that is not empty, is malformed. A delete with no values is `L` = 0 and `c` = `0x8000`.

Examples:

- Key `"apple"`, values `"AAAA"` and `"BBBB"`: `05 00 00 80 61 70 70 6c 65 00 00 00 08 00 02 40 41 41 41 41 42 42 42 42`.
- A tombstone with one value `"Q"`: `… 01 00 01 c0 51 00 00 00` (`c` = `0xC001`).
- The key `0x00`, deleted with no value: `01 00 00 80 00 00 00 00 00 00 00 80`.

**Full form** (`n` < `0x8000`):

| Position | Size | Field |
|---|---|---|
| E | 20·`n` | `n` extents (section 6.7) |
| E + 20·`n` | T | Inline tail: the runs of inline extents, each at its `off` |
| E + 20·`n` + T | | Zero pad to a multiple of 4 |

T is not stored. It is the largest `off + len` over the record's inline extents, or 0 if there are none. The record's length is `align4(4 + klen) + 20·n + align4(T)`. A store writes this form when a run goes to a block, when a run is cut into several extents, or when an inline run is 16384 bytes or more.

Example, key `big:1` with three values in block 0: `05 00 01 00 62 69 67 3a 31 00 00 00 | 00 00 00 00 00 00 00 00 7e 0e 00 00 c0 0b 00 00 03 00 00 00`.

### 6.7 Extents and runs

An extent (`index::Ext`) is 20 bytes: five `u32`.

| Offset | Field | Meaning |
|---|---|---|
| 0 | `block` | Index into the block table, or `0xFFFFFFFF` (`Ext::INLINE`): the run is in the record's tail. |
| 4 | `off` | The run's offset in the block's decoded payload, or in the tail. |
| 8 | `len` | Run length in bytes. |
| 12 | `last` | Offset in the run of the last value (its uvarint for a prefixed run; `(count − 1)·width` for a fixed run). |
| 16 | `count` | Bit 31 `TOMBSTONE`, bit 30 `FIXED`, bits 0-29 the value count. |

The compact form's extent is implied: `block` INLINE, `off` 0, `len` L, and `count` built from `c`. Its `last` is derived: 0 for at most one value, `(count − 1)·(L/count)` if FIXED, and otherwise the offset of the last uvarint.

A **run** is a key's values in order.

| Encoding | When | Bytes |
|---|---|---|
| FIXED | At least one value, all of one non-zero width `w` | The values back to back. `w = len / count`; `count` 0, `len % count` ≠ 0 and `w` 0 are malformed. |
| prefixed | Otherwise (mixed widths, an empty value, no values) | Per value: uvarint length, then the bytes. The values must end exactly at `len`, and their number must equal `count`. |

A single non-empty value is FIXED. A record with no values has an empty run.

A record's block extents ascend by block and offset, and none begins before the last one's end. Its inline extents' lengths come to no more than T. A run that is not empty has a count of at least 1. Otherwise the record is malformed.

When a key has several extents, its values are the runs read in extent order and concatenated. A TOMBSTONE flag on any of them marks the record as a tombstone.

Example, a block extent of block 0 at offset 8 holding `x`, `yy`, `zzz`: `00000000 08000000 09000000 05000000 03000000`.

### 6.8 Directory and fence

**Directory.** `nkeys` `u32` words at `dir_off`. Word `i` is the offset of the record of rank `i` from `recs_off`.

**Fence.** It samples every `fence_stride`-th key, starting with rank 0.

- `fence_stride` = `next_pow2(max(⌈nkeys / 16384⌉, 16))`. `fence_n` = ⌈nkeys / fence_stride⌉.
- At `fence_offs_off`: `fence_n + 1` `u32` offsets. Entry `i` is fence key `i`'s offset in the blob, and the last entry is the blob's length.
- The blob follows the offsets directly: the keys of rank 0, stride, 2·stride and so on, concatenated with no padding.
- Fence key `i` = `blob[offs[i] : offs[i + 1]]`.

A reader drops the fence and searches the whole directory when any of these fails: `fence_n` ≠ 0, `fence_stride` ≠ 0, `fence_n` ≤ `nkeys`, `fence_n` = ⌈nkeys / stride⌉, the arrays lie in the section, and they overlap no other region. A reader that reads the section by range refuses a segment whose `fence_offs_off` or whose blob's end lies outside the section. Any reader refuses one whose blob ends past `crc_off` and inside the section.

### 6.9 Hash table

`hash_cap` slots of 8 bytes at `hash_off`.

| Item | Rule |
|---|---|
| Slot | `u64`: `tag << 56 \| rel`, where `rel` = the record's offset from `recs_off` (a `u32`, so bits 32-55 are 0). |
| Empty slot | All eight bytes zero. |
| `tag` | `((h >> 56) \| 1) & 0xFF`, where `h` = seeded hash of the key. The low bit is 1, so an occupied slot is never zero. |
| Home slot | `h & (hash_cap − 1)` |
| Probe | Linear: `s = (s + 1) & (hash_cap − 1)`, at most `hash_cap` times. |

Example with seed `[1, 2]` and `hash_cap` 16: `"apple"` hashes to `0x0D477CE1535D332D`, so its home slot is 13 and its tag is `0x0D`. The record at offset 0 gives the slot `00 00 00 00 00 00 00 0d`.

### 6.10 Checksum row

The row is CRC-32C over pieces of the content `[0, crc_off)` of the section, header included.

- Pieces are cut on 16 KiB (`1 << piece_shift`) boundaries of the **file**, not of the section. With `base = key_off`, the first piece is `[0, min(16384 − base % 16384, crc_off))`, each later piece is the next 16384 bytes, and the last one may be short.
- The row is one `u32` per piece, in order. Its length is `4·⌈(base % 16384 + crc_off) / 16384⌉`.
- No seed and no chaining: each piece's CRC is the plain CRC-32C of that piece.

With `key_off` 4096, the first piece is `[0, 12288)` of the section.

The CRC-32C of the row's bytes is the segment's **row CRC**. The ordered index and the form file are bound to it.

### 6.11 Blocks

A run longer than 256 bytes (`Options::inline_bytes`) goes to a block. Runs are appended to the block in key order, with no separators. A run is never split across blocks. A block is closed before a run that would take it past 65536 bytes (`block_size`), and a run larger than that is a block of its own.

The table entry tells the block's form. There is no codec byte.

| Form | Test | Stored bytes |
|---|---|---|
| plain | `stored == uncompressed` | The payload. Every block a store writes is plain. |
| LZ4 | `stored ≠ uncompressed`, flag bit 1 clear | One LZ4 block (section 1.2) of `stored` bytes, decoding to `uncompressed` bytes, which are at most a chunk size (`cs` below); a longer one is refused |
| chunked | `stored ≠ uncompressed`, flag bit 1 set | Chunk header, then chunks (below) |

Chunked layout, with `cs` the file's chunk size (superblock flags bits 8-15; 4096 in a store) and `n` = ⌈uncompressed / cs⌉:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | `chunk_size` = `cs`; any other value is refused |
| 4 | 4 | `n`, 1..2²⁰ |
| 8 | 4·(n + 1) | `start[0..=n]`: chunk `i`'s offset from the end of this header. `start[n]` is the chunk bytes' total. Must not decrease. |
| 8 + 4(n + 1) | 4·n | `crc[i]`: CRC-32C of chunk `i`'s stored bytes, or 0 when block CRCs are off |
| 8 + 8n + 4 | | Chunks |

A chunk whose stored length equals its decoded length (`min((i + 1)·cs, uncompressed) − i·cs`) is verbatim. Otherwise it is one LZ4 block.

A record with no values may name `block == nblocks`, with `len` 0: that is an empty block.

### 6.12 Block table

The table is at `blk_off`, a multiple of 8.

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 4 | u32 | magic | `0x4B4C4253` (`BLK_MAGIC`); bytes `53 42 4C 4B` = `"SBLK"` |
| 4 | 4 | u32 | entry size | 32 |
| 8 | 8 | u64 | `nblocks` | |
| 16 | 32·`nblocks` | | entries | |
| 16 + 32·`nblocks` | 64·`nblocks` | | chunk rows | |

Entry `i`, at `16 + 32i`:

| Offset | Size | Type | Field | Value | Reader |
|---|---|---|---|---|---|
| 0 | 8 | u64 | `off` | The block's file offset | Used. |
| 8 | 4 | u32 | `stored` | Stored length | Used. |
| 12 | 4 | u32 | `uncompressed` | Payload length | Used. Refused if above `255·stored`. |
| 16 | 4 | u32 | `cap` | = `stored` | Ignored. |
| 20 | 4 | u32 | `crc` | CRC-32C of the stored bytes, or 0 when superblock flag bit 0 is set | Checked for a plain or LZ4 block. |
| 24 | 1 | u8 | `flags` | Bit 1: chunked. Bit 2: the row holds chunk checksums. Bit 3: the row holds the entry's checksum. Other bits 0. | Bits 1 to 3 used. |
| 25 | 7 | | | Zero | Ignored. |

Chunk row `i`, at `16 + 32·nblocks + 64i`: sixteen `u32`. For a plain block of at most 16 × 4096 bytes, with block CRCs on, word `j` is the CRC-32C of stored bytes `[4096j, min(4096(j + 1), stored))`, flag bit 2 is set, and unused words are 0. Otherwise bit 2 is clear, bit 3 is set, word 0 is the CRC-32C of the entry's 32 bytes and the other words are 0; a segment written by an earlier build may have bits 2 and 3 both clear and a row of zeros. A reader may verify a part of a plain block by the chunks it spans, or the whole block by `crc`.

No block takes bytes of the key section. Where a block's row names such bytes, the reads of that block fail, whatever checksums hold there. Where superblock flag bit 0 is set, no read verifies a block, and the open refuses the file.

Nor do two blocks take the same bytes. The reads of a block fail where another block's row names any of its bytes, and the open refuses the file where superblock flag bit 0 is set or the reader was told to verify no block.

The table carries no checksum of its own, and the entry of a block with chunk checksums is held to nothing but those. Where superblock flag bit 0 is clear, an entry with bit 3 set is held to its checksum before its block is decoded, or verified whole where it is plain; bit 2 set on a block that is not plain, or bit 1 on one that is plain and verified whole, is damage.

### 6.13 Shapes a store does not write by default

A reader that addresses every region by its offset also reads these shapes. A store with the default `Options::inline_bytes` writes none of them.

| Shape | Layout |
|---|---|
| Blocks first | Superblock page, blocks, zero pad to 8, block table, zero pad to 8, key section. The key section is then header, hash table, directory, fence, records, row. |
| Head reserve | Bytes `[4096, key_off)` hold the block table at 4096 (then `blk_off` is 4096; extension words 10 and 11), then, each at the next multiple of 8, copies of the checksum row (word 15), the fence span (words 12 to 14) and the directory (words 16 and 17). Section 6.2 gives each word. A copy that does not fit is left out, and its words are 0. A reader that holds the section whole holds each copy to the section and does not read the copy's checksum; one that fetches by range holds a copy to its checksum, where it has one, and does not read what the copy stands for. |
| Double directory | `dir_cap` ≠ 0: two directories of `dir_cap` words at `dir_off` and `dir_off + 4·dir_cap`. `dir_state`'s high 32 bits name the live one's offset, and its low 32 bits the live key count. |

### 6.14 Worked example

`pcs-00000021-…` in `tests/data/v4/files-crashed/store` is 4560 bytes and holds one key. It is a tombstone with one value.

| Bytes | Content |
|---|---|
| 0..144 | Slot A: generation 1, `history_from` 1, timestamp `0x6B1EF6D5`, `key_off` 4096, `key_stored` 444 (twice), `blk_off` 4544, `blk_stored` 16 (twice), flags 0, `high_water` 4560, `index_gen` 1, magic, checksum `fe 20 ac b0 3e 14 a4 30`. |
| 512..656 | The same bytes as 0..144. |
| 1024..1384 | Extension: fence `0x10FC` + 52, dir `0x1130` + 4, hash `0x1138` + 128, row `0x11B8` + 4, words 10 to 17 zero, payload 108 (43·1 + 6, plus 43 + 16 for the tombstone), then the header copy (1184..1376) and its FNV (1376..1384). |
| 4096..4288 | Header: `nkeys` 1, `hash_cap` 16, `hash_off` 312, `dir_off` 304, `recs_off` 192, `recs_len` 60, `fence_offs_off` 252, `fence_n` 1, stride 16, `crc_off` 440, shift 14, seed words. |
| 4288..4348 | The record: `klen` 43, `n` `0x8000`, the key `a-shared-prefix-longer-than-any-fence/00119`, 1 pad byte, `L` 6, `c` `0xC001`, `P00119`, 2 pad bytes. |
| 4348..4400 | Fence: offsets `0, 43`, then the 43-byte key, then 1 zero byte. |
| 4400..4404 | Directory: `00 00 00 00`. |
| 4404..4408 | Zero pad to 8. |
| 4408..4536 | Hash table: slot 10 = `00 00 00 00 00 00 00 07` (tag 7, offset 0); all others zero. |
| 4536..4540 | Checksum row: `6f ee 41 fd`. |
| 4540..4544 | Zero pad to 8. |
| 4544..4560 | Block table: `SBLK`, 32, `nblocks` 0. |

### 6.15 Finding a key

1. Read the superblock slots and take the valid one. Read `key_off` and `key_stored`.
2. Read the 192-byte header. Check the magic, the version (4 with superblock magic `…0008`) and the checksum row.
3. Compute `h` = seeded hash of the key with `seed_w0` and `seed_w1`. Set `tag = (h >> 56) | 1` and `s = h & (hash_cap − 1)`.
4. Loop at most `hash_cap` times:
   - Read `v` = the `u64` at `key_off + hash_off + 8s`.
   - If `v` is 0, the key is absent.
   - If `v >> 56 == tag`, parse the record at `key_off + recs_off + (v & 0x00FFFFFFFFFFFFFF)` and compare its key in full. On a match, go to step 5.
   - Set `s = (s + 1) & (hash_cap − 1)`.
5. Read the record's runs. A compact record's run is inline. A full record's inline extent is in the tail. A block extent is bytes `[off, off + len)` of block `block`'s decoded payload, through the block table.
6. Split the runs into values (section 6.7). Apply the tombstone flag as section 3.6 says.

A scan instead walks the directory in rank order.

## 7. A run of ordered ingest

A run is a file `direct-{id:08}.tmp`: a records-first segment written while it grows. It stays a directory file in both formats. A run is never in a manifest's names while it grows.

### 7.1 The file while the run grows

| Offset | Size | Content |
|---|---|---|
| 0 | 2048 | Zero |
| 2048 | 32 | The run's note (section 6.3) |
| 2080 | 480 | Zero |
| 2560 | 24 | The word that a sync of the run returned (section 6.3), or zero |
| 2584 | 488 | Zero |
| 3072 | 32 | The same note again |
| 3104 | 992 | Zero |
| 4096 | 192 | Zero: the place of the section header |
| 4288 | | The record stream: each batch's records, then that batch's marker |

`RunWalk::BASE` = 4288. Records are compact records (section 6.6) with one inline value each: `c` = `0x4001` for a non-empty value, or `c` = `0x0001` with the run `00` for an empty value. No record in a run is a tombstone, and the empty key never goes to a run. A record that is not compact (full form, `n` = 1, one inline extent) occurs only where `Options::inline_bytes` is past 16383 or `SegmentOptions::compact_records` is off.

Example record, key `k1`, value `v`: `02 00 00 80 6b 31 00 00 01 00 01 40 76 00 00 00`.

### 7.2 Commit marker (24 bytes)

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 2 | u16 | `klen` | 0 |
| 2 | 2 | u16 | `n` | 0 |
| 4 | 4 | bytes | tag | `"SUPE"` (`DIRECT_MARK_NAMED`) |
| 8 | 4 | u32 | `crc` | `crc32c(batch ‖ marker[12..24]) ^ crc32c(seed as u64 LE)` |
| 12 | 4 | u32 | `len` | Bytes from the previous marker's end (or 4288) to this marker |
| 16 | 4 | u32 | `count` | Records from 4288 to this marker: every batch's, not this batch's alone |
| 20 | 4 | u32 | `named` | Offset from 4288 of the end of the newest marker that a returned sync had covered when this marker was written; 0 before any |

A writer sets `named` to the previous marker's end when a sync that returned had covered every byte up to that end. Otherwise it repeats the previous marker's `named`. A run synced at every commit therefore has, in each marker, the previous marker's end (0 in the first).

`batch` is the bytes `[previous marker's end, this marker's start)`. `seed` is the note's seed. A record never starts with `klen` 0 and `n` 0, so those four bytes identify a marker.

Example: with seed `0x0123456789ABCDEF`, `crc32c(seed)` is `0x65B0D823`. The record above as the first batch gives the marker `00 00 00 00 53 55 50 45 04 d3 1d bd 10 00 00 00 01 00 00 00 00 00 00 00`.

### 7.3 Where the run ends

1. Find the note: 2048, then 3072 (section 6.3). With no valid note, an unseeded run is placed by its segment's name where section 11 says so. Any other run with no valid note has no place in the history, and its records are not read. If its id is not a named segment's, walk it as step 2 does, holding each marker to its `len` and `count` alone, since the seed was in the note. The word at 2560 (section 6.3), or a marker whose `named` is not 0, says a sync covered the note, so the note is damaged and the open refuses. Otherwise the open removes the file.
2. From `p` = 4288, while `p + 4 ≤ length`:
   - If `klen` and `n` are both 0, it is a marker. Require `p + 24 ≤ length`, the tag `SUPE`, `len == p − batch start`, `count` equal to the records parsed so far, and the CRC. If all hold, the commit point is `p + 24`. Otherwise stop.
   - Otherwise parse a record: one extent, inline, not a tombstone, wholly inside the file. Otherwise stop.
3. The run's records are those before the last good marker. Bytes past it are dropped.

### 7.4 Search past the end

If the walk stopped before the file's end, the open searches each byte offset `q` past the commit point for a marker: 8 bytes `00 00 00 00 53 55 50 45`, a `len ≤ q − 4288`, and a CRC that holds over the `len` bytes before `q`. Let `named` = the greatest `4288 + word@20` over the markers found. If `named` lies past the commit point, a commit that was durable is missing from the run. The open refuses, whether or not the history (section 5.6) reaches the run's `start`, but for a run whose records the named segments hold by its `start` or by a `cov-` range (section 3.6).

### 7.5 Sequence numbers

A run's records take sequence numbers one each, from the note's `start`, in file order. A marker takes none. `start` is the log's next sequence when the run began, so a run's records follow the log's frames before it. Section 3.6 says which runs are already in the named segments. Any other run is the store's only where the walk of section 5.6 reaches its `start`:

- A run that starts past the walk's end is not part of the store, and the open removes it. It refuses instead, a record being lost, where the run says that everything before it was on the device: its note is of the chained kind (section 6.3), its word stands at 2560, or a marker anywhere in its file, held to its `len` and CRC as section 7.4 does, has a `named` that is not 0. A writer syncs what stands before a run ahead of the run's own first sync.
- A run with records whose `start` falls inside the log's frames is damage. So are two runs with one `start`.
- A run with no whole batch holds no records and fills nothing. Where its word stands at 2560 it held one that a sync covered, and the open refuses.

### 7.6 The run once it joins

When a run closes, or an open resumes it, the file is cut at its last good marker and finished as a segment in place, with generation 1. A file with another name than its own and its guard's, which may be a checkpoint's, is first copied under `seal-<id>.tmp`, synced and renamed over the run's name, and the copy is finished:

- The superblock page is written whole: slots, extension, the note again at 2048 and 3072, and the word at 2560 where the file had it.
- The section header is written at 4096. Its `recs_len` covers the whole stream, markers included.
- The fence, directory, hash table, row and an empty block table follow the last marker (section 6.5).

The directory and the hash table name only records, so no reader lands on a marker. A scan walks the directory, never the record region. The checksum row covers the markers.

The finished file is linked under a `seg-` name, or a `pcs-` one once the store has partitions, and gets its ordered index, which in a store of files may be written after a slot names the segment (section 3.5). In format 5 the link stays a directory file, under the `par-` name of a later promotion too. Where the filesystem refuses links, the file is copied under `seal-<id>.tmp`, synced and renamed instead, and in a store kept in one file the copy is in the data file, as a seal's output is.

### 7.7 The range an open notes, `cov-<a>-<b>`

`"SUPDBCOV" ‖ crc u32 ‖ key`: the key of the run's first record, and `crc` the CRC-32C of the key. Of a range that ends above `covered`, an open refuses a note whose CRC fails, whose key is in no named segment, or that is empty with the run's temp file still there, unless that temp file holds all `b - a` records: then the range does not count, in section 3.6 either, and the run is taken from the file. A file without the magic is a key alone, as store formats 2 and 3 have it. An empty file names the range and no key.

## 8. Ordered index `ord-<id>-<end>.oidx`

| Offset | Size | Type | Field | Value | Reader |
|---|---|---|---|---|---|
| 0 | 8 | u64 | magic | `0x3244524F44505553`; bytes `"SUPDORD2"` | Must equal it. |
| 8 | 8 | u64 | `n` | Key count | Must equal the segment's `nkeys`. |
| 16 | 8 | u64 | `pfx` | Common prefix length of the first and last key; 0 when `n` is 0 | Must be that of the segment's first and last key. |
| 24 | 8 | u64 | `heads_at` | 64 | Must be 64. |
| 32 | 8 | u64 | `uniform` | `L + 1` when every key has one length `L` and `L ≤ pfx + 8`; else 0 | 0 = none. Otherwise `pfx ≤ uniform − 1 ≤ pfx + 8`. |
| 40 | 8 | u64 | `facts_at` | 0, or `64 + 8n` when facts follow | Both facts words 0: no facts. |
| 48 | 8 | u64 | `facts_len` | 0, or the facts' length | Otherwise `facts_at == 64 + 8n` and `facts_at + facts_len == length − 4`. |
| 56 | 8 | u64 | `source` | `(3 << 32) \| row CRC` of the segment (section 6.10). Bit 32: bound to the segment. Bit 33: the file was synced before it had its name. | Must equal it as a whole `u64`; an index without bit 33, which an older release wrote, is built again. |
| 64 | 8·`n` | u64 **big-endian** | heads | Head of the key of each rank | In order: none below the one before it, and none equal to it when `uniform` is not 0. Asked when a store is opened, and not under a cipher, whose envelope is checked. |
| 64 + 8n | `facts_len` | | facts | Section 8.1 | |
| length − 4 | 4 | u32 | `crc` | CRC-32C of bytes `[0, length − 4)` | Must match. |

The file is `64 + 8n + facts_len + 4` bytes, with no padding. A head is `tail = key[min(pfx, len(key)):]`: its first 8 bytes, zero-padded on the right, read as a big-endian `u64`. Example: `head("0000000000000123", pfx 12) = 0x3031323300000000`.

### 8.1 Facts

Facts are present only when the store checks sections at first read.

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 8 | u64 | `sig` | 2 (`BLOOM_SIG`) |
| 8 | 8 | u64 | `blocks` | `max(1, ⌈10·n / 512⌉)` |
| 16 | 8 | u64 | `flags` | Bit 0: a tombstone. Bit 1: a record with no value. Bits 2 and up: how many have none. A count past the keys, or not 0 without bit 1 or 0 with it, is refused: the records are read. |
| 24 | 8 | u64 | `row` | The segment's row CRC, zero-extended |
| 32 | 64·`blocks` | | Bloom blocks | Each block is 8 `u64` words |
| end | 4 | u32 | `crc` | CRC-32C of the facts' preceding bytes |

**Blocked Bloom filter** (also in the form file, section 9.2):

```
h  = Bloom hash of the key (section 1.1)
bi = (h >> 32) mod blocks
x  = h
repeat 4 times:
    x   = x * 0x9E3779B97F4A7C15 + 1
    bit = (x >> 55) & 511
    word bit >> 6 of block bi has bit (bit & 63) set
```

A key may be present only if all four bits are set. Example: with seed `[1, 2]`, key `"0000000000000001"` and 1000 keys (20 blocks), the block is 17 and the (word, bit) pairs are (6, 2), (3, 31), (5, 0) and (2, 2).

## 9. Form files `zpg-<id>-<end>.zpg`

A form file holds a second copy of its segment's records in another form. Its length is a multiple of 4096 and at least 4096. The last 4096 bytes are its trailer, and the trailer's first 8 bytes tell the form:

| Magic | Form |
|---|---|
| `"SUPDZPG2"` | Block form (compact form) |
| `"SUPDZST1"` | Stride form |

Every trailer starts with:

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 8 | bytes | magic | See above |
| 8 | 4 | u32 | version | Block form: 2. Stride form: 1 (dense) or 2 (sparse). |
| 12 | 4 | u32 | page size | 4096 |
| 4092 | 4 | u32 | `crc` | CRC-32C of trailer bytes `[0, 4092)` |

### 9.1 Ties to the segment

`bind32 = crc32c(seg_id u64 ‖ seg_end u64 ‖ nkeys u64 ‖ row_crc u32)` (28 bytes). `seg_id` and `seg_end` are the segment name's `id` and `end`. `row_crc` is the segment's row CRC. Example: `bind32(7, 1000, 300, 0xDEADBEEF) = 0xC666F105`.

Each trailer also carries the segment's identity, which must equal the segment's own values:

| Field | Source in the segment |
|---|---|
| `seg_id`, `seg_end` | The segment's name |
| `nkeys` | Header `nkeys` |
| `recs_len`, `crc_off`, `hash_cap` | Header |
| `key_off`, `timestamp` | Superblock fields 3 and 2 |
| `generation` | Header `generation`, which a writer makes equal to the superblock's |
| `file_len` | The segment file's length |
| `row_crc` | Section 6.10 |
| `rec_version` | 3 (`flatindex::REC_VERSION`) |
| `rec_magic` | `0x5355504442000007`, for every segment: the record layout's magic, which the superblock's does not move |

### 9.2 Block form

| Region | Offset | Content |
|---|---|---|
| Pages | `4096·p` for `p` < `P` | `P` pages |
| Resident | `res_off` = `4096·P` | `res_len` bytes, then zeros to a multiple of 4096 |
| Trailer | length − 4096 | |

The file's length is `res_off + align4096(res_len) + 4096`.

The resident region holds `E` fence entries:

| Position | Size | Content |
|---|---|---|
| 0 | 4·E | `first_rank[E]` `u32`: the rank of each entry's first record |
| 4E | 4·E | `page_no[E]` `u32`: the entry's page, or `0xFFFFFFFF` (`ZNOPAGE`) |
| 8E | 4·(E + 1) | `key_off[E + 1]` `u32`: offsets in the key blob; the first is 0 and the last is `keys_len` |
| 12E + 4 | `keys_len` | Key blob: each entry's key is the full key of its first record |
| | | Zeros to a multiple of 8 |
| `filter_off` | 64·`filter_blocks` | The Bloom filter of section 8.1 over every key of the segment, 8 `u64` words a block |

- Entry `i` covers ranks `[first_rank[i], first_rank[i + 1])`, and the last entry runs to `nkeys`.
- A page entry holds exactly those records.
- A `ZNOPAGE` entry is one record the form does not hold; read it from the segment.
- `first_rank[0]` is 0, ranks and keys strictly increase, and page numbers strictly increase over page entries. The number of page entries is `P`.

Block-form trailer:

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 16 | | head | Section 9 |
| 16 | 8 | u64 | `n_pages` | P |
| 24 | 8 | u64 | `n_entries` | E |
| 32 | 8 | u64 | `nkeys` | |
| 40 | 8 | u64 | `res_off` | `4096·P` |
| 48 | 8 | u64 | `res_len` | Resident length before padding: `filter_off + 64·filter_blocks`. The reader requires that equality. |
| 56 | 8 | u64 | `keys_len` | |
| 64 | 8 | u64 | `filter_off` | `align8(12E + 4 + keys_len)` |
| 72 | 8 | u64 | `filter_blocks` | `max(1, ⌈10·nkeys / 512⌉)` |
| 80 | 4 | u32 | `res_crc` | CRC-32C of `resident[0 : res_len]` |
| 84 | 4 | u32 | `flags` | Bit 0 (`ZT_FILTER`) = 1 |
| 88 | 8 | u64 | `total_ulen` | Sum of the groups' decoded bytes |
| 96 | 8 | u64 | `seg_recs_len` | Section 9.1 |
| 104 | 8 | u64 | `seg_crc_off` | |
| 112 | 8 | u64 | `seg_key_off` | |
| 120 | 8 | u64 | `seg_hash_cap` | |
| 128 | 8 | u64 | `seg_file_len` | |
| 136 | 8 | u64 | `seg_timestamp` | |
| 144 | 8 | u64 | `seg_generation` | |
| 152 | 4 | u32 | `seg_row_crc` | |
| 156 | 4 | u32 | `rec_version` | 3 |
| 160 | 8 | u64 | `rec_magic` | `0x5355504442000007` |
| 168 | 4 | u32 | `page_cap` | 4072 |
| 172 | 4 | u32 | `max_count` | 256 |
| 176 | 8 | u64 | `seg_id` | |
| 184 | 8 | u64 | `seg_end` | |
| 192 | 4 | u32 | `bind32` | Section 9.1 |
| 196 | 4 | u32 | `bloom_probes` | 4 |
| 200 | 8 | u64 | `bloom_sig` | 2 |
| 208 | 4 | u32 | `bloom_bits_per_key` | 10 |
| 212 | 3880 | | | Zero |
| 4092 | 4 | u32 | `crc` | |

**Page** (4096 bytes):

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 4 | u32 | `crc` | `crc32c(page[4:4096]) ^ bind32` |
| 4 | 4 | bytes | tag | `"ZPG2"` |
| 8 | 4 | u32 | `first_rank` | Must equal its fence entry's |
| 12 | 2 | u16 | `count` | Records in the page, 1..256 |
| 14 | 2 | u16 | `stored` | Bit `j`: group `j`'s payload is stored verbatim. Bits ≥ `groups` are 0. |
| 16 | 4 | u32 | `ulen` | Sum of the groups' decoded bytes; non-zero, a multiple of 4 |
| 20 | 2 | u16 | `used` | Bytes the page uses past its 24-byte header: the last payload ends at page offset `24 + used`. `used ≤ 4072`. |
| 22 | 1 | u8 | `groups` | 1..16 |
| 23 | 1 | u8 | | Zero |
| 24 | 8·`groups` | | group directory | Per group: `first u16` (index in the page of its first record; group 0's is 0), `coff u16` (payload offset from the page's start), `clen u16` (payload bytes, > 0), `ulen4 u16` (bit 15 `D_CODED`: record coding; bits 0-14: decoded bytes / 4) |
| 24 + 8g | | | group keys | For groups 1..g−1: `klen u16`, then the key (the group's first record's key) |
| `coff₀` | | | payloads | The first at `align4(end of keys)`; each next at `align4(previous end)` |

Every byte of the page not named above is zero. A group's decoded bytes are its records' images in rank order. Each image is the record exactly as the segment's record region holds it, pad included.

| Payload | Test | Bytes |
|---|---|---|
| stored | `stored` bit set | The images; `clen` equals the decoded length. |
| LZ4 | bit clear, `D_CODED` clear | One LZ4 block of `clen` bytes (section 1.2). |
| record-coded | `D_CODED` set | Below. A store writes it where the form with its values left raw fits the memory for file pages, and always under `Options::zpages_raw_tails`. |

A record-coded group is `u16 off[count]` (each record's offset in the payload), then per record: `plen` uvarint, `slen` uvarint, `suffix[slen]`, `ulen_i` uvarint, `clen_i` uvarint, `tail[clen_i]`. The record's head (its 4 header bytes and key) is `head₀[0:plen] + suffix`, where `head₀` is record 0's head. It is zero-padded to `align4(len(head))`. The rest of the image is `ulen_i − align4(len(head))` bytes. If `clen_i` equals that, the tail is raw. Otherwise it is an LZ4 block decoded with record 0's raw tail as an external dictionary placed before the output. Record 0 has `plen` 0 and a raw tail. These uvarints accept at most 5 bytes.

### 9.3 Stride form

The stride form holds a segment whose every record is one inline value of one width `W` with no tombstone, and whose keys are a fixed prefix followed by a number.

| Region | Offset | Content |
|---|---|---|
| Values | 0 | Rank `r`'s value at `r·W`, unpadded; zeros from `n·W` to the page's end. `V = ⌈n·W / 4096⌉` pages. |
| Numbers (version 2 only) | `4096·V` | Rank `r`'s number as `u64`, 512 to a page, zeros after the last. `K = ⌈8n / 4096⌉` pages. |
| Resident | `res_off = 4096·(V + K)` | One `u32` per value page, then per number page: the page CRC. Version 2: zeros to a multiple of 8, then every 64th number (ranks 0, 64, …) as `u64`. Then zeros to a whole page. |
| Trailer | length − 4096 | |

`n` is the segment's `nkeys`; `K` is 0 in version 1.

- Page CRC of page `p`: `crc32c(page) ^ bind32 ^ ((p · 0x9E3779B9) mod 2³²)`. Example: an all-zero page with `bind32` `0xC666F105` and `p` 3 gives `0x8439DDA7`.
- `res_crc` = `crc32c(resident[0 : res_len]) ^ bind32`.

Stride trailer:

| Offset | Size | Type | Field | Value |
|---|---|---|---|---|
| 0 | 16 | | head | Section 9 |
| 16 | 1 | u8 | `codec` | 1 decimal (ASCII digits, zero-padded, D ≤ 19), 2 big-endian (the low D bytes of the number, D ≤ 8), 3 lower-case hex, 4 upper-case hex (D ≤ 16) |
| 17 | 1 | u8 | `D` | Width of the number field |
| 18 | 1 | u8 | `L` | Key length = P + D, 1..64 |
| 19 | 1 | u8 | `P` | Prefix length |
| 20 | 4 | u32 | `W` | Value width, 1..4096 |
| 24 | 8 | u64 | `base` | Rank 0's number |
| 32 | 8 | u64 | `V` | Value pages |
| 40 | 8 | u64 | `res_off` | |
| 48 | 8 | u64 | `res_len` | Version 1: `4V`. Version 2: `align8(4(V + K)) + 8·⌈n / 64⌉`. |
| 56 | 4 | u32 | `res_crc` | |
| 60 | 4 | u32 | `bind32` | |
| 64 | 96 | | identity | At +0 `seg_id`, +8 `seg_end`, +16 `nkeys`, +24 `recs_len`, +32 `crc_off`, +40 `key_off`, +48 `hash_cap`, +56 `file_len`, +64 `timestamp`, +72 `generation` (all `u64`), +80 `row_crc` `u32`, +84 `rec_version` `u32`, +88 `rec_magic` `u64` |
| 160 | 64 | | prefix | The `P` prefix bytes, then zeros |
| 224 | 8 | u64 | `K` | Version 2: number pages. Version 1: 0. |
| 232 | 8 | u64 | `last` | Version 2: the last key's number |
| 240 | 4 | u32 | `eps` | Version 2: a search hint, ≤ ⌈n / 64⌉ |
| 244 | 4 | u32 | `sample` | Version 2: 64 |
| 224 (v1) or 248 (v2) | to 4092 | | | Zero |
| 4092 | 4 | u32 | `crc` | |

In version 1 (dense), rank `r`'s key is `prefix + render(base + r)`. In version 2 (sparse), it is `prefix + render(number[r])`, with numbers strictly increasing. `render` writes the number in `D` characters or bytes by the codec.

Example from `tests/data/v4/files-crashed/store/zpg-00000010-…`: codec 1, D 3, L 12, P 9 (`n00000000`), W 8, base 10, V 1. The file is 12288 bytes: one value page, one resident page holding one `u32`, and the trailer.

## 10. Spare fields

| File | Field | Writer writes | Rule |
|---|---|---|---|
| manifest | Body bytes past `checks`, inside `body_len` | Nothing | ignored, under a checksum |
| manifest | `checks` bits 2-31 | 0 | ignored, under a checksum |
| manifest | Name kind values 3..0x7F | Never | checked: kinds 0 to 2 only; any other tears the slot |
| manifest | `hi` tag values 2..255 | Never | checked: 0 or 1 only; any other tears the slot |
| manifest | Bytes past the image (or past the table) | A stale tail | ignored, under the rule below |
| manifest | Table `end` | The data file's length | ignored, under a checksum |
| manifest | Table bytes past the last row, inside `tbody_len` | Nothing | ignored, under a checksum |
| manifest | `head_crc` of an `ord-` or `zpg-` row | CRC-32C of the file's first page | ignored, under a checksum |
| `store.one` | `version` (offset 8) | 1 | ignored, under a checksum |
| `store.one` | Bytes 16..1 MiB | 0 | ignored, under the rule below |
| `store.one` | Room past an extent's `len`; free space | Stale bytes | ignored, under the rule below |
| `LOCK` | Whole file | Empty | ignored, under the rule below |
| log | Byte 7 bits other than the kind and `0x10` | 0 | refused if set |
| log | Record frame `crc` | 0 | checked zero, inside a batch that verifies: non-zero refuses the open |
| log | Page header, whole | Written | used: a header that verifies has its `durable` held to the walk's end (section 5.6) |
| log | Zeros past the end | 0 | used: read as `len` 0, which stops the walk |
| log | uvarint `klen` minimal form | Minimal | ignored, under a checksum |
| segment | Superblock field 1 `history_from` | = generation | ignored, under a checksum |
| segment | Superblock fields 10, 11 | 0 | ignored, under a checksum |
| segment | Superblock fields 13, 14 | 0 | checked zero: when field 14 ≥ 4, the 4 bytes at field 13's offset |
| segment | Superblock field 15 `index_gen` | = generation | ignored, under a checksum |
| segment | Superblock field 9 bits 1-7 and 16-63 | 0 | refused if set |
| segment | Superblock fields 5, 8 | = fields 4, 7 | checked equal to fields 4 and 7 |
| segment | Slot B | Copy of slot A | used where slot A is invalid or of a lesser generation (section 6.1) |
| segment | Page bytes 144..512, 656..1024, 1384..2048, 2080..2560, 2584..3072, 3104..4096 | 0 | ignored, under the rule below |
| segment | Extension words 6, 7 (`hash`) | Written | checked equal to what the section's header gives |
| segment | Extension words 10-17 | 0 | used: a zero length or offset means no copy (section 6.2) |
| segment | Extension words 14, 17, high 32 bits | 0 | ignored, under a checksum |
| segment | Extension word 18 `payload` | The records' byte count (section 6.2) | used as the segment's data size; not checked against the records |
| segment | Extension word 19 | 0 | ignored, under a checksum |
| segment | Note at 3072 when the note at 2048 is a merge note | 0 | ignored, under the rule below |
| segment | Merge note bytes 24..32 | 0 | ignored, under the rule below |
| segment | Run note `crc` bytes 28..32 | 0 | checked zero, as part of the `u64` compare |
| segment | Header `prev_*` (16..56) | 0 | ignored, under a checksum |
| segment | Header `bump` (112) | = `recs_len` | ignored, under a checksum |
| segment | Header `recs_cap` (104) | = `recs_len` | used: a larger value widens the record region |
| segment | Header `dir_cap`, `dir_state` (144, 152) | 0 | used: a non-zero `dir_cap` selects the double directory (section 6.13) |
| segment | Hash slot bits 32-55 | 0 | used: read as part of the offset |
| segment | Key pad, tail pad, run pad in records | 0 | ignored, under a checksum |
| segment | Gaps between key-section regions | 0 | ignored, under a checksum |
| segment | Fence pad up to the next region | 0 | ignored, under a checksum |
| segment | `Ext.last` | Set | used only to read the last value; not checked against the run |
| segment | Zero pads between two blocks, before the key section and before the block table | 0 | ignored, under the rule below |
| segment | Block entry `cap` | = `stored` | ignored; under the entry's checksum where flag bit 3 is set, else under the rule below |
| segment | Block entry flags bit 0 | 0 | as `cap` |
| segment | Block entry flags bits 4-7 | 0 | as `cap` |
| segment | Block entry pad (25..32) | 0 | as `cap` |
| segment | Chunk row words past the block's chunks where flag bit 2 is set; past word 0 where bit 3 is; the whole row where neither is | 0 | ignored, under the rule below |
| segment | Block entry `crc` of a chunked block | CRC of the stored bytes | ignored, under the rule below |
| run | Marker bytes 0..4 | 0 | checked zero: they identify the marker |
| run | Marker `named` | Set | used where a run has no valid note (section 7.3) and by the search past the end (section 7.4) |
| ordered index | `source` bits 34-63 | 0 | checked zero, as part of the whole word |
| ordered index | `uniform`, `facts_at`, `facts_len` when unused | 0 | used: 0 means absent |
| ordered index | Facts `flags` bits 2-63 | How many records have no value | used: a count past the keys, or at odds with bit 1, is refused, and the records are read (section 8.1) |
| ordered index | Facts `row` bits 32-63 | 0 | checked zero, as part of the whole word |
| form file | Page byte 23 | 0 | checked zero |
| form file | Page `stored` bits ≥ `groups` | 0 | checked zero |
| form file | Page gaps and bytes past `24 + used` | 0 | checked zero |
| form file | Resident pad before the filter | 0 | checked zero |
| form file | Resident pad past `res_len` (block form) | 0 | ignored, under the rule below |
| form file | Block trailer 212..4092 | 0 | checked zero |
| form file | Block trailer `flags` bits 1-31 | 0 | refused if set |
| form file | Block trailer `total_ulen` | Sum of the groups | ignored, under a checksum |
| form file | Stride prefix room past `P` | 0 | checked zero |
| form file | Stride trailer 224..4092 (v1) or 248..4092 (v2) | 0 | checked zero |
| form file | Stride value pad past `n·W` | 0 | ignored, under a checksum |
| form file | Stride resident pad to the page | 0 | checked zero |
| form file | Stride `eps` | A hint | used as a search hint: bounded, not trusted |

"Ignored, under a checksum" marks a field a CRC or hash covers, so damage to it is caught by that check. A refusal of an ordered index or a form file is not a refusal of the store: section 3.5 says what the open does instead.

**The rule for an ignored field.** Every writer of this release writes it as the table says. No reader of this release reads it. A later release may give it a meaning without moving the file's magic only where a reader of this release, ignoring the field, still reads the file correctly. Otherwise the magic moves, and the store's version with it. A field marked "refused if set" may be given a meaning by a later release without moving the magic, since this release refuses such a file at open.

## 11. What this release reads of older formats

- Store format 2 (files) and 3 (one file): slot magic `SUPDBMAN\x03`, with each name stored as `u16 len ‖ name ‖ u8 flags` (bit 0 pending). Opening one rewrites both slots at the current format.
- Format 3's table: magic `SUPDBEXT`, with each row's name under a `u16` length.
- Store format 1, and slot magics `\x01` and `\x02`: refused.
- Segment superblock magic `0x5355504442000007` with section version 3: the same layout, but keys hash by the superblock FNV of section 1.1 and the seed words are ignored.
- A segment with no extension, or one whose extension words 10 to 18 are zero: read. A zero in words 10 to 18 reads as absent (section 6.2).
- A run with an unseeded note: kinds `0x5355504452554E31` and `…4E32`, 24 bytes at 2048 only (`kind ‖ start ‖ crc32c(bytes 0..16)` as `u64`), and no copy at 3072. Where the note does not read, the run takes its place from a `seg-` or `pcs-` name of its id, if one stands and the run reads whole to the end its section header gives: `start` is the name's `end` less the count of records the walk reads.
- A run with `SUPD` markers: `0 u32 ‖ "SUPD" ‖ crc32c(batch) u32 ‖ len u32 ‖ count u64`, with no seed.
- Ordered index `SUPDORD1`, block form `ZPG1` or version 1: refused, and rebuilt from the segment.

## 12. What a later release reads

A later release opens a store of format 4 or 5 and reads it as this document gives it, or refuses it at open with an error that names its version, before anything in its directory is changed. It never reads one of these files as anything else: a change an older reader would misread moves the file's magic and the store's version.
