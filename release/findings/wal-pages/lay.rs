// What laying a commit's bytes around a 16-byte header at the start of every
// 4096-byte log page costs the processor, a commit: one copy of the bytes
// into the write buffer, against the same bytes copied in pieces around the
// headers, each header an 8-byte number and a CRC32C of it, with the header
// of the page the tail is in written again. Prints nanoseconds a commit.
use std::time::Instant;
const PAGE: usize = 4096;
const HDR: usize = 16;
#[inline(never)]
fn plain(out: &mut Vec<u8>, buf: &[u8]) {
    out.clear();
    out.extend_from_slice(buf);
}
#[inline(always)]
fn header(seq: u64) -> [u8; HDR] {
    let mut h = [0u8; HDR];
    h[..8].copy_from_slice(&seq.to_le_bytes());
    let c = unsafe { std::arch::x86_64::_mm_crc32_u64(0x5eed, seq) } as u32;
    h[8..12].copy_from_slice(&c.to_le_bytes());
    h
}
#[inline(never)]
fn paged(out: &mut Vec<u8>, first: &mut [u8; HDR], off: usize, buf: &[u8], seq: u64) -> usize {
    out.clear();
    let h = header(seq);
    *first = h; // the tail page's header, written again
    let (mut at, mut i) = (off, 0);
    while i < buf.len() {
        if at % PAGE == 0 {
            out.extend_from_slice(&h);
            at += HDR;
        }
        let n = (buf.len() - i).min(PAGE - at % PAGE);
        out.extend_from_slice(&buf[i..i + n]);
        i += n;
        at += n;
    }
    at
}
fn main() {
    assert!(is_x86_feature_detected!("sse4.2"));
    for s in [128usize, 4096, 131072] {
        let buf: Vec<u8> = (0..s).map(|i| (i * 31 + 7) as u8).collect();
        let mut out = Vec::with_capacity(s + (s / PAGE + 2) * HDR);
        let mut first = [0u8; HDR];
        let n = if s > 100000 { 20_000 } else { 2_000_000 };
        let mut best = [u128::MAX; 2];
        for _ in 0..7 {
            let t = Instant::now();
            for _ in 0..n {
                plain(&mut out, std::hint::black_box(&buf));
                std::hint::black_box(&out);
            }
            best[0] = best[0].min(t.elapsed().as_nanos());
            let (mut off, mut seq) = (PAGE + HDR, 0u64);
            let t = Instant::now();
            for _ in 0..n {
                seq += 1;
                off = paged(&mut out, &mut first, off, std::hint::black_box(&buf), seq) % (1 << 26);
                std::hint::black_box((&out, &first));
            }
            best[1] = best[1].min(t.elapsed().as_nanos());
        }
        println!(
            "commit of {s} bytes: one copy {:.1} ns, laid around page headers {:.1} ns, {:+.1} ns a commit",
            best[0] as f64 / n as f64,
            best[1] as f64 / n as f64,
            (best[1] as f64 - best[0] as f64) / n as f64
        );
    }
}
