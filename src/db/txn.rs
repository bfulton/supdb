//! Transactions.

use super::*;

/// A transaction: appends, puts and deletes staged in memory and applied at
/// `commit` as one WAL batch behind one commit frame and one barrier, so a
/// crash leaves all of them or none of them (`Wal::replay`), and so does a
/// commit that fails, a key or a value refused for its size included: it
/// commits nothing and leaves nothing staged, what the writer had staged
/// before `begin` included (`Db::commit`). Reads through it see the store
/// as of `begin` plus its own staged writes, in order. Dropping it
/// without `commit` is `abort`: nothing has reached the WAL or the memtable,
/// so there is nothing to undo -- which is what staging buys, for one copy
/// of each value, against an undo log over a hash table that may have grown
/// under the transaction.
///
/// In a store that takes each write by itself (`Atomicity::Write`) `commit`
/// applies the writes one by one: a read may see some of them, and a crash or a
/// commit that fails may keep some (`Db::begin`). The transaction's own reads
/// see what handles have written since `begin` there.
///
/// The plain `append` + `commit` path stays for callers that do not need
/// rollback; it is atomic too, by the same commit frame.
pub struct Txn<'a> {
    pub(super) db: &'a mut Db,
    pub(super) ops: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    /// Where each key's staged operations are, built at the first read
    /// and kept by every staging after it: a transaction that never reads
    /// pays nothing for it, and one that reads searches its writes by key
    /// rather than in order.
    pub(super) staged: std::cell::OnceCell<Staged>,
}

/// A transaction's staged operations by key: for each key, the puts it
/// stages since its last staged delete, as a chain through `next` over
/// positions in `Txn::ops`, and whether a delete is staged at all.
pub(super) struct Staged {
    pub(super) keys: std::collections::HashMap<Box<[u8]>, StagedKey, StagedHash>,
    /// For each position in `ops`, the position of the key's next staged
    /// put, or `STAGED_END`.
    pub(super) next: Vec<u32>,
}

/// One key's chain in `Staged`: its first and last staged put since its
/// last staged delete (`STAGED_END` for none), how many, and whether a
/// delete is staged, so the store's values are not read.
pub(super) struct StagedKey {
    pub(super) first: u32,
    pub(super) last: u32,
    pub(super) puts: u64,
    pub(super) deleted: bool,
}

pub(super) const STAGED_END: u32 = u32::MAX;

/// The staged index's hash: the tables' keyed hash (`Seed::table_hash`)
/// under one seed a process draws at its first transaction's first read,
/// where the standard map's would draw keys and run SipHash at every read,
/// a few hundred instructions against a read of a batch of one.
#[derive(Clone, Copy)]
pub(super) struct StagedHash(pub(super) flatindex::Seed);

impl StagedHash {
    pub(super) fn new() -> StagedHash {
        static SEED: std::sync::OnceLock<flatindex::Seed> = std::sync::OnceLock::new();
        StagedHash(*SEED.get_or_init(flatindex::Seed::draw))
    }
}

impl std::hash::BuildHasher for StagedHash {
    type Hasher = StagedHasher;
    fn build_hasher(&self) -> StagedHasher {
        StagedHasher(self.0, 0)
    }
}

/// A hash of one key: a slice's hash writes its length and then its
/// bytes, and the keyed hash takes the length in with the bytes.
pub(super) struct StagedHasher(pub(super) flatindex::Seed, pub(super) u64);

impl std::hash::Hasher for StagedHasher {
    fn write(&mut self, bytes: &[u8]) {
        self.1 = self.0.table_hash(bytes);
    }
    fn write_usize(&mut self, _len: usize) {}
    fn finish(&self) -> u64 {
        self.1
    }
}

impl Staged {
    pub(super) fn build(ops: &[(Vec<u8>, Option<Vec<u8>>)]) -> Staged {
        let mut s = Staged {
            keys: std::collections::HashMap::with_capacity_and_hasher(ops.len(), StagedHash::new()),
            next: Vec::with_capacity(ops.len()),
        };
        for (i, (k, v)) in ops.iter().enumerate() {
            s.stage(i, k, v.is_some());
        }
        s
    }

    /// Stage the operation at position `i` of `ops`: a put of `key` where
    /// `put`, else a delete.
    pub(super) fn stage(&mut self, i: usize, key: &[u8], put: bool) {
        let i = u32::try_from(i).expect("a transaction stages fewer than 2^32 operations");
        debug_assert_eq!(self.next.len(), i as usize, "staged in the order of `ops`");
        self.next.push(STAGED_END);
        let e = match self.keys.get_mut(key) {
            Some(e) => e,
            None => self.keys.entry(key.into()).or_insert(StagedKey {
                first: STAGED_END,
                last: STAGED_END,
                puts: 0,
                deleted: false,
            }),
        };
        if !put {
            *e = StagedKey {
                first: STAGED_END,
                last: STAGED_END,
                puts: 0,
                deleted: true,
            };
            return;
        }
        match e.last {
            STAGED_END => e.first = i,
            last => self.next[last as usize] = i,
        }
        e.last = i;
        e.puts += 1;
    }
}

impl Txn<'_> {
    /// Stage `value` after the key's values, as `Db::append` does.
    pub fn append(&mut self, key: &[u8], value: &[u8]) {
        if let Some(s) = self.staged.get_mut() {
            s.stage(self.ops.len(), key, true);
        }
        self.ops.push((key.to_vec(), Some(value.to_vec())));
    }

    /// Stage `value` in place of every value of `key`, those staged here
    /// before it included, as `Db::put` does. Two operations in
    /// [`Txn::len`].
    pub fn put(&mut self, key: &[u8], value: &[u8]) {
        // A delete and an append behind it, which `commit` hands on as the
        // one put they are.
        self.delete(key);
        self.append(key, value);
    }

    /// Stage the end of every value of `key`, those staged here before it
    /// included, as `Db::delete` does.
    pub fn delete(&mut self, key: &[u8]) {
        if let Some(s) = self.staged.get_mut() {
            s.stage(self.ops.len(), key, false);
        }
        self.ops.push((key.to_vec(), None));
    }

    /// A put staged on condition: `value` put over `key` only where the
    /// key's newest value as this transaction sees it -- the store's with
    /// its own staged operations over it (`read_all`) -- is `expect`
    /// (`None` where it sees no value), and whether it was. A refused put
    /// stages nothing. The transaction holds the store's writer, so no
    /// write of the writer's comes between the check and the commit; in a
    /// store that takes each write by itself (`Atomicity::Write`) a handle's write of the key in between
    /// is not seen by the check, which `Db::put_if` and `Reader::put_if`
    /// make in one hold of the key.
    pub fn put_if(
        &mut self,
        key: &[u8],
        expect: Option<&[u8]>,
        value: &[u8],
    ) -> crate::Result<bool> {
        if !self.holds_newest(key, expect)? {
            return Ok(false);
        }
        self.put(key, value);
        Ok(true)
    }

    /// A delete staged on condition, as `put_if` stages a put: see there.
    pub fn delete_if(&mut self, key: &[u8], expect: Option<&[u8]>) -> crate::Result<bool> {
        if !self.holds_newest(key, expect)? {
            return Ok(false);
        }
        self.delete(key);
        Ok(true)
    }

    /// Whether `key`'s newest value as this transaction sees it is
    /// `expect`.
    pub(super) fn holds_newest(&self, key: &[u8], expect: Option<&[u8]>) -> Result<bool> {
        let staged = self.staged.get_or_init(|| Staged::build(&self.ops));
        match staged.keys.get(key) {
            Some(e) if e.last != STAGED_END => Ok(self.ops[e.last as usize].1.as_deref() == expect),
            Some(e) if e.deleted => Ok(expect.is_none()),
            _ => self.db.holds_newest(key, expect),
        }
    }

    /// Staged operations so far, a [`Txn::put`] counted as two: the end of
    /// the key's values and the one after it.
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Whether nothing is staged.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// The key's values as this transaction sees them: the store's, then its
    /// own staged operations applied in order, so a staged delete drops
    /// the store's values and the puts staged before it. A key the
    /// transaction has not touched reads straight through. The first read
    /// indexes the staged operations by key, and the staging after it keeps
    /// the index, so a read finds its key's operations without passing the
    /// others.
    pub fn read_all<F: FnMut(&[u8])>(&self, key: &[u8], mut f: F) -> crate::Result<u64> {
        let staged = self.staged.get_or_init(|| Staged::build(&self.ops));
        let Some(e) = staged.keys.get(key) else {
            return self.db.read_all(key, f);
        };
        let mut n = 0;
        if !e.deleted {
            n = self.db.read_all(key, &mut f)?;
        }
        let mut i = e.first;
        while i != STAGED_END {
            let v = self.ops[i as usize].1.as_deref();
            f(v.expect("a key's chain holds its puts"));
            i = staged.next[i as usize];
        }
        Ok(n + e.puts)
    }

    /// The key's values as this transaction sees them, counted as
    /// `read_all` reads them.
    pub fn count(&self, key: &[u8]) -> crate::Result<u64> {
        let staged = self.staged.get_or_init(|| Staged::build(&self.ops));
        match staged.keys.get(key) {
            None => self.db.count(key),
            Some(e) if e.deleted => Ok(e.puts),
            Some(e) => Ok(self.db.count(key)? + e.puts),
        }
    }

    /// Apply every staged operation and commit them as one batch. A
    /// transaction with a key longer than [`MAX_KEY_LEN`] or a value longer
    /// than [`MAX_VALUE_LEN`] is refused whole (`ErrorKind::Refused`) before
    /// any of it is applied, and what was staged before `begin` is dropped
    /// with it.
    pub fn commit(self) -> crate::Result<()> {
        let Txn { db, ops, .. } = self;
        if let Err(e) = ops
            .iter()
            .try_for_each(|(k, v)| write_fits(k, v.as_deref().unwrap_or(&[])))
        {
            // A failure the store kept for this call is the answer in the
            // refusal's place: `rollback` has taken it.
            db.rollback()?;
            return Err(e.into());
        }
        let mut ops = ops.into_iter().peekable();
        while let Some((k, v)) = ops.next() {
            match v {
                Some(v) => db.append(&k, &v),
                // A delete with an append of its key right behind it is a
                // put (`Txn::put`): one write to a store whose handles
                // write beside it, and an append where nothing is replaced.
                None => match ops.next_if(|(next, v)| v.is_some() && *next == k) {
                    Some((_, v)) => db.put(&k, &v.unwrap_or_default()),
                    None => db.delete(&k),
                },
            }
        }
        db.commit()
    }

    /// Discard every operation the transaction staged, none of which has
    /// reached the log or the memtable: the store is as `begin` found it,
    /// what the writer had staged before `begin` included, which stays
    /// staged (`Db::rollback` drops that). Dropping the transaction does
    /// the same; this is the name for doing it on purpose.
    pub fn abort(self) {}
}

/// Per level-0 piece meeting a partition's range, its index in the level and
/// the first rank not below each block's lower bound, as `BlockTable::pieces`
/// holds them.
pub(super) type PieceBounds = Vec<(usize, std::sync::Arc<Vec<u32>>)>;
/// A piece's run over one block, as a build merges it: the piece's index in
/// the level, the run of its ranks, and its ranks against the partition when
/// it has them.
pub(super) type PieceRun<'a> = (usize, std::ops::Range<usize>, Option<&'a [u32]>);
/// Where a sorted source's positions fall against a partition's block
/// boundaries, by the partition's blob id: what a piece keeps against
/// each partition it meets and a snapshot keeps for its main run.
pub(super) type BoundsById = IdCache<Vec<u32>>;
