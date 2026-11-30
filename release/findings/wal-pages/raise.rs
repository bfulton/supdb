// What rewriting the tail page's 16-byte header adds to a durable commit,
// outside the engine: a commit as the log makes it (a write at the tail of a
// file written ahead, then fdatasync) in three arms alternated in blocks --
// the frame alone; the frame and then the header at the page's start; one
// write from the page's start with the frame at its end -- and then the
// 16-byte write alone, two million times. The process's CPU time (user and
// system) and the wall time a commit, the median of the blocks.
//     rustc -O raise.rs && ./raise FILE FRAME COMMITS_A_BLOCK BLOCKS
use std::fs::OpenOptions;
use std::os::unix::fs::FileExt;

#[repr(C)]
struct Ts {
    s: i64,
    n: i64,
}
extern "C" {
    fn clock_gettime(c: i32, t: *mut Ts) -> i32;
}
fn now(c: i32) -> u64 {
    let mut t = Ts { s: 0, n: 0 };
    unsafe { clock_gettime(c, &mut t) };
    t.s as u64 * 1_000_000_000 + t.n as u64
}
const WALL: i32 = 1;
const CPU: i32 = 2;

fn median(v: &mut Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (path, frame, per, blocks): (&str, usize, usize, usize) =
        (&a[1], a[2].parse().unwrap(), a[3].parse().unwrap(), a[4].parse().unwrap());
    let f = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path).unwrap();
    let len = 64usize << 20;
    let zeros = vec![0u8; 1 << 20];
    for i in 0..len >> 20 {
        f.write_all_at(&zeros, (i << 20) as u64).unwrap();
    }
    f.sync_all().unwrap();
    let buf: Vec<u8> = (0..frame).map(|i| (i * 31 + 7) as u8).collect();
    let head = [0x5au8; 16];
    let mut at = 4096u64 + 16;
    // Three arms, no frame crossing a page: the frame alone; the frame and
    // then the header's 16 bytes at the page's start; and one write from
    // the page's start, the header and everything the page holds so far
    // with the frame at its end.
    let mut page = vec![0u8; 4096];
    let (mut cpu, mut wall) = (vec![Vec::new(); 3], vec![Vec::new(); 3]);
    for b in 0..blocks * 3 {
        let arm = b % 3;
        let (c0, w0) = (now(CPU), now(WALL));
        for _ in 0..per {
            if at as usize % 4096 + frame > 4096 {
                at = (at / 4096 + 1) * 4096 + 16;
            }
            if at as usize + frame > len {
                at = 4096 + 16;
            }
            let (start, o) = (at / 4096 * 4096, at as usize % 4096);
            match arm {
                0 => f.write_all_at(&buf, at).unwrap(),
                1 => {
                    f.write_all_at(&buf, at).unwrap();
                    f.write_all_at(&head, start).unwrap();
                }
                _ => {
                    page[..16].copy_from_slice(&head);
                    page[o..o + frame].copy_from_slice(&buf);
                    f.write_all_at(&page[..o + frame], start).unwrap();
                }
            }
            f.sync_data().unwrap();
            at += frame as u64;
        }
        cpu[arm].push((now(CPU) - c0) as f64 / per as f64 / 1e3);
        wall[arm].push((now(WALL) - w0) as f64 / per as f64 / 1e3);
    }
    let c: Vec<f64> = cpu.iter_mut().map(median).collect();
    let w: Vec<f64> = wall.iter_mut().map(median).collect();
    println!(
        "frame {frame}: cpu a commit: plain {:.2} us, two writes {:.2} us ({:+.2}), one write from the page's start {:.2} us ({:+.2}); \
         wall: {:.1}, {:.1} ({:+.1}%), {:.1} ({:+.1}%)",
        c[0], c[1], c[1] - c[0], c[2], c[2] - c[0],
        w[0], w[1], (w[1] / w[0] - 1.0) * 100.0, w[2], (w[2] / w[0] - 1.0) * 100.0
    );
    // The write alone: a 16-byte write into a cached page, the process's
    // CPU time a call.
    let n = 2_000_000u64;
    let c0 = now(CPU);
    for i in 0..n {
        f.write_all_at(&head, 4096 * (1 + (i & 7))).unwrap();
    }
    println!("a 16-byte write into a cached page: {:.0} ns of CPU a call", (now(CPU) - c0) as f64 / n as f64);
    let _ = std::fs::remove_file(path);
}
