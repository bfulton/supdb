//! An encrypted segment against the plain one, under a real cipher.
//!
//! `src/crypt.rs` holds the envelope's own arithmetic to its unit tests,
//! under a stand-in cipher. What is held here is the rest: that the readers
//! answer through an envelope exactly as they answer without one, on a
//! source that lends and on one that cannot; that AES-GCM fits the hook as
//! the hook is drawn; and that the envelope `encrypt_with_id` writes is, byte
//! for byte, the one on record in `tests/data/crypt-v2.bin`: the same file
//! `web/crypt.test.mjs` requires the browser's reader to read. The
//! layout is written down in Rust and in JavaScript, and that file is what
//! keeps the two from drifting.

use std::path::{Path, PathBuf};
use supdb::crypt::{self, EncryptOptions, Encrypted, Header, ReadOptions};
use supdb::{Blob, Bytes, MmapBytes, SegmentOptions, SegmentWriter, SparseBlob, VecBytes};

mod common;
use common::{kv, vf, Gcm};

const KEY: [u8; 32] = [7; 32];

type Written = Vec<(Vec<u8>, Vec<Vec<u8>>)>;

/// A segment whose runs straddle the inline bound: values in the index
/// record, in one block, and across several.
fn build(path: &Path, keys: usize, compress: bool) -> Written {
    let mut w = SegmentWriter::create(path, &SegmentOptions::default()).expect("create");
    w.set_compress(compress);
    let mut want = Vec::new();
    for k in 0..keys {
        let key = format!("term={k:08}").into_bytes();
        let n = [1, 2, 17, 200, 1500, 3, 40][k % 7];
        w.begin(&key).expect("begin");
        let vals: Vec<Vec<u8>> = (0..n).map(|i| format!("{k}:{i}").into_bytes()).collect();
        for v in &vals {
            w.value(v);
        }
        w.end().expect("end");
        want.push((key, vals));
    }
    w.finish(1).expect("finish");
    want
}

/// The envelope of the file at `plain`, written beside it.
fn encrypt_file(plain: &Path, key: &[u8; 32], opts: &EncryptOptions) -> (PathBuf, Header) {
    let out = plain.with_extension("enc");
    let mut f = std::fs::File::create(&out).unwrap();
    let src = unsafe { MmapBytes::open(plain) }.unwrap();
    let hdr = crypt::encrypt(&src, &mut f, &Gcm::new(key), opts).unwrap();
    (out, hdr)
}

/// A source with no memory to lend: the shape of a file handle.
struct Copying(Vec<u8>);

impl Bytes for Copying {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
        supdb::SliceBytes(&self.0).read_at(off, dst)
    }
}

/// What a whole walk of a reader answers: every key with each value, and
/// every key with its count.
type Walked = (Vec<(Vec<u8>, Vec<u8>)>, Vec<(Vec<u8>, u64)>);

/// Every key's values and count, and the whole scan, through `blob`.
fn answers<B: Bytes>(blob: &Blob<B>, want: &Written) -> Walked {
    assert_eq!(blob.keys(), want.len());
    for (key, vals) in want {
        let mut got: Vec<Vec<u8>> = Vec::new();
        let n = blob
            .read_all(key, vf(&mut |v| got.push(v.to_vec())))
            .expect("read_all");
        assert_eq!(&got, vals, "values of {}", String::from_utf8_lossy(key));
        assert_eq!(n, vals.len() as u64);
        assert_eq!(blob.count(key).expect("count"), vals.len() as u64);
    }
    assert_eq!(blob.count(b"term=nosuch").unwrap(), 0);
    let mut scanned = Vec::new();
    blob.scan(
        b"",
        usize::MAX,
        kv(&mut |k, v| scanned.push((k.to_vec(), v.to_vec()))),
    )
    .expect("scan");
    let mut counts = Vec::new();
    blob.scan_counts(b"", usize::MAX, |k, n| {
        counts.push((k.to_vec(), n));
        true
    })
    .expect("scan_counts");
    (scanned, counts)
}

#[test]
fn an_encrypted_segment_answers_as_the_plain_one_does() {
    for compress in [false, true] {
        let dir = common::scratch(if compress { "agree-lz4" } else { "agree" });
        let path = dir.join("segment.supdb");
        let want = build(&path, 400, compress);
        let plain = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).expect("plain open");
        assert!(
            plain.zero_copy(),
            "the plain native path still copies nothing"
        );
        let truth = answers(&plain, &want);
        assert_eq!(truth.1.len(), want.len());

        // The default chunk, one smaller than a block's own chunks and one
        // larger than a block.
        for shift in [crypt::DEFAULT_CHUNK_SHIFT, 9, 17] {
            let opts = EncryptOptions {
                chunk_shift: shift,
                key_id: 3,
            };
            let (enc, hdr) = encrypt_file(&path, &KEY, &opts);
            let stored = std::fs::read(&enc).unwrap();
            assert_eq!(stored.len() as u64, hdr.stored_len());
            assert_eq!(hdr.plain_len(), std::fs::metadata(&path).unwrap().len());

            // A reader that keeps what it decrypts lends it, and the index
            // is borrowed out of it as it is out of a mapping.
            let kept =
                Encrypted::open(unsafe { MmapBytes::open(&enc) }.unwrap(), Gcm::new(&KEY)).unwrap();
            let blob = Blob::open(kept).expect("open through a mapping");
            assert!(blob.zero_copy(), "a kept envelope lends its index");
            assert_eq!(answers(&blob, &want), truth, "kept, shift {shift}");
            assert_eq!(
                answers(&blob, &want),
                truth,
                "kept and read again, shift {shift}"
            );
            assert_eq!(blob.version(), plain.version());
            assert_eq!(blob.index_checksummed(), plain.index_checksummed());

            // One that keeps nothing lends nothing, through a mapping and
            // through a source that cannot lend either.
            let nothing = ReadOptions { keep_bytes: 0 };
            let stored_map = unsafe { MmapBytes::open(&enc) }.unwrap();
            let bounded = Encrypted::open_with(stored_map, Gcm::new(&KEY), &nothing).unwrap();
            let blob = Blob::open(bounded).expect("open keeping nothing");
            assert!(!blob.zero_copy(), "nothing kept is nothing to lend");
            assert_eq!(answers(&blob, &want), truth, "mapped, shift {shift}");
            let copying = Encrypted::open_with(Copying(stored.clone()), Gcm::new(&KEY), &nothing);
            let blob = Blob::open(copying.unwrap()).expect("open through a copying source");
            assert_eq!(answers(&blob, &want), truth, "copied, shift {shift}");

            // And one that keeps a quarter of the object reads the rest.
            let some = ReadOptions {
                keep_bytes: hdr.plain_len() / 4,
            };
            let part = Encrypted::open_with(Copying(stored), Gcm::new(&KEY), &some).unwrap();
            let blob = Blob::open(part).expect("open keeping a part");
            assert_eq!(
                answers(&blob, &want),
                truth,
                "a quarter kept, shift {shift}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A read through a reader that keeps nothing, made as its thread ends by a
/// local that outlived the ones the reader decrypts through, answers.
#[test]
fn an_encrypted_segment_answers_a_read_made_at_its_threads_end() {
    let test = "an_encrypted_segment_answers_a_read_made_at_its_threads_end";
    common::a_read_at_the_threads_end(test, || {
        let dir = common::scratch("at-exit");
        let path = dir.join("segment.supdb");
        let want = build(&path, 40, true);
        let (enc, _) = encrypt_file(&path, &KEY, &EncryptOptions::default());
        let stored = std::fs::read(&enc).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let nothing = ReadOptions { keep_bytes: 0 };
        let source = Encrypted::open_with(Copying(stored), Gcm::new(&KEY), &nothing).unwrap();
        let blob = Blob::open(source).unwrap();
        let truth = answers(&blob, &want);
        Box::new(move || answers(&blob, &want) == truth)
    });
}

/// The cipher, counting the chunks it decrypts.
struct Counting(Gcm, std::sync::Arc<std::sync::atomic::AtomicU64>);

impl crypt::Aead for Counting {
    fn encrypt(&self, nonce: &[u8; crypt::NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; crypt::TAG] {
        self.0.encrypt(nonce, aad, buf)
    }
    fn decrypt(
        &self,
        nonce: &[u8; crypt::NONCE],
        aad: &[u8],
        buf: &mut [u8],
        tag: &[u8; crypt::TAG],
    ) -> bool {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.0.decrypt(nonce, aad, buf, tag)
    }
}

/// A bound below the key section is the values': the open copies the
/// section and keeps none of it, and a value read again is decrypted once.
#[test]
fn a_bound_below_the_key_section_is_left_to_the_values() {
    let dir = common::scratch("below");
    let path = dir.join("segment.supdb");
    let want = build(&path, 20_000, false);
    let (enc, _) = encrypt_file(&path, &KEY, &EncryptOptions::default());
    let plain = Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).unwrap();
    let keep_bytes = 64 << 10;
    assert!(plain.index_bytes() as u64 > 4 * keep_bytes, "the premise");
    let count = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let e = Encrypted::open_with(
        unsafe { MmapBytes::open(&enc) }.unwrap(),
        Counting(Gcm::new(&KEY), count.clone()),
        &ReadOptions { keep_bytes },
    )
    .unwrap();
    let blob = Blob::open(e).unwrap();
    assert!(
        blob.source().kept_bytes() <= 3 * 4080,
        "the open's few chunks"
    );
    // A key of forty values, its run in a block.
    let (key, vals) = &want[6];
    let read = || {
        let before = count.load(std::sync::atomic::Ordering::Relaxed);
        let mut got: Vec<Vec<u8>> = Vec::new();
        blob.read_all(key, vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        assert_eq!(&got, vals);
        count.load(std::sync::atomic::Ordering::Relaxed) - before
    };
    assert!(read() > 0, "the first read decrypts");
    assert_eq!(read(), 0, "the second has it kept");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_sparse_reader_walks_an_encrypted_dictionary() {
    let dir = common::scratch("sparse");
    let path = dir.join("segment.supdb");
    let want = build(&path, 600, false);
    let (enc, _) = encrypt_file(&path, &KEY, &EncryptOptions::default());
    let sparse = SparseBlob::open(
        Encrypted::open(unsafe { MmapBytes::open(&enc) }.unwrap(), Gcm::new(&KEY)).unwrap(),
    )
    .expect("sparse open");
    assert_eq!(sparse.keys(), want.len());
    for (lo, hi) in [
        (0usize, None),
        (100, Some(350)),
        (599, None),
        (250, Some(251)),
    ] {
        let lo_key = &want[lo].0;
        let hi_key = hi.map(|h| want[h].0.as_slice());
        let mut got = Vec::new();
        sparse
            .dictionary_counts(lo_key, hi_key, |k, n| {
                got.push((k.to_vec(), n));
                true
            })
            .expect("walk");
        let truth: Vec<(Vec<u8>, u64)> = want[lo..hi.unwrap_or(want.len())]
            .iter()
            .map(|(k, v)| (k.clone(), v.len() as u64))
            .collect();
        assert_eq!(got, truth, "{lo}..{hi:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// One reader, four threads: the remembered chunk is each thread's own.
#[test]
fn threads_share_one_encrypted_reader() {
    let dir = common::scratch("threads");
    let path = dir.join("segment.supdb");
    let want = build(&path, 300, false);
    let (enc, _) = encrypt_file(&path, &KEY, &EncryptOptions::default());
    let blob = Blob::open(
        Encrypted::open(unsafe { MmapBytes::open(&enc) }.unwrap(), Gcm::new(&KEY)).unwrap(),
    )
    .unwrap();
    std::thread::scope(|s| {
        for t in 0..4 {
            let (blob, want) = (&blob, &want);
            s.spawn(move || {
                for (key, vals) in want.iter().skip(t).step_by(3) {
                    let mut got: Vec<Vec<u8>> = Vec::new();
                    blob.read_all(key, vf(&mut |v| got.push(v.to_vec())))
                        .unwrap();
                    assert_eq!(&got, vals);
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// Neither reader takes the other's object for its own: an envelope is not
/// a segment, a segment is not an envelope, and each says so at open.
#[test]
fn an_envelope_and_a_segment_are_not_mistaken_for_each_other() {
    let dir = common::scratch("mistaken");
    let path = dir.join("segment.supdb");
    build(&path, 50, false);
    let (enc, _) = encrypt_file(&path, &KEY, &EncryptOptions::default());
    assert!(Blob::open(unsafe { MmapBytes::open(&enc) }.unwrap()).is_err());
    assert!(Encrypted::open(unsafe { MmapBytes::open(&path) }.unwrap(), Gcm::new(&KEY)).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_wrong_key_opens_nothing_and_the_header_reads_without_one() {
    let dir = common::scratch("wrongkey");
    let path = dir.join("segment.supdb");
    build(&path, 50, false);
    let opts = EncryptOptions {
        key_id: 0xfeed,
        ..EncryptOptions::default()
    };
    let (enc, hdr) = encrypt_file(&path, &KEY, &opts);
    let stored = || unsafe { MmapBytes::open(&enc) }.unwrap();
    // Which key, asked of the object before any key is tried.
    assert_eq!(Header::read(&stored()).unwrap(), hdr);
    assert_eq!(hdr.key_id(), 0xfeed);
    assert!(
        Encrypted::open(stored(), Gcm::new(&KEY)).is_ok(),
        "the control"
    );
    let mut other = KEY;
    other[31] ^= 1;
    assert!(Encrypted::open(stored(), Gcm::new(&other)).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A byte changed in the stored object is an error from the envelope, and
/// through the reader it is an error or the right answer and never another
/// answer.
#[test]
fn a_changed_byte_is_an_error_and_never_another_answer() {
    let dir = common::scratch("changed");
    let path = dir.join("segment.supdb");
    let want = build(&path, 120, false);
    let (enc, _) = encrypt_file(&path, &KEY, &EncryptOptions::default());
    let stored = std::fs::read(&enc).unwrap();
    let whole = |bytes: Vec<u8>| -> std::io::Result<Vec<u8>> {
        let e = Encrypted::open(VecBytes(bytes), Gcm::new(&KEY))?;
        let mut v = vec![0u8; e.len() as usize];
        e.read_at(0, &mut v)?;
        Ok(v)
    };
    assert_eq!(
        whole(stored.clone()).unwrap(),
        std::fs::read(&path).unwrap(),
        "the control"
    );

    let (mut refused_at_open, mut refused_at_read) = (0, 0);
    for at in (0..stored.len()).step_by(stored.len() / 61) {
        let mut bad = stored.clone();
        bad[at] ^= 0x10;
        assert!(
            whole(bad.clone()).is_err(),
            "byte {at} read as if unchanged"
        );
        let Ok(src) = Encrypted::open(VecBytes(bad), Gcm::new(&KEY)) else {
            refused_at_open += 1;
            continue;
        };
        let Ok(blob) = Blob::open(src) else {
            refused_at_open += 1;
            continue;
        };
        for (key, vals) in &want {
            let mut got: Vec<Vec<u8>> = Vec::new();
            match blob.read_all(key, vf(&mut |v| got.push(v.to_vec()))) {
                Ok(_) => assert_eq!(&got, vals, "byte {at} changed an answer"),
                Err(_) => refused_at_read += 1,
            }
        }
    }
    assert!(refused_at_open > 0, "no change reached the open");
    assert!(refused_at_read > 0, "no change reached a read");
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------- the envelope on record --

/// What `tests/data/crypt-v2.bin` holds, as `web/crypt.test.mjs` also has
/// it: 1200 bytes under AES-256-GCM, in stored chunks of 512, bound to
/// `RECORD_CONTEXT`.
fn on_record() -> (Vec<u8>, [u8; 32], EncryptOptions, [u8; 16]) {
    let plain = (0..1200usize).map(|i| (i * 7 + i / 251) as u8).collect();
    let key = std::array::from_fn(|i| i as u8);
    let opts = EncryptOptions {
        chunk_shift: 9,
        key_id: 0x0102_0304_0506_0708,
    };
    (plain, key, opts, std::array::from_fn(|i| 0xa0 + i as u8))
}

const RECORD_CONTEXT: &[u8] = b"supdb record v2";

fn record_path(version: u32) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/crypt-v{version}.bin"))
}

fn envelope_now() -> Vec<u8> {
    let (plain, key, opts, id) = on_record();
    let mut out = Vec::new();
    crypt::encrypt_with_id(
        &supdb::SliceBytes(&plain),
        &mut out,
        &Gcm::new(&key),
        &opts,
        id,
        RECORD_CONTEXT,
    )
    .unwrap();
    out
}

/// What a reader makes of a recorded envelope under `context`.
fn read_record(recorded: &[u8], context: &[u8]) -> supdb::Result<Vec<u8>> {
    let (_, key, ..) = on_record();
    let e = Encrypted::open_for(
        VecBytes(recorded.to_vec()),
        Gcm::new(&key),
        context,
        &ReadOptions::default(),
    )?;
    assert_eq!(e.header().key_id(), 0x0102_0304_0506_0708);
    let mut got = vec![0u8; e.len() as usize];
    e.read_at(0, &mut got)?;
    let mut whole = Vec::new();
    crypt::decrypt_for(
        &VecBytes(recorded.to_vec()),
        &mut whole,
        &Gcm::new(&key),
        context,
    )?;
    assert_eq!(whole, got, "the whole object and the reader agree");
    Ok(got)
}

/// The writer writes version 2, byte for byte the record's, and a reader
/// reads it under its context and under no other.
#[test]
fn the_envelope_written_is_the_one_on_record() {
    let recorded = std::fs::read(record_path(2)).expect("tests/data/crypt-v2.bin");
    assert_eq!(recorded.len(), 4096 + 1200 + 3 * 16);
    assert!(
        envelope_now() == recorded,
        "the envelope's layout moved: a reader of version 2, the browser's included, no longer \
         reads what this writes"
    );
    assert_eq!(
        Header::read(&VecBytes(recorded.clone())).unwrap().version(),
        2
    );
    let (plain, ..) = on_record();
    assert_eq!(read_record(&recorded, RECORD_CONTEXT).unwrap(), plain);
    for other in [&b""[..], b"supdb record v1", b"supdb record v2\0"] {
        assert!(
            read_record(&recorded, other).is_err(),
            "the record opened under {other:?}"
        );
    }
}

/// The record under any other version's number is refused by the version,
/// by each reader and under any context, before a key is used: the version
/// before this one, which nothing reads, and one this build does not know.
#[test]
fn the_record_under_another_versions_number_is_refused_by_it() {
    let recorded = std::fs::read(record_path(2)).expect("tests/data/crypt-v2.bin");
    for version in [1u32, 3] {
        let mut other = recorded.clone();
        other[8..12].copy_from_slice(&version.to_le_bytes());
        let words = format!("of version {version}; this reader reads version 2");
        let e = Header::read(&VecBytes(other.clone())).expect_err("a header of another version");
        assert!(e.to_string().contains(&words), "{e}");
        for context in [&b""[..], RECORD_CONTEXT] {
            let e = read_record(&other, context).expect_err("an envelope of another version");
            assert!(
                e.to_string().contains(&words),
                "{version}, {context:?}: {e}"
            );
        }
    }
}

/// Writes the record of the version written now. Run by hand, once a
/// version: `cargo test --test crypt -- --ignored`. A layout change is a new
/// version and a new file, never a record written again.
#[test]
#[ignore = "writes tests/data/crypt-v2.bin"]
fn write_the_envelope_on_record() {
    let path = record_path(2);
    assert!(!path.exists(), "a record is never written again");
    std::fs::write(path, envelope_now()).unwrap();
}

// ------------------------------------------------- nonces and identity --

/// Two envelopes under one key whose ids differ only past their eighth
/// byte -- an object's number and then its version, the way a caller that
/// names an object by its version writes one -- share no chunk's nonce:
/// under AES-GCM a repeat gives away the XOR of the two plaintexts, and the
/// key that forges a tag.
#[test]
fn ids_that_share_their_first_eight_bytes_share_no_keystream() {
    let key = [9u8; 32];
    let id = |version: u64| {
        let mut i = [0u8; 16];
        i[..8].copy_from_slice(&42u64.to_le_bytes());
        i[8..].copy_from_slice(&version.to_le_bytes());
        i
    };
    let (a, b) = (vec![0x11u8; 3000], vec![0x22u8; 3000]);
    let seal = |plain: &[u8], version: u64| {
        let mut out = Vec::new();
        crypt::encrypt_with_id(
            &supdb::SliceBytes(plain),
            &mut out,
            &Gcm::new(&key),
            &EncryptOptions::default(),
            id(version),
            &[],
        )
        .unwrap();
        out
    };
    let (sa, sb) = (seal(&a, 1), seal(&b, 2));
    let at = crypt::DATA_START as usize;
    let repeated = (0..256).all(|i| sa[at + i] ^ sb[at + i] == 0x11 ^ 0x22);
    assert!(
        !repeated,
        "two versions of one object were sealed under one keystream"
    );
}

/// An envelope moved to another object's place is not that object: a
/// reader that says which object it opens refuses another's bytes, under
/// the same key and whole.
#[test]
fn an_envelope_moved_to_another_objects_place_is_refused() {
    let key = [9u8; 32];
    let seal = |plain: &[u8], context: &[u8]| {
        let mut out = Vec::new();
        crypt::encrypt_for(
            &supdb::SliceBytes(plain),
            &mut out,
            &Gcm::new(&key),
            &EncryptOptions::default(),
            context,
        )
        .unwrap();
        out
    };
    let a = seal(b"the object at a", b"bucket/a");
    let b = seal(b"the object at b", b"bucket/b");
    let open = |stored: &[u8], context: &[u8]| {
        Encrypted::open_for(
            VecBytes(stored.to_vec()),
            Gcm::new(&key),
            context,
            &ReadOptions::default(),
        )
        .map(|e| {
            let mut v = vec![0u8; e.len() as usize];
            e.read_at(0, &mut v).unwrap();
            v
        })
    };
    assert_eq!(open(&a, b"bucket/a").unwrap(), b"the object at a");
    assert_eq!(open(&b, b"bucket/b").unwrap(), b"the object at b");
    let e = open(&b, b"bucket/a").expect_err("b's bytes opened as a");
    assert!(e.to_string().contains("failed its check"), "{e}");
    assert!(
        open(&a, b"").is_err(),
        "a bound envelope opened as no object's"
    );
}
