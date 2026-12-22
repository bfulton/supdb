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
        db.shared.retired_forms.push(tag, RetiredForm(form));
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
