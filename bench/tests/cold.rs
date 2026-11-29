//! The cold reads' premise, in a binary with no other test in it
//! (`run::cold_reads`).
//!
//! The premise is read off the machine's caches, which every process on it
//! shares: a test beside this one that churns them (any pass with the cold
//! reads in it, `a_passes_cold_reads_enter_the_row` among them) makes the
//! liar's unchurned store cold, and the liar's reads then pass for cold
//! ones -- four copies of the library's tests at once read a liar's rounds
//! at 437 ns against 366, the churned slower in 13 of 16. A binary of its
//! own excludes the tests beside it; the machine's other tenants it cannot.

use supdb_bench::engines::{self, Batch};
use supdb_bench::run::{
    churn_before_cold, churn_buffer_bytes, churn_caches, cold_cache_bytes, cold_premise_holds,
    cold_reads, flush_own_caches, ColdStep, Plan, COLD_ROUND, COLD_ROUNDS, KEY_SIZE,
};
use supdb_bench::workload::{Payload, Rng};
use supdb_bench::Scale;

/// A cold cell whose churn did not take is refused, by its words, and
/// one whose churn took is not: the premise held at the fixture with
/// the churn handed in, a liar's that walks nothing before a cold round against the
/// machine's, over one store; and an attempt whose control the churn
/// reached is taken again and the cell stands. A store too small for
/// the rounds is refused before a get.
#[test]
fn cold_reads_whose_churn_did_not_take_are_refused() {
    // A machine that read no last-level cache has no cold cell
    // (`run::cold_cache_bytes`), which the library's test of the row holds;
    // there is no churn here to hold to its premise.
    if cold_cache_bytes().is_none() {
        eprintln!("the machine read no last-level cache: no cold cell to test");
        return;
    }
    let root = std::env::temp_dir().join(format!("supdb-next-coldliar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let size = 20_000;
    engines::set_store_keys(size);
    engines::set_store_bound(None);
    let mut e = engines::open("lmdb-nosync", &root, 1).unwrap();
    let km = plan.keymap(size);
    let mut vrng = Rng::new(0xE1);
    let mut kb = [0u8; KEY_SIZE];
    let mut batch = Batch::with_capacity(1000, plan.value_size);
    for i in 0..size {
        km.key_into(i, &mut kb);
        batch.push(&kb, payload.get(&mut vrng));
        if batch.len() == 1000 {
            batch.flush(e.as_mut()).unwrap();
        }
    }
    batch.flush(e.as_mut()).unwrap();
    e.sync().unwrap();
    let got = cold_reads(
        e.as_mut(),
        "lmdb-nosync",
        size,
        &km,
        &plan,
        &mut churn_before_cold,
    )
    .unwrap_or_else(|err| panic!("the machine's churn: {err}"));
    assert_eq!((got.round, got.rounds), (COLD_ROUND, COLD_ROUNDS));
    assert_eq!(got.reads, COLD_ROUND * COLD_ROUNDS as u64);
    assert_eq!(churn_buffer_bytes(), 0, "a cell gives its buffers back");
    assert!(got.slower * 2 > got.rounds && got.cold_ns > got.unchurned_ns);
    // An attempt whose control the churn reached, as the machine
    // disturbs one: taken again, the second attempt's control left
    // alone, and the cell stands. Churned, the first attempt's control
    // reads about as cold as its cold rounds, slower in eight to eleven
    // of sixteen when there were sixteen, so it fails the test in most
    // tries and not all: the fixture tries up to five times for one that
    // does, and asserts it came.
    let mut disturb = |step: ColdStep| {
        if step == ColdStep::Control(1) {
            flush_own_caches();
        } else {
            churn_caches();
        }
    };
    let rescued = (0..5).find_map(|_| {
        let got = cold_reads(e.as_mut(), "lmdb-nosync", size, &km, &plan, &mut disturb)
            .unwrap_or_else(|err| panic!("a disturbed first attempt: {err}"));
        got.first
            .as_ref()
            .map(|f| f.slower)
            .map(|first| (first, got))
    });
    let (first, got) = rescued.expect("a disturbed first attempt that failed the test");
    assert!(!cold_premise_holds(first));
    assert!(got.slower * 2 > got.rounds);
    // No churn at all: both attempts fail, by their words.
    // The liar walks the core's own caches before the control, as the
    // machine's does, and nothing before a cold round.
    let mut liar = |step: ColdStep| {
        if let ColdStep::Control(_) = step {
            flush_own_caches();
        }
    };
    // A liar's attempt passes the test by chance about one time in a
    // hundred, so a cell passes it about one time in fifty: of two cells,
    // one is refused.
    let tries: Vec<_> = (0..2)
        .map(|_| cold_reads(e.as_mut(), "lmdb-nosync", size, &km, &plan, &mut liar))
        .collect();
    let err = match tries.into_iter().find_map(Result::err) {
        Some(err) => err,
        None => panic!("no churn, and two cold cells passed for cold"),
    };
    assert!(err.contains("cannot say its reads were cold"), "{err}");
    assert!(err.contains("the attempt before it"), "{err}");
    assert_eq!(
        churn_buffer_bytes(),
        0,
        "a refused cell gives its buffers back"
    );
    let err = cold_reads(e.as_mut(), "lmdb-nosync", 63, &km, &plan, &mut |_| {}).err();
    assert!(err.is_some_and(|e| e.contains("need 64 keys")));
    drop(e);
    let _ = std::fs::remove_dir_all(&root);
}

/// A probe, for one CI run on the macOS leg and not kept: what the host
/// names of its caches, the store's bytes, and the cell at churns of the
/// named L2 times one to sixty-four, each churn's wall beside. It fails on
/// purpose so that the hosted log carries what it read.
#[cfg(target_os = "macos")]
#[test]
fn probe_the_cold_cell_on_a_host_that_names_no_l3() {
    use supdb_bench::machine::{sysctl_num, Machine};
    let mut out = String::new();
    let m = Machine::detect();
    out += &format!("Machine: {m:?}\n");
    for n in [
        "hw.l1dcachesize",
        "hw.l2cachesize",
        "hw.l3cachesize",
        "hw.perflevel0.l2cachesize",
        "hw.perflevel1.l2cachesize",
        "hw.perflevel0.physicalcpu",
        "hw.perflevel1.physicalcpu",
        "hw.perflevel0.cpusperl2",
        "hw.ncpu",
        "hw.memsize",
    ] {
        out += &format!("{n} = {:?}\n", sysctl_num(n));
    }
    out += &format!("cores {:?}\n", std::thread::available_parallelism());
    let base = sysctl_num("hw.perflevel0.l2cachesize")
        .or(sysctl_num("hw.l2cachesize"))
        .unwrap_or(4 << 20);
    let plan = Plan::new(Scale::Quick, vec![], 300_000, 4);
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    for size in [20_000u64, 200_000] {
        let root = std::env::temp_dir().join(format!(
            "supdb-next-coldprobe-{size}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        engines::set_store_keys(size);
        engines::set_store_bound(None);
        let mut e = engines::open("lmdb-nosync", &root, 1).unwrap();
        let km = plan.keymap(size);
        let mut vrng = Rng::new(0xE1);
        let mut kb = [0u8; KEY_SIZE];
        let mut batch = Batch::with_capacity(1000, plan.value_size);
        for i in 0..size {
            km.key_into(i, &mut kb);
            batch.push(&kb, payload.get(&mut vrng));
            if batch.len() == 1000 {
                batch.flush(e.as_mut()).unwrap();
            }
        }
        batch.flush(e.as_mut()).unwrap();
        e.sync().unwrap();
        let bytes: u64 = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|d| d.ok()?.metadata().ok())
            .map(|m| m.len())
            .sum();
        out += &format!("store {size} keys: {bytes} bytes on disk\n");
        for k in 0..7u32 {
            let total = base << k;
            let t = std::time::Instant::now();
            supdb_bench::run::churn_caches_of(total);
            let wall = t.elapsed();
            let mut churn = |step: ColdStep| match step {
                ColdStep::Cold(_) => supdb_bench::run::churn_caches_of(total),
                ColdStep::Control(_) => flush_own_caches(),
            };
            let got = cold_reads(e.as_mut(), "lmdb-nosync", size, &km, &plan, &mut churn);
            let line = match got {
                Ok(g) => format!(
                    "held: slower {} of {}, {:.0} ns cold against {:.0}",
                    g.slower, g.rounds, g.cold_ns, g.unchurned_ns
                ),
                Err(err) => format!("refused: {err}"),
            };
            out += &format!("  churn {} MiB, wall {:?}: {line}\n", total >> 20, wall);
        }
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }
    panic!("PROBE\n{out}");
}
