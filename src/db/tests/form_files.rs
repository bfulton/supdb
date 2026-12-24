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

/// A purchase is priced over the files its pick would attach. Where the
/// reading from the files picks the coding they are not in, they cover
/// nothing, so it hands no price and leaves the pick as it was; and the
/// sample taken in its place prices the build, by the pick it makes
/// itself, as a sample does that found the pick standing.
#[test]
fn a_reading_prices_no_attach_of_files_its_own_pick_refuses() {
    let d = scratch("priced");
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_budget(1 << 30);
    let mut db = store(&d, |o| {
        o.zpages = ZPages::Auto;
        o.zpages_land_pct = 0;
        o.zpages_inject = Some(inject.clone());
    });
    let segs = partitions(&db);
    let sampled = |m: &mut Maint| {
        m.z_sample_start();
        crate::bytes::wait_for("the sample ends", || {
            m.z_sampling
                .as_ref()
                .is_some_and(|s| s.handle.is_finished())
        });
        m.z_sample_collect();
        m.z_sample_ready.take().expect("premise: a reading")
    };
    db.with_maint(|m| {
        for seg in &segs {
            m.z_start(seg.clone(), ZKind::Build, true);
            let b = m.zbuild.take().expect("premise: a build");
            m.z_collect(b);
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(forms(&db), segs.len(), "premise: a file each");
    // With no reader yet the pick is the block coding, the files' own: the
    // reading and the sample both offer the attach.
    db.with_maint(|m| {
        assert!(segs
            .iter()
            .all(|s| m.z_ahead_coding.get(&form(s)) == Some(&false)));
        assert!(m.z_reading_from_files());
        assert_eq!(m.z_coding_pick, Some(zselect::Coding::Block));
        assert!(m.z_sample_ready.take().unwrap().attach);
        assert!(sampled(m).attach);
        m.z_coding_pick = None;
        Ok(())
    })
    .unwrap();
    // After one it is the raw tails, which fit the budget.
    let mut seen = 0;
    db.scan(b"", 10, |_, _| seen += 1).unwrap();
    assert_eq!(seen, 10, "premise: a reader");
    db.with_maint(|m| {
        let stands = m.z_reading_from_files();
        assert!(!stands, "{:?}", m.z_sample_ready);
        assert!(m.z_sample_ready.is_none());
        assert_eq!(m.z_coding_pick, None, "a reading not handed picks nothing");
        let first = sampled(m);
        assert_eq!(m.z_coding_pick, Some(zselect::Coding::RawTails));
        assert!(!first.attach, "{first:?}");
        // Nothing is on disk for the pick, before the sample or after.
        assert_eq!(m.z_files_cover().on_disk, 0);
        // A pick that stands makes no reading of the files at all.
        assert!(!m.z_reading_from_files());
        Ok(())
    })
    .unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}

/// A file its own attach refused is no file on disk to a purchase, which
/// builds that partition again: the cover leaves it out, and a reading and a
/// sample price a build beside the attach of the others.
#[test]
fn a_file_its_attach_refused_is_priced_as_a_build() {
    let d = scratch("refused-priced");
    let inject = std::sync::Arc::new(ZInject::new());
    inject.set_budget(1 << 30);
    // Its partition covered by its records, so that a reading stands.
    inject.set_records_resident(1.0);
    let mut db = store(&d, |o| {
        o.zpages = ZPages::Auto;
        o.zpages_land_pct = 0;
        o.zpages_cover_resident = true;
        o.zpages_inject = Some(inject.clone());
    });
    let segs = partitions(&db);
    db.with_maint(|m| {
        for seg in &segs {
            m.z_start(seg.clone(), ZKind::Build, true);
            let b = m.zbuild.take().expect("premise: a build");
            m.z_collect(b);
        }
        Ok(())
    })
    .unwrap();
    // What a reading of each kind takes for on disk: the price is the
    // attach's alone where that is every file.
    let attach_alone = |m: &Maint| {
        let r = m.z_sample_ready.as_ref().expect("premise: a reading");
        let whole = m.z_sample_last.as_ref().unwrap().attach_per_file * segs.len() as f64;
        (r.c_build - whole).abs() <= 1e-9 * whole
    };
    let look = |m: &mut Maint| {
        assert!(m.z_reading_from_files(), "premise: a reading stands");
        let files = attach_alone(m);
        m.z_sample_ready = None;
        m.z_sample_start();
        crate::bytes::wait_for("the sample ends", || {
            m.z_sampling
                .as_ref()
                .is_some_and(|s| s.handle.is_finished())
        });
        m.z_sample_collect();
        let sample = attach_alone(m);
        m.z_sample_ready = None;
        (m.z_files_cover().on_disk, files, sample)
    };
    db.with_maint(|m| {
        assert_eq!(look(m), (segs.len(), true, true), "premise: all on disk");
        // A page of one file damaged, its trailer whole: the facts read as
        // before, and the attach refuses it.
        let (bad, path) = (&segs[0], d.join(form(&segs[0])));
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[..256].fill(0x5a);
        std::fs::write(&path, bytes).unwrap();
        let ids = (Db::name_id(&bad.name), Db::name_end_seq(&bad.name));
        let (Some(id), Some(end)) = ids else {
            unreachable!("a partition's name")
        };
        assert!(!m.z_attach_on_disk(bad, id, end, true, false));
        assert_eq!(
            bad.z_declined.load(AtomicOrdering::Relaxed),
            zfile::DECLINED_REFUSED,
            "premise: refused"
        );
        assert!(path.exists(), "premise: under its name still");
        assert_eq!(look(m), (segs.len() - 1, false, false));
        Ok(())
    })
    .unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
