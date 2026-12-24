//! The form files on disk against what the store holds of them: what a
//! reading prices, what the record of their codings keeps, and what a
//! build that makes none leaves behind.

use super::*;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "supdb-next-form-files-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A store of a few partitions with their values in the records, which a
/// form file is made of, its segment work run where the test asks.
fn store(d: &Path, more: impl FnOnce(&mut Options)) -> Db {
    let mut o = Options {
        direct_ingest: false,
        publish_in_background: false,
        partition_bytes: Some(256 << 10),
        l0_trigger: 2,
        zpages: ZPages::Off,
        zpages_min_bytes: 0,
        ..Options::default()
    };
    more(&mut o);
    let mut db = Db::create(d, o).unwrap();
    for k in 0..12_000u32 {
        db.append(
            format!("key-{k:06}").as_bytes(),
            &vec![(k % 251) as u8; 100 + k as usize % 7],
        );
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(partitions(&db).len() >= 3, "premise: partitions");
    db
}

fn partitions(db: &Db) -> Vec<std::sync::Arc<Seg>> {
    let _op = db.op();
    db.segs().iter().filter(|s| s.level > 0).cloned().collect()
}

fn form(seg: &Seg) -> String {
    zfile::zpg_name_for(&seg.name).unwrap()
}

fn forms(db: &Db) -> usize {
    let names = vault::names(&db.dir).unwrap();
    names.iter().filter(|n| n.starts_with("zpg-")).count()
}

/// A file its own attach refuses is gone from under the name once the
/// build in its place declines the partition, though the attach that
/// refused it was the same start's: no later look is asked of a declined
/// partition's file, and the next open would refuse it again. By a build
/// of the segment work's and by one made inline.
#[test]
fn a_file_refused_as_its_build_starts_is_removed_where_the_build_declines() {
    for inline in [false, true] {
        let d = scratch("refused");
        // A floor no partition reaches.
        let mut db = store(&d, |o| o.zpages_min_bytes = 1 << 30);
        let seg = partitions(&db)[0].clone();
        let declined = |s: &Seg| s.z_declined.load(AtomicOrdering::Relaxed);
        assert_eq!(declined(&seg), 0, "premise: refused by nothing yet");
        std::fs::write(d.join(form(&seg)), [0x5a; 8192]).unwrap();
        if inline {
            db.z_give(&seg);
        } else {
            db.with_maint(|m| {
                m.z_start(seg.clone(), ZKind::Build, false);
                assert_eq!(declined(&seg), zfile::DECLINED_REFUSED, "premise");
                let b = m.zbuild.take().expect("premise: a build");
                m.z_collect(b);
                Ok(())
            })
            .unwrap();
        }
        assert_ne!(declined(&seg), zfile::DECLINED_REFUSED, "premise: declined");
        assert_ne!(declined(&seg), 0, "premise: declined");
        assert_eq!(forms(&db), 0, "inline {inline}");
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
