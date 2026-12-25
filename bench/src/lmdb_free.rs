//! The pages an LMDB store has free, read from its file.
//!
//! LMDB never shrinks its file: a page a commit replaces goes on a free list,
//! stamped with the transaction that freed it, and is written again once no
//! reader is as old as that. So the file's length does not say what a
//! snapshot keeps (`run::snapshot_hold`) -- a rewrite can take every page it
//! needs from the list, and leave the length as it was, while the snapshot
//! holds the whole store it replaced. heed reads the list for no caller, and
//! a second environment over one file in one process breaks its locks, so the
//! list's own tree is walked here from the bytes of `data.mdb`, between
//! commits.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;

const MAGIC: u32 = 0xBEEF_C0DE;
const HEADER: usize = 16;
const NONE: u64 = u64::MAX;
const P_BRANCH: u16 = 0x01;
const P_LEAF: u16 = 0x02;
/// A node whose value is on pages of its own.
const F_BIGDATA: u16 = 0x01;

/// The free list of the last commit.
#[derive(Clone, Debug, PartialEq)]
pub struct FreeList {
    pub page_size: u64,
    /// The last commit's transaction.
    pub last_txn: u64,
    /// The highest page of the file in use or free.
    pub last_page: u64,
    /// The pages of the list's own tree.
    pub own: u64,
    /// Each transaction that freed pages still on the list, and how many.
    pub freed: Vec<(u64, u64)>,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().expect("two bytes"))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("four bytes"))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("eight bytes"))
}

impl FreeList {
    /// Of the store in `dir`, with no commit running.
    pub fn read(dir: &Path) -> io::Result<FreeList> {
        let damaged = |what: &str| io::Error::other(format!("LMDB's file: {what}"));
        let f = File::open(dir.join("data.mdb"))?;
        // The two meta pages, the later commit's the one that stands: after
        // the page's header its magic, version, address and map size, then
        // the free list's tree -- the page size, flags and depth, its branch,
        // leaf and overflow pages, its entries and its root -- the store's
        // tree, the last page and the transaction.
        let mut first = [0u8; HEADER + 28];
        f.read_exact_at(&mut first, 0)?;
        if u32_at(&first, HEADER) != MAGIC {
            return Err(damaged("no magic"));
        }
        let page_size = u32_at(&first, HEADER + 24) as usize;
        if !page_size.is_power_of_two() || !(512..=65536).contains(&page_size) {
            return Err(damaged("no page size"));
        }
        let page = |n: u64| -> io::Result<Vec<u8>> {
            let mut b = vec![0u8; page_size];
            f.read_exact_at(&mut b, n * page_size as u64)?;
            Ok(b)
        };
        let txn = |meta: &[u8]| u64_at(meta, HEADER + 128);
        let (a, b) = (page(0)?, page(1)?);
        let meta = if txn(&b) > txn(&a) { b } else { a };
        let tree = HEADER + 24;
        let mut list = FreeList {
            page_size: page_size as u64,
            last_txn: txn(&meta),
            last_page: u64_at(&meta, HEADER + 120),
            own: (0..3).map(|i| u64_at(&meta, tree + 8 + 8 * i)).sum(),
            freed: Vec::new(),
        };
        let mut left: Vec<u64> = vec![u64_at(&meta, tree + 40)];
        while let Some(n) = left.pop() {
            if n == NONE {
                continue;
            }
            let p = page(n)?;
            let flags = u16_at(&p, 10);
            let nodes = (u16_at(&p, 12) as usize - HEADER) / 2;
            for i in 0..nodes {
                let at = u16_at(&p, HEADER + 2 * i) as usize;
                let (lo, hi) = (u16_at(&p, at) as u64, u16_at(&p, at + 2) as u64);
                let node_flags = u16_at(&p, at + 4);
                let data = at + 8 + u16_at(&p, at + 6) as usize;
                if flags & P_BRANCH != 0 {
                    left.push(lo | hi << 16 | (node_flags as u64) << 32);
                } else if flags & P_LEAF != 0 {
                    // The key is the transaction; the value the count of its
                    // pages and then their numbers.
                    let count = if node_flags & F_BIGDATA != 0 {
                        u64_at(&page(u64_at(&p, data))?, HEADER)
                    } else {
                        u64_at(&p, data)
                    };
                    list.freed.push((u64_at(&p, at + 8), count));
                } else {
                    return Err(damaged("a page that is no tree's"));
                }
            }
        }
        Ok(list)
    }

    /// The bytes the next transaction may write again, with the oldest
    /// reader's snapshot at `oldest`: what was freed before it.
    pub fn reusable(&self, oldest: u64) -> u64 {
        let before = self.freed.iter().filter(|(txn, _)| *txn < oldest);
        before.map(|(_, pages)| pages).sum::<u64>() * self.page_size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every page of the file is a meta page, the free list's own, free, or
    /// the store's by LMDB's own count, over a store small and one whose
    /// list has pages of its own; and what a held reader keeps from being
    /// written again is what was freed from its snapshot on.
    #[test]
    fn every_page_of_an_lmdb_file_is_accounted_for() {
        let dir = std::env::temp_dir().join(format!("supdb-bench-lmdbfree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env = unsafe {
            let mut o = heed::EnvOpenOptions::new();
            o.map_size(1 << 30).flags(heed::EnvFlags::NO_SYNC);
            o.open(&dir).unwrap()
        };
        let mut w = env.write_txn().unwrap();
        let db: heed::Database<heed::types::Bytes, heed::types::Bytes> =
            env.create_database(&mut w, None).unwrap();
        w.commit().unwrap();
        let rewrite = |from: u32, to: u32, batch: usize, v: u8| {
            for keys in (from..to).collect::<Vec<_>>().chunks(batch) {
                let mut w = env.write_txn().unwrap();
                for k in keys {
                    db.put(&mut w, &k.to_be_bytes(), &[v; 200]).unwrap();
                }
                w.commit().unwrap();
            }
        };
        let accounted = |what: &str| {
            let l = FreeList::read(&dir).unwrap();
            let store = env.non_free_pages_size().unwrap() / l.page_size;
            let free: u64 = l.freed.iter().map(|(_, n)| n).sum();
            assert_eq!(2 + l.own + free + store, l.last_page + 1, "{what}: {l:?}");
            assert_eq!(l.last_txn, env.info().last_txn_id as u64, "{what}");
            l
        };
        // As many keys as free more pages in one commit than a page holds the
        // numbers of, at eight bytes each: LMDB's page is the system's, 16 KiB
        // on a Mac.
        let page = accounted("empty").page_size;
        let keys = 60_000.max((page * page / 1_500) as u32);
        rewrite(0, 1_000, 100, 1);
        accounted("a small store");
        rewrite(0, keys, keys as usize, 2);
        // Freed whole by one commit: a list past a page.
        rewrite(0, keys, keys as usize, 3);
        let l = accounted("a list of pages");
        assert!(l.freed.iter().any(|(_, n)| n * 8 > page), "{l:?}");
        let live = env.non_free_pages_size().unwrap();
        // On a thread of its own: LMDB gives a thread one reader, and the
        // count of the store's pages above takes it.
        let reader = env.clone();
        let held = crate::engines::SnapshotHold::on_thread(move |holding| {
            let txn = reader.static_read_txn().map_err(|e| e.to_string())?;
            holding.until_dropped();
            drop(txn);
            Ok(())
        })
        .unwrap();
        let at = env.info().last_txn_id as u64;
        // Many commits under a reader: a list deeper than its root.
        rewrite(0, keys, 100, 4);
        let l = accounted("under a reader");
        assert!(l.freed.len() > 500, "{} records", l.freed.len());
        let kept = l.reusable(l.last_txn) - l.reusable(at);
        assert!(kept > live * 9 / 10, "{kept} kept of {live}");
        drop(held);
        drop(env.prepare_for_closing());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
