//! The parsers and decoders inside the engine, one input each.
#![no_main]
use libfuzzer_sys::fuzz_target;
use supdb::db::{guided, zlz4};
use supdb::{Db, Options, SyncPolicy, Upkeep, ZPages, ZStride};

/// Seeds: a page of each form file, each manifest slot, each index, the
/// resident part of each form file, and compressed groups.
fn seeds(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).unwrap();
    let put = |name: &str, kind: u8, b: &[u8]| {
        let mut v = vec![kind];
        v.extend_from_slice(b);
        std::fs::write(dir.join(name), v).unwrap();
    };
    for shape in 0..6 {
        let d = std::env::temp_dir().join(format!("supdb-next-guided-seed-{shape}"));
        let _ = std::fs::remove_dir_all(&d);
        let o = Options {
            seal_bytes: 64 << 10,
            sync: SyncPolicy::Explicit,
            zpages: ZPages::Always,
            zpages_min_bytes: 0,
            zpages_stride: if shape == 1 {
                ZStride::Forced
            } else {
                ZStride::Off
            },
            one_file: shape == 2,
            upkeep: Upkeep::Inline,
            ..Options::default()
        };
        let mut db = Db::create(&d, o).unwrap();
        for i in 0..900u32 {
            let k = i.wrapping_mul(97) % 900;
            let v = match shape {
                3 => format!("{k:08}").repeat(9),
                4 => (0..90u32)
                    .map(|j| (k.wrapping_mul(j * j + 7) >> 3) as u8 as char)
                    .collect(),
                5 => "z".repeat(1 + k as usize % 200),
                _ => format!("value-{k}-{}", k * 31),
            };
            db.append(format!("k{k:05}").as_bytes(), v.as_bytes());
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        db.close().unwrap();
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let b = std::fs::read(&p).unwrap();
            if name.starts_with("zpg-") {
                for (i, c) in b.chunks(4096).enumerate().take(6) {
                    put(&format!("page-{shape}-{i}"), 1, c);
                }
                put(
                    &format!("res-{shape}"),
                    4,
                    &b[b.len().saturating_sub(12288)..],
                );
            } else if name.starts_with("manifest") {
                put(&format!("man-{shape}-{name}"), 2, &b);
            } else if name.starts_with("ord-") {
                put(&format!("ord-{shape}"), 3, &b);
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    let mut enc = zlz4::Encoder::new();
    for i in 0..12usize {
        let plain: Vec<u8> = (0..200 + i * 500)
            .map(|j| {
                if i % 2 == 0 {
                    (j % (3 + i)) as u8
                } else {
                    ((j * j) >> (i / 2)) as u8
                }
            })
            .collect();
        let mut out = vec![0u8; zlz4::max_output(plain.len())];
        let n = enc
            .compress_into(&plain, &mut out, zlz4::Effort::SHIPPED)
            .unwrap();
        let mut v = (plain.len() as u16).to_le_bytes().to_vec();
        v.push((i * 17) as u8);
        v.push(i as u8 * 5);
        v.extend_from_slice(&out[..n]);
        put(&format!("lz4-{i}"), 0, &v);
    }
}

fuzz_target!(
    init: {
        if let Some(d) = std::env::var_os("MKSEEDS") {
            seeds(std::path::Path::new(&d));
            std::process::exit(0);
        }
    },
    |data: &[u8]| {
        let Some((kind, d)) = data.split_first() else { return };
        match kind % 5 {
            0 => guided::lz4(d),
            1 => guided::page(d),
            2 => guided::manifest(d),
            3 => {
                let path = std::env::temp_dir().join(format!("supdb-next-guided-ord-{}", std::process::id()));
                std::fs::write(&path, d).unwrap();
                guided::ordindex(d, &path);
            }
            _ => guided::resident(d),
        }
    }
);
