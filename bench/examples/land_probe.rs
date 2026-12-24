//! The segment work on the writer's thread, for a callgrind toggle to
//! collect: a store whose landings, merges, promotions and manifest
//! publishes the writer drives itself (`Options::publish_in_background`
//! off, `Upkeep::Inline`), so that `Maint`'s functions and the sweep of
//! the retired states at an operation's end run inside one function
//! (`rounds`) on one thread, with no background thread's pin or poll to
//! make their counts follow the clock. The probes with no toggle run the
//! same functions on the store's own threads, where a count moves between
//! two runs of one build; this one holds them to the instruction.
//!
//! The store is `KEYS` keys of the suite's shape in one partition. Each
//! round rewrites a shuffled `1/PIECES` of them and seals the batch into a
//! piece, then scans, so that the next landing is near reads and takes the
//! piece's ranks and bounds before its publish; every `PIECES` rounds the
//! pieces reach the merge trigger and the next landing merges them into
//! the partition. The last round settles. `scripts/cost.sh`'s `land` probe
//! counts it by function against a base, an operation a key rewritten.
//!
//! Given `PARTITION` bytes the store is cut into partitions of that many,
//! and what a landing, a plan and a merge do for each segment that stands
//! is most of the count: `cost.sh`'s `land_many` probe, which a walk of
//! every partition for each of them makes red.
//!
//!     land_probe [KEYS] [ROUNDS] [PIECES] [PARTITION]
use std::path::PathBuf;
use supdb::{Db, Options, Upkeep, ZPages};

/// The probe's heap: a block is of a power of two, off a list of the thread
/// that asks, and goes onto the list of the thread that frees it, so that what
/// one thread counts follows its own calls alone. glibc's heap is the threads'
/// together: a block the counted thread allocated and a seal's or a merge's
/// freed joined its neighbours there before or after its next call, and the
/// calls that found the heap so counted a twentieth more in one run of ten. A
/// block lies in its page where its thread's calls put it, too, which libc's
/// compare counts by.
///
/// It stands under C's own names, in assembly: the engine's calls reach it as
/// they reach glibc's, and a link that optimizes the whole program does not see
/// through one, so that the engine's code around each is as it ships.
/// `scripts/cost-diff.py` holds its functions as it holds glibc's.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod heap {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    thread_local! {
        /// The blocks of `1 << i` bytes each, linked by their first word.
        static FREE: [Cell<*mut u8>; 48] = const { [const { Cell::new(null_mut()) }; 48] };
        /// What is left of the thread's last piece from the kernel: where, bytes.
        static PIECE: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    }
    const PIECE_BYTES: usize = 1 << 22;
    /// What lies before the bytes a caller has: where the block begins, and the
    /// power of two it is of.
    const HEAD: usize = 16;

    fn mapped(bytes: usize) -> *mut u8 {
        // SAFETY: fresh pages of the kernel's choosing.
        let p = unsafe {
            libc::mmap(
                null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return null_mut();
        }
        p.cast()
    }

    /// A block of `1 << i` bytes, off the thread's list or fresh, at a multiple of
    /// the smaller of its size and a page.
    fn block(i: usize) -> *mut u8 {
        let bytes = 1usize << i;
        let head = FREE.with(|f| f[i].get());
        if !head.is_null() {
            // SAFETY: a block on the list, whose first word is the next's.
            FREE.with(|f| f[i].set(unsafe { head.cast::<*mut u8>().read() }));
            return head;
        }
        if bytes >= PIECE_BYTES {
            return mapped(bytes);
        }
        let (at, left) = PIECE.get();
        let skip = at.wrapping_neg() & (bytes.min(4096) - 1);
        if left >= skip + bytes {
            PIECE.set((at + skip + bytes, left - skip - bytes));
            return (at + skip) as *mut u8;
        }
        let p = mapped(PIECE_BYTES);
        if !p.is_null() {
            PIECE.set((p as usize + bytes, PIECE_BYTES - bytes));
        }
        p
    }

    /// `size` bytes at a multiple of `align`, a power of two of `HEAD` or more.
    #[inline(never)]
    fn own_aligned(size: usize, align: usize) -> *mut u8 {
        let i = (size + align).next_power_of_two().trailing_zeros() as usize;
        let b = block(i);
        if b.is_null() {
            return b;
        }
        let at = (b as usize + HEAD).next_multiple_of(align);
        // SAFETY: inside the block, which is of `size + align` bytes or more and
        // begins at a multiple of `HEAD`.
        unsafe { ((at - HEAD) as *mut (*mut u8, usize)).write((b, i)) };
        at as *mut u8
    }

    #[inline(never)]
    extern "C" fn malloc(size: usize) -> *mut c_void {
        own_aligned(size, HEAD).cast()
    }

    #[inline(never)]
    extern "C" fn calloc(n: usize, each: usize) -> *mut c_void {
        let Some(size) = n.checked_mul(each) else {
            return null_mut();
        };
        let p = own_aligned(size, HEAD);
        if !p.is_null() {
            // SAFETY: `size` bytes just given. A block off the list is not zero.
            unsafe { p.write_bytes(0, size) };
        }
        p.cast()
    }

    /// # Safety
    /// `p` is null or a block's of this allocator, and the caller's to give.
    #[inline(never)]
    unsafe extern "C" fn free(p: *mut c_void) {
        if p.is_null() {
            return;
        }
        // SAFETY: what `own_aligned` wrote before the bytes it gave.
        let (b, i) = unsafe { p.byte_sub(HEAD).cast::<(*mut u8, usize)>().read() };
        FREE.with(|f| {
            // SAFETY: the block's first word, which nothing else holds now.
            unsafe { b.cast::<*mut u8>().write(f[i].get()) };
            f[i].set(b);
        });
    }

    /// # Safety
    /// As `free`.
    #[inline(never)]
    unsafe extern "C" fn realloc(p: *mut c_void, size: usize) -> *mut c_void {
        if p.is_null() {
            return malloc(size);
        }
        // SAFETY: what `own_aligned` wrote before the bytes it gave.
        let (b, i) = unsafe { p.byte_sub(HEAD).cast::<(*mut u8, usize)>().read() };
        let had = b as usize + (1 << i) - p as usize;
        if size <= had && size * 4 >= had {
            return p;
        }
        let q = malloc(size);
        if !q.is_null() {
            // SAFETY: the lesser of the two blocks' bytes, and `p` given up.
            unsafe {
                std::ptr::copy_nonoverlapping(p.cast::<u8>(), q.cast::<u8>(), size.min(had));
                free(p);
            }
        }
        q
    }

    /// # Safety
    /// `to` is the caller's to write.
    #[inline(never)]
    unsafe extern "C" fn posix_memalign(to: *mut *mut c_void, align: usize, size: usize) -> i32 {
        let p = own_aligned(size, align.max(HEAD));
        if p.is_null() {
            return libc::ENOMEM;
        }
        // SAFETY: the caller's word.
        unsafe { to.write(p.cast()) };
        0
    }

    #[inline(never)]
    extern "C" fn aligned_alloc(align: usize, size: usize) -> *mut c_void {
        own_aligned(size, align.max(HEAD)).cast()
    }

    #[inline(never)]
    extern "C" fn memalign(align: usize, size: usize) -> *mut c_void {
        own_aligned(size, align.max(HEAD)).cast()
    }

    std::arch::global_asm!(
        ".globl malloc", ".type malloc,@function", "malloc: jmp {malloc}", ".size malloc, . - malloc",
        ".globl calloc", ".type calloc,@function", "calloc: jmp {calloc}", ".size calloc, . - calloc",
        ".globl free", ".type free,@function", "free: jmp {free}", ".size free, . - free",
        ".globl realloc", ".type realloc,@function", "realloc: jmp {realloc}", ".size realloc, . - realloc",
        ".globl posix_memalign", ".type posix_memalign,@function", "posix_memalign: jmp {posix_memalign}", ".size posix_memalign, . - posix_memalign",
        ".globl aligned_alloc", ".type aligned_alloc,@function", "aligned_alloc: jmp {aligned_alloc}", ".size aligned_alloc, . - aligned_alloc",
        ".globl memalign", ".type memalign,@function", "memalign: jmp {memalign}", ".size memalign, . - memalign",
        malloc = sym malloc,
        calloc = sym calloc,
        free = sym free,
        realloc = sym realloc,
        posix_memalign = sym posix_memalign,
        aligned_alloc = sym aligned_alloc,
        memalign = sym memalign,
    );
}

fn key(i: u64) -> [u8; 16] {
    let mut k = [0u8; 16];
    supdb_bench::workload::db_key_into(i, &mut k);
    k
}

fn opts(pieces: usize, partition: usize) -> Options {
    Options {
        // One partition of the whole store unless the run cuts it, and
        // seals only where a round asks for one.
        partition_bytes: Some(partition),
        seal_bytes: 1 << 30,
        l0_trigger: pieces,
        publish_in_background: false,
        upkeep: Upkeep::Inline,
        // In core: no form file and no controller on a clock.
        zpages: ZPages::Off,
        ..pinned()
    }
}

/// Waits until this thread is the process's only one, allocating nothing, and
/// looks seldom, since the looks are counted. A seal's thread frees blocks this
/// one allocated, which are back in this one's heap once it has exited: a
/// landing begun before then met one heap or another, and the allocator's
/// counts with it, and took the landing's two steps apart or together.
#[inline(never)]
fn alone() {
    for _ in 0..3_000 {
        // SAFETY: a zeroed `stat` is a value of it, and the path is a C string.
        let links = unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            assert_eq!(libc::stat(c"/proc/self/task".as_ptr(), &mut st), 0);
            st.st_nlink
        };
        // The directory's own two links, and one a thread.
        if links <= 3 {
            return;
        }
        // SAFETY: no memory of ours.
        unsafe { libc::usleep(20_000) };
    }
    panic!("a thread of the store's did not exit within a minute");
}

/// `rounds` rounds of rewrites, seals and scans over `db`: what the
/// toggle collects. The keys rewritten, the operations.
#[inline(never)]
fn rounds(db: &mut Db, order: &[u64], per: usize, val: &[u8]) -> u64 {
    let mut n = 0u64;
    let mut seen = 0usize;
    for chunk in order.chunks(per) {
        let mut c = chunk.to_vec();
        c.sort_unstable();
        for &i in &c {
            db.put(&key(i), val);
        }
        db.commit().expect("the round commits");
        db.seal().expect("the round seals");
        // The seal landed, and any merge it was the trigger for, before
        // the scan: inline, a landing falls at whichever of the writer's
        // operations finds the seal's thread done, and the scan reads
        // what has landed.
        alone();
        db.settle().expect("the round settles");
        seen += db
            .scan(&key(chunk[0]), 100, |_, v| {
                std::hint::black_box(v);
            })
            .expect("the scan reads");
        n += c.len() as u64;
    }
    db.settle().expect("the store settles");
    std::hint::black_box(seen);
    n
}

/// The engine's defaults with the count's pins (scripts/cost.sh) as
/// options: every seed the store draws (`SUPDB_HASH_SEED`), its threads
/// kept from sleeping (`SUPDB_IDLE_SLEEP=off`) and the memory it is sized by
/// (`SUPDB_MEMORY_BUDGET`), read by the suite.
fn pinned() -> Options {
    Options {
        hash_seed: supdb_bench::engines::hash_seed_env(),
        idle_sleep: supdb_bench::engines::idle_sleep_env(),
        memory_budget: supdb_bench::engines::memory_budget_env(),
        ..Options::default()
    }
}

/// The process's sleeps said at its end: its stores' threads kept from
/// sleeping by the suite (`engines::idle_sleep_env`, scripts/cost.sh), and
/// the count held to none.
fn idle_said() {
    if !supdb_bench::engines::idle_sleep_env() {
        eprintln!(
            "supdb-idle off=1 sleeps={}",
            supdb::db::idle_process_sleeps()
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let keys: u64 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(50_000);
    let rounds_n: usize = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(8);
    let pieces: usize = args.get(3).and_then(|a| a.parse().ok()).unwrap_or(4);
    let partition: usize = args.get(4).and_then(|a| a.parse().ok()).unwrap_or(1 << 30);
    let tmp = std::env::var_os("TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
    // Named without the process id, so its path is as long in every run:
    // the cost count (scripts/cost.sh) compares two runs' file calls by
    // their instructions. Two runs at once want a TMPDIR each.
    let dir = tmp.join("supdb-landprobe");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, opts(pieces, partition)).expect("the store is made");
    let val = vec![b'v'; 100];
    for i in 0..keys {
        db.append(&key(i), &val);
    }
    db.commit().expect("the load commits");
    db.flush().expect("the load flushes");
    db.settle().expect("the load settles");
    // A permutation of the keys, cut into one slice a round.
    let mut order: Vec<u64> = (0..keys).collect();
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for i in (1..order.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        order.swap(i, (x % (i as u64 + 1)) as usize);
    }
    let per = (keys as usize).div_ceil(pieces);
    let take = (per * rounds_n).min(order.len() * rounds_n);
    let order: Vec<u64> = order.iter().cycle().take(take).copied().collect();
    let val = vec![b'w'; 100];
    let n = rounds(&mut db, &order, per, &val);
    println!("rounds {rounds_n} keys {n} levels {:?}", db.levels());
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    idle_said();
}
