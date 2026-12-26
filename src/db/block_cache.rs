//! The block cache: a run of keys and their values copied out for scans.

use super::*;

/// Which retirement of a form its bytes are counted with, by the address of
/// the slot's entry it retired (`CanonicalForm`), and `COUNT_GIVEN` in its low
/// bit once that one was handed over to be freed; none is zero. Two states
/// that publish one form retire it each, and it is one form's memory. A copy
/// of a form is another form.
pub(super) struct CountedBy(pub(super) AtomicUsize);

/// `CountedBy`'s bit.
pub(super) const COUNT_GIVEN: usize = 1;

impl CountedBy {
    pub(super) const fn new() -> CountedBy {
        CountedBy(AtomicUsize::new(0))
    }
}

impl Default for CountedBy {
    fn default() -> CountedBy {
        CountedBy::new()
    }
}

impl Clone for CountedBy {
    fn clone(&self) -> CountedBy {
        CountedBy::new()
    }
}

/// PROTOTYPE: records of one partition block a scan reads over unsealed
/// keys. Both the block's own records and the unsealed keys that fall in
/// its key range, each key once with its live values, in order, so a scan
/// over the block walks this and merges nothing.
#[derive(Default, Clone)]
pub(super) struct CachedBlock {
    pub(super) keys: Vec<u8>,
    pub(super) vals: Vec<u8>,
    /// key offset, key length, run offset, run length; the run is values
    /// each behind a u32 length.
    pub(super) ents: Vec<[u32; 4]>,
    /// Whether the entries are the records of the partition `identity_of`
    /// names, entry `i` the block's record `lo + i` for every `i`: the
    /// copy was built over updates alone and no insert has been spliced
    /// in since, so a walk's start and a patch's entry are a rank less the
    /// block's first. An insert clears it
    /// for good; a delete leaves the entry, with an empty run, so it
    /// holds. A walk's start takes the entry by its rank only where the
    /// claim is of the partition in hand (`CachedBlock::identity_for`); a
    /// patch under a claim of another takes it only where one key compare
    /// proves it (`Reader::splice_run`), and searches otherwise. The hint
    /// ahead of a patch takes the claim of the partition in hand alone
    /// (`copy_entry_at`); the walk's prefetch (`prefetch_block`) and the
    /// form's (`by_cut`) take any claim, and a hint at a rank a rewrite
    /// moved asks for lines nothing reads, and answers nothing.
    pub(super) identity: bool,
    /// The key sequence (`Seg::keyseq`) of the partition whose records the
    /// entries are where `identity` holds: that partition's blob id, which
    /// a partition a merge rewrote over the same keys carries on
    /// (`Options::identity_by_keys`). A table is carried across a merge that rewrites
    /// its partition over the same block boundaries (`Db::same_blocks`:
    /// the same key count and the same key at every block's first rank),
    /// and its copies with it; a delete and an insert in one block that a
    /// piece carried into the merge before any settle filed them leave
    /// the boundaries and the count as they were and the records between
    /// them other keys, so a copy whose entries were the old partition's
    /// records is not the new one's. Its identity, still claimed, sent the
    /// settle's patch of the inserted key -- a record of the new partition
    /// at its cut -- to the entry the old records had at that rank, and a
    /// walk's start there too: in a checked build the assertion beside
    /// the patch, one run in a hundred of the differential fuzz's seed
    /// 1050, and in a release build a patch written over another key's
    /// entry and a scan started past keys, nothing raised.
    pub(super) identity_of: KeySeq,
    /// A copy of a block wide by its count (`Options::forms_copy_hot_wide`),
    /// kept past the wide bound: the settle that grows its overlay past the
    /// bound appends to it where it drops any other form for a wide build.
    pub(super) wide: bool,
    /// Bytes of `vals` no entry's run names: the runs a patch replaced,
    /// so the check for a copy past twice its live bytes is a subtraction,
    /// where it summed every entry's run at every patch -- a copy kept past
    /// the wide bound holds thousands, and each insert into it paid the sum.
    pub(super) dead: usize,
    /// The copy as one stream of fixed-size records
    /// (`Options::copy_packed`): the key's length and the value's, with
    /// `vals` every entry's key and then its value, in the entries' order
    /// and nothing between them, and `ents` and `keys` empty. Whatever
    /// reads the three buffers reads the entries through `len`, `key_i`
    /// and `values_i`, which answer for either shape, or has the block
    /// unpacked first.
    pub(super) fixed: Option<(u32, u32)>,
    pub(super) counted_by: CountedBy,
}

/// A copy as its build fills it: every key once, then its values
/// (`begin`, `push`, `end`), into one stream of fixed-size records for as
/// long as every entry is one key of the first's length with one value of
/// the first's length (`Options::copy_packed`), and into the three buffers
/// from the first entry that is not -- the entries before it moved there,
/// in their order. A block of the suite's shape never leaves the stream,
/// and its build writes each record once where it wrote the three buffers
/// and then the stream from them.
pub(super) struct CopyBuild {
    pub(super) blk: CachedBlock,
    /// Still one stream: `blk.vals` holds the records, and `blk.keys` and
    /// `blk.ents` nothing.
    pub(super) packing: bool,
    pub(super) klen: u32,
    pub(super) vlen: u32,
    /// Entries begun, and the values the last of them holds so far.
    pub(super) n: u32,
    pub(super) open: u32,
    /// What the three buffers' keys and entries are sized for where the
    /// build falls back to them.
    pub(super) caps: (usize, usize),
    /// The most bytes of keys and values the copy may hold (`form_room`)
    /// and of one key's values (`FORM_RUN_MAX`), neither bounded under
    /// `usize::MAX`, and the runs and values past them the build was
    /// handed: any, and it answers no copy.
    pub(super) max: usize,
    pub(super) run_max: usize,
    pub(super) refused: u64,
}

impl CopyBuild {
    /// A build of a copy of the key sequence `identity_of`, its buffers
    /// sized `caps` -- keys, values, entries -- and packed where `packed`.
    pub(super) fn new(
        identity_of: KeySeq,
        caps: (usize, usize, usize),
        packed: bool,
        max: usize,
    ) -> CopyBuild {
        let (keys, vals, ents) = caps;
        CopyBuild {
            blk: CachedBlock {
                keys: if packed {
                    Vec::new()
                } else {
                    Vec::with_capacity(keys)
                },
                vals: Vec::with_capacity(vals),
                ents: if packed {
                    Vec::new()
                } else {
                    Vec::with_capacity(ents)
                },
                identity: false,
                counted_by: CountedBy::new(),
                identity_of,
                wide: false,
                dead: 0,
                fixed: None,
            },
            packing: packed,
            klen: 0,
            vlen: 0,
            n: 0,
            open: 0,
            caps: (keys, ents),
            max,
            run_max: if max == usize::MAX {
                usize::MAX
            } else {
                FORM_RUN_MAX
            },
            refused: 0,
        }
    }
    pub(super) fn begin(&mut self, key: &[u8]) {
        if self.packing {
            // The first key sets the length; a later one follows an entry
            // of one value and is of that length.
            if self.n == 0 || (self.open == 1 && key.len() as u32 == self.klen) {
                if self.n == 0 {
                    self.klen = key.len() as u32;
                }
                self.blk.vals.extend_from_slice(key);
                self.n += 1;
                self.open = 0;
                return;
            }
            self.unpack();
        }
        self.blk.begin(key);
    }
    pub(super) fn push(&mut self, v: &[u8]) {
        // The keys beside them are held to the bound once, at the end.
        if self.blk.vals.len() + v.len() > self.max {
            self.refused += 1;
            return;
        }
        if self.packing {
            // The first entry's value sets the length; a later entry's one
            // value is of that length, and a second value is no record.
            let first = self.n == 1;
            if self.n > 0 && self.open == 0 && (first || v.len() as u32 == self.vlen) {
                if first {
                    self.vlen = v.len() as u32;
                }
                self.blk.vals.extend_from_slice(v);
                self.open = 1;
                return;
            }
            self.unpack();
        }
        self.blk.push(v);
    }
    pub(super) fn end(&mut self) {
        if !self.packing {
            self.blk.end();
            let long = |e: &[u32; 4]| e[3] as usize > self.run_max;
            self.refused += u64::from(self.blk.ents.last().is_some_and(long));
        }
    }
    /// The entries so far moved into the three buffers, the last left as
    /// open as it is: its key and no value yet, or its one value with the
    /// next still to come.
    pub(super) fn unpack(&mut self) {
        self.packing = false;
        let recs = std::mem::take(&mut self.blk.vals);
        let (k, v, n) = (self.klen as usize, self.vlen as usize, self.n as usize);
        let whole = if self.open == 1 {
            n
        } else {
            n.saturating_sub(1)
        };
        self.blk.keys.reserve(self.caps.0.max(n * k));
        self.blk.ents.reserve(self.caps.1.max(n));
        self.blk.vals.reserve(recs.capacity() + 4 * n);
        let mut at = 0;
        for _ in 0..whole {
            self.blk.begin(&recs[at..at + k]);
            self.blk.push(&recs[at + k..at + k + v]);
            self.blk.end();
            at += k + v;
        }
        if whole < n {
            self.blk.begin(&recs[at..]);
        }
    }
    /// The copy: one stream where every entry was a record of the first's
    /// shape and a record has a byte to it, the three buffers otherwise;
    /// none where it came to more than it may hold.
    pub(super) fn finish(mut self) -> Option<CachedBlock> {
        if self.refused > 0 || self.blk.keys.len() + self.blk.vals.len() > self.max {
            return None;
        }
        if self.packing {
            if self.vlen as usize + 4 > self.run_max {
                return None;
            }
            // The last entry holds its one value -- and so there is an
            // entry -- and a record has a byte to it.
            if self.open == 1 && self.klen + self.vlen > 0 {
                self.blk.fixed = Some((self.klen, self.vlen));
            } else {
                self.unpack();
            }
        }
        Some(self.blk)
    }
}

impl CachedBlock {
    /// The entries the copy holds.
    #[inline]
    pub(super) fn len(&self) -> usize {
        match self.fixed {
            Some((k, v)) => self.vals.len() / (k + v) as usize,
            None => self.ents.len(),
        }
    }
    /// Entry `i`'s key.
    #[inline]
    pub(super) fn key_i(&self, i: usize) -> &[u8] {
        match self.fixed {
            Some((k, v)) => {
                let at = i * (k + v) as usize;
                &self.vals[at..at + k as usize]
            }
            None => self.key(&self.ents[i]),
        }
    }
    /// Entry `i`'s values, in order.
    #[cfg(test)]
    pub(super) fn values_i(&self, i: usize, mut f: impl FnMut(&[u8])) {
        match self.fixed {
            Some((k, v)) => {
                let at = i * (k + v) as usize + k as usize;
                f(&self.vals[at..at + v as usize])
            }
            None => self.each_value(&self.ents[i], f),
        }
    }
    /// The entries from `i` on handed to `f`, a key with each of its values,
    /// until `most` keys were: how many there were.
    ///
    /// Never inlined, so that the loop has the registers to itself: in the
    /// scan over blocks, whose frame holds all that a turn of it may need,
    /// the bound and the caller's own pointers were read back from the stack
    /// at every record.
    #[inline(never)]
    pub(super) fn walk<F: FnMut(&[u8], &[u8])>(&self, i: usize, most: usize, f: &mut F) -> usize {
        let mut seen = 0;
        if let Some((klen, vlen)) = self.fixed {
            // One stream of records, key then value: no entry to decode and
            // no length to read.
            let (klen, len) = (klen as usize, (klen + vlen) as usize);
            debug_assert!(len > 0, "a packed copy of records with no byte to them");
            let left = &self.vals[i * len..];
            let mut left = &left[..left.len().min(most.saturating_mul(len))];
            while let Some((r, rest)) = left.split_at_checked(len) {
                f(&r[..klen], &r[klen..]);
                seen += 1;
                left = rest;
            }
            return seen;
        }
        for e in &self.ents[i..] {
            if seen >= most {
                break;
            }
            let k = self.key(e);
            self.each_value(e, |v| f(k, v));
            // An entry whose values a delete took is kept for the copy's
            // ranks, and is no key of the scan's.
            seen += usize::from(e[3] != 0);
        }
        seen
    }
    /// The one stream made the three buffers again, for a write the
    /// stream cannot take in place.
    pub(super) fn unpack(&mut self) {
        let Some((k, v)) = self.fixed.take() else {
            return;
        };
        let (k, v) = (k as usize, v as usize);
        let n = self.vals.len() / (k + v);
        let mut keys = Vec::with_capacity(n * k);
        let mut vals = Vec::with_capacity(n * (4 + v));
        let mut ents = Vec::with_capacity(n);
        for r in self.vals.chunks_exact(k + v) {
            ents.push([
                keys.len() as u32,
                k as u32,
                vals.len() as u32,
                (4 + v) as u32,
            ]);
            keys.extend_from_slice(&r[..k]);
            vals.extend_from_slice(&(v as u32).to_le_bytes());
            vals.extend_from_slice(&r[k..]);
        }
        self.keys = keys;
        self.vals = vals;
        self.ents = ents;
        self.dead = 0;
    }
    /// This copy as the three buffers, whichever shape it is held in: what
    /// the checks that compare two copies entry for entry read.
    #[cfg(debug_assertions)]
    pub(super) fn unpacked(&self) -> std::borrow::Cow<'_, CachedBlock> {
        if self.fixed.is_none() {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut c = self.clone();
        c.unpack();
        std::borrow::Cow::Owned(c)
    }
    /// Entry `j`'s line, ahead of a patch that finds it by its rank.
    pub(super) fn prefetch_entry(&self, j: usize) {
        match self.fixed {
            Some((k, v)) => prefetch_lines(self.vals[j * (k + v) as usize..].as_ptr(), 16),
            None => prefetch_lines(self.ents[j..].as_ptr() as *const u8, 16),
        }
    }
    /// The run entry `j` names, ahead of the patch that writes it.
    pub(super) fn prefetch_run(&self, j: usize) {
        match self.fixed {
            Some((k, v)) => {
                let at = j * (k + v) as usize + k as usize;
                prefetch_lines(self.vals[at..].as_ptr(), v as usize);
            }
            None => {
                let e = self.ents[j];
                let from = (e[2] as usize).min(self.vals.len());
                let len = (e[3] as usize + 63).min(self.vals.len() - from);
                prefetch_lines(self.vals[from..].as_ptr(), len);
            }
        }
    }
    /// Whether entry `i` is record `lo + i` of a partition of the key
    /// sequence `keyseq`: the identity holds, and of those keys.
    #[inline]
    pub(super) fn identity_for(&self, keyseq: KeySeq) -> bool {
        self.identity && self.identity_of == keyseq
    }
    /// The three buffers shrunk to what they hold, where a build asked
    /// for more than it filled (`Options::forms_to_fit`).
    pub(super) fn fit(&mut self) {
        self.keys.shrink_to_fit();
        self.vals.shrink_to_fit();
        self.ents.shrink_to_fit();
    }
    pub(super) fn begin(&mut self, key: &[u8]) {
        let e = [
            self.keys.len() as u32,
            key.len() as u32,
            self.vals.len() as u32,
            0,
        ];
        self.keys.extend_from_slice(key);
        self.ents.push(e);
    }
    pub(super) fn push(&mut self, v: &[u8]) {
        self.vals.extend_from_slice(&(v.len() as u32).to_le_bytes());
        self.vals.extend_from_slice(v);
    }
    pub(super) fn end(&mut self) {
        if let Some(e) = self.ents.last_mut() {
            e[3] = self.vals.len() as u32 - e[2];
        }
    }
    pub(super) fn key(&self, e: &[u32; 4]) -> &[u8] {
        &self.keys[e[0] as usize..(e[0] + e[1]) as usize]
    }
    /// Whether this copy holds what `other` holds, entry for entry, and
    /// claims the identity at least where `other` does: the check the
    /// conversion from a form makes against the build from the sources
    /// in the checked profile.
    #[cfg(debug_assertions)]
    pub(super) fn agrees(&self, other: &CachedBlock) -> bool {
        let (this, other) = (self.unpacked(), other.unpacked());
        this.keys == other.keys
            && this.vals == other.vals
            && this.ents == other.ents
            && (!other.identity || this.identity_for(other.identity_of))
    }

    /// Whether a walk of this copy emits what a walk of `other` emits:
    /// the keys that hold a value, each with its run, an entry of no
    /// values on either side passed over. What `agrees` holds less the
    /// entries a walk skips and the claim to identity.
    #[cfg(debug_assertions)]
    pub(super) fn emits_as(&self, other: &CachedBlock) -> bool {
        fn live(c: &CachedBlock) -> impl Iterator<Item = (&[u8], &[u8])> {
            c.ents
                .iter()
                .filter(|e| e[3] != 0)
                .map(|e| (c.key(e), &c.vals[e[2] as usize..(e[2] + e[3]) as usize]))
        }
        let (this, other) = (self.unpacked(), other.unpacked());
        live(&this).eq(live(&other))
    }
    /// Where this copy and `other` first part: the entry, its keys and
    /// its values' lengths on each side, for the check above to name.
    #[cfg(debug_assertions)]
    pub(super) fn disagreement(&self, other: &CachedBlock) -> String {
        if self.fixed.is_some() || other.fixed.is_some() {
            return self.unpacked().disagreement(&other.unpacked());
        }
        let n = self.ents.len().min(other.ents.len());
        for i in 0..n {
            let (a, b) = (&self.ents[i], &other.ents[i]);
            let (ka, kb) = (self.key(a), other.key(b));
            let mut va = Vec::new();
            self.each_value(a, |v| va.push(v.len()));
            let mut vb = Vec::new();
            other.each_value(b, |v| vb.push(v.len()));
            if ka != kb || va != vb {
                return format!(
                    "entry {i} of {} against {}: key {} against {}, value lens {va:?} against {vb:?}",
                    self.ents.len(),
                    other.ents.len(),
                    hex(ka),
                    hex(kb)
                );
            }
        }
        format!(
            "entries {} against {}, identity {} against {}, keys {} against {} bytes, vals {} against {} bytes",
            self.ents.len(),
            other.ents.len(),
            self.identity,
            other.identity,
            self.keys.len(),
            other.keys.len(),
            self.vals.len(),
            other.vals.len()
        )
    }
    /// First entry whose key is not below `from`.
    pub(super) fn lower_bound(&self, from: &[u8]) -> usize {
        select_lower_bound(self.len(), |i| {
            key_cmp(self.key_i(i), from) == Ordering::Less
        })
    }
    /// PROTOTYPE: pull the entries and the keys toward the core, and the
    /// first lines of the values, ahead of a walk. After a pass over
    /// hundreds of megabytes of blocks a copy's three buffers are cold,
    /// and the lower bound over its entries is six dependent misses into
    /// two of them; issued together they cost one, and the values stream
    /// behind the walk once its first lines are in.
    pub(super) fn prefetch(&self) {
        // A copy kept past the wide bound holds thousands of entries, and a
        // walk into it from the block before starts at its first: its
        // first lines, where the whole of its entries and keys was a few
        // hundred kilobytes of asks a walk (`Options::forms_copy_hot_wide`).
        if self.wide {
            self.prefetch_from(0);
            return;
        }
        // One stream: as many lines of it as the three buffers' asks came
        // to, from its first.
        if self.fixed.is_some() {
            prefetch_lines(self.vals.as_ptr(), self.vals.len().min(48 * 64));
            return;
        }
        prefetch_lines(self.ents.as_ptr() as *const u8, self.ents.len() * 16);
        prefetch_lines(self.keys.as_ptr(), self.keys.len());
        // The values' first kilobyte, the rest the hardware's: the whole of
        // them asked for read E 0.95x in one sitting and 1.23x in the next
        // at ten million keys under 1.25 GiB, and the scan pass 0.95x and
        // 0.89x.
        prefetch_lines(self.vals.as_ptr(), self.vals.len().min(1024));
    }
    /// The first lines of the three buffers from entry `i`, ahead of a walk
    /// that starts there and streams on: two lines of entries, two of keys
    /// and four of values.
    pub(super) fn prefetch_from(&self, i: usize) {
        if let Some((k, v)) = self.fixed {
            let at = (i * (k + v) as usize).min(self.vals.len());
            prefetch_lines(self.vals[at..].as_ptr(), (self.vals.len() - at).min(512));
            return;
        }
        let Some(e) = self.ents.get(i) else {
            return;
        };
        prefetch_lines(
            self.ents[i..].as_ptr() as *const u8,
            (self.ents.len() - i).min(8) * 16,
        );
        let k = (e[0] as usize).min(self.keys.len());
        prefetch_lines(self.keys[k..].as_ptr(), (self.keys.len() - k).min(128));
        let r = (e[2] as usize).min(self.vals.len());
        prefetch_lines(self.vals[r..].as_ptr(), (self.vals.len() - r).min(256));
    }
    /// The lines a walk of `n` entries from entry `i` reads
    /// (`Options::copy_prefetch_span`): those entries, their keys, and the
    /// head of their values, a kilobyte as the whole prefetch asks for of
    /// the block's first. The keys and the values are placed by the block's
    /// mean lengths -- exact where the keys and the runs are each of one
    /// length and lie in the entries' order, which a copy's are until a
    /// longer run is appended past them -- since the entry that names them
    /// is a load the asks would wait for. Each buffer is asked for from
    /// the line its first byte is on.
    pub(super) fn prefetch_span(&self, i: usize, n: usize) {
        let len = self.len();
        if i >= len || n == 0 {
            return;
        }
        let m = n.min(len - i);
        let lines = |ptr: *const u8, bytes: usize| {
            let lead = ptr as usize & 63;
            prefetch_lines(ptr.wrapping_sub(lead), bytes + lead);
        };
        // One stream: the head of the records the walk reads, the rest
        // the hardware's once the stream is running.
        if let Some((k, v)) = self.fixed {
            let stride = (k + v) as usize;
            lines(
                self.vals[i * stride..].as_ptr(),
                (m * stride).min(PACKED_ASK),
            );
            return;
        }
        lines(self.ents[i..].as_ptr() as *const u8, m * 16);
        let part = |total: usize, at: usize| (total as u64 * at as u64 / len as u64) as usize;
        let (k0, k1) = (part(self.keys.len(), i), part(self.keys.len(), i + m));
        lines(self.keys[k0..].as_ptr(), k1 - k0);
        let (v0, v1) = (part(self.vals.len(), i), part(self.vals.len(), i + m));
        lines(self.vals[v0..].as_ptr(), (v1 - v0).min(1024));
    }
    pub(super) fn each_value(&self, e: &[u32; 4], mut f: impl FnMut(&[u8])) {
        let run = &self.vals[e[2] as usize..(e[2] + e[3]) as usize];
        let mut p = 0usize;
        while p < run.len() {
            let n = u32::from_le_bytes(run[p..p + 4].try_into().unwrap()) as usize;
            f(&run[p + 4..p + 4 + n]);
            p += 4 + n;
        }
    }
}

/// Two keys compared, their first sixteen bytes as two big-endian words
/// where both have them and the rest as bytes: what `memcmp` answers,
/// without the call. A form's key search compared through `memcmp`,
/// and the calls were a thirtieth of the settle's instructions at
/// sixteen-byte keys.
#[inline]
pub(super) fn key_cmp(a: &[u8], b: &[u8]) -> Ordering {
    if a.len() >= 16 && b.len() >= 16 {
        let word =
            |s: &[u8], i: usize| u64::from_be_bytes(s[i..i + 8].try_into().expect("eight bytes"));
        match word(a, 0).cmp(&word(b, 0)) {
            Ordering::Equal => match word(a, 8).cmp(&word(b, 8)) {
                Ordering::Equal => a[16..].cmp(&b[16..]),
                o => o,
            },
            o => o,
        }
    } else {
        a.cmp(b)
    }
}

/// Whether `a` and `b` are one key: `key_cmp`'s two words for keys of
/// sixteen bytes or more, and no call for the rest of a key of sixteen,
/// where the order's compare of the tails is a call of no bytes.
#[inline]
pub(super) fn key_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if a.len() >= 16 {
        let word =
            |s: &[u8], i: usize| u64::from_ne_bytes(s[i..i + 8].try_into().expect("eight bytes"));
        word(a, 0) == word(b, 0)
            && word(a, 8) == word(b, 8)
            && (a.len() == 16 || a[16..] == b[16..])
    } else {
        a == b
    }
}

/// PROTOTYPE: a hint to the core to fetch the lines of a buffer, none of
/// which it waits for; on any other architecture, nothing.
#[inline]
pub(crate) fn prefetch_lines(ptr: *const u8, bytes: usize) {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
        // Four lines a step: the loop's compare and add per line were
        // twice the prefetch itself, over the sixty-four lines of a
        // block walk's span, on every block a scan crosses.
        // SAFETY: a prefetch is a hint that faults on no address, and
        // every address here is inside the buffer.
        let mut off = 0usize;
        while off + 256 <= bytes {
            // SAFETY: a prefetch faults on no address, and `off + 256 <= bytes`
            // keeps each of these inside the buffer, as `add` asks.
            unsafe {
                _mm_prefetch(ptr.add(off) as *const i8, _MM_HINT_T0);
                _mm_prefetch(ptr.add(off + 64) as *const i8, _MM_HINT_T0);
                _mm_prefetch(ptr.add(off + 128) as *const i8, _MM_HINT_T0);
                _mm_prefetch(ptr.add(off + 192) as *const i8, _MM_HINT_T0);
            }
            off += 256;
        }
        while off < bytes {
            // SAFETY: as above, `off < bytes`.
            unsafe { _mm_prefetch(ptr.add(off) as *const i8, _MM_HINT_T0) };
            off += 64;
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (ptr, bytes);
}

/// The first index in `0..n` for which `below` is false, or `n`, given
/// `below` true for a prefix: `partition_point`, with each step a mask
/// and not a branch. Written as a select the compiler turned it back
/// into a branch, and a mask it cannot; measured on the probe's E at a
/// hundred thousand keys and three hundred, six rounds interleaved, it
/// moved nothing the machine's own predictor was not already hiding,
/// and it stays because the ordered index's doc says the top search
/// selects, which it now does. `below` is asked only of indices in
/// `0..n`, which a caller's unchecked read may rest on
/// (`OrdIndex::seek_exact_planned`).
#[inline(always)]
pub(crate) fn select_lower_bound(n: usize, below: impl Fn(usize) -> bool) -> usize {
    let mut lo = 0usize;
    let mut len = n;
    while len > 1 {
        let half = len / 2;
        lo += half & usize::from(below(lo + half - 1)).wrapping_neg();
        len -= half;
    }
    lo + usize::from(len == 1 && below(lo))
}

/// The wide form in a slot, for writing, and `None` for any other form or
/// an empty slot. The slot is looked at through a shared borrow first:
/// `Arc::make_mut` proves its uniqueness with a locked exchange on the
/// weak count before it can look, and a scan asked it of every block it
/// walked to find the one in a thousand that was wide, 4% of the scan mix
/// and 2% of the pass after a burst at three hundred thousand keys.
pub(super) fn wide_mut(slot: &mut Option<std::sync::Arc<Cached>>) -> Option<&mut Cached> {
    if matches!(slot.as_deref(), Some(Cached::Wide(_))) {
        slot.as_mut().map(std::sync::Arc::make_mut)
    } else {
        None
    }
}

/// PROTOTYPE: a form's own buffers pulled toward the core, without the
/// partition's records a walk would also want: what a splice needs,
/// whose lower bound over the entries and the keys is six dependent
/// misses into two cold allocations.
pub(super) fn prefetch_form(form: &Cached) {
    match form {
        Cached::Block(blk) => blk.prefetch(),
        Cached::Sparse(sb) => sb.prefetch(),
        Cached::Clean | Cached::Wide(_) => {}
    }
}

/// A scan that ends at a key walks a page at a time and stops in the page
/// its end is in: what it walks past the end is counted, since its answer is
/// the same however far it goes on.
#[cfg(test)]
mod range_walk {
    use super::*;

    #[test]
    fn a_scan_stops_in_the_page_its_end_is_in() {
        let d = std::env::temp_dir().join(format!("supdb-next-rangewalk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(&d, Options::default()).unwrap();
        let key = |i: u32| format!("k{i:06}").into_bytes();
        for i in 0..20_000 {
            db.append(&key(i), b"v");
        }
        db.commit().unwrap();
        for kept in [0, 1, 15, 16, 17, 100, 5000] {
            let to = key(1000 + kept);
            let asked = std::cell::Cell::new(0usize);
            let past = std::cell::Cell::new(0usize);
            let within = |k: &[u8]| {
                asked.set(asked.get() + 1);
                past.set(past.get() + usize::from(k >= to.as_slice()));
                k < to.as_slice()
            };
            let mut n = 0;
            let entered = db.enter();
            let r = entered
                .r
                .scan_below(&key(1000), within, usize::MAX, |_, _| n += 1);
            assert_eq!(entered.finish_apart(r).unwrap(), kept as usize);
            assert_eq!(n, kept);
            assert_eq!((asked.get(), past.get()), (kept as usize + 1, 1), "{kept}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod copy_claim {
    use super::*;

    #[test]
    fn a_copys_claim_answers_for_the_partition_its_build_read_alone() {
        let mut blk = CachedBlock {
            identity: true,
            identity_of: KeySeq(7),
            ..CachedBlock::default()
        };
        assert!(
            blk.identity_for(KeySeq(7)),
            "the partition it was built over"
        );
        assert!(
            !blk.identity_for(KeySeq(8)),
            "a partition a rewrite of other keys made of it"
        );
        blk.identity = false;
        assert!(
            !blk.identity_for(KeySeq(7)),
            "no claim, cleared by an insert"
        );
    }

    /// The checked profile's comparison of a copy converted from a form
    /// with the one built from the sources holds the claim to the
    /// partition: a converted copy that claims the records of another
    /// partition than the build's does not agree with it, though both
    /// claim some.
    #[cfg(debug_assertions)]
    #[test]
    fn a_copy_agrees_with_a_build_only_where_it_claims_the_builds_partition() {
        let built = CachedBlock {
            identity: true,
            identity_of: KeySeq(7),
            ..CachedBlock::default()
        };
        let of = |identity, identity_of| CachedBlock {
            identity,
            identity_of,
            ..CachedBlock::default()
        };
        assert!(
            of(true, KeySeq(7)).agrees(&built),
            "the same partition's records"
        );
        assert!(
            !of(true, KeySeq(8)).agrees(&built),
            "another key sequence's records"
        );
        assert!(
            !of(false, KeySeq(7)).agrees(&built),
            "no claim where the build has one"
        );
        assert!(
            of(true, KeySeq(8)).agrees(&of(false, KeySeq(7))),
            "the build claims nothing"
        );
    }
}

/// The copy a settle's patch of the key at `cut` looks at by its rank, and
/// the entry: block `b`'s form where it is a copy that claims some
/// partition's records, of the partition the table stands over
/// (`CachedBlock::identity_for`), and the cut is the key's own record's:
/// the entry the patch writes. `None` for every other form and cut, a
/// claim of the partition before a rewrite among them, where the patch
/// compares the entry its rank names before it takes it or searches the
/// form (`Reader::splice_run`). For the hints ahead of the patch alone.
pub(super) fn copy_entry_at(table: &BlockTable, b: u32, cut: u32) -> Option<(&CachedBlock, usize)> {
    if cut == LAZY_CUT || cut & 1 == 0 {
        return None;
    }
    let Some(Cached::Block(blk)) = table.slots.get(b as usize)?.as_deref() else {
        return None;
    };
    let j = ((cut >> 1) as usize).checked_sub(b as usize * CACHE_BLOCK)?;
    (blk.identity_for(table.keyseq) && j < blk.len()).then_some((blk, j))
}

/// What a walk asks for of a packed copy from the entry it starts at
/// (`CachedBlock::prefetch_span`): a kilobyte and a half, a dozen records
/// of the suite's shape, behind which the stream runs on its own.
pub(super) const PACKED_ASK: usize = 1536;

/// How far into the partition's records a walk's prefetch reaches, in
/// bytes from the walk's first record: the lines are asked for at once,
/// and a core holds a dozen or so line fills in flight, so a span of
/// sixty-four lines stalls the asking thread on the fills it cannot start
/// -- a tenth of ycsb-E's samples at a hundred thousand keys sat on the
/// prefetch instructions themselves. 4096 is the span the rows have
/// measured, and a kilobyte read E 1.02x at a hundred thousand keys with
/// the drained lag point 0.87x, and the plain scan 0.85x at three hundred
/// thousand: no direction held at both rungs.
pub(super) const SCAN_PREFETCH_BYTES: usize = 4096;

/// The lines a walk of `form` over the partition's ranks `from` to `n`
/// on will read, asked for ahead of it: the form's own, and for a form
/// walked in the partition the records' span, its end put at the mean
/// record length times the ranks, since a read of the directory is a load
/// the hint waits for before it can issue. Issuing them was 6% of ycsb-E's
/// time at ten thousand keys; at three hundred thousand keys, where the
/// store is past the cache, the lag passes read 0.80-0.93x and E 0.97x
/// without them.
pub(super) fn prefetch_block(
    blob: Option<&Blob<MmapBytes>>,
    form: &Cached,
    at: Option<usize>,
    from: usize,
    n: usize,
    copy_span: Option<bool>,
    packed_at: Option<(usize, bool)>,
) {
    // The partition's records are asked for only where the walk will read
    // them raw: under the form file the walk's pages are the form's, which
    // asks for them itself (`ZFile::ask_ahead`), and the directory read the
    // span needs is a touch of the raw index.
    let ranks = || {
        let Some(blob) = blob else { return };
        blob.prefetch_ranks_est(from, n, SCAN_PREFETCH_BYTES);
    };
    match form {
        // By span (`Options::copy_prefetch_span`) where the walk takes
        // its entry without a search: by rank in an identity copy, or at
        // the block's first where it walks in from the block before
        // (`copy_span` says which).
        // A packed copy by the span from the entry its walk starts at
        // (`packed_at`, and whether the walk takes that entry only where
        // the copy's entries are its block's records): one stream, so the
        // lines the walk reads first are the whole of the ask.
        Cached::Block(blk) if blk.fixed.is_some() => match packed_at {
            Some((i, by_rank)) if blk.identity || !by_rank => blk.prefetch_span(i, n),
            _ => blk.prefetch(),
        },
        Cached::Block(blk) => match (at, copy_span) {
            (Some(i), Some(enters)) if (blk.identity || enters) && !blk.wide => {
                blk.prefetch_span(i, n)
            }
            _ => blk.prefetch(),
        },
        Cached::Sparse(sb) => {
            sb.prefetch();
            ranks();
        }
        Cached::Clean => ranks(),
        Cached::Wide(_) => {}
    }
}

/// PROTOTYPE: what the cache knows about a block.
#[derive(Clone)]
pub(super) enum Cached {
    /// No unsealed key falls in it: the partition's own records are the
    /// answer, walked directly.
    Clean,
    /// A few overlay keys fall in it, each resolved once: the rank it
    /// cuts the partition's walk at, whether that rank is the key itself,
    /// and its values, copied. The block is walked in the partition with
    /// these slipped in at their cuts, so the walk restarts only where a
    /// key falls and reads nothing from the pieces or the memtable. The
    /// values were references into their sources once: at thirty million
    /// keys each emission was a read into a piece's cold page, half a
    /// microsecond, and a sparse walk cost 2.5x a copy's.
    Sparse(SparseBlock),
    /// Dense with unsealed keys: one merged copy, walked without a merge.
    Block(CachedBlock),
    /// PROTOTYPE: too many keys above the partition to hold as either --
    /// the last block of the last partition, whose range is open above
    /// and collects every key inserted past the end -- or more bytes of
    /// values than a form copies (`form_room`, `FORM_RUN_MAX`). Its sources are
    /// sorted already, so a scan seeks each of them to its start and
    /// merges only the entries it walks; the block keeps just the filed
    /// keys in key order, and a write never drops it, since it holds no
    /// value. Before this the block was a copy of every such key, rebuilt
    /// after every inserting commit: 7 MB and 12 ms a rebuild by the end
    /// of ycsb-E on a store of three million keys.
    Wide(WideBlock),
}

/// PROTOTYPE: a wide block's filed keys in key order, and how many of
/// the block's filed entries that order covers; the rest are merged in
/// at the next walk.
#[derive(Default, Clone)]
pub(super) struct WideBlock {
    pub(super) sorted: Vec<(u32, u32)>,
    pub(super) seen: usize,
    /// PROTOTYPE: wide by the covered rule rather than by its count of
    /// keys, so a second touch copies it; and the touches so far.
    pub(super) covered: bool,
    pub(super) walks: u32,
    /// The keys the walks so far merged: the rent a copy is weighed
    /// against (`Reader::wide_copy_pays`).
    pub(super) rent_keys: u64,
    /// Wide because a form of the block would copy more bytes than one may
    /// (`FORM_RUN_MAX`, `form_room`), so no count of walks buys a copy.
    pub(super) heavy: bool,
    /// Wide, and `heavy`, because the handle had no room for a form
    /// (`Reader::short_of_room`): built once it has (`Reader::room_now`).
    pub(super) short: bool,
    pub(super) counted_by: CountedBy,
}

/// PROTOTYPE: keys above the partition, as `overlay_count` counts them,
/// past which a block is walked as a merge instead of built.
pub(super) const WIDE: usize = 4 * CACHE_BLOCK;

/// The blocks a caller's handle has to have room for before it builds any
/// (`Reader::no_room`).
pub(super) const SHARE_BLOCKS: usize = 4;

/// Of the blocks a caller's handle that holds its part of the cache's
/// budget comes to, the one in this many it builds a form of.
pub(super) const SHARE_TURNS: u32 = 8;

/// The least the forms kept for pins may come to where the cache has no
/// budget (`Reader::held_forms_past`).
pub(super) const HELD_FORMS_LEAST: usize = 4 << 20;

/// PROTOTYPE: a sparse block's keys above the partition, resolved once:
/// each key's bytes, where it cuts the walk, and its values, copied at the
/// build from the partition, a piece or a memtable. The form names no source,
/// so it holds over a state in which a merge has replaced the piece a value
/// came from (`Reader::carry_tables`). A walk over the block touches three
/// allocations however many keys it has.
#[derive(Default, Clone)]
pub(super) struct SparseBlock {
    pub(super) keys: Vec<u8>,
    pub(super) ents: Vec<DeltaEnt>,
    /// Every delta's values, each behind a u32 length, as `CachedBlock`
    /// holds its runs.
    pub(super) vals: Vec<u8>,
    /// The deltas and the bytes of their values the form held when a copy of
    /// its block came to more than a form holds; none where no copy was
    /// refused over the records the form's cuts name
    /// (`SparseBlock::refuse_copy`).
    pub(super) refused: Option<(u32, u32)>,
    pub(super) counted_by: CountedBy,
}

/// Room for `need` more in a buffer that is full, for a form kept to fit
/// (`Options::forms_to_fit`): a quarter of what the buffer holds, and not
/// less than one more `need`, so the write after this one finds its room
/// too. Doubling left half of a buffer empty after its last growth, and
/// a growth at every write would have copied a form that a burst patches
/// forty times forty times over.
pub(super) fn fit_room<T>(v: &mut Vec<T>, need: usize) {
    if v.len() + need > v.capacity() {
        v.reserve_exact(need + (v.len() / 4).max(need));
    }
}

/// PROTOTYPE: one key of a sparse block: where its key sits in the
/// block's keys, the first rank of the partition's records not below it,
/// whether that rank is the key itself -- whose values are then in the
/// run already and which the walk steps over -- and its run in `vals`.
#[derive(Clone, Copy)]
pub(super) struct DeltaEnt {
    pub(super) key: (u32, u32),
    pub(super) cut: u32,
    pub(super) same: bool,
    pub(super) run: (u32, u32),
}

impl DeltaEnt {
    /// Whether the key holds a value: one whose values a delete took keeps
    /// its entry, with an empty run, for the cut it names.
    #[inline]
    pub(super) fn holds_values(&self) -> bool {
        self.run.1 != 0
    }
}

impl SparseBlock {
    /// The entry of a key whose cut and sameness the resolve found, and
    /// whether it is there: the entries sort by key, which is by cut,
    /// then the inserts below a record before the record's own update,
    /// then by key among the inserts at one cut. So the search probes
    /// the entries alone, two words each, and reads a key only among the
    /// inserts at the key's cut, where a search by key read a key out of
    /// the second buffer at every probe: six dependent misses into two
    /// buffers a patch, over a burst whose every write patches a sparse
    /// form before the thread has slack to convert one.
    pub(super) fn find_at_cut(&self, cut: u32, same: bool, key: &[u8]) -> (usize, bool) {
        let i = self.ents.partition_point(|e| (e.cut, e.same) < (cut, same));
        if same {
            let found = i < self.ents.len() && self.ents[i].cut == cut && self.ents[i].same;
            return (i, found);
        }
        // The keys that share the cut, in key order: searched, not walked.
        // The keys past a partition's end all share its last cut, and E's
        // inserts at ten million keys were eight thousand of them in one
        // block, each walked past every one before it.
        let j = i + self.ents[i..].partition_point(|e| e.cut == cut && !e.same);
        let run = &self.ents[i..j];
        if let Some(last) = run.last() {
            // The common case for a run of inserts above every key: past
            // the last entry in one compare.
            if key_cmp(self.key(last), key) == Ordering::Less {
                return (j, false);
            }
        }
        let k = run.partition_point(|e| key_cmp(self.key(e), key) == Ordering::Less);
        let found = k < run.len() && key_cmp(self.key(&run[k]), key) == Ordering::Equal;
        (i + k, found)
    }
    /// An empty form with room for `ROOM_AT_BIRTH` deltas of a key and a
    /// run like these, for the splices that make a form a delta at a
    /// time; a build sizes its own from the count it has. Not the dense
    /// count at birth: most forms a mix leaves hold a delta or two, and
    /// at thirty million keys the difference is the page cache's. To fit
    /// (`Options::forms_to_fit`), `ROOM_AT_BIRTH_FIT`.
    pub(super) fn with_room(key_len: usize, run_len: usize, fit: bool) -> SparseBlock {
        let n = if fit {
            ROOM_AT_BIRTH_FIT
        } else {
            ROOM_AT_BIRTH
        };
        SparseBlock {
            keys: Vec::with_capacity(n * key_len.max(16)),
            ents: Vec::with_capacity(n),
            vals: Vec::with_capacity((n * (run_len + 8)).min(FORM_HEADROOM).max(run_len)),
            refused: None,
            counted_by: CountedBy::new(),
        }
    }
    /// The deltas held and the bytes of their runs, a replaced run's not
    /// counted.
    fn holds(&self) -> (u32, u32) {
        let bytes = self.ents.iter().map(|e| e.run.1).sum();
        (self.ents.len() as u32, bytes)
    }
    /// A copy of the block came to more than a form holds: none is asked
    /// for again until one could come to less (`copy_refused`).
    pub(super) fn refuse_copy(&mut self) {
        self.refused = Some(self.holds());
    }
    /// Whether a copy of the block was refused for its bytes and would be
    /// again: the form holds the keys it held then, in as many bytes or
    /// more. A key more may mask a longer record, and a rewrite of the
    /// partition clears the refusal with the cuts (`Reader::recut_sparse`).
    pub(super) fn copy_refused(&self) -> bool {
        self.refused.is_some_and(|(ents, bytes)| {
            let now = self.holds();
            now.0 == ents && now.1 >= bytes
        })
    }
    /// Room for one more delta of a key and a run like these: a buffer
    /// that is full grows to the dense count at once, and past it by
    /// doubling, as a `Vec` does -- a form the fill has not yet rebuilt
    /// as a copy grows on through the dense count, and growing it a
    /// delta at a time there was a reallocation a write.
    pub(super) fn room(&mut self, key_len: usize, run_len: usize) {
        fn grow<T>(v: &mut Vec<T>, need: usize, dense: usize) {
            if v.len() + need > v.capacity() {
                let target = dense.max(2 * v.capacity()).max(v.len() + need);
                v.reserve_exact(target - v.len());
            }
        }
        grow(&mut self.ents, 1, CACHE_DENSE);
        grow(&mut self.keys, key_len, CACHE_DENSE * key_len.max(16));
        grow(
            &mut self.vals,
            run_len,
            (CACHE_DENSE * (run_len + 8)).min(FORM_HEADROOM),
        );
    }
    /// The three buffers shrunk to what they hold, where a build asked
    /// for more than it filled (`Options::forms_to_fit`).
    pub(super) fn fit(&mut self) {
        self.keys.shrink_to_fit();
        self.ents.shrink_to_fit();
        self.vals.shrink_to_fit();
    }
    /// PROTOTYPE: the block's three buffers toward the core ahead of a
    /// walk, as a copy's; the lower bound over the deltas is the same
    /// dependent misses into two of them.
    pub(super) fn prefetch(&self) {
        prefetch_lines(
            self.ents.as_ptr() as *const u8,
            self.ents.len() * std::mem::size_of::<DeltaEnt>(),
        );
        prefetch_lines(self.keys.as_ptr(), self.keys.len());
        prefetch_lines(self.vals.as_ptr(), self.vals.len().min(1024));
    }
    pub(super) fn key(&self, e: &DeltaEnt) -> &[u8] {
        &self.keys[e.key.0 as usize..(e.key.0 + e.key.1) as usize]
    }
    /// The value of a key that holds one alone, the common key: known by one
    /// compare, its length against the bytes left of its run.
    #[inline(always)]
    pub(super) fn one_value(&self, e: &DeltaEnt) -> Option<&[u8]> {
        let run = &self.vals[e.run.0 as usize..(e.run.0 + e.run.1) as usize];
        let (len, value) = run.split_first_chunk()?;
        (u32::from_le_bytes(*len) as usize == value.len()).then_some(value)
    }
    /// `each_value` of a key that holds none or several. Out of line, so that
    /// the walk of the deltas has no loop inside its own to keep its place
    /// on the stack for.
    #[cold]
    #[inline(never)]
    pub(super) fn values_of<F: FnMut(&[u8])>(&self, e: &DeltaEnt, f: &mut F) {
        self.each_value(e, f);
    }
    pub(super) fn each_value<F: FnMut(&[u8])>(&self, e: &DeltaEnt, mut f: F) {
        let run = &self.vals[e.run.0 as usize..(e.run.0 + e.run.1) as usize];
        let mut p = 0usize;
        while p + 4 <= run.len() {
            let n = u32::from_le_bytes(run[p..p + 4].try_into().expect("four")) as usize;
            p += 4;
            f(&run[p..p + n]);
            p += n;
        }
    }
}

impl Cached {
    /// The entries a form that copies values holds, and the bytes of the
    /// keys and values it holds them in, dead ones included.
    pub(super) fn copied(&self) -> (usize, usize) {
        match self {
            Cached::Clean | Cached::Wide(_) => (0, 0),
            Cached::Sparse(b) => (b.ents.len(), b.keys.len() + b.vals.len()),
            Cached::Block(b) => (b.len(), b.keys.len() + b.vals.len()),
        }
    }

    /// What the block's buffers have allocated, by capacity, where `bytes`
    /// counts what they hold: the memory the form costs, which is what a
    /// bound on the process is spent in.
    pub(super) fn cap_bytes(&self) -> usize {
        match self {
            Cached::Clean => 0,
            Cached::Sparse(b) => {
                b.keys.capacity()
                    + b.ents.capacity() * std::mem::size_of::<DeltaEnt>()
                    + b.vals.capacity()
            }
            Cached::Block(b) => b.keys.capacity() + b.vals.capacity() + b.ents.capacity() * 16,
            Cached::Wide(w) => w.sorted.capacity() * 8,
        }
    }

    /// Which retirement the form's bytes are counted with: none of its own
    /// for `Clean`, which has no bytes.
    pub(super) fn counted_by(&self) -> Option<&CountedBy> {
        match self {
            Cached::Clean => None,
            Cached::Sparse(b) => Some(&b.counted_by),
            Cached::Block(b) => Some(&b.counted_by),
            Cached::Wide(w) => Some(&w.counted_by),
        }
    }

    /// PROTOTYPE: what the block holds beyond its slot, for the budget.
    pub(super) fn bytes(&self) -> usize {
        match self {
            Cached::Clean => 0,
            Cached::Sparse(b) => b.keys.len() + b.ents.len() * 24 + b.vals.len(),
            Cached::Block(b) => b.keys.len() + b.vals.len() + b.ents.len() * 16,
            Cached::Wide(w) => w.sorted.len() * 8,
        }
    }
}

/// What a census has counted already, by address, so that a structure
/// shared between owners is counted once, by the first owner reached
/// (`Reader::memory_census`).
#[derive(Default)]
pub(super) struct CensusSeen {
    pub(super) forms: std::collections::HashSet<usize>,
    pub(super) mems: std::collections::HashSet<usize>,
    pub(super) snaps: std::collections::HashSet<usize>,
    pub(super) arenas: std::collections::HashSet<usize>,
    pub(super) caches: std::collections::HashSet<usize>,
}

/// Forms counted by kind -- clean, sparse, copy, wide -- how many, the
/// bytes the budget counts in them and the bytes their buffers have
/// allocated.
#[derive(Default, Clone, Copy)]
pub(super) struct FormTally {
    pub(super) n: [u64; 4],
    pub(super) len: [u64; 4],
    pub(super) cap: [u64; 4],
}

impl FormTally {
    pub(super) const KINDS: [&'static str; 4] = ["clean", "sparse", "copy", "wide"];

    pub(super) fn add(&mut self, c: &Cached) {
        let k = match c {
            Cached::Clean => 0,
            Cached::Sparse(_) => 1,
            Cached::Block(_) => 2,
            Cached::Wide(_) => 3,
        };
        self.n[k] += 1;
        self.len[k] += c.bytes() as u64;
        self.cap[k] += c.cap_bytes() as u64;
    }

    pub(super) fn cap_total(&self) -> u64 {
        self.cap.iter().sum()
    }

    pub(super) fn put(&self, out: &mut Vec<(String, u64)>, pre: &str) {
        for (k, name) in Self::KINDS.iter().enumerate() {
            if self.n[k] == 0 {
                continue;
            }
            out.push((format!("{pre}_{name}_n"), self.n[k]));
            if k > 0 {
                out.push((format!("{pre}_{name}_len"), self.len[k]));
                out.push((format!("{pre}_{name}_cap"), self.cap[k]));
            }
        }
    }
}

/// The most bytes of one key's values, each behind its length, a form
/// copies. An append to a key writes the key's whole run into its block's
/// form again, so a run past this is walked in its sources instead: the
/// block is held wide (`WideBlock::heavy`).
pub(super) const FORM_RUN_MAX: usize = 256 << 10;

/// The most bytes of keys and values a form of `entries` keys is built to
/// hold: two mebibytes, or a kibibyte an entry where a block collected more
/// keys than its records, and never more than its 32-bit offsets reach.
/// Patches may take it to twice that (`Reader::splice_run`), so a form
/// built near the bound is not built again at each write.
pub(super) fn form_room(entries: usize) -> usize {
    entries
        .saturating_mul(1 << 10)
        .clamp(FORM_BYTES_MIN, FORM_BYTES_MAX)
}
pub(super) const FORM_BYTES_MIN: usize = 2 << 20;
const FORM_BYTES_MAX: usize = 1 << 30;
// Twice the bound, and the length word a value gains where a packed copy is
// unpacked beside at least a byte of its record, stay under 4 GiB.
const _: () = assert!(FORM_BYTES_MAX as u64 * 2 + FORM_RUN_MAX as u64 <= u32::MAX as u64);

/// Of the block cache's budget, the one part in this many the copy of a
/// block past the wide bound may stay at, built and as patches grow it
/// (`Reader::copy_part`).
pub(super) const COPY_PART: usize = 8;

/// The most a wide block's copy takes an entry it merges while it is built
/// (`BuildCtx::materialize`), given back when it is, but for values longer
/// than the room for them: the overlay's entry and its piece's key, and the
/// copy's key, place and values, the values twice where a packed copy is
/// unpacked (`CopyBuild`, whose buffers `BuildCtx::copy_block` sizes). The
/// lists the overlay is merged from come to less, and are gone by then.
pub(super) const COPY_ENTRY_PEAK: usize = size_of::<Over<'_>>()
    + size_of::<(&[u8], usize, usize, u32)>()
    + 16
    + size_of::<[u32; 4]>()
    + 2 * 128;

/// The most keys of a wide block a scan's walk assembles at once: a scan
/// of more goes on from the last of them, as past any window cut short
/// (`Overlay::cut`).
pub(super) const WIDE_WINDOW: usize = 4096;

/// The headroom, in bytes, a sparse form's values are given for runs still
/// to come: sixteen of a long run is room no form will fill.
const FORM_HEADROOM: usize = 64 << 10;

/// PROTOTYPE: overlay keys in a block from which a merged copy pays;
/// below it the block is resolved deltas over the partition's own walk.
/// Measured on ycsb-E at 300k keys: copying every block with an unsealed
/// key held 31 MB and ran slower than copying only the blocks with eight
/// or more, since a block the Zipfian tail touches once or twice never
/// repays its copy, and copying by touch count instead was slower still.
/// At thirty million, on the store A, F and D leave -- 82 pieces, most
/// blocks with a few overlay keys and a tenth with eight or more --
/// sixteen built E's first pass 6-13% faster than eight at half the
/// memory and tied its second; sixty-four lost 10% on the first and a
/// quarter on the second, a walk cut every few keys costing more than
/// the copy it saves. Rounds interleaved, one machine.
pub(super) const CACHE_DENSE: usize = 16;

/// A filed key's cut not yet resolved: the build that reads the block resolves it (`BuildCtx::filed_cuts`), and a
/// block held wide passes it to its walk as the overlay's unknown cut,
/// which the walk places by key. No resolved cut is this, since a cut packs
/// a rank under the key count, shifted, with one bit beside it.
pub(super) const LAZY_CUT: u32 = u32::MAX;
// A raw partition's block is named by the ordered index's samples
// (`Options::settle_lazy_raw`), one at every block's first rank.
const _: () = assert!(crate::ordindex::TOP_STRIDE == CACHE_BLOCK);

/// Deltas a sparse form made by a splice has room for at birth; full, it
/// grows to `CACHE_DENSE` at once and doubles from there (`SparseBlock::room`).
pub(super) const ROOM_AT_BIRTH: usize = 4;

/// The same kept to fit (`Options::forms_to_fit`): the delta the form is
/// born with and one more. The form then grows by a quarter at a time
/// (`fit_room`), so what it holds is most of what it costs from the
/// start.
pub(super) const ROOM_AT_BIRTH_FIT: usize = 2;

/// How many operation ends, of any engine thread, skip the sweep of the
/// retired snapshots and forms while the number waiting is the number the
/// last sweep left (`Options::forms_fit_sweep`) before one sweeps again:
/// the same number says a reader's pin held them, and says nothing of
/// whether the pin has gone.
pub(super) const FIT_SWEEP_RETRY: u32 = 64;

/// The most live tables `State::replaced` keeps.
pub(super) const REPLACED_CAP: usize = 8;

/// `Shared::kept_hold`'s bits for `Db::look_inside_a_freeze`: the writer's
/// freeze after it read where the look stands, and the upkeep thread's
/// look before it stores its position and after it trimmed.
pub(super) const KEPT_HOLD_FREEZE: u8 = 4;
pub(super) const KEPT_HOLD_LOOK_STORE: u8 = 8;
pub(super) const KEPT_HOLD_LOOK_TRIMMED: u8 = 16;
/// `Shared::kept_holding`'s mark that the freeze held published after the
/// look stored and trimmed.
pub(super) const KEPT_CHAINED: u8 = 32;
/// `Shared::kept_hold`'s bit for the writer held between the two reads of
/// its ask, in place of the freeze's (`Db::look_inside_a_freeze`).
pub(super) const KEPT_HOLD_ASK: u8 = 64;
/// `Shared::kept_hold`'s bit for a quiet sweep held between its sweep and
/// its look at the pins (`Reader::hold_quiet_sweep`).
pub(super) const KEPT_HOLD_QUIET: u8 = 128;

/// What a publish keeps in `State::replaced`: the tables live from the
/// upkeep's last look, `from` (`u64::MAX` before any), on, within `bytes`
/// (`Options::upkeep_keep_bytes`).
#[derive(Clone, Copy)]
pub(super) struct Keep {
    pub(super) from: u64,
    pub(super) bytes: u64,
}

/// PROTOTYPE: records a block spans. A scan of the suite's length touches
/// one or two.
pub(super) const CACHE_BLOCK: usize = 64;

/// PROTOTYPE: one key of a block's overlay, the sources above the
/// partition that hold it: the memtables (`sk`, folded from the
/// snapshot's runs) and
/// level-0 pieces (`pieces`: the piece's index among the store's level-0
/// segments, oldest first, and the key's rank in it).
pub(super) struct Over<'a> {
    pub(super) key: &'a [u8],
    pub(super) sk: Option<UKey>,
    /// The key's rank in the partition, shifted left one with the low bit
    /// for an equal partition key, or `u32::MAX` when no source carried
    /// it and the build searches.
    pub(super) cut: u32,
    /// The key's entries in `Overlay::held`, contiguous: piece index and
    /// rank, oldest piece first.
    pub(super) pieces: std::ops::Range<u32>,
}

/// PROTOTYPE: a block's keys above the partition, in order, and the piece
/// entries they refer to, in one list so a key allocates nothing.
pub(super) struct Overlay<'a> {
    pub(super) over: Vec<Over<'a>>,
    /// Key, piece index, rank in the piece, and the key's cut from the
    /// piece's ranks or `u32::MAX`.
    pub(super) held: Vec<(&'a [u8], usize, usize, u32)>,
    /// The snapshot whose runs the keys' `SnapKey`s name, and the slots
    /// written since its copy, whose runs are not read.
    pub(super) snap: &'a Snapshot,
    pub(super) stale: &'a SlotSet,
    /// A scan's window, cut short of the block (`BuildCtx::window_cut`): it
    /// holds every key of its sources up to its last and none past it, so
    /// a walk over it stops at its last key, and the scan resumes above.
    pub(super) cut: bool,
}

/// PROTOTYPE: what emitting an overlay key needs beyond the key: whether
/// any source holds a tombstone, and a scratch buffer for memtable chains.
pub(super) struct Emit {
    pub(super) tombs: bool,
    pub(super) scratch: Vec<usize>,
}

/// PROTOTYPE: what a block is built from: its partition and the store's
/// level-0 pieces, oldest first.
#[derive(Clone, Copy)]
pub(super) struct Sources<'a> {
    pub(super) seg: &'a Seg,
    pub(super) l0: &'a [std::sync::Arc<Seg>],
}

/// PROTOTYPE: a partition's block cache, with what every block's build
/// needs found once for the whole partition instead of by seeks per
/// block: where the level-0 pieces' keys and the snapshot's fall against
/// the block boundaries, and the keys created since the snapshot, filed
/// by block as they are written.
pub(super) struct BlockTable {
    /// Each block's form, shared with every handle that took it from the
    /// forms table (`SharedForms`) and made this handle's own by a
    /// copy-on-write the first time a settle touches it.
    pub(super) slots: Vec<Option<std::sync::Arc<Cached>>>,
    /// The same block held a second way, as a merged copy. No
    /// path promotes a block to one now; the writes and the census that
    /// drop and count them read it empty.
    pub(super) dense: Vec<Option<std::sync::Arc<Cached>>>,
    /// Entries reads have taken from each block since it was
    /// last written, which is what pays for a copy.
    pub(super) reads: Vec<u32>,
    /// The scan count when each block was last walked.
    pub(super) touched: Vec<u32>,
    /// Each block's index in `Db::built`, or `u32::MAX` when unlisted.
    pub(super) listed: Vec<u32>,
    /// How many keys the per-block lists hold, so a partition with no
    /// piece meeting it, no snapshot key in its range and nothing filed
    /// is known to be clean throughout without a look at any block.
    pub(super) filed: usize,
    /// The partition's last key, so an install can tell that keys written
    /// past it fall in the last block alone without reading the index.
    pub(super) last_key: Vec<u8>,
    /// Per level-0 piece meeting the partition's range: its index in the
    /// level, and the first rank not below each block's lower bound, one
    /// more for the partition's upper fence, so block `b` holds the
    /// piece's ranks `at[b]..at[b + 1]`.
    pub(super) pieces: PieceBounds,
    /// Per entry of `pieces`, the piece's ranks against this partition,
    /// taken when the table was made, or none when it has none against
    /// it and the cut is searched for instead.
    pub(super) piece_ranks: Vec<Option<std::sync::Arc<Vec<u32>>>>,
    /// The same over the snapshot of unsealed keys, for the snapshot
    /// `snap_gen` names; walked again when a rebuild replaces it. Taken
    /// at the first build that needs it and not when the table is made:
    /// a handle over complete canonical forms builds nothing, and the
    /// walk of the run against every boundary was the whole of its
    /// first scan's setup -- 16 us at ten thousand keys, 47 at thirty,
    /// a tenth of the threaded scan pass after the mixes at both.
    pub(super) snap_at: std::cell::OnceCell<TableBounds>,
    /// The snapshot's positions at the partition's two fences, which is
    /// what `clean_throughout` asks of the bounds: two searches.
    pub(super) snap_span: (u32, u32),
    /// The same over each of the snapshot's bases, the frozen tables' own
    /// runs, oldest first, empty past the bases there are.
    pub(super) fsnap_span: [(u32, u32); MAX_FROZEN],
    pub(super) snap_gen: u64,
    /// Live slots created since that snapshot, under the block their key
    /// falls in, in creation order, each with the cut the write's seek
    /// found.
    pub(super) added: Vec<Vec<(u32, u32)>>,
    /// Blocks built or patched since the last publish.
    pub(super) dirty: Vec<bool>,
    /// The blocks the writer has dropped a form of and marked in the state
    /// as a reader's to build (`Reader::retract_block`), for as long as it
    /// holds no form of them again. The slot may be empty all the same: a
    /// landing that had copied it before the mark went in has replaced the
    /// state since. An empty slot of tables called complete is a clean
    /// block, so the next look at the log marks the new state too
    /// (`Reader::rebase_tables`).
    pub(super) marked: Vec<bool>,
    /// The blocks whose bytes a fill found damaged: no fill builds them
    /// again while this table stands (`Reader::block_not_made`), and a
    /// scan that walks one reads it and answers the damage.
    pub(super) unbuildable: Vec<u32>,
    /// The blocks a filed key may stand in that no record which reads places,
    /// each with the first of the partition's records it may be: a build of
    /// one answers that record's damage (`Reader::unplaced`).
    pub(super) unplaced: Vec<(u32, u32)>,
    /// The layout (`State::layout`) and the blob this table was built
    /// over: carried to a later state's partition of the same layout, and
    /// rebased where the blob is another -- a merge's rewrite over the
    /// same blocks -- since a sparse form splices at ranks in the records
    /// it was built against.
    pub(super) layout: u64,
    pub(super) blob: u64,
    /// The key sequence of the partition the table stands over
    /// (`Seg::keyseq`): what a copy's claim to its entries' ranks is held
    /// to (`CachedBlock::identity_for`). The blob's own id unless a merge
    /// rewrote the partition over its keys (`Options::identity_by_keys`).
    pub(super) keyseq: KeySeq,
    /// The table's per-block vectors, counted with every handle's
    /// (`StoreBytes::block_tables`) while it stands.
    pub(super) _charge: TableCharge,
}

/// The bytes a block table spends a block in the vectors that stand
/// beside every block (`BlockTable`): its form, its merged copy, its
/// reads, its scan mark, its place in the built list, its two flags and
/// the list of keys filed into it -- what the census's `tab_aux` counts.
pub(super) const TABLE_BYTES_A_BLOCK: u64 = (2
    * std::mem::size_of::<Option<std::sync::Arc<Cached>>>()
    + 3 * std::mem::size_of::<u32>()
    + 2 * std::mem::size_of::<bool>()
    + std::mem::size_of::<Vec<(u32, u32)>>()) as u64;

/// A block table's bytes counted in `StoreBytes::block_tables` from its making
/// to its drop.
pub(super) struct TableCharge {
    pub(super) to: std::sync::Arc<AtomicU64>,
    pub(super) bytes: u64,
}

impl TableCharge {
    pub(super) fn new(to: &std::sync::Arc<AtomicU64>, nblocks: usize) -> TableCharge {
        let bytes = nblocks as u64 * TABLE_BYTES_A_BLOCK;
        to.fetch_add(bytes, AtomicOrdering::Relaxed);
        TableCharge {
            to: to.clone(),
            bytes,
        }
    }
}

impl Drop for TableCharge {
    fn drop(&mut self) {
        self.to.fetch_sub(self.bytes, AtomicOrdering::Relaxed);
    }
}

/// The bytes the build of a wide block's copy may take, counted in
/// `Shared::copies_building` until it is dropped (`Reader::copy_room`).
pub(super) struct CopyRoom {
    to: std::sync::Arc<AtomicUsize>,
    bytes: usize,
}

impl CopyRoom {
    /// `bytes` more in the count, unless that takes it past `most`.
    pub(super) fn take(
        to: &std::sync::Arc<AtomicUsize>,
        bytes: usize,
        most: usize,
    ) -> Option<CopyRoom> {
        let (set, get) = (AtomicOrdering::Relaxed, AtomicOrdering::Relaxed);
        to.try_update(set, get, |held| {
            held.checked_add(bytes).filter(|&all| all <= most)
        })
        .ok()?;
        Some(CopyRoom {
            to: to.clone(),
            bytes,
        })
    }
}

impl Drop for CopyRoom {
    fn drop(&mut self) {
        self.to.fetch_sub(self.bytes, AtomicOrdering::Relaxed);
    }
}

impl BlockTable {
    /// Whether a fill found block `b` damaged. One test of an empty list
    /// in every store with no damage.
    #[inline]
    pub(super) fn is_unbuildable(&self, b: usize) -> bool {
        !self.unbuildable.is_empty() && self.unbuildable.contains(&(b as u32))
    }

    /// The keys filed since a snapshot that a newer one holds let go, and what
    /// was kept about them.
    pub(super) fn unfile(&mut self) {
        for list in &mut self.added {
            list.clear();
        }
        self.filed = 0;
        self.unplaced.clear();
    }

    /// The lost record that keeps block `b` from being built, where a key filed
    /// may stand in the block and none says so (`unplaced`).
    #[inline]
    pub(super) fn lost_over(&self, b: usize) -> Option<usize> {
        let at = self.unplaced.iter().find(|&&(u, _)| u as usize == b)?;
        Some(at.1 as usize)
    }

    /// PROTOTYPE: nothing above the partition anywhere in its range: no
    /// piece meets it, the snapshot's run over it is empty, and nothing
    /// was filed since. A scan then walks the partition's records as the
    /// bulk walk does, with no block touched.
    pub(super) fn clean_throughout(&self) -> bool {
        self.pieces.is_empty()
            && self.filed == 0
            && self.snap_span.0 == self.snap_span.1
            && self.fsnap_span.iter().all(|s| s.0 == s.1)
    }

    /// The bounds of the snapshot's live run and of each of its bases,
    /// walked now if this table has not yet.
    pub(super) fn snap_at(
        &self,
        rd: &Reader,
        seg: &Seg,
        unsealed: &Snapshot,
    ) -> Result<&TableBounds> {
        if let Some(at) = self.snap_at.get() {
            return Ok(at);
        }
        let at = TableBounds::of(rd, seg, self.slots.len(), unsealed)?;
        let _ = self.snap_at.set(at);
        Ok(self.snap_at.get().expect("just set"))
    }

    /// The bases' spans over `seg`, oldest first, empty past them.
    pub(super) fn base_spans(seg: &Seg, unsealed: &Snapshot) -> [(u32, u32); MAX_FROZEN] {
        let mut spans = [(0, 0); MAX_FROZEN];
        for (span, base) in spans.iter_mut().zip(&unsealed.bases) {
            *span = BuildCtx::snap_span(seg, base);
        }
        spans
    }

    /// The bounds dropped for a snapshot that replaced the one they
    /// were walked over: the spans taken again, the bounds at the next
    /// build. Out of line (`BuildCtx::overlay_window` says why).
    #[inline(never)]
    pub(super) fn resnap(&mut self, seg: &Seg, unsealed: &Snapshot, gen: u64) {
        self.snap_at = std::cell::OnceCell::new();
        self.snap_span = BuildCtx::snap_span(seg, unsealed);
        self.unbase(seg, unsealed);
        self.snap_gen = gen;
    }

    /// The bases a landing retired dropped from the bounds, the rest moved
    /// to the front, and the spans taken again over `unsealed`'s bases, the
    /// ones it kept. Bounds of fewer bases than it kept are of a snapshot
    /// this one replaced, and are dropped whole.
    pub(super) fn unbase(&mut self, seg: &Seg, unsealed: &Snapshot) {
        self.fsnap_span = BlockTable::base_spans(seg, unsealed);
        if let Some(mut at) = self.snap_at.take() {
            if at.keep_last(unsealed.bases.len()) {
                let _ = self.snap_at.set(at);
            }
        }
    }

    /// Whether block `b` has a key above the partition, asked of a table
    /// that has its bounds: without them the unsealed keys of the snapshot
    /// count for nothing, and a block they lie over is taken for clean.
    pub(super) fn overlaid(&self, b: usize) -> bool {
        debug_assert!(self.snap_at.get().is_some(), "a count without the bounds");
        BuildCtx::overlay_count(self, b) > 0
    }
}

/// Where a snapshot's keys fall against a partition's block boundaries:
/// its live run's and each of its bases', oldest first. One value, set and
/// emptied whole, so that the bounds of one run are never read as saying
/// that another's were walked.
pub(super) struct TableBounds {
    pub(super) live: std::sync::Arc<SnapBounds>,
    /// None past the bases there are.
    pub(super) bases: [Option<std::sync::Arc<SnapBounds>>; MAX_FROZEN],
}

impl TableBounds {
    /// Each run's bounds from the run's own cache, or walked now.
    pub(super) fn of(
        rd: &Reader,
        seg: &Seg,
        nblocks: usize,
        unsealed: &Snapshot,
    ) -> Result<TableBounds> {
        let mut bases: [Option<std::sync::Arc<SnapBounds>>; MAX_FROZEN] = Default::default();
        for (at, base) in bases.iter_mut().zip(&unsealed.bases) {
            *at = Some(BuildCtx::snap_bounds(rd, seg, nblocks, base)?);
        }
        let live = BuildCtx::snap_bounds(rd, seg, nblocks, unsealed)?;
        Ok(TableBounds { live, bases })
    }

    /// The last `n` bases' bounds kept and moved to the front; false where
    /// there are fewer.
    pub(super) fn keep_last(&mut self, n: usize) -> bool {
        let had = self.bases.iter().flatten().count();
        let Some(retired) = had.checked_sub(n) else {
            return false;
        };
        self.bases[..had].rotate_left(retired);
        self.bases[n..].fill(None);
        true
    }
}

/// PROTOTYPE: where a sorted source's positions fall against a
/// partition's block boundaries: the first position not below each
/// block's lower bound, and last the first not below the partition's
/// upper fence, so block `b` holds positions `at[b]..at[b + 1]`. The two
/// fences are answered by `seek`; between them the source is walked with
/// `advance`, the first position from the one given not below a boundary
/// key, or the end given or the source's where none before it is, reading
/// each boundary key of the partition once. An open fence is the source's
/// start or end, never a compare against an empty slice.
///
/// With `by_heads` (`Options::bounds_by_heads`) a boundary whose head is
/// not the whole of its key is placed by the head where the head is
/// enough: the head brackets the key between two byte strings
/// (`OrdIndex::head_bracket`), every position below the lower is below the
/// key and every position at or above the upper is above it, and where
/// the source holds no key between the two the bound is the one position
/// both name, with no record read. Only where a key of the source falls
/// inside the bracket -- the boundary's own key written again, or a key
/// that shares its head -- is the record read, and the walk goes on from
/// the lower position. Whether one does is asked of the key at that position
/// alone: a head many keys of both sides share spans many boundaries, and a
/// walk to the upper from each is a walk of them all. The store's counters
/// take the boundaries placed by the head and the boundary records read,
/// whichever way the walk goes: with the option off every boundary whose
/// head is not its key is a record, and with it on only the ties are, so two
/// walks of one store read `records` against `placed + records`.
pub(super) fn block_bounds_of(
    seg: &Seg,
    nblocks: usize,
    len: usize,
    (by_heads, counts): (bool, &AskCounts),
    seek: impl Fn(&[u8]) -> usize,
    advance: impl Fn(usize, usize, &[u8]) -> usize,
    key_at: impl Fn(usize, &mut Vec<u8>) -> bool,
) -> Result<Vec<u32>> {
    counts.bounds_walks.fetch_add(1, AtomicOrdering::Relaxed);
    let mut at = Vec::with_capacity(nblocks + 1);
    let mut i = if seg.lo.is_empty() { 0 } else { seek(&seg.lo) };
    at.push(i as u32);
    let mut kbuf = Vec::new();
    let mut above = Vec::new();
    let (mut placed, mut records) = (0u64, 0u64);
    for b in 1..nblocks {
        // Past the source's end no bound moves, and the boundary key is
        // read only to move one: reading it anyway was a cold line per
        // block for a source with no keys, which is what a scan's first
        // table over a store just flushed makes over the snapshot of
        // unsealed keys -- 500 us of the first scan at 300k, a tenth of
        // the suite's scan pass, and the builder ahead read the same
        // lines again on its thread.
        if i < len {
            let rank = b * CACHE_BLOCK;
            // The boundary key from the ordered index's top level where a
            // head is a whole key, and from the record where it is not --
            // the caller's `key_at`, the form file's or the raw form's:
            // the record is a cold line per block for every source the
            // table maps, the top level is in memory.
            if seg.ord.whole_key_at(rank, &mut kbuf).is_some() {
                i = advance(i, len, &kbuf);
            } else if by_heads && seg.ord.head_bracket(rank, &mut kbuf, &mut above) {
                // Before `i`, below the key; from the first not below
                // `above` on, above it.
                i = advance(i, len, &kbuf);
                if advance(i, i + 1, &above) == i {
                    placed += 1;
                } else {
                    records += 1;
                    if !key_at(rank, &mut kbuf) {
                        return Err(err("block cache: a rank did not resolve"));
                    }
                    i = advance(i, len, &kbuf);
                }
            } else {
                records += 1;
                if !key_at(rank, &mut kbuf) {
                    return Err(err("block cache: a rank did not resolve"));
                }
                i = advance(i, len, &kbuf);
            }
        }
        at.push(i as u32);
    }
    if placed > 0 {
        counts
            .bounds_by_head
            .fetch_add(placed, AtomicOrdering::Relaxed);
    }
    if records > 0 {
        counts
            .bounds_records
            .fetch_add(records, AtomicOrdering::Relaxed);
    }
    let end = match &seg.hi {
        Some(h) => seek(h).max(i),
        None => len,
    };
    at.push(end as u32);
    Ok(at)
}

/// The frozen tables a state holds at most, each a seal in flight: the
/// writer freezes into room and waits for the oldest to land only when
/// the list is full.
pub(super) const FROZEN_CAP: usize = 3;

/// What the frozen list is short of where it has no room for the live table
/// (`Db::frozen_room`): a place in it, a merge of the pieces standing, or the
/// tables' bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Short {
    Count,
    Pieces,
    Bytes,
}

/// The longest a freeze waits for a landed table to go
/// (`Db::landed_let_go`), and how often it looks.
pub(super) const LET_GO_MOST: std::time::Duration = std::time::Duration::from_millis(100);
pub(super) const LET_GO_LOOK: std::time::Duration = std::time::Duration::from_micros(100);

/// A settle's asks for the heads ahead of its resolves
/// (`OrdIndex::willneed_heads`). Where a batch is dense in a partition --
/// each key's page the one before's or the next -- the asks are runs of
/// `SETTLE_RUN` heads, sixty-four kilobytes and sixteen pages each, one
/// device request, issued from the page after the one the key resolved to
/// until the frontier stands `SETTLE_LEAD` heads past the rank: half a
/// megabyte of heads in flight as eight requests, which at the
/// one-percent burst's density of five keys a page is a lead of a few
/// hundred resolves, several round trips. A lead of half a 256 KB run
/// left the settle waiting on most of its runs there, the asks saving
/// three faults in ten. Where the batch is sparse the asks are the
/// strides of the keys `SETTLE_AHEAD` ahead in it, a page each, which
/// reads no page the batch will not: a run for a batch of fifty keys
/// over a store would read sixteen pages a key.
pub(super) const SETTLE_RUN: usize = 8192;
pub(super) const SETTLE_LEAD: usize = 65536;
pub(super) const SETTLE_AHEAD: usize = 64;
/// The writes over forms a settle for a caller's handle resolves to their cuts
/// out of core, each a record's page where it is not in memory: some twenty
/// milliseconds of the device. Past them the form is dropped, and the next walk
/// of its block builds it.
pub(super) const HANDLE_EXACT_MOST: u32 = 256;
/// The major faults that say a handle's settle reads records which are not in
/// memory (`Reader::resolves_fault`).
pub(super) const HANDLE_FAULTS_MOST: u64 = 32;
/// The settle's planned seeks kept at once (`Options::settle_seek_ahead`,
/// which is held under it): a ring over the batch's positions.
pub(super) const SETTLE_PLANS: usize = 16;

/// The most a scan asks the kernel for ahead of one walk
/// (`Reader::blocks_willneed`, `Reader::pieces_willneed`): a scan's
/// limit can be every rank of a partition, and a block's records are a
/// few pages.
pub(super) const WILLNEED_CAP: usize = 64 << 10;

#[cfg(test)]
mod room_tests {
    use super::*;

    /// A sparse form's room for the runs to come is sixteen of a short
    /// run, and for a long one no more than the long run again.
    #[test]
    fn a_long_run_is_given_no_room_for_sixteen_more_of_it() {
        let run = 64 << 20;
        let sb = SparseBlock::with_room(16, run, false);
        assert!(sb.vals.capacity() >= run && sb.vals.capacity() < run + run / 4);
        let mut sb = SparseBlock::default();
        sb.room(16, run);
        assert!(sb.vals.capacity() >= run && sb.vals.capacity() < run + run / 4);
        let mut sb = SparseBlock::default();
        sb.room(16, 100);
        assert_eq!(sb.vals.capacity(), CACHE_DENSE * 108, "a short run's room");
        assert_eq!(
            SparseBlock::with_room(16, 100, false).vals.capacity(),
            ROOM_AT_BIRTH * 108
        );
    }

    /// The bytes a form is built to hold: two mebibytes, a kibibyte an
    /// entry past that, and at the most what twice of it leaves inside an
    /// offset of 32 bits.
    #[test]
    fn a_forms_room_stays_inside_its_offsets() {
        assert_eq!(form_room(0), 2 << 20);
        assert_eq!(form_room(64), 2 << 20);
        assert_eq!(form_room(4096), 4 << 20);
        assert_eq!(form_room(usize::MAX), 1 << 30);
    }

    /// A copy's build refuses what passes its bounds -- one key's run, and
    /// the keys and values together, as three buffers and as one stream --
    /// and holds what comes up to them.
    #[test]
    fn a_copys_build_stops_at_its_bounds() {
        let build = |keys: usize, vals: &[usize], packed: bool| {
            let mut b = CopyBuild::new(KeySeq(1), (0, 0, 0), packed, form_room(0));
            for k in 0..keys {
                b.begin(&[k as u8; 8]);
                for &n in vals {
                    b.push(&vec![7u8; n]);
                }
                b.end();
            }
            b.finish()
        };
        for packed in [false, true] {
            assert!(build(1, &[FORM_RUN_MAX - 4], packed).is_some());
            assert!(build(1, &[FORM_RUN_MAX - 3], packed).is_none());
            assert!(build(1, &[FORM_RUN_MAX / 2 - 4; 2], packed).is_some());
            assert!(build(1, &[FORM_RUN_MAX / 2 - 3; 2], packed).is_none());
            assert!(build(15, &[128 << 10], packed).is_some());
            assert!(build(16, &[128 << 10], packed).is_none());
            // Values up to the bound, and the keys past it.
            assert!(build(8, &[FORM_RUN_MAX - 4], packed).is_none());
            // What is past the bound is not held on the way to the refusal.
            let mut b = CopyBuild::new(KeySeq(1), (0, 0, 0), packed, form_room(0));
            b.begin(b"k");
            (0..40).for_each(|_| b.push(&[7u8; 128 << 10]));
            assert!(b.blk.vals.len() <= form_room(0) && b.refused > 0);
        }
    }
}

/// A delta's values as the walk of a sparse block hands them out, one alone
/// by a compare and any other number by the loop, against the loop.
#[cfg(test)]
mod delta_values_tests {
    use super::*;

    /// Runs of no value, of one, of an empty one and of several, among them
    /// two whose first is empty or as long as the other with its length: only
    /// the lone ones are answered by the compare, and each hands out what the
    /// loop does.
    #[test]
    fn a_delta_of_one_value_alone_is_answered_by_the_compare() {
        let runs: [&[&[u8]]; 9] = [
            &[b"abc" as &[u8]],
            &[],
            &[b""],
            &[b"abc", b"de"],
            &[b"", b""],
            &[b"", b"abcd"],
            &[b"12345678", b"1234"],
            &[&[7; 300]],
            &[&[0; 4]],
        ];
        let mut blk = SparseBlock::with_room(1, 8, true);
        for (i, run) in runs.iter().enumerate() {
            let from = blk.vals.len() as u32;
            for v in *run {
                blk.vals.extend_from_slice(&(v.len() as u32).to_le_bytes());
                blk.vals.extend_from_slice(v);
            }
            blk.ents.push(DeltaEnt {
                key: (0, 0),
                cut: i as u32,
                same: true,
                run: (from, blk.vals.len() as u32 - from),
            });
        }
        for (e, run) in blk.ents.iter().zip(runs) {
            let lone = blk.one_value(e);
            assert_eq!(lone, (run.len() == 1).then(|| run[0]), "{run:?}");
            let (mut looped, mut out) = (Vec::new(), Vec::new());
            blk.each_value(e, |v| looped.push(v.to_vec()));
            blk.values_of(e, &mut |v: &[u8]| out.push(v.to_vec()));
            assert_eq!(looped, run, "{run:?}");
            assert_eq!(out, run, "{run:?}");
        }
    }
}
