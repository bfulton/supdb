use super::*;

/// The sweep at the end of an operation (`Options::forms_fit_sweep`)
/// is the upkeep's holder's, as the commit's is: a writer that has
/// lent it leaves what a publish replaced to the thread that has it,
/// since that thread frees what it replaced at its own passes and a
/// form it had just replaced could go under a read of its own if the
/// writer freed it meanwhile. That a handle holds its upkeep is the
/// cell not being empty and nothing else (`Reader::fs_home`), so the
/// lend is made here by emptying the cell, and no thread's timing
/// decides what the test sees.
#[test]
fn a_writer_that_has_lent_its_upkeep_leaves_the_sweep_to_the_thread_that_has_it() {
    let dir = std::env::temp_dir().join(format!("supdb-next-sweep-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        forms_to_fit: true,
        upkeep: Upkeep::Inline,
        publish_in_background: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    // A form a publish replaced, which no pinned reader can hold.
    let retire = |db: &Db| {
        let form = Box::into_raw(Box::new(CanonicalForm {
            form: std::sync::Arc::new(Cached::Clean),
            bytes: 0,
            at: 0,
        }));
        let tag = db.shared.readers.bump();
        db.shared
            .retired_forms
            .push(REACHED_OPEN, tag, RetiredForm(form));
    };

    // The holder's operation ends, and sweeps it.
    retire(&db);
    assert_eq!(db.retired_waiting(), (0, 1));
    drop(db.op());
    assert_eq!(
        db.retired_waiting(),
        (0, 0),
        "an operation end of the handle that holds its upkeep sweeps"
    );

    // Lent, the same operation end leaves it where it is. The upkeep
    // is put back before the count is judged, so a failure is the
    // count's and not a store closed with its upkeep away.
    retire(&db);
    let fs = db.r.lend_fs().expect("the writer holds its upkeep");
    assert!(!db.r.fs_home());
    drop(db.op());
    let lent = db.retired_waiting();
    *db.r.fs.0.get_mut() = Some(fs);
    assert_eq!(
        lent,
        (0, 1),
        "an operation end of a writer that has lent its upkeep sweeps nothing"
    );

    // Home again, the next one sweeps it.
    assert!(db.r.fs_home());
    drop(db.op());
    assert_eq!(
        db.retired_waiting(),
        (0, 0),
        "the upkeep home again, the operation end sweeps what waited"
    );
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A form file a reader holds back is swept for once in the span of a
/// retry, as a snapshot and a form held back are (`FIT_SWEEP_RETRY`), and
/// not at the end of every operation.
#[test]
fn a_held_form_file_is_swept_for_once_a_retry() {
    let dir = std::env::temp_dir().join(format!("supdb-next-sweep-z-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        forms_to_fit: true,
        upkeep: Upkeep::Inline,
        publish_in_background: false,
        zpages: ZPages::Always,
        zpages_min_bytes: 0,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..4000u32 {
        db.put(&i.to_be_bytes(), &[7; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.zpages_settle().unwrap();
    let h = db.reader().unwrap();
    h.snapshot();
    let sh = db.shared.clone();
    let ops = 10 * FIT_SWEEP_RETRY as usize;
    let mut sweeps = 0;
    {
        let _op = db.op();
        let seg = db.segs()[0].clone();
        assert!(
            z_take_cell(&sh, &seg, false),
            "premise: a form file: {:?}",
            db.zpage_counts()
        );
    }
    for _ in 0..ops {
        // A sweep takes the count of the ends since the last back to none.
        drop(db.op());
        sweeps += usize::from(sh.fit_skips.load(AtomicOrdering::Relaxed) == 0);
    }
    assert_eq!(sh.retired_z.len(), 1, "premise: held for every operation");
    assert!(
        (5..=12).contains(&sweeps),
        "{sweeps} sweeps over {ops} operations"
    );
    drop(h);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
