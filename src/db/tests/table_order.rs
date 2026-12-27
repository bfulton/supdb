use super::snap_runs::{keys, rng, Written};
use super::*;

/// The keys a scan would take from `s`, with the entry of each, by the walk
/// a scan makes.
fn walked(s: &Snapshot) -> Vec<(Vec<u8>, u32)> {
    let mut at = s.cursor(b"");
    let mut out = Vec::new();
    while let Some((k, u)) = s.peek(at) {
        out.push((k.to_vec(), u.mem));
        s.advance(&mut at);
    }
    out
}

/// The entries of `s`'s runs.
fn entries(s: &Snapshot) -> usize {
    s.ents.len() + s.side.len() + s.fresh.len()
}

/// `s` holds the table's first `n` entries and no other, each once and in
/// key order.
fn holds(s: &Snapshot, t: &Written, n: usize, what: &str) {
    assert_eq!(s.covers(), n, "{what}: the entries held");
    assert_eq!(entries(s), n, "{what}: the runs' entries");
    assert!(walked(s) == t.sorted(0..n), "{what}: {n} entries in order");
}

/// The order of a table, filed by `file` where it is short.
fn reach(
    t: &Written,
    n: usize,
    mine: Option<&std::sync::Arc<Snapshot>>,
) -> std::sync::Arc<Snapshot> {
    let file = |s: &mut std::sync::Arc<Snapshot>| {
        let from = s.covers();
        if from < n {
            std::sync::Arc::make_mut(s).file(&t.mem, from..n)?;
        }
        Ok(())
    };
    t.mem
        .order
        .reach(&t.mem, n, mine, false, file)
        .unwrap()
        .expect("waited for")
}

/// Every way an order comes to be holds the entries it says it does, in the
/// order a plain sort puts them: filed in batches of any size, its runs
/// folded or not, a fold taken into what was filed beside it, cut back to a
/// commit before its end and filed on from there.
#[test]
fn an_order_holds_what_a_plain_sort_does_however_it_was_made() {
    let mut rng = rng();
    let t = Written::new();
    for k in keys(9_000, &mut rng) {
        t.put(&k);
    }
    for round in 0..40 {
        let mut s = Snapshot::empty_of(&t.mem);
        let mut n = 0;
        let mut most_side = 0;
        while n < 9_000 {
            let batch = [1, 2, 7, 60, 300, 2_500][(rng() % 6) as usize];
            let to = (n + 1 + rng() as usize % batch).min(9_000);
            s.file(&t.mem, n..to).unwrap();
            n = to;
            match rng() % 8 {
                0..=3 if s.wants_fold() => s = s.fold(false),
                4 => s = s.fold(true),
                // A fold with a filing beside it.
                5 | 6 if s.wants_fold() && n < 9_000 => {
                    let folded = std::sync::Arc::new(s.fold(false));
                    for _ in 0..1 + rng() % 3 {
                        let to = (n + 1 + rng() as usize % 300).min(9_000);
                        if n < to {
                            s.file(&t.mem, n..to).unwrap();
                            n = to;
                        }
                    }
                    let now = folded.carried_to(&s).expect("a filing leaves the main run");
                    holds(&folded, &t, folded.covers(), "the fold");
                    s = Snapshot::clone(&now);
                }
                7 if n > 10 => {
                    let to = n - rng() as usize % (n / 2);
                    let cut = s.cut_to(to);
                    holds(&s, &t, n, "what a cut was made of");
                    s = cut;
                    n = to;
                }
                _ => {}
            }
            most_side = most_side.max(s.side.len());
            holds(&s, &t, n, &format!("round {round}"));
        }
        assert!(most_side > 0, "round {round}: a fold into the side run");
        let whole = std::sync::Arc::new(s).brought_to_the_end(&t.mem).unwrap();
        assert!(whole.side.is_empty() && whole.fresh.is_empty(), "one run");
        holds(&whole, &t, 9_000, "brought to the end");
    }
}

/// A fold leaves the main run as it is until what was filed is an eighth of
/// it, and the version folded as it was: a scan in the middle of it walks on.
#[test]
fn a_fold_makes_the_main_run_again_only_as_it_grows() {
    let mut rng = rng();
    let t = Written::new();
    for k in keys(60_000, &mut rng) {
        t.put(&k);
    }
    let mut s = Snapshot::empty_of(&t.mem);
    s.file(&t.mem, 0..50_000).unwrap();
    assert_eq!((s.live_len, s.filed), (50_000, 0), "the first filing");
    let (mut n, mut made, mut folds) = (50_000, 0, 0);
    while n < 60_000 {
        s.file(&t.mem, n..n + 100).unwrap();
        n += 100;
        if s.wants_fold() {
            let was = s.clone();
            let folded = s.fold(false);
            folds += 1;
            assert!(folded.fresh.is_empty());
            if folded.live_len > was.live_len {
                made += 1;
                assert!(folded.side.is_empty() && folded.filed == 0);
                assert!(folded.live_len - was.live_len > was.live_len / 8);
            } else {
                assert!(
                    std::ptr::eq(&folded.ents[..], &was.ents[..]),
                    "the main run is the one it was"
                );
            }
            holds(&was, &t, n, "the version folded");
            s = folded;
        }
    }
    assert_eq!((made, folds), (1, 33), "main runs made, of the folds");
    holds(&s, &t, 60_000, "the end");
}

/// One filing serves whoever comes after it: the first to ask for a commit's
/// entries files them, once, and the rest take the order it made, as does
/// one who asks for fewer.
#[test]
fn the_first_to_need_a_commits_entries_files_them_for_all() {
    let t = Written::new();
    for i in 0..3_000 {
        t.put(format!("{:05}", i * 7_919 % 3_000).as_bytes());
    }
    let filed = std::cell::Cell::new(0);
    let ask = |n: usize| {
        let file = |s: &mut std::sync::Arc<Snapshot>| {
            let from = s.covers();
            if from < n {
                filed.set(filed.get() + n - from);
                std::sync::Arc::make_mut(s).file(&t.mem, from..n)?;
            }
            Ok(())
        };
        let s = t.mem.order.reach(&t.mem, n, None, false, file).unwrap();
        s.expect("waited for")
    };
    let first = ask(1_000);
    for _ in 0..10 {
        assert!(std::sync::Arc::ptr_eq(&first, &ask(1_000)), "the one made");
    }
    let mut last = first.clone();
    for n in (1_010..=3_000).step_by(10) {
        last = ask(n);
        assert!(
            std::sync::Arc::ptr_eq(&last.arena, &first.arena),
            "one arena a table"
        );
        holds(&last, &t, n, "filed on");
        assert_eq!(ask(n - 5).covers(), n, "and one who asks for fewer");
    }
    assert_eq!(filed.get(), 3_000, "each entry filed once");
    holds(&first, &t, 1_000, "the first version, still held");
    assert_eq!(last.covers(), 3_000);
}

/// A handle that has filed further than the table's order hands it what it
/// has, once a commit covers all of it, and never before.
#[test]
fn a_longer_order_a_handle_made_becomes_the_tables() {
    let mut rng = rng();
    let t = Written::new();
    for k in keys(2_000, &mut rng) {
        t.put(&k);
    }
    let began = reach(&t, 500, None);
    // What a handle that reads staged entries does, folds its own and all.
    let mut mine = Snapshot::clone(&began);
    mine.bases = vec![std::sync::Arc::new(Snapshot::empty_of(&t.mem))];
    for n in (600..=1_200).step_by(100) {
        mine.file(&t.mem, n - 100..n).unwrap();
        if mine.wants_fold() {
            mine = mine.fold(false);
        }
    }
    let mine = std::sync::Arc::new(mine);
    // A commit that covers less than it holds leaves it the handle's.
    let short = reach(&t, 900, Some(&mine));
    holds(&short, &t, 900, "a commit before its end");
    let taken = reach(&t, 1_200, Some(&mine));
    holds(&taken, &t, 1_200, "a commit at its end");
    assert!(
        std::ptr::eq(&taken.side[..], &mine.side[..]),
        "taken, and not filed again"
    );
    assert!(
        taken.bases.is_empty(),
        "a table's order names no other table"
    );
    holds(
        &reach(&t, 2_000, Some(&mine)),
        &t,
        2_000,
        "filed on from it",
    );
}

/// A fold is one handle's, and goes on outside the lock. Whoever asks
/// meanwhile gets what it asks for and does not fold beside it, a longer
/// order that one of them made is not taken in place of the runs it folds,
/// and what was filed is in the table's order once it is done. So is the
/// next one.
#[test]
fn a_fold_leaves_what_was_filed_beside_it() {
    let mut rng = rng();
    let t = std::rc::Rc::new(Written::new());
    for k in keys(6_000, &mut rng) {
        t.put(&k);
    }
    let mut n = 1_000;
    for round in 0..3 {
        let end = n + 1_500;
        // What a handle that reads staged entries files, folds of its own
        // and all.
        let mut mine = Snapshot::clone(&reach(&t, n, None));
        for to in (n + 100..=end).step_by(100) {
            mine.file(&t.mem, to - 100..to).unwrap();
            if mine.wants_fold() {
                mine = mine.fold(false);
            }
        }
        let (mine, table) = (std::sync::Arc::new(mine), t.clone());
        order::BESIDE_FOLD.set(Some(Box::new(move || {
            let got = reach(&table, end, Some(&mine));
            holds(&got, &table, end, "asked for beside a fold");
            assert!(got.wants_fold(), "folded beside a fold");
        })));
        let few = n + SNAP_FRESH + 1;
        holds(&reach(&t, few, None), &t, few, "the fold");
        assert!(
            order::BESIDE_FOLD.take().is_none(),
            "round {round}: no fold, so this shows nothing"
        );
        holds(&reach(&t, end, None), &t, end, "filed beside a fold");
        n = end;
    }
}

/// A table frozen while a scan folds its order, and brought to its end for a
/// scan of the state that froze it, keeps that: the fold is of fewer, and is
/// the scan's own.
#[test]
fn a_fold_gives_way_to_a_table_brought_to_its_end_beside_it() {
    let mut rng = rng();
    let t = std::rc::Rc::new(Written::new());
    for k in keys(3_000, &mut rng) {
        t.put(&k);
    }
    reach(&t, 1_000, None);
    let (few, table) = (1_000 + SNAP_FRESH + 1, t.clone());
    order::BESIDE_FOLD.set(Some(Box::new(move || {
        let own = table.mem.order.whole(&table.mem, &AtomicU64::new(0));
        assert_eq!(own.unwrap().ents.len(), 3_000, "brought to its end");
    })));
    holds(&reach(&t, few, None), &t, few, "the fold");
    assert!(order::BESIDE_FOLD.take().is_none(), "no fold");
    let stands = reach(&t, few, None);
    holds(&stands, &t, 3_000, "after the fold");
    assert_eq!(stands.live_len, 3_000, "in one run");
}

/// A scan that panics over a table's order leaves it as it was, to the next
/// scan that asks: a lock found poisoned is held already by who found it,
/// and to wait for it is to wait for oneself.
#[test]
fn a_panic_over_an_order_leaves_it_to_the_next_scan() {
    let t: &'static Written = Box::leak(Box::new(Written::new()));
    for k in keys(200, &mut rng()) {
        t.put(&k);
    }
    holds(&reach(t, 100, None), t, 100, "before it");
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        t.mem
            .order
            .reach(&t.mem, 150, None, false, |_| panic!("under the lock"))
    }));
    assert!(died.is_err());
    for near in [true, false] {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let file = |s: &mut std::sync::Arc<Snapshot>| {
                let from = s.covers();
                if from < 200 {
                    std::sync::Arc::make_mut(s).file(&t.mem, from..200)?;
                }
                Ok(())
            };
            let got = t.mem.order.reach(&t.mem, 200, None, near, file).unwrap();
            tx.send(got.expect("nobody holds it")).unwrap();
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the scan after it waits for itself");
        holds(&got, t, 200, "after it");
    }
}

/// A table's order lives in one arena for as long as the table does, and
/// what handles file for themselves is copied there too, so the offsets that
/// name a key in it can run out. Whoever files next begins the order again:
/// a scan for all, a handle for itself, the first to need the table's own
/// once it is frozen, the segment work's thread, and the block path, which
/// carries on from what the scans filed.
#[test]
fn an_order_begins_again_where_its_arena_is_used_up() {
    let mut rng = rng();
    let t = Written::new();
    for k in keys(1_000, &mut rng) {
        t.put(&k);
    }
    let use_up = |s: &Snapshot| {
        assert!(!s.arena.spent());
        assert!(s.arena.reserve(u32::MAX as usize).is_err());
        assert!(s.arena.spent());
    };
    let same = |a: &Snapshot, b: &Snapshot| std::sync::Arc::ptr_eq(&a.arena, &b.arena);
    let first = reach(&t, 500, None);
    use_up(&first);
    assert!(same(&first, &reach(&t, 500, None)), "nothing to file");
    let next = reach(&t, 600, Some(&first));
    assert!(!same(&next, &first));
    holds(&next, &t, 600, "begun again by a scan");
    holds(&first, &t, 500, "the version before it");
    let on = reach(&t, 650, Some(&next));
    assert!(same(&on, &next), "filed on where it began again");
    holds(&on, &t, 650, "filed on");

    // A handle's own, over the frozen tables' orders it had, which is the
    // table's from then on.
    use_up(&on);
    let mut mine = Snapshot::clone(&on);
    mine.bases = vec![std::sync::Arc::new(Snapshot::empty_of(&t.mem))];
    mine.file(&t.mem, 650..700).unwrap();
    assert!(!same(&mine, &on) && mine.bases.len() == 1);
    holds(&mine, &t, 700, "begun again by a handle");
    let taken = reach(&t, 700, Some(&std::sync::Arc::new(mine.clone())));
    assert!(same(&taken, &mine), "the handle's is the table's");

    // Not one that is used up itself, however long.
    let mut longer = mine.clone();
    longer.file(&t.mem, 700..800).unwrap();
    use_up(&longer);
    let got = reach(&t, 800, Some(&std::sync::Arc::new(longer)));
    assert!(!got.arena.spent(), "taken with nothing left to file into");
    holds(&got, &t, 800, "filed, and not taken");

    // The block path's, its runs copied or not.
    use_up(&got);
    for runs in [false, true] {
        let s = got.fold(true).extend(&t.mem, 900, runs).unwrap();
        assert!(!same(&s, &got) && s.runs == runs);
        assert!(s.ents.iter().all(|e| (e.run != NO_RUN) == runs), "{runs}");
        holds(&s, &t, 900, "extended");
    }

    // The table's own, once it is frozen: a scan's, and the segment work's
    // where it is the first.
    let own = got.clone().brought_to_the_end(&t.mem).unwrap();
    assert!(!same(&own, &got) && own.side.is_empty() && own.fresh.is_empty());
    holds(&own, &t, 1_000, "a frozen table's");
    let own = t.mem.order.whole_apart(&t.mem).expect("most of it filed");
    assert!(!same(&own, &got));
    assert_eq!(own.ents.len(), 1_000, "a frozen table's own");
}

/// Handles on several threads over one table while a writer adds to it: each
/// gets an order of at least the entries it asked for and of each entry
/// below its end once, whatever filings and folds went on beside it, and a
/// handle near enough to file for itself is never kept waiting.
#[test]
fn handles_on_several_threads_share_one_order() {
    let mut rng = rng();
    let t = Written::new();
    for k in keys(40_000, &mut rng) {
        t.put(&k);
    }
    let committed = std::sync::atomic::AtomicUsize::new(100);
    let apart = std::sync::atomic::AtomicUsize::new(0);
    let passes = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|threads| {
        let handles = [(); 4].map(|_| {
            threads.spawn(|| {
                let mut mine: Option<std::sync::Arc<Snapshot>> = None;
                loop {
                    let n = committed.load(AtomicOrdering::Acquire);
                    let file = |s: &mut std::sync::Arc<Snapshot>| {
                        let from = s.covers();
                        if from < n {
                            std::sync::Arc::make_mut(s).file(&t.mem, from..n)?;
                        }
                        Ok(())
                    };
                    let near = mine.is_some();
                    let got = t.mem.order.reach(&t.mem, n, mine.as_ref(), near, file);
                    let got = got.unwrap().unwrap_or_else(|| {
                        apart.fetch_add(1, AtomicOrdering::Relaxed);
                        let mut s = mine.clone().expect("near");
                        file(&mut s).unwrap();
                        s
                    });
                    assert!(got.covers() >= n);
                    assert_eq!(entries(&got), got.covers());
                    let mut seen = vec![false; got.covers()];
                    let mut at = got.cursor(b"");
                    let mut last: Option<Vec<u8>> = None;
                    while let Some((k, u)) = got.peek(at) {
                        assert!(last.as_deref().is_none_or(|l| l < k), "in order");
                        last = Some(k.to_vec());
                        assert!(
                            !std::mem::replace(&mut seen[u.mem as usize], true),
                            "an entry twice"
                        );
                        got.advance(&mut at);
                    }
                    assert!(seen.iter().all(|&s| s), "every entry below its end");
                    mine = Some(got);
                    passes.fetch_add(1, AtomicOrdering::Relaxed);
                    if n == 40_000 {
                        break;
                    }
                }
            })
        });
        let mut n = 100;
        while n < 40_000 {
            n = (n + 1 + rng() as usize % 400).min(40_000);
            committed.store(n, AtomicOrdering::Release);
            // Two passes a commit, so that most are met by more than one.
            let until = passes.load(AtomicOrdering::Relaxed) + 2;
            while n < 40_000 && passes.load(AtomicOrdering::Relaxed) < until {
                assert!(!handles.iter().any(|h| h.is_finished()), "a handle fell");
                std::thread::yield_now();
            }
        }
    });
    let last = reach(&t, 40_000, None);
    holds(&last, &t, 40_000, "the end");
    // How often is the machine's: the count is here to be read.
    eprintln!("filed apart {}", apart.into_inner());
}

/// A frozen table's own order is what the scans filed while it was live,
/// brought to the table's end and set once: for the first scan that needs it
/// and every other, or for the segment work's thread where the scans filed
/// at least half of the table.
#[test]
fn a_frozen_tables_order_is_made_of_what_the_scans_filed() {
    for (filed, by_scan) in [
        (0, true),
        (10, true),
        (700, true),
        (0, false),
        (400, false),
        (600, false),
        (1_000, false),
    ] {
        let mut rng = rng();
        let t = Written::new();
        for k in keys(1_000, &mut rng) {
            t.put(&k);
        }
        let live = (filed > 0).then(|| reach(&t, filed, None));
        let sorts = AtomicU64::new(0);
        let what = format!("{filed} filed, by a scan {by_scan}");
        let own = if by_scan {
            let own = t.mem.order.whole(&t.mem, &sorts).unwrap();
            assert_eq!(
                sorts.load(AtomicOrdering::Relaxed),
                (filed == 0) as u64,
                "{what}: sorted from nothing"
            );
            own
        } else {
            let own = t.mem.order.whole_apart(&t.mem);
            assert_eq!(own.is_some(), filed * 2 >= 1_000, "{what}: worth it");
            let Some(own) = own else {
                assert!(t.mem.snaps.best().is_none());
                continue;
            };
            own
        };
        assert!(
            own.side.is_empty() && own.fresh.is_empty(),
            "{what}: one run"
        );
        assert_eq!((own.live_len, own.bases.len()), (0, 0), "{what}: a base");
        let run: Vec<_> = own
            .ents
            .iter()
            .map(|e| (own.key_of(e).to_vec(), e.slot))
            .collect();
        assert!(run == t.sorted(0..1_000), "{what}: every entry in order");
        if let Some(live) = &live {
            assert!(
                std::sync::Arc::ptr_eq(&own.arena, &live.arena),
                "{what}: no key copied again"
            );
        }
        for _ in 0..3 {
            let again = t.mem.order.whole(&t.mem, &sorts).unwrap();
            assert!(std::sync::Arc::ptr_eq(&own, &again), "{what}: set once");
        }
        // For a scan of a state whose live table this was, at its commit:
        // the order brought to the table's end, where it was brought there
        // under the lock.
        let older = reach(&t, 500, live.as_ref());
        let held = if by_scan { 1_000 } else { filed.max(500) };
        assert_eq!(older.covers(), held, "{what}: for an older state's scan");
    }
}

/// A store whose scans merge their sources, its directory gone with it.
struct Merging(Option<Db>, PathBuf);

impl Merging {
    fn new(name: &str, direct_ingest: bool) -> Merging {
        let name = format!("supdb-next-order-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            direct_ingest,
            scan_block_cache: false,
            ..Options::default()
        };
        Merging(Some(Db::create(&dir, opts).unwrap()), dir)
    }
}

impl std::ops::Deref for Merging {
    type Target = Db;
    fn deref(&self) -> &Db {
        self.0.as_ref().expect("open")
    }
}

impl std::ops::DerefMut for Merging {
    fn deref_mut(&mut self) -> &mut Db {
        self.0.as_mut().expect("open")
    }
}

impl Drop for Merging {
    fn drop(&mut self) {
        drop(self.0.take());
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// How many keys a scan through `r` answers, and the order it walked.
fn scanned(r: &Reader) -> (usize, std::sync::Arc<Snapshot>) {
    let mut keys = 0;
    let mut last: Option<Vec<u8>> = None;
    r.scan(b"", usize::MAX, |k, _| {
        assert!(last.as_deref().is_none_or(|l| l <= k), "in order");
        if last.as_deref() != Some(k) {
            last = Some(k.to_vec());
            keys += 1;
        }
    })
    .unwrap();
    let held = r.fs().order.borrow();
    (keys, held.as_ref().expect("scanned").1.clone())
}

/// A scan of an older commit walks little past it: an order that holds more
/// than `ORDER_PAST` entries of later commits is cut to the scan's own, since
/// each is a key to pass over. Over a run's table it is cut wherever it holds
/// one: nothing there hides a later commit's key but the count of entries.
#[test]
fn a_scan_of_an_older_commit_walks_little_past_it() {
    for run in [false, true] {
        let mut db = Merging::new(&format!("older-{run}"), run);
        let mut n = 0u32;
        let mut commit = |db: &mut Db, more: usize| {
            for _ in 0..more {
                db.append(&n.to_be_bytes(), b"v");
                n += 1;
            }
            db.commit().unwrap();
        };
        let scanned = |r: &Reader| {
            let (keys, order) = scanned(r);
            (keys, order.covers())
        };
        commit(&mut db, 1_000);
        let [new, old, older] = [(); 3].map(|_| db.reader().unwrap());
        old.snapshot();
        older.snapshot();
        commit(&mut db, 10);
        let ordered = {
            let _pin = new.entered();
            new.mem().ordered
        };
        assert_eq!(ordered, run, "the run's table, or the hashed one");
        assert_eq!(scanned(&new), (1_010, 1_010), "run {run}");
        let few = (1_000, if run { 1_000 } else { 1_010 });
        assert_eq!(scanned(&old), few, "run {run}: a few past it");
        commit(&mut db, order::ORDER_PAST);
        let all = 1_010 + order::ORDER_PAST;
        assert_eq!(scanned(&new), (all, all), "run {run}");
        assert_eq!(scanned(&older), (1_000, 1_000), "run {run}: many past it");
        assert_eq!(scanned(&old), few, "run {run}: what it holds stands");
    }
}

/// A handle that scanned a frozen table by its order alone walks the copy of
/// its chains from the first scan after the seal has made one, and stays with
/// it: each frozen key it walked was three reads apart in the table.
#[test]
fn a_scan_takes_a_seals_copy_of_a_frozen_table_once_it_is_there() {
    let mut db = Merging::new("sealed", false);
    for value in [b"one", b"two"] {
        for k in 0..500u32 {
            db.append(&k.to_be_bytes(), value);
        }
        db.commit().unwrap();
    }
    // Far from every scan: this seal makes no copy of its own.
    db.hold_seal_landing(true);
    db.seal().unwrap();
    db.append(b"live", b"v");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let (keys, before) = scanned(&r);
    assert_eq!(keys, 501);
    assert!(!before.frozen_copied(), "by the order alone");
    let (_, again) = scanned(&r);
    assert!(std::sync::Arc::ptr_eq(&again, &before), "it stands");
    // What a seal near a scan does (`Db::seal`).
    let copy = {
        let _pin = r.entered();
        let frozen = &r.state().frozen[0];
        let slots: Vec<u32> = before.bases[0].ents.iter().map(|e| e.slot).collect();
        let copy = Snapshot::from_frozen(frozen, &slots, None).expect("made");
        let copy = std::sync::Arc::new(copy);
        assert!(frozen.snaps.copied.set(copy.clone()));
        let over = Snapshot::over_bases(vec![copy.clone()], true);
        assert!(r.publish_snapshot(&std::sync::Arc::new(over)));
        copy
    };
    let (keys, after) = scanned(&r);
    assert_eq!(keys, 501);
    assert!(
        std::sync::Arc::ptr_eq(&after.bases[0], &copy),
        "by the copy"
    );
    let (_, again) = scanned(&r);
    assert!(std::sync::Arc::ptr_eq(&again, &after), "and it stands");
    db.hold_seal_landing(false);
}

/// A scan that reads what is staged files each staged key once, however many
/// scans its batch sees: the handle's order goes on from where its last scan
/// left it, past the committed entries that the table's holds.
#[test]
fn a_batchs_scans_file_each_staged_key_once() {
    let mut db = Merging::new("staged", false);
    let key = |k: u32| (k.wrapping_mul(0x9e37_79b1)).to_be_bytes();
    for k in 0..1_000 {
        db.append(&key(k), b"v");
    }
    db.commit().unwrap();
    for k in 1_000..2_000 {
        db.append(&key(k), b"v");
    }
    let (keys, order) = scanned(&db);
    assert_eq!(
        (keys, order.covers()),
        (2_000, 2_000),
        "the staged keys too"
    );
    let filed = order.arena.len();
    drop(order);
    for k in 2_000..2_020 {
        db.append(&key(k), b"v");
        let (keys, order) = scanned(&db);
        assert_eq!(keys, k as usize + 1);
        assert_eq!(
            order.arena.len() - filed,
            (k as usize - 1_999) * 4,
            "the keys staged since, and no other again"
        );
    }
    db.commit().unwrap();
}
