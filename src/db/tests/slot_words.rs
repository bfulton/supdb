use super::*;
use std::collections::BTreeMap;

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

/// A word of a slot: what it is, and where in the slot it stands.
type Word = (String, std::ops::Range<usize>);

/// The words of the manifest at `base` in `b`, in order, those of the table
/// of extents behind it among them, and where they end.
fn words_of(b: &[u8], base: usize) -> (Vec<Word>, usize) {
    let mut at = base + 25;
    let mut words: Vec<Word> = vec![
        ("sequence".into(), base + 9..base + 17),
        ("length".into(), base + 17..base + 21),
    ];
    let num = |r: std::ops::Range<usize>| {
        let mut w = [0; 8];
        w[..r.len()].copy_from_slice(&b[r]);
        u64::from_le_bytes(w) as usize
    };
    let mut word = |what: String, n: usize| {
        words.push((what, at..at + n));
        at += n;
        at - n..at
    };
    word("covered".into(), 8);
    let names = num(word("count".into(), 4));
    for i in 0..names {
        let kind = word(format!("name {i} kind"), 1);
        if b[kind.start] == NAME_WHOLE {
            let n = num(word(format!("name {i} length"), 4));
            word(format!("name {i} bytes"), n);
            continue;
        }
        word(format!("name {i} id"), 8);
        word(format!("name {i} end"), 8);
        for fence in ["low", "high"] {
            if fence == "high" && b[word(format!("name {i} high said"), 1).start] == 0 {
                continue;
            }
            word(format!("name {i} {fence} shared"), 2);
            let n = num(word(format!("name {i} {fence} rest"), 4));
            word(format!("name {i} {fence} bytes"), n);
        }
    }
    let format = num(word("format".into(), 4));
    word("needs log".into(), 8);
    word("says".into(), 4);
    if store_format_in_one(format as u32) {
        word("table magic".into(), 8);
        word("table length".into(), 4);
        word("table crc".into(), 4);
        word("table end".into(), 8);
        let rows = num(word("table count".into(), 4));
        for i in 0..rows {
            let n = num(word(format!("row {i} length of name"), 4));
            word(format!("row {i} name"), n);
            word(format!("row {i} base"), 8);
            word(format!("row {i} length"), 8);
            word(format!("row {i} head"), 4);
        }
    }
    words.retain(|w| !w.1.is_empty());
    (words, at)
}

/// The checksums of the manifest at `base` in `b` made of what it holds,
/// where its lengths leave it any.
fn summed(b: &mut [u8], base: usize) {
    let seq = b[base + 9..base + 17].to_vec();
    let mut sum = |head: usize| -> Option<usize> {
        let n = u32::from_le_bytes(b.get(head..head + 4)?.try_into().unwrap()) as usize;
        let end = (head + 8).checked_add(n)?;
        let crc = block::crc32_resume(crc32(&seq), b.get(head + 8..end)?);
        b[head + 4..head + 8].copy_from_slice(&crc.to_le_bytes());
        Some(end)
    };
    if let Some(table) = sum(base + 17) {
        sum(table + 8);
    }
}

/// What `word` of `b` is changed to, by what each change is.
fn changes(b: &[u8], words: &[Word], i: usize) -> Vec<(&'static str, Vec<u8>)> {
    let r = words[i].1.clone();
    let was = &b[r.clone()];
    let mut out = Vec::new();
    let mut to = |what, w: Vec<u8>| {
        let mut to = b.to_vec();
        to[r.clone()].copy_from_slice(&w);
        out.push((what, to));
    };
    if was.len() <= 8 {
        let mut w = [0; 8];
        w[..was.len()].copy_from_slice(was);
        let v = u64::from_le_bytes(w);
        for (what, v) in [
            ("up", v.wrapping_add(1)),
            ("down", v.wrapping_sub(1)),
            ("doubled", v.wrapping_mul(2)),
            ("greatest", u64::MAX),
        ] {
            to(what, v.to_le_bytes()[..was.len()].to_vec());
        }
    } else {
        for (what, at) in [("first up", 0), ("last up", was.len() - 1)] {
            let mut w = was.to_vec();
            w[at] = w[at].wrapping_add(1);
            to(what, w);
        }
    }
    to("zero", vec![0; was.len()]);
    to("reversed", was.iter().rev().copied().collect());
    // The next word of its width.
    if let Some((_, n)) = words[i + 1..].iter().find(|w| w.1.len() == r.len()) {
        let mut to = b.to_vec();
        to[r.clone()].copy_from_slice(&b[n.clone()]);
        to[n.clone()].copy_from_slice(&b[r]);
        out.push(("swapped", to));
    }
    out.retain(|(_, to)| to != b);
    out
}

/// Every value the store holds, by a scan, and the same by a read of each
/// key of `model`.
fn answers(db: &Db, model: &Model) -> std::result::Result<Model, String> {
    let mut got = Model::new();
    let mut add = |k: &[u8], v: &[u8]| got.entry(k.to_vec()).or_default().push(v.to_vec());
    db.scan(b"", usize::MAX, &mut add)
        .map_err(|e| format!("scan: {e}"))?;
    for (k, want) in model {
        let mut vals = Vec::new();
        let read = db.read_all(k, |v: &[u8]| vals.push(v.to_vec()));
        read.map_err(|e| format!("read: {e}"))?;
        if &vals != want {
            got.insert(k.clone(), vals);
        }
    }
    Ok(got)
}

fn copied(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

fn found(dir: &Path) -> BTreeMap<std::ffi::OsString, Vec<u8>> {
    let files = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap());
    files
        .map(|e| (e.file_name(), std::fs::read(e.path()).unwrap()))
        .collect()
}

fn slot_opts(sealed: bool, one_file: bool) -> Options {
    let _ = sealed;
    Options {
        #[cfg(feature = "cipher")]
        encryption: if sealed {
            Encryption::Cipher(vault::tests::cipher(9))
        } else {
            Encryption::None
        },
        one_file,
        seal_bytes: 1 << 20,
        partition_bytes: Some(8 << 10),
        l0_trigger: 2,
        direct_ingest: false,
        direct_puts: false,
        join_partitions: false,
        ..Options::default()
    }
}

/// A store of partitions, a segment above them with deletes, a log retired
/// and one with commits no slot covers; and what it holds.
fn store(dir: &Path, opts: Options) -> Model {
    let mut db = Db::create(dir, opts).unwrap();
    let mut model = Model::new();
    let key = |k: u32| format!("k{:05}", k * 7919 % 300).into_bytes();
    let mut put = |db: &mut Db, k: u32, v: &[u8]| {
        db.append(&key(k), v);
        model.entry(key(k)).or_default().push(v.to_vec());
    };
    for k in 0..300u32 {
        put(&mut db, k, &[k as u8; 30]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    for k in 0..60u32 {
        put(&mut db, k, b"above");
    }
    db.commit().unwrap();
    for k in 150..180u32 {
        db.delete(&key(k));
    }
    db.commit().unwrap();
    db.seal().unwrap();
    db.settle().unwrap();
    for k in 40..80u32 {
        put(&mut db, k, b"log");
    }
    db.commit().unwrap();
    db.sync().unwrap();
    for k in 150..180u32 {
        model.remove(&key(k));
    }
    let (parts, above) = db.levels();
    assert!(parts >= 3 && above >= 1, "premise: {parts}, {above}");
    assert_eq!(answers(&db, &model).unwrap(), model, "premise");
    db.crash();
    model
}

/// What an open of the store at `dir` makes of it: refused, in words, or
/// what it says otherwise than `model`; nothing where it answers the same,
/// now and after a write, a flush and a reopen.
fn opened(
    dir: &Path,
    opts: impl Fn() -> Options,
    model: &Model,
) -> std::result::Result<(), String> {
    let before = found(dir);
    let mut model = model.clone();
    let mut db = match Db::open(dir, opts()) {
        Ok(db) => db,
        Err(e) => {
            let e = e.to_string();
            let after = found(dir);
            let gone: Vec<_> = before
                .iter()
                .filter(|(n, b)| after.get(*n) != Some(b))
                .map(|(n, _)| n)
                .collect();
            return match gone.is_empty() {
                true => Ok(()),
                false => Err(format!("REFUSED, and {gone:?} changed: {e}")),
            };
        }
    };
    let same = |db: &Db, model: &Model, when: &str| match answers(db, model) {
        Ok(got) if &got == model => Ok(()),
        Ok(got) => {
            let n = |m: &Model| m.values().map(Vec::len).sum::<usize>();
            Err(format!("WRONG {when}: {} of {} values", n(&got), n(model)))
        }
        Err(e) => Err(format!("ERRORS {when}: {e}")),
    };
    same(&db, &model, "at once")?;
    db.append(b"k00300x", b"later");
    model.insert(b"k00300x".to_vec(), vec![b"later".to_vec()]);
    let later = |e: crate::Error| format!("ERRORS at a write: {e}");
    db.commit().map_err(later)?;
    same(&db, &model, "after a write")?;
    db.flush().map_err(later)?;
    same(&db, &model, "after a flush")?;
    db.close().map_err(later)?;
    let db = Db::open(dir, opts()).map_err(|e| format!("ERRORS at a reopen: {e}"))?;
    same(&db, &model, "after a reopen")
}

/// What a slot has for the files a segment is given once it stands, in each kind
/// of store: the place of each in a store of one file, half of `SLOT_ROW` at the
/// most, and nothing in any other, whose slot names the segments alone. That is
/// what a run's close asks the device for beside what the slot written last says
/// (`Db::run_close_writes`).
#[test]
fn a_slot_of_one_file_has_a_row_for_each_file_a_segment_is_given_later() {
    for (sealed, one_file) in [(false, false), (false, true), (true, false), (true, true)] {
        if sealed && !cfg!(feature = "cipher") {
            continue;
        }
        let what = format!("sealed {sealed}, one file {one_file}");
        let dir = crate::scratch::path(&format!("slot-rows-{sealed}-{one_file}"));
        let _ = std::fs::remove_dir_all(&dir);
        store(&dir, slot_opts(sealed, one_file));
        let mut db = Db::open(&dir, slot_opts(sealed, one_file)).unwrap();
        db.settle().unwrap();
        let names: Vec<String> = {
            let _op = db.op();
            db.segs().iter().map(|s| s.name.clone()).collect()
        };
        let covered = db.wal.seq;
        let image = || manifest_image(&db.dir, 1 << 40, covered, 0, 0, &names).unwrap();
        let with = image().len();
        let given: Vec<_> = names
            .iter()
            .flat_map(|n| [Db::ord_name_for(n), zfile::zpg_name_for(n)])
            .flatten()
            .map(|n| db.dir.join(n))
            .filter(|p| vault::is_file(p))
            .collect();
        assert!(given.len() >= names.len(), "{what}: premise: {given:?}");
        for p in &given {
            vault::remove_file(p).unwrap();
        }
        let rows = with - image().len();
        assert_eq!(rows > 0, one_file, "{what}: {rows} bytes");
        assert!(
            rows as u64 <= write::SLOT_ROW / 2 * given.len() as u64,
            "{what}: {rows} bytes for {} files",
            given.len()
        );
        drop(db);
        // And beside what the slot lacks of the other one, and the 64 KiB of the
        // rest, a run's close asks for those rows.
        let _ = std::fs::remove_dir_all(&dir);
        store(&dir, slot_opts(sealed, one_file));
        let mut db = Db::open(
            &dir,
            Options {
                direct_ingest: true,
                ..slot_opts(sealed, one_file)
            },
        )
        .unwrap();
        // With nothing of the log's left in the live table, where no run begins.
        db.flush().unwrap();
        db.settle().unwrap();
        db.append(b"z", b"a run's");
        db.commit().unwrap();
        assert!(db.direct.is_some(), "{what}: premise: a run");
        let lacks = {
            let len = |n| std::fs::metadata(dir.join(n)).unwrap().len();
            len(MANIFEST_SLOTS[0]).abs_diff(len(MANIFEST_SLOTS[1]))
        };
        let least = lacks + rows as u64 + (64 << 10);
        let asks = {
            let _op = db.op();
            db.run_close_writes().unwrap()
        };
        assert!(asks >= least, "{what}: {asks} asked, {least} at the least");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Every word of a slot of a store of `slot_opts(sealed, one_file)` changed,
/// one at a time, under the checksums and the seal made for what it then
/// says, and no other slot beside it: the open refuses it with every file as
/// it was, or answers as the store did.
fn every_word_changed(sealed: bool, one_file: bool) {
    let opts = || slot_opts(sealed, one_file);
    let home = |what: &str| crate::scratch::path(&format!("slot-{what}-{sealed}-{one_file}"));
    let (dir, held, at) = (home("store"), home("held"), home("changed"));
    let _ = std::fs::remove_dir_all(&dir);
    let model = store(&dir, opts());
    let mut slots = MANIFEST_SLOTS.map(|n| (std::fs::read(dir.join(n)).unwrap(), n));
    slots.sort_by_key(|(b, _)| u64::from_le_bytes(b[9..17].try_into().unwrap()));
    let [(_, older), (slot, newest)] = slots;
    std::fs::remove_file(dir.join(older)).unwrap();
    // The same store under the same key, for its vault.
    copied(&dir, &held);
    let holder = sealed.then(|| Db::open(&held, opts()).unwrap());
    let plain = slot.clone();
    #[cfg(feature = "cipher")]
    let v = holder.as_ref().map(|h| vault::under(&h.dir).unwrap());
    #[cfg(feature = "cipher")]
    let plain = v.as_ref().map_or(plain, |v| {
        let mut plain = Vec::new();
        v.resealed(&slot, |b| plain.clone_from(b));
        plain
    });
    let base = if sealed { 4 } else { 0 };
    let (mut words, mut end) = words_of(&plain, base);
    if sealed {
        let mut word = |end: &mut usize, what: String, n: usize| {
            words.push((what, *end..*end + n));
            *end += n;
        };
        for (what, n) in [("flags", 1), ("id", 8), ("own", 16), ("at", 8), ("tag", 16)] {
            word(&mut end, format!("place {what}"), n);
        }
        let mut file = 0;
        while end < plain.len() {
            let key = plain[end + 16] as usize;
            for (what, n) in [("token", 16), ("length of key", 1), ("key", key)] {
                word(&mut end, format!("file {file} {what}"), n);
            }
            file += 1;
        }
        words.push(("length of all".into(), 0..base));
    }
    assert_eq!(end, plain.len(), "premise: every word of the slot");
    let mut lies = Vec::new();
    for i in 0..words.len() {
        for (what, mut to) in changes(&plain, &words, i) {
            // What the slot covers is lowered here, and no two names of the
            // table change places.
            let word = words[i].0.as_str();
            if word == "covered" && ["up", "doubled"].contains(&what)
                || word.starts_with("row") && word.ends_with("name") && what == "swapped"
            {
                continue;
            }
            summed(&mut to, base);
            #[cfg(feature = "cipher")]
            if let Some(v) = &v {
                to = v.resealed(&slot, |b| *b = to);
            }
            copied(&dir, &at);
            std::fs::write(at.join(newest), &to).unwrap();
            if let Err(e) = opened(&at, opts, &model) {
                lies.push(format!("{} {what}: {e}", words[i].0));
            }
        }
    }
    assert!(lies.is_empty(), "{}", lies.join("\n"));
    drop(holder);
    for d in [dir, held, at] {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn a_slot_with_a_word_changed_is_refused_or_answers_as_before() {
    every_word_changed(false, false);
}

#[test]
fn a_slot_in_one_file_with_a_word_changed_is_refused_or_answers_as_before() {
    every_word_changed(false, true);
}

#[cfg(feature = "cipher")]
#[test]
fn a_sealed_slot_with_a_word_changed_is_refused_or_answers_as_before() {
    every_word_changed(true, false);
}

#[cfg(feature = "cipher")]
#[test]
fn a_sealed_slot_in_one_file_with_a_word_changed_is_refused_or_answers_as_before() {
    every_word_changed(true, true);
}

/// A store whose log is left with file 0, none of id 1, and file 2, with
/// `behind` commits in it: as a power cut leaves two names no sync had
/// covered, the later kept, and, `synced` before it, as only a loss of the
/// file itself does. `placed`, the slot is one a seal wrote over file 0. What
/// four lives of it answer, each killed or closed.
fn lives_over_a_hole(
    sync: SyncPolicy,
    sealed: bool,
    behind: u32,
    kill: bool,
    placed: bool,
    synced: bool,
) -> std::result::Result<(), String> {
    let opts = || Options {
        sync,
        seal_rotates_wal: false,
        ..slot_opts(sealed, false)
    };
    let dir = crate::scratch::path(&format!(
        "log-hole-{sync:?}-{sealed}-{behind}-{kill}-{placed}-{synced}"
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, opts()).unwrap();
    let key = |k: u32| format!("k{k:03}").into_bytes();
    let put = |db: &mut Db, k: u32| {
        db.put(&key(k), &k.to_le_bytes());
        db.commit().unwrap();
    };
    (0..3).for_each(|k| {
        put(&mut db, k);
        // The slot of a seal that leaves the log in the file it was in.
        if placed && k == 1 {
            db.flush().unwrap();
            db.settle().unwrap();
        }
    });
    db.rotate_wal().unwrap();
    (3..5).for_each(|k| put(&mut db, k));
    db.rotate_wal().unwrap();
    (5..5 + behind).for_each(|k| put(&mut db, k));
    if synced {
        db.sync().unwrap();
    }
    let kept: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| !p.ends_with("LOCK") && !p.ends_with("wal-00000001"))
        .map(|p| (p.clone(), std::fs::read(&p).unwrap()))
        .collect();
    db.crash();
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    kept.iter().for_each(|(p, b)| std::fs::write(p, b).unwrap());
    let mut held = 3;
    for life in 0..4 {
        let mut db = Db::open(&dir, opts()).map_err(|e| format!("life {life}: {e}"))?;
        let mut got = Vec::new();
        db.scan(b"", usize::MAX, |k, v| got.push((k.to_vec(), v.to_vec())))
            .map_err(|e| format!("life {life}: {e}"))?;
        let want: Vec<_> = (0..held)
            .map(|k| (key(k), k.to_le_bytes().to_vec()))
            .collect();
        if got != want {
            return Err(format!("life {life}: {} of {held} commits", got.len()));
        }
        (held..held + 2).for_each(|k| put(&mut db, k));
        held += 2;
        // The first file retires behind the slot of the second life's seal.
        if life > 0 {
            db.flush().unwrap();
            db.settle().unwrap();
        }
        db.sync().unwrap();
        match kill {
            true => db.crash(),
            false => db.close().unwrap(),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// A power cut can keep the name of a log file and lose the one before it,
/// where no sync had covered either: the log ends before the hole, and each
/// life after goes on from there, the ones after the first file has retired
/// too, whose slots need the file past the hole and not the one that never
/// was. A file lost that a sync had covered is refused, whatever the policy.
#[test]
fn a_hole_in_the_logs_ids_is_no_file_a_slot_needs() {
    let mut wrong = Vec::new();
    for sync in [
        SyncPolicy::Always,
        SyncPolicy::EveryN(u32::MAX),
        SyncPolicy::Explicit,
    ] {
        for sealed in [false, true] {
            if sealed && !cfg!(feature = "cipher") {
                continue;
            }
            for bits in 0..16u32 {
                let [some, kill, placed, synced] = [1, 2, 4, 8].map(|b| bits & b != 0);
                let always = matches!(sync, SyncPolicy::Always);
                // Nothing written after the file was lost says that it held
                // anything, but for a slot's place.
                if synced && !some && !always && !(sealed && placed) {
                    continue;
                }
                let behind = 2 * u32::from(some);
                let said = lives_over_a_hole(sync, sealed, behind, kill, placed, synced);
                let durable = synced || always;
                let right = match &said {
                    Ok(()) => !durable,
                    Err(e) => durable && e.starts_with("life 0") && e.contains("missing"),
                };
                if !right {
                    wrong.push(format!(
                        "{sync:?}, sealed {sealed}, {behind} behind, kill {kill}, placed \
                         {placed}, synced {synced}: {said:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
